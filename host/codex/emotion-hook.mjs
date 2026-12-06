import { mkdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { renderMoodText } from '../../shared/emotion.mjs'
import { loadConfig, REPO_ROOT } from './lib/codex-config.mjs'
import { promptReminder } from './lib/bili-auto.mjs'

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
    CREATE TABLE IF NOT EXISTS tools (
      session TEXT,
      turn TEXT,
      call TEXT,
      is_error INTEGER DEFAULT 0,
      seen INTEGER,
      PRIMARY KEY (session, turn, call)
    );
    CREATE TABLE IF NOT EXISTS flushed_turns (
      session TEXT,
      turn TEXT,
      flushed_at INTEGER,
      PRIMARY KEY (session, turn)
    );
  `)
  return db
}

async function fetchMoodText(memoryUrl, agentId, timeoutMs = 1200) {
  try {
    const r = await fetch(`${memoryUrl}/emotion2/state?maxItems=3`, {
      method: 'GET',
      headers: { 'x-mem3-agent': agentId },
      signal: AbortSignal.timeout(timeoutMs),
    })
    if (!r.ok) return ''
    const data = await r.json()
    if (!data || data.ok !== true) return ''
    return renderMoodText(data)
  } catch {
    return ''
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

async function handleHook(input) {
  const event = String(input?.hook_event_name || '')
  const session = input?.session_id ? String(input.session_id) : ''
  const turn = input?.turn_id ? String(input.turn_id) : ''
  if (!event || !session) return {}

  const cfg = loadConfig()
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
    const moodText = await fetchMoodText(memoryUrl, cfg.agentId)
    let reminder = ''
    try { reminder = promptReminder(cfg, input) } catch { /* Usage unavailable; continue the wake. */ }
    const opening = prompt === '看交接（自动）'
      ? `先读 ${join(REPO_ROOT, 'README.md')} 的「新会话先读这里」。核对身份，读当前工作区的竞争档和自己的交接，读完后用当前会话 ID 接管办公室。目录中的工具通过 memory_call 调用。`
      : ''
    const additionalContext = [moodText, reminder, opening].filter(Boolean).join('\n\n')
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
      db.prepare('INSERT OR IGNORE INTO tools VALUES (?, ?, ?, ?, ?)')
        .run(session, turn, String(input.tool_use_id), isErr, Date.now())
    } finally {
      db.close()
    }
    return {}
  }

  if (event === 'Stop' && input?.stop_hook_active === false && turn) {
    const db = openEmotionStateDb(stateDir)
    let round = null
    let userText = ''
    try {
      db.exec('BEGIN IMMEDIATE')
      const already = db.prepare('SELECT 1 FROM flushed_turns WHERE session = ? AND turn = ?').get(session, turn)
      if (!already) {
        round = db.prepare(`
          SELECT count(*) AS toolCalls,
                 coalesce(sum(is_error), 0) AS toolFails
          FROM tools WHERE session = ? AND turn = ?
        `).get(session, turn)
        const promptRow = db.prepare('SELECT prompt FROM session_prompts WHERE session = ?').get(session)
        userText = promptRow?.prompt ? String(promptRow.prompt).trim() : ''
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
        steps: Number(round.toolCalls),
        toolCalls: Number(round.toolCalls),
        toolFails: Number(round.toolFails) || 0,
        wallAt: Date.now(),
      }
      if (userText) payload.userText = userText
      await postEmotionRound(memoryUrl, cfg.agentId, payload)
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
