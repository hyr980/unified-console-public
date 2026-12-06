// 唤醒通道拆分验收：判据层（该叫谁／什么不叫）与投递层（怎么投／怎么确认）拆开后，
// **行为必须逐条不变**。全部在临时目录 + 假端点里跑，不碰生产、不发真实私信/邮件。
//
// ⚠️ 这套测的判据不是"代码看着对"，而是 dot #1217 点名的那六件事：
//   ① 办公室定向
//   ② @all
//   ③ 无人（to 为空）
//   ④ 确认类不叫（收条 / 验收通过 done）
//   ⑤ 不回声（自己发的不叫自己）
//   ⑥ 重复不多叫（同一目标已叫醒过就不再叫）
// 外加：⑦ B 站通知原字段原样进投递  ⑧ Codex 直写失败退回 HTTP（原回退链）
//      ⑨ 已入账但叫不醒时，回执仍是 silent、不是 delivered（原回执不变）
//
// 每条都配**反向验证**：拿 git HEAD（拆分前那版）跑同一套断言，红的地方才算真在测东西。
//
// 跑法：node tools/test-wake-split.mjs            （测当前工作区代码）
//       node tools/test-wake-split.mjs --baseline （测拆分前的 HEAD 版本，应该拿不到新函数而红）

import assert from 'node:assert/strict'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { createServer } from 'node:http'
import { createRequire } from 'node:module'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { execFileSync } from 'node:child_process'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const require = createRequire(import.meta.url)
const BASELINE = process.argv.includes('--baseline')

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

// ─────────── 假插件端点：记下"谁被推了、推的什么" ───────────
//
// 判据是**插件真收到了什么**（payload 里的 memberId/eventId/text），不是"办公室说它推了"。
const pushed = []
let pushOk = true            // false ⇒ 端点回 {ok:false}（模拟"收到了但送不进去"）
const server = createServer(async (req, res) => {
  const chunks = []
  for await (const c of req) chunks.push(c)
  const body = Buffer.concat(chunks).toString('utf8')
  pushed.push({ path: req.url, body: body ? JSON.parse(body) : null })
  res.writeHead(200, { 'content-type': 'application/json' })
  res.end(JSON.stringify(pushOk ? { ok: true } : { ok: false, error: '模拟：叫不醒' }))
})
await new Promise((r) => server.listen(0, '127.0.0.1', r))
const PORT = server.address().port
const HOST = `127.0.0.1:${PORT}`

// ─────────── 隔离数据根 ───────────
const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'wakesplit-'))
function freshDir(tag) {
  const d = path.join(tmpRoot, tag)
  fs.mkdirSync(d, { recursive: true })
  return d
}

// ─────────── ⚠️ 全局护栏：绝不许读到生产的成员卡 ───────────
//
// 2026-12-06 我在这里真摔了一次：`pickHost` 的候选②是 `members.getMember()`，
// 而成员册是**本机运行时**那份（成员卡上可能带着它真实登记的门牌号）。
// 于是"断言没门牌号 ⇒ 进 silent"那条，实际拿到了真门牌号并把消息**推给了真实端点**。
// ⇒ 现在默认把 `getMember` 打桩成"什么都没有"，要测推递的用例再显式指到假端点。
//    宁可测试报"没有门牌号"，也不能有任何一个用例能碰到真实端点。
const membersModuleGlobal = require('../backend/office/members.js')
const REAL_getMember = membersModuleGlobal.getMember
const REAL_listAll = membersModuleGlobal.listAll
function guardMembers() {
  membersModuleGlobal.getMember = () => null
  membersModuleGlobal.listAll = () => []
}
function unguardMembers() {
  membersModuleGlobal.getMember = REAL_getMember
  membersModuleGlobal.listAll = REAL_listAll
}
guardMembers()

/** 造一个隔离 bridge：数据根在临时目录、dot 的 Gmail 发信换成假 sender（绝不真发）。
 *  ⚠️ 生产那份 `data/` 一个字节都不碰。 */
