import assert from 'node:assert/strict'
import { test } from 'node:test'
import { createServer } from 'node:http'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
// Historical Node adapter regression only; neither legacy adapter is installed
// by UC v2. Do not start an archived host unless this isolated test is explicit.
test('legacy media uses current bindings, never an office fallback', {
  skip: process.env.UC_RUN_LEGACY_NODE_TEST !== '1'
}, async t => {
  const { startWakeServer } = await import('./legacy-node-codex/lib/wake-endpoint.mjs')
  const { createCallbackHandler, claimQueuedWakesForSession } = await import('./legacy-node-antigravity/lib/core.mjs')
  const { loadConfig } = await import('./legacy-node-antigravity/lib/config.mjs')
  const root = mkdtempSync(join(tmpdir(), 'uc-media-host-'))
  t.after(() => rmSync(root, { recursive: true, force: true }))
  const token = 'only-a-stub'
  mkdirSync(join(root, 'control'))
  writeFileSync(join(root, 'control', 'internal.token'), token)
  writeFileSync(join(root, 'config.json'), '{}')
  const bindings = [{agentId:'alpha', purpose:'office', sessionId:'same', version:1}]
  const listen = async handler => {
    const server = createServer(handler)
    await new Promise(resolve => server.listen(0, '127.0.0.1', resolve))
    t.after(() => new Promise(resolve => server.close(resolve)))
    return 'http://127.0.0.1:' + server.address().port
  }
  const consoleUrl = await listen((req, res) => {
    assert.equal(req.method, 'GET')
    assert.equal(req.url, '/bindings')
    res.end(JSON.stringify({bindings}))
  })
  const base = {agentId:'alpha', consoleUrl, dataRoot:root, callbackPort:0, callbackHost:'127.0.0.1'}
  const codex = await startWakeServer({...base, threadId:'same', stateDir:root, codexHome:root})
  t.after(() => codex.close())
  const cd = 'http://' + codex.hostPort
  const cfg = {...loadConfig({pluginDataDir:root, configFile:join(root,'config.json'),dataRoot:root},{}),
    ...base, nudgeEnabled:false, activeWakeWaitMs:0, internalToken:token}
  const ag = await listen(createCallbackHandler(cfg))
  const post = async (url, changes={}, secret=token) => {
    const response = await fetch(url+'/console/wake',{method:'POST',headers:{'content-type':'application/json','x-console-internal':secret},
      body:JSON.stringify({agentId:'alpha', purpose:'media', eventId:'ref', text:'media ref', sessionId:'same', bindingVersion:2,...changes})})
    return response.json()
  }
  for(const host of [cd,ag]) {
    assert.equal((await post(host)).code, 'no-binding')
    assert.equal((await post(host,{},'wrong')).ok, false)
  }
  bindings.push({agentId:'alpha', purpose:'media', sessionId:'same', version:2})
  for(const host of [cd,ag]) {
    assert.equal((await post(host,{sessionId:'other'})).code,'stale-binding')
    assert.equal((await post(host,{bindingVersion:1})).code,'stale-binding')
    assert.equal((await post(host,{text:''})).code,'invalid-media-wake')
  }
  await post(ag)
  const claimed = await claimQueuedWakesForSession(cfg,'same')
  assert.deepEqual(claimed.map(i=>[i.purpose,i.directText]),[['media','media ref']])
  await post(ag,{eventId:'next'})
  bindings.pop()
  assert.deepEqual(await claimQueuedWakesForSession(cfg,'same'),[])
})
