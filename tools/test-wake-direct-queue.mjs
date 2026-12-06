// 唤醒直写：办公室绕过守护进程，直接往 Codex 的队列库里写一行。
//
// ⚠️ 这一套压的是**那根断掉的线**（2026-11-19 用户：「不是直接走她的推送接口吗，
//    不是说不要中间有一个进程吗」）。
//
// 背景（实测）：Codex 桌面端不监听端口，唤醒原本是
//    办公室 → HTTP 19393（`wake-daemon.mjs`）→ 由它直写 `queue_1.sqlite`
// 守护一停整条就断：06:44 那两次推送全是 `fetch failed`，而守护那时确实不在
// （06:28 被判掉后没再起来）—— 消息在账本里、人却一直没被叫。
//
// 现在：办公室**自己写库**。判据不是"端口通不通"，而是"库能不能写"。
//
// 压的六件事：
//   ① 谁报了 `wakeQueueDb` 就走直写（不是硬编码 agentId === 'codex'）
//   ② 写进去的行格式对（`queued_items` 六列 + 载荷里有正文）
//   ③ `queue_order` 递增、不撞唯一索引（连写多条）
//   ④ 库格式变了（表没了）⇒ 如实报 `queue-schema-changed` 且**不可重试**
//   ⑤ 锁被占 ⇒ 报 `queue-busy` 且**可重试**（这两档处置完全不同）
//   ⑥ 库文件不存在 ⇒ 报 `no-queue-db`，调用方该退回 HTTP
//
// 跑法：node tools/test-wake-direct-queue.mjs（不需要服务在跑，全在临时目录里）

import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const require = createRequire(import.meta.url)
const { DatabaseSync } = require('node:sqlite')

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const tmp = mkdtempSync(join(tmpdir(), 'wakedirect-'))

// ─────────── 造一个"像 Codex 的"队列库（表结构照真库） ───────────
function makeQueueDb(file) {
  const db = new DatabaseSync(file)
  db.exec(`
    CREATE TABLE queued_items (
      id TEXT PRIMARY KEY,
      thread_id TEXT NOT NULL,
      payload_json TEXT NOT NULL,
      queue_order INTEGER NOT NULL,
      created_at_ms INTEGER NOT NULL,
      updated_at_ms INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items (thread_id, queue_order);
  `)
  db.close()
  return file
}

// ─────────── 把 bridge.js 里那两个函数抠出来单测 ───────────
//
// ⚠️ 为什么不 require 整个 bridge.js：它是 CommonJS 大模块，构造时会碰成员卡、账本、
//    定时器（`createBridge()` 一起 ticker）。这里要测的是**纯函数**那一小段。
//    ⇒ 用 `vm` 把源码里那两个函数体裁出来单独跑 —— 好处是测的就是产品代码本身，
//      不是抄一份（抄一份的话两边一漂移，测试就变成了"测我抄的对不对"）。
const src = (await import('node:fs')).readFileSync(join(REPO, 'backend', 'office', 'bridge.js'), 'utf8')

/**
 * 从源码里抠一个 `function name(...) { ... }` 的完整函数体（按花括号配平）。
 *
 * ⚠️ 不能简单找"第一个 `{`" —— 参数可能是**解构**（`{ eventId, msgId, seq }`），
 *    那样第一个 `{` 在参数里，切出来的就是半截函数（第一版就这么炸的：
 *    `SyntaxError: Unexpected end of input`）。所以要先跳过参数括号那一整段。
 */
function extractFn(name) {
  const start = src.indexOf(`function ${name}(`)
  if (start < 0) throw new Error(`源码里找不到 function ${name}`)
  // ① 先走到参数列表结束：按圆括号配平
  let i = src.indexOf('(', start)
  let pd = 0
  for (; i < src.length; i++) {
    if (src[i] === '(') pd++
    else if (src[i] === ')') { pd--; if (pd === 0) { i++; break } }
  }
  // ② 从参数列表之后找函数体的 `{`，再按花括号配平
  i = src.indexOf('{', i)
  let depth = 0
  for (; i < src.length; i++) {
    if (src[i] === '{') depth++
    else if (src[i] === '}') { depth--; if (depth === 0) return src.slice(start, i + 1) }
  }
  throw new Error(`${name} 的花括号没配平`)
}

