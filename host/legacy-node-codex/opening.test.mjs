import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { OPENING_FALLBACK } from '../../shared/opening.mjs'
import { withSessionHint } from '../../shared/session-hint.mjs'
import { fetchAndFreezeSnapshot } from '../legacy-node-antigravity/lib/core.mjs'
import { loadConfig as loadAntigravityConfig } from '../legacy-node-antigravity/lib/config.mjs'

const script = fileURLToPath(new URL('./opening-hook.mjs', import.meta.url))

function invoke(input, port) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [script], {
      env: { ...process.env, CONSOLE_HOST: '127.0.0.1', CONSOLE_AGENT_ID: 'codex', MEM3_PORT: String(port) },
      windowsHide: true,
    })
    let out = ''
    child.stdout.setEncoding('utf8')
    child.stdout.on('data', (chunk) => { out += chunk })
    child.on('error', reject)
    child.on('close', (code) => {
      if (code !== 0) return reject(new Error(`hook exited ${code}`))
      try { resolve(JSON.parse(out)) } catch (e) { reject(e) }
    })
    child.stdin.end(JSON.stringify(input))
  })
}

test('Codex startup injects its own opening; resume/compaction do not fetch', async (t) => {
  let calls = 0
  let replyAgent = 'codex'
  let status = 200
  const server = createServer((req, res) => {
    calls++
    assert.equal(req.url, '/inject')
    assert.equal(req.headers['x-mem3-agent'], 'codex')
    res.writeHead(status, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ ok: true, agentId: replyAgent, text: 'stub fixed opening' }))
  })
  server.listen(0, '127.0.0.1')
  t.after(() => server.close())
  await once(server, 'listening')
  const port = server.address().port
  const input = { hook_event_name: 'SessionStart', source: 'startup', session_id: 'test-session' }
  assert.deepEqual((await invoke(input, port)).hookSpecificOutput, {
    hookEventName: 'SessionStart', additionalContext: withSessionHint('test-session', 'stub fixed opening'),
  })
  for (const source of ['resume', 'compact']) {
    assert.deepEqual(await invoke({ ...input, source }, port), {})
  }
  assert.equal(calls, 1)
  replyAgent = 'fish'
  assert.equal((await invoke(input, port)).hookSpecificOutput.additionalContext, withSessionHint('test-session', OPENING_FALLBACK))
  status = 503
  assert.equal((await invoke(input, port)).hookSpecificOutput.additionalContext, withSessionHint('test-session', OPENING_FALLBACK))
})

test('Antigravity uses one stable fallback after unavailable opening', async (t) => {
  const root = await mkdtemp(join(tmpdir(), 'uc-opening-'))
  t.after(() => rm(root, { recursive: true, force: true }))
  const cfg = {
    ...loadAntigravityConfig({}, { CONSOLE_DATA_ROOT: root }),
    dataRoot: root,
    stateDir: join(root, 'state'),
    injectWaitMs: 100,
    memoryUrl: 'http://127.0.0.1:1',
  }
  const first = await fetchAndFreezeSnapshot(cfg, 'stub-fallback', {
    fetchImpl: async (_url, { signal }) => {
      await new Promise((_, reject) => {
        const keepAlive = setTimeout(() => reject(new Error('abort deadline missing')), 1000)
        signal.addEventListener('abort', () => {
          clearTimeout(keepAlive)
          reject(signal.reason)
        }, { once: true })
      })
    },
  })
  assert.equal(first.text, withSessionHint('stub-fallback', OPENING_FALLBACK))
  assert.equal(first.version, 'fallback-manual')
  const second = await fetchAndFreezeSnapshot(cfg, 'stub-fallback', {
    fetchImpl: async () => { assert.fail('frozen fallback should not refetch') },
  })
  assert.equal(second.cached, true)
  assert.equal(second.text, first.text)
})
