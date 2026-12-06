import { loadConfig } from './lib/config.mjs'
import {
  ackQueueItems,
  checkServicesAndEnsure,
  httpJson,
  listQueueState,
  registerSession,
  resolveBinding,
  resolveEffectiveHostPort,
  resolveExpectedInternalToken,
} from './lib/core.mjs'

const cmd = process.argv[2] || 'status'
const cfg = loadConfig()

async function authHeaders() {
  const token = await resolveExpectedInternalToken(cfg)
  return token ? { 'x-console-internal': token } : {}
}

async function run() {
  const effectiveHost = await resolveEffectiveHostPort(cfg)

  if (cmd === 'status') {
    const headers = await authHeaders()
    const [ctrl, cb, binding, queue] = await Promise.all([
      httpJson(`${cfg.consoleUrl}/status`, { timeoutMs: 2500 }).catch((e) => ({ ok: false, error: String(e) })),
      effectiveHost
        ? httpJson(`http://${effectiveHost}/console/status`, { headers, timeoutMs: 1500 }).catch((e) => ({ ok: false, error: String(e) }))
        : Promise.resolve({ ok: false, error: 'no-active-callback' }),
      resolveBinding(cfg, 'office'),
      listQueueState(cfg),
    ])
    console.log(JSON.stringify({
      ok: true,
      agentId: cfg.agentId,
      ports: { control: cfg.consolePort, office: cfg.officePort, memory: cfg.memoryPort, configuredCallback: cfg.callbackPort, effectiveHost },
      dataRoot: cfg.dataRoot,
      controlStatus: ctrl.ok ? ctrl.data : ctrl,
      callbackStatus: cb.ok ? cb.data : cb,
      officeBinding: binding,
      localQueue: {
        queued: queue.queued.length,
        emitted: queue.emitted.length,
        received: queue.received.length,
        acked: queue.acked.length,
        superseded: queue.superseded.length,
        items: queue.items,
      },
    }, null, 2))
    return
  }

  if (cmd === 'queue') {
    const sid = process.argv[3] || undefined
    if (effectiveHost) {
      const headers = await authHeaders()
      const qs = sid ? `?sessionId=${encodeURIComponent(sid)}` : ''
      const r = await httpJson(`http://${effectiveHost}/console/queue${qs}`, { headers, timeoutMs: 1500 })
      console.log(JSON.stringify(r.data, null, 2))
      return
    }
    const queue = await listQueueState(cfg, { sessionId: sid })
    console.log(JSON.stringify({ ok: true, agentId: cfg.agentId, ...queue }, null, 2))
    return
  }

  if (cmd === 'ack') {
    const sid = process.argv[3]
    const eventIds = process.argv.slice(4)
    if (!sid || !eventIds.length) {
      throw new Error('Usage: node cli.mjs ack <sessionId> <eventId1> [eventId2 ...]')
    }
    if (effectiveHost) {
      const headers = await authHeaders()
      const r = await httpJson(`http://${effectiveHost}/console/queue/ack`, {
        method: 'POST',
        headers,
        body: { sessionId: sid, eventIds },
        timeoutMs: 1500,
      })
      console.log(JSON.stringify(r.data, null, 2))
      return
    }
    const r = await ackQueueItems(cfg, { sessionId: sid, eventIds })
    console.log(JSON.stringify(r, null, 2))
    return
  }

  if (cmd === 'ensure') {
    const r = await checkServicesAndEnsure(cfg, { forceEnsure: process.argv.includes('--force') })
    console.log(JSON.stringify(r, null, 2))
    return
  }

  if (cmd === 'register') {
    const sessionId = process.argv[3]
    const workspace = process.argv[4] || process.cwd()
    if (!sessionId) throw new Error('Usage: node cli.mjs register <sessionId> [workspace]')
    const r = await registerSession(cfg, { sessionId, workspace, hostPort: effectiveHost })
    console.log(JSON.stringify(r, null, 2))
    return
  }

  throw new Error(`Unknown command: ${cmd}. Use status | queue | ack | ensure | register`)
}

run().catch((e) => {
  console.error(JSON.stringify({ ok: false, error: String(e?.message || e) }, null, 2))
  process.exit(1)
})
