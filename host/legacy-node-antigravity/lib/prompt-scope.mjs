/**
 * Antigravity 子代理提示词过滤。
 *
 * UC 的永久层记忆、办公室状态行、唤醒排队、情绪与统一被动召回只给顶层主人会话注入；
 * Antigravity 派出的子代理会话应保持自身轻量上下文，不继承这些个人提示词，也不触发
 * 会话登记或情绪上报。
 *
 * 判据（与 `lib/transcript-collector.mjs` / `lib/workspaces.mjs` 保持一致）：
 *   1. payload 显式字段（`isSubagent === true`、`origin === 'subagent'`、
 *      `parentConversationId` / `parent_conversation_id` 非空、`delegationDepth > 0`）；
 *   2. 只读查询 `~/.gemini/antigravity/conversation_summaries.db`：
 *      - `conversation_summaries.parent_conversation_id` 非空；或
 *      - `conversation_parents` 表中存在该 `conversation_id`。
 *
 * 拿不到数据库、缺表或查不到记录时一律返回 false（绝不误伤顶层会话）。
 */
import { existsSync } from 'node:fs'
import os from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'

const knownMainConversations = new Set()
const MAX_KNOWN_MAIN_CACHE = 256

function rememberKnownMain(cid) {
  if (!cid) return
  if (knownMainConversations.size >= MAX_KNOWN_MAIN_CACHE) {
    const first = knownMainConversations.values().next().value
    if (first) knownMainConversations.delete(first)
  }
  knownMainConversations.add(cid)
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

function resolveSummariesDbPath(cfg) {
  const explicit = cfg && typeof cfg.summariesDbPath === 'string' ? cfg.summariesDbPath.trim() : ''
  if (explicit) return explicit
  if (process.env.CONSOLE_ANTIGRAVITY_SUMMARIES_DB) {
    return String(process.env.CONSOLE_ANTIGRAVITY_SUMMARIES_DB).trim()
  }
  return join(os.homedir(), '.gemini', 'antigravity', 'conversation_summaries.db')
}

export function isSubagentPayload(payload) {
  if (!payload || typeof payload !== 'object') return false
  if (payload.isSubagent === true || payload.is_subagent === true) return true
  if (payload.origin === 'subagent') return true
  if (String(payload.parentConversationId || payload.parent_conversation_id || '').trim() !== '') return true
  const depth = Number(payload.delegationDepth)
  if (Number.isFinite(depth) && depth > 0) return true
  return false
}

/**
 * 查询 `conversation_summaries.db`，区分三种明确结果：
 * - `'subagent'`：命中父会话/子代理表；
 * - `'main'`：库不存在、正常查完未命中（顶层会话）；
 * - `'unknown'`：数据库在 `busy_timeout` 后仍被锁（`SQLITE_BUSY` / `SQLITE_LOCKED`），无法证实非子代理。
 */
export function classifySubagentInSummariesDb(conversationId, dbPath, busyTimeoutMs = 1500) {
  const cid = String(conversationId || '').trim()
  if (!cid || !dbPath || !existsSync(dbPath)) return { status: 'main', reason: 'no-db' }
  let db = null
  let sawBusy = false
  let foundRow = false
  try {
    db = new DatabaseSync(dbPath, { readOnly: true })
    const timeout = Number.isFinite(busyTimeoutMs) && busyTimeoutMs >= 0 ? Math.floor(busyTimeoutMs) : 1500
    try { db.exec(`PRAGMA busy_timeout = ${timeout}`) } catch { /* ignore */ }
    try {
      const row = db
        .prepare("SELECT COALESCE(parent_conversation_id, '') AS parent FROM conversation_summaries WHERE conversation_id = ? LIMIT 1")
        .get(cid)
      if (row) {
        foundRow = true
        if (String(row.parent || '').trim() !== '') {
          return { status: 'subagent', reason: 'db-parent-col' }
        }
      }
    } catch (err) {
      if (isSqliteBusyError(err)) sawBusy = true
    }
    try {
      const parentRow = db
        .prepare('SELECT 1 AS hit FROM conversation_parents WHERE conversation_id = ? LIMIT 1')
        .get(cid)
      if (parentRow) return { status: 'subagent', reason: 'db-parents-table' }
    } catch (err) {
      if (isSqliteBusyError(err)) sawBusy = true
    }
    if (sawBusy) {
      if (knownMainConversations.has(cid)) return { status: 'main', reason: 'cached-main' }
      return { status: 'unknown', reason: 'sqlite-busy' }
    }
    if (foundRow) rememberKnownMain(cid)
    return { status: 'main', reason: foundRow ? 'db-main' : 'db-not-found' }
  } catch (err) {
    if (isSqliteBusyError(err)) {
      if (knownMainConversations.has(cid)) return { status: 'main', reason: 'cached-main' }
      return { status: 'unknown', reason: 'sqlite-busy' }
    }
    return { status: 'main', reason: 'db-open-fallback' }
  } finally {
    try { if (db) db.close() } catch { /* ignore */ }
  }
}

export function isSubagentInSummariesDb(conversationId, dbPath) {
  return classifySubagentInSummariesDb(conversationId, dbPath).status === 'subagent'
}

export function classifySubagentSession(payload, cfg = {}) {
  try {
    if (isSubagentPayload(payload)) return { status: 'subagent', reason: 'payload' }
    const cid = payload && (payload.conversationId || payload.conversation_id || payload.sessionId)
    if (!cid) return { status: 'main', reason: 'no-id' }
    const busyMs = typeof cfg?.sqliteBusyTimeoutMs === 'number' ? cfg.sqliteBusyTimeoutMs : 1500
    return classifySubagentInSummariesDb(cid, resolveSummariesDbPath(cfg), busyMs)
  } catch {
    return { status: 'main', reason: 'error-fallback' }
  }
}

export function isSubagentSession(payload, cfg = {}) {
  return classifySubagentSession(payload, cfg).status === 'subagent'
}

/**
 * 默认开启（仅 cfg.subagentPromptFilter === false 时关闭）。
 * 除确认子代理外，若 SQLite 持续锁死返回 `unknown`（且非已验证主会话），采取安全不注入，
 * 避免锁竞争窗口误把私人记忆灌进子代理。
 */
export function shouldSkipSubagentPrompt(payload, cfg = {}) {
  try {
    if (cfg && cfg.subagentPromptFilter === false) return false
    const verdict = classifySubagentSession(payload, cfg)
    return verdict.status === 'subagent' || verdict.status === 'unknown'
  } catch {
    return false
  }
}
