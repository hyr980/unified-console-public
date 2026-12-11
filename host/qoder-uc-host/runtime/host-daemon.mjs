#!/usr/bin/env node
// UC 宿主适配器（Qoder 插件版）：MCP stdio 服务 + 本机回调端点 + 登记与租约。
// stdout 只走 JSON-RPC，日志一律 stderr。唤醒默认 queue-only —— 后台进程没法替 Qoder 起一轮。
import http from 'node:http'
import { timingSafeEqual } from 'node:crypto'
import { createInterface } from 'node:readline'
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { jsonRes, loadConfig, log, missingConfig, readBody, readInternalToken, req } from './lib.mjs'
import { appendInbox, clearInbox, inboxCounts, inboxHasEvent, inboxLines, listSessions, sessionFile, workspacesPayload } from './sessions.mjs'

const PROTOCOL_VERSION = '2024-11-05'
const SERVER_NAME = 'uc-host'
const SERVER_VERSION = '0.1.0'

const cfg = loadConfig()
const missing = missingConfig(cfg)
const startedAt = new Date().toISOString()
/**
 * 内部凭条**按需读**，不在启动时读死。
 *
 * ⚠️ 2026-12-11 复审（M2）：原来 `const token = readInternalToken(...)` 只在进程启动时
 * 读一次。Qoder 先于控制面拉起（磁盘上还没有 `control/internal.token`），或控制面重启
 * 后换了凭条，这个守护进程就一直拿着空值/旧值：所有唤醒回调永久 503 / 401，
 * 登记也一直失败，只能手动重启宿主。
 */
function currentToken() {
  return readInternalToken(cfg.dataRoot)
}

/** 定长比较，别用 `!==` 把凭条逐字符泄漏给计时攻击。 */
function sameToken(a, b) {
  const ea = Buffer.from(String(a || ''), 'utf8')
  const eb = Buffer.from(String(b || ''), 'utf8')
  if (ea.length === 0 || ea.length !== eb.length) return false
  return timingSafeEqual(ea, eb)
}

const claimed = new Set()

const state = {
  mode: missing.includes('dataRoot') ? 'unconfigured' : 'starting',
  hostPort: '',
  leader: null,
  registration: null,
  officeCard: null,
  lease: null,
  lastError: null,
}

// ── MCP stdio ────────────────────────────────────────────────────
const TOOLS = [
  {
    name: 'uc_host_status',
    description: '查本宿主适配器状态：身份、门牌号、控制面/办公室地址、登记与租约结果、投递能力、配置缺口。',
    inputSchema: { type: 'object', properties: {}, required: [] },
  },
  {
    name: 'uc_inbox_list',
    description: '列办公室推给本宿主、还没被会话读走的唤醒（排队中）。可按 sessionId 过滤。',
    inputSchema: {
      type: 'object',
      properties: {
        sessionId: { type: 'string', description: '只列某个会话的排队唤醒；不填列全部' },
        limit: { type: 'number', description: '最多返回条数，默认 50' },
      },
      required: [],
    },
  },
  {
    name: 'uc_inbox_clear',
    description: '清空某个会话的排队唤醒（读完处理掉再清，避免重复处理）。',
    inputSchema: {
      type: 'object',
      properties: { sessionId: { type: 'string', description: '要清空的会话 ID' } },
      required: ['sessionId'],
    },
  },
]

function statusPayload() {
  return {
    ok: true,
    mode: state.mode,
    configured: missing.length === 0,
    missing,
    configFile: cfg.configFile,
    agentId: cfg.agentId,
    hostName: cfg.hostName,
    hostPort: state.hostPort,
    leader: state.leader,
    consoleUrl: cfg.consoleUrl,
    officeUrl: cfg.officeUrl,
    dataRoot: cfg.dataRoot,
    internalToken: currentToken() ? 'present' : 'missing',
    delivery: cfg.delivery,
    wakeSupported: cfg.delivery !== 'queue-only',
    registration: state.registration,
    officeCard: state.officeCard,
    lease: state.lease,
    sessions: listSessions(cfg).map((s) => ({ sessionId: s.sessionId, title: s.title, workspace: s.workspace, updatedAt: s.updatedAt })),
    inboxCounts: inboxCounts(cfg),
    lastError: state.lastError,
    startedAt,
  }
}

