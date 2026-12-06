import assert from 'node:assert/strict'
import net from 'node:net'
import { once } from 'node:events'
import { apply } from '../host/plugin/lib/index.js'

const reservation = net.createServer().listen(0, '127.0.0.1')
await once(reservation, 'listening')
const local = `http://127.0.0.1:${reservation.address().port}`
reservation.close()
await once(reservation, 'close')

const upstream = 'http://127.0.0.1:1'
const memory = 'http://127.0.0.1:2'
const realFetch = globalThis.fetch
const bindAttempts = []
const prompts = []
const receipts = []
let creates = 0
let binding = null
let phase = 0
let finishBoot
const boot = new Promise((resolve) => { finishBoot = resolve })
globalThis.fetch = async (url, options) => {
  if (url.startsWith(local + '/')) return realFetch(url, options)
  const { pathname, origin } = new URL(url)
  assert.ok(origin === upstream || origin === memory)
  if (pathname === '/ensure') return Response.json({ services: { memory: { port: 2 } } })
  if (pathname === '/inject') return Response.json({ ok: true, text: '' })
  if (pathname === '/tasks/notify/claim') {
    if (phase === 0) {
      finishBoot()
      return Response.json({ claimed: [] })
    }
    return Response.json({ claimed: [{ id: phase, kind: 'dream', task_id: `task-${phase}` }] })
  }
  if (pathname.startsWith('/tasks/notify/')) {
    receipts.push(JSON.parse(options.body))
    if (phase === 5) return Response.json({ ok: false, code: 'stale-lease' }, { status: 409 })
    return Response.json({ ok: true })
  }
  if (pathname === '/sessions') return Response.json({ ok: true, session: {} })
  assert.equal(pathname, '/bindings')
  if (options.method === 'GET') {
    if (phase === 1) return Response.json({ ok: false }, { status: 503 })
    return Response.json({ bindings: binding ? [binding] : [] })
  }
  const body = JSON.parse(options.body)
  bindAttempts.push(body.sessionId)
  if (phase === 2) return Response.json({ ok: false, code: 'unknown-session' }, { status: 404 })
  binding = { ...body, version: 1 }
  return Response.json({ ok: true, binding })
}

let dispose
try {
  apply({
    get: (name) => name === 'sessionController' ? {
      create: async () => ({ sessionId: `maintenance-${++creates}` }),
      prompt: async (request) => prompts.push(request),
    } : undefined,
    tools: { register: () => () => {} },
    on: () => () => {},
    effect: (fn) => { dispose = fn() },
  }, {
    consoleUrl: upstream, port: Number(new URL(local).port),
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
  })
  await Promise.race([boot, new Promise((_, reject) => {
    setTimeout(() => reject(new Error('Plugin boot timed out')), 3000).unref()
  })])

  async function poll(next) {
    phase = next
    return realFetch(local + '/console/maintenance', { method: 'POST', signal: AbortSignal.timeout(5000) })
      .then((r) => r.json())
  }

  assert.equal((await poll(1)).ok, false)
  assert.equal(creates, 0, 'Binding read failure must never create a session')
  assert.equal((await poll(2)).ok, false)
  assert.equal(creates, 1)
  assert.equal(prompts.length, 0, 'Wait for binding confirmation before prompting')
  assert.equal((await poll(3)).ok, true)
  assert.equal((await poll(4)).ok, true)
  assert.equal(creates, 1)
  assert.deepEqual(bindAttempts, ['maintenance-1', 'maintenance-1'])
  assert.deepEqual(prompts.map((r) => r.sessionId), ['maintenance-1', 'maintenance-1'])
  assert.match(prompts[0].content[0].text, /POST \/tasks\/task-3\/claim/)
  assert.deepEqual(receipts.map((r) => r.ok), [false, false, true, true])
  const rejectedReceipt = await poll(5)
  assert.equal(rejectedReceipt.ok, false)
  assert.equal(rejectedReceipt.delivered, 0)
  assert.equal(rejectedReceipt.error, 'notification-receipt-failed')
  console.log('Maintenance binding outage, bind retry, session reuse, and rejected receipt passed')
} finally {
  dispose?.()
  globalThis.fetch = realFetch
}
