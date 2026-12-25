/**
 * Codex 子代理提示词过滤。
 *
 * UC 的永久层开场（opening-hook）、情绪/统一召回/提醒（emotion-hook）与换会话触发
 * （handover-hook）只给顶层主人会话使用；Codex 派出的子代理线程不继承这些个人提示词，
 * 也不参与情绪上报。
 *
 * 判据（与 `lib/transcript-collector.mjs` / `lib/workspaces.mjs` 保持一致）：
 *   1. hook 输入 payload 显式字段（`is_subagent`、`parent_session_id`、`attached_thread_parent_id`、
 *      `thread_source` 为 `subagent`/`guardian_review`、`source` 为 `subagent` 或以 `{"subagent"` 开头）；
 *   2. 只读查询 `<codexHome>/state_5.sqlite` 的 `threads` 表：
 *      - `attached_thread_parent_id` 非空；或
 *      - `source` 为 `subagent` 或以 `{"subagent"` 开头；或
 *      - `thread_source` 为 `subagent` / `guardian_review`；
 *   3. 若 payload 带 `transcript_path`（rollout JSONL），兜底检查首行 `session_meta.payload.source`
 *      是否包含 `subagent`（覆盖刚启动尚未落 `state_5.sqlite` 的瞬间窗口）。
 *
 * 不把 `source === 'exec'` / `originator === 'codex_exec'` 当子代理过滤；拿不到库或查不到行一律返回 false。
 */
import { existsSync, openSync, readSync, closeSync } from 'node:fs'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'

function isSubagentSourceValue(src) {
  if (!src) return false
  if (typeof src === 'string') {
    const s = src.trim()
    return s === 'subagent' || s.startsWith('{"subagent"') || s.startsWith('{ "subagent"')
  }
  if (typeof src === 'object') {
    return 'subagent' in src
  }
  return false
}

export function isSubagentInput(input) {
  if (!input || typeof input !== 'object') return false
  if (input.is_subagent === true || input.isSubagent === true) return true
  if (String(input.parent_session_id || input.parentSessionId || input.attached_thread_parent_id || '').trim() !== '') {
    return true
  }
  const ts = String(input.thread_source || input.threadSource || '').trim()
  if (ts === 'subagent' || ts === 'guardian_review') return true
  if (isSubagentSourceValue(input.source)) return true
  return false
}

function readFirstLine(filePath, maxBytes = 16384) {
  let fd = null
  try {
    fd = openSync(filePath, 'r')
    const buf = Buffer.allocUnsafe(maxBytes)
    const n = readSync(fd, buf, 0, maxBytes, 0)
    if (n <= 0) return ''
    const text = buf.subarray(0, n).toString('utf8')
    const nl = text.indexOf('\n')
    return (nl >= 0 ? text.slice(0, nl) : text).trim()
  } catch {
    return ''
  } finally {
    if (fd !== null) {
      try { closeSync(fd) } catch { /* ignore */ }
    }
  }
}

export function isSubagentInTranscriptHead(transcriptPath) {
  const p = String(transcriptPath || '').trim()
  if (!p || !existsSync(p)) return false
  try {
    const first = readFirstLine(p)
    if (!first) return false
    const parsed = JSON.parse(first)
    const meta = parsed && parsed.type === 'session_meta' ? parsed.payload : parsed
    if (!meta || typeof meta !== 'object') return false
    if (isSubagentSourceValue(meta.source)) return true
    const ts = String(meta.thread_source || '').trim()
    if (ts === 'subagent' || ts === 'guardian_review') return true
    if (String(meta.attached_thread_parent_id || '').trim() !== '') return true
    return false
  } catch {
    return false
  }
}

export function isSubagentInStateDb(sessionId, codexHome) {
  const sid = String(sessionId || '').trim()
  const home = String(codexHome || '').trim()
  if (!sid || !home) return false
  const dbPath = join(home, 'state_5.sqlite')
  if (!existsSync(dbPath)) return false
  let db = null
  try {
    db = new DatabaseSync(dbPath, { readOnly: true })
    const cols = db.prepare('PRAGMA table_info(threads)').all().map((c) => c.name)
    if (!cols.length || !cols.includes('id')) return false
    const has = (c) => cols.includes(c)
    const selectCols = [
      has('source') ? "COALESCE(source, '') AS source" : "'' AS source",
      has('thread_source') ? "COALESCE(thread_source, '') AS thread_source" : "'' AS thread_source",
      has('attached_thread_parent_id') ? "COALESCE(attached_thread_parent_id, '') AS attached_parent" : "'' AS attached_parent",
    ].join(', ')
    const row = db.prepare(`SELECT ${selectCols} FROM threads WHERE id = ? LIMIT 1`).get(sid)
    if (!row) return false
    if (String(row.attached_parent || '').trim() !== '') return true
    if (isSubagentSourceValue(row.source)) return true
    const ts = String(row.thread_source || '').trim()
    if (ts === 'subagent' || ts === 'guardian_review') return true
    return false
  } catch {
    return false
  } finally {
    try { if (db) db.close() } catch { /* ignore */ }
  }
}

export function isSubagentSession(input, cfg = {}) {
  try {
    if (isSubagentInput(input)) return true
    const sid = input && (input.session_id || input.sessionId)
    const codexHome = (cfg && cfg.codexHome) || process.env.CODEX_HOME || ''
    if (sid && isSubagentInStateDb(sid, codexHome)) return true
    const tp = input && (input.transcript_path || input.transcriptPath)
    if (tp && isSubagentInTranscriptHead(tp)) return true
    return false
  } catch {
    return false
  }
}

/** 默认开启（仅 cfg.subagentPromptFilter === false 时关闭）。 */
export function shouldSkipSubagentPrompt(input, cfg = {}) {
  try {
    if (cfg && cfg.subagentPromptFilter === false) return false
    return isSubagentSession(input, cfg)
  } catch {
    return false
  }
}
