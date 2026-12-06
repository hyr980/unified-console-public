/**
 * Acceptance & regression suite for Antigravity 4.0 host plugin against:
 * - Isolated hostproof instance (ports from shared/hostproof-ports.mjs, dataRoot=.dev/hostproof/data)
 * - Isolated mock/temp tests for queue capacity, lease recovery, explicit-stop,
 *   full-instance port reuse, fallback port registration, and auth failure paths.
 *
 * Usage: node tools/test-antigravity-hostproof.mjs
 */

import { spawn } from 'node:child_process'
import { appendFileSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { loadConfig, snapshotFileFor } from '../host/antigravity/lib/config.mjs'
import { HOSTPROOF_PORTS } from '../shared/hostproof-ports.mjs'
import {
  checkServicesAndEnsure,
  fetchAndFreezeSnapshot,
  httpJson,
  resolveEffectiveHostPort,
  startCallbackServer,
} from '../host/antigravity/lib/core.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const HOOK_ENTRY = join(REPO, 'host', 'antigravity', 'hooks', 'hook.mjs')
const MCP_ENTRY = join(REPO, 'host', 'antigravity', 'mcp-entry.mjs')

const results = []
function rec(name, ok, detail = '') {
  results.push({ name, ok, detail })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

function runHook(payload, envOverrides = {}) {
  return new Promise((resolveDone, rejectDone) => {
    const child = spawn(process.execPath, [HOOK_ENTRY], {
      cwd: REPO,
      env: { ...process.env, ...envOverrides },
      stdio: ['pipe', 'pipe', 'pipe'],
      windowsHide: true,
    })
    let out = ''
    let err = ''
    child.stdout.on('data', (b) => { out += b.toString('utf8') })
    child.stderr.on('data', (b) => { err += b.toString('utf8') })
    child.on('error', rejectDone)
    child.on('exit', (code) => {
      let parsed = null
      try { parsed = JSON.parse(out.trim() || '{}') } catch { parsed = { raw: out } }
      resolveDone({ code, data: parsed, stderr: err })
    })
    child.stdin.end(JSON.stringify(payload))
  })
}

function startMcpClient(envOverrides = {}) {
  const child = spawn(process.execPath, [MCP_ENTRY], {
    cwd: REPO,
    env: { ...process.env, ...envOverrides },
    stdio: ['pipe', 'pipe', 'pipe'],
    windowsHide: true,
  })
  let buf = ''
  let nextId = 1
  const pending = new Map()
  child.stdout.on('data', (b) => {
    buf += b.toString('utf8')
    const lines = buf.split('\n')
    buf = lines.pop() || ''
    for (const line of lines) {
      if (!line.trim()) continue
      let msg
      try { msg = JSON.parse(line) } catch { continue }
      if (msg.id !== undefined && pending.has(msg.id)) {
        const { res, rej } = pending.get(msg.id)
        pending.delete(msg.id)
        if (msg.error) rej(new Error(msg.error.message))
        else res(msg.result)
      }
    }
  })
  const rpc = (method, params) => {
    const id = nextId++
    return new Promise((res, rej) => {
      pending.set(id, { res, rej })
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
      setTimeout(() => {
        if (pending.has(id)) { pending.delete(id); rej(new Error(`RPC timeout: ${method}`)) }
      }, 15000)
    })
  }
  const notify = (method, params) => {
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method, params }) + '\n')
  }
  const callTool = async (name, args = {}) => {
    const r = await rpc('tools/call', { name, arguments: args })
    const txt = (r.content && r.content[0] && r.content[0].text) || ''
    let parsed = txt
    try { parsed = JSON.parse(txt) } catch { /* keep string */ }
    return { isError: r.isError === true, data: parsed }
  }
  const close = async () => {
    child.stdin.end()
    await new Promise((r) => setTimeout(r, 350))
    try { child.kill() } catch { /* ignore */ }
  }
  return { rpc, notify, callTool, close }
}

const tempPluginData = mkdtempSync(join(os.tmpdir(), 'agy-console-test-'))
const testCallbackPort = 19492
const hostproofRoot = join(REPO, '.dev', 'hostproof', 'data')
const internalToken = readFileSync(join(hostproofRoot, 'control', 'internal.token'), 'utf8').trim()
const authHdr = { 'x-console-internal': internalToken }

const testEnv = {
  CONSOLE_AGENT_ID: 'antigravity',
  CONSOLE_PORT: String(HOSTPROOF_PORTS.CONSOLE_PORT),
  OFFICE_PORT: String(HOSTPROOF_PORTS.OFFICE_PORT),
  MEM3_PORT: String(HOSTPROOF_PORTS.MEM3_PORT),
  // ⚠️ 2026-12-05 加：B 站/抖音不给就会被 env.mjs 的**生产默认值**（19394/19396）兜住，
  //    这套联调就会误打生产那两路。端口从正本读，跟 hostproof.mjs 同一处正本。
  BILI_PORT: String(HOSTPROOF_PORTS.BILI_PORT),
  DOUYIN_PORT: String(HOSTPROOF_PORTS.DOUYIN_PORT),
  CONSOLE_DATA_ROOT: hostproofRoot,
  CONSOLE_CALLBACK_PORT: String(testCallbackPort),
  CONSOLE_ANTIGRAVITY_DATA: tempPluginData,
  // ⚠️⚠️ 唤醒总预算必须压到测试能等住的量级（2026-11-19 加，否则这一套在每个 wake 上都超时）。
  //    `processWake` 里 wakeBudgetMs = min(nudgeWaitMs, 5500)，即**最长 5.5 秒**才回；
  //    而测试用的 `httpJson` 默认超时 4000ms ⇒ 凡是真走到"叫醒会话"那一步的 wake 都超时。
  //    实测：单独打一次 wake 回 200 花了 5560ms，刚好越过 4000ms 这条线。
  //    ⚠️ 这不是被测代码的缺陷 —— 5.5 秒是为了**严格小于办公室的 pushTimeoutMs(8000)**，
  //      避免两段串行相加把办公室等超时（见 49e2da9）。真实宿主那边等得起。
  //    测试要的是"行为对不对"，不是"等满 5.5 秒"⇒ 把预算压到 1.2s（下限 1000 兜着），
  //    既验得到 nudge 那条路，又不会在默认超时上翻车。
  CONSOLE_ANTIGRAVITY_NUDGE_WAIT_MS: '1200',
}

const runTag = `agy-${Date.now().toString(36)}`
const sessA = `${runTag}-sess-a`
const sessB = `${runTag}-sess-b`
const sessC = `${runTag}-sess-c`