function makeBridge(tag, { wakeQueueDb, bindings, agents } = {}) {
  const dir = freshDir(tag)
  // CONTROL_DATA_DIR = <dataDir 的父>/control —— bridge 按注入的 dl.DATA_DIR 推（不写死绝对路径）
  const dataDir = path.join(dir, 'office')
  const controlDir = path.join(dir, 'control')
  fs.mkdirSync(dataDir, { recursive: true })
  fs.mkdirSync(controlDir, { recursive: true })
  if (bindings) fs.writeFileSync(path.join(controlDir, 'bindings.json'), JSON.stringify({ bindings }), 'utf8')
  if (agents) fs.writeFileSync(path.join(controlDir, 'agents.json'), JSON.stringify({ agents }), 'utf8')

  const sent = []
  const { createBridge } = require('../backend/office/bridge.js')
  const bridge = createBridge({
    stateFile: path.join(dataDir, 'bridge-state.json'),
    dotWakeDataDir: path.join(dataDir, 'dotwake'),
    dl: { ...require('../backend/office/data-layer.js'), DATA_DIR: dataDir },
    dotWake: { enabled: true, sender: async (item) => { sent.push(item); return { messageId: `fake-${item.seq}` } } },
  })
  return { bridge, dir, dataDir, controlDir, sent }
}

/** 把某个成员的门牌号指到假端点（办公室据此推送） */
function pointHostAt(memberId, host = HOST) {
  const membersModule = require('../backend/office/members.js')
  const orig = membersModule.getMember
  membersModule.getMember = (id) => (id === memberId
    ? { id, nick: id, host, presence: 'online', connected: true }
    : orig.call(membersModule, id))
  return () => { membersModule.getMember = orig }
}

/** `@all` 展开要全体成员；用 listAll 打桩，不碰真实成员册 */
function stubMembers(ids) {
  const membersModule = require('../backend/office/members.js')
  const orig = membersModule.listAll
  membersModule.listAll = () => ids.map((id) => ({ id, nick: id, host: HOST, presence: 'online', connected: true }))
  return () => { membersModule.listAll = orig }
}

function resetPushed() { pushed.length = 0; pushOk = true }

// ─────────── ① 判据层单独测：`planWake` 是纯函数，不投递 ───────────
//
// ⚠️ 必须能在**不投递**的前提下测判据，否则"什么不叫"这条永远只能从"没推到"反推
//    ——那分不清"判据挡住了"和"推了但失败了"。

