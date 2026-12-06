// 做梦待办表：判了没人动手的条目别再抽它（2026-11-19 另一个会话的改动，本套补齐验收）
//
// ⚠️ 为什么要有这一套：这批改动（`dream-todo.mjs` + `dream.mjs` / `tasks.mjs` 里的挂接）
//    落地时**一条验收都没有** —— tools 里搜 `dream_pending` / `pendingIds` 是零命中。
//    而它动的是「做梦抽谁」这条链，错了的表现是**静默**的：要么永远重复判同一批，
//    要么把一个本该复核的条目永久排除在候选外。两种都不会报错。
//
// ⚠️ 判据落在**抽样结果**上，不是"表里有行"：
//    ① 判了 deferred 的条目 ⇒ 下一批候选里**不该再出现**
//    ② 但它**没被删、没被改**（正文/版本/状态一个字不动）—— 待办不是处罚
//    ③ 人一动手（版本 +1）⇒ 它**回到池子里**（否则就变成永久黑名单）
//    ④ 待办把池子吃空时**退回不过滤**（宁可重复判，也不能建出 0 候选的空任务）
//
// ⚠️ 反向验证过：
//   · 把 `pendingIds` 的过滤拆掉 ⇒ ① 红
//   · 把 `sweepPending` 里"版本变了就清"那条拆掉 ⇒ ③ 红
//   · 把"过滤后为空就退回"拆掉 ⇒ ④ 红（createTask 抛错）
//
// 跑法：node tools/test-dream-pending.mjs（**不需要**开发实例，自己造库）

import { mkdtempSync, rmSync } from 'node:fs'
import { join, dirname, resolve } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const todos = await import(`file://${join(REPO, 'backend/memory/service/lib/protocol/dream-todo.mjs')}`)
const tasks = await import(`file://${join(REPO, 'backend/memory/service/lib/protocol/tasks.mjs')}`)
const nightly = await import(`file://${join(REPO, 'backend/memory/service/lib/nightly.mjs')}`)

const dir = mkdtempSync(join(tmpdir(), 'dream-pending-'))
const DB = join(dir, 'fix.db')
const db = new DatabaseSync(DB)

db.exec(`
CREATE TABLE items (
  id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '测试', rel TEXT,
  summary_head TEXT DEFAULT '', body TEXT DEFAULT '正文', status TEXT DEFAULT 'active',
  tier TEXT DEFAULT 'hot', importance INTEGER DEFAULT 3, version INTEGER DEFAULT 1,
  domain TEXT DEFAULT 'memory', track TEXT DEFAULT 'agent', scope TEXT DEFAULT 'user-global',
  origin TEXT, aliases TEXT DEFAULT '[]', indexed_at INTEGER
);
CREATE TABLE heat (item_id INTEGER PRIMARY KEY, seen_uptime_ms INTEGER);
CREATE TABLE categories (name TEXT PRIMARY KEY, seq INTEGER);
`)
// 6 条静态层条目（做梦的池子）；indexed_at 递增让 A 路顺序确定
const ins = db.prepare('INSERT INTO items (id,title,body,indexed_at) VALUES (?,?,?,?)')
for (let i = 1; i <= 6; i++) ins.run(1000 + i, `条目${i}`, `正文${i}`.repeat(20), i * 1000)

const ids = db.prepare('SELECT id FROM items ORDER BY id').all().map((r) => Number(r.id))
console.log('造的池子:', ids.join(','))

// ⚠️ `nightly` 要显式传：`dreamCandidates` 是从 `opts` 里**解构**出来的（不自己 import），
//    生产环境由 index.mjs 的 tick 传进去。不传就是 `undefined.sampleCold` —— 这个坑我当场踩了。
const N = { nightly }

