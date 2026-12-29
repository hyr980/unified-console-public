import test from 'node:test'
import assert from 'node:assert/strict'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { setTimeout as wait } from 'node:timers/promises'
import { attachDesktopWake } from './lib/desktop-wake.mjs'

test('desktop callback registers once without proxy and transfers ownership after shutdown', async t => {
  const dir = mkdtempSync(join(tmpdir(), 'uc-wake-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  let reports = 0
  const mock = createServer((req, res) => {
    if (req.url === '/agents') reports++
    res.end(JSON.stringify({ ok: true }))
  })
  mock.listen(0, '127.0.0.1')
  await once(mock, 'listening')
  t.after(() => mock.close())
  const probe = createServer().listen(0, '127.0.0.1')
  await once(probe, 'listening')
  const callbackPort = probe.address().port
  await new Promise(done => probe.close(done))
  const port = mock.address().port
  const cfg = {
    agentId: 'test',
    stateDir: dir,
    dataRoot: dir,
    codexHome: dir,
    codexExe: process.execPath,
    threadId: 'test',
    consoleUrl: 'http://127.0.0.1:' + port,
    callbackHost: '127.0.0.1',
    callbackPort,
  }
  const first = attachDesktopWake(cfg)
  t.after(first)
  for (let i = 0; i < 40 && !reports; i++) await wait(50)
  assert.equal(reports, 1)
  const second = attachDesktopWake(cfg)
  t.after(second)
  await wait(400)
  assert.equal(reports, 1)
  await first()
  for (let i = 0; i < 130 && reports < 2; i++) await wait(50)
  assert.equal(reports, 2)
  const status = await (await fetch('http://127.0.0.1:' + callbackPort + '/console/status')).json()
  assert.equal(status.state.wakeSupported, true)
  assert.equal(status.state.deliveryCapability, 'cli-queue')
  assert.equal(status.state.codexCliAvailable, true)
  assert.equal(status.state.officeSteerSupported, false)
  await second()
  await assert.rejects(fetch('http://127.0.0.1:' + callbackPort + '/console/status'))
})