const fnQueueDirect = extractFn('queueDirectToCodex')
const fnNudge = extractFn('buildCodexNudgeText')

// 造一个最小上下文：把这两个函数 + 它们依赖的 fs / path / crypto 注进去
const vm = await import('node:vm')
const ctx = vm.createContext({
  fs: (await import('node:fs')).default,
  path: (await import('node:path')).default,
  crypto: (await import('node:crypto')).default,
  require,
  console,
})
vm.runInContext(`${fnQueueDirect}\n${fnNudge}`, ctx)
const queueDirectToCodex = ctx.queueDirectToCodex
const buildCodexNudgeText = ctx.buildCodexNudgeText

try {
  // ─────────── ① 正常写一条 ───────────
  {
    const dbFile = makeQueueDb(join(tmp, 'q1.sqlite'))
    const THREAD = 'thread-aaa'
    const text = buildCodexNudgeText(THREAD, { eventId: 'fish:msg-1', msgId: 'msg-1', seq: 7 })
    const r = queueDirectToCodex(dbFile, THREAD, text)

    rec('①-a 写成功（ok，带回 queueId 与 order）',
      r.ok === true && !!r.queueId && r.queueOrder === 0,
      JSON.stringify({ ok: r.ok, order: r.queueOrder, mode: r.mode }))

    const db = new DatabaseSync(dbFile)
    const row = db.prepare('SELECT * FROM queued_items').get()
    const cols = Object.keys(row || {}).sort().join(',')
    rec('①-b 表里真有一行，六列齐（跟真库 schema 一致）',
      !!row && cols === 'created_at_ms,id,payload_json,queue_order,thread_id,updated_at_ms',
      cols)

    const payload = JSON.parse(row?.payload_json || '{}')
    const bodyText = payload?.UserInput?.content?.[0]?.text || ''
    rec('⭐⭐ ①-c 载荷里是 Codex 认的结构（UserInput.content[].text + client_id）',
      payload?.UserInput?.content?.[0]?.type === 'text' && !!payload?.UserInput?.client_id,
      JSON.stringify(Object.keys(payload || {})))
    rec('①-d 正文里带 eventId（codex 那边靠它核对"到没到"）',
      bodyText.includes('eventId=fish:msg-1'), bodyText.slice(0, 60))
    db.close()
  }

  // ─────────── ② 连写多条：order 递增、不撞唯一索引 ───────────
  {
    const dbFile = makeQueueDb(join(tmp, 'q2.sqlite'))
    const THREAD = 'thread-bbb'
    let allOk = true
    for (let i = 0; i < 12; i++) {
      const r = queueDirectToCodex(dbFile, THREAD, buildCodexNudgeText(THREAD, { eventId: `e${i}`, msgId: `m${i}`, seq: i }))
      if (!r.ok || r.queueOrder !== i) { allOk = false; break }
    }
    const db = new DatabaseSync(dbFile)
    const n = db.prepare('SELECT COUNT(*) c FROM queued_items').get().c
    const orders = db.prepare('SELECT queue_order FROM queued_items ORDER BY queue_order').all().map((x) => x.queue_order)
    db.close()
    rec('⭐⭐ ②-a 连写 12 条：order 严格 0..11、无空洞、无 UNIQUE 撞车',
      allOk && Number(n) === 12 && orders.join(',') === '0,1,2,3,4,5,6,7,8,9,10,11',
      `count=${n} orders=${orders.join(',')}`)
  }

  // ─────────── ③ 库格式变了（表没了）⇒ 不可重试 ───────────
  {
    const dbFile = join(tmp, 'q3.sqlite')
    const db0 = new DatabaseSync(dbFile)
    db0.exec('CREATE TABLE something_else (x INTEGER)')
    db0.close()
    const r = queueDirectToCodex(dbFile, 't', 'hello')
    rec('⭐⭐ ③-a 表结构变了 ⇒ queue-schema-changed，且**不可重试**',
      r.ok === false && r.code === 'queue-schema-changed' && r.retryable === false,
      `code=${r.code} retryable=${r.retryable}`)
  }

  // ─────────── ④ 库文件不存在 ⇒ no-queue-db（调用方该退回 HTTP） ───────────
  {
    const r = queueDirectToCodex(join(tmp, 'does-not-exist.sqlite'), 't', 'hello')
    rec('⭐ ④-a 库文件不存在 ⇒ no-queue-db（该退回 HTTP 那条路）',
      r.ok === false && r.code === 'no-queue-db', `code=${r.code}`)
    const r2 = queueDirectToCodex('', 't', 'hello')
    rec('④-b 连路径都没报 ⇒ 也是 no-queue-db，不许瞎猜路径',
      r2.ok === false && r2.code === 'no-queue-db', `code=${r2.code}`)
  }

  // ─────────── ⑤ 锁被占：**等得住**（这才是 busy_timeout 的作用） ───────────
  //
  // ⚠️ 这条我写错过两次，都记下来免得再犯：
  //
  //    第一次：让占锁方**一直不释放**，断言"报 queue-busy"。但去掉 busy_timeout
  //      之后它照样报 queue-busy（立刻失败 vs 等 5 秒后失败，错误码一样）
  //      ⇒ **区分不了正反，是假绿**。
  //
  //    第二次：改成"占锁 1.5 秒后释放"，用 `setTimeout` 在同一进程里放锁。
  //      结果等了 5476ms 还是失败 —— 因为 **`node:sqlite` 是同步 API**，
  //      写操作把事件循环堵住了，`setTimeout` 的回调**根本没机会跑**。
  //      ⇒ 持锁方必须是**另一个进程**（这也正是生产里的真实形态：Codex 桌面端是另一个进程）。
  //
  //    所以现在：spawn 一个子进程占锁，1.5 秒后自己退出（它一退，锁就放）。
  {
    const dbFile = makeQueueDb(join(tmp, 'q5.sqlite'))
    const { spawn } = await import('node:child_process')
    const holderSrc = `
      const { DatabaseSync } = require('node:sqlite')
      const db = new DatabaseSync(${JSON.stringify(dbFile)})
      db.exec('PRAGMA busy_timeout = 5000')
      db.exec('BEGIN IMMEDIATE')
      db.prepare("INSERT INTO queued_items VALUES ('x','other','{}',0,1,1)").run()
      setTimeout(() => { try { db.exec('COMMIT') } catch {} try { db.close() } catch {} process.exit(0) }, 1500)
    `
    const holder = spawn(process.execPath, ['-e', holderSrc], { stdio: 'ignore' })
    // 等它真的拿到锁（轮询：另一连接写不进去就说明锁被占）
    const t0 = Date.now()
    let lockedAt = 0
    for (let i = 0; i < 100; i++) {
      await new Promise((r) => setTimeout(r, 50))
      try {
        const probe = new DatabaseSync(dbFile)
        probe.exec('PRAGMA busy_timeout = 0')
        probe.exec('BEGIN IMMEDIATE')
        probe.exec('ROLLBACK')
        probe.close()
      } catch { lockedAt = Date.now(); break }   // 拿不到 ⇒ 对面确实占着
    }
    rec('⑤-0 前置：子进程确实占住了写锁', lockedAt > 0, lockedAt ? `+${lockedAt - t0}ms 起占住` : '没占住')

    if (lockedAt > 0) {
      const r = queueDirectToCodex(dbFile, 'thread-lock', 'hello')
      const waited = Date.now() - t0
      rec('⭐⭐ ⑤-a 锁被另一个进程占 1.5 秒后释放 ⇒ **等得住、写成功**（busy_timeout 真在起作用）',
        r.ok === true, `ok=${r.ok} code=${r.code || '-'} 等了 ${waited}ms`)
      rec('⭐ ⑤-b 而且确实等了（>1 秒），不是抢在锁前面硬写',
        waited >= 1000, `${waited}ms`)
    }
    try { holder.kill() } catch { /* ignore */ }
  }

  // ─────────── ⑤-c 锁一直被占 ⇒ 等满超时后报可重试的错 ───────────
  {
    const dbFile = makeQueueDb(join(tmp, 'q5b.sqlite'))
    const { spawn } = await import('node:child_process')
    const holderSrc = `
      const { DatabaseSync } = require('node:sqlite')
      const db = new DatabaseSync(${JSON.stringify(dbFile)})
      db.exec('BEGIN IMMEDIATE')
      db.prepare("INSERT INTO queued_items VALUES ('y','other','{}',0,1,1)").run()
      setTimeout(() => {}, 60000)   // 一直占着，等父进程 kill
    `
    const holder = spawn(process.execPath, ['-e', holderSrc], { stdio: 'ignore' })
    for (let i = 0; i < 100; i++) {
      await new Promise((r) => setTimeout(r, 50))
      try {
        const probe = new DatabaseSync(dbFile)
        probe.exec('PRAGMA busy_timeout = 0')
        probe.exec('BEGIN IMMEDIATE')
        probe.exec('ROLLBACK')
        probe.close()
      } catch { break }
    }
    const r = queueDirectToCodex(dbFile, 'thread-lock2', 'hello')
    try { holder.kill() } catch { /* ignore */ }
    rec('⭐⭐ ⑤-c 锁一直被占 ⇒ queue-busy，且**可重试**（跟"格式坏了"那档分开）',
      r.ok === false && (r.code === 'queue-busy' || r.code === 'queue-write-failed') && r.retryable === true,
      `code=${r.code} retryable=${r.retryable}`)
  }

  // ─────────── ⑥ 唤起话术跟 codex 那边一字不差 ───────────
  //
  // ⚠️ 这一段是把"抄一份"的风险钉住：办公室这份一旦跟 codex 的 `buildNudgeMessage`
  //    漂移，codex 那边就认不出 eventId ⇒ "到没到"永远核实不了，而症状是
  //    "消息排进去了但一直显示未确认"，极难查。
  {
    const codexSrc = (await import('node:fs')).readFileSync(join(REPO, 'host', 'codex', 'lib', 'codex-queue.mjs'), 'utf8')
    const m = codexSrc.match(/export function buildNudgeMessage\([\s\S]*?\n\}/)
    rec('⑥-a 能找到 codex 那边的正本函数（找不到就说明它改名了，这里该跟着改）', !!m, m ? '' : '没找到 buildNudgeMessage')

    if (m) {
      // 抠出它返回的**固定文案**（那两个句子），跟这边拼出来的比对。
      // ⚠️ 只比"固定句子"，不比变量模板（`eventId=${...}` 这种两边写法可以不同，
      //    只要拼出来的值对就行 —— ⑥-c 单独验那个）。
      // ⚠️ 也要跳过 `'-'` 这种占位字面量：它是 `eventId || '-'` 里的兜底，不是文案。
      const lines = [...m[0].matchAll(/'([^']*)'/g)]
        .map((x) => x[1])
        .filter((s) => s && s !== '-' && s !== ' ')
      const mine = buildCodexNudgeText('TID', { eventId: 'EID', msgId: 'MID', seq: 5 })
      const missing = lines.filter((l) => !mine.includes(l))
      rec('⭐⭐ ⑥-b 固定文案与 codex 正本一致（漂移会让它认不出 eventId）',
        lines.length > 0 && missing.length === 0,
        missing.length ? `缺：${JSON.stringify(missing)}` : `比了 ${lines.length} 句，一致`)
      rec('⑥-c 四个变量都拼进去了',
        /eventId=EID/.test(mine) && /msgId=MID/.test(mine) && /seq=5/.test(mine) && /threadId=TID/.test(mine),
        mine.slice(0, 90))
    }
  }
} finally {
  try { rmSync(tmp, { recursive: true, force: true }) } catch { /* 临时目录 */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
