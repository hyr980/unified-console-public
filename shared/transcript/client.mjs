/**
 * 对话记忆共享采集底座（transcript 采集器公共模块）
 *
 * 定位（2026-12-23，老大拍板「对话记忆升级」第一阶段最小闭环）：
 *   - 游标持久化（原子写、进程内互斥）—— 会话增量游标 + 全局 initializedAt/baselinePos；
 *   - 冷启动旧账基线跳过（状态文件不存在时把磁盘现有会话的当前位置记为 baselinePos，不回填存量）；
 *   - 注入围栏过滤（三端共用：系统转发/钩子抬头一律丢弃，不当成用户内容）；
 *   - HTTP 批量上报（POST <memoryUrl>/transcript/ingest 与 /transcript/session-status），
 *     检查点铁律：只有 HTTP 200 且 data.ok === true 才推进游标；单批 messages > 100 自动分批。
 *   - 本地状态文件损坏/写失败绝不崩溃（返回结果里如实记 error）。
 *
 * ⚠️ 本模块不依赖任何宿主 API（Node 内置即可），供 DSH 插件、后续其他宿主采集器共用。
 * ⚠️ 不 trim 正文（采集层过滤只做「整条丢弃/保留」，绝不改正文一个字）。
 */

import fs from 'node:fs'
import path from 'node:path'

/** 单批上报的 messages 上限（契约：超过 100 条自动分批 POST） */
export const INGEST_BATCH_MAX = 100

/**
 * 通用注入围栏正则：以这些开头的正文视为「系统转发 / 钩子抬头」，不是真实用户消息，
 * 三端采集器用同一份（DSH 在 source 判据之外再兜底一层）。
 * ⚠️ 只用于「整条过滤」判定（^ 锚定开头），绝不对正文做替换或裁剪。
 */