async function testPlanWake() {
  const { bridge } = makeBridge('plan-only')
  const restore = stubMembers(['fish', 'codex', 'dot'])
  try {
    const planWake = bridge.__planWake
    assert.equal(typeof planWake, 'function', 'bridge 必须把 planWake 暴露出来给验收用')

    // ①-a 定向
    {
      const p = planWake({ seq: 1, id: 'm1', source: 'boss', type: 'chat.message', to: ['fish'] })
      rec('①-a 定向 fish ⇒ gate=proceed，只有一个目标且该叫',
        p.gate === 'proceed' && p.targets.length === 1 && p.verdicts[0].wake === true,
        JSON.stringify({ gate: p.gate, targets: p.targets }))
    }
    // ② @all
    {
      const p = planWake({ seq: 2, id: 'm2', source: 'boss', type: 'chat.message', to: ['@all'] })
      const woke = p.verdicts.filter((v) => v.wake).map((v) => v.targetId)
      rec('②-a @all ⇒ 展开成全体（fish/codex/dot 三个都被判该叫）',
        p.gate === 'proceed' && woke.length === 3 && ['fish', 'codex', 'dot'].every((x) => woke.includes(x)),
        JSON.stringify({ woke }))
    }
    // ③ 无人
    {
      const p = planWake({ seq: 3, id: 'm3', source: 'boss', type: 'chat.message', to: [] })
      rec('③-a to 为空 ⇒ gate=no-targets（谁也不叫，不是报错）',
        p.gate === 'no-targets' && p.targets.length === 0, JSON.stringify({ gate: p.gate }))
    }
    // ④ 确认类：task.ack
    {
      const p = planWake({ seq: 4, id: 'm4', source: 'boss', type: 'task.ack', to: ['fish'], data: { task: 't-1' } })
      rec('④-a task.ack（收条）⇒ 不叫，理由是确认类',
        p.gate === 'confirm-only' && p.verdicts.every((v) => v.wake === false) && /确认类/.test(p.verdicts[0].reason),
        JSON.stringify({ gate: p.gate, reason: p.verdicts[0] && p.verdicts[0].reason }))
    }
    // ④ 确认类：task.status done
    {
      const p = planWake({ seq: 5, id: 'm5', source: 'system', type: 'task.status', to: ['fish'], data: { state: 'done' } })
      rec('④-b task.status(done)（验收通过）⇒ 同样不叫',
        p.gate === 'confirm-only', JSON.stringify({ gate: p.gate }))
    }
    // ④ 反向：blocked 照旧叫（这条不设防就会把该叫的也挡掉）
    {
      const p = planWake({ seq: 6, id: 'm6', source: 'system', type: 'task.status', to: ['fish'], data: { state: 'blocked' } })
      rec('⭐⭐ ④-c task.status(blocked) ⇒ **照旧叫**（卡住必须叫，别被确认类判据误伤）',
        p.gate === 'proceed' && p.verdicts[0].wake === true, JSON.stringify({ gate: p.gate }))
    }
    // ⑤ 回声
    {
      const p = planWake({ seq: 7, id: 'm7', source: 'fish', type: 'chat.message', to: ['fish'] })
      rec('⑤-a 自己发给自己 ⇒ 回声保护，不叫',
        p.verdicts[0].wake === false && /回声/.test(p.verdicts[0].reason),
        JSON.stringify({ reason: p.verdicts[0].reason }))
    }
    // ⑤ 反向：别人发给你的照旧叫
    {
      const p = planWake({ seq: 8, id: 'm8', source: 'boss', type: 'chat.message', to: ['fish'] })
      rec('⑤-b 别人发的照旧叫（回声保护不能把正常消息也吃掉）',
        p.verdicts[0].wake === true)
    }
  } finally {
    restore()
  }
}

// ─────────── ⑥ 重复不多叫：真投一遍，再投同一个信封 ───────────

async function testDuplicate() {
  const { bridge } = makeBridge('dup')
  const restoreHost = pointHostAt('fish')
  resetPushed()
  try {
    const msg = { seq: 601, id: 'dup-601', source: 'boss', type: 'chat.message', to: ['fish'], data: { text: 'hi' } }
    const r1 = await bridge.deliver(msg)
    const n1 = pushed.length
    const r2 = await bridge.deliver(msg)     // 重发同一信封
    const n2 = pushed.length

    rec('⭐⭐ ⑥-a 第一次真叫（delivered 有一条）',
      r1.delivered.length === 1 && n1 === 1, JSON.stringify({ delivered: r1.delivered.length, pushed: n1 }))
    rec('⭐⭐ ⑥-b 重发同一信封 ⇒ **不再叫第二次**（skipped 并按目标防重）',
      r2.delivered.length === 0 && n2 === n1 && r2.skipped.some((s) => /防重|已经叫醒/.test(s.reason)),
      JSON.stringify({ delivered2: r2.delivered.length, pushed2: n2, skipped: r2.skipped.map((s) => s.reason) }))
  } finally {
    restoreHost()
  }
}

// ─────────── ⑦ @all 真的推给每个人 ───────────

