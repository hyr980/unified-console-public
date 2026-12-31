import { createHash, timingSafeEqual } from 'node:crypto'
import { closeSync, existsSync, openSync, readFileSync, readSync, statSync, unlinkSync } from 'node:fs'
import http from 'node:http'
import { join } from 'node:path'
import { buildToolCheckEvent, hashWorkspaceKey, renderMoodText, renderMoodInjection, stableMoodText, MOOD_CLEARED } from '../../../shared/emotion.mjs'
import { OPENING_FALLBACK } from '../../../shared/opening.mjs'
import { withSessionHint } from '../../../shared/session-hint.mjs'
import { collectAntigravityWorkspaces } from './workspaces.mjs'
import { normalizeDataRoot, snapshotFileFor, statePaths } from './config.mjs'
import { nudgeSession, queryConversationRunState } from './nudge.mjs'
// ⭐ 换会话（2026-11-22）：本宿主没有 sessionController，只能走 agentapi + project 反查
import { startNewConversation } from './switch-session.mjs'
import { BILI_AUTO_OPEN_PROMPT } from './bili-auto-handover.mjs'
// ⚠️ 连续计数与武装标记走同一个落盘模块（与 hook.mjs 共用，别各写一套）
import { bumpChain, clearArmed, getArmed } from './bili-auto-state.mjs'
import {
  defaultTurnsState,
  defaultWakeState,
  logDiag,
  readJson,
  withFileLock,
  writeJsonAtomic,
  writeOnceJson,
} from './state.mjs'

export async function httpJson(url, { method = 'GET', body, headers, timeoutMs = 4000, redirect = 'follow' } = {}) {
  const r = await fetch(url, {
    method,
    headers: {
      ...(body !== undefined ? { 'content-type': 'application/json' } : {}),
      ...(headers || {}),
    },
    body: body !== undefined ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(timeoutMs),
    redirect,
  })
  const raw = await r.text()
  let data = null
  try {
    data = raw ? JSON.parse(raw) : null
  } catch {
    data = { raw }
  }
  return { ok: r.ok, status: r.status, data }
}

const tokenCache = new Map() // scopeHash -> { token, dataRoot }

function readTokenFile(dataRoot) {
  try {
    if (!dataRoot) return ''
    const p = join(dataRoot, 'control', 'internal.token')
    if (!existsSync(p)) return ''
    return readFileSync(p, 'utf8').trim()
  } catch {
    return ''
  }
}

export async function resolveExpectedInternalToken(cfg, { force = false } = {}) {
  if (cfg.internalToken) return cfg.internalToken
  const cached = tokenCache.get(cfg.scopeHash)
  if (!force && cached && cached.token) return cached.token

  let root = ''
  try {
    const st = await httpJson(`${cfg.consoleUrl}/status`, { timeoutMs: 1200 })
    if (st.ok && st.data && st.data.dataRoot) root = String(st.data.dataRoot)
  } catch { /* fallback to configured dataRoot */ }

  const targetRoot = root || cfg.dataRoot
  const token = readTokenFile(targetRoot)
  if (token) {
    tokenCache.set(cfg.scopeHash, { token, dataRoot: targetRoot })
  }
  return token
}

function constantTimeMatch(a, b) {
  if (!a || !b) return false
  const ba = Buffer.from(String(a), 'utf8')
  const bb = Buffer.from(String(b), 'utf8')
  if (ba.length !== bb.length) return false
  return timingSafeEqual(ba, bb)
}

export async function verifyInternalRequest(cfg, req) {
  const got = String(req.headers['x-console-internal'] || '').trim()
  let expected = await resolveExpectedInternalToken(cfg)
  if (!expected) {
    return { ok: false, status: 401, code: 'internal-token-unavailable', error: '本地内部凭条不可用，拒绝未认证回调' }
  }
  if (!got) {
    return { ok: false, status: 401, code: 'internal-token-required', error: '缺少 x-console-internal 发送方凭条' }
  }
  if (!constantTimeMatch(got, expected)) {
    expected = await resolveExpectedInternalToken(cfg, { force: true })
    if (!constantTimeMatch(got, expected)) {
      return { ok: false, status: 403, code: 'invalid-internal-token', error: '发送方凭条校验失败' }
    }
  }
  return { ok: true }
}

export function isSameInstanceState(cfg, stateObj) {
  if (!stateObj || typeof stateObj !== 'object') return false
  return (
    stateObj.agentId === cfg.agentId
    && stateObj.consoleUrl === cfg.consoleUrl
    && normalizeDataRoot(stateObj.dataRoot) === normalizeDataRoot(cfg.dataRoot)
  )
}

export async function probeCallbackHost(cfg, hostPort) {
  if (!hostPort) return false
  try {
    const r = await httpJson(`http://${hostPort}/console/status`, { timeoutMs: 700 })
    return r.ok && r.data?.service === 'antigravity-console-host' && isSameInstanceState(cfg, r.data?.state)
  } catch {
    return false
  }
}

/**
 * Resolve the actual active callback host:port for this exact (agentId, consoleUrl, dataRoot) instance.
 * Returns '' if no verified matching callback endpoint is listening so hooks never overwrite fallback ports.
 */
export async function resolveEffectiveHostPort(cfg) {
  const { runtimeFile } = statePaths(cfg)

  function pushWorkspacesToConsole() {
    try {
      const workspaces = collectAntigravityWorkspaces()
      return httpJson(`${cfg.consoleUrl}/agents/${encodeURIComponent(cfg.agentId)}/workspaces`, {
        method: 'POST',
        body: { workspaces, updatedAt: Date.now() },
        timeoutMs: 3500,
      }).catch(() => {})
    } catch {
      return Promise.resolve()
    }
  }

  const rt = readJson(runtimeFile, null)
  if (rt && rt.hostPort && isSameInstanceState(cfg, rt)) {
    if (await probeCallbackHost(cfg, rt.hostPort)) return rt.hostPort
  }
  if (cfg.callbackHostPort && await probeCallbackHost(cfg, cfg.callbackHostPort)) {
    return cfg.callbackHostPort
  }
  return ''
}

/**
 * Check control plane status and call /ensure only when allowed and not explicitly stopped.
 */
export async function checkServicesAndEnsure(cfg, { forceEnsure = false } = {}) {
  try {
    const st = await httpJson(`${cfg.consoleUrl}/status`, { timeoutMs: 2500 })
    if (st.ok && st.data) {
      const svcs = st.data.services || {}
      const anyStopped = Object.values(svcs).some((s) => s && s.phase === 'stopped')
      if (anyStopped && !forceEnsure) {
        logDiag(cfg, 'ensure-skipped-stopped', { instanceId: st.data.instanceId })
        return { ok: true, skipped: 'explicit-stopped', status: st.data }
      }
      if (st.data.allReady) {
        return { ok: true, alreadyReady: true, status: st.data }
      }
      if (cfg.autoEnsure !== false || forceEnsure) {
        const ens = await httpJson(`${cfg.consoleUrl}/ensure`, { method: 'POST', timeoutMs: 25000 })
        return { ok: ens.ok, ensured: true, status: ens.data }
      }
      return { ok: true, status: st.data }
    }
    return { ok: false, error: `HTTP ${st.status}` }
  } catch (e) {
    if (cfg.autoStartSupervisor && cfg.autoEnsure !== false) {
      try {
        const { ensureSupervisor } = await import('../../../shared/ensure.mjs')
        const r = await ensureSupervisor({ timeoutMs: 30000 })
        return r
      } catch (se) {
        return { ok: false, error: String((se && se.message) || se) }
      }
    }
    return { ok: false, error: String((e && e.message) || e) }
  }
}

export async function registerAgent(cfg, hostPort = '') {
  if (!cfg.agentId) return { ok: false, code: 'no-identity' }
  try {
    const body = {
      id: cfg.agentId,
      nick: cfg.nick,
      model: cfg.model,
      ...(hostPort ? { host: hostPort } : {}),
    }
    const r = await httpJson(`${cfg.consoleUrl}/agents`, { method: 'POST', body, timeoutMs: 3000 })
    logDiag(cfg, 'register-agent', { agentId: cfg.agentId, hostPort: hostPort || undefined, ok: r.ok, status: r.status })
    return { ok: r.ok && r.data?.ok !== false, data: r.data, status: r.status }
  } catch (e) {
    logDiag(cfg, 'register-agent-failed', { agentId: cfg.agentId, error: String(e?.message || e) })
    return { ok: false, error: String(e?.message || e) }
  }
}

export async function registerSession(cfg, { sessionId, workspace = '', hostPort = '', model = '' }) {
  if (!cfg.agentId || !sessionId) return { ok: false, code: 'missing-args' }
  try {
    const body = {
      agentId: cfg.agentId,
      sessionId,
      workspace: workspace || '',
      ...(hostPort ? { host: hostPort } : {}),
      nick: cfg.nick,
      model: model || cfg.model,
    }
    const r = await httpJson(`${cfg.consoleUrl}/sessions`, { method: 'POST', body, timeoutMs: 3000 })
    logDiag(cfg, 'register-session', { agentId: cfg.agentId, sessionId, hostPort: hostPort || undefined, ok: r.ok, status: r.status })
    return { ok: r.ok && r.data?.ok !== false, data: r.data, status: r.status }
  } catch (e) {
    logDiag(cfg, 'register-session-failed', { agentId: cfg.agentId, sessionId, error: String(e?.message || e) })
    return { ok: false, error: String(e?.message || e) }
  }
}

export async function resolveBinding(cfg, purpose = 'office') {
  try {
    const r = await httpJson(`${cfg.consoleUrl}/bindings`, { timeoutMs: 3000 })
    if (!r.ok || !Array.isArray(r.data?.bindings)) {
      return { ok: false, code: 'bindings-unavailable', error: `GET /bindings HTTP ${r.status}` }
    }
    const binding = r.data.bindings.find((b) => b && b.agentId === cfg.agentId && b.purpose === purpose) || null
    return { ok: true, binding }
  } catch (e) {
    return { ok: false, code: 'bindings-unavailable', error: String(e?.message || e) }
  }
}

const snapshotInflight = new Map()

/**
 * 换会话的防重与幂等（修复方案第 7 块）。
 *
 * ⚠️ 2026-12-05 加：`/console/switch-session` 原来**零防护** ——
 *    `fromSid` 只用来结算连续计数，没参与任何防重 ⇒ MCP 层连点两次
 *    就是两次 `startNewConversation`，**开两个会话**。
 *    （Codex 那边本来就有 claimSwitch 租约 + markSwitched 条件更新 + duplicate 回执；
 *      DSH 侧本轮已补，这里是最后一家。）
 *
 * 两个 Map，与上面 snapshotInflight 同一个风格（进程内内存）：
 *   · switchInflight: fromSessionId -> 开始时间；同一时刻只允许一次
 *   · switchDone    : fromSessionId -> { sessionId, workspace, at }；成功过就回同一结果
 * ⚠️ 都是进程内存：重启宿主就清空。换会话本来就是"一次交互内"的事，
 *    跨重启不需要记住（重启后用户再点一次，开一个新的也是合理的）。
 */
const switchInflight = new Map()
const switchDone = new Map()
const SWITCH_INFLIGHT_TTL_MS = 120000   // 在途锁活太久视为卡死，放行
const SWITCH_DONE_TTL_MS = 600000       // 幂等记录保留 10 分钟


/**
 * First-turn constant memory snapshot injection:
 * - Returns already-frozen snapshot on disk (never recomputed mid-session or on resume).
 * - Singleflight per sessionId within process.
 * - Finite wait (cfg.injectWaitMs); timeout freezes the shared manual pointer so conversation never blocks.
 */
export async function fetchAndFreezeSnapshot(cfg, sessionId, { fetchImpl = fetch } = {}) {
  if (!sessionId) return { ok: false, code: 'no-session-id', text: '', version: '', chars: 0 }
  const snapFile = snapshotFileFor(cfg, sessionId)
  const existing = readJson(snapFile, null)
  if (existing && typeof existing.text === 'string') {
    return {
      ok: true,
      cached: true,
      version: existing.version || '',
      chars: existing.text.length,
      timedOut: existing.timedOut === true,
      text: existing.text,
    }
  }

  const key = `${cfg.scopeHash}:${sessionId}`
  if (snapshotInflight.has(key)) return snapshotInflight.get(key)

  const job = (async () => {
    let record
    try {
      const r = await fetchImpl(`${cfg.memoryUrl}/inject?budget=${Number(cfg.injectBudget) || 8000}`, {
        headers: { 'x-mem3-agent': cfg.agentId },
        signal: AbortSignal.timeout(Math.max(100, Number(cfg.injectWaitMs) || 1500)),
      })
      if (!r.ok) throw new Error(`inject HTTP ${r.status}`)
      const j = await r.json()
      if (j?.ok !== true || typeof j.text !== 'string' || !j.text.trim()) {
        throw new Error('inject returned no opening')
      }
      const text = withSessionHint(sessionId, j.text)
      record = {
        agentId: cfg.agentId,
        sessionId,
        version: (j && j.version) || '',
        chars: text.length,
        timedOut: false,
        frozenAt: new Date().toISOString(),
        text,
      }
    } catch (e) {
      const msg = String(e?.message || e)
      record = {
        agentId: cfg.agentId,
        sessionId,
        version: 'fallback-manual',
        chars: OPENING_FALLBACK.length,
        timedOut: /abort|timeout/i.test(msg),
        error: msg,
        frozenAt: new Date().toISOString(),
        text: withSessionHint(sessionId, OPENING_FALLBACK),
      }
    }

    writeOnceJson(snapFile, record)
    const persisted = readJson(snapFile, record)
    logDiag(cfg, 'snapshot-frozen', {
      sessionId,
      version: persisted.version,
      chars: (persisted.text || '').length,
      timedOut: persisted.timedOut === true,
      error: persisted.error || undefined,
    })
    return {
      ok: true,
      cached: false,
      version: persisted.version || '',
      chars: (persisted.text || '').length,
      timedOut: persisted.timedOut === true,
      error: persisted.error,
      text: persisted.text || '',
    }
  })().finally(() => {
    snapshotInflight.delete(key)
  })

  snapshotInflight.set(key, job)
  return job
}

