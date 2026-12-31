
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtemp, rm } from 'node:fs/promises'
import { createServer } from 'node:http'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath } from 'node:url'
import { MOOD_CLEARED, renderMoodInjection, renderMoodText, stableMoodText } from '../../shared/emotion.mjs'
import { fetchMoodTextForTurn, updateTurnSession } from '../legacy-node-antigravity/lib/core.mjs'

const prefix = '\u5f53\u524d\u5fc3\u5883\u4f59\u6e29\uff1a'
const ageMinutes = (n) => n + '\u5206\u949f\u524d'
const mood = (kind, age) => prefix + kind + '\uff08' + age + '\uff09'
const a = mood('A', ageMinutes(2))
const agedA = mood('A', ageMinutes(30))
const b = mood('B', ageMinutes(30))
const state = (rendered) => ({ ok: true, episodeView: { empty: !rendered, rendered } })

async function setup(t) {
  const root = await mkdtemp(join(tmpdir(), 'uc-mood-test-'))
  let next = a
  const server = createServer((req, res) => {
    if (!req.url.startsWith('/emotion2/state?')) { res.writeHead(404).end(); return }
    if (next === null) { res.writeHead(503).end(); return }
    res.setHeader('Content-Type', 'application/json')
    res.end(JSON.stringify(state(next)))
  })
  server.listen(0, '127.0.0.1')
  await once(server, 'listening')
  t.after(async () => {
    await new Promise((resolve) => server.close(resolve))
    await rm(root, { recursive: true, force: true })
  })
  return { root, port: server.address().port, set: (text) => { next = text } }
}

test('stable model text strips the age slot but retains the cause and secondary mood', () => {
  const cause = 'replay from ' + ageMinutes(5)
  const tail = '\uff1b\u53e6\u6709B'
  const original = prefix + 'A\uff08' + cause + '\uff0c' + ageMinutes(2) + '\uff09' + tail
  assert.equal(renderMoodInjection(state(original)), prefix + 'A\uff08' + cause + '\uff09' + tail)
  assert.equal(renderMoodText(state(original)), original)
  assert.equal(renderMoodInjection(state(a)), renderMoodInjection(state(agedA)))
  assert.notEqual(renderMoodInjection(state(a)), renderMoodInjection(state(b)))
  assert.equal(stableMoodText(mood('A', '\u521a\u521a')), prefix + 'A')
  assert.equal(renderMoodInjection(state('')), '')
})

test('Codex hook emits per session on change, clears once, retries after transport error', async (t) => {
  const ctx = await setup(t)
  const script = fileURLToPath(new URL('./emotion-hook.mjs', import.meta.url))
  let turn = 0
  async function invoke(session = 's1') {
    const child = spawn(process.execPath, [script], {
      env: { ...process.env, CONSOLE_HOST: '127.0.0.1', MEM3_PORT: String(ctx.port), CONSOLE_AGENT_ID: 'codex',
        CONSOLE_CODEX_STATE_DIR: ctx.root, CONSOLE_BILI_AUTO_ENABLED: 'false' },
      windowsHide: true,
    })
    let out = ''
    child.stdout.setEncoding('utf8').on('data', (chunk) => { out += chunk })
    child.stdin.end(JSON.stringify({ hook_event_name: 'UserPromptSubmit', session_id: session, turn_id: String(++turn), prompt: 'test' }))
    const [code] = await once(child, 'close')
    assert.equal(code, 0)
    return JSON.parse(out).hookSpecificOutput?.additionalContext || ''
  }
  // ⚠️ 2026-12-23：UserPromptSubmit 现在总会带一行当前会话 ID 提示（session 参数用），
  //    所以原先「没变化就返回空串」的断言改为「没变化时只剩提示」。
  const hintOf = (session) => `[Unified Console] 当前会话 ID=${session}；调 memory_search / memory_get 时把 session 填成这个 ID，调 office_call(send|reply) 时把 sessionId 填成这个 ID。`
  const withHint = (session, text) => [text, hintOf(session)].filter(Boolean).join('\n\n')
  assert.equal(await invoke(), withHint('s1', prefix + 'A'))
  ctx.set(agedA)
  assert.equal(await invoke(), withHint('s1', ''))
  assert.equal(await invoke('s2'), withHint('s2', prefix + 'A'))
  ctx.set(null)
  assert.equal(await invoke(), withHint('s1', ''))
  ctx.set(a)
  assert.equal(await invoke(), withHint('s1', ''))
  ctx.set(b)
  assert.equal(await invoke(), withHint('s1', prefix + 'B'))
  ctx.set('')
  assert.equal(await invoke(), withHint('s1', MOOD_CLEARED))
  assert.equal(await invoke(), withHint('s1', ''))
  ctx.set(b)
  assert.equal(await invoke(), withHint('s1', prefix + 'B'))
})

test('Antigravity emits at most once on overlapping invocations and across unchanged turns', async (t) => {
  const ctx = await setup(t)
  const cfg = { stateDir: ctx.root, memoryUrl: 'http://127.0.0.1:' + ctx.port, agentId: 'antigravity',
    injectMood: true, moodInjectOnChangeOnly: true }
  const invoke = () => fetchMoodTextForTurn(cfg, 's1')
  let step = 0
  const newTurn = () => updateTurnSession(cfg, 's1', (row) => {
    row.moodInjectedThisTurn = false
    row.roundBaseStep = ++step
  })
  assert.deepEqual((await Promise.all([invoke(), invoke()])).sort(), ['', prefix + 'A'])
  await newTurn()
  ctx.set(agedA)
  assert.equal(await invoke(), '')
  await newTurn()
  ctx.set(b)
  assert.equal(await invoke(), prefix + 'B')
  await newTurn()
  ctx.set('')
  assert.equal(await invoke(), MOOD_CLEARED)
  await newTurn()
  assert.equal(await invoke(), '')
  ctx.set(b)
  await newTurn()
  assert.equal(await invoke(), prefix + 'B')
})