function callTool(name, args) {
  if (name === 'uc_host_status') return statusPayload()
  if (name === 'uc_inbox_list') {
    const limit = Number(args.limit) > 0 ? Number(args.limit) : 50
    const ids = args.sessionId ? [String(args.sessionId)] : listSessions(cfg).map((s) => s.sessionId)
    const entries = []
    for (const id of ids) {
      for (const l of inboxLines(cfg, id)) entries.push({ sessionId: id, ...l })
    }
    entries.sort((a, b) => String(b.at || '').localeCompare(String(a.at || '')))
    return { ok: true, total: entries.length, returned: Math.min(entries.length, limit), entries: entries.slice(0, limit) }
  }
  if (name === 'uc_inbox_clear') {
    const id = String(args.sessionId || '')
    if (!id) return { ok: false, error: 'sessionId 必填' }
    const n = inboxLines(cfg, id).length
    clearInbox(cfg, id)
    return { ok: true, sessionId: id, cleared: n }
  }
  return { ok: false, error: `没有这个工具：${name}` }
}

function handleRpc(msg) {
  const { id, method, params } = msg || {}
  if (method === 'notifications/initialized' || method === 'initialized') return null
  if (id === undefined || id === null) return null
  try {
    switch (method) {
      case 'initialize':
        return {
          jsonrpc: '2.0',
          id,
          result: { protocolVersion: PROTOCOL_VERSION, capabilities: { tools: { listChanged: false } }, serverInfo: { name: SERVER_NAME, version: SERVER_VERSION } },
        }
      case 'ping':
        return { jsonrpc: '2.0', id, result: {} }
      case 'tools/list':
        return { jsonrpc: '2.0', id, result: { tools: TOOLS } }
      case 'tools/call': {
        const name = params?.name
        if (!TOOLS.some((t) => t.name === name)) {
          return { jsonrpc: '2.0', id, error: { code: -32602, message: `没有这个工具：${name}` } }
        }
        const out = callTool(name, params?.arguments || {})
        return { jsonrpc: '2.0', id, result: { content: [{ type: 'text', text: JSON.stringify(out, null, 2) }], structuredContent: out } }
      }
      default:
        return { jsonrpc: '2.0', id, error: { code: -32601, message: `不支持的方法：${method}` } }
    }
  } catch (e) {
    return { jsonrpc: '2.0', id, error: { code: -32603, message: String(e?.message || e) } }
  }
}

const rl = createInterface({ input: process.stdin })
rl.on('line', (line) => {
  if (!line.trim()) return
  let msg
  try {
    msg = JSON.parse(line)
  } catch {
    return
  }
  const resp = handleRpc(msg)
  if (resp) process.stdout.write(JSON.stringify(resp) + '\n')
})

// ── 本机回调端点 ─────────────────────────────────────────────────
async function resolveSessionId(bodySessionId) {
  const r = await req(`${cfg.consoleUrl}/bindings`, { timeoutMs: 2000 })
  const mine = (r.data?.bindings || []).find((b) => b.agentId === cfg.agentId && b.purpose === 'office')
  if (mine?.sessionId) return { sessionId: String(mine.sessionId), from: 'binding' }
  const fb = String(bodySessionId || '').trim()
  return { sessionId: fb, from: fb ? 'request' : 'none' }
}

async function handleWake(body) {
  const eventId = String(body.eventId || '').trim()
  const { sessionId, from } = await resolveSessionId(body.sessionId)
  if (!sessionId) {
    return { ok: false, code: 'no-binding', recoverable: true, error: '控制面没有我的 office 绑定，请求里也没带 sessionId' }
  }
  if (!existsSync(sessionFile(cfg, sessionId))) {
    return { ok: false, code: 'unknown-session', recoverable: true, sessionId, error: `本宿主没有登记这个会话：${sessionId}` }
  }

  const queueOnly = cfg.delivery === 'queue-only'
  const queued = (extra) => ({
    ok: false, accepted: true, queued: true, recoverable: true, code: 'queue-only',
    sessionId, deliveryCapability: 'queue-only', error: cfg.queueOnlyReason, ...extra,
  })

  if (eventId && (claimed.has(eventId) || inboxHasEvent(cfg, sessionId, eventId))) {
    claimed.add(eventId)
    return queueOnly ? queued({ eventId, duplicate: true }) : { ok: true, duplicate: true, sessionId, stage: 'session_received' }
  }

  appendInbox(cfg, sessionId, {
    at: new Date().toISOString(),
    eventId,
    msgId: body.msgId || '',
    seq: body.seq || 0,
    text: body.text || '',
    resolvedFrom: from,
  })
  if (eventId) claimed.add(eventId)
  if (queueOnly) {
    log('wake-queued', { eventId, sessionId, resolvedFrom: from })
    return queued({ eventId })
  }
  log('wake-delivered', { eventId, sessionId, resolvedFrom: from })
  return { ok: true, delivered: true, sessionId, eventId, stage: 'session_received', deliveryCapability: 'inbox-write' }
}

