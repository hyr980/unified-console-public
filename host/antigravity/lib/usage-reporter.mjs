/**
 * Antigravity native offline usage & context snapshot reporter.
 *
 * Native data source: `~/.gemini/antigravity/conversations/*.db` (read-only).
 * Formula (verified against native DBs):
 *   - `gen_metadata.data` protobuf: `top.1` -> `m1.4` (usage) -> `usage.2` (input) + `usage.5` (cacheRead) + `usage.3` (output).
 *   - `thinking` / `response` are already included in `output`, never double-counted.
 *   - Date bucket: `steps.metadata` protobuf field 1 (`google.protobuf.Timestamp`: field 1 seconds + field 2 nanos) for the same `idx`; falls back to file mtime if missing.
 *   - Subagent conversations have independent `.db` files and are included automatically.
 */

import { existsSync, readdirSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { DEFAULT_CONVERSATIONS_DIR, readContextUsage } from './ctx-usage.mjs'
import {
  loadUsageCache,
  mapToSortedPerDay,
  postContextSnapshot,
  postUsageReport,
  saveUsageCache,
  toLocalIsoDate,
} from '../../../shared/usage-client.mjs'

const CACHE_VERSION = 1

function readVarint(buf, i) {
  let v = 0
  let shift = 0
  while (i < buf.length) {
    const b = buf[i++]
    v += (b & 0x7f) * (2 ** shift)
    if (!(b & 0x80)) return [v, i]
    shift += 7
    if (shift > 63) break
  }
  throw new Error('varint-too-long')
}

function parsePbMap(buf) {
  const fields = new Map()
  if (!Buffer.isBuffer(buf) || !buf.length) return fields
  let i = 0
  while (i < buf.length) {
    let key
    try { [key, i] = readVarint(buf, i) } catch { break }
    const fn = Math.floor(key / 8)
    const wt = key % 8
    if (fn <= 0) break
    if (!fields.has(fn)) fields.set(fn, [])
    try {
      if (wt === 0) {
        let v
        ;[v, i] = readVarint(buf, i)
        fields.get(fn).push(v)
      } else if (wt === 2) {
        let len
        ;[len, i] = readVarint(buf, i)
        if (len < 0 || i + len > buf.length) break
        fields.get(fn).push(buf.subarray(i, i + len))
        i += len
      } else if (wt === 5) {
        if (i + 4 > buf.length) break
        fields.get(fn).push(buf.subarray(i, i + 4))
        i += 4
      } else if (wt === 1) {
        if (i + 8 > buf.length) break
        fields.get(fn).push(buf.subarray(i, i + 8))
        i += 8
      } else {
        break
      }
    } catch { break }
  }
  return fields
}

/** Extract `usage.2 + usage.5 + usage.3` (input + cacheRead + output) from a `gen_metadata.data` BLOB. */
export function parseGenTotalTokens(data) {
  if (!data) return 0
  const buf = Buffer.isBuffer(data) ? data : Buffer.from(data)
  const top = parsePbMap(buf)
  if (!top.has(1)) return 0
  const m1 = parsePbMap(top.get(1)[0])
  if (!m1.has(4)) return 0
  const usage = parsePbMap(m1.get(4)[0])
  const input = Number(usage.get(2)?.[0] || 0)
  const output = Number(usage.get(3)?.[0] || 0)
  const cacheRead = Number(usage.get(5)?.[0] || 0)
  const total = input + cacheRead + output
  return Number.isFinite(total) && total > 0 ? total : 0
}

/** Extract Timestamp ms from `steps.metadata` BLOB (field 1 -> `{ 1: seconds, 2: nanos }`). */
export function parseStepMetadataTimeMs(metadata) {
  if (!metadata) return null
  const buf = Buffer.isBuffer(metadata) ? metadata : Buffer.from(metadata)
  const top = parsePbMap(buf)
  if (!top.has(1)) return null
  const ts = parsePbMap(top.get(1)[0])
  const seconds = Number(ts.get(1)?.[0] || 0)
  if (!Number.isFinite(seconds) || seconds <= 0) return null
  const nanos = Number(ts.get(2)?.[0] || 0)
  return Math.round(seconds * 1000 + (Number.isFinite(nanos) ? nanos / 1e6 : 0))
}

function scanConversationDb(filePath, fallbackMtimeMs) {
  let db = null
  let totalTokens = 0
  const perDayObj = {}
  try {
    db = new DatabaseSync(filePath, { readOnly: true })
    let rows
    try {
      rows = db
        .prepare('SELECT g.idx, g.data, s.metadata FROM gen_metadata g LEFT JOIN steps s ON s.idx = g.idx')
        .all()
    } catch {
      rows = db.prepare('SELECT idx, data, NULL AS metadata FROM gen_metadata').all()
    }
    for (const r of rows) {
      const tokens = parseGenTotalTokens(r?.data)
      if (tokens <= 0) continue
      totalTokens += tokens
      const ms = parseStepMetadataTimeMs(r?.metadata) ?? fallbackMtimeMs
      const day = toLocalIsoDate(ms)
      if (day) perDayObj[day] = (perDayObj[day] || 0) + tokens
    }
    return { ok: true, totalTokens, perDay: perDayObj }
  } catch {
    return { ok: false, totalTokens: 0, perDay: {} }
  } finally {
    try { if (db) db.close() } catch { /* ignore */ }
  }
}

/**
 * Scan all Antigravity native `.db` conversation files with mtime/size incremental cache.
 * Pure offline native reader — never touches network or third-party plugin files.
 */
export function collectAntigravityUsage(opts = {}) {
  const dir = opts.conversationsDir || DEFAULT_CONVERSATIONS_DIR
  const agentId = String(opts.agentId || 'antigravity').trim() || 'antigravity'
  const cacheFile = opts.cacheFile || ''
  const cache = cacheFile ? loadUsageCache(cacheFile, CACHE_VERSION) : { version: CACHE_VERSION, files: {} }
  const nextFiles = {}

  if (existsSync(dir)) {
    let entries = []
    try { entries = readdirSync(dir) } catch { entries = [] }
    for (const name of entries) {
      if (!name.endsWith('.db')) continue
      const full = join(dir, name)
      let st
      try { st = statSync(full) } catch { continue }
      if (!st.isFile()) continue
      const sig = `${Math.floor(st.mtimeMs)}:${st.size}`
      const prev = cache.files[name]
      if (prev && prev.sig === sig && typeof prev.totalTokens === 'number' && prev.perDay) {
        nextFiles[name] = prev
        continue
      }
      const scanned = scanConversationDb(full, st.mtimeMs)
      if (scanned.ok) {
        nextFiles[name] = { sig, totalTokens: scanned.totalTokens, perDay: scanned.perDay }
      } else if (prev) {
        nextFiles[name] = prev
      }
    }
  }

  if (cacheFile) {
    saveUsageCache(cacheFile, { version: CACHE_VERSION, files: nextFiles })
  }

  let totalTokens = 0
  const dayMap = new Map()
  for (const entry of Object.values(nextFiles)) {
    totalTokens += Number(entry.totalTokens || 0)
    for (const [date, tokens] of Object.entries(entry.perDay || {})) {
      dayMap.set(date, (dayMap.get(date) || 0) + Number(tokens || 0))
    }
  }

  return {
    agentId,
    totalTokens,
    perDay: mapToSortedPerDay(dayMap),
  }
}

export async function reportAntigravityUsage(cfg, opts = {}) {
  if (!cfg || !cfg.officeUrl) return { ok: false, skipped: true }
  const report = collectAntigravityUsage({
    agentId: cfg.agentId || 'antigravity',
    conversationsDir: opts.conversationsDir || cfg.conversationsDir || undefined,
    cacheFile: opts.cacheFile || (cfg.stateDir ? join(cfg.stateDir, 'usage-cache.json') : ''),
  })
  return postUsageReport(cfg.officeUrl, report, opts)
}

export async function reportAntigravityContext(cfg, sessionId, opts = {}) {
  if (!cfg || !cfg.officeUrl || !sessionId) return { ok: false, skipped: true }
  const usage = opts.usage ?? readContextUsage(sessionId, {
    conversationsDir: opts.conversationsDir || cfg.conversationsDir || undefined,
  })
  if (!usage) return { ok: false, skipped: true }
  return postContextSnapshot(cfg.officeUrl, {
    sessionId,
    agentId: cfg.agentId || 'antigravity',
    used: usage.usedTokens,
    window: usage.contextWindow,
    timestampMs: Date.now(),
  }, opts)
}