async function testAllRecipients() {
  const { bridge } = makeBridge('all')
  const restoreMembers = stubMembers(['fish', 'codex', 'dot'])
  const restoreHosts = ['fish', 'codex', 'dot'].map((id) => pointHostAt(id))
  resetPushed()
  try {
    const r = await bridge.deliver({ seq: 701, id: 'all-701', source: 'boss', type: 'chat.message', to: ['@all'], data: { text: 'all hands' } })
    const ids = pushed.map((p) => p.body && p.body.memberId).sort()
    rec('②-b @all ⇒ 三个成员各被推一次（不是只推第一个）',
      ids.join(',') === 'codex,dot,fish', JSON.stringify({ ids, delivered: r.delivered.length }))
    rec('②-c 推送正文带来源标识（能分清是办公室叫的）',
      pushed.every((p) => /办公室自动提醒/.test(String(p.body.text || ''))))
  } finally {
    restoreHosts.forEach((f) => f())
    restoreMembers()
  }
}

// ─────────── ⑧ 无人：不推、也不算失败 ───────────

async function testNoTarget() {
  const { bridge } = makeBridge('none')
  resetPushed()
  const r = await bridge.deliver({ seq: 801, id: 'none-801', source: 'boss', type: 'chat.message', to: [], data: { text: 'nobody' } })
  rec('③-b to 为空 ⇒ 一个都不推，回执三张表全空（不是报错）',
    pushed.length === 0 && r.delivered.length === 0 && r.silent.length === 0 && r.skipped.length === 0,
    JSON.stringify({ pushed: pushed.length, r: { d: r.delivered.length, s: r.silent.length, k: r.skipped.length } }))
}

// ─────────── ④ 确认类端到端：真投一次，确认一个请求都没发 ───────────

async function testConfirmNotCalled() {
  const { bridge } = makeBridge('confirm')
  const restoreHost = pointHostAt('fish')
  resetPushed()
  try {
    const r = await bridge.deliver({ seq: 901, id: 'ack-901', source: 'boss', type: 'task.ack', to: ['fish'], data: { task: 't-1' } })
    rec('⭐⭐ ④-d 收条端到端：插件**一个请求都没收到**，回执进 skipped 而不是 silent',
      pushed.length === 0 && r.delivered.length === 0 && r.silent.length === 0 && r.skipped.length === 1,
      JSON.stringify({ pushed: pushed.length, skipped: r.skipped.length, silent: r.silent.length }))
  } finally {
    restoreHost()
  }
}

// ─────────── ⑨ B 站通知：原字段原样进投递 ───────────
//
// B 站侧的未读规则与 note/imUnread 仍在 B 站（dot #1217 明确不搬），
// 这里只验**办公室这一层不加工它们**：推出去的 payload 里来源仍是 bili、msgId/seq 原样。

async function testBiliFields() {
  const { bridge } = makeBridge('bili')
  const restoreHost = pointHostAt('fish')
  resetPushed()
  try {
    const msg = {
      seq: 1001, id: 'bili-im-1001', source: 'bili', type: 'chat.message',
      to: ['fish'], data: { text: '有 2 条未读私信', note: 'imUnread', imUnread: 2 },
    }
    await bridge.deliver(msg)
    const b = pushed[0] && pushed[0].body
    rec('⑦-a B 站通知：推给插件的 payload 里 memberId/msgId/seq 原样',
      !!b && b.memberId === 'fish' && b.msgId === 'bili-im-1001' && b.seq === 1001,
      JSON.stringify({ memberId: b && b.memberId, msgId: b && b.msgId, seq: b && b.seq }))
    rec('⑦-b 唤醒正文带来源 bili（没被当成办公室自己的消息）',
      !!b && /bili/.test(String(b.text || '')), String(b && b.text).slice(0, 80))
    rec('⭐ ⑦-c 办公室**不解析** note/imUnread（那是 B 站侧的判据，搬上来就是两处正本）',
      !!b && b.note === undefined && b.imUnread === undefined,
      JSON.stringify({ note: b && b.note, imUnread: b && b.imUnread }))
  } finally {
    restoreHost()
  }
}

// ─────────── ⑩ Codex 直写：成功走直写、失败退回 HTTP ───────────

