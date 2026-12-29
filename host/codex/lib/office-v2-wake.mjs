import { timingSafeEqual } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { createRequire } from 'node:module'
import { proxyStatus, proxySteer } from './app-server-proxy-client.mjs'
import { historyDbPath, queueMessage } from './codex-queue.mjs'

const require = createRequire(import.meta.url)
const safeId = (value) => typeof value === 'string' && /^[A-Za-z0-9_-]{1,200}$/.test(value)

function authenticated(cfg, headers) {
  try {
    if (!cfg.dataRoot) return false
    const expected = Buffer.from(readFileSync(join(cfg.dataRoot, 'control', 'internal.token'), 'utf8').trim())
    const supplied = Buffer.from(String(headers['x-console-internal'] || '').trim())
    return expected.length > 0 && expected.length === supplied.length && timingSafeEqual(expected, supplied)
  } catch {
    return false
  }
}

function historyReceipt(cfg, threadId, marker, expectedTurnId) {
  let db
  try {
    const { DatabaseSync } = require('node:sqlite')
    db = new DatabaseSync(historyDbPath(cfg), { readOnly: true })
    const rows = db.prepare(`
      SELECT item_id, turn_id, item_json FROM thread_items
      WHERE thread_id = ? AND item_type = 'userMessage' AND instr(item_json, ?) > 0
    `).iterate(threadId, marker)
    for (const row of rows) {
      if (expectedTurnId && row.turn_id !== expectedTurnId) continue
      let item
      try { item = JSON.parse(row.item_json) } catch { continue }
      if (item?.type === 'userMessage' && Array.isArray(item.content) &&
          item.content.some(part => part?.type === 'text' && typeof part.text === 'string' &&
            part.text.split(/\r?\n/, 1)[0] === marker)) {
        return { turnId: row.turn_id, itemId: row.item_id }
      }
    }
  } catch { /* The history store may be unavailable while Desktop is closed. */ }
  finally { db?.close() }
  return null
}

function response(httpStatus, deliveryStatus, fields = {}) {
  return {
    httpStatus,
    body: {
      ok: ['accepted', 'queued', 'delivered', 'skipped'].includes(deliveryStatus),
      deliveryStatus,
      accepted: ['accepted', 'queued', 'delivered'].includes(deliveryStatus),
      queued: deliveryStatus === 'queued',
      delivered: deliveryStatus === 'delivered',
      ...fields,
    },
  }
}

export async function handleOfficeV2Wake(cfg, body, headers) {
  if (!authenticated(cfg, headers) || (body.agentId || body.memberId) !== cfg.agentId) {
    return response(403, 'failed', { code: 'invalid-office-v2-sender' })
  }
  const { roomId, sessionId: threadId, msgId, deliveryId } = body
  if (![roomId, threadId, msgId, deliveryId].every(safeId)) {
    return response(400, 'failed', { code: 'invalid-office-v2-target' })
  }
  const target = { roomId, threadId, msgId, deliveryId }
  const mode = body.wakeMode === 'mute' ? 'mute' : (body.wakeMode === 'steer' || body.urgent === true) ? 'steer' : 'queue'
  const marker = `[UC Office v2 deliveryId=${deliveryId}]`
  const text = [
    marker,
    `[统一控制台办公室] 收到定向消息。调用 office_call 读取原文：roomId=${roomId} msgId=${msgId}`,
    ...(['none', 'on_done', 'needed'].includes(body.replyPolicy) ? [`replyPolicy=${body.replyPolicy}`] : []),
  ].join('\n')

  let db
  try {
    const { DatabaseSync } = require('node:sqlite')
    db = new DatabaseSync(join(cfg.stateDir, 'office-v2-deliveries.sqlite'))
    db.exec(`
      PRAGMA busy_timeout = 5000;
      CREATE TABLE IF NOT EXISTS office_deliveries (
        id TEXT PRIMARY KEY, room_id TEXT NOT NULL, msg_id TEXT NOT NULL,
        thread_id TEXT NOT NULL, mode TEXT NOT NULL, receipt TEXT NOT NULL
      );
    `)
    const save = db.prepare(`
      UPDATE office_deliveries SET receipt = ?
      WHERE id = ? AND json_extract(receipt, '$.deliveryStatus') <> 'delivered'
    `)
    const load = db.prepare('SELECT * FROM office_deliveries WHERE id = ?')
    const unknown = { deliveryStatus: 'unknown', code: 'dispatch-unconfirmed' }
    // Reserve before touching Desktop. A process loss between dispatch and receipt stays
    // unknown and is checked against history on retry without repeating the side effect.
    const claim = db.prepare(`
      INSERT INTO office_deliveries (id, room_id, msg_id, thread_id, mode, receipt)
      VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(id) DO NOTHING
    `).run(deliveryId, roomId, msgId, threadId, mode, JSON.stringify(unknown))
    let receipt
    if (claim.changes === 0) {
      const previous = load.get(deliveryId)
      if (previous.room_id !== roomId || previous.msg_id !== msgId ||
          previous.thread_id !== threadId || previous.mode !== mode) {
        return response(409, 'failed', { ...target, code: 'delivery-id-conflict' })
      }
      receipt = JSON.parse(previous.receipt)
    } else {
      receipt = await dispatch(cfg, mode, threadId, deliveryId, text, (turnId) => {
        save.run(JSON.stringify({ ...unknown, turnId }), deliveryId)
      })
      if (!save.run(JSON.stringify(receipt), deliveryId).changes) receipt = JSON.parse(load.get(deliveryId).receipt)
    }

    if (['unknown', 'queued', 'accepted'].includes(receipt.deliveryStatus)) {
      const evidence = historyReceipt(cfg, threadId, marker, mode === 'steer' ? receipt.turnId : undefined)
      if (evidence) {
        receipt = { ...receipt, ...evidence, deliveryStatus: 'delivered', code: 'session-received' }
        save.run(JSON.stringify(receipt), deliveryId)
      }
    }
    return response(200, receipt.deliveryStatus, { ...target, ...receipt })
  } catch {
    return response(200, 'unknown', { ...target, code: 'delivery-store-unavailable' })
  } finally {
    db?.close()
  }
}