function startCallbackServer() {
  const server = http.createServer(async (rq, res) => {
    const p = new URL(rq.url || '/', 'http://127.0.0.1').pathname

    if (rq.method === 'GET' && p === '/console/status') {
      return jsonRes(res, 200, {
        ok: true,
        service: 'uc-host',
        startedAt,
        state: {
          agentId: cfg.agentId,
          consoleUrl: cfg.consoleUrl,
          dataRoot: cfg.dataRoot,
          hostPort: state.hostPort,
          wakeSupported: cfg.delivery !== 'queue-only',
          deliveryCapability: cfg.delivery,
        },
      })
    }

    // 控制面拉工作区时不带凭条（supervisor 是裸 GET），所以这一条不能拦在闸门后。
    if (rq.method === 'GET' && p === '/console/workspaces') {
      return jsonRes(res, 200, { ok: true, agentId: cfg.agentId, updatedAt: Date.now(), workspaces: workspacesPayload(cfg) })
    }

    const got = String(rq.headers['x-console-internal'] || '').trim()
    const token = currentToken()
    if (!token) return jsonRes(res, 503, { ok: false, code: 'no-internal-token', error: '读不到 control/internal.token，无法验明推送方' })
    if (!got) return jsonRes(res, 401, { ok: false, code: 'internal-token-required', error: '缺少 x-console-internal 发送方凭条' })
    if (!sameToken(got, token)) return jsonRes(res, 401, { ok: false, code: 'internal-token-mismatch', error: '内部凭条对不上' })

    if (rq.method !== 'POST') return jsonRes(res, 405, { ok: false, error: '只收 POST' })
    let body = {}
    try {
      body = await readBody(rq)
    } catch (e) {
      return jsonRes(res, 400, { ok: false, error: String(e?.message || e) })
    }
    const who = String(body.memberId || body.agentId || '')
    if (who && who !== cfg.agentId) {
      return jsonRes(res, 200, { ok: false, code: 'agent-mismatch', error: `推来的成员与本进程不符（${who} !== ${cfg.agentId}）` })
    }
    if (p === '/console/wake' || p === '/dsh-office/wake') {
      return jsonRes(res, 200, await handleWake(body))
    }
    return jsonRes(res, 404, { ok: false, error: `没有这个端点：${p}` })
  })
  return new Promise((resolve) => server.listen(0, '127.0.0.1', () => resolve(server)))
}

// ── 登记、租约、主备 ─────────────────────────────────────────────
async function probeLeader() {
  if (!existsSync(cfg.runtimeFile)) return null
  let rt
  try {
    rt = JSON.parse(readFileSync(cfg.runtimeFile, 'utf8'))
  } catch {
    return null
  }
  if (!rt?.hostPort || rt.agentId !== cfg.agentId) return null
  const r = await req(`http://${rt.hostPort}/console/status`, { timeoutMs: 800 })
  if (r.data?.ok && r.data?.service === 'uc-host' && r.data?.state?.agentId === cfg.agentId) {
    return { hostPort: rt.hostPort, pid: rt.pid, state: r.data.state }
  }
  return null
}

async function syncRegistration() {
  const agent = await req(`${cfg.consoleUrl}/agents`, { method: 'POST', body: { id: cfg.agentId, hostName: cfg.hostName, host: state.hostPort } })
  const rows = []
  for (const s of listSessions(cfg)) {
    rows.push(await req(`${cfg.consoleUrl}/sessions`, {
      method: 'POST',
      body: { agentId: cfg.agentId, sessionId: s.sessionId, workspace: s.workspace || '', host: state.hostPort },
    }))
  }
  const workspaces = await req(`${cfg.consoleUrl}/agents/${cfg.agentId}/workspaces`, {
    method: 'POST',
    body: { workspaces: workspacesPayload(cfg), updatedAt: Date.now() },
  })
  state.registration = {
    agent: agent.data?.ok === true,
    sessions: listSessions(cfg).map((s, i) => ({ sessionId: s.sessionId, ok: rows[i]?.data?.ok === true })),
    workspaces: workspaces.data || null,
  }
  if (agent.data?.ok !== true) state.lastError = `登记失败：${agent.error || JSON.stringify(agent.data)}`
}