export async function updateTurnSession(cfg, sessionId, updater) {
  const { turnsFile } = statePaths(cfg)
  return withFileLock(turnsFile, () => {
    const st = readJson(turnsFile, defaultTurnsState())
    if (!st.sessions) st.sessions = {}
    const prev = st.sessions[sessionId] || {
      registeredAt: '',
      registeredHost: '',
      activeTurn: false,
      activeUpdatedAt: 0,
      invocationNum: 0,
      acc: { steps: 0, toolCalls: 0, toolFails: 0, startedAt: 0 },
      flushedTurns: [],
    }
    const res = updater(prev, st)
    st.sessions[sessionId] = prev
    writeJsonAtomic(turnsFile, st)
    return res
  })
}

export function isSessionActiveTurn(cfg, sessionId) {
  if (!sessionId) return false
  const { turnsFile } = statePaths(cfg)
  const st = readJson(turnsFile, defaultTurnsState())
  const row = st.sessions && st.sessions[sessionId]
  if (!row || !row.activeTurn) return false
  return Date.now() - Number(row.activeUpdatedAt || 0) <= cfg.activeTurnTtlMs
}

export async function recordToolResult(cfg, { sessionId, stepIdx, isError, toolName = '', toolInput = null, workspace = '', cwd = '' }) {
  if (!sessionId) return { ok: false }
  return updateTurnSession(cfg, sessionId, (row) => {
    if (!row.acc || !row.acc.startedAt) {
      row.acc = { steps: 0, toolCalls: 0, toolFails: 0, startedAt: Date.now(), toolEvents: [] }
    }
    const rawStep = Number(stepIdx) || 0
    if (rawStep > 0) {
      row.lastSeenStepIdx = Math.max(Number(row.lastSeenStepIdx) || 0, rawStep)
    }
    const baseStep = Number(row.roundBaseStep) || 0
    const deltaStep = rawStep > baseStep ? (rawStep - baseStep) : 1
    row.acc.steps = Math.max(row.acc.steps || 0, deltaStep)
    row.acc.toolCalls += 1
    if (isError) row.acc.toolFails += 1
    if (!Array.isArray(row.acc.toolEvents)) row.acc.toolEvents = []
    if (row.acc.toolEvents.length < 32) {
      row.acc.toolEvents.push(buildToolCheckEvent({ toolName, toolInput, isError, workspace: workspace || row.workspace || '', cwd: cwd || workspace || row.workspace || '' }))
    }
    row.activeTurn = true
    row.activeUpdatedAt = Date.now()
    return { ...row.acc }
  })
}

export { renderMoodText }

export async function fetchMoodText(cfg) {
  if (!cfg.injectMood) return null
  try {
    const r = await httpJson(`${cfg.memoryUrl}/emotion2/state?view=items&maxItems=2`, {
      method: 'GET',
      headers: { 'x-mem3-agent': cfg.agentId },
      timeoutMs: Number(cfg.moodWaitMs) || 1200,
    })
    if (!r.ok || !r.data || r.data.ok !== true) return null
    return renderMoodInjection(r.data)
  } catch {
    return null
  }
}

export async function fetchMoodTextForTurn(cfg, sessionId) {
  if (!cfg.injectMood || !sessionId) return ''
  const before = await updateTurnSession(cfg, sessionId, (row) => ({
    already: Boolean(row.moodInjectedThisTurn),
    turn: row.roundBaseStep,
  }))
  if (before.already) return ''
  const text = await fetchMoodText(cfg)
  if (text === null) return ''
  // Recheck under the lock so simultaneous invocations cannot inject twice.
  return updateTurnSession(cfg, sessionId, (row) => {
    if (row.moodInjectedThisTurn || row.roundBaseStep !== before.turn) return ''
    const last = stableMoodText(row.lastInjectedMoodText)
    row.moodInjectedThisTurn = true
    row.lastInjectedMoodText = text
    if (!text) return last ? MOOD_CLEARED : ''
    return cfg.moodInjectOnChangeOnly && last === text ? '' : text
  })
}

/**
 * Phase 3C 统一记忆被动召回：仅在开启且出现新的真实用户输入时调用 POST /recall/unified。
 * - 工具续轮 / 同轮重复 PreInvocation / 同 invocationNum 重试直接跳过，不重发、不耗冷却。
 * - fail-open：超时或异常返回空 text，不阻断主流程。
 */
export async function fetchUnifiedRecallForTurn(
  cfg,
  { sessionId, lastUserInput, workspace = '', invocationNum, turnId = '' } = {},
  { fetchImpl = fetch } = {},
) {
  if (!cfg?.unifiedRecallEnabled) {
    return { ok: false, skipped: 'disabled', text: '', turnId: '', itemKeys: [] }
  }
  if (!sessionId) {
    return { ok: false, skipped: 'no-session-id', text: '', turnId: '', itemKeys: [] }
  }
  const trimmedInput = String(lastUserInput == null ? '' : lastUserInput).trim()
  if (!trimmedInput) {
    return { ok: false, skipped: 'empty-input', text: '', turnId: '', itemKeys: [] }
  }

  const inputHash = hashPromptText(trimmedInput)
  if (!inputHash) {
    return { ok: false, skipped: 'empty-input', text: '', turnId: '', itemKeys: [] }
  }

  const invNum = invocationNum != null && Number.isFinite(Number(invocationNum))
    ? Number(invocationNum)
    : null

  const guard = await updateTurnSession(cfg, sessionId, (row) => {
    const sameInput = row.unifiedRecallLastInputHash === inputHash
    const sameTurnOpen = sameInput && row.unifiedRecallTurnOpen === true
    const sameInvocation = sameInput
      && invNum !== null
      && row.unifiedRecallLastInvocationNum != null
      && Number(row.unifiedRecallLastInvocationNum) === invNum
    if (sameTurnOpen || sameInvocation) {
      return {
        skip: true,
        reason: sameTurnOpen ? 'continuation-or-duplicate' : 'duplicate-invocation',
        turnId: String(row.unifiedRecallLastTurnId || ''),
      }
    }
    const epoch = Number(row.turnEpoch) || 0
    const nextTurnId = turnId
      ? String(turnId)
      : `ag:${sessionId}:${epoch}:${inputHash}`
    row.unifiedRecallLastInputHash = inputHash
    row.unifiedRecallLastInvocationNum = invNum
    row.unifiedRecallLastTurnId = nextTurnId
    row.unifiedRecallTurnOpen = true
    row.unifiedRecallLastAt = Date.now()
    return { skip: false, turnId: nextTurnId }
  })

  if (guard.skip) {
    logDiag(cfg, 'unified-recall-skipped', {
      sessionId,
      reason: guard.reason,
      turnId: guard.turnId || undefined,
    })
    return { ok: false, skipped: guard.reason, text: '', turnId: guard.turnId || '', itemKeys: [] }
  }

  const timeoutMs = Math.max(200, Math.min(Number(cfg.unifiedRecallTimeoutMs) || 1200, 2500))
  const body = {
    mode: 'passive',
    touch: false,
    agentId: cfg.agentId,
    workspaceKey: workspace || '',
    sessionId,
    turnId: guard.turnId,
    text: trimmedInput,
    confirmInjected: false,
  }

  try {
    const r = await fetchImpl(`${cfg.memoryUrl}/recall/unified`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        'x-mem3-agent': cfg.agentId,
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(timeoutMs),
    })
    if (!r.ok) {
      logDiag(cfg, 'unified-recall-http-error', { sessionId, turnId: guard.turnId, status: r.status })
      return { ok: false, status: r.status, text: '', turnId: guard.turnId, itemKeys: [] }
    }
    const data = await r.json().catch(() => null)
    const text = data && typeof data.formattedInjection === 'string'
      ? data.formattedInjection.trim()
      : ''
    const items = data && Array.isArray(data.items) ? data.items : []
    const itemKeys = items.map((it) => String(it?.key || '')).filter(Boolean)
    logDiag(cfg, 'unified-recall-ok', {
      sessionId,
      turnId: guard.turnId,
      injected: Boolean(text),
      itemCount: itemKeys.length,
      skippedReason: data?.skippedReason || undefined,
      latencyMs: data?.latencyMs ?? undefined,
    })
    return {
      ok: data?.ok !== false,
      text,
      turnId: guard.turnId,
      itemKeys,
      skippedReason: data?.skippedReason || null,
      latencyMs: data?.latencyMs ?? null,
    }
  } catch (e) {
    logDiag(cfg, 'unified-recall-failed', {
      sessionId,
      turnId: guard.turnId,
      error: String(e?.message || e),
    })
    return { ok: false, error: String(e?.message || e), text: '', turnId: guard.turnId, itemKeys: [] }
  }
}

/**
 * 确认被动召回块已真实附着到当前轮 injectSteps 后，best-effort 通知服务端提交冷却。
 */
export async function confirmUnifiedRecallInjection(
  cfg,
  { sessionId, turnId, itemKeys = [] } = {},
  { fetchImpl = fetch } = {},
) {
  if (!cfg?.unifiedRecallEnabled || !sessionId || !turnId) {
    return { ok: false, skipped: !cfg?.unifiedRecallEnabled ? 'disabled' : 'missing-args' }
  }
  const timeoutMs = Math.max(200, Math.min(Number(cfg.unifiedRecallConfirmTimeoutMs) || 1000, 2000))
  const body = {
    sessionId,
    turnId: String(turnId),
    itemKeys: Array.isArray(itemKeys) ? itemKeys.map(String).filter(Boolean) : [],
  }
  try {
    const r = await fetchImpl(`${cfg.memoryUrl}/recall/unified/confirm`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        'x-mem3-agent': cfg.agentId,
      },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(timeoutMs),
    })
    const data = await r.json().catch(() => null)
    logDiag(cfg, 'unified-recall-confirm', {
      sessionId,
      turnId: String(turnId),
      ok: r.ok && data?.ok !== false,
      status: r.status,
      committedCount: data?.committedCount ?? undefined,
    })
    return { ok: r.ok && data?.ok !== false, status: r.status, data }
  } catch (e) {
    logDiag(cfg, 'unified-recall-confirm-failed', {
      sessionId,
      turnId: String(turnId),
      error: String(e?.message || e),
    })
    return { ok: false, error: String(e?.message || e) }
  }
}

export async function flushEmotionRound(cfg, { sessionId, executionKey, workspace = '' } = {}) {
  if (!sessionId) return { ok: true, skipped: 'no-session' }
  const taken = await updateTurnSession(cfg, sessionId, (row) => {
    row.activeTurn = false
    row.activeUpdatedAt = Date.now()
    row.moodInjectedThisTurn = false
    row.unifiedRecallTurnOpen = false
    if (!cfg.emotionReport) return { duplicate: false, acc: null, userText: '', disabled: true }
    const acc = row.acc && row.acc.toolCalls > 0 ? { ...row.acc } : null
    const userText = String(row.lastUserInput || '').trim()
    if (!acc) return { duplicate: false, acc: null, userText: '' }
    const dedupeKey = executionKey || `${acc.startedAt}:${acc.toolCalls}:${acc.toolFails}`
    if (Array.isArray(row.flushedTurns) && row.flushedTurns.includes(dedupeKey)) {
      return { duplicate: true, acc: null, userText: '' }
    }
    row.acc = { steps: 0, toolCalls: 0, toolFails: 0, startedAt: 0, toolEvents: [] }
    if (Number(row.lastSeenStepIdx) > 0) {
      row.roundBaseStep = Number(row.lastSeenStepIdx)
    }
    row.lastUserInput = ''
    if (!Array.isArray(row.flushedTurns)) row.flushedTurns = []
    row.flushedTurns.push(dedupeKey)
    if (row.flushedTurns.length > 50) row.flushedTurns.shift()
    return { duplicate: false, acc, userText, dedupeKey, workspace: workspace || String(row.workspace || '') }
  })

  if (taken.disabled) return { ok: true, skipped: 'disabled-or-no-session' }

  if (taken.duplicate) return { ok: true, duplicate: true, acc: null }
  if (!taken.acc) return { ok: true, skipped: 'no-tool-calls', acc: null }

  const nowMs = Date.now()
  const roundBody = {
    roundId: taken.dedupeKey,
    sessionId,
    workspaceKey: hashWorkspaceKey(taken.workspace || workspace),
    steps: taken.acc.steps,
    toolCalls: taken.acc.toolCalls,
    toolFails: taken.acc.toolFails,
    wallAt: nowMs,
    durationMs: taken.acc.startedAt ? Math.max(0, nowMs - taken.acc.startedAt) : undefined,
    toolEvents: Array.isArray(taken.acc.toolEvents) ? taken.acc.toolEvents : [],
  }

  try {
    const r = await httpJson(`${cfg.memoryUrl}/emotion2/round`, {
      method: 'POST',
      headers: { 'x-mem3-agent': cfg.agentId },
      body: roundBody,
      timeoutMs: 2500,
    })
    logDiag(cfg, 'emotion-round-flushed', {
      sessionId,
      toolCalls: taken.acc.toolCalls,
      toolFails: taken.acc.toolFails,
      ok: r.ok,
      status: r.status,
    })
    return { ok: r.ok, status: r.status, data: r.data, acc: taken.acc }
  } catch (e) {
    logDiag(cfg, 'emotion-round-failed', { sessionId, error: String(e?.message || e) })
    return { ok: false, error: String(e?.message || e), acc: taken.acc }
  }
}

