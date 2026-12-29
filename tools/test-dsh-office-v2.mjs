#!/usr/bin/env node
/**
 * Office v2 Emergency Relay (#2317) — DSH Multi-Session Direct Wake 单元测试
 *
 * 覆盖范围：
 *   1. 带有效内部凭据 + 合法 roomId/sessionId 的 Office v2 直投跳过 resolveTarget
 *   2. 非法 roomId/sessionId（空、过短、超长、非法字符）及缺/错内部凭据被拒绝且不绕过
 *   3. 同一 eventId 并发投往不同 sessionId 互不误去重；同 (purpose, sessionId, eventId) 精确去重
 *   4. dshActiveTurn(sid)：Map 命中、ctx.agents.get(sid)?.status 兜底、未知返回 null；/console/status 暴露 sessionBusy
 *   5. 8-state 回执对齐：queued / accepted / delivered / offline / failed / unknown（超时不盲重试）
 *   6. 旧 office（无 roomId）、garden、media 路径保持不变
 *
 * 用法：
 *   node tools/test-dsh-office-v2.mjs
 */
import http from 'node:http'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')

function importRepo(relPath) {
  return import(pathToFileURL(path.join(REPO, relPath)).href)
}

let pass = 0
let fail = 0
const failures = []

function ok(name, cond, detail) {
  if (cond) {
    pass += 1
    console.log(`  PASS  ${name}`)
  } else {
    fail += 1
    failures.push({ name, detail })
    console.log(`  FAIL  ${name}${detail ? `\n        ${typeof detail === 'string' ? detail : JSON.stringify(detail)}` : ''}`)
  }
}

function tmpdir(tag) {
  return fs.mkdtempSync(path.join(os.tmpdir(), `uc-dsh-v2-${tag}-`))
}

async function startFakeControlPlane(bindings, dataRoot) {
  const requests = []
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1')
    requests.push({ method: req.method, path: url.pathname })
    for await (const _c of req) { /* drain */ }
    const send = (code, obj) => {
      const b = Buffer.from(JSON.stringify(obj), 'utf8')
      res.writeHead(code, { 'content-type': 'application/json', 'content-length': b.length })
      res.end(b)
    }
    if (url.pathname === '/status') return send(200, { ok: true, dataRoot })
    if (url.pathname === '/bindings') return send(200, { ok: true, bindings })
    return send(200, { ok: true })
  })
  await new Promise((r) => server.listen(0, '127.0.0.1', r))
  return {
    port: server.address().port,
    requests,
    bindingsCount: () => requests.filter((r) => r.path === '/bindings').length,
    close: () => new Promise((r) => server.close(r)),
  }
}

function postJson(port, pathname, body, token) {
  return new Promise((resolve) => {
    const payload = Buffer.from(JSON.stringify(body || {}), 'utf8')
    const headers = { 'content-type': 'application/json', 'content-length': payload.length }
    if (token) headers['x-console-internal'] = token
    const req = http.request(
      { host: '127.0.0.1', port, path: pathname, method: 'POST', headers },
      (res) => {
        const chunks = []
        res.on('data', (c) => chunks.push(c))
        res.on('end', () => {
          let json = null
          try { json = JSON.parse(Buffer.concat(chunks).toString('utf8')) } catch { /* ignore */ }
          resolve({ status: res.statusCode, json })
        })
      },
    )
    req.on('error', (e) => resolve({ status: 0, json: null, error: String(e?.message || e) }))
    req.end(payload)
  })
}

function getJson(port, pathname, token) {
  return new Promise((resolve) => {
    const headers = {}
    if (token) headers['x-console-internal'] = token
    const req = http.request({ host: '127.0.0.1', port, path: pathname, method: 'GET', headers }, (res) => {
      const chunks = []
      res.on('data', (c) => chunks.push(c))
      res.on('end', () => {
        let json = null
        try { json = JSON.parse(Buffer.concat(chunks).toString('utf8')) } catch { /* ignore */ }
        resolve({ status: res.statusCode, json })
      })
    })
    req.on('error', (e) => resolve({ status: 0, json: null, error: String(e?.message || e) }))
    req.end()
  })
}