export function queryOfficeV2Receipt(cfg, deliveryId, headers) {
  if (!authenticated(cfg, headers)) {
    return { httpStatus: 403, body: { ok: false, code: 'invalid-office-v2-sender' } }
  }
  const dlv = String(deliveryId || '').trim()
  if (!safeId(dlv)) {
    return { httpStatus: 400, body: { ok: false, code: 'invalid-office-v2-target', error: 'invalid deliveryId' } }
  }
  let db
  try {
    const { DatabaseSync } = require('node:sqlite')
    db = new DatabaseSync(join(cfg.stateDir, 'office-v2-deliveries.sqlite'))
    db.exec(`
      PRAGMA busy_timeout = 5000;
      CREATE TABLE IF NOT EXISTS office_deliveries (
        id TEXT PRIMARY KEY, room_id TEXT NOT NULL, msg_id TEXT NOT NULL,
        thread_id TEXT NOT NULL, mode TEXT NOT NULL, receipt TEXT NOT NULL
      );
    `)
    const row = db.prepare('SELECT * FROM office_deliveries WHERE id = ?').get(dlv)
    if (!row) {
      return { httpStatus: 200, body: { ok: true, found: false, deliveryId: dlv } }
    }
    let receipt = JSON.parse(row.receipt)
    const marker = `[UC Office v2 deliveryId=${dlv}]`
    if (['unknown', 'queued', 'accepted'].includes(receipt.deliveryStatus)) {
      const evidence = historyReceipt(cfg, row.thread_id, marker, row.mode === 'steer' ? receipt.turnId : undefined)
      if (evidence) {
        receipt = { ...receipt, ...evidence, deliveryStatus: 'delivered', code: 'session-received' }
        db.prepare(`
          UPDATE office_deliveries SET receipt = ?
          WHERE id = ? AND json_extract(receipt, '$.deliveryStatus') <> 'delivered'
        `).run(JSON.stringify(receipt), dlv)
      }
    }
    return {
      httpStatus: 200,
      body: {
        ok: true,
        found: true,
        deliveryId: dlv,
        roomId: row.room_id,
        msgId: row.msg_id,
        sessionId: row.thread_id,
        threadId: row.thread_id,
        ...receipt,
      },
    }
  } catch {
    return { httpStatus: 200, body: { ok: false, found: false, deliveryId: dlv, code: 'delivery-store-unavailable' } }
  } finally {
    db?.close()
  }
}

async function dispatch(cfg, mode, threadId, deliveryId, text, recordExpectedTurn) {
  if (mode === 'mute') return { deliveryStatus: 'skipped', code: 'muted' }

  if (mode === 'queue') {
    const queued = await queueMessage(cfg, threadId, text, { mode: 'direct' })
    if (queued.ok) return { deliveryStatus: 'queued', queueId: queued.queueId }
    return { deliveryStatus: queued.code === 'no-queue-db' ? 'offline' : 'failed', code: queued.code }
  }

  const state = await proxyStatus(cfg, { timeoutMs: cfg.proxyStatusTimeoutMs })
  if (!state.available) return { deliveryStatus: 'offline', code: state.code }
  const active = Object.hasOwn(state.activeTurns, threadId) ? state.activeTurns[threadId] : null
  const expectedTurnId = active?.turnId
  if (!expectedTurnId) return { deliveryStatus: 'failed', code: active ? 'active-turn-unknown' : 'no-active-turn' }

  recordExpectedTurn(expectedTurnId)
  const result = await proxySteer(cfg, { threadId, expectedTurnId, text, clientUserMessageId: deliveryId })
  if (result.ok && result.accepted && result.threadId === threadId && result.turnId === expectedTurnId) {
    return { deliveryStatus: 'accepted', turnId: expectedTurnId }
  }
  const definite = ['no-proxy', 'no-active-turn', 'turn-mismatch', 'active-turn-unknown', 'steer-rejected', 'unauthorized']
  return {
    deliveryStatus: definite.includes(result.code) ? 'failed' : 'unknown',
    code: result.code || 'steer-unconfirmed',
    turnId: expectedTurnId,
  }
}