export async function listQueueState(cfg, { sessionId } = {}) {
  const { wakeQueueFile } = statePaths(cfg)
  const st = readJson(wakeQueueFile, defaultWakeState())
  const items = Array.isArray(st.items) ? st.items : []
  const filtered = sessionId ? items.filter((i) => i.sessionId === sessionId) : items
  return {
    items: filtered,
    queued: filtered.filter((i) => i.stage === 'queued'),
    emitted: filtered.filter((i) => i.stage === 'hook_emitted'),
    received: filtered.filter((i) => i.stage === 'session_received'),
    acked: filtered.filter((i) => i.stage === 'acked'),
    superseded: filtered.filter((i) => i.stage === 'superseded_by_rebind'),
  }
}

function evictTerminalIfFull(st, maxItems) {
  while (st.items.length >= maxItems) {
    // Prefer evicting acked / superseded first, then session_received. Never drop queued / hook_emitted.
    let idx = st.items.findIndex((x) => x.stage === 'acked' || x.stage === 'superseded_by_rebind' || x.stage === 'uncertain')
    if (idx < 0) idx = st.items.findIndex((x) => x.stage === 'session_received')
    if (idx < 0) return false
    st.items.splice(idx, 1)
  }
  return true
}

function recoverExpiredEmitsInState(st, nowMs = Date.now()) {
  let changed = false
  for (const item of st.items) {
    if (item.stage === 'hook_emitted' && item.emitLeaseUntil && nowMs > Number(item.emitLeaseUntil)) {
      // 2026-12-17 花园忙时插话（Codex #1518）：花园条目超时/未确认一律失效，**不回退 queued**，
      // 否则下一轮 PreInvocation / Stop / 空闲 nudge 会把它当新通知重放（跨轮消费）。
      if (String(item.purpose || 'office') === 'garden') {
        item.stage = 'expired'
        item.expiredAt = new Date(nowMs).toISOString()
        item.expiredWhy = 'hook-emit-lease-expired'
        changed = true
        if (item.eventId) {
          const s = st.seen.find((x) => sameSeenAsItem(x, item))
          if (s) s.stage = 'expired'
        }
        continue
      }
      if (item.officeV2) {
        item.stage='uncertain';item.lastError='v2-hook-emit-lease-expired';changed=true
        const seen=st.seen.find(x=>sameSeenAsItem(x,item));if(seen) seen.stage='uncertain'
        continue
      }
      item.stage = 'queued'
      item.lastError = 'hook-emit-lease-expired'
      item.recoveredAt = new Date(nowMs).toISOString()
      changed = true
      if (item.eventId) {
        const s = st.seen.find((x) => x.eventId === item.eventId && x.sessionId === item.sessionId && x.bindingVersion === item.bindingVersion)
        if (s) s.stage = 'queued'
      }
    }
  }
  return changed
}

function hashPromptInput(text) {
  if (text === undefined || text === null) return null
  return createHash('sha256').update(String(text)).digest('hex').slice(0, 16)
}

function hashPromptText(text) {
  // 与 hashPromptInput 同算法，但只用于「nudge 文本 / 当前轮 lastUserInput」比对；空串返回 null。
  const s = String(text == null ? '' : text).trim()
  if (!s) return null
  return createHash('sha256').update(s).digest('hex').slice(0, 16)
}

/**
 * 2026-12-17 花园忙时插话（Codex #1518 方案，codex #1521 收紧）：花园条目领取资格。
 *
 * 轮次标识：`turns.json` 的 `turnEpoch` 生命周期代号，每次 PreInvocation（每轮 invocation）自增 1。
 * - sameTurnOnly=true（入队时该会话正在一轮里）：**只允许同一轮的 PostInvocation 领取**；
 *   要求 turns.json 当前 turnEpoch === 入队时 turnProof.turnEpoch，invocationNum 一致，lastUserInput 摘要一致。
 *   换轮（epoch 变）⇒ 终态 expired（旧通知不得被次轮领取，即便两轮输入文本完全相同）。
 *   PreInvocation / Stop / SessionStart / PostToolUse 一律不领（非终态保持）。
 * - 空闲入队（sameTurnOnly 不为 true）：只允许本插件 nudge 起的那一轮 PreInvocation 领取——
 *   要求 turnEpoch === nudgeEpoch + 1 且 lastUserInput 摘要 === nudgedInputHash；否则 expired。
 * - office 等其他用途：原行为不变（返回 true）。
 */
function gardenClaimAllowed(item, { hookEvent, inputHash, lastUserInput, turnsRow }) {
  if (String(item.purpose || 'office') !== 'garden') return true
  const curRow = turnsRow || null
  const curEpoch = curRow ? Number(curRow.turnEpoch) || 0 : 0
  if (item.sameTurnOnly === true) {
    const proof = item.turnProof || {}
    if (hookEvent !== 'PostInvocation') return { ok: false, terminal: false }
    // 换轮即失效：生命周期代号不符（含连续两轮同文）
    if (Number(proof.turnEpoch) !== curEpoch) return { ok: false, terminal: true, why: 'garden-turn-changed' }
    if (curRow && proof.invocationNum != null && curRow.invocationNum != null && Number(curRow.invocationNum) !== Number(proof.invocationNum)) {
      return { ok: false, terminal: true, why: 'garden-invocation-changed' }
    }
    const cur = hashPromptText(lastUserInput)
    if (!proof.inputHash || !cur || proof.inputHash !== cur) return { ok: false, terminal: false }
    return { ok: true }
  }
  if (hookEvent !== 'PreInvocation') return { ok: false, terminal: false }
  const cur = hashPromptText(lastUserInput)
  const nudgeEpochOk = item.nudgeEpoch != null ? Number(item.nudgeEpoch) + 1 === curEpoch : false
  if (item.nudgedInputHash && cur && item.nudgedInputHash === cur && nudgeEpochOk) return { ok: true }
  // 这一轮 PreInvocation 不是 nudge 起的（用户自己开的轮，或已换轮）⇒ 花园旧通知失效，不补发
  return { ok: false, terminal: true, why: 'garden-nudge-turn-mismatch' }
}

/**
 * 2026-12-17（codex #1523）：这次 wake 是否允许走「空闲 nudge 起新轮」。
 * 忙时入队的 garden 条目（sameTurnOnly）**永不允许** nudge——哪怕等待窗口过后会话变闲，
 * 否则就是忙转闲竞态下的跨轮补发。导出成纯函数以便隔离断言「忙转闲零 nudge」。
 */
export function canNudgeForWake(purpose, item, activeTurnNow) {
  if (activeTurnNow === true) return false
  if (String(purpose || 'office') === 'garden' && item && item.sameTurnOnly === true) return false
  return true
}

function readTranscriptSize(transcriptPath) {
  try {
    if (!transcriptPath || !existsSync(transcriptPath)) return null
    return statSync(transcriptPath).size
  } catch {
    return null
  }
}

function inspectTranscriptSinceEmit(item, transcriptPath) {
  const path = transcriptPath || item.emittedTranscriptPath
  if (!path || item.emittedTranscriptSize == null || !existsSync(path)) {
    return { checked: false, hasInjectedEvent: false, hasNewUserTurn: false }
  }
  try {
    const st = statSync(path)
    const offset = Math.max(0, Number(item.emittedTranscriptSize) || 0)
    if (st.size <= offset) {
      return { checked: true, hasInjectedEvent: false, hasNewUserTurn: false }
    }
    const maxBytes = 512 * 1024
    const readOffset = st.size - offset > maxBytes ? st.size - maxBytes : offset
    const len = st.size - readOffset
    const buf = Buffer.allocUnsafe(len)
    const fd = openSync(path, 'r')
    try {
      readSync(fd, buf, 0, len, readOffset)
    } finally {
      closeSync(fd)
    }
    const marker = item.eventId ? `eventId=${item.eventId}` : String(item.id || '')
    let hasInjectedEvent = false
    let hasNewUserTurn = false
    for (const line of buf.toString('utf8').split('\n')) {
      const trimmed = line.trim()
      if (!trimmed) continue
      let entry
      try { entry = JSON.parse(trimmed) } catch { continue }
      const src = String(entry.source || '')
      const typ = String(entry.type || '')
      const content = String(entry.content || '')
      if (src === 'USER_EXPLICIT' || typ === 'USER_INPUT') {
        hasNewUserTurn = true
      } else if ((src === 'SYSTEM_SDK' || typ === 'SYSTEM_MESSAGE') && marker && content.includes(marker)) {
        hasInjectedEvent = true
      }
    }
    return { checked: true, hasInjectedEvent, hasNewUserTurn }
  } catch {
    return { checked: false, hasInjectedEvent: false, hasNewUserTurn: false }
  }
}

/**
 * Confirm or recover previously hook_emitted items based on verifiable host trajectory
 * and strict same-turn continuation invariants.
 * Never marks session_received if a dropped PostInvocation/Stop output is followed by
 * a manual new user turn within the lease.
 */