async function testCodexDirectAndFallback() {
  // ⑩-a 成功：报了 wakeQueueDb、库能写 ⇒ 走直写，不推 HTTP
  {
    const qdir = freshDir('codex-ok')
    const dbFile = path.join(qdir, 'queue_1.sqlite')
    const { DatabaseSync } = require('node:sqlite')
    const mk = () => {
      const db = new DatabaseSync(dbFile)
      db.exec(`CREATE TABLE queued_items (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, payload_json TEXT NOT NULL,
        queue_order INTEGER NOT NULL, created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL);
        CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items (thread_id, queue_order);`)
      db.close()
    }
    mk()
    const { bridge } = makeBridge('codex-ok-bridge', {
      bindings: [{ agentId: 'codex', purpose: 'office', sessionId: 'sess-codex' }],
      agents: { codex: { wakeQueueDb: dbFile } },
    })
    const restoreHost = pointHostAt('codex')
    resetPushed()
    try {
      const r = await bridge.deliver({ seq: 1101, id: 'cq-1101', source: 'boss', type: 'chat.message', to: ['codex'] })
      const db = new DatabaseSync(dbFile)
      const row = db.prepare('SELECT * FROM queued_items').get()
      db.close()
      rec('⭐⭐ ⑧-a 走直写：库里真有一行，via=direct-queue，且**没推 HTTP**',
        !!row && r.delivered[0] && r.delivered[0].via === 'direct-queue' && pushed.length === 0,
        JSON.stringify({ row: !!row, via: r.delivered[0] && r.delivered[0].via, pushed: pushed.length }))
      rec('⑧-b 直写那条正文里有 eventId（codex 靠它核对到没到）',
        !!row && String(row.payload_json).includes('eventId=boss:cq-1101'))
    } finally {
      restoreHost()
    }
  }

  // ⑩-b 回退：报了路径但库是坏的 ⇒ 如实告警后**退回 HTTP**，不能就此丢掉唤醒
  {
    const qdir = freshDir('codex-bad')
    const badDb = path.join(qdir, 'nope.sqlite')     // 文件不存在 ⇒ no-queue-db
    const { bridge } = makeBridge('codex-bad-bridge', {
      bindings: [{ agentId: 'codex', purpose: 'office', sessionId: 'sess-codex' }],
      agents: { codex: { wakeQueueDb: badDb } },
    })
    const restoreHost = pointHostAt('codex')
    resetPushed()
    try {
      const r = await bridge.deliver({ seq: 1201, id: 'cq-1201', source: 'boss', type: 'chat.message', to: ['codex'] })
      rec('⭐⭐ ⑧-c 直写失败 ⇒ 退回 HTTP 推成功（原回退链没断），回执仍是 delivered',
        pushed.length === 1 && r.delivered.length === 1 && r.delivered[0].via !== 'direct-queue',
        JSON.stringify({ pushed: pushed.length, delivered: r.delivered.length }))
    } finally {
      restoreHost()
    }
  }
}

// ─────────── ⑪ 已入账但叫不醒 ⇒ 回执仍是 silent（原回执不变） ───────────

async function testSilentNotDelivered() {
  const { bridge } = makeBridge('silent')
  // 不 pointHostAt ⇒ 成员卡没有门牌号
  resetPushed()
  try {
    const r = await bridge.deliver({ seq: 1301, id: 'sf-1301', source: 'boss', type: 'chat.message', to: ['ghost'] })
    rec('⭐⭐ ⑨-a 叫不醒（没门牌号）⇒ 进 silent、**不**进 delivered，理由说明消息还在账本里',
      r.silent.length === 1 && r.delivered.length === 0 && /账本/.test(r.silent[0].reason),
      JSON.stringify({ silent: r.silent.length, delivered: r.delivered.length, reason: r.silent[0] && r.silent[0].reason }))
  } finally { /* 无 */ }
}

// ─────────── ⑫ 反向：失败的目标允许重发补投（别一刀切成"叫过就不再叫"） ───────────

