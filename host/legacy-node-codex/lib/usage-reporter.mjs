/**
 * Codex native offline usage & context snapshot reporter.
 *
 * Native data source: `$CODEX_HOME/sessions/` and `$CODEX_HOME/archived_sessions/` rollout `*.jsonl`.
 * Formula (verified against native rollouts):
 *   - Total: deduplicate across resumed files by `session_meta.id`, take max `info.total_token_usage.total_tokens` per session, then sum.
 *   - Per-day: sort `token_count` events within each session by timestamp, attribute `max(0, cur - prev)` delta to event local date (`YYYY-MM-DD`).
 *   - `input_tokens` already includes `cached_input_tokens`; `output_tokens` already includes `reasoning_output_tokens`; quota fields are ignored.
 *   - Subagent sessions are independent rollout files and are included automatically.
 */

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, relative } from 'node:path'
import zlib from 'node:zlib'
import { readContextUsage } from './bili-auto.mjs'
import { splitZstdFrames } from '../../plugin/lib/usage-reporter.mjs'
import {
  loadUsageCache,
  mapToSortedPerDay,
  parseTimestampMs,
  postContextSnapshot,
  postUsageReport,
  saveUsageCache,
  toLocalIsoDate,
} from '../../../shared/usage-client.mjs'

const CACHE_VERSION = 1

export function resolveCodexHome(codexHome) {
  return codexHome || process.env.CODEX_HOME || join(homedir(), '.codex')
}

function listRolloutFiles(rootDir) {
  const out = []
  const stack = [rootDir]
  while (stack.length) {
    const dir = stack.pop()
    if (!dir || !existsSync(dir)) continue
    let entries = []
    try { entries = readdirSync(dir, { withFileTypes: true }) } catch { continue }
    for (const ent of entries) {
      const full = join(dir, ent.name)
      if (ent.isDirectory()) {
        stack.push(full)
      } else if (
        ent.isFile() &&
        (ent.name.endsWith('.jsonl') || ent.name.endsWith('.jsonl.zst') || ent.name.endsWith('.jsonl.zstd'))
      ) {
        out.push(full)
      }
    }
  }
  return out
}

/**
 * Parse one rollout `.jsonl` file into compact per-day event checkpoints:
 * `{ sessionId, maxTotal, dayMax: [[date, maxTotalOnThatDay], ...] }`.
 * Storing only the monotonically rising `(date, maxTotal)` boundary per day keeps cache tiny
 * while allowing exact cross-file session deduplication and exact daily delta calculation.
 */
function readRolloutText(filePath) {
  if (filePath.endsWith('.zst') || filePath.endsWith('.zstd')) {
    const buf = readFileSync(filePath)
    const ranges = splitZstdFrames(buf)
    if (ranges.length > 0) {
      const chunks = []
      for (const [start, end] of ranges) {
        try {
          chunks.push(zlib.zstdDecompressSync(buf.subarray(start, end)).toString('utf8'))
        } catch {
          // skip truncated trailing frame
        }
      }
      return chunks.join('\n')
    }
    return zlib.zstdDecompressSync(buf).toString('utf8')
  }
  return readFileSync(filePath, 'utf8')
}

export function parseRolloutFile(filePath, relKey, fallbackMtimeMs) {
  let raw = ''
  try {
    raw = readRolloutText(filePath)
  } catch {
    return null
  }
  let sessionId = ''
  let maxTotal = 0
  const dayMaxMap = new Map()
  const lines = raw.split(/\r?\n/)
  for (const line of lines) {
    if (!line || (line[0] !== '{' && !line.trimStart().startsWith('{'))) continue
    let ev
    try { ev = JSON.parse(line) } catch { continue }
    if (!sessionId && ev.type === 'session_meta') {
      const id = ev.payload?.id || ev.id
      if (typeof id === 'string' && id.trim()) sessionId = id.trim()
    }
    if (ev.payload?.type !== 'token_count' || !ev.payload.info) continue
    const total = Number(ev.payload.info?.total_token_usage?.total_tokens)
    if (!Number.isFinite(total) || total <= 0) continue
    if (total > maxTotal) maxTotal = total
    const tsMs = parseTimestampMs(ev.timestamp ?? ev.payload?.timestamp ?? ev.time) ?? fallbackMtimeMs
    const date = toLocalIsoDate(tsMs)
    if (date) {
      const prev = dayMaxMap.get(date) || 0
      if (total > prev) dayMaxMap.set(date, total)
    }
  }
  const dayPoints = Array.from(dayMaxMap.entries()).sort((a, b) => a[0].localeCompare(b[0]))
  return {
    sessionId: sessionId || relKey,
    maxTotal,
    dayPoints,
  }
}

/**
 * Scan Codex `sessions/` and `archived_sessions/` with incremental mtime/size cache.
 */