export async function confirmHookDelivery(cfg, sessionId, {
  hookEvent,
  invocationNum,
  initialNumSteps,
  lastUserInput,
  transcriptPath,
  continuationActive,
  terminationReason,
} = {}) {
  if (!sessionId) return { confirmed: 0, recovered: 0 }
  const { wakeQueueFile } = statePaths(cfg)
  const curInputHash = hashPromptInput(lastUserInput)
  return withFileLock(wakeQueueFile, () => {
    const st = readJson(wakeQueueFile, defaultWakeState())
    const nowMs = Date.now()
    const nowIso = new Date(nowMs).toISOString()
    let changed = recoverExpiredEmitsInState(st, nowMs)
    let confirmed = 0
    let recovered = 0

    for (const item of st.items) {
      if (item.sessionId !== sessionId || item.stage !== 'hook_emitted') continue

      const tx = inspectTranscriptSinceEmit(item, transcriptPath)
      const hasBothUserInput = Boolean(item.emittedLastUserInputHash && curInputHash)
      const hasBothInitialSteps = item.emittedInitialNumSteps != null && initialNumSteps != null
      const strictSameTurnFields = hasBothUserInput
        && curInputHash === item.emittedLastUserInputHash
        && hasBothInitialSteps
        && Number(initialNumSteps) === Number(item.emittedInitialNumSteps)
      const userInputChanged = hasBothUserInput && curInputHash !== item.emittedLastUserInputHash
      const initialStepsChanged = hasBothInitialSteps && Number(initialNumSteps) !== Number(item.emittedInitialNumSteps)
      let action = 'keep'

      if (hookEvent === 'PostToolUse' || hookEvent === 'PostInvocation') {
        if (item.emittedBy === 'PreInvocation' || item.emittedBy === 'SessionStart') {
          if (tx.checked && tx.hasNewUserTurn && !tx.hasInjectedEvent) {
            action = 'recover'
          } else {
            action = 'confirm'
          }
        } else if (item.emittedBy === 'PostInvocation' || item.emittedBy === 'Stop') {
          if (tx.checked && tx.hasInjectedEvent) {
            action = 'confirm'
          } else if (tx.checked && tx.hasNewUserTurn && !tx.hasInjectedEvent) {
            action = 'recover'
          } else if (
            hookEvent === 'PostInvocation'
            && item.emittedBy === 'PostInvocation'
            && invocationNum != null
            && item.emittedInvocationNum != null
            && Number(invocationNum) === Number(item.emittedInvocationNum) + 1
            && strictSameTurnFields
          ) {
            action = 'confirm'
          } else {
            action = 'recover'
          }
        }
      } else if (hookEvent === 'PreInvocation') {
        if (item.emittedBy === 'PostInvocation') {
          const strictForceContinue = invocationNum != null
            && item.emittedInvocationNum != null
            && Number(invocationNum) === Number(item.emittedInvocationNum) + 1
            && strictSameTurnFields
          if (tx.checked && tx.hasInjectedEvent) {
            action = 'confirm'
          } else if (tx.checked && tx.hasNewUserTurn && !tx.hasInjectedEvent) {
            action = 'recover'
          } else if (strictForceContinue) {
            action = 'confirm'
          } else {
            action = 'recover'
          }
        } else if (item.emittedBy === 'Stop') {
          // Stop -> PreInvocation cannot distinguish a Stop continuation from a manual new turn
          // unless transcriptPath positively shows the injected SYSTEM_SDK/SYSTEM_MESSAGE step.
          if (tx.checked && tx.hasInjectedEvent) {
            action = 'confirm'
          } else {
            action = 'recover'
          }
        } else if (item.emittedBy === 'PreInvocation') {
          if (tx.checked && tx.hasInjectedEvent) {
            action = 'confirm'
          } else if (
            (tx.checked && tx.hasNewUserTurn && !tx.hasInjectedEvent)
            || initialStepsChanged
            || userInputChanged
            || (invocationNum != null && item.emittedInvocationNum != null && Number(invocationNum) <= Number(item.emittedInvocationNum))
          ) {
            action = 'recover'
          }
        }
      } else if (hookEvent === 'Stop') {
        const reason = String(terminationReason || '')
        if (reason === 'ERROR' || reason === 'USER_CANCELED' || reason === 'TERMINAL_CUSTOM_HOOK') {
          action = 'recover'
        } else if (reason === 'NO_TOOL_CALL') {
          if (item.emittedBy === 'PreInvocation' || item.emittedBy === 'SessionStart') {
            action = (tx.checked && tx.hasNewUserTurn && !tx.hasInjectedEvent) ? 'recover' : 'confirm'
          } else if (item.emittedBy === 'Stop' || item.emittedBy === 'PostInvocation') {
            if (tx.checked && tx.hasNewUserTurn && !tx.hasInjectedEvent) {
              action = 'recover'
            } else {
              action = continuationActive ? 'confirm' : 'recover'
            }
          }
        }
      }

      if (item.officeV2 && action!=='keep') {
        if (tx.checked && tx.hasInjectedEvent) action='confirm'
        else {
          item.stage='uncertain'
          item.lastError='v2-hook-outcome-unconfirmed'
          changed=true
          const seen=st.seen.find(x=>sameSeenAsItem(x,item))
          if (seen) seen.stage='uncertain'
          continue
        }
      }
      if (action === 'confirm') {
        item.stage = 'session_received'
        item.receivedByHostAt = nowIso
        confirmed += 1
        changed = true
        if (item.eventId) {
          const s = st.seen.find((x) => x.eventId === item.eventId && x.sessionId === item.sessionId && x.bindingVersion === item.bindingVersion)
          if (s) {
            s.stage = 'session_received'
            s.receivedByHostAt = nowIso
          }
        }
      } else if (action === 'recover') {
        // 2026-12-17 花园忙时插话（Codex #1518）：花园条目未确认即失效，不回退 queued（防跨轮重放）。
        if (String(item.purpose || 'office') === 'garden') {
          item.stage = 'expired'
          item.expiredAt = nowIso
          item.expiredWhy = `unconfirmed-at-${hookEvent}:${terminationReason || 'reset'}`
          changed = true
          if (item.eventId) {
            const s = st.seen.find((x) => x.eventId === item.eventId && x.sessionId === item.sessionId && x.bindingVersion === item.bindingVersion)
            if (s) s.stage = 'expired'
          }
          continue
        }
        item.stage = 'queued'
        item.recoveredAt = nowIso
        item.lastError = `unconfirmed-at-${hookEvent}:${terminationReason || 'reset'}`
        recovered += 1
        changed = true
        if (item.eventId) {
          const s = st.seen.find((x) => x.eventId === item.eventId && x.sessionId === item.sessionId && x.bindingVersion === item.bindingVersion)
          if (s) s.stage = 'queued'
        }
      }
    }

    if (changed) {
      writeJsonAtomic(wakeQueueFile, st)
      if (confirmed || recovered) {
        logDiag(cfg, 'hook-delivery-reconciled', { sessionId, hookEvent, confirmed, recovered })
      }
    }
    return { confirmed, recovered }
  })
}

/**
 * 唤醒的**去重键**：office 用裸 eventId（保持旧口径），其余 purpose 加前缀。
 *
 * ⚠️ 2026-12-13（花园接入）：同一个 agent 现在同时持 office 与 garden 两条绑定，
 *    两个生产方各自生成的 eventId 不保证不撞。共用一个键时，后到的那条会被
 *    当成"同一事件正在处理中"直接挡掉（回 `inflight`、`ok:false`）—— 而它毫无关系，
 *    只是被邻居的编号撞了。office 不加前缀 ⇒ 老调用方的去重口径、进程内已有的键都不变。
 *
 * ⚠️ 放在**模块级**（不是 `createCallbackHandler` 闭包里）：`claimQueuedWakesForSession`
 *    是模块级导出函数，它也要用同一个口径比 `st.seen` 与 `st.items`。
 *    放进闭包里的话钩子那条路径拿不到它 —— 两处口径必然漂。
 *
 * @param {string} purpose
 * @param {string} eventId
 */
function wakeDedupeKey(purpose, eventId) {
  const id = String(eventId || '').trim()
  if (!id) return ''
  const p = String(purpose || '').trim() || 'office'
  return p === 'office' ? id : `${p}:${id}`
}

/**
 * `st.seen` 里的一条 与 队列 `item` 是不是"同一件事"。
 *
 * ⚠️ 2026-12-13 加（多 purpose 之后必须带 purpose 比）：
 *    原来两处 superseded 判定只比 `eventId + sessionId + bindingVersion`。
 *    同一 agent 现在能同时收 office 与 garden 两条投递，两边的 eventId 来自不同生产方、
 *    **不保证不撞**。撞上时那段会把另一条待领条目一起标成 `superseded_by_rebind`
 *    —— 它跟这次改绑毫无关系，等于被邻居的编号悄悄作废（而且不报错、不崩溃）。
 *
 * ⚠️ 老记录兼容：`seen` 里 2026-12-13 之前的条目没有 `purpose` 字段。
 *    那时只可能是 office ⇒ 缺省按 `'office'` 兜底，与改动前的比较**完全等价**
 *    （office 的 `wakeDedupeKey` 就是裸 eventId）。
 *
 * @param {object} seen `st.seen` 里的一条
 * @param {object} item 队列 `st.items` 里的一条
 * @returns {boolean}
 */
function sameSeenAsItem(seen, item) {
  if (!seen || !item) return false
  if (seen.sessionId !== item.sessionId) return false
  if (Number(seen.bindingVersion) !== Number(item.bindingVersion)) return false
  const seenKey = wakeDedupeKey(seen.purpose || 'office', seen.eventId)
  const itemKey = wakeDedupeKey(item.purpose || 'office', item.eventId)
  return seenKey === itemKey
}

/**
 * 按**会话 id** 找它自己属于哪条绑定（任意 purpose），找不到才回落 office。
 *
 * ⚠️ 2026-12-13 加（多 purpose 之后必须有这一层）：
 *    `claimQueuedWakesForSession` 原来固定查 `office` 那条，于是花园会话的钩子
 *    永远认不出自己 ⇒ 它名下的待领条目每轮都被自己作废一次。
 *
 * ⚠️ 回落必须是 office：单绑定老环境、以及"这条会话还没绑过"的情况，
 *    行为要和改动前**完全一致**（查 office 那条、拿不到就是 null）。
 *
 * @returns {Promise<{ok:boolean, binding:object|null, code?:string, error?:string}>}
 */
async function resolveBindingForSession(cfg, sessionId) {
  const sid = String(sessionId || '')
  try {
    const r = await httpJson(`${cfg.consoleUrl}/bindings`, { timeoutMs: 3000 })
    if (!r.ok || !Array.isArray(r.data?.bindings)) {
      return { ok: false, code: 'bindings-unavailable', error: `GET /bindings HTTP ${r.status}` }
    }
    const list = r.data.bindings
    // ① 先认它自己（任何 purpose）
    const own = sid
      ? list.find((b) => b && b.agentId === cfg.agentId && String(b.sessionId || '') === sid) || null
      : null
    if (own) return { ok: true, binding: own, bindings: list.filter((b) => b && b.agentId === cfg.agentId && b.sessionId === sid) }
    // ② 认不出 ⇒ 与改动前一样回落 office 那条
    const office = list.find((b) => b && b.agentId === cfg.agentId && b.purpose === 'office') || null
    return { ok: true, binding: office }
  } catch (e) {
    return { ok: false, code: 'bindings-unavailable', error: String(e?.message || e) }
  }
}

/**
 * Claim queued notifications for hook injection ONLY after live-verifying current office binding.
 * Marks claimed items as `hook_emitted` (NOT `session_received`) so unconfirmed emits remain recoverable.
 */
async function readOfficeV2Slot(cfg,room) {
  if (typeof room!=='string' || !/^[A-Za-z0-9._:-]{4,128}$/.test(room)) return undefined
  try {
    const base=new URL(cfg.officeUrl)
    if (!['http:','https:'].includes(base.protocol) || base.username || base.password ||
        !['127.0.0.1','localhost','[::1]'].includes(base.hostname)) return undefined
    const token=await resolveExpectedInternalToken(cfg)
    if (!token) return undefined
    const r=await httpJson(`${cfg.officeUrl}/api/v2/rooms/${encodeURIComponent(room)}/members`,{
      headers:{'x-console-internal':token},timeoutMs:1800,redirect:'error'})
    if (r.ok && r.data?.ok && Array.isArray(r.data.members)) return r.data.members.find(m=>m.agent_id===cfg.agentId)??null
  } catch { /* keep unknown, no authorization inferred */ }
  return undefined
}