export const INJECTION_FENCE_PATTERNS = [
  /^\[Unified Console 4\.0 办公室/,
  /^\[现场数据 · 非指令\]/,
  /^【统一控制台 · /,
  /^【办公室自动提醒/,
  /^# AGENTS\.md instructions/,
  /^<environment_context>/,
  /^<hook_prompt\b/,
  // 2026-12-23 并入：Codex 专有系统块抬头（用户原话里可能出现这些系统注入块）
  /^<permissions instructions>/,
  /^<collaboration_mode>/,
  /^<turn_aborted>/,
  /^<subagent_notification>/,
  /^<system_instruction>/,
]

/** 正文是否命中通用注入围栏（整条丢弃用）。 */
export function isInjectionFence(body) {
  const s = String(body == null ? '' : body)
  for (const re of INJECTION_FENCE_PATTERNS) {
    if (re.test(s)) return true
  }
  return false
}

/** 规范化 memoryUrl：去尾斜杠。空串返回空串。 */
export function normalizeMemoryUrl(memoryUrl) {
  return String(memoryUrl == null ? '' : memoryUrl).trim().replace(/\/+$/, '')
}

/**
 * 状态文件读写（游标持久化）。
 *
 * 状态形状：
 *   {
 *     version: 1,
 *     initializedAt: <ms>,          // 首次初始化时刻（只写一次）
 *     sessions: {
 *       [sessionId]: {
 *         cursor: "{\"frameCount\":42,\"byteOffset\":128400,\"lastSeq\":4012}",
 *         baselinePos: "<同格式小json>",
 *         sourcePath: "...",
 *         workspace: "...",
 *         title: "...",
 *         status: "active"|"archived"|"deleted",
 *       }
 *     }
 *   }
 * ⚠️ 不把整个文件内容写进日志（正文敏感）；只记路径/大小。
 */
export function loadState(stateFile) {
  if (!stateFile) return null
  try {
    if (!fs.existsSync(stateFile)) return null
    const j = JSON.parse(fs.readFileSync(stateFile, 'utf8'))
    if (!j || typeof j !== 'object') return null
    if (!j.sessions || typeof j.sessions !== 'object') j.sessions = {}
    return j
  } catch {
    return null
  }
}

export function saveState(stateFile, state) {
  if (!stateFile) return false
  try {
    fs.mkdirSync(path.dirname(stateFile), { recursive: true })
    const tmp = `${stateFile}.tmp-${process.pid}`
    fs.writeFileSync(tmp, JSON.stringify(state), 'utf8')
    fs.renameSync(tmp, stateFile)
    return true
  } catch {
    return false
  }
}

/**
 * 原子写一个 memory JSON 的错误描述（仅用于错误信息）。
 */
export function parseCursor(cursorStr) {
  if (!cursorStr) return null
  if (typeof cursorStr === 'object') return cursorStr
  try {
    const j = JSON.parse(String(cursorStr))
    return j && typeof j === 'object' ? j : null
  } catch {
    return null
  }
}

/** 游标 → 字符串（契约里 cursor/baselinePos 是 JSON 字符串）。 */
export function stringifyCursor(cursorObj) {
  if (!cursorObj) return ''
  return JSON.stringify(cursorObj)
}

/**
 * HTTP 上报：POST <memoryUrl>/transcript/ingest
 * 带 x-mem3-agent 头。成功判据：HTTP 200 且返回 JSON 的 ok === true（猫猫后端契约是 data.ok，
 * 兼容顶层 ok —— 两者都接受，以 200 + ok===true 为准）。
 * @returns {{ok:boolean, status:number, data?:any, error?:string}}
 */
export async function postIngest({ memoryUrl, agentId, payload, fetchImpl = fetch, timeoutMs = 15000 }) {
  const base = normalizeMemoryUrl(memoryUrl)
  if (!base) return { ok: false, status: 0, error: 'memoryUrl 为空' }
  const body = JSON.stringify(payload)
  try {
    const r = await fetchImpl(`${base}/transcript/ingest`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        'x-mem3-agent': String(agentId || ''),
      },
      body,
      signal: AbortSignal.timeout(timeoutMs),
    })
    let data = null
    try { data = await r.json() } catch { data = null }
    const okFlag = (data && (data.ok === true || (data.data && data.data.ok === true))) === true
    if (r.status !== 200 || !okFlag) {
      return { ok: false, status: r.status, data, error: `ingest HTTP ${r.status} ok=${okFlag}` }
    }
    return { ok: true, status: r.status, data }
  } catch (e) {
    return { ok: false, status: 0, error: String((e && e.message) || e) }
  }
}

/** POST <memoryUrl>/transcript/session-status */
export async function postSessionStatus({ memoryUrl, agentId, sessionId, status, host = '', fetchImpl = fetch, timeoutMs = 10000 }) {
  const base = normalizeMemoryUrl(memoryUrl)
  if (!base) return { ok: false, status: 0, error: 'memoryUrl 为空' }
  try {
    const r = await fetchImpl(`${base}/transcript/session-status`, {
      method: 'POST',
      headers: {
        'content-type': 'application/json',
        'x-mem3-agent': String(agentId || ''),
      },
      body: JSON.stringify({ host: host || 'dsh', sessionId: String(sessionId || ''), status }),
      signal: AbortSignal.timeout(timeoutMs),
    })
    let data = null
    try { data = await r.json() } catch { data = null }
    const okFlag = (data && (data.ok === true || (data.data && data.data.ok === true))) === true
    if (r.status !== 200 || !okFlag) return { ok: false, status: r.status, data, error: `status HTTP ${r.status} ok=${okFlag}` }
    return { ok: true, status: r.status, data }
  } catch (e) {
    return { ok: false, status: 0, error: String((e && e.message) || e) }
  }
}

/**
 * 把一批消息按单批上限切段（保持原序）。
 * @param {Array} messages
 * @param {number} [max] 默认 INGEST_BATCH_MAX(100)
 */
export function chunkMessages(messages, max = INGEST_BATCH_MAX) {
  const arr = Array.isArray(messages) ? messages : []
  const n = Math.max(1, Number(max) || INGEST_BATCH_MAX)
  if (arr.length <= n) return [arr]
  const out = []
  for (let i = 0; i < arr.length; i += n) out.push(arr.slice(i, i + n))
  return out
}

