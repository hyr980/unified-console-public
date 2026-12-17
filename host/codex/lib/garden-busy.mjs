// 2026-12-17 花园忙时插话（Codex #1518 方案 / #1521 补）：Codex 宿主「PostToolUse 同轮 additionalContext」的
// 隔离状态层 + 钩子输出（实验性，默认不开放：wake-endpoint 仍报 gardenSameTurnHook:false）。
//
// 依据：codex.exe 内嵌的钩子协议 JSON schema 含 post-tool-use.command.output →
//   hookSpecificOutput: { hookEventName: "PostToolUse", additionalContext: string }
//   （在 codex.exe 字符串里实测到该 schema；真机是否把 additionalContext 注入模型上下文尚未实测，
//    因此不声明能力、不放开生产，只在隔离测试里验证本层行为）。
//
// 同轮绑定：条目必须绑定 (threadId/session_id, turn_id)；只有同一 turn_id 的 PostToolUse 才有资格领取。
// 换轮（turn_id 变）即失效（expired，不回队列）；重复 PostToolUse 最多领取一次；租约超时 → expired。
import { createHash, randomUUID } from 'node:crypto'
import { existsSync, mkdirSync, readFileSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'

export const GARDEN_BUSY_TTL_MS = 15000

export function busyFilePath(stateDir) {
  return join(stateDir, 'garden-busy.json')
}

function readState(file) {
  try {
    if (!existsSync(file)) return { items: [] }
    const j = JSON.parse(readFileSync(file, 'utf8'))
    return j && Array.isArray(j.items) ? j : { items: [] }
  } catch {
    return { items: [] }
  }
}

function writeState(file, st) {
  mkdirSync(dirname(file), { recursive: true })
  writeFileSync(file, JSON.stringify(st, null, 2), 'utf8')
}

export function hashPromptText(text) {
  const s = String(text == null ? '' : text).trim()
  if (!s) return null
  return createHash('sha256').update(s).digest('hex').slice(0, 16)
}

/** 过期清理：hook_emitted 超租约 / queued 超 TTL → expired（绝不回 queue，防跨轮重放）。 */
export function sweepExpired(st, now = Date.now()) {
  let changed = false
  for (const it of st.items) {
    if (it.stage === 'emitted' && it.leaseUntil && now > Number(it.leaseUntil)) {
      it.stage = 'expired'; it.expiredAt = new Date(now).toISOString(); it.expiredWhy = 'lease-expired'; changed = true
    } else if (it.stage === 'queued' && it.expiresAt && now > Number(it.expiresAt)) {
      it.stage = 'expired'; it.expiredAt = new Date(now).toISOString(); it.expiredWhy = 'ttl-expired'; changed = true
    }
  }
  return changed
}

/** 忙时入队：绑定 sessionId + turnId（同轮才可领）。 */
export function enqueueGardenBusy(stateDir, { sessionId, turnId, eventId, text, now = Date.now() }) {
  const file = busyFilePath(stateDir)
  const st = readState(file)
  sweepExpired(st, now)
  if (eventId && st.items.some((x) => x.eventId === eventId && x.sessionId === sessionId && x.turnId === turnId)) {
    return { duplicate: true }
  }
  const item = {
    id: eventId || randomUUID(),
    eventId: eventId || '',
    sessionId: String(sessionId || ''),
    turnId: String(turnId || ''),
    text: String(text || ''),
    stage: 'queued',
    createdAt: new Date(now).toISOString(),
    expiresAt: now + GARDEN_BUSY_TTL_MS,
  }
  st.items.push(item)
  writeState(file, st)
  return { duplicate: false, item }
}

/**
 * PostToolUse 时按 (sessionId, turnId) 领取一条同轮条目；返回 { text } 或 null。
 * 只领 stage='queued' 且 turnId/sessionId 全等；其他均不动。
 */
export function claimGardenBusyForPostToolUse(stateDir, { sessionId, turnId, now = Date.now() }) {
  if (!sessionId || !turnId) return null
  const file = busyFilePath(stateDir)
  const st = readState(file)
  let changed = sweepExpired(st, now)
  let claimed = null
  for (const it of st.items) {
    if (claimed) break
    if (it.stage !== 'queued') continue
    if (it.sessionId !== String(sessionId) || it.turnId !== String(turnId)) continue
    it.stage = 'emitted'
    it.emittedAt = new Date(now).toISOString()
    it.leaseUntil = now + GARDEN_BUSY_TTL_MS
    changed = true
    claimed = { eventId: it.eventId, text: it.text }
  }
  if (changed) writeState(file, st)
  return claimed
}

export function listGardenBusy(stateDir) {
  const st = readState(busyFilePath(stateDir))
  return st.items
}