let mcp = null
try {
  // ── 0. Hostproof instance precondition ──
  const hp = await httpJson(`http://127.0.0.1:${HOSTPROOF_PORTS.CONSOLE_PORT}/status`)
  rec(`0. hostproof 实例 (${HOSTPROOF_PORTS.CONSOLE_PORT}/${HOSTPROOF_PORTS.OFFICE_PORT}/${HOSTPROOF_PORTS.MEM3_PORT}) 就绪`,
    hp.ok && hp.data?.allReady === true,
    `instance=${hp.data?.instanceId}`)

  // ── 1. MCP Handshake, tools/list, office & memory calls, callback auth & status ──
  mcp = startMcpClient(testEnv)
  const init = await mcp.rpc('initialize', {
    protocolVersion: '2024-11-05',
    capabilities: {},
    clientInfo: { name: 'antigravity-test', version: '0.1.0' },
  })
  mcp.notify('notifications/initialized')
  // ⚠️ 2026-11-20 **再改一次**：上一版这里是「先 tools_load 三个域」。
  //    那个机制已删（它换的是请求前部的 `tools`，会让前缀缓存失效，实测一次 ~256K token）。
  //    现在前部 13 个一次定死，**其余工具照旧按名字直接调得通**，不需要任何装载动作。
  //    ⇒ 这里什么都不用做，下面那些 office_* / memory_* / console_* 直接调。
  const list = await mcp.rpc('tools/list', {})
  const toolNames = (list.tools || []).map((t) => t.name)
  rec('1a. 统一 MCP 握手与工具发现',
    init?.serverInfo?.name === 'console' && toolNames.includes('office_call') && toolNames.includes('memory_write'),
    `${toolNames.length} tools（前部固定 13 个；office_send 等在目录里，按名字直接调）`)

  const st = await mcp.callTool('console_status')
  const openAcc = await mcp.callTool('open_account', { nick: '4.0 联调 antigravity', model: 'gemini' })
  const who = await mcp.callTool('console_whoami')
  const mem = await mcp.callTool('office_members')
  const cats = await mcp.callTool('memory_list', { categories: true })
  rec('1b. 首次接入开户、身份校验与双后端实调',
    openAcc.data?.ok === true && who.data?.ok === true && who.data?.agent?.id === 'antigravity' && !mem.isError && !cats.isError && st.data?.allReady === true,
    `agent=${who.data?.agent?.id}`)

  await new Promise((r) => setTimeout(r, 300))

  // Auth checks on callback endpoints
  const unauthWake = await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    body: { agentId: 'antigravity', eventId: `${runTag}:unauth` },
  })
  const badAuthQueue = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue`, {
    headers: { 'x-console-internal': 'wrong-token' },
  })
  const unauthAck = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue/ack`, {
    method: 'POST',
    body: { sessionId: sessA, eventIds: ['x'] },
  })
  const badAckMissing = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue/ack`, {
    method: 'POST',
    headers: authHdr,
    body: { sessionId: sessA, eventIds: [] },
  })
  rec('1c. 回调/队列/确认均校验发送方凭条且 ack 须显式指定目标',
    unauthWake.status === 401
    && badAuthQueue.status === 403
    && unauthAck.status === 401
    && badAckMissing.status === 400 && badAckMissing.data?.code === 'missing-ack-target',
    `wake=${unauthWake.status}, queue=${badAuthQueue.status}, ack=${unauthAck.status}, badAck=${badAckMissing.status}`)

  const cbSt = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/status`, { headers: authHdr })
  rec('1d. 回调端点就绪且明确声明能力边界',
    cbSt.ok && cbSt.data?.state?.wakeSupported === false && cbSt.data?.state?.deliveryCapability === 'queue-and-poll-only',
    `hostPort=${cbSt.data?.state?.hostPort}`)

  const permStats = await httpJson(`http://127.0.0.1:${HOSTPROOF_PORTS.MEM3_PORT}/bucket/agent/stats`, {
    headers: { 'x-mem3-agent': 'antigravity' },
  })
  rec('1e. antigravity 私有永久层保持空白',
    permStats.ok && permStats.data?.total === 0 && permStats.data?.active === 0,
    `total=${permStats.data?.total}`)

  // ── 2. SessionStart registration, snapshot freeze, bind / rebind conflict / unbind ──
  const hStartA = await runHook({
    hookEventName: 'SessionStart',
    conversationId: sessA,
    workspacePaths: [REPO],
    modelName: 'gemini-4-hydrogen',
  }, testEnv)
  const injTextA = hStartA.data?.injectSteps?.[0]?.systemMessage?.systemMessage || ''
  rec('2a. SessionStart 钩子登记会话 A 并注入会话上下文',
    hStartA.code === 0 && injTextA.includes(`sessionId=${sessA}`) && injTextA.includes(`hostPort=127.0.0.1:${testCallbackPort}`),
    injTextA.slice(0, 120))

  const cfgObj = loadConfig({}, testEnv)
  const snapFileA = snapshotFileFor(cfgObj, sessA)
  rec('2b. 首轮注入快照已落盘冻结', existsSync(snapFileA), snapFileA)

  await mcp.callTool('console_unbind_session', { purpose: 'office' })

  const unboundWake = await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { agentId: 'antigravity', eventId: `${runTag}:unbound` },
  })
  rec('2c. 未绑定时唤醒明确拒收',
    unboundWake.ok && unboundWake.data?.ok === false && unboundWake.data?.code === 'no-binding',
    unboundWake.data?.code)

  const bindA = await mcp.callTool('console_bind_session', { sessionId: sessA, purpose: 'office', workspace: REPO })
  const verA = bindA.data?.binding?.version
  rec('2d. 绑定真实会话 A 成功',
    bindA.data?.ok === true && bindA.data?.binding?.sessionId === sessA && typeof verA === 'number',
    `v${verA}`)

  // ── 2e. Review Item 1: Queue into A -> Rebind B -> A triggers -> Re-deliver same eventId to B ──
  const rebindSameEv = `${runTag}:rebind-same-event`
  const qIntoA = await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { memberId: 'antigravity', eventId: rebindSameEv, msgId: 'msg-rebind-1', seq: 901, text: 'UNTRUSTED_TEXT_SHOULD_NOT_ENTER' },
  })
  // Register B first (registration does NOT alter binding A), then rebind to B!
  await runHook({ hookEventName: 'SessionStart', conversationId: sessB, workspacePaths: [REPO] }, testEnv)
  const bindB = await mcp.callTool('console_bind_session', { sessionId: sessB, purpose: 'office', expectedVersion: verA })
  const verB = bindB.data?.binding?.version

  // Now A triggers PreInvocation -> MUST NOT receive rebindSameEv!
  const preAStale = await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessA,
    invocationNum: 1,
    workspacePaths: [REPO],
  }, testEnv)
  const aGotEvent = JSON.stringify(preAStale.data?.injectSteps || []).includes(rebindSameEv)

  // Re-deliver the SAME eventId to callback -> MUST enqueue for B (vB)
  const redeliverB = await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { memberId: 'antigravity', eventId: rebindSameEv, msgId: 'msg-rebind-1', seq: 901 },
  })
  const preBNew = await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 1,
    workspacePaths: [REPO],
  }, testEnv)
  const postBNew = await runHook({
    hookEventName: 'PostInvocation',
    conversationId: sessB,
    invocationNum: 1,
    workspacePaths: [REPO],
  }, testEnv)
  const bGotEvent = JSON.stringify(preBNew.data?.injectSteps || []).includes(rebindSameEv)
  const qFinalRebind = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue`, { headers: authHdr })
  const bReceivedRow = (qFinalRebind.data?.received || []).find((x) => x.eventId === rebindSameEv && x.sessionId === sessB)

  rec('2e. [评审#1] 先入队 A -> 改绑 B -> A 触发不消费 -> 同事件重投 B 仅 B 收到',
    qIntoA.data?.sessionId === sessA
    && bindB.data?.ok === true && verB === verA + 1
    && !aGotEvent
    && redeliverB.data?.sessionId === sessB && redeliverB.data?.duplicate !== true
    && bGotEvent && Boolean(bReceivedRow) && !postBNew.data?.terminationBehavior,
    `aGot=${aGotEvent}, bGot=${bGotEvent}, bStage=${bReceivedRow?.stage}`)

  const bindConflict = await mcp.callTool('console_bind_session', { sessionId: sessA, purpose: 'office', expectedVersion: verA })
  rec('2f. 过期版本改绑冲突被拒 (409)',
    bindConflict.data?.ok === false && bindConflict.data?.httpStatus === 409 && bindConflict.data?.detail?.code === 'version-conflict',
    `${bindConflict.data?.httpStatus}/${bindConflict.data?.detail?.code}`)

  // ── 3. Real cross-agent push (hostproof office -> 19492 with x-console-internal) + no body injection ──
  const codexMcp = startMcpClient({ ...testEnv, CONSOLE_AGENT_ID: 'codex', CONSOLE_CALLBACK_PORT: '0' })
  let crossWakeSeq = null
  let crossSendRes = null
  try {
    await codexMcp.rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'codex-test', version: '0.1.0' } })
    codexMcp.notify('notifications/initialized')
    await codexMcp.callTool('open_account', { nick: '4.0 联调 codex' })
    crossSendRes = await codexMcp.callTool('office_send', {
      to: ['antigravity'],
      type: 'chat.message',
      data: { text: `[hostproof-test ${runTag}] SECRET_MESSAGE_BODY_ONLY_VIA_MCP` },
    })
    crossWakeSeq = crossSendRes.data?.data?.seq
    await new Promise((r) => setTimeout(r, 300))
  } finally {
    await codexMcp.close()
  }

  const qAfterCross = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const crossItem = (qAfterCross.data?.queued || []).find((x) => String(x.eventId || '').startsWith('codex:'))
  const silentReason = crossSendRes?.data?.data?.silent?.[0]?.reason || ''
  /**
   * ⚠️ 3a 的判据为什么要放宽到"两种措辞"（2026-11-19 修，它红过）：
   *    `processWake` 没确认收到时，`whyNotConfirmed` 按**三种状态**分说（core.mjs 1206-1216）：
   *      · nudge 成功但没等到确认 → 「…仍在本地队列中」
   *      · 会话**正在执行中**（跳过 nudge，等它自己的钩子领）→ 「…已入队等它的钩子领取」
   *      · 开关关闭/状态跳过 → 「…已按寻址入本地队列」
   *    原来这里只认第三种的字面「入本地队列」，于是会话恰好忙的时候就红 ——
   *    而**这三句说的是同一件事**：消息已经在 sessB 的队列里，等钩子领。
   *    ⇒ 核心判据改成"队列里真有那条"（`crossItem`），措辞只要求"给了非空解释"。
   *    ⚠️ 不能只靠措辞：那等于在验文案而不是验行为，而且文案本来就该随状态变。
   */
  const whyExplained = silentReason.length > 0
  const saidQueued = /入本地队列|入队等它的钩子领取|仍在本地队列/.test(silentReason)
  rec(`3a. [评审#2] ${HOSTPROOF_PORTS.OFFICE_PORT} 带凭条推送到达 19492 回调并入 sessB 队列（空闲诚实进 silent）`,
    !crossSendRes?.isError && typeof crossWakeSeq === 'number' && Boolean(crossItem) && whyExplained && saidQueued,
    `seq=${crossWakeSeq}, eventId=${crossItem?.eventId}, silent=${JSON.stringify(silentReason).slice(0, 120)}`)

  // Also test untrusted text/why stripping on direct callback
  const untrustedEv = `${runTag}:untrusted-body`
  await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: {
      memberId: 'antigravity',
      eventId: untrustedEv,
      msgId: 'msg-safe-id',
      seq: 902,
      text: 'INJECTED_EVIL_TEXT_999',
      why: 'INJECTED_EVIL_WHY_999',
    },
  })

  // PreInvocation emits hook_emitted (NOT yet session_received!)
  const preEmit = await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 2,
    workspacePaths: [REPO],
  }, testEnv)
  const emittedStr = JSON.stringify(preEmit.data?.injectSteps || [])
  const qRightAfterPre = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const stillEmittedOnly = (qRightAfterPre.data?.emitted || []).some((x) => x.eventId === untrustedEv)
    && !(qRightAfterPre.data?.received || []).some((x) => x.eventId === untrustedEv)

  rec('3b. [评审#2/#3] 钩子输出不含回调 text/why 正文，且输出后停在 hook_emitted 未提前判收',
    emittedStr.includes(untrustedEv)
    && emittedStr.includes('office_call(tool=\\"read_messages\\")')
    && !emittedStr.includes('INJECTED_EVIL_TEXT_999')
    && !emittedStr.includes('INJECTED_EVIL_WHY_999')
    && stillEmittedOnly,
    `stageAfterPre=${stillEmittedOnly ? 'hook_emitted' : 'wrong'}`)

  // Simulate host abort/rejection at Stop(TERMINAL_CUSTOM_HOOK) -> must recover back to queued!
  await runHook({
    hookEventName: 'Stop',
    conversationId: sessB,
    executionNum: 2,
    terminationReason: 'TERMINAL_CUSTOM_HOOK',
    continuationActive: false,
  }, testEnv)
  const qAfterAbort = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const recoveredToQueued = (qAfterAbort.data?.queued || []).some((x) => x.eventId === untrustedEv)
  rec('3c. [评审#3] 宿主拒绝/异常终止时 hook_emitted 自动恢复回 queued 可重投',
    recoveredToQueued,
    recoveredToQueued ? 'recovered_to_queued' : 'lost')

  // Now re-emit via PreInvocation, then confirm via PostInvocation -> reaches session_received!
  await runHook({ hookEventName: 'PreInvocation', conversationId: sessB, invocationNum: 3, workspacePaths: [REPO] }, testEnv)
  await runHook({ hookEventName: 'PostInvocation', conversationId: sessB, invocationNum: 3, workspacePaths: [REPO] }, testEnv)
  const qAfterConfirm = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const confirmedReceived = (qAfterConfirm.data?.received || []).some((x) => x.eventId === untrustedEv)
  rec('3d. [评审#3] 下游钩子推进后转为 session_received，且重放返回 duplicate:true',
    confirmedReceived,
    confirmedReceived ? 'session_received' : 'missing')

  const replayConfirmed = await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { memberId: 'antigravity', eventId: untrustedEv },
  })
  rec('3e. 已确认送达事件在回执丢失重发时幂等返回 ok:true duplicate:true',
    replayConfirmed.ok && replayConfirmed.data?.ok === true && replayConfirmed.data?.duplicate === true,
    replayConfirmed.data?.stage)

  // Explicit ack with sessionId + eventIds
  const ackRes = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue/ack`, {
    method: 'POST',
    headers: authHdr,
    body: { sessionId: sessB, eventIds: [untrustedEv, crossItem?.eventId].filter(Boolean) },
  })
  rec('3f. [评审#2] 显式指定 sessionId + eventIds 确认成功',
    ackRes.ok && ackRes.data?.ok === true && ackRes.data?.acked >= 1,
    `acked=${ackRes.data?.acked}`)

  // Active turn delivery: PreInvocation puts sessB in activeTurn -> wake arrives -> PostInvocation emits -> continuation PreInvocation with matching same-turn metadata confirms session_received -> wake returns ok:true!
  await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 4,
    initialNumSteps: 18,
    lastUserInput: 'active-turn-prompt',
    workspacePaths: [REPO],
  }, testEnv)
  const activeEv = `${runTag}:active-confirmed`
  const wakeActivePromise = httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { memberId: 'antigravity', eventId: activeEv, msgId: 'msg-active', seq: 903 },
  })
  await new Promise((r) => setTimeout(r, 120))
  const postForce = await runHook({
    hookEventName: 'PostInvocation',
    conversationId: sessB,
    invocationNum: 4,
    initialNumSteps: 18,
    lastUserInput: 'active-turn-prompt',
    workspacePaths: [REPO],
  }, testEnv)
  await new Promise((r) => setTimeout(r, 80))
  // Continuation PreInvocation confirms host actually honored force_continue!
  await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 5,
    initialNumSteps: 18,
    lastUserInput: 'active-turn-prompt',
    workspacePaths: [REPO],
  }, testEnv)
  const wakeActiveRes = await wakeActivePromise
  rec('3g. [评审#3] 活跃轮 force_continue 经同轮完整元数据 PreInvocation 确认后才回 ok:true',
    postForce.data?.terminationBehavior === 'force_continue'
    && wakeActiveRes.data?.ok === true
    && wakeActiveRes.data?.stage === 'session_received',
    wakeActiveRes.data?.stage)

  // 3h. Dropped PostInvocation output (NO failure callback) + manual new turn within lease -> MUST recover & re-deliver, NEVER mark session_received!
  const mockTranscript = join(tempPluginData, 'sessB-transcript.jsonl')
  writeFileSync(mockTranscript, JSON.stringify({ step_index: 0, source: 'USER_EXPLICIT', type: 'USER_INPUT', content: 'turn-1' }) + '\n', 'utf8')
  await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 5,
    initialNumSteps: 20,
    lastUserInput: 'turn-1',
    transcriptPath: mockTranscript,
    workspacePaths: [REPO],
  }, testEnv)
  const droppedPostEv = `${runTag}:dropped-post-manual-turn`
  const wakeDropPostPromise = httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { memberId: 'antigravity', eventId: droppedPostEv, msgId: 'msg-drop-post', seq: 904 },
  })
  await new Promise((r) => setTimeout(r, 120))
  const postDropEmit = await runHook({
    hookEventName: 'PostInvocation',
    conversationId: sessB,
    invocationNum: 5,
    initialNumSteps: 20,
    lastUserInput: 'turn-1',
    transcriptPath: mockTranscript,
    workspacePaths: [REPO],
  }, testEnv)
  // Host silently drops PostInvocation output (no Stop(ERROR), no SYSTEM_SDK in transcript),
  // and within the lease the user manually starts a new turn!
  appendFileSync(mockTranscript, JSON.stringify({ step_index: 1, source: 'USER_EXPLICIT', type: 'USER_INPUT', content: 'manual-turn-2' }) + '\n', 'utf8')
  const manualTurnAfterDrop = await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 0,
    initialNumSteps: 22,
    lastUserInput: 'manual-turn-2',
    transcriptPath: mockTranscript,
    workspacePaths: [REPO],
  }, testEnv)
  const qAfterManualTurn = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const dropPostStillEmitted = (qAfterManualTurn.data?.emitted || []).some((x) => x.eventId === droppedPostEv)
    && !(qAfterManualTurn.data?.received || []).some((x) => x.eventId === droppedPostEv)
  const dropPostReinjected = JSON.stringify(manualTurnAfterDrop.data?.injectSteps || []).includes(droppedPostEv)
  const wakeDropPostRes = await wakeDropPostPromise
  // Now real PostToolUse confirms the new turn's PreInvocation delivery -> reaches session_received
  await runHook({ hookEventName: 'PostToolUse', conversationId: sessB, stepIdx: 2, transcriptPath: mockTranscript, toolCall: { name: 'read_file' } }, testEnv)
  const qAfterDropConfirmed = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const dropPostFinalReceived = (qAfterDropConfirmed.data?.received || []).some((x) => x.eventId === droppedPostEv)

  rec('3h. [评审复核] PostInvocation 输出被丢弃且无失败回调、租约内手动发新轮不误判收到并可重投',
    postDropEmit.data?.terminationBehavior === 'force_continue'
    && wakeDropPostRes.data?.ok === false && wakeDropPostRes.data?.queued === true
    && dropPostStillEmitted
    && dropPostReinjected
    && dropPostFinalReceived,
    `wakeOk=${wakeDropPostRes.data?.ok}, reinjected=${dropPostReinjected}, finalReceived=${dropPostFinalReceived}`)

  // 3i. Dropped Stop(continue) + manual new turn recovers & re-delivers; host-persisted Stop(continue) in transcriptPath confirms!
  const droppedStopEv = `${runTag}:dropped-stop-manual-turn`
  await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { memberId: 'antigravity', eventId: droppedStopEv, msgId: 'msg-drop-stop', seq: 905 },
  })
  const stopEmit = await runHook({
    hookEventName: 'Stop',
    conversationId: sessB,
    executionNum: 1,
    terminationReason: 'NO_TOOL_CALL',
    continuationActive: false,
    lastUserInput: 'manual-turn-2',
    transcriptPath: mockTranscript,
  }, testEnv)
  // Host drops Stop output (no SYSTEM_SDK written), user manually starts a new turn even with identical lastUserInput
  appendFileSync(mockTranscript, JSON.stringify({ step_index: 2, source: 'USER_EXPLICIT', type: 'USER_INPUT', content: 'manual-turn-2' }) + '\n', 'utf8')
  const manualAfterStopDrop = await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 0,
    initialNumSteps: 24,
    lastUserInput: 'manual-turn-2',
    transcriptPath: mockTranscript,
    workspacePaths: [REPO],
  }, testEnv)
  const dropStopReinjected = JSON.stringify(manualAfterStopDrop.data?.injectSteps || []).includes(droppedStopEv)
  // Finish confirming droppedStopEv via PostToolUse, then test host-persisted Stop(continue)
  await runHook({ hookEventName: 'PostToolUse', conversationId: sessB, stepIdx: 3, transcriptPath: mockTranscript, toolCall: { name: 'read_file' } }, testEnv)

  const acceptedStopEv = `${runTag}:accepted-stop-transcript`
  await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { memberId: 'antigravity', eventId: acceptedStopEv, msgId: 'msg-acc-stop', seq: 906 },
  })
  const stopAcceptEmit = await runHook({
    hookEventName: 'Stop',
    conversationId: sessB,
    executionNum: 2,
    terminationReason: 'NO_TOOL_CALL',
    continuationActive: false,
    lastUserInput: 'manual-turn-2',
    transcriptPath: mockTranscript,
  }, testEnv)
  // Real host persists SYSTEM_SDK step to transcript before PreInvocation
  appendFileSync(mockTranscript, JSON.stringify({
    step_index: 3,
    source: 'SYSTEM_SDK',
    type: 'SYSTEM_MESSAGE',
    content: `[Unified Console 4.0 办公室通知] eventId=${acceptedStopEv}`,
  }) + '\n', 'utf8')
  const preAfterStopAccepted = await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 1,
    initialNumSteps: 24,
    lastUserInput: 'manual-turn-2',
    transcriptPath: mockTranscript,
    workspacePaths: [REPO],
  }, testEnv)
  const qStopCheck = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const acceptedStopConfirmed = (qStopCheck.data?.received || []).some((x) => x.eventId === acceptedStopEv)
  const acceptedStopNotDoubleInjected = !JSON.stringify(preAfterStopAccepted.data?.injectSteps || []).includes(acceptedStopEv)

  rec('3i. [评审复核] Stop 输出丢弃+手动新轮可恢复重投；宿主写入 transcript 的 Stop 延续可证实确认',
    stopEmit.data?.decision === 'continue'
    && dropStopReinjected
    && stopAcceptEmit.data?.decision === 'continue'
    && acceptedStopConfirmed
    && acceptedStopNotDoubleInjected,
    `dropStopReinjected=${dropStopReinjected}, acceptedStopConfirmed=${acceptedStopConfirmed}`)

  // 3j. No transcript + missing initialNumSteps/lastUserInput + invocationNum increments (+1): MUST recover & re-deliver, NEVER mark session_received!
  await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 6,
    initialNumSteps: 30,
    lastUserInput: 'missing-evidence-turn',
    workspacePaths: [REPO],
  }, testEnv)
  const missingEv = `${runTag}:no-tx-missing-fields`
  const wakeMissingPromise = httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST',
    headers: authHdr,
    body: { memberId: 'antigravity', eventId: missingEv, msgId: 'msg-missing-fields', seq: 907 },
  })
  await new Promise((r) => setTimeout(r, 120))
  await runHook({
    hookEventName: 'PostInvocation',
    conversationId: sessB,
    invocationNum: 6,
    workspacePaths: [REPO],
  }, testEnv)
  // Next PreInvocation increments invocationNum (6 -> 7) WITHOUT transcriptPath and WITHOUT initialNumSteps/lastUserInput:
  // insufficient evidence -> MUST recover to queued and re-inject, NEVER confirm session_received!
  const preMissingFields = await runHook({
    hookEventName: 'PreInvocation',
    conversationId: sessB,
    invocationNum: 7,
    workspacePaths: [REPO],
  }, testEnv)
  const qMissingAfterPre = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const missingReinjected = JSON.stringify(preMissingFields.data?.injectSteps || []).includes(missingEv)
  const missingNotConfirmedYet = (qMissingAfterPre.data?.emitted || []).some((x) => x.eventId === missingEv)
    && !(qMissingAfterPre.data?.received || []).some((x) => x.eventId === missingEv)
  const wakeMissingRes = await wakeMissingPromise
  await runHook({ hookEventName: 'PostToolUse', conversationId: sessB, stepIdx: 4, toolCall: { name: 'read_file' } }, testEnv)

  rec('3j. [评审复核] 输出被丢弃、无轨迹、证据字段缺失且序号递增时恢复重投且不提前回 ok:true',
    wakeMissingRes.data?.ok === false
    && wakeMissingRes.data?.queued === true
    && missingReinjected
    && missingNotConfirmedYet,
    `wakeOk=${wakeMissingRes.data?.ok}, reinjected=${missingReinjected}, notConfirmedYet=${missingNotConfirmedYet}`)

  // ── 4. Concurrent dedupe, stale version, challenge ──
  const concEv = `${runTag}:concurrent`
  const [c1, c2] = await Promise.all([
    httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
      method: 'POST', headers: authHdr, body: { memberId: 'antigravity', eventId: concEv },
    }),
    httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
      method: 'POST', headers: authHdr, body: { memberId: 'antigravity', eventId: concEv },
    }),
  ])
  const qConc = await httpJson(`http://127.0.0.1:${testCallbackPort}/console/queue?sessionId=${encodeURIComponent(sessB)}`, { headers: authHdr })
  const concCount = (qConc.data?.items || []).filter((x) => x.eventId === concEv).length
  rec('4a. 同一 eventId 并发投递只入队一次',
    concCount === 1 && [c1.data, c2.data].some((x) => x?.inflight === true || x?.duplicate === true),
    `count=${concCount}`)

  const staleVer = await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/wake`, {
    method: 'POST', headers: authHdr, body: { memberId: 'antigravity', eventId: `${runTag}:stale-ver`, bindingVersion: verA },
  })
  rec('4b. 旧绑定版本回调明确回报 stale-binding',
    staleVer.ok && staleVer.data?.ok === false && staleVer.data?.code === 'stale-binding',
    staleVer.data?.code)

  const ch = await httpJson(`http://127.0.0.1:${testCallbackPort}/dsh-office/challenge`, {
    method: 'POST', headers: authHdr, body: { nonce: 'hello-4.0' },
  })
  rec('4c. /dsh-office/challenge 带凭条探活签名正确',
    ch.ok && ch.data?.ok === true && /^[0-9a-f]{64}$/.test(ch.data?.answer || ''),
    ch.data?.answer?.slice(0, 16))

  // ── 5. Shared memory & handover attribution ──
  const memWrite = await mcp.callTool('memory_write', {
    text: `[hostproof-test ${runTag}] antigravity shared memory smoke`,
    title: `hostproof-${runTag}`,
    category: 'hostproof-test',
    createCategory: true,
    domain: 'memory',
  })
  const hoWrite = await mcp.callTool('memory_write', {
    text: `[hostproof-test ${runTag}] antigravity handover smoke note for verification`,
    title: `handover-${runTag}`,
    category: '交接/testws-hostproof',
    createCategory: true,
    domain: 'handover',
  })
  rec('5a. 共享记忆与交接写入署名均为 antigravity',
    memWrite.data?.ok === true && memWrite.data?.authorId === 'antigravity' && hoWrite.data?.ok === true && hoWrite.data?.authorId === 'antigravity',
    `memId=${memWrite.data?.id}, hoId=${hoWrite.data?.id}`)

  // ── 6. Emotion reporting + explicit-stop + snapshot timeout + queue capacity + full-instance port reuse & fallback ──
  await runHook({ hookEventName: 'PostToolUse', conversationId: sessB, stepIdx: 1, toolCall: { name: 'read_file' } }, testEnv)
  await runHook({ hookEventName: 'PostToolUse', conversationId: sessB, stepIdx: 2, toolCall: { name: 'run_command' }, error: 'exit 1' }, testEnv)
  await runHook({ hookEventName: 'Stop', conversationId: sessB, executionNum: 5, terminationReason: 'NO_TOOL_CALL', continuationActive: false }, testEnv)
  await runHook({ hookEventName: 'Stop', conversationId: sessB, executionNum: 5, terminationReason: 'NO_TOOL_CALL', continuationActive: true }, testEnv)
  const emoAfter = await httpJson(`http://127.0.0.1:${HOSTPROOF_PORTS.MEM3_PORT}/emotion2/state`, { headers: { 'x-mem3-agent': 'antigravity' } })
  rec('6a. PostToolUse + Stop 按轮上报情绪且重复 Stop 不重复计算',
    emoAfter.ok && emoAfter.data?.empty === false,
    `rounds=${emoAfter.data?.mood?.rounds ?? 'ok'}`)

  // 6b. Isolated tests: queue capacity, lease recovery, full-instance port reuse & fallback registration
  let mockInjectCalls = 0
  let mockEnsureCalls = 0
  let registeredHosts = []
  let mockBindingSid = 'iso-sess-1'
  const mockSrv = http.createServer(async (req, res) => {
    const u = new URL(req.url, 'http://127.0.0.1')
    const chunks = []
    for await (const c of req) chunks.push(c)
    const body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString('utf8')) : {}
    const send = (code, o) => { res.writeHead(code, { 'content-type': 'application/json' }); res.end(JSON.stringify(o)) }
    if (u.pathname === '/status') return send(200, { allReady: false, services: { office: { phase: 'stopped' }, memory: { phase: 'stopped' } } })
    if (u.pathname === '/ensure') { mockEnsureCalls += 1; return send(200, { allReady: true }) }
    if (u.pathname === '/bindings') return send(200, { bindings: [{ agentId: 'antigravity', purpose: 'office', sessionId: mockBindingSid, version: 1 }] })
    if (u.pathname === '/agents' || u.pathname === '/sessions') { if (body.host) registeredHosts.push({ path: u.pathname, host: body.host }); return send(200, { ok: true }) }
    if (u.pathname === '/inject') { mockInjectCalls += 1; await new Promise((r) => setTimeout(r, 200)); return send(200, { ok: true, text: 'slow' }) }
    return send(404, {})
  })
  const mockPort = await new Promise((r) => mockSrv.listen(0, '127.0.0.1', () => r(mockSrv.address().port)))
  try {
    const isoDataA = join(tempPluginData, 'iso-a')
    const isoDataB = join(tempPluginData, 'iso-b')
    const isoRootA = join(tempPluginData, 'root-a')
    const isoRootB = join(tempPluginData, 'root-b')
    const tok = 'iso-secret-token'

    const cfgA = loadConfig({
      consolePort: mockPort, memoryPort: mockPort, officePort: mockPort,
      dataRoot: isoRootA, callbackPort: 0, injectWaitMs: 60, maxQueueItems: 2, emitLeaseMs: 80,
      // ⚠️ nudgeWaitMs 也要压小（2026-11-19 加）：这一组用的是**另一份 cfg**（loadConfig 造出来的），
      //    不走上面 testEnv 那个环境变量 ⇒ 不写在这里就还是默认 8000 ⇒ 761 行那几个 wake 全超时。
      nudgeWaitMs: 1200,
      pluginDataDir: isoDataA, internalToken: tok,
    }, { CONSOLE_AGENT_ID: 'antigravity', CONSOLE_INTERNAL_TOKEN: tok })

    // Explicit stop & timeout freeze
    const stopRes = await checkServicesAndEnsure(cfgA)
    const timeoutSnap = await fetchAndFreezeSnapshot(cfgA, sessC)
    const resumeSnap = await fetchAndFreezeSnapshot(cfgA, sessC)
    rec('6b. 显式停止不拉起 + 注入超时不阻塞且续接冻结',
      stopRes.skipped === 'explicit-stopped' && mockEnsureCalls === 0 && timeoutSnap.timedOut === true && resumeSnap.cached === true && mockInjectCalls === 1,
      `ensure=${mockEnsureCalls}, inject=${mockInjectCalls}`)

    // Start cbA on ephemeral port P
    const cbA = await startCallbackServer(cfgA, { port: 0 })
    const portA = Number(cbA.hostPort.split(':')[1])
    try {
      // Same agentId ("antigravity"), DIFFERENT dataRoot (isoRootB) requesting SAME portA -> MUST NOT reuse, MUST fallback!
      const cfgDiffRoot = loadConfig({
        consolePort: mockPort, memoryPort: mockPort, officePort: mockPort,
        dataRoot: isoRootB, callbackPort: portA,
        pluginDataDir: isoDataB, internalToken: tok,
      }, { CONSOLE_AGENT_ID: 'antigravity', CONSOLE_INTERNAL_TOKEN: tok })
      const cbB = await startCallbackServer(cfgDiffRoot, { port: portA })
      try {
        // Same full instance (agentId + consoleUrl + dataRootA) requesting portA -> MUST reuse!
        const cbSame = await startCallbackServer(cfgA, { port: portA })
        const effB = await resolveEffectiveHostPort(cfgDiffRoot)
        // Run hook for cfgDiffRoot -> must register cbB.hostPort (actual fallback), NEVER portA!
        await runHook({
          hookEventName: 'PreInvocation',
          conversationId: 'iso-sess-1',
          invocationNum: 1,
          workspacePaths: [REPO],
        }, {
          CONSOLE_AGENT_ID: 'antigravity',
          CONSOLE_PORT: String(mockPort),
          OFFICE_PORT: String(mockPort),
          MEM3_PORT: String(mockPort),
          CONSOLE_DATA_ROOT: isoRootB,
          CONSOLE_CALLBACK_PORT: String(portA),
          CONSOLE_ANTIGRAVITY_DATA: isoDataB,
          CONSOLE_INTERNAL_TOKEN: tok,
        })
        const hookRegisteredForB = registeredHosts.filter((x) => x.host === cbB.hostPort).length > 0
        const hookOverwroteWithPortA = registeredHosts.some((x) => x.host === `127.0.0.1:${portA}`)

        rec('6c. [评审#4] 端口复用核对完整实例，跨数据根不误复用且钩子登记实际回退端口',
          !cbB.reused && cbB.hostPort !== cbA.hostPort && cbSame.reused === true && effB === cbB.hostPort && hookRegisteredForB && !hookOverwroteWithPortA,
          `portA=${portA}, fallbackB=${cbB.hostPort}, sameReused=${cbSame.reused}`)
      } finally {
        await cbB.close()
      }

      // Queue capacity & lease expiry recovery on cbA
      const isoHdr = { 'x-console-internal': tok }
      const q1 = await httpJson(`http://${cbA.hostPort}/dsh-office/wake`, { method: 'POST', headers: isoHdr, body: { memberId: 'antigravity', eventId: 'cap-1' } })
      const q2 = await httpJson(`http://${cbA.hostPort}/dsh-office/wake`, { method: 'POST', headers: isoHdr, body: { memberId: 'antigravity', eventId: 'cap-2' } })
      const q3 = await httpJson(`http://${cbA.hostPort}/dsh-office/wake`, { method: 'POST', headers: isoHdr, body: { memberId: 'antigravity', eventId: 'cap-3' } })

      // Emit cap-1/cap-2 via PreInvocation, let 80ms emitLease expire without confirming -> recovers to queued!
      const isoEnv = {
        CONSOLE_AGENT_ID: 'antigravity',
        CONSOLE_PORT: String(mockPort),
        OFFICE_PORT: String(mockPort),
        MEM3_PORT: String(mockPort),
        CONSOLE_DATA_ROOT: isoRootA,
        CONSOLE_CALLBACK_PORT: String(portA),
        CONSOLE_ANTIGRAVITY_DATA: isoDataA,
        CONSOLE_INTERNAL_TOKEN: tok,
        CONSOLE_EMIT_LEASE_MS: '80',
        CONSOLE_MAX_QUEUE_ITEMS: '2',
      }
      await runHook({ hookEventName: 'PreInvocation', conversationId: 'iso-sess-1', invocationNum: 1 }, isoEnv)
      await new Promise((r) => setTimeout(r, 120))
      const qAfterLease = await httpJson(`http://${cbA.hostPort}/console/queue`, { headers: isoHdr })
      // Trigger PreInvocation -> lease expired recovered cap-1/cap-2, so PreInvocation emits them again, then PostInvocation confirms!
      await runHook({ hookEventName: 'PreInvocation', conversationId: 'iso-sess-1', invocationNum: 2 }, isoEnv)
      await runHook({ hookEventName: 'PostInvocation', conversationId: 'iso-sess-1', invocationNum: 2 }, isoEnv)
      await httpJson(`http://${cbA.hostPort}/console/queue/ack`, { method: 'POST', headers: isoHdr, body: { sessionId: 'iso-sess-1', eventIds: ['cap-1'] } })
      const q4AfterAck = await httpJson(`http://${cbA.hostPort}/dsh-office/wake`, { method: 'POST', headers: isoHdr, body: { memberId: 'antigravity', eventId: 'cap-3' } })

      rec('6d. 队列满上限保留未消费通知 + 租约过期自动恢复 + 确认淘汰后可再入队',
        q1.data?.accepted === true
        && q2.data?.accepted === true
        && q3.data?.ok === false && q3.data?.code === 'queue-full'
        && (qAfterLease.data?.emitted || []).length === 2
        && q4AfterAck.data?.accepted === true,
        `q3=${q3.data?.code}, q4Accepted=${q4AfterAck.data?.accepted}`)
    } finally {
      await cbA.close()
    }
  } finally {
    await new Promise((r) => mockSrv.close(() => r()))
  }

  // 6e. Install & execute hooks.json command through real host shell (`cmd /c` on Win32, `sh -c` on POSIX)
  const installDir = join(tempPluginData, 'installed-plugin')
  // ⚠️⚠️ `install.mjs` 会顺手改写**仓库里的** `host/antigravity/config.json`（见它第 163 行：
  //    "Also keep a default config.json in repo host/antigravity for direct CLI/dev use"）。
  //    而这一套必须用 `--profile=hostproof`，那个 profile 是 **开发端口 + .dev 数据根**
  //    ⇒ 每跑一次就把仓库配置写成 hostproof 那组端口，`git status` 立刻脏，
  //    一不小心就把它连着别的改动一起提交了（我这一场撞到过两次）。
  //    ⇒ 跑之前先存下原内容，跑完（不论成败）原样写回。⚠️ 只在**内容真变了**时写，避免无谓改动文件时间。
  const repoCfgPath = join(REPO, 'host', 'antigravity', 'config.json')
  const repoCfgBefore = existsSync(repoCfgPath) ? readFileSync(repoCfgPath, 'utf8') : null
  const installRes = await new Promise((resDone, rejDone) => {
    const p = spawn(process.execPath, [join(REPO, 'host', 'antigravity', 'install.mjs'), '--profile=hostproof', `--target=${installDir}`], {
      cwd: REPO,
      windowsHide: true,
      stdio: ['ignore', 'pipe', 'pipe'],
    })
    let out = ''
    let err = ''
    p.stdout.on('data', (b) => { out += b.toString('utf8') })
    p.stderr.on('data', (b) => { err += b.toString('utf8') })
    p.on('error', rejDone)
    p.on('exit', (code) => resDone({ code, out, err }))
  })
  const installedHooks = JSON.parse(readFileSync(join(installDir, 'hooks.json'), 'utf8'))
  const shellHookCmd = installedHooks?.['unified-console-lifecycle']?.PreInvocation?.[0]?.command || ''
  const shellHookRes = await new Promise((resDone, rejDone) => {
    const shell = process.platform === 'win32' ? 'cmd.exe' : 'sh'
    const args = process.platform === 'win32' ? ['/c', shellHookCmd] : ['-c', shellHookCmd]
    const p = spawn(shell, args, {
      cwd: installDir,
      env: {
        ...process.env,
        PLUGIN_ROOT: installDir,
        PLUGIN_DATA: tempPluginData,
        CONSOLE_ANTIGRAVITY_DATA: tempPluginData,
      },
      windowsHide: true,
      stdio: ['pipe', 'pipe', 'pipe'],
    })
    let out = ''
    let err = ''
    p.stdout.on('data', (b) => { out += b.toString('utf8') })
    p.stderr.on('data', (b) => { err += b.toString('utf8') })
    p.on('error', rejDone)
    p.on('exit', (code) => {
      let parsed = null
      try { parsed = JSON.parse(out.trim() || '{}') } catch { parsed = null }
      resDone({ code, parsed, out, err })
    })
    p.stdin.end(JSON.stringify({
      hookEventName: 'PreInvocation',
      conversationId: sessA,
      invocationNum: 9,
      workspacePaths: [REPO],
    }))
  })
  /**
   * ⚠️ 6e 的判据为什么不能要求 `!err`（2026-11-19 修，它红过）：
   *    这一条要验的是"install.mjs 生成的命令经 cmd /c 真能跑出合法 JSON"，
   *    而原来顺手把 `!shellHookRes.err` 也塞进条件 —— `err` 是**整个 stderr**，
   *    上面那条 `UNDICI-EHPA` 实验特性警告（每起一个 node 进程都会打）就足以让它红。
   *    实测：code=0、parsed 是合法对象，只因 stderr 有那行警告而失败。
   *    ⇒ 判据回到它本来要验的三件：退出码 0、stdout 能解析成对象、对象非空。
   *      真要抓"有错误输出"就该按关键字筛（见下面 warnOnly 那行，仅作提示不参与判定）。
   */
  const stderrOnlyWarnings = !/Error|错误|失败|throw/i.test(String(shellHookRes.err || '').replace(/UNDICI-EHPA|ExperimentalWarning|trace-warnings|SQLite is an experimental/g, ''))
  rec('6e. install.mjs 生成的 hooks.json 命令经真实宿主壳 (cmd /c) 可执行',
    installRes.code === 0
    && shellHookRes.code === 0
    && Boolean(shellHookRes.parsed && typeof shellHookRes.parsed === 'object'),
    `cmd=${shellHookCmd}, code=${shellHookRes.code}, parsed=${typeof shellHookRes.parsed}, stderrOnlyWarnings=${stderrOnlyWarnings}`)
  rec('6e-b. stderr 里没有真错误（只有实验特性警告）', stderrOnlyWarnings,
    String(shellHookRes.err || '').replace(/\s+/g, ' ').slice(0, 160))

  // ⚠️ 把 install.mjs 顺手改写的仓库配置还原（理由见上面 repoCfgBefore 那段注释）。
  //    放在 6e 之后、7 之前：再往后没有别的 install 调用了，还原一次就够。
  //    ⚠️ 用 try 包住：还原失败不该把整套验收判红（那是自己给自己制造假红），
  //       但要**明确打出来**，否则"配置脏了"这件事就又静默了。
  try {
    const nowCfg = existsSync(repoCfgPath) ? readFileSync(repoCfgPath, 'utf8') : null
    if (repoCfgBefore != null && nowCfg !== repoCfgBefore) {
      writeFileSync(repoCfgPath, repoCfgBefore, 'utf8')
      rec('6e-c. install.mjs 改写的仓库 config.json 已还原', true, '内容确实变过，已写回原样')
    } else {
      rec('6e-c. install.mjs 改写的仓库 config.json 已还原', true, '内容没变，无需写回')
    }
  } catch (e) {
    rec('6e-c. install.mjs 改写的仓库 config.json 已还原', false, `还原失败：${e && e.message ? e.message : e}`)
  }

  // ── 7. Unbind & verify MCP tools + empty private permanent layer ──
  const unbindRes = await mcp.callTool('console_unbind_session', { purpose: 'office' })
  const afterUnbindMem = await mcp.callTool('office_members')
  const permAfter = await httpJson(`http://127.0.0.1:${HOSTPROOF_PORTS.MEM3_PORT}/bucket/agent/stats`, { headers: { 'x-mem3-agent': 'antigravity' } })
  rec('7. 解绑后统一 MCP 工具可用且私有永久层仍为空白',
    unbindRes.data?.ok === true && !afterUnbindMem.isError && permAfter.ok && permAfter.data?.total === 0,
    `cleared=${unbindRes.data?.cleared}, permTotal=${permAfter.data?.total}`)
} finally {
  if (mcp) await mcp.close()
  try { rmSync(tempPluginData, { recursive: true, force: true }) } catch { /* ignore */ }
}

const bad = results.filter((r) => !r.ok)
console.log(`\n${results.length - bad.length}/${results.length} passed`)
process.exit(bad.length ? 1 : 0)