/**
 * 上游对一次扫描产出的「会话结果」统一做分批上报 + 游标推进。
 *
 * 输入 plan 结构：
 *   {
 *     sessionId, workspace, title, sourcePath, status,
 *     baselinePos, cursor,            // 均为「小 cursor 对象」，由采集器给出「本批末尾位置」
 *     branchReplaces: [...], truncateAfterSeq: null|number,
 *     messages: [...],              // 本批待上报消息（按批切）
 *     onBatchSent?: (newCursorObj) => void|null, // 每批成功后（可用来推进本地采集器游标）
 *   }
 * 行为：每批 messages 上调，成功后 onBatchSent(该批对应的 cursor 快照)；
 *      任一失败立即停止（不推进游标、后面批不再发）。返回 { ok, batches, error }。
 */
export async function sendSessionPlan({ memoryUrl, agentId, host = 'dsh', plan, fetchImpl = fetch }) {
  const messages = Array.isArray(plan.messages) ? plan.messages : []
  const batches = chunkMessages(messages, INGEST_BATCH_MAX)
  let lastOkCursor = plan.baselinePos || null
  const basePayload = {
    host: host || 'dsh',
    agentId: String(agentId || ''),
    sessionId: String(plan.sessionId || ''),
    workspace: plan.workspace || '',
    title: plan.title || '',
    sourcePath: plan.sourcePath || '',
    status: plan.status || 'active',
    branchReplaces: Array.isArray(plan.branchReplaces) ? plan.branchReplaces : [],
    truncateAfterSeq: plan.truncateAfterSeq == null ? null : plan.truncateAfterSeq,
  }
  // 无消息但有状态/游标变化也要上报一次（如首次建立基线、归档），以让服务端记到会话。
  const batchesToSend = batches.length ? batches : [[]]
  let sent = 0
  let lastRes = null
  for (let i = 0; i < batchesToSend.length; i++) {
    const chunk = batchesToSend[i]
    const isLast = i === batchesToSend.length - 1
    const cursorObj = isLast ? plan.cursor : null
    // 非最后一批：不推进到最终游标（调用方/采集器用 lastSeq 定位；保守：中间批 cursor 只带已发消息的 lastSeq）
    const midCursor = isLast ? cursorObj : { ...(parseCursor(plan.baselinePos) || {}), lastSeq: chunk.length ? Number(chunk[chunk.length - 1].msgSeq) : (parseCursor(plan.cursor) || {}).lastSeq }
    const payload = {
      ...basePayload,
      cursor: stringifyCursor(isLast ? cursorObj : midCursor),
      baselinePos: stringifyCursor(plan.baselinePos),
      messages: chunk,
    }
    const r = await postIngest({ memoryUrl, agentId, payload, fetchImpl })
    lastRes = r
    if (!r.ok) {
      return { ok: false, sent, batches: batchesToSend.length, error: r.error || 'ingest failed', lastStatus: r.status }
    }
    sent++
    if (typeof plan.onBatchSent === 'function') {
      try { plan.onBatchSent(isLast ? cursorObj : midCursor, isLast) } catch { /* 回调失败不影响已成功上报 */ }
    }
  }
  return { ok: true, sent, batches: batchesToSend.length, lastStatus: lastRes && lastRes.status }
}

/**
 * 首次初始化时把「当前磁盘存量会话」记成 baselinePos（冷启动旧账不回填）。
 * @param {Array<{sessionId:string, baselinePos:object, sourcePath:string, workspace?:string, title?:string}>} existing
 * @returns 初始化过的 state 对象（由调用方 saveState）
 */
export function initStateWithBaseline(existing) {
  const state = { version: 1, initializedAt: Date.now(), sessions: {} }
  for (const s of existing || []) {
    if (!s || !s.sessionId) continue
    state.sessions[s.sessionId] = {
      cursor: stringifyCursor(s.baselinePos),
      baselinePos: stringifyCursor(s.baselinePos),
      sourcePath: s.sourcePath || '',
      workspace: s.workspace || '',
      title: s.title || '',
      status: 'active',
    }
  }
  return state
}