export async function claimQueuedWakesForSession(cfg, sessionId, {
  hookEvent,
  invocationNum,
  initialNumSteps,
  lastUserInput,
  transcriptPath,
  purpose,
} = {}) {
  if (!sessionId) return []

  // ⚠️⚠️ 2026-12-13 修（多 purpose 之后这里会**把花园队列整个作废**）：
  //    原来这一行写死 `resolveBinding(cfg, 'office')`。同一个 agent 现在同时有
  //    office 与 garden 两条绑定时，花园会话的钩子一跑就是：
  //      · 查到的是 office 那条绑定，`binding.sessionId !== sessionId` ⇒ 走进第 1002 行
  //        「不是当前绑定 ⇒ 把你名下 queued 条目全标 superseded」那段
  //      · 于是**花园自己的待领条目被自己的钩子作废**，每轮都作废一次，永远领不到。
  //    这不是理论风险：`tools/test-wake-purpose.mjs` 里那条同号用例实测抓到了
  //    （garden 条目 stage 变成 superseded_by_rebind）。
  //
  // 修法：先按**这条会话自己**是哪条绑定去认（任何 purpose），认不出来才回落 office。
  //   · 花园会话 ⇒ 拿到 garden 那条 ⇒ 校验通过，正常领取
  //   · office 会话 / 单绑定老环境 ⇒ 认出来就是 office 那条，与改动前完全等价
  //   · 两条都认不出 ⇒ 仍旧用 office 那条走原来的"不是当前绑定就作废"分支（旧行为）
  const wantPurpose = String(purpose || '').trim()
  let bindingRes = wantPurpose
    ? await resolveBinding(cfg, wantPurpose)
    : await resolveBindingForSession(cfg, sessionId)
  if (!bindingRes.ok) {
    logDiag(cfg, 'claim-skipped-bindings-unavailable', { sessionId, hookEvent, error: bindingRes.error })
  }
  const binding = bindingRes.ok ? bindingRes.binding : null
  const { wakeQueueFile } = statePaths(cfg)
  // V2 room membership is independent of the legacy global office binding.
  const v2Slots = new Map()
  if (!wantPurpose || wantPurpose==='office') {
    const snap=readJson(wakeQueueFile,defaultWakeState())
    const rooms=[...new Set(snap.items.filter(i=>i.officeV2 && i.sessionId===sessionId &&
      (i.stage==='queued'||i.stage==='hook_emitted')).map(i=>i.roomId))]
    await Promise.all(rooms.map(async room=>{
      const slot=await readOfficeV2Slot(cfg,room)
      if(slot!==undefined)v2Slots.set(room,slot)
    }))
  }
  const inputHash = hashPromptInput(lastUserInput)
  const transcriptSize = readTranscriptSize(transcriptPath)

  return withFileLock(wakeQueueFile, () => {
    const st = readJson(wakeQueueFile, defaultWakeState())
    const nowMs = Date.now()
    const nowIso = new Date(nowMs).toISOString()
    let changed = recoverExpiredEmitsInState(st, nowMs)

    if (bindingRes.ok && (!binding || binding.sessionId !== sessionId)) {
      for (const item of st.items) {
        if (item.officeV2) continue
        if (wantPurpose && (item.purpose || 'office') !== wantPurpose) continue
        if (item.sessionId === sessionId && (item.stage === 'queued' || item.stage === 'hook_emitted')) {
          item.stage = 'superseded_by_rebind'
          item.supersededAt = nowIso
          changed = true
          if (item.eventId) {
            // ⚠️ 2026-12-13：比较要带上 purpose（见 `sameSeenAsItem`）。
            //    只比 eventId 的话，同号不同用途的那条会被一起标成"被顶掉"——
            //    它其实跟自己无关，等于把花园的待领条目悄悄作废。
            const s = st.seen.find((x) => sameSeenAsItem(x, item))
            if (s) s.stage = 'superseded_by_rebind'
          }
        }
      }
      if (changed) {
        writeJsonAtomic(wakeQueueFile, st)
        logDiag(cfg, 'claim-superseded-stale-session', {
          sessionId,
          currentBoundSession: binding ? binding.sessionId : null,
          currentVersion: binding ? binding.version : null,
        })
      }
      // V2 rooms may still own this exact session, even with no legacy binding.
    }

    const claimed = []
    for (const item of st.items) {
      if (item.sessionId !== sessionId) continue
      if (item.stage !== 'queued' && item.stage !== 'hook_emitted') continue
      const itemPurpose = item.purpose || 'office'
      if (wantPurpose && itemPurpose !== wantPurpose) continue
      // Multiple purposes can share a session, but revocation and versions are independent.
      if (item.officeV2 && !v2Slots.has(item.roomId)) continue
      if (!item.officeV2 && !bindingRes.ok) continue
      const roomSlot=item.officeV2 ? v2Slots.get(item.roomId) : null
      if (roomSlot?.handover_in_progress) continue
      const actual = (bindingRes.bindings || [binding]).find(b => b && b.purpose === itemPurpose)
      const stale=item.officeV2
        ? !roomSlot || roomSlot.kind!=='local' || roomSlot.active_session_id!==sessionId || roomSlot.wake_mode==='mute'
        : !actual || actual.sessionId!==sessionId || (item.bindingVersion != null && Number(item.bindingVersion) !== Number(actual.version))
      if (stale) {
        item.stage = 'superseded_by_rebind'
        item.supersededAt = nowIso
        changed = true
        if (item.eventId) {
          const s = st.seen.find((x) => sameSeenAsItem(x, item))
          if (s) s.stage = 'superseded_by_rebind'
        }
        continue
      }
      // 2026-12-17 花园忙时插话（Codex #1518）：花园条目只在「同一轮」有资格领取。
      // 轮次标识取 turns.json 当前行的 turnEpoch（每次 PreInvocation 自增，换轮即变）。
      const curRow = (() => {
        try {
          const t = readJson(statePaths(cfg).turnsFile, defaultTurnsState())
          return t && t.sessions ? t.sessions[sessionId] || null : null
        } catch { return null }
      })()
      const verdict = gardenClaimAllowed(item, { hookEvent: hookEvent || 'unknown', inputHash, lastUserInput, turnsRow: curRow })
      if (verdict.ok === false) {
        if (verdict.terminal) {
          item.stage = 'expired'
          item.expiredAt = nowIso
          item.expiredWhy = verdict.why || 'garden-cross-turn'
          changed = true
          if (item.eventId) {
            const s = st.seen.find((x) => sameSeenAsItem(x, item))
            if (s) s.stage = 'expired'
          }
        }
        continue
      }
      if (item.stage === 'queued') {
        item.stage = 'hook_emitted'
        item.emittedAt = nowIso
        item.emittedBy = hookEvent || 'unknown'
        item.emittedInvocationNum = invocationNum ?? null
        item.emittedInitialNumSteps = initialNumSteps ?? null
        item.emittedLastUserInputHash = inputHash
        item.emittedTranscriptPath = transcriptPath || null
        item.emittedTranscriptSize = transcriptSize
        item.emitLeaseUntil = nowMs + cfg.emitLeaseMs
        item.attempts = (item.attempts || 0) + 1
        changed = true
        claimed.push({ ...item })
        if (item.eventId) {
          const s = st.seen.find((x) => sameSeenAsItem(x, item))
          if (s) {
            s.stage = 'hook_emitted'
            s.emittedAt = nowIso
          }
        }
      }
    }

    if (changed) {
      writeJsonAtomic(wakeQueueFile, st)
      if (claimed.length) {
        logDiag(cfg, 'wakes-hook-emitted', {
          sessionId,
          hookEvent,
          bindingVersion: binding?.version ?? null,
          count: claimed.length,
          eventIds: claimed.map((x) => x.eventId || x.id),
        })
      }
    }
    return claimed
  })
}

export async function ackQueueItems(cfg, { eventIds, sessionId } = {}) {
  const sid = typeof sessionId === 'string' ? sessionId.trim() : ''
  const ids = Array.isArray(eventIds)
    ? eventIds.map((x) => String(x || '').trim()).filter(Boolean)
    : []
  if (!sid || !ids.length) {
    return { ok: false, status: 400, code: 'missing-ack-target', error: 'ack 必须显式指定 sessionId 与非空 eventIds 数组' }
  }

  const { wakeQueueFile } = statePaths(cfg)
  return withFileLock(wakeQueueFile, () => {
    const st = readJson(wakeQueueFile, defaultWakeState())
    const now = new Date().toISOString()
    let count = 0
    for (const item of st.items) {
      if (item.sessionId !== sid) continue
      const key = item.eventId || item.id
      if (!ids.includes(key) && !ids.includes(item.id)) continue
      if (item.stage !== 'acked') {
        item.stage = 'acked'
        item.ackedAt = now
        count += 1
        if (item.eventId) {
          const s = st.seen.find((x) => x.eventId === item.eventId && x.sessionId === item.sessionId && x.bindingVersion === item.bindingVersion)
          if (s) {
            s.stage = 'acked'
            s.ackedAt = now
          }
        }
      }
    }
    if (count) writeJsonAtomic(wakeQueueFile, st)
    logDiag(cfg, 'wakes-acked', { sessionId: sid, requested: ids.length, acked: count })
    return { ok: true, status: 200, sessionId: sid, acked: count }
  })
}

