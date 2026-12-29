import assert from 'node:assert/strict'
import http from 'node:http'
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { startWakeServer } from './lib/wake-endpoint.mjs'

const root = mkdtempSync(join(tmpdir(), 'uc-office-v2-codex-'))
const token = 'synthetic-internal-token'
const cfg = { agentId: 'codex', stateDir: root, dataRoot: root, codexHome: root, callbackPort: 0, steerTimeoutMs: 300 }
mkdirSync(join(root, 'control'))
writeFileSync(join(root, 'control', 'internal.token'), token)
const queue = new DatabaseSync(join(root, 'queue_1.sqlite'))
queue.exec(`
  CREATE TABLE queued_items (id TEXT PRIMARY KEY, thread_id TEXT, payload_json TEXT, queue_order INTEGER,
    created_at_ms INTEGER, updated_at_ms INTEGER, UNIQUE(thread_id,queue_order));
`)
const history = new DatabaseSync(join(root, 'thread_history_1.sqlite'))
history.exec('CREATE TABLE thread_items (thread_id TEXT, turn_id TEXT, item_id TEXT, item_json TEXT, item_type TEXT)')
const addHistory = (thread, turn, id, text) => history.prepare('INSERT INTO thread_items VALUES (?,?,?,?,?)')
  .run(thread, turn, id, JSON.stringify({ type: 'userMessage', content: [{ type: 'text', text }] }), 'userMessage')

const steers = []
const proxy = http.createServer(async (req, res) => {
  assert.equal(req.headers['x-uc-proxy-token'], 'synthetic-proxy-token')
  res.setHeader('content-type', 'application/json')
  if (req.url === '/status') {
    return res.end(JSON.stringify({ ok: true, alive: true, activeTurns: { 'thread-a': { turnId: 'turn-a' } } }))
  }
  assert.equal(req.url, '/steer')
  const chunks = []
  for await (const chunk of req) chunks.push(chunk)
  const request = JSON.parse(Buffer.concat(chunks))
  steers.push(request)
  if (request.clientUserMessageId === 'timeout') return
  if (request.clientUserMessageId === 'changed') {
    res.statusCode = 409
    return res.end(JSON.stringify({ ok: false, code: 'turn-mismatch' }))
  }
  res.end(JSON.stringify({ ok: true, accepted: true, threadId: 'thread-a', turnId: 'turn-a' }))
})

