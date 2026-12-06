import { createHash, randomUUID } from 'node:crypto'
import {
  appendFileSync,
  closeSync,
  existsSync,
  fsyncSync,
  mkdirSync,
  openSync,
  readFileSync,
  renameSync,
  unlinkSync,
  writeFileSync,
} from 'node:fs'
import { dirname } from 'node:path'
import { statePaths } from './config.mjs'

export function ensureParent(file) {
  mkdirSync(dirname(file), { recursive: true })
}

export function readJson(file, fallback) {
  try {
    if (!existsSync(file)) return fallback
    const raw = readFileSync(file, 'utf8')
    if (!raw.trim()) return fallback
    return JSON.parse(raw)
  } catch {
    return fallback
  }
}

export function writeJsonAtomic(file, obj) {
  ensureParent(file)
  const tmp = `${file}.${process.pid}.${randomUUID()}.tmp`
  writeFileSync(tmp, JSON.stringify(obj, null, 2) + '\n', 'utf8')
  try {
    const fd = openSync(tmp, 'r+')
    try { fsyncSync(fd) } finally { closeSync(fd) }
  } catch { /* ignore fsync failure on restricted fs */ }
  renameSync(tmp, file)
}

export function writeOnceJson(file, obj) {
  ensureParent(file)
  if (existsSync(file)) return false
  const tmp = `${file}.${process.pid}.${randomUUID()}.tmp`
  try {
    writeFileSync(tmp, JSON.stringify(obj, null, 2) + '\n', { flag: 'wx', mode: 0o600 })
    if (!existsSync(file)) {
      renameSync(tmp, file)
      return true
    }
    return false
  } catch (e) {
    if (e && e.code === 'EEXIST') return false
    throw e
  } finally {
    try { if (existsSync(tmp)) unlinkSync(tmp) } catch { /* ignore */ }
  }
}

/**
 * Append sanitized diagnostics without ever logging internal tokens or full snapshot bodies.
 */
export function logDiag(cfg, event, fields = {}) {
  try {
    const { logFile } = statePaths(cfg)
    ensureParent(logFile)
    const clean = { at: new Date().toISOString(), event }
    for (const [k, v] of Object.entries(fields)) {
      if (/token|secret|snapshot|body|text/i.test(k) && typeof v === 'string' && v.length > 120) {
        clean[k] = `[redacted:${v.length}chars]`
      } else {
        clean[k] = v
      }
    }
    appendFileSync(logFile, JSON.stringify(clean) + '\n', 'utf8')
  } catch { /* diagnostics must never crash host */ }
}

/**
 * Simple cooperative file lock for short read-modify-write cycles across hook processes & callback server.
 */
export async function withFileLock(file, fn, { timeoutMs = 2000 } = {}) {
  const lockFile = `${file}.lock`
  ensureParent(lockFile)
  const deadline = Date.now() + timeoutMs
  let acquired = false
  while (!acquired) {
    try {
      const fd = openSync(lockFile, 'wx')
      try { writeFileSync(fd, `${process.pid}\n`) } finally { closeSync(fd) }
      acquired = true
    } catch (e) {
      if (e && e.code !== 'EEXIST') break
      if (Date.now() > deadline) {
        // Stale lock recovery (>5s old)
        try { unlinkSync(lockFile) } catch { /* ignore */ }
        break
      }
      await new Promise((r) => setTimeout(r, 15))
    }
  }
  try {
    return await fn()
  } finally {
    if (acquired) {
      try { unlinkSync(lockFile) } catch { /* ignore */ }
    }
  }
}

export function defaultWakeState() {
  return {
    items: [],
    seen: [], // array of { eventId, stage, sessionId, at }
  }
}

export function defaultTurnsState() {
  return {
    sessions: {}, // sessionId -> { registeredAt, activeTurn, activeUpdatedAt, invocationNum, acc: { steps, toolCalls, toolFails, startedAt }, flushedTurns: [] }
  }
}

export function hashObject(v) {
  return createHash('sha256').update(JSON.stringify(v)).digest('hex').slice(0, 16)
}
