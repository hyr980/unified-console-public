import { mkdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { buildToolCheckEvent, hashWorkspaceKey, renderMoodInjection, MOOD_CLEARED } from '../../shared/emotion.mjs'
import { loadConfig, REPO_ROOT } from './lib/codex-config.mjs'
import { shouldSkipSubagentPrompt } from './lib/prompt-scope.mjs'
import { promptReminder } from './lib/bili-auto.mjs'
import { reportCodexContext } from './lib/usage-reporter.mjs'
import { renderSessionHint } from '../../shared/session-hint.mjs'

function resolveStateDir(cfg) {
  if (process.env.CONSOLE_CODEX_STATE_DIR) return process.env.CONSOLE_CODEX_STATE_DIR
  if (process.env.CODEX_HOME) return join(process.env.CODEX_HOME, 'unified-console-state')
  return cfg.stateDir
}

function openEmotionStateDb(stateDir) {
  mkdirSync(stateDir, { recursive: true })
  const db = new DatabaseSync(join(stateDir, 'emotion.db'))
  db.exec(`
    PRAGMA busy_timeout = 2000;
    CREATE TABLE IF NOT EXISTS session_prompts (
      session TEXT PRIMARY KEY,
      prompt TEXT,
      updated_at INTEGER
    );
    CREATE TABLE IF NOT EXISTS mood_injections (
      session TEXT PRIMARY KEY,
      text TEXT NOT NULL
    );
    CREATE TABLE IF NOT EXISTS tools (
      session TEXT,
      turn TEXT,
      call TEXT,
      is_error INTEGER DEFAULT 0,
      seen INTEGER,
      tool_name TEXT DEFAULT '',
      check_key TEXT,
      check_label TEXT,
      error_code TEXT,
      PRIMARY KEY (session, turn, call)
    );
    CREATE TABLE IF NOT EXISTS flushed_turns (
      session TEXT,
      turn TEXT,
      flushed_at INTEGER,
      PRIMARY KEY (session, turn)
    );
  `)
  // Idempotent migration for existing Codex local emotion.db files
  for (const col of ['tool_name TEXT DEFAULT ""', 'check_key TEXT', 'check_label TEXT', 'error_code TEXT']) {
    try { db.exec(`ALTER TABLE tools ADD COLUMN ${col}`) } catch { /* already exists */ }
  }
  return db
}

async function fetchMoodText(memoryUrl, agentId, timeoutMs = 1200) {
  try {
    const r = await fetch(`${memoryUrl}/emotion2/state?view=items&maxItems=2`, {
      method: 'GET',
      headers: { 'x-mem3-agent': agentId },
      signal: AbortSignal.timeout(timeoutMs),
    })
    if (!r.ok) return null
    const data = await r.json()
    if (!data || data.ok !== true) return null
    return renderMoodInjection(data)
  } catch {
    return null
  }
}

function claimMoodInjection(stateDir, session, mood) {
  if (mood === null) return ''
  const db = openEmotionStateDb(stateDir)
  try {
    if (!mood) {
      const res = db.prepare("UPDATE mood_injections SET text = '' WHERE session = ? AND text <> ''").run(session)
      return res.changes ? MOOD_CLEARED : ''
    }
    const res = db.prepare(`
      INSERT INTO mood_injections (session, text) VALUES (?, ?)
      ON CONFLICT (session) DO UPDATE SET text = excluded.text
      WHERE mood_injections.text <> excluded.text
    `).run(session, mood)
    return res.changes ? mood : ''
  } finally {
    db.close()
  }
}

async function postEmotionRound(memoryUrl, agentId, body, timeoutMs = 2000) {
  try {
    await fetch(`${memoryUrl}/emotion2/round`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-mem3-agent': agentId,
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(timeoutMs),
    })
  } catch {
    // 情绪上报失败绝不阻断 Codex 回合
  }
}

async function fetchUnifiedRecall(memoryUrl, agentId, body, timeoutMs = 1500) {
  try {
    const r = await fetch(`${memoryUrl}/recall/unified`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-mem3-agent': agentId,
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(timeoutMs),
    })
    if (!r.ok) return null
    const data = await r.json()
    if (!data || data.ok !== true) return null
    const block = typeof data.formattedInjection === 'string' ? data.formattedInjection.trim() : ''
    if (!block) return null
    const itemKeys = Array.isArray(data.items)
      ? data.items.map((it) => (it && typeof it.key === 'string' ? it.key : '')).filter(Boolean)
      : []
    return { block, itemKeys }
  } catch {
    return null
  }
}

async function confirmUnifiedRecall(memoryUrl, agentId, body, timeoutMs = 800) {
  try {
    await fetch(`${memoryUrl}/recall/unified/confirm`, {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json',
        'x-mem3-agent': agentId,
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(timeoutMs),
    })
  } catch {
    // 冷却确认失败绝不阻断 Codex 回合
  }
}