let server = null
let timer = null
let leaseId = ''

async function becomeLeader() {
  server = await startCallbackServer()
  state.hostPort = `127.0.0.1:${server.address().port}`
  state.mode = 'leader'

  mkdirSync(cfg.stateDir, { recursive: true })
  writeFileSync(cfg.runtimeFile, JSON.stringify({
    pid: process.pid, hostPort: state.hostPort, agentId: cfg.agentId, consoleUrl: cfg.consoleUrl, startedAt, updatedAt: new Date().toISOString(),
  }, null, 2), 'utf8')

  await syncRegistration()
  const cardToken = currentToken()
  const card = await req(`${cfg.officeUrl}/api/call`, {
    method: 'POST',
    headers: cardToken ? { 'x-console-internal': cardToken } : {},
    body: { memberId: cfg.agentId, tool: 'open_account', args: { host: state.hostPort } },
  })
  state.officeCard = card.data?.ok === true

  leaseId = `plugin:${cfg.agentId}:${process.pid}`
  const leaseBody = { id: leaseId, kind: 'host', pid: process.pid, hostName: cfg.hostName, ttlMs: cfg.leaseTtlMs }
  const lease = await req(`${cfg.consoleUrl}/lease/acquire`, { method: 'POST', body: leaseBody })
  state.lease = { id: leaseId, ok: lease.data?.ok === true }

  timer = setInterval(() => {
    req(`${cfg.consoleUrl}/lease/heartbeat`, { method: 'POST', body: leaseBody }).catch(() => {})
    syncRegistration().catch((e) => { state.lastError = String(e?.message || e) })
    // ⚠️ 2026-12-11 复审（M2）：开号名片只在启动时试一次，凭条那时可能还没有。
    // 没成功就跟着心跳重试 —— 否则办公室那头一直看不到这张门牌。
    if (state.officeCard !== true) {
      const tok = currentToken()
      req(`${cfg.officeUrl}/api/call`, {
        method: 'POST',
        headers: tok ? { 'x-console-internal': tok } : {},
        body: { memberId: cfg.agentId, tool: 'open_account', args: { host: state.hostPort } },
      }).then((r) => { state.officeCard = r.data?.ok === true }).catch(() => {})
    }
  }, 15000)

  log('ready', { mode: 'leader', hostPort: state.hostPort, agent: state.registration?.agent, officeCard: state.officeCard, lease: state.lease.ok, delivery: cfg.delivery })
}

async function shutdown() {
  if (timer) clearInterval(timer)
  if (leaseId) await req(`${cfg.consoleUrl}/lease/release`, { method: 'POST', body: { id: leaseId }, timeoutMs: 2000 }).catch(() => {})
  if (server) await new Promise((resolve) => server.close(resolve))
  if (state.mode === 'leader') {
    try {
      const rt = JSON.parse(readFileSync(cfg.runtimeFile, 'utf8'))
      if (rt.pid === process.pid) rmSync(cfg.runtimeFile, { force: true })
    } catch { /* 没有 runtime.json 也正常 */ }
  }
  process.exit(0)
}

if (state.mode === 'unconfigured') {
  state.lastError = `配置缺字段：${missing.join(', ')}（写进 ${cfg.configFile}）`
  log('unconfigured', { missing, configFile: cfg.configFile })
} else {
  const leader = await probeLeader()
  if (leader) {
    state.mode = 'follower'
    state.leader = leader
    log('follower', { leaderHostPort: leader.hostPort, leaderPid: leader.pid })
  } else {
    try {
      await becomeLeader()
    } catch (e) {
      state.mode = 'unconfigured'
      state.lastError = String(e?.message || e)
      log('start-failed', { error: state.lastError })
    }
  }
}

process.on('SIGINT', shutdown)
process.on('SIGTERM', shutdown)
rl.on('close', shutdown)
