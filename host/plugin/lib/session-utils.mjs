/** Shared DSH session identity used by emotion reporting and Bilibili handover. */
import crypto from 'node:crypto'

export function sessionKeyOf(agentLike) {
  try {
    let a = agentLike
    if (a && typeof a === 'object' && a.agent) a = a.agent
    if (!a) return null
    if (typeof a === 'string') return a || null
    const s = a.session
    if (typeof s === 'string' && s) return s
    if (s && typeof s.id === 'string' && s.id) return s.id
    if (typeof a.sessionId === 'string' && a.sessionId) return a.sessionId
    if (typeof a.id === 'string' && a.id) return a.id
    return null
  } catch { return null }
}

/** Bilibili handover state is keyed by a stable, bounded session hash. */
export function handoverSessionKey(agentLike) {
  const id = sessionKeyOf(agentLike)
  if (!id) return null
  try { return crypto.createHash('sha1').update(String(id)).digest('hex').slice(0, 16) }
  catch { return null }
}

/** Explicit handover writes only; never infer from memory body content. */
export function isHandoverWrite(name, args) {
  const raw = String(name || '')
  const tail = raw.includes('__') ? raw.slice(raw.lastIndexOf('__') + 2) : raw
  return tail === 'memory_write' && String(args?.domain || '').trim().toLowerCase() === 'handover'
}

/** Never collect legacy maintenance and school workspace transcripts. */
export const DEFAULT_TRANSCRIPT_EXCLUDES = ['schoolforbots', 'maintenance', '维护区']

/** Old 0 stopped maintenance; do not let it silently disable workspace snapshots. */
export function workspaceSnapshotInterval(config = {}) {
  if (config.workspaceSnapshotPollMs !== undefined && config.workspaceSnapshotPollMs !== null && config.workspaceSnapshotPollMs !== '') {
    const current = Number(config.workspaceSnapshotPollMs)
    if (Number.isFinite(current) && current >= 0) return current
  }
  const legacy = Number(config.maintenancePollMs)
  return Number.isFinite(legacy) && legacy > 0 ? legacy : 60000
}
