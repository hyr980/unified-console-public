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
  if (typeof payload.delegationDepth === 'number' && payload.delegationDepth > 0) return true
  return false
}

export function isSubagentInSummariesDb(conversationId, dbPath) {
  const cid = String(conversationId || '').trim()
  if (!cid || !dbPath || !existsSync(dbPath)) return false
  let db = null
  try {
    db = new DatabaseSync(dbPath, { readOnly: true })
    try {
      const row = db
        .prepare("SELECT COALESCE(parent_conversation_id, '') AS parent FROM conversation_summaries WHERE conversation_id = ? LIMIT 1")
        .get(cid)
      if (row && String(row.parent || '').trim() !== '') return true
    } catch { /* 表或列不存在时降级跳过 */ }
    try {
      const parentRow = db
        .prepare('SELECT 1 AS hit FROM conversation_parents WHERE conversation_id = ? LIMIT 1')
        .get(cid)
      if (parentRow) return true
    } catch { /* 表不存在时降级跳过 */ }
    return false
  } catch {
    return false
  } finally {
    try { if (db) db.close() } catch { /* ignore */ }
  }
}

export function isSubagentSession(payload, cfg = {}) {
  try {
    if (isSubagentPayload(payload)) return true
    const cid = payload && (payload.conversationId || payload.conversation_id || payload.sessionId)
    if (!cid) return false
    return isSubagentInSummariesDb(cid, resolveSummariesDbPath(cfg))
  } catch {
    return false
  }
}

/** 默认开启（仅 cfg.subagentPromptFilter === false 时关闭）。 */
export function shouldSkipSubagentPrompt(payload, cfg = {}) {
  try {
    if (cfg && cfg.subagentPromptFilter === false) return false
    return isSubagentSession(payload, cfg)
  } catch {
    return false
  }
}