async function handleHook(input) {
  const event = String(input?.hook_event_name || '')
  const session = input?.session_id ? String(input.session_id) : ''
  const turn = input?.turn_id ? String(input.turn_id) : ''
  if (!event || !session) return {}

  const cfg = loadConfig()
  if (shouldSkipSubagentPrompt(input, cfg)) return {}
  const memoryUrl = `http://${cfg.consoleHost}:${cfg.memoryPort}`
  const stateDir = resolveStateDir(cfg)

  if (event === 'UserPromptSubmit') {
    const prompt = typeof input.prompt === 'string' ? input.prompt.trim() : ''
    if (prompt) {
      const db = openEmotionStateDb(stateDir)
      try {
        db.prepare('INSERT OR REPLACE INTO session_prompts VALUES (?, ?, ?)').run(session, prompt, Date.now())
      } finally {
        db.close()
      }
    }
    const mood = await fetchMoodText(memoryUrl, cfg.agentId)
    let moodText = ''
    try { moodText = claimMoodInjection(stateDir, session, mood) } catch { /* Mood must not block a wake. */ }
    let reminder = ''
    try { reminder = promptReminder(cfg, input) } catch { /* Usage unavailable; continue the wake. */ }
    const opening = prompt === '看交接（自动）'
      ? '按永久层内置「开场与协作规矩」接手：核对身份，查当前工作区竞争档与自己最新一条交接（跳过【作废】），读完后用当前会话 ID 接管办公室并只拉近期 10 条消息。'
      : ''
    const sessionHint = renderSessionHint(session)
    const baseContext = [moodText, reminder, opening, sessionHint].filter(Boolean).join('\n\n')
    let recalledBlock = ''
    let recalledKeys = []
    if (cfg.unifiedRecallEnabled && prompt && prompt !== '看交接（自动）') {
      const recalled = await fetchUnifiedRecall(memoryUrl, cfg.agentId, {
        mode: 'passive',
        touch: false,
        agentId: cfg.agentId,
        sessionId: session,
        turnId: turn || undefined,
        workspaceKey: String(input.cwd || ''),
        text: prompt,
      })
      if (recalled && recalled.block) {
        recalledBlock = recalled.block
        recalledKeys = recalled.itemKeys
      }
    }
    const additionalContext = [baseContext, recalledBlock].filter(Boolean).join('\n\n')
    if (recalledBlock && additionalContext.includes(recalledBlock)) {
      await confirmUnifiedRecall(memoryUrl, cfg.agentId, {
        sessionId: session,
        turnId: turn || undefined,
        itemKeys: recalledKeys,
      })
    }
    if (!additionalContext) return {}
    return {
      hookSpecificOutput: {
        hookEventName: 'UserPromptSubmit',
        additionalContext,
      },
    }
  }

  if (event === 'PostToolUse' && turn && input?.tool_use_id) {
    const db = openEmotionStateDb(stateDir)
    try {
      const isErr = input.tool_response?.isError ? 1 : 0
      const hookCwd = String(input.cwd || '')
      const ev = buildToolCheckEvent({
        toolName: String(input.tool_name || input.toolName || ''),
        toolInput: input.tool_input || input.toolInput || null,
        isError: Boolean(isErr),
        errorCode: input.tool_response?.errorCode || input.tool_response?.code || null,
        cwd: hookCwd,
        workspace: hookCwd,
      })
      db.prepare('INSERT OR IGNORE INTO tools (session, turn, call, is_error, seen, tool_name, check_key, check_label, error_code) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)')
        .run(session, turn, String(input.tool_use_id), isErr, Date.now(), ev.tool, ev.checkKey, ev.checkLabel, ev.errorCode)
    } finally {
      db.close()
    }
    return {}
  }

  if (event === 'Stop' && input?.stop_hook_active === false && turn) {
    const db = openEmotionStateDb(stateDir)
    let round = null
    let toolEvents = []
    try {
      db.exec('BEGIN IMMEDIATE')
      const already = db.prepare('SELECT 1 FROM flushed_turns WHERE session = ? AND turn = ?').get(session, turn)
      if (!already) {
        round = db.prepare(`
          SELECT count(*) AS toolCalls,
                 coalesce(sum(is_error), 0) AS toolFails
          FROM tools WHERE session = ? AND turn = ?
        `).get(session, turn)
        const rows = db.prepare(`
          SELECT tool_name, check_key, check_label, is_error, error_code
          FROM tools WHERE session = ? AND turn = ? ORDER BY seen ASC LIMIT 32
        `).all(session, turn)
        toolEvents = rows.map((r) => ({
          tool: String(r.tool_name || ''),
          checkKey: r.check_key || null,
          checkLabel: r.check_label || null,
          ok: !Number(r.is_error),
          errorCode: r.error_code || null,
        }))
        db.prepare('INSERT INTO flushed_turns VALUES (?, ?, ?)').run(session, turn, Date.now())
        db.prepare('DELETE FROM tools WHERE (session = ? AND turn = ?) OR seen < ?')
          .run(session, turn, Date.now() - 7 * 86400000)
        db.prepare('DELETE FROM session_prompts WHERE session = ?').run(session)
        db.prepare('DELETE FROM flushed_turns WHERE flushed_at < ?').run(Date.now() - 7 * 86400000)
      }
      db.exec('COMMIT')
    } catch (e) {
      try { db.exec('ROLLBACK') } catch { /* ignore */ }
      throw e
    } finally {
      db.close()
    }

    if (round && Number(round.toolCalls) > 0) {
      const payload = {
        roundId: turn,
        sessionId: session,
        workspaceKey: hashWorkspaceKey(String(input.cwd || '')),
        steps: Number(round.toolCalls),
        toolCalls: Number(round.toolCalls),
        toolFails: Number(round.toolFails) || 0,
        wallAt: Date.now(),
        toolEvents,
      }
      await postEmotionRound(memoryUrl, cfg.agentId, payload)
    }
    if (session && input?.transcript_path) {
      await reportCodexContext(
        cfg,
        { sessionId: session, transcriptPath: input.transcript_path },
        { timeoutMs: 800 },
      ).catch(() => {})
    }
    return {}
  }

  return {}
}

let output = {}
try {
  const raw = readFileSync(0, 'utf8')
  output = await handleHook(JSON.parse(raw))
} catch {
  output = {}
}
process.stdout.write(JSON.stringify(output) + '\n')
