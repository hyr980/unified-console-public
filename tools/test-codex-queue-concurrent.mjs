// 跨进程并发写同一个 thread —— 这才测得到 BEGIN IMMEDIATE / busy_timeout 有没有用。
//
// ⚠️ 为什么必须跨进程：`DatabaseSync` 是**同步 API**，同一个 node 进程里
//    `await queueMessage()` 逐条执行，根本并发不起来 —— 那测到的是"顺序写"。
//    （第一版就是这么假绿的：拆掉 BEGIN IMMEDIATE 它照样 9/9 全过。）
//    真正会撞 `(thread_id, queue_order)` 唯一索引的场景是：
//    **守护进程在写的同时，Codex 桌面端自己也在写**（它消费队列时会 DELETE 已读条目）。
//
// ⭐ 2026-11-19 这一套真撞出过一个 bug：不设 `PRAGMA busy_timeout` 时，
//    四个进程各写 12 条 ⇒ **29/48 条报 `database is locked`**（SQLite 默认值就是 0，
//    意思是"锁被占就立刻失败、不重试"）。加上 5 秒之后一条不少。
//
// ⚠️ 这里直接 import 真模块（不是抄一份 SQL 到子进程里）：
//    抄一份的话，改坏了真代码这套照样绿 —— 那种测试比没有更糟。
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const tmp = mkdtempSync(join(tmpdir(), 'codex-conc-'))
const queueDb = join(tmp, 'queue_1.sqlite')

// 照 Codex 的真实建表语句造一个最小库
{
  const db = new DatabaseSync(queueDb)
  db.exec(`
    CREATE TABLE queued_items (
      id TEXT PRIMARY KEY NOT NULL,
      thread_id TEXT NOT NULL,
      payload_json TEXT NOT NULL,
      queue_order INTEGER NOT NULL,
      created_at_ms INTEGER NOT NULL,
      updated_at_ms INTEGER NOT NULL
    );
    CREATE UNIQUE INDEX queued_items_thread_order_idx ON queued_items(thread_id, queue_order);
    CREATE TABLE queued_thread_revisions (revision INTEGER PRIMARY KEY AUTOINCREMENT, thread_id TEXT NOT NULL UNIQUE);
    CREATE TRIGGER queued_items_revision_after_insert AFTER INSERT ON queued_items BEGIN
      INSERT INTO queued_thread_revisions (thread_id) VALUES (NEW.thread_id)
      ON CONFLICT(thread_id) DO UPDATE SET revision = (SELECT COALESCE(MAX(revision),0)+1 FROM queued_thread_revisions);
    END;
  `)
  db.close()
}

// 子进程：**调真模块**，不是抄 SQL
const childScript = `
import { createRequire } from 'node:module'
const require = createRequire(import.meta.url)
const mod = await import(${JSON.stringify(new URL('../host/codex/lib/codex-queue.mjs', import.meta.url).href)})
const [dbPath, threadId, n] = [process.argv[2], process.argv[3], Number(process.argv[4])]
const cfg = { codexHome: null, queueDb: dbPath, codexExe: '' }
let ok = 0
const failed = []
for (let i = 0; i < n; i++) {
  const r = await mod.queueMessage(cfg, threadId, 'msg' + i, { mode: 'direct' })
  if (r.ok) ok++
  else failed.push(String(r.code || '') + ':' + String(r.error || '').slice(0, 50))
}
process.stdout.write(JSON.stringify({ ok, failed }) + '\\n')
`
const scriptPath = join(tmp, 'child.mjs')
writeFileSync(scriptPath, childScript, 'utf8')

function runChild() {
  return new Promise((res) => {
    const p = spawn(process.execPath, [scriptPath, queueDb, 'thread-c', '12'], { windowsHide: true })
    let s = ''
    let e = ''
    p.stdout.on('data', (b) => { s += b.toString('utf8') })
    p.stderr.on('data', (b) => { e += b.toString('utf8') })
    p.on('exit', () => {
      try { res(JSON.parse(s.trim().split('\n').pop())) } catch { res({ ok: 0, failed: ['parse: ' + (e || s).slice(0, 80)] }) }
    })
  })
}

const results = await Promise.all([runChild(), runChild(), runChild(), runChild()])
const totalOk = results.reduce((a, r) => a + r.ok, 0)
const allFailed = results.flatMap((r) => r.failed)

rec('⚡ 前置：四个进程真的并行跑了（否则下面两条会假绿）', results.length === 4, `进程数=${results.length}`)
rec('① 跨进程并发写：一条都没因锁/唯一约束失败',
  allFailed.length === 0, `失败 ${allFailed.length} 条${allFailed.length ? '：' + allFailed.slice(0, 2).join(' | ') : ''}`)
rec('② 48 条全写进去了', totalOk === 48, `实写 ${totalOk}/48`)

const db = new DatabaseSync(queueDb, { readOnly: true })
const orders = db.prepare('SELECT queue_order FROM queued_items WHERE thread_id=? ORDER BY queue_order').all('thread-c').map((r) => r.queue_order)
const expect = Array.from({ length: orders.length }, (_, i) => i)
db.close()
rec('⭐⭐ ③ queue_order 严格 0..N-1 无重复无空洞（事务真起了作用）',
  JSON.stringify(orders) === JSON.stringify(expect),
  `前 8 个=${JSON.stringify(orders.slice(0, 8))} 共 ${orders.length}`)

rmSync(tmp, { recursive: true, force: true })

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
