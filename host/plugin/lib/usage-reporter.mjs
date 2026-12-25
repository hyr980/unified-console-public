/**
 * DSH native offline usage & context snapshot reporter.
 *
 * Native data source: `$DSH_HOME/sessions/.../session.v4.jsonl.zstd` (multi-frame zstd).
 * Rules (verified against native sessions):
 *   1. Multi-frame zstd MUST be split strictly by RFC 8878 frame structure (never brute magic scan).
 *   2. Fork inheritance dedupe: find last `session/end-seed` with `inherited === true`,
 *      set `cut = event.seq`, and only count events with `event.seq > cut`.
 *   3. Usage formula: for `assistant/message` and `compaction/summary` events, sum the 4 fields
 *      `input + output + cacheRead + cacheWrite` (do NOT rely on `totalTokens`, do NOT add `reasoningTokens`).
 *   4. Daily bucket: `event.time` (ms) in local timezone (`YYYY-MM-DD`).
 *   5. Subagent sessions are included automatically.
 */

import { existsSync, readdirSync, readFileSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { join, relative } from 'node:path'
import zlib from 'node:zlib'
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
const ZSTD_MAGIC_LE = 0xfd2fb528
const SKIPPABLE_MIN = 0x184d2a50
const SKIPPABLE_MAX = 0x184d2a5f

/**
 * Split a concatenated multi-frame zstd buffer strictly by RFC 8878 frame headers & blocks.
 * Returns array of `[start, end)` byte slices for standard zstd frames (skippable frames are skipped).
 * Incomplete trailing frame stops gracefully without throwing.
 */
export function splitZstdFrames(buf) {
  const frames = []
  if (!Buffer.isBuffer(buf) || buf.length < 4) return frames
  let pos = 0
  while (pos + 4 <= buf.length) {
    const magic = buf.readUInt32LE(pos)

    // Skippable frame: 4B magic + 4B size + payload
    if (magic >= SKIPPABLE_MIN && magic <= SKIPPABLE_MAX) {
      if (pos + 8 > buf.length) break
      const skipSize = buf.readUInt32LE(pos + 4)
      const next = pos + 8 + skipSize
      if (next > buf.length) break
      pos = next
      continue
    }

    if (magic !== ZSTD_MAGIC_LE) break

    const frameStart = pos
    pos += 4
    if (pos >= buf.length) break

    // Frame_Header_Descriptor (1 byte)
    const fhd = buf[pos++]
    const fcsFlag = (fhd >> 6) & 0x03
    const singleSegment = Boolean((fhd >> 5) & 0x01)
    const hasChecksum = Boolean((fhd >> 2) & 0x01)
    const dictIdFlag = fhd & 0x03

    // Window_Descriptor (present iff !singleSegment)
    if (!singleSegment) {
      if (pos >= buf.length) break
      pos += 1
    }

    // Dictionary_ID (0, 1, 2, or 4 bytes)
    const dictBytes = dictIdFlag === 0 ? 0 : dictIdFlag === 1 ? 1 : dictIdFlag === 2 ? 2 : 4
    if (pos + dictBytes > buf.length) break
    pos += dictBytes

    // Frame_Content_Size (0, 1, 2, 4, or 8 bytes)
    let fcsBytes = 0
    if (fcsFlag === 0) fcsBytes = singleSegment ? 1 : 0
    else if (fcsFlag === 1) fcsBytes = 2
    else if (fcsFlag === 2) fcsBytes = 4
    else fcsBytes = 8
    if (pos + fcsBytes > buf.length) break
    pos += fcsBytes

    // Data blocks
    let complete = false
    while (pos + 3 <= buf.length) {
      const b0 = buf[pos]
      const b1 = buf[pos + 1]
      const b2 = buf[pos + 2]
      pos += 3
      const blockHeader = b0 | (b1 << 8) | (b2 << 16)
      const lastBlock = Boolean(blockHeader & 1)
      const blockType = (blockHeader >> 1) & 0x03
      const blockSize = blockHeader >>> 3

      if (blockType === 3) {
        // Reserved block type — corrupted stream
        complete = false
        break
      }
      const payloadBytes = blockType === 1 ? 1 : blockSize // RLE block uses 1 byte on wire
      if (pos + payloadBytes > buf.length) {
        complete = false
        break
      }
      pos += payloadBytes
      if (lastBlock) {
        complete = true
        break
      }
    }

    if (!complete) break
    if (hasChecksum) {
      if (pos + 4 > buf.length) break
      pos += 4
    }
    frames.push([frameStart, pos])
  }
  return frames
}

/** Extract usage tokens `input + output + cacheRead + cacheWrite` from a DSH event. */
function usageTokensFromEvent(ev) {
  if (!ev || (ev.type !== 'assistant/message' && ev.type !== 'compaction/summary')) return 0
  const u = ev.data?.usage || ev.data?.message?.usage
  if (!u || typeof u !== 'object') return 0
  const input = Number(u.input ?? u.inputTokens ?? 0) || 0
  const output = Number(u.output ?? u.outputTokens ?? 0) || 0
  const cacheRead = Number(u.cacheRead ?? u.cacheReadTokens ?? 0) || 0
  const cacheWrite = Number(u.cacheWrite ?? u.cacheWriteTokens ?? 0) || 0
  const sum = input + output + cacheRead + cacheWrite
  return Number.isFinite(sum) && sum > 0 ? sum : 0
}

/** Parse one `session.v4.jsonl.zstd` buffer into `{ totalTokens, perDay }` respecting fork inheritance cut. */
export function parseDshSessionBuffer(buf, fallbackMtimeMs) {
  const frameRanges = splitZstdFrames(buf)
  const events = []
  let inheritedCutSeq = -Infinity

  for (const [start, end] of frameRanges) {
    let text
    try {
      text = zlib.zstdDecompressSync(buf.subarray(start, end)).toString('utf8')
    } catch {
      continue
    }
    for (const line of text.split(/\r?\n/)) {
      if (!line || (line[0] !== '{' && !line.trimStart().startsWith('{'))) continue
      let ev
      try { ev = JSON.parse(line) } catch { continue }
      if (
        ev.type === 'session/end-seed' &&
        (ev.data?.inherited === true || ev.inherited === true) &&
        Number.isFinite(Number(ev.seq))
      ) {
        const seq = Number(ev.seq)
        if (seq > inheritedCutSeq) inheritedCutSeq = seq
      }
      events.push(ev)
    }
  }

  let totalTokens = 0
  const perDay = {}
  for (const ev of events) {
    if (inheritedCutSeq !== -Infinity) {
      const seq = Number(ev.seq)
      if (!Number.isFinite(seq) || seq <= inheritedCutSeq) continue
    }
    const tokens = usageTokensFromEvent(ev)
    if (tokens <= 0) continue
    totalTokens += tokens
    const tsMs = parseTimestampMs(ev.time ?? ev.timestamp) ?? fallbackMtimeMs
    const date = toLocalIsoDate(tsMs)
    if (date) perDay[date] = (perDay[date] || 0) + tokens
  }
  return { totalTokens, perDay }
}

function listDshSessionFiles(sessionsRoot) {
  const out = []
  if (!sessionsRoot || !existsSync(sessionsRoot)) return out
  const stack = [sessionsRoot]
  while (stack.length) {
    const dir = stack.pop()
    let entries = []
    try { entries = readdirSync(dir, { withFileTypes: true }) } catch { continue }
    for (const ent of entries) {
      const full = join(dir, ent.name)
      if (ent.isDirectory()) {
        stack.push(full)
      } else if (ent.isFile() && ent.name === 'session.v4.jsonl.zstd') {
        out.push(full)
      }
    }
  }
  return out
}

export function resolveDshSessionsRoot(sessionsRoot) {
  if (sessionsRoot) return sessionsRoot
  const dshHome = process.env.DSH_HOME || join(homedir(), '.dsh')
  return join(dshHome, 'sessions')
}

export function collectDshUsage(opts = {}) {
  const sessionsRoot = resolveDshSessionsRoot(opts.sessionsRoot)
  const agentId = String(opts.agentId || 'fish').trim() || 'fish'
  const cacheFile = opts.cacheFile || ''
  const cache = cacheFile ? loadUsageCache(cacheFile, CACHE_VERSION) : { version: CACHE_VERSION, files: {} }
  const nextFiles = {}

  for (const full of listDshSessionFiles(sessionsRoot)) {
    const relKey = relative(sessionsRoot, full).replace(/\\/g, '/')
    let st
    try { st = statSync(full) } catch { continue }
    const sig = `${Math.floor(st.mtimeMs)}:${st.size}`
    const prev = cache.files[relKey]
    if (prev && prev.sig === sig && typeof prev.totalTokens === 'number' && prev.perDay) {
      nextFiles[relKey] = prev
      continue
    }
    try {
      const buf = readFileSync(full)
      const parsed = parseDshSessionBuffer(buf, st.mtimeMs)
      nextFiles[relKey] = { sig, totalTokens: parsed.totalTokens, perDay: parsed.perDay }
    } catch {
      if (prev) nextFiles[relKey] = prev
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

export async function reportDshUsage(officeUrl, opts = {}) {
  if (!officeUrl) return { ok: false, skipped: true }
  const report = collectDshUsage(opts)
  return postUsageReport(officeUrl, report, opts)
}

export async function reportDshContext(officeUrl, { sessionId, agentId, pressure }, opts = {}) {
  if (!officeUrl || !sessionId || !pressure) return { ok: false, skipped: true }
  const used = pressure.projectedTokens ?? pressure.pressureTokens
  const win = pressure.contextWindow
  if (!Number.isFinite(used) || used < 0 || !Number.isFinite(win) || win <= 0) {
    return { ok: false, skipped: true }
  }
  return postContextSnapshot(officeUrl, {
    sessionId,
    agentId: agentId || 'fish',
    used,
    window: win,
    timestampMs: Date.now(),
  }, opts)
}
