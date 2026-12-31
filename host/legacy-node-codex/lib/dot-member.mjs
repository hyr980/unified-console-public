import { createHash, randomBytes } from 'node:crypto'
import { linkSync, mkdirSync, readFileSync, renameSync, writeFileSync, unlinkSync } from 'node:fs'
import { join } from 'node:path'
import { openPrimary } from './dot-client.mjs'

const validId = /^[a-z][a-z0-9_-]{0,47}$/
const directory = cfg => join(cfg.dataRoot, 'control', 'codex-dots')
const cardPath = (cfg, id) => join(directory(cfg), id + '.json')

function read(file) {
  try { return JSON.parse(readFileSync(file, 'utf8')) }
  catch (error) {
    if (error.code !== 'ENOENT') throw error
    return null
  }
}

function save(file, value) {
  const temp = file + '.' + randomBytes(8).toString('hex')
  writeFileSync(temp, JSON.stringify(value), { mode: 0o600, flag: 'wx' })
  renameSync(temp, file)
}

async function local(url, body, headers = {}) {
  const response = await fetch(url, {
    redirect: 'error', signal: AbortSignal.timeout(5000),
    method: body ? 'POST' : 'GET', headers: { ...headers, 'Content-Type': 'application/json' },
    body: body && JSON.stringify(body)
  })
  if (!response.ok) throw Error('UC HTTP ' + response.status)
  return response.json()
}

// Explicit enrollment only. Retain a pending claim so a partial registration can resume.
export async function enrollDot(cfg, existingId, discover = openPrimary, call = local) {
  if (!validId.test(cfg.agentId) || !cfg.dataRoot) throw Error('Invalid Codex plugin configuration')
  const dot = await discover(cfg)
  const dir = directory(cfg)
  mkdirSync(dir, { recursive: true })
  const index = join(dir, dot.identity + '.claim')
  const prior = read(index)
  const id = existingId || prior?.id || 'dot-' + dot.identity.slice(0, 20)
  if (!validId.test(id) || id === cfg.agentId || (prior && prior.id !== id)) {
    throw Error('Invalid or conflicting member ID')
  }
  const file = cardPath(cfg, id)
  const card = read(file)
  if (card && (card.identity !== dot.identity || card.host !== cfg.agentId)) {
    throw Error('Member belongs to another Dot or host')
  }
  const agentsUrl = cfg.consoleUrl + '/agents'
  const membersUrl = 'http://127.0.0.1:' + cfg.officePort + '/api/v2/rooms/room_lobby/members'
  const headers = call === local ? {
    'X-Console-Internal': readFileSync(join(cfg.dataRoot, 'control', 'internal.token'), 'utf8').trim()
  } : {}
  const { agents } = await call(agentsUrl)
  const { members } = await call(membersUrl, undefined, headers)
  const agent = agents.find(a => a.id === id)
  const member = members.find(m => m.agent_id === id)
  if (Object.keys(agent?.hosts || {}).length || (member && member.kind !== 'remote')) {
    throw Error('Cannot claim a local member')
  }
  if (!prior && !card && (existingId ? !agent : agent || member)) {
    throw Error('Check the existing card ID before linking')
  }
  if (!prior) writeFileSync(index, JSON.stringify({ id }), { flag: 'wx', mode: 0o600 })
  const pending = file + '.pending'
  if (!card) {
    const claim = read(pending)
    if (!claim) writeFileSync(pending, JSON.stringify({ identity: dot.identity, host: cfg.agentId }), { flag: 'wx' })
    else if (claim.identity !== dot.identity || claim.host !== cfg.agentId) throw Error('Card already claimed')
  }
  if (!agent) await call(agentsUrl, { id, nick: dot.name })
  if (!member) await call(membersUrl, { agentId: id, kind: 'remote' }, headers)
  if (!card) {
    // A competing enrollment must never replace a completed card.
    linkSync(pending, file)
    unlinkSync(pending)
  }
  return id
}

// Keep the identity reservation when disabling direct delivery, including while signed out.
export function disableDot(cfg, id) {
  if (!validId.test(id || '')) throw Error('Expected a member ID')
  const file = cardPath(cfg, id)
  const card = read(file)
  if (!card || card.host !== cfg.agentId) throw Error('No matching Dot binding')
  renameSync(file, file + '.pending')
}

export function dotListener(cfg, hostPort, key = randomBytes(32).toString('hex')) {
  const dir = directory(cfg)
  const port = Number(hostPort.split(':')[1])
  const runtime = join(dir, cfg.agentId + '.listener')
  return {
    publish() {
      mkdirSync(dir, { recursive: true })
      save(runtime, { port, key, updated: Date.now() })
    },
    close() {
      if (read(runtime)?.key === key) unlinkSync(runtime)
    },
    async wake(body, authorization, discover = openPrimary) {
      if (authorization !== 'Bearer ' + key || !validId.test(body?.agentId || '') ||
          !body.deliveryId || typeof body.text !== 'string' || !body.text || body.text.length > 1600) {
        return 'rejected'
      }
      const card = read(cardPath(cfg, body.agentId))
      if (!card || card.host !== cfg.agentId) return 'offline'
      const dot = await discover(cfg)
      if (dot.identity !== card.identity || read(cardPath(cfg, body.agentId))?.identity !== dot.identity) {
        return 'offline'
      }
      const bytes = createHash('sha256').update(JSON.stringify([card.identity, body.deliveryId])).digest()
      bytes[6] = (bytes[6] & 15) | 80
      bytes[8] = (bytes[8] & 63) | 128
      const hex = bytes.subarray(0, 16).toString('hex')
      const requestId = [hex.slice(0,8), hex.slice(8,12), hex.slice(12,16), hex.slice(16,20), hex.slice(20)].join('-')
      return dot.send(body.text, requestId)
    }
  }
}