// ── ① 挂待办后，抽样要避开它 ──
{
  const target = ids[0]
  todos.markPending(db, { itemId: target, verdict: 'rewrite', taskId: 't-x', versionAt: 1, reason: '该改正文', reviewer: 'test' })
  rec('待办表真有这一行', todos.listPending(db).some((r) => Number(r.item_id) === target), `pending=${todos.listPending(db).length}`)
  rec('pendingIds 里有它', todos.pendingIds(db).has(target), '')

  // 直接问候选（绕开随机性：拿足够多轮看有没有漏进来）
  let leaked = 0
  for (let i = 0; i < 20; i++) {
    const got = tasks.dreamCandidates(db, { ...N, uptimeMs: 1000 + i * 1000, limit: 20 })
    if (got.some((c) => Number(c.id) === target)) leaked++
  }
  rec('⭐ 挂待办的那条连续 20 轮候选里一次都没出现', leaked === 0, `漏进 ${leaked} 次`)

  // ── ② 待办不是处罚：正文/版本/状态一个字不动 ──
  const row = db.prepare('SELECT version, status, body FROM items WHERE id = ?').get(target)
  rec('⭐ 待办没改条目：version 还是 1', Number(row.version) === 1, `v${row.version}`)
  rec('⭐ 待办没改条目：status 还是 active', row.status === 'active', row.status)
  rec('⭐ 待办没删条目（还在 items 里）', !!row, '')
}

// ── ③ 人一动手（版本 +1）⇒ 回到池子 ──
{
  const target = ids[0]
  todos.sweepPending(db)
  rec('版本没变时待办还在（前置）', todos.pendingIds(db).has(target), '')

  db.prepare('UPDATE items SET version = version + 1 WHERE id = ?').run(target)
  const cleared = todos.sweepPending(db)
  rec('⭐ 版本变了 ⇒ 待办自动消掉（人真动过手）', !todos.pendingIds(db).has(target), `清了 ${cleared} 条`)

  let seen = 0
  for (let i = 0; i < 20; i++) {
    const got = tasks.dreamCandidates(db, { ...N, uptimeMs: 50000 + i * 1000, limit: 20 })
    if (got.some((c) => Number(c.id) === target)) seen++
  }
  rec('⭐ 消掉之后它回到候选池（不是永久黑名单）', seen > 0, `20 轮里出现 ${seen} 次`)
}

// ── ④ 把池子吃空 ⇒ 退回不过滤（不能建 0 候选的空任务）──
{
  // ⚠️ 要真把池子吃空才有意义。`dreamCandidates` 每次只回 2 条（`sampleCold` 按池子 1/3 抽），
  //    所以"把问到的那些挂上"根本吃不满 —— 第一版就这么写的，结果池子里还剩 3 条没挂，
  //    那条断言测的其实是"正常抽到没待办的条目"，不是"退回不过滤"（假绿）。
  //    ⇒ 直接把**全部**条目挂上待办。
  for (const id of ids) {
    todos.markPending(db, { itemId: id, verdict: 'archive', taskId: 't-y', versionAt: 2, reason: '待归档', reviewer: 'test' })
  }
  rec('（前置）6 条**全部**在待办里', todos.pendingIds(db).size === 6, `pending=${todos.pendingIds(db).size}`)
  // ⚠️ 这里**不能**断言「dreamCandidates 此时应当回 0 条」—— 退回不过滤正是它要做的，
  //    回 0 反而是错的（第一版就这么写的，把自己要验的机制当成了前置条件）。
  //    正确的旁证：抽样池里**每一条**都在待办里 ⇒ 过滤后确实会一条不剩。
  const rawPool = nightly.sampleCold(db, { uptimeMs: 800000, top: 20 }).map((r) => Number(r.id))
  rec('（前置）抽样池里每一条都在待办里 ⇒ 过滤后确实会空',
    rawPool.length > 0 && rawPool.every((id) => todos.pendingIds(db).has(id)), `池子 ${rawPool.join(',')}`)

  const got = tasks.dreamCandidates(db, { ...N, uptimeMs: 900000, limit: 20 })
  rec('⭐ 池子被待办吃空时退回不过滤（候选不为空）', got.length > 0, `拿到 ${got.length} 条`)
  rec('退回时确实是把待办里那些放回来了（否则建不出任务）',
    got.every((c) => todos.pendingIds(db).has(Number(c.id))), `${got.map((c) => c.id).join(',')}`)
}

db.close()
rmSync(dir, { recursive: true, force: true })

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
if (bad.length) console.log('红的：\n' + bad.map((b) => `  ❌ ${b.name}`).join('\n'))
process.exit(bad.length ? 1 : 0)