async function createPluginEnv({ agentId = 'test-dsh-v2', bindings, promptImpl, agentStatuses = {}, v2ReceiptPath = '' }) {
  const dir = tmpdir('env')
  const token = 'test-internal-token-office-v2'
  fs.mkdirSync(path.join(dir, 'control'), { recursive: true })
  fs.writeFileSync(path.join(dir, 'control', 'internal.token'), token, 'utf8')

  const cp = await startFakeControlPlane(bindings, dir)
  const { apply } = await importRepo('host/plugin/lib/index.js')

  const listeners = new Map()
  const promptCalls = []
  let disposeFn = () => {}
  let hostHandle = null

  const services = {
    sessionController: {
      prompt: async (req, signal) => {
        promptCalls.push({ req, hasSignal: Boolean(signal) })
        if (promptImpl) return promptImpl(req, signal)
        return { accepted: true }
      },
    },
    sessions: { get: () => null },
    tokenMeter: { contextPressure: () => null },
    systemPrompt: { section: () => () => {}, context: () => () => {} },
    tools: { register: () => () => {} },
  }

  const ctx = {
    agents: {
      get: (sid) => (Object.prototype.hasOwnProperty.call(agentStatuses, sid) ? { status: agentStatuses[sid] } : undefined),
    },
    get: (name) => services[name],
    on: (event, fn) => {
      if (!listeners.has(event)) listeners.set(event, [])
      listeners.get(event).push(fn)
      return () => {}
    },
    effect: (fn) => { disposeFn = fn() || (() => {}) },
    set: (name, val) => { if (name === 'consoleHost') hostHandle = val },
  }

  apply(ctx, {
    agentId,
    consoleUrl: `http://127.0.0.1:${cp.port}`,
    port: 0,
    autoEnsure: false,
    autoStartSupervisor: false,
    transcriptIngestEnabled: false,
    workspaceSnapshotPollMs: 0,
    biliAutoHandover: false,
    injectSection: false,
    injectMood: false,
    emotionReport: false,
    verbose: false,
    ...(v2ReceiptPath ? { v2ReceiptPath } : {}),
  })

  // 等待反向端点绑定随机端口
  let port = 0
  for (let i = 0; i < 40; i++) {
    const snap = hostHandle?.status?.()
    if (snap && snap.listening && snap.hostPort) {
      port = Number(snap.hostPort.split(':')[1])
      break
    }
    await new Promise((r) => setTimeout(r, 25))
  }
  if (!port) throw new Error('plugin endpoint did not start')

  const emit = (event, ...args) => {
    for (const fn of listeners.get(event) || []) fn(...args)
  }

  return {
    agentId,
    token,
    port,
    cp,
    promptCalls,
    emit,
    close: async () => {
      try { disposeFn() } catch { /* ignore */ }
      await cp.close()
      try { fs.rmSync(dir, { recursive: true, force: true }) } catch { /* ignore */ }
    },
  }
}

