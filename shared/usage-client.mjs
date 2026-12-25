/**
 * Shared helper for host plugins to report offline native token usage
 * and live session context-window snapshots to UC (`console-office`).
 *
 * - Zero third-party dependencies.
 * - All network / disk errors are swallowed by callers or returned as `{ ok: false }`,
 *   never throwing into host hot paths.
 */

import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'

function resolveInternalToken(opts = {}) {
  const explicit = String(opts.internalToken || process.env.CONSOLE_INTERNAL_TOKEN || '').trim()
  if (explicit) return explicit
  const candidates = []
  const pushRoot = (root) => {
    const r = String(root || '').trim()
    if (!r) return
    candidates.push(join(r, 'control', 'internal.token'))
    candidates.push(join(r, 'internal-token'))
  }
  if (opts.dataRoot) pushRoot(opts.dataRoot)
  if (process.env.CONSOLE_DATA_ROOT) pushRoot(process.env.CONSOLE_DATA_ROOT)
  try {
    const repoRoot = dirname(dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')))
    pushRoot(join(repoRoot, 'local', 'data'))
  } catch { /* ignore */ }
  for (const p of candidates) {
    try {
      if (existsSync(p)) {
        const tok = readFileSync(p, 'utf8').trim()
        if (tok) return tok
      }
    } catch { /* ignore */ }
  }
  return ''
}

/** Convert epoch milliseconds to local-timezone `YYYY-MM-DD`. */
export function toLocalIsoDate(ms) {
  const n = Number(ms)
  if (!Number.isFinite(n) || n <= 0) return null
  const d = new Date(n)
  if (Number.isNaN(d.getTime())) return null
  const y = d.getFullYear()
  if (y < 2000 || y > 2100) return null
  const m = String(d.getMonth() + 1).padStart(2, '0')
  const day = String(d.getDate()).padStart(2, '0')
  return `${y}-${m}-${day}`
}

/** Normalize an ISO timestamp string or epoch (s / ms) into epoch ms. */
export function parseTimestampMs(raw) {
  if (typeof raw === 'number' && Number.isFinite(raw) && raw > 0) {
    return raw < 1e12 ? Math.round(raw * 1000) : Math.round(raw)
  }
  if (typeof raw === 'string' && raw.trim()) {
    const s = raw.trim()
    if (/^\d+(\.\d+)?$/.test(s)) {
      const n = Number(s)
      if (Number.isFinite(n) && n > 0) {
        return n < 1e12 ? Math.round(n * 1000) : Math.round(n)
      }
    }
    const parsed = Date.parse(s)
    if (Number.isFinite(parsed) && parsed > 0) return parsed
  }
  return null
}

/** Read a JSON cache file safely. */
export function loadUsageCache(cacheFile, expectedVersion = 1) {
  try {
    if (!cacheFile || !existsSync(cacheFile)) {
      return { version: expectedVersion, files: {} }
    }
    const raw = readFileSync(cacheFile, 'utf8')
    const parsed = JSON.parse(raw)
    if (!parsed || parsed.version !== expectedVersion || typeof parsed.files !== 'object' || !parsed.files) {
      return { version: expectedVersion, files: {} }
    }
    return parsed
  } catch {
    return { version: expectedVersion, files: {} }
  }
}

/** Write a JSON cache file atomically; swallows I/O errors. */
export function saveUsageCache(cacheFile, data) {
  try {
    if (!cacheFile) return false
    mkdirSync(dirname(cacheFile), { recursive: true })
    const tmp = `${cacheFile}.${process.pid}.${Date.now()}.tmp`
    writeFileSync(tmp, JSON.stringify(data), 'utf8')
    renameSync(tmp, cacheFile)
    return true
  } catch {
    return false
  }
}

/** Aggregate per-day token map into sorted `[{ date, tokens }]` array. */
export function mapToSortedPerDay(dayMap) {
  const entries = []
  for (const [date, tokens] of dayMap.entries()) {
    const t = Math.max(0, Math.round(Number(tokens) || 0))
    if (t > 0 && /^\d{4}-\d{2}-\d{2}$/.test(date)) {
      entries.push({ date, tokens: t })
    }
  }
  entries.sort((a, b) => a.date.localeCompare(b.date))
  return entries
}

/** POST slim usage report `{ agentId, totalTokens, perDay }` to `console-office /api/usage`. */
export async function postUsageReport(officeUrl, report, opts = {}) {
  const base = String(officeUrl || '').replace(/\/+$/, '')
  if (!base || !report || !report.agentId) return { ok: false, skipped: true }
  const fetchFn = opts.fetchImpl || globalThis.fetch
  const timeoutMs = Number(opts.timeoutMs) || 3000
  const payload = {
    agentId: String(report.agentId).trim(),
    totalTokens: Math.max(0, Math.round(Number(report.totalTokens) || 0)),
    perDay: Array.isArray(report.perDay) ? report.perDay : [],
    updatedAtMs: Number(report.updatedAtMs) || Date.now(),
  }
  const internalToken = resolveInternalToken(opts)
  const headers = { 'content-type': 'application/json' }
  if (internalToken) headers['x-console-internal'] = internalToken
  try {
    const r = await fetchFn(`${base}/api/usage`, {
      method: 'POST',
      headers,
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(timeoutMs),
    })
    return { ok: Boolean(r && r.ok), status: r ? r.status : 0 }
  } catch (e) {
    return { ok: false, error: String((e && e.message) || e) }
  }
}

/** POST session context snapshot to `console-office /api/context`. */
export async function postContextSnapshot(officeUrl, snap, opts = {}) {
  const base = String(officeUrl || '').replace(/\/+$/, '')
  const sessionId = String(snap?.sessionId || '').trim()
  const used = Number(snap?.used)
  const win = Number(snap?.window)
  if (!base || !sessionId || !Number.isFinite(used) || used < 0 || !Number.isFinite(win) || win <= 0) {
    return { ok: false, skipped: true }
  }
  const fetchFn = opts.fetchImpl || globalThis.fetch
  const timeoutMs = Number(opts.timeoutMs) || 1500
  const ratio = Math.min(1, Math.max(0, used / win))
  const payload = {
    sessionId,
    ...(snap.agentId ? { agentId: String(snap.agentId).trim() } : {}),
    used: Math.round(used),
    window: Math.round(win),
    ratio,
    timestampMs: Number(snap.timestampMs) || Date.now(),
  }
  const internalToken = resolveInternalToken(opts)
  const headers = { 'content-type': 'application/json' }
  if (internalToken) headers['x-console-internal'] = internalToken
  try {
    const r = await fetchFn(`${base}/api/context`, {
      method: 'POST',
      headers,
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(timeoutMs),
    })
    return { ok: Boolean(r && r.ok), status: r ? r.status : 0 }
  } catch (e) {
    return { ok: false, error: String((e && e.message) || e) }
  }
}