let host
try {
  await new Promise(resolve => proxy.listen(0, '127.0.0.1', resolve))
  writeFileSync(join(root, 'app-server-proxy.json'), JSON.stringify({
    service: 'uc-codex-app-server-proxy', token: 'synthetic-proxy-token', port: proxy.address().port,
  }))
  host = await startWakeServer(cfg)
  const post = async (overrides = {}, headers = { 'x-console-internal': token }) => {
    const res = await fetch('http://' + host.hostPort + '/console/wake', {
      method: 'POST', headers: { 'content-type': 'application/json', ...headers },
      body: JSON.stringify({
        purpose: 'office', agentId: 'codex', roomId: 'room_a', msgId: 'msg_a',
        sessionId: 'thread-a', deliveryId: 'delivery-a', ...overrides,
      }),
    })
    return { http: res.status, ...(await res.json()) }
  }
  assert.equal((await post({}, {})).http, 403)
  assert.equal((await post({ agentId: 'another' })).http, 403)
  assert.equal((await post({ roomId: '' })).http, 400)
  assert.equal((await post({ sessionId: 'bad/thread' })).http, 400)
  const replies = await Promise.all([
    post(), post(), post({ sessionId: 'thread-b', deliveryId: 'delivery-b' }),
  ])
  assert(replies.every(reply => reply.deliveryStatus === 'queued' && !reply.delivered))
  assert.equal(replies[0].queueId, replies[1].queueId)
  assert.equal((await post({ sessionId: 'thread-b' })).http, 409)
  const rows = queue.prepare('SELECT * FROM queued_items ORDER BY thread_id').all()
  assert.deepEqual(rows.map(row => row.thread_id), ['thread-a', 'thread-b'])
  assert.equal(steers.length, 0)
  const aText = JSON.parse(rows[0].payload_json).UserInput.content[0].text
  addHistory('thread-b', 'turn-b', 'wrong-thread', aText)
  addHistory('thread-a', 'turn-a', 'wrong-marker', aText.replace('delivery-a]', 'delivery-ab]'))
  assert.equal((await post()).deliveryStatus, 'queued')
  addHistory('thread-a', 'turn-a', 'correct', aText)
  assert.equal((await post()).itemId, 'correct')

  const urgent = { wakeMode: 'steer', deliveryId: 'urgent' }
  assert.equal((await post(urgent)).deliveryStatus, 'accepted')
  assert.equal(steers[0].expectedTurnId, 'turn-a')
  addHistory('thread-a', 'wrong-turn', 'mismatch', steers[0].text)
  assert.equal((await post(urgent)).deliveryStatus, 'accepted')
  addHistory('thread-a', 'turn-a', 'confirmed-steer', steers[0].text)
  assert.equal((await post(urgent)).deliveryStatus, 'delivered')
  assert.equal((await post({ ...urgent, deliveryId: 'changed' })).deliveryStatus, 'failed')
  assert.equal((await post({ ...urgent, deliveryId: 'timeout' })).deliveryStatus, 'unknown')
  assert.equal((await post({ ...urgent, deliveryId: 'timeout' })).deliveryStatus, 'unknown')
  assert.equal((await post({ ...urgent, sessionId: 'thread-b', deliveryId: 'idle' })).code, 'no-active-turn')
  assert.equal((await post({ wakeMode: 'mute', deliveryId: 'mute' })).deliveryStatus, 'skipped')
  assert.equal(steers.length, 3)

  await host.close()
  host = await startWakeServer(cfg)
  assert.equal((await post()).deliveryStatus, 'delivered')
  assert.equal((await post(urgent)).deliveryStatus, 'delivered')
  assert.equal(queue.prepare('SELECT count(*) AS total FROM queued_items').get().total, 2)
  assert.equal(steers.length, 3)

  // Read-only GET /console/wake/receipt recheck upgrades `delivery-b` from queued -> delivered via live history DB
  const getReceipt = async (id, headers = { 'x-console-internal': token }) => {
    const res = await fetch('http://' + host.hostPort + '/console/wake/receipt?deliveryId=' + encodeURIComponent(id), { headers })
    return { http: res.status, ...(await res.json()) }
  }
  assert.equal((await getReceipt('delivery-b', {})).http, 403)
  const bQueued = await getReceipt('delivery-b')
  assert.equal(bQueued.http, 200)
  assert.equal(bQueued.found, true)
  assert.equal(bQueued.deliveryStatus, 'queued')
  assert.equal(bQueued.sessionId, 'thread-b')
  const bText = JSON.parse(rows[1].payload_json).UserInput.content[0].text
  addHistory('thread-b', 'turn-b2', 'item-b2', bText)
  const bDelivered = await getReceipt('delivery-b')
  assert.equal(bDelivered.http, 200)
  assert.equal(bDelivered.found, true)
  assert.equal(bDelivered.deliveryStatus, 'delivered')
  assert.equal(bDelivered.itemId, 'item-b2')
  assert.equal(bDelivered.turnId, 'turn-b2')
  assert.equal(queue.prepare('SELECT count(*) AS total FROM queued_items').get().total, 2)
  console.log('Codex Office v2: auth, per-thread queue, exact history, urgent steer, GET receipt recheck and persistent dedupe passed')
} finally {
  if (host) await host.close()
  proxy.closeAllConnections()
  await new Promise(resolve => proxy.close(resolve))
  queue.close()
  history.close()
  rmSync(root, { recursive: true })
}

