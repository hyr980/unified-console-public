#!/usr/bin/env node
// Historical Node host regression reference; not a v2 runtime acceptance test.
/**
 * Antigravity Office v2 多会话直通唤醒隔离单测：
 * 1. 同 eventId 并发投给两个不同 sessionId（带 roomId），互不覆盖、不误标 superseded_by_rebind；
 * 2. 跳过旧 bindings.json 单绑校验（无 office 绑定也能直通）；
 * 3. 非法 roomId/sessionId 拒收（invalid-office-v2-target）；
 * 4. 假 hub ConversationService/GetConversation 返回 RUN_STATE_RUNNING 判忙跳过 nudge；
 * 5. 假 hub 返回 404 时返 deliveryStatus='offline'；
 * 6. garden / media 仍走旧单绑校验路径。
 */
import assert from 'node:assert/strict'
import http from 'node:http'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createCallbackHandler, claimQueuedWakesForSession, confirmHookDelivery } from '../host/legacy-node-antigravity/lib/core.mjs'
import { statePaths } from '../host/legacy-node-antigravity/lib/config.mjs'
import { readJson, defaultWakeState } from '../host/legacy-node-antigravity/lib/state.mjs'

const root = mkdtempSync(join(tmpdir(), 'uc-agy-v2-test-'))
const daemonDir = join(root, 'daemon')
const stateDir = join(root, 'state')
mkdirSync(daemonDir, { recursive: true })
mkdirSync(stateDir, { recursive: true })

// 假 ConversationService HTTP server
const convStates = new Map([
  ['sess-room-a', { state: { runState: 'RUN_STATE_RUNNING' }, metadata: { projectId: 'proj-a' } }],
  ['sess-room-b', { state: { runState: 'RUN_STATE_IDLE' }, metadata: { projectId: 'proj-b' } }],
])

const fakeHub = http.createServer(async (req, res) => {
  if (req.url === '/product.v1.ConversationService/GetConversation' && req.method === 'POST') {
    const chunks = []
    for await (const c of req) chunks.push(c)
    const body = JSON.parse(Buffer.concat(chunks).toString('utf8'))
    const sid = body.conversationId
    if (!convStates.has(sid)) {
      res.writeHead(404, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ code: 'not_found', message: 'conversation not found' }))
      return
    }
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ id: sid, ...convStates.get(sid) }))
    return
  }
  res.writeHead(404)
  res.end()
})

await new Promise((resolve) => fakeHub.listen(0, '127.0.0.1', resolve))
const hubPort = fakeHub.address().port
writeFileSync(
  join(daemonDir, `hub_${hubPort}.json`),
  JSON.stringify({ pid: process.pid, httpPort: hubPort, csrfToken: 'test-csrf-token' }),
)

// 假控制面（故意不给 office 绑定，验证 v2 直通不依赖单绑；同时给 garden 一个绑定验证旧路不变）
let handoverB=false
const fakeConsole = http.createServer((req, res) => {
  if (req.url?.startsWith('/api/v2/rooms/')) {
    assert.equal(req.headers['x-console-internal'],'tok-test-1234')
    const session=req.url.includes('AAAAAAAA')?'sess-room-a':req.url.includes('BBBBBBBB')?(handoverB?'sess-other-after-handover':'sess-room-b'):'sess-does-not-exist'
    res.writeHead(200,{'content-type':'application/json'})
    res.end(JSON.stringify({ok:true,members:[{agent_id:'antigravity',kind:'local',active_session_id:session,wake_mode:'auto',handover_in_progress:false}]}))
    return
  }
  if (req.url?.startsWith('/bindings')) {
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({
      ok: true,
      bindings: [
        { agentId: 'antigravity', purpose: 'garden', sessionId: 'sess-garden-only', version: 3 },
      ],
    }))
    return
  }
  res.writeHead(200, { 'content-type': 'application/json' })
  res.end(JSON.stringify({ ok: true }))
})
await new Promise((resolve) => fakeConsole.listen(0, '127.0.0.1', resolve))
const consolePort = fakeConsole.address().port

const cfg = {
  agentId: 'antigravity',
  consoleUrl: `http://127.0.0.1:${consolePort}`,
  internalToken: 'tok-test-1234',
  officeUrl: `http://127.0.0.1:${consolePort}`,
  emitLeaseMs:10000,
  stateDir,
  daemonDir,
  lsExe: join(root, 'nonexistent-ls.exe'),
  nudgeEnabled: false,
  activeWakeWaitMs: 0,
  dedupeSize: 100,
  maxQueueItems: 50,
}

const handler = createCallbackHandler(cfg)
const server = http.createServer(handler)
await new Promise((resolve) => server.listen(0, '127.0.0.1', resolve))
const cbPort = server.address().port

async function postWake(body) {
  const r = await fetch(`http://127.0.0.1:${cbPort}/console/wake`, {
    method: 'POST',
    headers: {
      'content-type': 'application/json',
      'x-console-internal': cfg.internalToken,
    },
    body: JSON.stringify(body),
  })
  return { status: r.status, data: await r.json() }
}

