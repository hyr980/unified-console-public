/**
 * DSH 宿主插件：采集本机 DSH 前端显示的真实工作区与会话列表。
 *
 * 读取 ~/.dsh/sessions/<wsDir>/<sessionId>/session.v4.jsonl.zstd（多帧 zstd）：
 *   - 跳过子代理（origin === 'subagent' 或有 parentSession）和已归档会话
 *   - 标题取最后一条 `session/title` 事件（与 DSH 前端侧栏完全一致），无标题则回退首条用户消息
 *   - 按文件 mtime + size 缓存解析结果，重复查询毫秒级返回
 */
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import zlib from 'node:zlib'

const frameCache = new Map() // filePath -> { mtimeMs, size, info }

function workspaceName(wsPath) {
  const clean = String(wsPath || '').replace(/[\\/]+$/, '')
  if (!clean) return '未分组工作区'
  const base = path.basename(clean)
  return base || clean
}

function parseDshSessionFile(filePath, fallbackId) {
  let st
  try { st = fs.statSync(filePath) } catch { return null }
  const cached = frameCache.get(filePath)
  if (cached && cached.mtimeMs === st.mtimeMs && cached.size === st.size) {
    return cached.info
  }
  let raw
  try { raw = fs.readFileSync(filePath) } catch { return null }

  const offsets = []
  for (let i = 0; i <= raw.length - 4; i++) {
    if (raw[i] === 0x28 && raw[i + 1] === 0xb5 && raw[i + 2] === 0x2f && raw[i + 3] === 0xfd) {
      offsets.push(i)
    }
  }
  if (!offsets.length) return null

  let meta = null
  let title = ''
  let fallbackTitle = ''

  // 第 0 帧：会话头元数据
  try {
    const f0 = zlib.zstdDecompressSync(raw.subarray(offsets[0], offsets[1] || raw.length)).toString('utf8')
    const firstLine = f0.split('\n').find(Boolean)
    if (firstLine) meta = JSON.parse(firstLine)
  } catch { return null }

  if (!meta || meta.origin === 'subagent' || meta.parentSession || meta.archived) {
    frameCache.set(filePath, { mtimeMs: st.mtimeMs, size: st.size, info: null })
    return null
  }

  // 扫描前若干帧与尾部若干帧寻找最新的 session/title（避免超大文件全帧解压耗时）
  const scanIndices = new Set()
  const headCount = Math.min(offsets.length, 40)
  for (let i = 1; i < headCount; i++) scanIndices.add(i)
  const tailStart = Math.max(headCount, offsets.length - 60)
  for (let i = tailStart; i < offsets.length; i++) scanIndices.add(i)

  const sorted = [...scanIndices].sort((a, b) => a - b)
  for (const idx of sorted) {
    try {
      const txt = zlib.zstdDecompressSync(raw.subarray(offsets[idx], offsets[idx + 1] || raw.length)).toString('utf8')
      for (const line of txt.split('\n')) {
        if (!line) continue
        if (line.includes('"session/title"')) {
          const j = JSON.parse(line)
          if (j.type === 'session/title' && j.data?.title) {
            title = String(j.data.title).trim()
          }
        } else if (!fallbackTitle && line.includes('"user"')) {
          const j = JSON.parse(line)
          const msg = j.data?.message || j.message
          if (msg?.role === 'user') {
            const content = Array.isArray(msg.content)
              ? msg.content.map((c) => (typeof c === 'string' ? c : c?.text || '')).join(' ')
              : String(msg.content || '')
            const clean = content.replace(/\s+/g, ' ').trim()
            if (clean) fallbackTitle = clean.slice(0, 60)
          }
        }
      }
    } catch { /* 单帧损坏跳过 */ }
  }

  const info = {
    sessionId: String(meta.id || fallbackId),
    workspace: String(meta.cwd || '').trim(),
    title: title || fallbackTitle || String(meta.id || fallbackId),
    createdAt: Number(meta.createdAt) || Math.round(st.birthtimeMs || st.mtimeMs),
    updatedAt: Math.round(st.mtimeMs),
  }
  frameCache.set(filePath, { mtimeMs: st.mtimeMs, size: st.size, info })
  return info
}

export function collectDshWorkspaces() {
  const dshRoot = path.join(os.homedir(), '.dsh')
  const sessionsRoot = process.env.DSH_SESSIONS_DIR || path.join(dshRoot, 'sessions')
  if (!fs.existsSync(sessionsRoot)) return []

  const archivedIds = new Set()
  const archiveDir = path.join(dshRoot, 'dsh-session-archive')
  try {
    if (fs.existsSync(archiveDir)) {
      for (const name of fs.readdirSync(archiveDir)) {
        const m = name.match(/session-[0-9a-zA-Z_-]{8,}/)
        if (m) archivedIds.add(m[0])
      }
    }
  } catch { /* ignore */ }
  // DSH 当前版本把已归档会话 ID 列表写在 ~/.dsh/storages/workspace.json 的 global.archivedSessionIds
  try {
    const wsStorage = path.join(dshRoot, 'storages', 'workspace.json')
    if (fs.existsSync(wsStorage)) {
      const parsed = JSON.parse(fs.readFileSync(wsStorage, 'utf8'))
      const list = parsed?.global?.archivedSessionIds
      if (Array.isArray(list)) {
        for (const id of list) {
          if (typeof id === 'string' && id.trim()) archivedIds.add(id.trim())
        }
      }
    }
  } catch { /* ignore */ }

  const byWs = new Map()
  for (const wsEnt of fs.readdirSync(sessionsRoot, { withFileTypes: true })) {
    if (!wsEnt.isDirectory()) continue
    const wsDir = path.join(sessionsRoot, wsEnt.name)
    let sessionEnts
    try { sessionEnts = fs.readdirSync(wsDir, { withFileTypes: true }) } catch { continue }
    for (const sEnt of sessionEnts) {
      if (!sEnt.isDirectory()) continue
      if (archivedIds.has(sEnt.name)) continue
      const zstdFile = path.join(wsDir, sEnt.name, 'session.v4.jsonl.zstd')
      if (!fs.existsSync(zstdFile)) continue
      const info = parseDshSessionFile(zstdFile, sEnt.name)
      if (!info || !info.workspace) continue
      const key = info.workspace.toLowerCase()
      let group = byWs.get(key)
      if (!group) {
        group = {
          path: info.workspace,
          name: workspaceName(info.workspace),
          updatedAt: 0,
          sessions: [],
        }
        byWs.set(key, group)
      }
      group.sessions.push({
        sessionId: info.sessionId,
        title: info.title,
        createdAt: info.createdAt,
        updatedAt: info.updatedAt,
      })
      if (info.updatedAt > group.updatedAt) group.updatedAt = info.updatedAt
    }
  }

  const workspaces = [...byWs.values()]
  for (const ws of workspaces) {
    ws.sessions.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
  }
  workspaces.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
  return workspaces
}