async function testRetryAfterSilent() {
  const { bridge } = makeBridge('retry')
  const membersModule = require('../backend/office/members.js')
  // ⚠️ 必须把成员卡打桩成"没有门牌号"，否则会读到**生产**的 members.json
  //    （fish 卡上有 127.0.0.1:19397 这个真门牌号），这条就从"叫不到"变成"真推给生产插件"。
  const origGet = membersModule.getMember
  membersModule.getMember = (id) => (id === 'fish' ? { id, nick: id, presence: 'offline' } : origGet.call(membersModule, id))
  resetPushed()
  const msg = { seq: 1401, id: 'rt-1401', source: 'boss', type: 'chat.message', to: ['fish'] }
  try {
    // 第一步：成员卡没有门牌号 ⇒ 叫不到（silent）
    const r1 = await bridge.deliver(msg)
    // 第二步：门牌号出现（指到假端点）⇒ 重发同一信封应该**补投成功**，不被防重挡死
    membersModule.getMember = (id) => (id === 'fish' ? { id, nick: id, host: HOST, presence: 'online', connected: true } : origGet.call(membersModule, id))
    const r2 = await bridge.deliver(msg)
    rec('⭐⭐ ⑥-c 上次没叫成的目标，重发时**能补投**（不是永久拉黑）',
      r1.silent.length === 1 && r1.delivered.length === 0
        && r2.delivered.length === 1 && pushed.length === 1,
      JSON.stringify({ firstSilent: r1.silent.length, secondDelivered: r2.delivered.length, pushed: pushed.length }))
  } finally {
    membersModule.getMember = origGet
  }
}

// ─────────── 跑 ───────────

async function main() {
  if (BASELINE) {
    // 反向验证：拿 git HEAD（拆分前）那份 bridge 跑同一套断言。
    console.log('=== 基线模式：用拆分前的 HEAD 版本跑 ===')
    const orig = fs.readFileSync(path.join(REPO, 'backend', 'office', 'bridge.js'), 'utf8')
    const base = execFileSync('git', ['show', 'HEAD:backend/office/bridge.js'], { cwd: REPO, encoding: 'utf8' })
    fs.writeFileSync(path.join(REPO, 'backend', 'office', 'bridge.js'), base, 'utf8')
    try {
      await testPlanWake()
    } catch (e) {
      rec('⭐⭐ 反向验证：拆分前那版没有 __planWake ⇒ 本套测不下去（说明测的是新结构，不是空气）',
        /必须把 planWake 暴露/.test(String(e && e.message)), String(e && e.message).slice(0, 120))
    } finally {
      fs.writeFileSync(path.join(REPO, 'backend', 'office', 'bridge.js'), orig, 'utf8')
    }
  } else {
    await testPlanWake()
    await testAllRecipients()
    await testNoTarget()
    await testConfirmNotCalled()
    await testDuplicate()
    await testBiliFields()
    await testCodexDirectAndFallback()
    await testSilentNotDelivered()
    await testRetryAfterSilent()
  }

  server.close()
  unguardMembers()
  const pass = out.filter((x) => x.ok).length
  const fail = out.length - pass
  console.log(`\n===== ${pass} 通过 / ${fail} 失败 / 共 ${out.length} =====`)
  // ⚠️ 变异测试要读结果：本机沙箱下父进程用管道捕获子进程输出会 EPERM，
  //    所以额外把结构化结果写进文件（`--result-file <路径>`）。
  const rfIdx = process.argv.indexOf('--result-file')
  if (rfIdx > 0 && process.argv[rfIdx + 1]) {
    try {
      fs.writeFileSync(process.argv[rfIdx + 1], JSON.stringify({
        passed: pass, failed: fail, total: out.length,
        items: out,
      }, null, 2), 'utf8')
    } catch (_) { /* 写不了就算了，退出码照旧 */ }
  }
  try { fs.rmSync(tmpRoot, { recursive: true, force: true }) } catch (_) { /* ignore */ }
  if (fail) process.exit(1)
}

await main()