try {
  // 1. 非法 roomId 拒收
  const bad = await postWake({
    purpose: 'office',
    roomId: 'bad room with spaces!',
    sessionId: 'sess-room-a',
    eventId: 'ev-bad',
  })
  assert.equal(bad.data.ok, false)
  assert.equal(bad.data.code, 'invalid-office-v2-target')
  assert.equal(bad.data.deliveryStatus, 'failed')

  // 2. 双并发会话（无全局 office 绑定）同 eventId 投递，互不覆盖
  const rA = await postWake({
    purpose: 'office',
    roomId: 'room_01TESTROOMAAAAAAAAAAAAAA',
    sessionId: 'sess-room-a',
    msgId: 'msg_01TESTMSGAAAAAAAAAAAAAAA',
    eventId: 'ev-shared-1',
    deliveryId:'dlv-a-fixture',
    replyPolicy: 'on_done',
  })
  assert.equal(rA.data.accepted, true)
  assert.equal(rA.data.deliveryStatus, 'queued')
  assert.equal(rA.data.sessionId, 'sess-room-a')
  assert.equal(rA.data.roomId, 'room_01TESTROOMAAAAAAAAAAAAAA')

  const rB = await postWake({
    purpose: 'office',
    roomId: 'room_01TESTROOMBBBBBBBBBBBBBB',
    sessionId: 'sess-room-b',
    msgId: 'msg_01TESTMSGAAAAAAAAAAAAAAA',
    eventId: 'ev-shared-1',
    deliveryId:'dlv-b-fixture',
    replyPolicy: 'none',
  })
  assert.equal(rB.data.accepted, true)
  assert.equal(rB.data.deliveryStatus, 'queued')
  assert.equal(rB.data.sessionId, 'sess-room-b')

  // 核对队列里两条都保持 queued，互不 superseded
  const q = readJson(statePaths(cfg).wakeQueueFile, defaultWakeState())
  const itemA = q.items.find((x) => x.sessionId === 'sess-room-a')
  const itemB = q.items.find((x) => x.sessionId === 'sess-room-b')
  assert.ok(itemA && itemA.stage === 'queued', 'sess-room-a must remain queued')
  assert.ok(itemB && itemB.stage === 'queued', 'sess-room-b must remain queued')
  assert.equal(itemA.replyPolicy, 'on_done')
  assert.equal(itemB.replyPolicy, 'none')

  // 3. 同一 session + 同一 eventId 正确判重
  const dupA = await postWake({
    purpose: 'office',
    roomId: 'room_01TESTROOMAAAAAAAAAAAAAA',
    sessionId: 'sess-room-a',
    msgId: 'msg_01TESTMSGAAAAAAAAAAAAAAA',
    eventId: 'ev-shared-1',
  })
  assert.equal(dupA.data.duplicate, true)

  // 4. 目标会话在 language_server 不存在时返回 offline
  const missing = await postWake({
    purpose: 'office',
    roomId: 'room_01TESTROOMCCCCCCCCCCCCCC',
    sessionId: 'sess-does-not-exist',
    msgId: 'msg_01TESTMSGCCCCCCCCCCCCCCC',
    eventId: 'ev-missing-1',
  })
  assert.equal(missing.data.ok, false)
  assert.equal(missing.data.code, 'session-not-found')
  assert.equal(missing.data.deliveryStatus, 'offline')

  // 5. 旧 office（不带 roomId）依然走单绑校验，报 no-binding
  const legacy = await postWake({
    purpose: 'office',
    sessionId: 'sess-room-a',
    eventId: 'ev-legacy-1',
  })
  assert.equal(legacy.data.ok, false)
  assert.equal(legacy.data.code, 'no-binding')

  // 6. garden 仍走原单绑路径不受影响
  const garden = await postWake({
    purpose: 'garden',
    eventId: 'ev-garden-1',
    text: '花园测试消息',
  })
  assert.equal(garden.data.accepted, true)
  assert.equal(garden.data.sessionId, 'sess-garden-only')

  // 7. V2 hook claim bypasses legacy office binding only after authoritative room slot verification.
  const claimed=await claimQueuedWakesForSession(cfg,'sess-room-a',{hookEvent:'PreInvocation',lastUserInput:'fixture',invocationNum:1,initialNumSteps:0})
  assert.equal(claimed.length,1)
  assert.equal(claimed[0].deliveryId,'dlv-a-fixture')
  handoverB=true
  const stale=await claimQueuedWakesForSession(cfg,'sess-room-b',{hookEvent:'PreInvocation'})
  assert.equal(stale.length,0)
  const receipt=await fetch(`http://127.0.0.1:${cbPort}/console/wake/receipt?deliveryId=dlv-a-fixture`,{headers:{'x-console-internal':cfg.internalToken}}).then(r=>r.json())
  assert.equal(receipt.found,true)
  assert.equal(receipt.deliveryStatus,'accepted')
  await confirmHookDelivery(cfg,'sess-room-a',{hookEvent:'PostInvocation',lastUserInput:'fixture',invocationNum:1,initialNumSteps:0})
  const unresolved=await fetch(`http://127.0.0.1:${cbPort}/console/wake/receipt?deliveryId=dlv-a-fixture`,{headers:{'x-console-internal':cfg.internalToken}}).then(r=>r.json())
  assert.equal(unresolved.deliveryStatus,'unknown')
  console.log('test-antigravity-office-v2: ALL 7 CASES PASS')
} finally {
  server.close()
  fakeHub.close()
  fakeConsole.close()
  rmSync(root, { recursive: true, force: true })
}
