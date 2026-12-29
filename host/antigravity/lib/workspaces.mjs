/**
 * Antigravity 宿主插件：采集本机 Antigravity 前端显示的真实工作区与会话列表。
 *
 * 读取 ~/.gemini/antigravity/conversation_summaries.db 的 conversation_summaries 表：
 *   - 过滤掉子代理（parent_conversation_id != ''）和已终止会话（killed != 0）
 *   - 直接使用 title（与 Antigravity 前端侧栏一致）和 last_modified_time
 *   - 解码 workspace_uris 中的 file:/// URI 为可读工作区路径
 */
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'

function decodeWorkspaceUri(uri) {
  const s = String(uri || '').trim()
  if (!s) return ''
  if (s.startsWith('file:///')) {
    try {
      let decoded = decodeURIComponent(s.slice('file:///'.length))
      if (/^[a-zA-Z]:\//.test(decoded)) {
        decoded = decoded[0].toUpperCase() + decoded.slice(1).replace(/\//g, '\\')
      }
      return decoded
    } catch {
      return s
    }
  }
  return s
}

function workspaceName(wsPath) {
  const clean = String(wsPath || '').replace(/[\\/]+$/, '')
  if (!clean) return '未分组工作区'
  return path.basename(clean) || clean
}

function parseTimestampMs(raw) {
  if (typeof raw === 'number' && Number.isFinite(raw)) return raw
  const ms = Date.parse(String(raw || ''))
  return Number.isFinite(ms) ? ms : 0
}

export function collectAntigravityWorkspaces() {
  const dbPath = process.env.ANTIGRAVITY_SUMMARIES_DB
    || path.join(os.homedir(), '.gemini', 'antigravity', 'conversation_summaries.db')
  if (!fs.existsSync(dbPath)) return []

  const db = new DatabaseSync(dbPath, { readOnly: true })
  try {
    // 排除所有已归档会话（conversations_fts.archived != 0）
    const archivedIds = new Set()
    try {
      const archRows = db.prepare(`
        SELECT DISTINCT conversation_id FROM conversations_fts WHERE COALESCE(archived, 0) != 0
      `).all()
      for (const a of archRows) {
        if (a.conversation_id) archivedIds.add(String(a.conversation_id).trim())
      }
    } catch { /* 表不存在时忽略 */ }

    const rows = db.prepare(`
      SELECT conversation_id, title, workspace_uris, last_modified_time, last_user_input_time
      FROM conversation_summaries
      WHERE COALESCE(parent_conversation_id, '') = '' AND COALESCE(killed, 0) = 0
      ORDER BY last_modified_time DESC
      LIMIT 300
    `).all()

    const byWs = new Map()
    const ensureGroup = (wsPath, updatedAt = 0) => {
      const key = wsPath.toLowerCase()
      let group = byWs.get(key)
      if (!group) {
        group = {
          path: wsPath,
          name: workspaceName(wsPath),
          updatedAt: 0,
          sessions: [],
        }
        byWs.set(key, group)
      }
      if (updatedAt > group.updatedAt) group.updatedAt = updatedAt
      return group
    }

    for (const r of rows) {
      const sid = String(r.conversation_id || '').trim()
      if (!sid) continue
      let wsPath = ''
      try {
        const uris = JSON.parse(String(r.workspace_uris || '[]'))
        if (Array.isArray(uris) && uris.length > 0) {
          wsPath = decodeWorkspaceUri(uris[0])
        }
      } catch { /* ignore */ }
      if (!wsPath) wsPath = '未分组工作区'

      const updatedAt = parseTimestampMs(r.last_modified_time) || parseTimestampMs(r.last_user_input_time)
      const createdAt = parseTimestampMs(r.last_user_input_time) || updatedAt

      // 已归档会话不列入会话列表，但若其工作区目录仍存在（且非内部临时 worktree），保留 0 会话工作区供界面展示
      if (archivedIds.has(sid)) {
        const isInternalWorktree = wsPath.replace(/\\/g, '/').toLowerCase().includes('/.gemini/antigravity/worktrees/')
        if (wsPath !== '未分组工作区' && !isInternalWorktree && fs.existsSync(wsPath)) {
          ensureGroup(wsPath, 0)
        }
        continue
      }

      const title = String(r.title || '').trim() || sid
      const group = ensureGroup(wsPath, updatedAt)
      group.sessions.push({
        sessionId: sid,
        title,
        createdAt,
        updatedAt,
      })
    }

    const workspaces = [...byWs.values()]
    for (const ws of workspaces) {
      ws.sessions.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
    }
    workspaces.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
    return workspaces
  } finally {
    db.close()
  }
}
