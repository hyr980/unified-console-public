import { closeSync, mkdirSync, openSync, readSync, statSync } from 'node:fs'
import { resolve, join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { biliAutoReminderText, judgeThreshold } from '../../antigravity/lib/bili-auto-handover.mjs'

const opening = '[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理：'
const wakeFields = /\beventId=(system:sys-im-[\w-]+) msgId=(sys-im-[\w-]+) seq=\d+ threadId=([\w-]+)$/
const workspaceKey = (cwd) => process.platform === 'win32' ? resolve(cwd).toLowerCase() : resolve(cwd)

export function readContextUsage(path) {
  if (!path) return null
  const fd = openSync(path, 'r')
  try {
    const size = statSync(path).size
    const length = Math.min(size, 1024 * 1024)
    const bytes = Buffer.alloc(length)
    const count = readSync(fd, bytes, 0, length, size - length)
    for (const line of bytes.subarray(0, count).toString('utf8').split('\n').reverse()) {
      let event
      try { event = JSON.parse(line) } catch { continue }
      if (event.type === 'compacted' || event.payload?.type === 'context_compacted') return null
      if (event.payload?.type !== 'token_count' || !event.payload.info) continue
      const { last_token_usage: usage, model_context_window: contextWindow } = event.payload.info
      if (!Number.isFinite(usage?.input_tokens) || !Number.isFinite(contextWindow)) return null
      return { usedTokens: usage.input_tokens + (usage.output_tokens || 0), contextWindow }
    }
    return null
  } finally {
    closeSync(fd)
  }
}

export function withHandoverState(cfg, operation) {
  mkdirSync(cfg.stateDir, { recursive: true })
  const db = new DatabaseSync(join(cfg.stateDir, 'bili-handover.db'))
  try {
    db.exec(`
      PRAGMA busy_timeout = 2000;
      CREATE TABLE IF NOT EXISTS handover_chain (workspace TEXT PRIMARY KEY, count INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS handover_switch_claim (session TEXT PRIMARY KEY, until INTEGER NOT NULL);
      CREATE TABLE IF NOT EXISTS handover_round (
        session TEXT PRIMARY KEY, workspace TEXT NOT NULL, turn TEXT NOT NULL,
        event TEXT, handover INTEGER, switched TEXT
      );
    `)
    return operation(db)
  } finally {
    db.close()
  }
}

export function promptReminder(cfg, input) {
  const wake = input.prompt?.startsWith(opening) && wakeFields.exec(input.prompt)
  const session = input.session_id
  const turn = input.turn_id
  if (!cfg.biliAutoHandover || !wake || wake[1] !== 'system:' + wake[2] ||
      wake[3] !== session || !turn || !input.cwd) return ''
  const verdict = judgeThreshold(readContextUsage(input.transcript_path), cfg.biliAutoThresholdPercent)
  if (!verdict.reached) return ''

  return withHandoverState(cfg, (db) => {
    const workspace = workspaceKey(input.cwd)
    const existing = db.prepare('SELECT event FROM handover_round WHERE session = ?').get(session)
    if (existing?.event === wake[1]) return ''
    db.prepare('INSERT OR REPLACE INTO handover_round VALUES (?, ?, ?, ?, NULL, NULL)')
      .run(session, workspace, turn, wake[1])
    const chain = db.prepare('SELECT count FROM handover_chain WHERE workspace = ?').get(workspace)
    const reminder = biliAutoReminderText({ labeled: chain?.count > 0, switch: cfg.biliAutoSwitch })
    return cfg.biliAutoSwitch
      ? reminder.split('；')[0] + '。写完交接后用当前工作区的竞争档完成收尾，然后结束本轮。Codex 的 Stop 钩子会负责续接。'
      : reminder
  })
}

export function noteHandover(cfg, input, handoverId, workspace) {
  withHandoverState(cfg, (db) => {
    const key = workspaceKey(workspace)
    const session = input.session_id
    const turn = input.turn_id
    db.exec('BEGIN IMMEDIATE')
    const armed = db.prepare('SELECT * FROM handover_round WHERE session = ?').get(session)
    if (armed?.event && armed.turn === turn && armed.workspace === key && cfg.biliAutoSwitch) {
      db.prepare('UPDATE handover_round SET handover = ? WHERE session = ?').run(handoverId, session)
    } else {
      if (!armed?.event || armed.turn !== turn || armed.workspace !== key) {
        db.prepare('DELETE FROM handover_chain WHERE workspace = ?').run(key)
      }
      db.prepare('INSERT OR REPLACE INTO handover_round VALUES (?, ?, ?, NULL, ?, NULL)')
        .run(session, key, turn, handoverId)
    }
    db.exec('COMMIT')
  })
}

export function handoverRound(cfg, session) {
  return withHandoverState(cfg, (db) => db.prepare('SELECT * FROM handover_round WHERE session = ?').get(session))
}

export function markSwitched(cfg, round, sessionId) {
  withHandoverState(cfg, (db) => {
    db.exec('BEGIN IMMEDIATE')
    const updated = db.prepare(`
      UPDATE handover_round SET switched = ?
      WHERE session = ? AND turn = ? AND handover = ? AND switched IS NULL
    `).run(sessionId, round.session, round.turn, round.handover)
    if (updated.changes && round.event) {
      db.prepare(`
        INSERT INTO handover_chain VALUES (?, 1)
        ON CONFLICT(workspace) DO UPDATE SET count = count + 1
      `).run(round.workspace)
    }
    db.exec('COMMIT')
  })
}

export function claimSwitch(cfg, session) {
  return withHandoverState(cfg, (db) => {
    const now = Date.now()
    const until = now + 90_000
    const result = db.prepare(`
      INSERT INTO handover_switch_claim VALUES (?, ?)
      ON CONFLICT(session) DO UPDATE SET until = excluded.until WHERE until < ?
    `).run(session, until, now)
    return result.changes ? until : null
  })
}

export function releaseSwitch(cfg, session, claim) {
  withHandoverState(cfg, (db) => db.prepare(
    'DELETE FROM handover_switch_claim WHERE session = ? AND until = ?',
  ).run(session, claim))
}