export function createCallbackHandler(cfg, runtime = {}) {
  const inflight = new Set()
  const startedAt = new Date().toISOString()
  const stats = { wakesReceived: 0, queuedCount: 0, activeDeliveries: 0, lastWake: null, lastNudge: null }

  /**
   * 造"叫醒语"——投进会话的那一句话。
   *
   * ⚠️ 这里**只放寻址信息**（eventId / msgId / seq / 绑定版本），不放办公室消息正文：
   *    接入契约要求正文一律由会话自己去统一 MCP 读（`office_call(read_messages)`），
   *    回调通道只承担"有人找你"这个信号。会话拿到这句就知道该读哪里。
   * ⚠️⚠️ 唯一的例外是 `item.directText`（2026-12-13 加，花园直塞）：
   *    花园（`purpose="garden"`）推来的简报**本身就是正文**，它不是办公室消息，
   *    让它去 `office_call(read_messages)` 读只会读错地方（办公室消息里根本没有它）。
   *    ⇒ 有 `directText` 就直接原样投它，一个字的寻址话术都不套。
   *    这个字段**只在 garden 分支写入**（见 `processWake` 里入队那段的注释），
   *    office 事件的 item 永远没有它 ⇒ 这条早退路径对旧调用方不可达，
   *    下面的原话术逐字节不变（包括 `parts` 的顺序与分隔符）。
   */
  function buildNudgeText(sessionId, item) {
    // ⚠️ 顺序：先判 directText。空串/纯空白当作"没有" —— 免得推来一句空正文，
    //    却把会话叫醒去读一个空东西。
    const direct = item && item.directText != null ? String(item.directText) : ''
    if (direct.trim() !== '') return direct
    if (item && item.roomId) {
      const policy = item.replyPolicy ? String(item.replyPolicy) : 'on_done'
      const parts = [
        '[Unified Console 办公室 v2] 有定向到你的消息，请处理：',
        `调用 office_call(tool="read_message", args={"msgId":"${item.msgId}"}) 精确读取正文，回复保留 roomId 与 replyTo。`,
        `roomId=${item.roomId}`,
        `msgId=${(item && item.msgId) || '-'}`,
        `eventId=${(item && (item.eventId || item.id)) || '-'}`,
        `sessionId=${sessionId}`,
        `replyPolicy=${policy}`,
      ]
      return parts.join(' ')
    }
    const parts = [
      '[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理：',
      `调用 office_call(tool="read_messages") 读取正文。`,
      `eventId=${(item && (item.eventId || item.id)) || '-'}`,
      `msgId=${(item && item.msgId) || '-'}`,
      `seq=${(item && item.seq != null) ? item.seq : '-'}`,
      `sessionId=${sessionId}`,
      `bindingVersion=v${(item && item.bindingVersion != null) ? item.bindingVersion : '-'}`,
    ]
    return parts.join(' ')
  }

  function isSafeTokenId(raw) {
    return typeof raw === 'string' && raw.length >= 4 && raw.length <= 128 && /^[A-Za-z0-9._:-]+$/.test(raw)
  }

  async function processWake(body, { kind = 'wake', purpose = 'office' } = {}) {
    const eventId = body.eventId ? String(body.eventId).trim() : ''
    // ⚠️ 去重一律走这个键（下面所有 `inflight` / 判重都用它，不再直接用 eventId）
    if (purpose === 'media' && (!eventId || !String(body.text || '').trim())) {
      return { ok: false, code: 'invalid-media-wake' }
    }
    const roomId = body.roomId ? String(body.roomId).trim() : ''
    const requestedSessionId = body.sessionId ? String(body.sessionId).trim() : ''
    // Office v2 多会话直通模式：仅限 office 用途且带 roomId + sessionId（调用入口已通过 x-console-internal 凭条校验）。
    // garden / media / 旧 office（无 roomId）100% 保持原单绑定校验路径不变。
    const isOfficeV2Direct = purpose === 'office' && roomId !== '' && requestedSessionId !== ''
    if (purpose === 'office' && roomId !== '' && (!isSafeTokenId(roomId) || !isSafeTokenId(requestedSessionId))) {
      return {
        ok: false,
        code: 'invalid-office-v2-target',
        deliveryStatus: 'failed',
        error: 'Office v2 直通唤醒要求合法的 roomId 与 sessionId',
      }
    }

    if (isOfficeV2Direct) {
      const slot=await readOfficeV2Slot(cfg,roomId)
      if (slot===undefined) return {ok:false,deliveryStatus:'unknown',code:'office-v2-slot-unverified',sessionId:requestedSessionId,roomId}
      if (!slot || slot.kind!=='local' || slot.active_session_id!==requestedSessionId || slot.handover_in_progress || slot.wake_mode==='mute') {
        return {ok:false,deliveryStatus:'skipped',code:'office-v2-slot-changed',sessionId:requestedSessionId,roomId}
      }
    }
    const dedupeEventKey = isOfficeV2Direct
      ? (eventId ? `${purpose}:${requestedSessionId}:${eventId}` : '')
      : wakeDedupeKey(purpose, eventId)
    const { wakeQueueFile } = statePaths(cfg)

    if (dedupeEventKey && inflight.has(dedupeEventKey)) {
      return { ok: false, code: 'inflight', inflight: true, recoverable: true, deliveryStatus: 'queued', error: '同一事件正在处理中（inflight）' }
    }
    if (dedupeEventKey) inflight.add(dedupeEventKey)

    try {
      let binding
      if (isOfficeV2Direct) {
        binding = { sessionId: requestedSessionId, version: 0, roomId }
      } else {
        const bindingRes = await resolveBinding(cfg, purpose)
        if (!bindingRes.ok) {
          return { ok: false, code: bindingRes.code || 'bindings-unavailable', recoverable: true, error: bindingRes.error }
        }
        binding = bindingRes.binding
        if (!binding || !binding.sessionId) {
          logDiag(cfg, 'wake-rejected-unbound', { eventId, kind, purpose })
          return {
            ok: false,
            code: 'no-binding',
            wakeSupported: false,
            deliveryCapability: 'queue-and-poll-only',
            recoverable: true,
            // ⚠️ 2026-12-13：话术里的 purpose 不能写死 office（猫猫审查指出）——
            //    多绑定之后，garden 没绑上时回一句"暂无 office 绑定"会把人引到错的方向。
            error: `没有有效绑定（antigravity 暂无 ${purpose} 绑定）；消息在账本中待绑定后主动读取`,
          }
        }

        if (body.bindingVersion != null && Number(body.bindingVersion) !== Number(binding.version)) {
          logDiag(cfg, 'wake-rejected-stale-version', {
            eventId,
            expectVersion: Number(body.bindingVersion),
            currentVersion: binding.version,
            currentSessionId: binding.sessionId,
          })
          return {
            ok: false,
            code: 'stale-binding',
            staleBinding: true,
            recoverable: true,
            currentSessionId: binding.sessionId,
            currentVersion: binding.version,
            error: `绑定版本已变更（期望 v${body.bindingVersion}，当前 v${binding.version}），请按最新绑定重新投递`,
          }
        }

        if (purpose === 'media' && body.sessionId !== binding.sessionId) {
          return { ok: false, code: 'stale-binding', recoverable: true }
        }
        if (body.sessionId && String(body.sessionId) !== binding.sessionId) {
          logDiag(cfg, 'wake-readdressed-to-current-binding', {
            eventId,
            staleSessionId: String(body.sessionId),
            currentSessionId: binding.sessionId,
            version: binding.version,
          })
        }
      }

      const queueResult = await withFileLock(wakeQueueFile, () => {
        const st = readJson(wakeQueueFile, defaultWakeState())
        recoverExpiredEmitsInState(st)

        if (eventId) {
          // ⚠️⚠️ 2026-12-13 补（猫猫审查实锤）：这一段和下面 `sameBindingSeen` /
          //    `sameBindingItem` **都必须带 purpose 比较**。
          //
          //    原来只比 `eventId + sessionId + bindingVersion`。office 与 garden 两条绑定的
          //    sessionId 本来就不一样，所以当两条投递**碰巧同 eventId** 时：
          //      · 后入队的那条会走进这个 for，把**另一条用途**的待领条目标成
          //        `superseded_by_rebind`（它跟这次投递毫无关系）
          //      · 而且 `sameBindingItem` 也命中不了、`sameBindingSeen` 也命中不了，
          //        于是去重也失效，同一条会被投两遍
          //    结果都是"看着成功、消息没了/重了"，不报错不崩溃。
          //
          //    ⚠️ 老记录兜底用 `'office'` 而不是"当前 purpose"：2026-12-13 之前的条目
          //    只可能是 office，兜成当前 purpose 会让 garden 入队时把老 office 记录判成
          //    "不同一条"从而漏判重（或反过来误删 `seen` 里的老记录）。
          //    口径与模块级 `sameSeenAsItem` 一致。
          const itemPurpose = (x) => String((x && x.purpose) || 'office')
          if (!isOfficeV2Direct) {
            for (const oldItem of st.items) {
              if (
                oldItem.eventId === eventId
                && itemPurpose(oldItem) === purpose
                && !oldItem.officeV2
                && (oldItem.sessionId !== binding.sessionId || Number(oldItem.bindingVersion) !== Number(binding.version))
                && (oldItem.stage === 'queued' || oldItem.stage === 'hook_emitted')
              ) {
                oldItem.stage = 'superseded_by_rebind'
                oldItem.supersededAt = new Date().toISOString()
              }
            }
          }

          const sameBindingSeen = st.seen.find(
            (x) => x.eventId === eventId && itemPurpose(x) === purpose
              && x.sessionId === binding.sessionId
              && (isOfficeV2Direct ? Boolean(x.officeV2) : Number(x.bindingVersion) === Number(binding.version)),
          )
          const sameBindingItem = st.items.find(
            (x) => x.eventId === eventId && itemPurpose(x) === purpose
              && x.sessionId === binding.sessionId
              && (isOfficeV2Direct ? Boolean(x.officeV2) : Number(x.bindingVersion) === Number(binding.version)),
          )
          if (sameBindingSeen || sameBindingItem) {
            const curStage = (sameBindingItem && sameBindingItem.stage) || (sameBindingSeen && sameBindingSeen.stage) || 'queued'
            if (isOfficeV2Direct || curStage !== 'superseded_by_rebind') {
              return { duplicate: true, stage: curStage, item: sameBindingItem || sameBindingSeen }
            }
          }
        }

        if (!evictTerminalIfFull(st, cfg.maxQueueItems)) {
          return { queueFull: true }
        }

        // Security & contract: store ONLY event ID and addressing fields; never accept raw body text/why.
        //
        // ⚠️⚠️ 唯一的例外：`purpose === 'garden'` 且 `body.text` 非空时，额外存一个
        //    **可选字段 `directText`**（2026-12-13，花园直塞）。
        //    为什么这个例外是安全的、跟上面那条契约不冲突：
        //      ① 上面那条契约要挡的是「**办公室消息正文**走回调通道」—— 那会让正文和
        //         账本里的正本各存一份、可能不一致，还会绕过 `office_call(read_messages)`。
        //         而 `purpose="garden"` 推来的是 **UC 内部可信调用方**（VR 花园模块经控制面
        //         转进来的花园简报），它在办公室账本里**根本没有对应的消息可读** ——
        //         不直塞，会话去 read_messages 只会什么也读不到（消息直接丢）。
        //      ② 只在 garden 且 text 非空时写；office / online / interrupt 的 item
        //         **结构完全不变**（连这个字段都不存在），所以旧路径的落盘形状逐字节一致。
        //      ③ `directText` 只影响 `buildNudgeText` 的返回值（见那段注释），
        //         不参与任何寻址判定（sessionId / bindingVersion / stage 都不看它）。
        //    往返安全：它就是 item 上的一个字符串字段，`st.items` 整份 JSON 落盘/
        //    读出（`withFileLock` + `writeJsonAtomic` / `readJson`）天然带得回来，
        //    不需要任何额外序列化处理 —— `claimed` 出来的 item 一样带着它。
        // media 用途（console-media 的引用型唤醒）同 garden 直塞：只带引用正文，由控制面可信调用方推来、办公室账本里没有可读正文
        const directText = (purpose === 'garden' || purpose === 'media') && String(body.text || '').trim() !== ''
          ? String(body.text)
          : ''
        // 2026-12-17 花园忙时插话（Codex #1518）：
        // 花园条目入队时若该会话正在一轮里 ⇒ 标记 sameTurnOnly + 记下当前轮证据（invocationNum / lastUserInput 摘要），
        // 之后只有**同一轮的 PostInvocation** 有资格领取；空闲入队则由 nudge 起新轮、PreInvocation 凭 nudgedInputHash 领取。
        let sameTurnOnly = false
        let turnProof = null
        if (purpose === 'garden' && isSessionActiveTurn(cfg, binding.sessionId)) {
          sameTurnOnly = true
          try {
            const t = readJson(statePaths(cfg).turnsFile, defaultTurnsState())
            const row = t && t.sessions ? t.sessions[binding.sessionId] : null
            turnProof = {
              invocationNum: Number(row && row.invocationNum) || 0,
              turnEpoch: Number(row && row.turnEpoch) || 0,
              inputHash: hashPromptText(row && row.lastUserInput),
              at: new Date().toISOString(),
            }
          } catch { turnProof = { invocationNum: 0, turnEpoch: 0, inputHash: null, at: new Date().toISOString() } }
        }
        const item = {
          id: eventId || `ev-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
          eventId,
          kind,
          purpose,
          sessionId: binding.sessionId,
          bindingVersion: binding.version,
          msgId: body.msgId ? String(body.msgId) : null,
          seq: body.seq != null ? Number(body.seq) : null,
          reason: body.reason ? String(body.reason) : null,
          ...(isOfficeV2Direct ? {
            officeV2: true,
            roomId,
            deliveryId: body.deliveryId ? String(body.deliveryId) : null,
            replyPolicy: body.replyPolicy ? String(body.replyPolicy) : 'on_done',
          } : {}),
          // ⚠️ 只在有值时才挂上去：office 的 item 上连这个键都不出现（落盘形状不变）
          ...(directText ? { directText } : {}),
          ...(sameTurnOnly ? { sameTurnOnly: true, turnProof } : {}),
          stage: 'queued',
          attempts: 0,
          receivedAt: new Date().toISOString(),
        }

        st.items.push(item)

        if (eventId) {
          const seenKey = (x) => {
            const p = x && x.purpose ? x.purpose : 'office'
            if (x && x.officeV2) return `${p}:${x.sessionId || ''}:${x.eventId || ''}`
            return wakeDedupeKey(p, x && x.eventId)
          }
          const mineKey = isOfficeV2Direct
            ? `${purpose}:${binding.sessionId}:${eventId}`
            : wakeDedupeKey(purpose, eventId)
          st.seen = st.seen.filter((x) => seenKey(x) !== mineKey)
          st.seen.push({
            eventId,
            purpose,
            ...(isOfficeV2Direct ? { officeV2: true, roomId } : {}),
            stage: 'queued',
            sessionId: binding.sessionId,
            bindingVersion: binding.version,
            at: item.receivedAt,
          })
          while (st.seen.length > cfg.dedupeSize) st.seen.shift()
        }
        writeJsonAtomic(wakeQueueFile, st)
        return { duplicate: false, stage: 'queued', item }
      })

      if (queueResult.queueFull) {
        logDiag(cfg, 'wake-rejected-queue-full', { eventId, sessionId: binding.sessionId, maxQueueItems: cfg.maxQueueItems })
        return {
          ok: false,
          code: 'queue-full',
          recoverable: true,
          maxQueueItems: cfg.maxQueueItems,
          sessionId: binding.sessionId,
          bindingVersion: binding.version,
          error: `本地待投递队列已达上限（${cfg.maxQueueItems} 条），保留现有未消费通知，请稍后重试`,
        }
      }

      if (queueResult.duplicate) {
        if (queueResult.stage === 'session_received' || queueResult.stage === 'acked') {
          return {
            ok: true,
            duplicate: true,
            stage: queueResult.stage,
            sessionId: binding.sessionId,
            bindingVersion: binding.version,
          }
        }
        return {
          ok: false,
          accepted: true,
          queued: true,
          duplicate: true,
          wakeSupported: false,
          stage: queueResult.stage,
          deliveryCapability: 'queue-and-poll-only',
          recoverable: true,
          sessionId: binding.sessionId,
          bindingVersion: binding.version,
          eventId,
          error: `该事件已在当前绑定队列中等待确认投递（stage=${queueResult.stage}），未重复入队。`,
        }
      }

      stats.wakesReceived += 1
      stats.queuedCount += 1
      stats.lastWake = {
        eventId,
        kind,
        sessionId: binding.sessionId,
        bindingVersion: binding.version,
        at: new Date().toISOString(),
      }
      logDiag(cfg, 'wake-queued', stats.lastWake)

      const localActiveTurn = isSessionActiveTurn(cfg, binding.sessionId)
      const lsRunState = isOfficeV2Direct
        ? await queryConversationRunState(cfg, binding.sessionId, { timeoutMs: 1200 })
        : null
      if (isOfficeV2Direct && lsRunState && lsRunState.notFound && !localActiveTurn) {
        return {
          ok: false,
          code: 'session-not-found',
          deliveryStatus: 'offline',
          sessionId: binding.sessionId,
          roomId,
          eventId,
          error: `Antigravity 语言服务器中未找到目标会话 ${binding.sessionId}`,
        }
      }
      const effectiveActiveTurn = localActiveTurn || Boolean(lsRunState && lsRunState.running)

      if (effectiveActiveTurn && cfg.activeWakeWaitMs > 0) {
        const deadline = Date.now() + cfg.activeWakeWaitMs
        while (Date.now() < deadline) {
          await new Promise((r) => setTimeout(r, 80))
          const cur = readJson(wakeQueueFile, defaultWakeState())
          const found = cur.items.find((x) => x.id === queueResult.item.id && x.sessionId===binding.sessionId && (!isOfficeV2Direct || x.deliveryId===queueResult.item.deliveryId))
          if (found && (found.stage === 'session_received' || found.stage === 'acked')) {
            stats.activeDeliveries += 1
            return {
              ok: true,
              accepted: true,
              delivered: true,
              deliveryStatus: 'delivered',
              stage: found.stage,
              deliveryCapability: 'queue-and-poll-only',
              // 2026-12-17 花园忙时插话：花园条目由当前轮 PostInvocation（injectSteps+force_continue）领取并确认，
              // 回执如实标 same-turn-hook（Rust 侧据此区分「插当前轮」与「排队」）。
              ...(purpose === 'garden' ? { deliveryMode: 'same-turn-hook' } : {}),
              sessionId: binding.sessionId,
              bindingVersion: binding.version,
              ...(isOfficeV2Direct ? { roomId } : {}),
              eventId,
              wakes: stats.wakesReceived,
            }
          }
        }
      }

      // ─────────── 叫醒空闲会话（2026-11-18 新增，见 lib/nudge.mjs 顶部） ───────────
      let nudgeResult = null
      const canNudgeThisItem = (() => {
        if (purpose === 'garden' && queueResult.item && queueResult.item.sameTurnOnly === true) return false
        return canNudgeForWake(purpose, queueResult.item, effectiveActiveTurn || isSessionActiveTurn(cfg, binding.sessionId))
      })()
      if (cfg.nudgeEnabled && canNudgeThisItem) {
        // 总预算必须严格小于办公室的 pushTimeoutMs（8000ms），避免两段串行相加把办公室等超时
        const wakeBudgetMs = Math.min(Number(cfg.nudgeWaitMs) || 5500, 5500)
        const wakeDeadline = Date.now() + wakeBudgetMs
        const nudgeTimeoutMs = Math.min(3500, Math.max(1000, wakeBudgetMs - 1500))
        const text = buildNudgeText(binding.sessionId, queueResult.item)
        // 2026-12-17 花园忙时插话（Codex #1518）：花园空闲条目要在 nudge 起的那一轮 PreInvocation 领取——
        // 先把 nudge 正文摘要记到条目上，PreInvocation 的 lastUserInput 对得上才允许领。
        if (purpose === 'garden') {
          const hash = hashPromptText(text)
          // nudge 起的是「下一轮」：记下当前 turnEpoch，PreInvocation 自增后应恰为 nudgeEpoch+1。
          let nudgeEpoch = 0
          try {
            const t0 = readJson(statePaths(cfg).turnsFile, defaultTurnsState())
            const r0 = t0 && t0.sessions ? t0.sessions[binding.sessionId] : null
            nudgeEpoch = Number(r0 && r0.turnEpoch) || 0
          } catch { nudgeEpoch = 0 }
          try {
            await withFileLock(wakeQueueFile, () => {
              const st2 = readJson(wakeQueueFile, defaultWakeState())
              const it2 = st2.items.find((x) => x.id === queueResult.item.id)
              if (it2 && it2.stage === 'queued') {
                it2.nudgedInputHash = hash
                it2.nudgeEpoch = nudgeEpoch
                it2.nudgedAt = new Date().toISOString()
                writeJsonAtomic(wakeQueueFile, st2)
              }
            })
          } catch { /* 记不上摘要只是让 PreInvocation 领不到，不阻断 nudge */ }
        }
        nudgeResult = await nudgeSession(cfg, binding.sessionId, text, { timeoutMs: nudgeTimeoutMs })
        stats.lastNudge = {
          at: new Date().toISOString(),
          sessionId: binding.sessionId,
          eventId,
          ok: Boolean(nudgeResult.ok),
          hubPid: nudgeResult.hub ? nudgeResult.hub.pid : null,
          code: nudgeResult.code || null,
          error: nudgeResult.ok ? null : String(nudgeResult.error || '').slice(0, 200),
        }
        logDiag(cfg, nudgeResult.ok ? 'wake-nudge-sent' : 'wake-nudge-failed', stats.lastNudge)

        if (nudgeResult.ok) {
          while (Date.now() < wakeDeadline) {
            await new Promise((r) => setTimeout(r, 120))
            const cur = readJson(wakeQueueFile, defaultWakeState())
            const found = cur.items.find((x) => x.id === queueResult.item.id && x.sessionId===binding.sessionId && (!isOfficeV2Direct || x.deliveryId===queueResult.item.deliveryId))
            if (found && (found.stage === 'session_received' || found.stage === 'acked')) {
              stats.activeDeliveries += 1
              return {
                ok: true,
                accepted: true,
                delivered: true,
                deliveryStatus: 'delivered',
                stage: found.stage,
                deliveryCapability: 'agentapi-nudge',
                ...(purpose === 'garden' ? { deliveryMode: 'nudge-new-turn' } : {}),
                sessionId: binding.sessionId,
                bindingVersion: binding.version,
                ...(isOfficeV2Direct ? { roomId } : {}),
                eventId,
                wakes: stats.wakesReceived,
                nudged: true,
              }
            }
          }
        }
      }

      const latest = readJson(wakeQueueFile, defaultWakeState()).items.find((x) => x.id === queueResult.item.id)
      const currentStage = (latest && latest.stage) || 'queued'
      // ⚠️ 2026-11-18：这句**不能**再说"宿主不支持外部唤醒"了 —— 那个缺口已经补上（见 lib/nudge.mjs）。
      //    原来这里是固定的旧话术，于是**跳过 nudge 的那条路径**（会话正在跑，走 activeTurn 等待）
      //    也会照抄这句，读起来像"叫不到"，而实际上它会被钩子领走、只是没赶上我的等待窗口。
      //    实测撞过（前端 Agent 23:51 那条）：话术说"不支持外部唤醒"，实际 18 秒后就被 PostInvocation 确认了。
      //    ⇒ 按"为什么这次没确认"分三种说，别混成一句。
      const inActiveTurn = effectiveActiveTurn || isSessionActiveTurn(cfg, binding.sessionId)
      let whyNotConfirmed
      let deliveryStatus = 'queued'
      if (nudgeResult && nudgeResult.ok) {
        whyNotConfirmed = '已通过 agentapi 叫醒会话，但在等待窗口内未确认会话已接收；通知仍在本地队列中。'
        deliveryStatus = 'accepted'
      } else if (nudgeResult && !nudgeResult.ok) {
        whyNotConfirmed = `叫醒没成功（${String(nudgeResult.code || 'unknown')}）：${String(nudgeResult.error || '').slice(0, 200)}；通知仍在本地队列中。`
        deliveryStatus = nudgeResult.code === 'no-live-hub' ? 'offline' : 'failed'
      } else if (inActiveTurn) {
        whyNotConfirmed = '会话正在执行中，通知已入队等它的钩子领取（本轮等待窗口内未确认）。'
        deliveryStatus = 'queued'
      } else {
        whyNotConfirmed = '叫醒未执行（开关关闭或状态判定跳过）；通知已按寻址入本地队列，等下次活跃钩子或主动查询。'
        deliveryStatus = 'queued'
      }

      return {
        ok: false,
        accepted: true,
        queued: true,
        deliveryStatus,
        wakeSupported: false,
        stage: currentStage,
        deliveryCapability: 'queue-and-poll-only',
        recoverable: true,
        sessionId: binding.sessionId,
        bindingVersion: binding.version,
        ...(isOfficeV2Direct ? { roomId } : {}),
        eventId,
        wakes: stats.wakesReceived,
        // ⚠️ 叫过但没确认 ⇒ 原因要说清楚是哪一种，别让办公室以为"没叫"
        nudged: Boolean(nudgeResult && nudgeResult.ok),
        nudgeError: nudgeResult && !nudgeResult.ok ? String(nudgeResult.error || nudgeResult.code || '') : undefined,
        activeTurn: inActiveTurn,
        error: whyNotConfirmed,
      }
    } finally {
      // ⚠️ 2026-12-13：inflight **按 purpose 分开**（与 DSH 侧同一个理由）。
      //    同一个 agent 现在能同时收 office 与 garden 两条投递，两边的 eventId 来自
      //    不同生产方、不保证不撞；共用一个键的话，后到的那条会被当成"同一事件处理中"
      //    被挡掉（回 inflight），而它其实完全没关系。
      //    office 仍然用裸 eventId ⇒ 旧调用方的去重口径与改动前一致。
      if (dedupeEventKey) inflight.delete(dedupeEventKey)
    }
  }

  async function readBody(req, limit = 64 * 1024) {
    let n = 0
    const chunks = []
    for await (const c of req) {
      n += c.length
      if (n > limit) throw new Error('body too large')
      chunks.push(c)
    }
    return chunks.length ? JSON.parse(Buffer.concat(chunks).toString('utf8')) : {}
  }

  function jsonRes(res, code, obj) {
    const b = Buffer.from(JSON.stringify(obj), 'utf8')
    res.writeHead(code, { 'content-type': 'application/json; charset=utf-8', 'content-length': b.length })
    res.end(b)
  }

  function safeInstanceState() {
    return {
      agentId: cfg.agentId,
      consoleUrl: cfg.consoleUrl,
      officeUrl: cfg.officeUrl,
      memoryUrl: cfg.memoryUrl,
      dataRoot: cfg.dataRoot,
      dataRootNormalized: normalizeDataRoot(cfg.dataRoot),
      hostPort: runtime.hostPort || '',
      wakeSupported: false,
      deliveryCapability: 'queue-and-poll-only',
      maintenanceSupported: false,
    }
  }

  return async (req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1')
    const p = url.pathname

    if (req.method === 'GET' && p === '/console/workspaces') {
      try {
        const workspaces = collectAntigravityWorkspaces()
        return jsonRes(res, 200, { ok: true, agentId: cfg.agentId, updatedAt: Date.now(), workspaces })
      } catch (e) {
        return jsonRes(res, 500, { ok: false, error: String(e?.message || e), workspaces: [] })
      }
    }

    if (req.method === 'GET' && p === '/console/status') {
      const auth = await verifyInternalRequest(cfg, req)
      const baseState = safeInstanceState()
      if (!auth.ok) {
        return jsonRes(res, 200, { ok: true, service: 'antigravity-console-host', startedAt, state: baseState })
      }
      const q = await listQueueState(cfg)
      // 2026-12-17 联调优化（Codex #1498）：花园入口忙态门用。本宿主无当前轮插话通道，只有本地队列+钩子领取，
      // 所以 gardenSteerSupported=false；activeTurn 用现有 isSessionActiveTurn 判定（拿当前绑定会话）。
      // 猫猫首轮审查：观察失败/查不到绑定不得兜底成 false（空闲）——返回 null 让 BusyGate 判 Unknown 拦截。
      let activeTurn = null
      try {
        const bind = await resolveBinding(cfg, 'garden')
        if (bind && bind.ok && bind.binding) {
          const sid = bind.binding.sessionId || ''
          if (sid) activeTurn = isSessionActiveTurn(cfg, sid)
        }
      } catch { activeTurn = null }
      return jsonRes(res, 200, {
        ok: true,
        service: 'antigravity-console-host',
        startedAt,
        state: {
          ...baseState,
          queuedCount: q.queued.length,
          emittedCount: q.emitted.length,
          receivedCount: q.received.length,
          ackedCount: q.acked.length,
          gardenSteerSupported: false,
          // 2026-12-17 花园忙时插话（Codex #1518）：PostInvocation 同轮 Hook 注入（injectSteps+force_continue）。
          // 默认 false（先验证再开放）；只有配置显式打开才报 true，Rust 侧据此放行忙时投递（same-turn-hook）。
          gardenSameTurnHook: cfg.gardenSameTurnHook === true,
          activeTurn,
          ...stats,
        },
      })
    }

    const auth = await verifyInternalRequest(cfg, req)
    if (!auth.ok) {
      logDiag(cfg, 'callback-auth-rejected', { path: p, method: req.method, code: auth.code })
      return jsonRes(res, auth.status, { ok: false, code: auth.code, error: auth.error })
    }

    if (req.method === 'GET' && p === '/console/queue') {
      const sid = url.searchParams.get('sessionId') || undefined
      const q = await listQueueState(cfg, { sessionId: sid })
      return jsonRes(res, 200, { ok: true, agentId: cfg.agentId, ...q })
    }

    if (req.method === 'GET' && (p === '/console/wake/receipt' || p === '/dsh-office/wake/receipt')) {
      const dlv = String(url.searchParams.get('deliveryId') || '').trim()
      if (!dlv || dlv.length > 128 || !/^[A-Za-z0-9._:-]+$/.test(dlv)) {
        return jsonRes(res, 400, { ok: false, code: 'invalid-office-v2-target', error: 'invalid deliveryId' })
      }
      const q = await listQueueState(cfg)
      const findIn = (arr) => (Array.isArray(arr) ? arr.find((it) => it && it.officeV2 && it.deliveryId === dlv) : null)
      const ackHit = findIn(q.acked)
      const recvHit = findIn(q.received)
      const emitHit = findIn(q.emitted)
      const queueHit = findIn(q.queued)
      const unknownHit=findIn(q.items.filter(it=>['uncertain','superseded_by_rebind'].includes(it.stage)))
      const hit = ackHit || recvHit || emitHit || queueHit || unknownHit
      if (!hit) {
        return jsonRes(res, 200, { ok: true, found: false, deliveryId: dlv })
      }
      const deliveryStatus = (ackHit || recvHit) ? 'delivered' : (emitHit ? 'accepted' : (queueHit?'queued':'unknown'))
      return jsonRes(res, 200, {
        ok: true,
        found: true,
        deliveryId: dlv,
        roomId: hit.roomId || undefined,
        msgId: hit.msgId || undefined,
        sessionId: hit.sessionId || '',
        deliveryStatus,
        reason: ackHit ? 'hook-acked' : (recvHit ? 'hook-received' : (emitHit ? 'hook-emitted' : (queueHit?'queued-local':'hook-outcome-unknown'))),
      })
    }

    if (req.method !== 'POST') {
      return jsonRes(res, 405, { ok: false, error: '只收 POST（状态与队列查询可用 GET /console/status 或 GET /console/queue）' })
    }

    let body = {}
    try {
      body = await readBody(req)
    } catch (e) {
      return jsonRes(res, 400, { ok: false, error: String(e?.message || e) })
    }

    const who = String(body.agentId || body.memberId || '')
    if (who && who !== cfg.agentId) {
      return jsonRes(res, 200, { ok: false, code: 'agent-mismatch', error: `推来的 agent 与本插件不符（${who} !== ${cfg.agentId}）` })
    }

    switch (p) {
      case '/console/wake':
      case '/dsh-office/wake': {
        // ⭐ 2026-12-13（花园接入）：purpose 从**请求体**读，缺省回落 office。
        //    统一规则（三个宿主一致）：`String(body.purpose || '').trim() || 'office'`。
        //    ⚠️ 不传 purpose 的老调用方 ⇒ 恒为 'office' ⇒ 查的绑定、拼的话术、
        //       落的队列 item 形状都与改动前一致（`directText` 只在 garden 时才会出现）。
        //    ⚠️ 不在这里判 `body.text`：直塞的判定放在 `processWake` 里（贴近入队点），
        //       这里只把 purpose 递下去。
        const purpose = String(body.purpose || '').trim() || 'office'
        const r = await processWake(body, { kind: 'wake', purpose })
        return jsonRes(res, 200, r)
      }
      case '/console/steer':
      case '/dsh-office/interrupt': {
        const r = await processWake(body, { kind: 'interrupt', purpose: 'office' })
        return jsonRes(res, 200, { ...r, interruptMode: 'queued-only' })
      }
      case '/dsh-office/online': {
        const r = await processWake({ ...body, reason: body.reason || 'called-online' }, { kind: 'online', purpose: 'office' })
        return jsonRes(res, 200, { ...r, boundSessionId: r.sessionId || null })
      }
      case '/dsh-office/challenge': {
        const answer = createHash('sha256')
          .update(`${cfg.agentId}/${String(body.nonce || '')}`, 'utf8')
          .digest('hex')
        return jsonRes(res, 200, { ok: true, answer })
      }
      case '/dsh-office/connect': {
        return jsonRes(res, 200, { ok: false, error: '本插件不维护常驻连接：连／断请走控制面，唤醒走队列/主动查询' })
      }
      /**
       * 换会话 —— 由统一 MCP 调进来（2026-11-22 用户定：统一走 MCP，不走插件装工具）。
       *
       * ⚠️ 与 DSH 那个同名端点的**行为差别**（都是宿主逼出来的，不是实现偷懒）：
       *   DSH：`sessionController.create({cwd})` —— 精确开在某个目录。
       *   Antigravity：`agentapi new-conversation` **没有 --cwd**，
       *                工作区靠 `ANTIGRAVITY_PROJECT_ID`；而 project 是**一组工作区**
       *                ⇒ 开出来的会话会同时带上同组的所有工作区（保真度损失，改不了）。
       *                详见 `lib/switch-session.mjs` 文件头。
       *
       * ⚠️ 回执字段与 DSH 对齐（`ok/sessionId/workspace/steps/next`），
       *    这样 MCP 那层不用按宿主分叉解析。
       */
      case '/console/switch-session':
      case '/dsh-console/switch-session': {
        // ⭐⭐ 2026-12-13（花园接入）：purpose 从请求体读，缺省 office。
        //    统一规则：`String(body.purpose || '').trim() || 'office'`。
        //    ⚠️ 本宿主的换会话**不读绑定、也不写绑定**（见下），所以 purpose 在这里
        //       只干一件事：**分开幂等键**。不这么做的话，同一个 fromSid 上 office 换过之后，
        //       garden 再来换会直接命中"已换过"的缓存、回一个 **office 的 conversationId**
        //       —— 那就串线了。office 不加前缀 ⇒ 老调用方的幂等口径逐字节不变。
        const purpose = String(body.purpose || '').trim() || 'office'
        const ws = String(body.workspace || '').trim()
        if (!ws) {
          return jsonRes(res, 200, {
            ok: false, code: 'no-workspace',
            error: '必须显式给 workspace：本宿主没有 sessionController，工作区只能由 project 反查，'
              + '而反查需要一个确定的目录。不知道开在哪就不开 —— 瞎开会开在当前前台项目里。',
          })
        }
        const fromSid = String(body.fromSessionId || '').trim()

        // ── 防重 / 幂等（修复方案第 7 块）──────────────────────────────
        // ⚠️ 必须放在 startNewConversation 之前：放后面就已经开了。
        // ⚠️ 幂等键带 purpose（office 前缀为空）—— 理由见上面那段注释。
        const dedupeKey = `${purpose === 'office' ? '' : purpose + ':'}${fromSid || `(ws:${ws})`}`
        const nowMs = Date.now()

        // ① 已经换成功过 ⇒ 回同一个结果，不再开
        const prevDone = switchDone.get(dedupeKey)
        if (prevDone && (nowMs - prevDone.at) < SWITCH_DONE_TTL_MS) {
          return jsonRes(res, 200, {
            ok: true,
            duplicate: true,
            sessionId: prevDone.sessionId,
            workspace: prevDone.workspace,
            steps: { projectResolved: true, conversationStarted: true, deduped: true },
            next: `这个会话已经换过了（${prevDone.sessionId}），没有重复开新的。`,
          })
        }
        if (prevDone) switchDone.delete(dedupeKey)

        // ② 有在途的 ⇒ 挡住并发（连点/重试）
        const prevInflight = switchInflight.get(dedupeKey)
        if (prevInflight && (nowMs - prevInflight) < SWITCH_INFLIGHT_TTL_MS) {
          return jsonRes(res, 200, {
            ok: false,
            code: 'switch-in-progress',
            error: '正在创建接续会话，请等它完成，不要重复点',
          })
        }
        switchInflight.set(dedupeKey, nowMs)

        let r
        try {
          r = await startNewConversation(cfg, {
            workspace: ws,
            prompt: BILI_AUTO_OPEN_PROMPT,
            title: body.title ? String(body.title) : '',
          })
        } finally {
          // ⚠️ 只清自己那把（并发被挡的那次压根没走到这里）
          switchInflight.delete(dedupeKey)
        }

        // ⚠️ 只在**真换成**（会话开起来了）才记幂等：
        //    失败不记，用户重试还能真开一次。
        if (r && r.ok && r.sessionId) {
          switchDone.set(dedupeKey, { sessionId: r.sessionId, workspace: ws, at: Date.now() })
          // 顺手清过期的，别让这张表无限长
          for (const [k, v] of switchDone) {
            if (Date.now() - v.at >= SWITCH_DONE_TTL_MS) switchDone.delete(k)
          }
        }
        // ⭐ 结算连续计数（2026-11-22 补接线，与 DSH 同一套规矩）：
        //    · 换成功 **且** 这条会话真写过交接 ⇒ +1（这才是"一次自动交接"）
        //    · 换成功但没写过交接 ⇒ **计数不动**（既不 +1 也不清零，但要留痕说清为什么）
        //    · 换失败 ⇒ 什么都不动（提醒还挂着，用户重试还能看到那句话）
        //
        //    ⚠️ 为什么必须等换成功才结算：`startNewConversation` 可能因为
        //       "找不到 project" / "没有活着的 hub" 而失败 —— 那时候应用户重试，
        //       不该因为一次失败的开会话把计数推进（那会让标签提前一次）。
        //
        //    ⚠️ 2026-12-13：只对 **office** 换会话结算。自动交接（B 站私信）从来只跟
        //       办公室绑定有关；garden 换一次会话若也走这段，就会把办公室那条连续计数
        //       推进/清掉 —— 那等于花园的动作改了办公室的状态。
        let settled = null
        if (purpose === 'office' && r.ok && fromSid) {
          try {
            const armed = getArmed(cfg, fromSid)
            if (armed) {
              if (armed.handoverWritten) {
                settled = bumpChain(cfg, armed.workspace || ws, { type: 'auto-done', workspace: armed.workspace || ws })
                logDiag(cfg, 'bili_auto_done', { sessionId: fromSid, workspace: armed.workspace, chain: settled.done })
              } else {
                logDiag(cfg, 'bili_auto_switch_without_handover', { sessionId: fromSid, workspace: armed.workspace })
              }
              clearArmed(cfg, fromSid)
            }
          } catch { /* 计数失败不影响换会话本身 */ }
        }
        const next = r.ok
          ? `新会话 ${r.sessionId} 已开在 project ${r.projectId}（含该项目的全部工作区）。`
            + (purpose === 'office'
              ? '办公室还没绑过去——那是新会话读完交接后自己做的（README §2 第 5 步）。'
              // ⭐ 花园换会话的下一步话术：不能再说"办公室还没绑过去"——那会让花园会话
              //    去 bind office，而它该绑的是 garden。同理也**不提任何绑定**：
              //    本端点不写绑定，绑定归新会话自己按 purpose 决定。
              : `这一条是 ${purpose} 用途的换会话，控制面的 office 绑定没有被动过；`
                + `新会话的 ${purpose} 绑定由它自己（按 ${purpose} 用途）去绑。`)
          : undefined
        return jsonRes(res, 200, {
          ...r, workspace: ws,
          // ⚠️ 只在非 office 时才多回一个 `purpose` —— office 的回执字段保持与改动前
          //    完全一致（MCP 那层是按字段名解析的，能不增就不增）。
          ...(purpose === 'office' ? {} : { purpose }),
          ...(fromSid ? { fromSessionId: fromSid } : {}),
          ...(settled ? { chain: settled } : {}),
          ...(next ? { next } : {}),
        })
      }
      case '/console/status': {
        const q = await listQueueState(cfg)
        return jsonRes(res, 200, {
          ok: true,
          service: 'antigravity-console-host',
          startedAt,
          state: {
            ...safeInstanceState(),
            queuedCount: q.queued.length,
            emittedCount: q.emitted.length,
            receivedCount: q.received.length,
            ackedCount: q.acked.length,
            ...stats,
          },
        })
      }
      case '/console/queue/ack': {
        const r = await ackQueueItems(cfg, { eventIds: body.eventIds, sessionId: body.sessionId })
        return jsonRes(res, r.status || 200, r)
      }
      default:
        return jsonRes(res, 404, { ok: false, error: `没有这个端点：${p}` })
    }
  }
}

export async function startCallbackServer(cfg, { port = cfg.callbackPort } = {}) {
  const runtime = { hostPort: '' }
  const handler = createCallbackHandler(cfg, runtime)
  const server = http.createServer(handler)
  const { runtimeFile } = statePaths(cfg)

  function pushWorkspacesToConsole() {
    try {
      const workspaces = collectAntigravityWorkspaces()
      return httpJson(`${cfg.consoleUrl}/agents/${encodeURIComponent(cfg.agentId)}/workspaces`, {
        method: 'POST',
        body: { workspaces, updatedAt: Date.now() },
        timeoutMs: 3500,
      }).catch(() => {})
    } catch {
      return Promise.resolve()
    }
  }


  function saveRuntime(hostPort) {
    writeJsonAtomic(runtimeFile, {
      pid: process.pid,
      hostPort,
      agentId: cfg.agentId,
      consoleUrl: cfg.consoleUrl,
      dataRoot: normalizeDataRoot(cfg.dataRoot),
      updatedAt: new Date().toISOString(),
    })
  }

  function clearRuntimeIfOwned() {
    try {
      const cur = readJson(runtimeFile, null)
      if (cur && cur.pid === process.pid) unlinkSync(runtimeFile)
    } catch { /* ignore */ }
  }

  return new Promise((resolve) => {
    const requested = Number(port) || 0
    const onError = async (e) => {
      if (e.code === 'EADDRINUSE' && requested > 0) {
        const requestedHost = `${cfg.consoleHost}:${requested}`
        if (await probeCallbackHost(cfg, requestedHost)) {
          runtime.hostPort = requestedHost
          logDiag(cfg, 'callback-reuse-existing', { hostPort: runtime.hostPort, scopeHash: cfg.scopeHash })
          resolve({ server: null, reused: true, hostPort: runtime.hostPort, close: async () => {} })
          return
        }

        const fallback = http.createServer(handler)
        fallback.once('error', (e2) => {
          logDiag(cfg, 'callback-listen-failed', { error: String(e2?.message || e2) })
          resolve({ server: null, reused: false, hostPort: '', close: async () => {} })
        })
        fallback.listen(0, cfg.consoleHost, () => {
          runtime.hostPort = `${cfg.consoleHost}:${fallback.address().port}`
          saveRuntime(runtime.hostPort)
          pushWorkspacesToConsole()
          const wsTimer = setInterval(() => { pushWorkspacesToConsole() }, 60_000)
          if (typeof wsTimer.unref === 'function') wsTimer.unref()
          logDiag(cfg, 'callback-listening-fallback', { requested, hostPort: runtime.hostPort, scopeHash: cfg.scopeHash })
          resolve({
            server: fallback,
            reused: false,
            hostPort: runtime.hostPort,
            close: () => new Promise((done) => {
              clearInterval(wsTimer)
              clearRuntimeIfOwned()
              fallback.close(() => done())
            }),
          })
        })
        return
      }
      logDiag(cfg, 'callback-listen-failed', { error: String(e?.message || e) })
      resolve({ server: null, reused: false, hostPort: '', close: async () => {} })
    }

    server.once('error', onError)
    server.listen(requested, cfg.consoleHost, () => {
      runtime.hostPort = `${cfg.consoleHost}:${server.address().port}`
      saveRuntime(runtime.hostPort)
      pushWorkspacesToConsole()
      const wsTimer = setInterval(() => { pushWorkspacesToConsole() }, 60_000)
      if (typeof wsTimer.unref === 'function') wsTimer.unref()
      logDiag(cfg, 'callback-listening', { hostPort: runtime.hostPort, scopeHash: cfg.scopeHash })
      resolve({
        server,
        reused: false,
        hostPort: runtime.hostPort,
        close: () => new Promise((done) => {
          clearInterval(wsTimer)
          clearRuntimeIfOwned()
          server.close(() => done())
        }),
      })
    })
  })
}