async function runTests() {
  console.log('Office v2 Emergency Relay (#2317) — DSH 单元测试')
  const { isValidOfficeV2Id, classifyAgentBusyStatus } = await importRepo('host/plugin/lib/index.js')

  // ── [1] 纯函数校验 ──
  console.log('\n[1] 标识符校验与状态分类')
  ok('isValidOfficeV2Id 接受合法 ID', isValidOfficeV2Id('room-alpha_01:main.v2'))
  ok('isValidOfficeV2Id 拒绝空串与空白', !isValidOfficeV2Id('') && !isValidOfficeV2Id('    '))
  ok('isValidOfficeV2Id 拒绝过短 (<4)', !isValidOfficeV2Id('abc'))
  ok('isValidOfficeV2Id 拒绝超长 (>128)', !isValidOfficeV2Id('a'.repeat(129)))
  ok('isValidOfficeV2Id 接受边界长度 4 与 128', isValidOfficeV2Id('abcd') && isValidOfficeV2Id('a'.repeat(128)))
  ok('isValidOfficeV2Id 拒绝非法字符', !isValidOfficeV2Id('room bad!') && !isValidOfficeV2Id('room/123'))
  ok('classifyAgentBusyStatus 识别忙/闲/未知',
    classifyAgentBusyStatus('running') === true &&
    classifyAgentBusyStatus('idle') === false &&
    classifyAgentBusyStatus('mystery-state') === null &&
    classifyAgentBusyStatus(undefined) === null)

  // ── [2] 直投跳过 resolveTarget + 鉴权/校验拒绝 ──
  console.log('\n[2] 直投寻址与安全边界')
  {
    const bindings = [
      { agentId: 'test-dsh-v2', purpose: 'office', sessionId: 'bound-office-legacy', version: 1 },
      { agentId: 'test-dsh-v2', purpose: 'garden', sessionId: 'bound-garden-sess', version: 2 },
      { agentId: 'test-dsh-v2', purpose: 'media', sessionId: 'bound-media-sess', version: 3 },
    ]
    let promptBehavior = async () => ({ accepted: true })
    const env = await createPluginEnv({
      bindings,
      promptImpl: (req, sig) => promptBehavior(req, sig),
      agentStatuses: {
        'sess-agent-busy': 'running',
        'sess-agent-idle': 'idle',
        'sess-agent-unknown': 'weird-custom-status',
      },
    })

    // 2a. 直投跳过 resolveTarget
    const bBefore = env.cp.bindingsCount()
    const rDirect = await postJson(env.port, '/console/wake', {
      agentId: env.agentId,
      purpose: 'office',
      roomId: 'room-alpha-1',
      sessionId: 'sess-room-alpha',
      eventId: 'ev-v2-direct-1',
      text: 'Office v2 直投消息',
    }, env.token)
    ok('直投返回 ok:true 且目标为 body.sessionId', rDirect.status === 200 && rDirect.json?.ok === true && rDirect.json?.sessionId === 'sess-room-alpha', rDirect.json)
    ok('直投跳过 resolveTarget（未新增 /bindings 请求）', env.cp.bindingsCount() === bBefore, { before: bBefore, after: env.cp.bindingsCount() })
    ok('直投未传写盘证明且未知忙态时回执 accepted', rDirect.json?.deliveryStatus === 'accepted', rDirect.json)

    // 2b. 缺/错内部凭据拒绝，不绕过到 resolveTarget
    const pBeforeAuth = env.promptCalls.length
    const rNoTok = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-alpha-1', sessionId: 'sess-room-alpha', eventId: 'ev-v2-notok', text: 'hi',
    })
    const rBadTok = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-alpha-1', sessionId: 'sess-room-alpha', eventId: 'ev-v2-badtok', text: 'hi',
    }, 'wrong-token')
    ok('缺少内部凭据返回 403 invalid-office-v2-sender', rNoTok.status === 403 && rNoTok.json?.code === 'invalid-office-v2-sender', rNoTok)
    ok('错误内部凭据返回 403 invalid-office-v2-sender', rBadTok.status === 403 && rBadTok.json?.code === 'invalid-office-v2-sender', rBadTok)
    ok('鉴权失败未调用 prompt', env.promptCalls.length === pBeforeAuth)

    // 2c. 非法 roomId / sessionId 拒绝
    for (const [label, body] of [
      ['空 roomId', { roomId: '', sessionId: 'sess-valid-1' }],
      ['过短 roomId', { roomId: 'rm', sessionId: 'sess-valid-1' }],
      ['非法字符 roomId', { roomId: 'room bad!', sessionId: 'sess-valid-1' }],
      ['空 sessionId', { roomId: 'room-valid-1', sessionId: '' }],
      ['过短 sessionId', { roomId: 'room-valid-1', sessionId: 'ab' }],
      ['非法字符 sessionId', { roomId: 'room-valid-1', sessionId: 'sess/bad' }],
    ]) {
      const rInv = await postJson(env.port, '/console/wake', {
        agentId: env.agentId, purpose: 'office', eventId: `ev-inv-${label}`, text: 'hi', ...body,
      }, env.token)
      ok(`非法参数被拒：${label}`, rInv.status === 400 && rInv.json?.code === 'invalid-office-v2-target', rInv)
    }
    ok('非法参数未绕过调用 prompt', env.promptCalls.length === pBeforeAuth)

    // ── [3] 并发同 eventId 多会话不去重 + 同 (purpose, sessionId, eventId) 去重 ──
    console.log('\n[3] 独立去重键')
    const pBeforeFanout = env.promptCalls.length
    promptBehavior = async () => {
      await new Promise((r) => setTimeout(r, 40))
      return { accepted: true }
    }
    const [f1, f2] = await Promise.all([
      postJson(env.port, '/console/wake', {
        agentId: env.agentId, purpose: 'office', roomId: 'room-fanout', sessionId: 'sess-fanout-A', eventId: 'ev-fanout-1', text: '扇出消息',
      }, env.token),
      postJson(env.port, '/console/wake', {
        agentId: env.agentId, purpose: 'office', roomId: 'room-fanout', sessionId: 'sess-fanout-B', eventId: 'ev-fanout-1', text: '扇出消息',
      }, env.token),
    ])
    ok('同 eventId 并发投往不同 sessionId 均成功', f1.json?.ok === true && f2.json?.ok === true && !f1.json?.duplicate && !f2.json?.duplicate, { f1: f1.json, f2: f2.json })
    ok('两个会话各收到一次 prompt', env.promptCalls.length === pBeforeFanout + 2, { delta: env.promptCalls.length - pBeforeFanout })

    const rDup = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-fanout', sessionId: 'sess-fanout-A', eventId: 'ev-fanout-1', text: '扇出消息',
    }, env.token)
    ok('相同 (purpose, sessionId, eventId) 被去重且不重复 prompt',
      rDup.json?.ok === true && rDup.json?.duplicate === true && env.promptCalls.length === pBeforeFanout + 2, rDup.json)

    // ── [4] 按会话忙态检查 & /console/status sessionBusy ──
    console.log('\n[4] 按会话忙态与 /console/status')
    promptBehavior = async () => ({ accepted: true })
    env.emit('api-session/status', 'sess-map-busy', true)
    env.emit('api-session/status', 'sess-map-idle', false)
    env.emit('agent/status', { agent: { id: 'sess-evt-busy' }, status: 'running' })

    const stResp = await getJson(env.port, '/console/status')
    ok('/console/status 暴露 sessionBusy 汇总',
      stResp.json?.state?.sessionBusy?.['sess-map-busy'] === true &&
      stResp.json?.state?.sessionBusy?.['sess-map-idle'] === false &&
      stResp.json?.state?.sessionBusy?.['sess-evt-busy'] === true,
      stResp.json?.state?.sessionBusy)

    const rMapBusy = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-busy', sessionId: 'sess-map-busy', eventId: 'ev-map-busy', text: 'm',
    }, env.token)
    const rMapIdle = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-busy', sessionId: 'sess-map-idle', eventId: 'ev-map-idle', text: 'm',
    }, env.token)
    const rAgentBusy = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-busy', sessionId: 'sess-agent-busy', eventId: 'ev-agent-busy', text: 'm',
    }, env.token)
    const rAgentIdle = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-busy', sessionId: 'sess-agent-idle', eventId: 'ev-agent-idle', text: 'm',
    }, env.token)
    const rAgentUnk = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-busy', sessionId: 'sess-agent-unknown', eventId: 'ev-agent-unk', text: 'm',
    }, env.token)

    ok('Map 命中 busy + accepted → queued', rMapBusy.json?.deliveryStatus === 'queued', rMapBusy.json)
    ok('Map 命中 idle + accepted → accepted', rMapIdle.json?.deliveryStatus === 'accepted', rMapIdle.json)
    ok('ctx.agents.get 兜底 running + accepted → queued', rAgentBusy.json?.deliveryStatus === 'queued', rAgentBusy.json)
    ok('ctx.agents.get 兜底 idle + accepted → accepted', rAgentIdle.json?.deliveryStatus === 'accepted', rAgentIdle.json)
    ok('未知状态（null）不猜 busy → accepted', rAgentUnk.json?.deliveryStatus === 'accepted', rAgentUnk.json)

    // ── [5] 8-state 回执映射 ──
    console.log('\n[5] 8-state 回执状态')
    promptBehavior = async () => ({ accepted: true, delivered: true })
    promptBehavior = async () => ({ accepted: true, transcriptWritten: true, sessionId: 'sess-rcpt-1', itemId: 'item-1' })
    const rDeliv = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-rcpt-1', deliveryId: 'dlv-rcpt-deliv-1', eventId: 'ev-rcpt-deliv', text: 'm',
    }, env.token)
    ok('有明确落盘证明 → delivered', rDeliv.json?.ok === true && rDeliv.json?.deliveryStatus === 'delivered', rDeliv.json)

    promptBehavior = async () => {
      const e = new Error('session/not-found')
      e.code = 'session/not-found'
      throw e
    }
    const rOffline = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-rcpt-2', eventId: 'ev-rcpt-offline', text: 'm',
    }, env.token)
    ok('session/not-found 抛错 → offline', rOffline.json?.ok === false && rOffline.json?.deliveryStatus === 'offline', rOffline.json)

    promptBehavior = async () => ({ accepted: false, errorCode: 'session/not-found' })
    const rOfflineRej = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-rcpt-2b', eventId: 'ev-rcpt-offrej', text: 'm',
    }, env.token)
    ok('accepted:false 且 session/not-found → offline', rOfflineRej.json?.ok === false && rOfflineRej.json?.deliveryStatus === 'offline', rOfflineRej.json)

    promptBehavior = async () => { throw new Error('boom') }
    const rFailThrow = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-rcpt-3', eventId: 'ev-rcpt-fail', text: 'm',
    }, env.token)
    ok('普通抛错 → failed', rFailThrow.json?.ok === false && rFailThrow.json?.deliveryStatus === 'failed', rFailThrow.json)

    promptBehavior = async () => ({ accepted: false })
    const rFailRej = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-rcpt-3b', eventId: 'ev-rcpt-rej', text: 'm',
    }, env.token)
    ok('明确拒收 accepted:false → failed', rFailRej.json?.ok === false && rFailRej.json?.deliveryStatus === 'failed', rFailRej.json)

    const pBeforeTimeout = env.promptCalls.length
    promptBehavior = async () => {
      const e = new Error('The operation was aborted due to timeout')
      e.name = 'TimeoutError'
      throw e
    }
    const rTimeout = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-rcpt-4', deliveryId: 'dlv-timeout-1', eventId: 'ev-rcpt-timeout', text: 'm',
    }, env.token)
    ok('TimeoutError → unknown 且不盲重试',
      rTimeout.json?.ok === false && rTimeout.json?.deliveryStatus === 'unknown' && env.promptCalls.length === pBeforeTimeout + 1,
      { resp: rTimeout.json, attempts: env.promptCalls.length - pBeforeTimeout })

    // 同 deliveryId 复推：直接返回保留的 unknown 结构回执，绝不再次调用 prompt
    const rTimeoutRetry = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-rcpt-4', deliveryId: 'dlv-timeout-1', eventId: 'ev-rcpt-timeout', text: 'm',
    }, env.token)
    ok('同 deliveryId 超时后复推返回原 unknown 回执且零重调 prompt',
      rTimeoutRetry.json?.duplicate === true && rTimeoutRetry.json?.deliveryStatus === 'unknown' && env.promptCalls.length === pBeforeTimeout + 1,
      { resp: rTimeoutRetry.json, attempts: env.promptCalls.length - pBeforeTimeout })

    // 同 deliveryId 换目标会话：409 delivery-target-mismatch
    const rConflict = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-other-9', deliveryId: 'dlv-timeout-1', eventId: 'ev-rcpt-timeout', text: 'm',
    }, env.token)
    ok('同 deliveryId 换目标会话返回 409 delivery-target-mismatch',
      rConflict.status === 409 && rConflict.json?.code === 'delivery-target-mismatch', rConflict)

    // 缺少 agentId 且带 roomId：403 invalid-office-v2-sender
    const rNoAgent = await postJson(env.port, '/console/wake', {
      purpose: 'office', roomId: 'room-rcpt', sessionId: 'sess-rcpt-4', eventId: 'ev-no-agent', text: 'm',
    }, env.token)
    ok('v2 缺 agentId 返回 403 invalid-office-v2-sender',
      rNoAgent.status === 403 && rNoAgent.json?.code === 'invalid-office-v2-sender', rNoAgent)

    // ── [6] 旧 office / garden / media 行为保持不变 ──
    console.log('\n[6] 兼容旧 office / garden / media')
    promptBehavior = async () => ({ accepted: true })

    const bLegacy = env.cp.bindingsCount()
    const rLegacyOffice = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, eventId: 'ev-legacy-office-1', text: 'legacy office',
    })
    ok('旧 office（无 roomId）仍走 resolveTarget 且回旧结构',
      rLegacyOffice.json?.ok === true &&
      rLegacyOffice.json?.sessionId === 'bound-office-legacy' &&
      rLegacyOffice.json?.deliveryMode === 'queue' &&
      rLegacyOffice.json?.deliveryStatus === undefined &&
      env.cp.bindingsCount() > bLegacy,
      rLegacyOffice.json)

    const rGarden = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'garden', eventId: 'ev-garden-1', text: '花园原话',
    })
    ok('garden 仍走 resolveTarget 且 mode=steer',
      rGarden.json?.ok === true && rGarden.json?.sessionId === 'bound-garden-sess' && rGarden.json?.deliveryMode === 'steer',
      rGarden.json)

    const rMediaNoTok = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'media', eventId: 'ev-media-1', text: '媒体消息',
    })
    const rMediaOk = await postJson(env.port, '/console/wake', {
      agentId: env.agentId, purpose: 'media', eventId: 'ev-media-1', sessionId: 'bound-media-sess', bindingVersion: 3, text: '媒体消息',
    }, env.token)
    ok('media 仍拒绝无凭据请求（403 invalid-media-sender）', rMediaNoTok.status === 403 && rMediaNoTok.json?.code === 'invalid-media-sender', rMediaNoTok)
    ok('media 凭据合法且绑定匹配时正常投递', rMediaOk.json?.ok === true && rMediaOk.json?.sessionId === 'bound-media-sess', rMediaOk.json)

    await env.close()

    // ── [7] 持久化回执跨重启防重投 + 只读回查 /console/wake/receipt ──
    console.log('\n[7] 持久化回执跨重启防重投 + 只读回查')
    const sharedDir = tmpdir('persist')
    const receiptFile = path.join(sharedDir, 'v2-receipts.json')
    try {
      const env1 = await createPluginEnv({
        bindings: [],
        v2ReceiptPath: receiptFile,
        promptImpl: async () => ({
          accepted: true,
          transcriptWritten: true,
          sessionId: 'sess-persist-1',
          itemId: 'item-persist-1',
        }),
      })
      const first = await postJson(env1.port, '/console/wake', {
        agentId: env1.agentId,
        purpose: 'office',
        roomId: 'room-persist',
        sessionId: 'sess-persist-1',
        msgId: 'msg_persist_01',
        deliveryId: 'dlv-persist-0001',
        eventId: 'ev-persist-1',
        text: 'hello persist',
      }, env1.token)
      ok('实例 #1 首投落盘并持久化回执文件',
        first.json?.ok === true && first.json?.deliveryStatus === 'delivered' && fs.existsSync(receiptFile),
        { first: first.json, exists: fs.existsSync(receiptFile) })
      await env1.close()

      // 启动全新实例 #2（模拟进程重启），加载同一持久化文件
      const env2 = await createPluginEnv({
        bindings: [],
        v2ReceiptPath: receiptFile,
        promptImpl: async () => {
          throw new Error('should never re-invoke prompt after restart!')
        },
      })
      const unauthRecheck = await getJson(env2.port, '/console/wake/receipt?deliveryId=dlv-persist-0001')
      ok('无内部凭据访问 /console/wake/receipt 返回 403',
        unauthRecheck.status === 403, unauthRecheck)

      const recheckHit = await getJson(env2.port, '/console/wake/receipt?deliveryId=dlv-persist-0001', env2.token)
      ok('重启后只读回查命中持久回执（delivered + itemId）且零调 prompt',
        recheckHit.status === 200 &&
        recheckHit.json?.found === true &&
        recheckHit.json?.deliveryStatus === 'delivered' &&
        recheckHit.json?.itemId === 'item-persist-1' &&
        env2.promptCalls.length === 0,
        { recheckHit, prompts: env2.promptCalls.length })

      const recheckMiss = await getJson(env2.port, '/console/wake/receipt?deliveryId=dlv-never-seen', env2.token)
      ok('不存在的 deliveryId 回查返回 found:false',
        recheckMiss.status === 200 && recheckMiss.json?.found === false, recheckMiss)

      const replayAfterRestart = await postJson(env2.port, '/console/wake', {
        agentId: env2.agentId,
        purpose: 'office',
        roomId: 'room-persist',
        sessionId: 'sess-persist-1',
        msgId: 'msg_persist_01',
        deliveryId: 'dlv-persist-0001',
        eventId: 'ev-persist-1',
        text: 'hello persist',
      }, env2.token)
      ok('重启后同 deliveryId 复推直接命中持久去重，零重调 prompt',
        replayAfterRestart.json?.duplicate === true &&
        replayAfterRestart.json?.deliveryStatus === 'delivered' &&
        env2.promptCalls.length === 0,
        { replayAfterRestart: replayAfterRestart.json, prompts: env2.promptCalls.length })

      await env2.close()

      // 崩溃窗口测试：调用 prompt 前即已持久化 pre-dispatch unknown，模拟 prompt 返回前进程崩溃
      const crashFile = path.join(sharedDir, 'v2-crash-receipts.json')
      const crashSnapshot = path.join(sharedDir, 'v2-crash-snapshot.json')
      let preClaimObserved = false
      const envCrash = await createPluginEnv({
        bindings: [],
        v2ReceiptPath: crashFile,
        promptImpl: async () => {
          // 此时 prompt 尚未返回，核实磁盘上已提前落盘 unknown 占位
          if (fs.existsSync(crashFile)) {
            const raw = fs.readFileSync(crashFile, 'utf8')
            preClaimObserved = raw.includes('dlv-crash-0001') && raw.includes('pre-dispatch-unconfirmed')
            fs.writeFileSync(crashSnapshot, raw, 'utf8')
          }
          return { accepted: true, transcriptWritten: true, sessionId: 'sess-crash-1', itemId: 'item-crash-1' }
        },
      })
      await postJson(envCrash.port, '/console/wake', {
        agentId: envCrash.agentId,
        purpose: 'office',
        roomId: 'room-crash',
        sessionId: 'sess-crash-1',
        msgId: 'msg_crash_01',
        deliveryId: 'dlv-crash-0001',
        eventId: 'ev-crash-1',
        text: 'crash window test',
      }, envCrash.token)
      await envCrash.close()
      ok('调用 prompt 前即已同步持久化 pre-dispatch unknown claim', preClaimObserved, { preClaimObserved })

      // 用“崩溃瞬间（prompt 返回前）”的磁盘快照重启新实例
      const envAfterCrash = await createPluginEnv({
        bindings: [],
        v2ReceiptPath: crashSnapshot,
        promptImpl: async () => {
          throw new Error('must NEVER re-invoke prompt after mid-dispatch crash!')
        },
      })
      const crashRecheck = await getJson(envAfterCrash.port, '/console/wake/receipt?deliveryId=dlv-crash-0001', envAfterCrash.token)
      ok('崩溃恢复后只读回查返回 unknown 且零调 prompt',
        crashRecheck.status === 200 && crashRecheck.json?.found === true && crashRecheck.json?.deliveryStatus === 'unknown' && envAfterCrash.promptCalls.length === 0,
        { crashRecheck, prompts: envAfterCrash.promptCalls.length })

      const crashReplay = await postJson(envAfterCrash.port, '/console/wake', {
        agentId: envAfterCrash.agentId,
        purpose: 'office',
        roomId: 'room-crash',
        sessionId: 'sess-crash-1',
        msgId: 'msg_crash_01',
        deliveryId: 'dlv-crash-0001',
        eventId: 'ev-crash-1',
        text: 'crash window test',
      }, envAfterCrash.token)
      ok('崩溃恢复后复推同 deliveryId 命中 unknown 占位，绝不重复调用 prompt',
        crashReplay.json?.duplicate === true && crashReplay.json?.deliveryStatus === 'unknown' && envAfterCrash.promptCalls.length === 0,
        { crashReplay: crashReplay.json, prompts: envAfterCrash.promptCalls.length })
      await envAfterCrash.close()
    } finally {
      try { fs.rmSync(sharedDir, { recursive: true, force: true }) } catch { /* ignore */ }
    }
  }

  console.log(`\n合计：${pass} 通过，${fail} 失败`)
  if (fail > 0) {
    console.log('失败项：')
    for (const f of failures) console.log(`  - ${f.name}`)
    process.exitCode = 1
  }
}

runTests().catch((e) => {
  console.error('测试运行异常：', e)
  process.exit(1)
})