export function collectCodexUsage(opts = {}) {
  const codexHome = resolveCodexHome(opts.codexHome)
  const agentId = String(opts.agentId || 'codex').trim() || 'codex'
  const cacheFile = opts.cacheFile || ''
  const cache = cacheFile ? loadUsageCache(cacheFile, CACHE_VERSION) : { version: CACHE_VERSION, files: {} }
  const nextFiles = {}

  const roots = [join(codexHome, 'sessions'), join(codexHome, 'archived_sessions')]
  for (const root of roots) {
    for (const full of listRolloutFiles(root)) {
      const relKey = relative(codexHome, full).replace(/\\/g, '/')
      let st
      try { st = statSync(full) } catch { continue }
      const sig = `${Math.floor(st.mtimeMs)}:${st.size}`
      const prev = cache.files[relKey]
      if (prev && prev.sig === sig && typeof prev.maxTotal === 'number' && Array.isArray(prev.dayPoints)) {
        nextFiles[relKey] = prev
        continue
      }
      const parsed = parseRolloutFile(full, relKey, st.mtimeMs)
      if (parsed) {
        nextFiles[relKey] = { sig, ...parsed }
      } else if (prev) {
        nextFiles[relKey] = prev
      }
    }
  }

  if (cacheFile) {
    saveUsageCache(cacheFile, { version: CACHE_VERSION, files: nextFiles })
  }

  // Merge by sessionId across resumed files:
  // - Session total = max(maxTotal)
  // - Per-day delta = chronological delta across merged per-day high-water marks for that session
  const bySession = new Map()
  for (const entry of Object.values(nextFiles)) {
    const sid = String(entry.sessionId || '')
    if (!sid) continue
    let s = bySession.get(sid)
    if (!s) {
      s = { maxTotal: 0, dayMax: new Map() }
      bySession.set(sid, s)
    }
    if (entry.maxTotal > s.maxTotal) s.maxTotal = entry.maxTotal
    for (const [date, val] of entry.dayPoints || []) {
      const prev = s.dayMax.get(date) || 0
      if (val > prev) s.dayMax.set(date, val)
    }
  }

  let totalTokens = 0
  const dayMap = new Map()
  for (const s of bySession.values()) {
    totalTokens += s.maxTotal
    const sortedDays = Array.from(s.dayMax.entries()).sort((a, b) => a[0].localeCompare(b[0]))
    let prevCumulative = 0
    for (const [date, cumulative] of sortedDays) {
      const delta = cumulative > prevCumulative ? cumulative - prevCumulative : 0
      if (delta > 0) {
        dayMap.set(date, (dayMap.get(date) || 0) + delta)
        prevCumulative = cumulative
      }
    }
  }

  return {
    agentId,
    totalTokens,
    perDay: mapToSortedPerDay(dayMap),
  }
}

export async function reportCodexUsage(cfg, opts = {}) {
  if (!cfg) return { ok: false, skipped: true }
  const officeUrl = opts.officeUrl || cfg.officeUrl || `http://${cfg.consoleHost || '127.0.0.1'}:${cfg.officePort || 8787}`
  const report = collectCodexUsage({
    agentId: cfg.agentId || 'codex',
    codexHome: opts.codexHome || cfg.codexHome || undefined,
    cacheFile: opts.cacheFile || (cfg.stateDir ? join(cfg.stateDir, 'codex-usage-cache.json') : ''),
  })
  return postUsageReport(officeUrl, report, opts)
}

export async function reportCodexContext(cfg, { sessionId, transcriptPath }, opts = {}) {
  if (!cfg || !sessionId || !transcriptPath) return { ok: false, skipped: true }
  let usage = null
  try {
    usage = readContextUsage(transcriptPath)
  } catch {
    usage = null
  }
  if (!usage) return { ok: false, skipped: true }
  const officeUrl = opts.officeUrl || cfg.officeUrl || `http://${cfg.consoleHost || '127.0.0.1'}:${cfg.officePort || 8787}`
  return postContextSnapshot(officeUrl, {
    sessionId,
    agentId: cfg.agentId || 'codex',
    used: usage.usedTokens,
    window: usage.contextWindow,
    timestampMs: Date.now(),
  }, opts)
}

/** Find the newest uncompressed rollout file matching `sessionId` and report its context snapshot. */
export async function reportCodexBoundContext(cfg, opts = {}) {
  if (!cfg) return { ok: false, skipped: true }
  const agentId = cfg.agentId || 'codex'
  const consoleUrl = opts.consoleUrl || cfg.consoleUrl || `http://${cfg.consoleHost || '127.0.0.1'}:${cfg.consolePort || 19395}`
  const fetchFn = opts.fetchImpl || globalThis.fetch
  let sessionId = String(opts.sessionId || '').trim()
  if (!sessionId) {
    try {
      const r = await fetchFn(`${consoleUrl.replace(/\/+$/, '')}/overview`, {
        signal: AbortSignal.timeout(2500),
      })
      if (r.ok) {
        const ov = await r.json()
        const me = Array.isArray(ov?.agents)
          ? ov.agents.find((a) => String(a?.id || '').toLowerCase() === agentId.toLowerCase())
          : null
        sessionId = String(me?.officeBinding?.sessionId || '').trim()
      }
    } catch {
      return { ok: false, skipped: true }
    }
  }
  if (!sessionId) return { ok: false, skipped: true }
  const codexHome = resolveCodexHome(opts.codexHome || cfg.codexHome)
  const candidates = []
  for (const root of [join(codexHome, 'sessions'), join(codexHome, 'archived_sessions')]) {
    for (const full of listRolloutFiles(root)) {
      if (full.endsWith('.jsonl') && full.includes(sessionId)) {
        try {
          candidates.push({ full, mtimeMs: statSync(full).mtimeMs })
        } catch { /* ignore */ }
      }
    }
  }
  if (!candidates.length) return { ok: false, skipped: true }
  candidates.sort((a, b) => b.mtimeMs - a.mtimeMs)
  return reportCodexContext(cfg, { sessionId, transcriptPath: candidates[0].full }, opts)
}
