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
    if (!s) return false
    if (s === 'subagent' || s === 'guardian_review') return true
    if (s.startsWith('{') && s.endsWith('}')) {
      try {
        const parsed = JSON.parse(s)
        if (parsed && typeof parsed === 'object' && ('subagent' in parsed || parsed.kind === 'subagent')) {
          return true
        }
      } catch {
        // fallback for truncated JSON prefix
        if (s.startsWith('{"subagent"') || s.startsWith('{ "subagent"')) return true
      }
    }
    return false
  }
  if (typeof src === 'object') {
    return 'subagent' in src || src.kind === 'subagent'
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

const knownMainThreads = new Set()
const MAX_KNOWN_MAIN_CACHE = 256

function rememberKnownMain(sid) {
  if (!sid) return
  if (knownMainThreads.size >= MAX_KNOWN_MAIN_CACHE) {
    const first = knownMainThreads.values().next().value
    if (first) knownMainThreads.delete(first)
  }
  knownMainThreads.add(sid)
}

function isSqliteBusyError(err) {
  if (!err) return false
  const code = String(err.errcode ?? err.code ?? '').toUpperCase()
  const msg = String(err.message || err).toLowerCase()
  return (
    code === '5' ||
    code === '6' ||
    code.includes('SQLITE_BUSY') ||
    code.includes('SQLITE_LOCKED') ||
    msg.includes('database is locked') ||
    msg.includes('database table is locked') ||
    msg.includes('sqlite_busy') ||
    msg.includes('sqlite_locked')
  )
}

function readFirstLine(filePath, maxBytes = 256 * 1024) {
  let fd = null
  try {
    fd = openSync(filePath, 'r')
    const chunkSize = 16384
    const buf = Buffer.allocUnsafe(chunkSize)
    const chunks = []
    let total = 0
    while (total < maxBytes) {
      const toRead = Math.min(chunkSize, maxBytes - total)
      const n = readSync(fd, buf, 0, toRead, total)
      if (n <= 0) break
      const nlIdx = buf.subarray(0, n).indexOf(0x0a)
      if (nlIdx >= 0) {
        chunks.push(Buffer.from(buf.subarray(0, nlIdx)))
        break
      }
      chunks.push(Buffer.from(buf.subarray(0, n)))
      total += n
    }
    if (!chunks.length) return ''
    return Buffer.concat(chunks).toString('utf8').trim()
  } catch {
    return ''
  } finally {
    if (fd !== null) {
      try { closeSync(fd) } catch { /* ignore */ }
    }
  }
}

export function classifyTranscriptHead(transcriptPath) {
  const p = String(transcriptPath || '').trim()
  if (!p || !existsSync(p)) return { status: 'missing', reason: 'no-file' }
  try {
    const first = readFirstLine(p)
    if (!first) return { status: 'missing', reason: 'empty' }
    const parsed = JSON.parse(first)
    const meta = parsed && parsed.type === 'session_meta' ? parsed.payload : parsed
    if (!meta || typeof meta !== 'object') return { status: 'missing', reason: 'invalid-meta' }
    if (isSubagentSourceValue(meta.source)) return { status: 'subagent', reason: 'transcript-source' }
    const ts = String(meta.thread_source || '').trim()
    if (ts === 'subagent' || ts === 'guardian_review') return { status: 'subagent', reason: 'transcript-thread-source' }
    if (String(meta.attached_thread_parent_id || '').trim() !== '') return { status: 'subagent', reason: 'transcript-parent' }
    return { status: 'main', reason: 'transcript-main' }
  } catch {
    return { status: 'missing', reason: 'parse-error' }
  }
}

export function isSubagentInTranscriptHead(transcriptPath) {
  return classifyTranscriptHead(transcriptPath).status === 'subagent'
}

export function classifySubagentInStateDb(sessionId, codexHome, busyTimeoutMs = 1500) {
  const sid = String(sessionId || '').trim()
  const home = String(codexHome || '').trim()
  if (!sid || !home) return { status: 'main', reason: 'no-home' }
  const dbPath = join(home, 'state_5.sqlite')
  if (!existsSync(dbPath)) return { status: 'main', reason: 'no-db' }
  let db = null
  try {
    db = new DatabaseSync(dbPath, { readOnly: true })
    const timeout = Number.isFinite(busyTimeoutMs) && busyTimeoutMs >= 0 ? Math.floor(busyTimeoutMs) : 1500
    try { db.exec(`PRAGMA busy_timeout = ${timeout}`) } catch { /* ignore */ }
    const cols = db.prepare('PRAGMA table_info(threads)').all().map((c) => c.name)
    if (!cols.length || !cols.includes('id')) return { status: 'main', reason: 'no-threads-table' }
    const has = (c) => cols.includes(c)
    const selectCols = [
      has('source') ? "COALESCE(source, '') AS source" : "'' AS source",
      has('thread_source') ? "COALESCE(thread_source, '') AS thread_source" : "'' AS thread_source",
      has('attached_thread_parent_id') ? "COALESCE(attached_thread_parent_id, '') AS attached_parent" : "'' AS attached_parent",
    ].join(', ')
    const row = db.prepare(`SELECT ${selectCols} FROM threads WHERE id = ? LIMIT 1`).get(sid)
    if (!row) return { status: 'main', reason: 'db-not-found' }
    if (String(row.attached_parent || '').trim() !== '') return { status: 'subagent', reason: 'db-parent' }
    if (isSubagentSourceValue(row.source)) return { status: 'subagent', reason: 'db-source' }
    const ts = String(row.thread_source || '').trim()
    if (ts === 'subagent' || ts === 'guardian_review') return { status: 'subagent', reason: 'db-thread-source' }
    rememberKnownMain(sid)
    return { status: 'main', reason: 'db-main' }
  } catch (err) {
    if (isSqliteBusyError(err)) {
      if (knownMainThreads.has(sid)) return { status: 'main', reason: 'cached-main' }
      return { status: 'unknown', reason: 'sqlite-busy' }
    }
    return { status: 'main', reason: 'db-open-fallback' }
  } finally {
    try { if (db) db.close() } catch { /* ignore */ }
  }
}

export function isSubagentInStateDb(sessionId, codexHome) {
  return classifySubagentInStateDb(sessionId, codexHome).status === 'subagent'
}

export function classifySubagentSession(input, cfg = {}) {
  try {
    if (isSubagentInput(input)) return { status: 'subagent', reason: 'payload' }
    const sid = input && (input.session_id || input.sessionId)
    const codexHome = (cfg && cfg.codexHome) || process.env.CODEX_HOME || ''
    const busyMs = typeof cfg?.sqliteBusyTimeoutMs === 'number' ? cfg.sqliteBusyTimeoutMs : 1500
    const dbVerdict = sid ? classifySubagentInStateDb(sid, codexHome, busyMs) : { status: 'main', reason: 'no-id' }
    if (dbVerdict.status === 'subagent') return dbVerdict

    const tp = input && (input.transcript_path || input.transcriptPath)
    if (tp) {
      const th = classifyTranscriptHead(tp)
      if (th.status === 'subagent') return th
      if (th.status === 'main' && dbVerdict.status === 'unknown') {
        if (sid) rememberKnownMain(String(sid).trim())
        return th
      }
    }
    return dbVerdict
  } catch {
    return { status: 'main', reason: 'error-fallback' }
  }
}

export function isSubagentSession(input, cfg = {}) {
  return classifySubagentSession(input, cfg).status === 'subagent'
}

/**
 * 默认开启（仅 cfg.subagentPromptFilter === false 时关闭）。
 * 当 state_5.sqlite 持续锁死且无法由 transcript 首行或已验证主会话缓存证实为主会话时，
 * 返回 true（安全不注入），避免锁竞争窗口误注入子代理。
 */
export function shouldSkipSubagentPrompt(input, cfg = {}) {
  try {
    if (cfg && cfg.subagentPromptFilter === false) return false
    const verdict = classifySubagentSession(input, cfg)
    return verdict.status === 'subagent' || verdict.status === 'unknown'
  } catch {
    return false
  }
}
