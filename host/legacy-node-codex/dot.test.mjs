import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, readFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { disableDot, dotListener, enrollDot } from './lib/dot-member.mjs'
import { openPrimary } from './lib/dot-client.mjs'

function fixture(t) {
  const dataRoot = mkdtempSync(join(tmpdir(), 'uc-dot-'))
  t.after(() => rmSync(dataRoot, { recursive: true, force: true }))
  const agents = []
  const members = []
  const cfg = { dataRoot, agentId: 'test', consoleUrl: 'http://127.0.0.1', officePort: 1 }
  async function call(url, body) {
    if (url.endsWith('/agents')) {
      if (body) agents.push(body)
      return { agents }
    }
    if (body) members.push({ agent_id: body.agentId, kind: body.kind })
    return { members }
  }
  const dot = { name: 'Demo', identity: 'a'.repeat(64) }
  const enroll = id => enrollDot(cfg, id, async () => dot, call)
  return { cfg, agents, members, call, dot, enroll }
}

test('first check-in, repeat, account change and existing card isolation', async t => {
  const { agents, members, dot, enroll } = fixture(t)
  const id = await enroll()
  agents[0].nick = 'Custom'
  assert.equal(await enroll(), id)
  assert.equal(agents[0].nick, 'Custom')
  assert.deepEqual(members, [{ agent_id: id, kind: 'remote' }])
  dot.identity = 'b'.repeat(64)
  await assert.rejects(enroll(id))
  assert.notEqual(await enroll(), id)
  assert.equal(agents.length, 2)
})

test('link a remote card, preserve mute, never take a local member', async t => {
  const { agents, members, enroll } = fixture(t)
  agents.push({ id: 'local', hosts: { test: {} } }, { id: 'existing' })
  members.push({ agent_id: 'existing', kind: 'remote', wake_mode: 'off' })
  await assert.rejects(enroll('local'))
  assert.equal(await enroll('existing'), 'existing')
  assert.equal(members.length, 1)
  assert.equal(members[0].wake_mode, 'off')
})

test('retry after failed lobby join recovers the same card', async t => {
  const { cfg, dot, agents, call, enroll } = fixture(t)
  await assert.rejects(enrollDot(cfg, null, async () => dot, (url, body) => {
    if (url.endsWith('/members') && body) throw Error('offline')
    return call(url, body)
  }))
  assert.equal(await enroll(), agents[0].id)
  assert.equal(agents.length, 1)
})

test('host checks callback and account, stable request per delivery', async t => {
  const { cfg, dot, enroll } = fixture(t)
  const agentId = await enroll()
  const listener = dotListener(cfg, '127.0.0.1:32123')
  listener.publish()
  const { key } = JSON.parse(readFileSync(join(cfg.dataRoot, 'control/codex-dots/test.listener')))
  const body = { agentId, deliveryId: 'd1', text: 'synthetic' }
  const ids = []
  dot.send = async (text, id) => { ids.push(id); return 'accepted' }
  const wake = () => listener.wake(body, 'Bearer ' + key, async () => dot)
  assert.equal(await listener.wake(body, 'wrong'), 'rejected')
  assert.equal(await wake(), 'accepted')
  assert.equal(await wake(), 'accepted')
  assert.equal(ids[0], ids[1])
  disableDot(cfg, agentId)
  assert.equal(await wake(), 'offline')
  assert.equal(await enroll(), agentId)
  dot.identity = 'c'.repeat(64)
  assert.equal(await wake(), 'offline')
  assert.equal(ids.length, 2)
  listener.close()
})

test('primary only, lost receipt readback and unknown outcome without resubmit', async () => {
  const claims = { 'https://api.openai.com/auth': { chatgpt_account_id: 'a', chatgpt_user_id: 'u' } }
  const auth = async () => 'test.' + Buffer.from(JSON.stringify(claims)).toString('base64url') + '.test'
  const profile = { id: 'dot', messaging_room_id: '00000000-0000-4000-8000-000000000000' }
  let posts = 0
  const request = async (url, opts) => {
    if (url.endsWith('/tbo/primary')) return Response.json({ profile })
    assert.ok(url.includes('/rooms/' + profile.messaging_room_id + '/messages'))
    if (opts.method === 'POST') {
      posts++
      throw Error('timeout')
    }
    return Response.json({ items: [{ request_id: 'one' }] })
  }
  const client = await openPrimary({}, auth, request)
  assert.equal(await client.send('demo', 'one'), 'accepted')
  assert.equal(await client.send('demo', 'two'), 'unknown')
  assert.equal(posts, 2)
  profile.scope = 'shared'
  await assert.rejects(openPrimary({}, auth, request))
})
