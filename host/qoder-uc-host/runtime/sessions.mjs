// 会话与收件箱都落在包外的状态目录里：会话由钩子或会话内同步写入，唤醒由守护进程排队写入。
import { appendFileSync, existsSync, mkdirSync, readFileSync, readdirSync, writeFileSync } from 'node:fs'
import { basename, join } from 'node:path'

export const sessionFile = (cfg, id) => join(cfg.sessionsDir, `${id}.json`)
export const inboxFile = (cfg, id) => join(cfg.inboxDir, `${id}.jsonl`)

export function listSessions(cfg) {
  if (!existsSync(cfg.sessionsDir)) return []
  const out = []
  for (const f of readdirSync(cfg.sessionsDir)) {
    if (!f.endsWith('.json')) continue
    try {
      const s = JSON.parse(readFileSync(join(cfg.sessionsDir, f), 'utf8'))
      if (s && typeof s.sessionId === 'string' && s.sessionId) out.push(s)
    } catch {
      // 坏文件不影响其他会话
    }
  }
  return out.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
}

export function workspacesPayload(cfg) {
  const groups = new Map()
  for (const s of listSessions(cfg)) {
    const ws = s.workspace || '未分组工作区'
    if (!groups.has(ws)) groups.set(ws, [])
    groups.get(ws).push({
      sessionId: s.sessionId,
      title: s.title || s.sessionId,
      createdAt: s.createdAt || 0,
      updatedAt: s.updatedAt || 0,
    })
  }
  return [...groups.entries()].map(([path, sessions]) => {
    sessions.sort((a, b) => b.updatedAt - a.updatedAt)
    return { path, name: basename(path), updatedAt: sessions[0]?.updatedAt || 0, sessions }
  })
}

export function inboxLines(cfg, id) {
  const f = inboxFile(cfg, id)
  if (!existsSync(f)) return []
  return readFileSync(f, 'utf8')
    .split('\n')
    .filter(Boolean)
    .map((l) => {
      try {
        return JSON.parse(l)
      } catch {
        return {}
      }
    })
}

export function inboxHasEvent(cfg, id, eventId) {
  return inboxLines(cfg, id).some((l) => l.eventId === eventId)
}

export function appendInbox(cfg, id, entry) {
  mkdirSync(cfg.inboxDir, { recursive: true })
  appendFileSync(inboxFile(cfg, id), JSON.stringify(entry) + '\n', 'utf8')
}

export function clearInbox(cfg, id) {
  mkdirSync(cfg.inboxDir, { recursive: true })
  writeFileSync(inboxFile(cfg, id), '', 'utf8')
}

export function inboxCounts(cfg) {
  const out = {}
  for (const s of listSessions(cfg)) out[s.sessionId] = inboxLines(cfg, s.sessionId).length
  return out
}
