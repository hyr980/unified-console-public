import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { startWakeServer } from './lib/wake-endpoint.mjs'

const root = mkdtempSync(join(tmpdir(), 'uc-office-v2-codex-cli-'))
const token = 'synthetic-internal-token'
const cliLogFile = join(root, 'cli-calls.jsonl')
const fakeCliScript = join(root, 'fake-codex-cli.mjs')
writeFileSync(
  fakeCliScript,
  `import { appendFileSync } from 'node:fs'
const args = process.argv.slice(2)
if (args[0] !== 'queue') {
  console.error('unexpected subcommand: ' + args[0])
  process.exit(2)
}
const threadIdx = args.indexOf('--thread')
const msgIdx = args.indexOf('--message')
const thread = threadIdx >= 0 ? args[threadIdx + 1] : ''
const message = msgIdx >= 0 ? args[msgIdx + 1] : ''
if (thread === 'thread-fail') {
  console.error('simulated codex queue failure')
  process.exit(1)
}
const queueId = 'q-' + Date.now() + '-' + Math.random().toString(16).slice(2, 8)
appendFileSync(${JSON.stringify(cliLogFile)}, JSON.stringify({
  thread,
  message,
  queueId,
  hasCodexCliPathEnv: Boolean(process.env.CODEX_CLI_PATH),
  codexHome: process.env.CODEX_HOME || '',
}) + '\\n')
process.stdout.write('Queued message ' + queueId + ' for thread ' + thread + '.\\n')
`,
)

const cfg = {
  agentId: 'codex',
  stateDir: root,
  dataRoot: root,
  codexHome: root,
  codexExe: process.execPath,
  codexCliPrefixArgs: [fakeCliScript],
  callbackPort: 0,
}

mkdirSync(join(root, 'control'))
writeFileSync(join(root, 'control', 'internal.token'), token)
const history = new DatabaseSync(join(root, 'thread_history_1.sqlite'))
history.exec('CREATE TABLE thread_items (thread_id TEXT, turn_id TEXT, item_id TEXT, item_json TEXT, item_type TEXT)')
const addHistory = (thread, turn, id, text) => history
  .prepare('INSERT INTO thread_items VALUES (?,?,?,?,?)')
  .run(thread, turn, id, JSON.stringify({ type: 'userMessage', content: [{ type: 'text', text }] }), 'userMessage')

const readCliCalls = () => {
  try {
    return readFileSync(cliLogFile, 'utf8')
      .trim()
      .split(/\r?\n/)
      .filter(Boolean)
      .map(line => JSON.parse(line))
  } catch {
    return []
  }
}

const prevCliPath = process.env.CODEX_CLI_PATH
process.env.CODEX_CLI_PATH = 'C:\\fake\\uc-codex-proxy-launcher.exe'

let host
try {
  host = await startWakeServer(cfg)
  const post = async (overrides = {}, headers = { 'x-console-internal': token }) => {
    const res = await fetch('http://' + host.hostPort + '/console/wake', {
      method: 'POST',
      headers: { 'content-type': 'application/json', ...headers },
      body: JSON.stringify({
        purpose: 'office',
        agentId: 'codex',
        roomId: 'room_a',
        msgId: 'msg_a',
        sessionId: 'thread-a',
        deliveryId: 'delivery-a',
        ...overrides,
      }),
    })
    return { http: res.status, ...(await res.json()) }
  }

  // Auth & input validation
  assert.equal((await post({}, {})).http, 403)
  assert.equal((await post({ agentId: 'another' })).http, 403)
  assert.equal((await post({ roomId: '' })).http, 400)
  assert.equal((await post({ sessionId: 'bad/thread' })).http, 400)

  // Concurrent dedupe + per-thread CLI queueing (no proxy needed, CODEX_CLI_PATH stripped)
  const replies = await Promise.all([
    post(),
    post(),
    post({ sessionId: 'thread-b', deliveryId: 'delivery-b' }),
  ])
  assert(replies.every(reply => reply.deliveryStatus === 'queued' && !reply.delivered && reply.deliveryMode === 'cli-queue'))
  assert.equal(replies[0].queueId, replies[1].queueId)
  assert.equal((await post({ sessionId: 'thread-b' })).http, 409)

  let calls = readCliCalls()
  assert.equal(calls.length, 2)
  assert.deepEqual(calls.map(c => c.thread).sort(), ['thread-a', 'thread-b'])
  assert(calls.every(c => c.hasCodexCliPathEnv === false), 'child CLI must not inherit CODEX_CLI_PATH proxy')

  // Exact marker & thread match upgrades queued -> delivered
  const callA = calls.find(c => c.thread === 'thread-a')
  const callB = calls.find(c => c.thread === 'thread-b')
  addHistory('thread-b', 'turn-b', 'wrong-thread', callA.message)
  addHistory('thread-a', 'turn-a', 'wrong-marker', callA.message.replace('delivery-a]', 'delivery-ab]'))
  assert.equal((await post()).deliveryStatus, 'queued')
  addHistory('thread-a', 'turn-a', 'correct', callA.message)
  const confirmedA = await post()
  assert.equal(confirmedA.deliveryStatus, 'delivered')
  assert.equal(confirmedA.itemId, 'correct')

  // wakeMode=steer / urgent routes through official codex queue CLI (no proxy failure)
  const urgent = await post({ wakeMode: 'steer', deliveryId: 'urgent-cli' })
  assert.equal(urgent.deliveryStatus, 'queued')
  assert.equal(urgent.deliveryMode, 'cli-queue')

  // Mute skips without calling CLI; CLI non-zero exit returns failed
  assert.equal((await post({ wakeMode: 'mute', deliveryId: 'mute-1' })).deliveryStatus, 'skipped')
  assert.equal((await post({ sessionId: 'thread-fail', deliveryId: 'fail-1' })).deliveryStatus, 'failed')
  calls = readCliCalls()
  assert.equal(calls.length, 3, 'mute and failed thread must not record extra successful CLI queues')

  // Restart preserves persistent dedupe and never re-invokes CLI
  await host.close()
  host = await startWakeServer(cfg)
  assert.equal((await post()).deliveryStatus, 'delivered')
  assert.equal(readCliCalls().length, 3)

  // Read-only GET /console/wake/receipt upgrades delivery-b from queued -> delivered via history DB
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

  addHistory('thread-b', 'turn-b2', 'item-b2', callB.message)
  const bDelivered = await getReceipt('delivery-b')
  assert.equal(bDelivered.http, 200)
  assert.equal(bDelivered.found, true)
  assert.equal(bDelivered.deliveryStatus, 'delivered')
  assert.equal(bDelivered.itemId, 'item-b2')
  assert.equal(bDelivered.turnId, 'turn-b2')
  assert.equal(readCliCalls().length, 3)

  console.log('Codex Office v2 (official CLI): auth, dedupe, CODEX_CLI_PATH strip, history receipt & mute/fail passed')
} finally {
  if (prevCliPath === undefined) delete process.env.CODEX_CLI_PATH
  else process.env.CODEX_CLI_PATH = prevCliPath
  if (host) await host.close()
  history.close()
  rmSync(root, { recursive: true, force: true })
}
