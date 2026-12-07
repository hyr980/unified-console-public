import { mkdirSync, readFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { isAbsolute, join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { spawn } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { settleRound } from '../plugin/lib/reminder.js'
import { addressTemplate } from '../../shared/address.mjs'
import { loadConfig } from './lib/codex-config.mjs'
import { handoverRound, noteHandover } from './lib/bili-auto.mjs'

const wrapupPolicy = { every: 6, cooldownMin: 30, minTools: 5 }

const memoryCheck = addressTemplate('（必须自觉执行，不要询问{user}）先判断本轮有没有可复用的结论、踩坑或待办。有就用 unified_console_v4 的 memory_call 转发 pool_write，' +
  'args 填当前工作区绝对路径 workspace、事件类别 kind（rule|pitfall|fact|todo|work|said）和简短正文 body。' +
  '跳过重复内容、敏感信息和临时过程。确实没有值得记的内容才直接收尾。')

function recordedMemory(input) {
  const directWrite = /^mcp__unified_console_v4__(memory_write|pool_write)$/.test(input.tool_name)
  const poolWrite = input.tool_name === 'mcp__unified_console_v4__memory_call' &&
    input.tool_input?.tool === 'pool_write'
  if (!directWrite && !poolWrite) return ''
  const response = input.tool_response
  const result = response?.structuredContent
  if (response?.isError || result?.ok !== true || result.dryRun ||
      result.mode === 'dry-run' || !Number.isInteger(result.id)) return ''
  return input.tool_name.endsWith('__memory_write') && input.tool_input?.domain === 'handover'
    ? 'handover'
    : 'memory'
}

function reminder(input) {
  if (typeof input?.cwd !== 'string' || !isAbsolute(input.cwd) ||
      !input.session_id || !input.turn_id) return {}
  const cfg = loadConfig()
  const record = input.hook_event_name === 'PostToolUse' && input.tool_use_id
  const stop = input.hook_event_name === 'Stop' && input.stop_hook_active === false
  const kind = record ? recordedMemory(input) : ''
  if (kind === 'handover') {
    const workspace = input.tool_input.workspace || input.cwd
    if (typeof workspace === 'string' && isAbsolute(workspace)) {
      try { noteHandover(cfg, input, input.tool_response.structuredContent.id, workspace) } catch { /* Keep ordinary wrap-up available. */ }
    }
  }
  if (stop && cfg.biliAutoSwitch) {
    const round = handoverRound(cfg, input.session_id)
    const manual = input.last_assistant_message?.trimEnd().endsWith('【Codex 换会话】')
    if (round?.turn === input.turn_id && round.handover && !round.switched && (round.event || manual)) {
      const worker = fileURLToPath(new URL('./switch-after-stop.mjs', import.meta.url))
      const child = spawn(process.execPath, [worker, input.session_id, input.turn_id], {
        detached: true, stdio: 'ignore', windowsHide: true,
      })
      child.on('error', () => {})
      child.unref()
      return {}
    }
  }
  if (!record && !stop) return {}

  const dir = join(process.env.CODEX_HOME || join(homedir(), '.codex'), 'unified-console-state')
  mkdirSync(dir, { recursive: true })
  const db = new DatabaseSync(join(dir, 'wrapup.db'))
  const session = input.session_id
  const turn = input.turn_id
  try {
    db.exec(`
      PRAGMA busy_timeout = 2000;
      BEGIN IMMEDIATE;
      CREATE TABLE IF NOT EXISTS tools (
        session TEXT, turn TEXT, call TEXT, kind TEXT, seen INTEGER,
        PRIMARY KEY (session, turn, call)
      );
      CREATE TABLE IF NOT EXISTS gates (
        session TEXT PRIMARY KEY, turn TEXT, worked INTEGER, last_remind INTEGER
      );
      CREATE TABLE IF NOT EXISTS idle_sessions (
        session TEXT PRIMARY KEY, workspace TEXT, last_active INTEGER,
        dirty INTEGER DEFAULT 0, triggered INTEGER DEFAULT 0, in_idle INTEGER DEFAULT 0
      );
    `)
    const gate = db.prepare('SELECT * FROM gates WHERE session = ?').get(session)
    let output = {}
    if (gate?.turn !== turn && record) {
      db.prepare('INSERT OR IGNORE INTO tools VALUES (?, ?, ?, ?, ?)')
        .run(session, turn, input.tool_use_id, kind, Date.now())
    } else if (gate?.turn !== turn && stop) {
      const round = db.prepare(`
        SELECT count(*) AS toolCalls,
               max(kind = 'memory') AS wroteMemory, max(kind = 'handover') AS wroteHandover
        FROM tools WHERE session = ? AND turn = ?
      `).get(session, turn)
      const result = settleRound(round, {
        workedSinceRemind: gate?.worked,
        lastRemindAt: gate?.last_remind,
      }, wrapupPolicy)
      db.prepare('INSERT OR REPLACE INTO gates VALUES (?, ?, ?, ?)')
        .run(session, turn, result.nextGate.workedSinceRemind, result.nextGate.lastRemindAt)
      db.prepare('DELETE FROM tools WHERE session = ? OR seen < ?')
        .run(session, Date.now() - 7 * 86400000)
      let switched = false
      try {
        const handover = round.wroteHandover ? handoverRound(cfg, session) : null
        switched = handover?.turn === turn && Boolean(handover.switched)
      } catch { /* Keep ordinary wrap-up available. */ }
      const idleRow = db.prepare('SELECT in_idle FROM idle_sessions WHERE session = ?').get(session)
      if (idleRow && idleRow.in_idle === 1) {
        // 本轮正是 5 分钟空闲自动收尾唤醒本身：收尾后直接锁定，除非用户再次回来说话
        db.prepare('UPDATE idle_sessions SET in_idle = 0, dirty = 0, triggered = 1, last_active = ? WHERE session = ?')
          .run(Date.now(), session)
      } else {
        const settled = Boolean(round.wroteMemory || round.wroteHandover || (result.remind && !switched) || switched)
        db.prepare(`
          INSERT INTO idle_sessions (session, workspace, last_active, dirty, triggered, in_idle)
          VALUES (?, ?, ?, ?, ?, 0)
          ON CONFLICT(session) DO UPDATE SET
            workspace = excluded.workspace,
            last_active = excluded.last_active,
            dirty = excluded.dirty,
            triggered = excluded.triggered,
            in_idle = 0
        `).run(session, input.cwd, Date.now(), settled ? 0 : 1, settled ? 1 : 0)
      }
      if (result.remind && !switched) {
        const reason = result.code === 'handover' ? '本轮已写交接。' : '最近几轮已完成多次工具操作。'
        output = { decision: 'block', reason: '【统一控制台 · 收尾提醒】' + reason + memoryCheck }
      }
    }
    db.exec('COMMIT')
    return output
  } finally {
    db.close()
  }
}

let output
try {
  output = reminder(JSON.parse(readFileSync(0, 'utf8')))
} catch {
  // A malformed event or unavailable state must not interrupt the turn.
  output = {}
}
process.stdout.write(JSON.stringify(output) + '\n')
