// 压「夜间整理的闸门只数真新增」—— 2026-11-26 改判据的验收，纯数据库层。
//
// ⚠️ 为什么改（用户：「怎么又开始做梦了」「你做 3 就好了」）：
//    2026-11-26 01:44，闸门判「新增 20 条（≥20）」开门、建了一件做梦任务。
//    但那 20 条里 14 条是**竞争档流水**（往 pool 写的）、6 条是**被改过的老条目**
//    （改正文刷新了 `indexed_at`）。真正的"新知识入库"只有 1 条。
//    结果：**每干一轮活就自己触发一次做梦**，烧模型调用、复核的还是老条目。
//
// 判据（每条都能区分正反答案）：
//   ① ⭐ 改写老条目**不算**新增（改正文会刷新 indexed_at，但 version 变成 2+）
//   ② ⭐ 竞争档流水**不算**新增（它在 buffer/dynamic 层，永远进不了做梦候选池）
//   ③ 真新建的普通条目**算**（version=1、非 pool，这才是料）
//   ④ 到 20 条真新增才开门（门槛没被偷偷调低）
//   ⑤ ⭐ 全是流水/改写时**不开门** —— 这条正是 11-26 那次误触发的形态
//   ⑥ 7 天兜底仍然有效（攒不满也会定期醒一次，不会永远不跑）
//
// 跑法：node tools/test-nightly-gate-criteria.mjs

import { DatabaseSync } from 'node:sqlite'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { rmSync } from 'node:fs'
import { shouldRun, ensureJobs, DEFAULTS } from '../backend/memory/service/lib/nightly.mjs'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const DBP = join(tmpdir(), `nightly-gate-${process.pid}-${Date.now()}.db`)
const db = new DatabaseSync(DBP)
ensureJobs(db)

// 只造 shouldRun 用得到的列（真表那些列这里用不上，但 SQL 里提到了就要有）
db.exec(`
  CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY, indexed_at INTEGER, version INTEGER,
    status TEXT DEFAULT 'active', origin TEXT, tier TEXT
  )
`)
db.exec(`CREATE TABLE IF NOT EXISTS heat (item_id INTEGER PRIMARY KEY, seen_uptime_ms INTEGER)`)

const LAST = 1700000000000   // "上次跑完"的时刻
let seq = 0
function markRan(at = LAST) {
  db.prepare("INSERT INTO jobs (name,status,started_at,finished_at,input_hash,note) VALUES ('nightly','done',?,?,?,?)")
    .run(at, at, `h${at}${seq += 1}`, 'test')
}
function addItem({ indexedAt = LAST + 1000, version = 1, origin = null, status = 'active', tier = 'hot' } = {}) {
  seq += 1
  const id = 90000 + seq
  db.prepare('INSERT INTO items (id,indexed_at,version,status,origin,tier) VALUES (?,?,?,?,?,?)')
    .run(id, indexedAt, version, status, origin, tier)
  return id
}
function reset() {
  db.exec('DELETE FROM items'); db.exec('DELETE FROM jobs')
  markRan()
}

// ─────────── ① 改写老条目不算新增 ───────────
{
  reset()
  for (let i = 0; i < 25; i += 1) addItem({ version: 3 })     // 25 条"被改过的老条目"
  const g = shouldRun(db, { now: LAST + 3600_000 })
  rec('①-a ⭐ 25 条被改过的老条目 ⇒ 不开门（改写 ≠ 新增）', g.run === false, `run=${g.run} 数出 ${g.newCount} 条`)
  rec('①-b 数出来的条数是 0，不是 25', Number(g.newCount) === 0, `newCount=${g.newCount}`)
}

// ─────────── ② 竞争档流水不算新增 ───────────
{
  reset()
  for (let i = 0; i < 25; i += 1) addItem({ origin: 'pool', version: 1, tier: 'buffer' })
  const g = shouldRun(db, { now: LAST + 3600_000 })
  rec('②-a ⭐ 25 条竞争档流水 ⇒ 不开门（它们进不了做梦候选池）', g.run === false, `run=${g.run} 数出 ${g.newCount} 条`)
  rec('②-b 数出来的条数是 0', Number(g.newCount) === 0, `newCount=${g.newCount}`)
}

// ─────────── ③ 真新建算数 ───────────
{
  reset()
  for (let i = 0; i < 7; i += 1) addItem({ version: 1, origin: null })
  const g = shouldRun(db, { now: LAST + 3600_000 })
  rec('③ 7 条真新建（version=1、非 pool）⇒ 算进新增', Number(g.newCount) === 7, `newCount=${g.newCount}`)
  rec('③-b 但没到 20 条 ⇒ 仍不开门', g.run === false, `run=${g.run} why=${g.why}`)
}

// ─────────── ④ 到 20 条才开门 ───────────
{
  reset()
  for (let i = 0; i < 20; i += 1) addItem({ version: 1, origin: null })
  const g = shouldRun(db, { now: LAST + 3600_000 })
  rec('④-a ⭐ 20 条真新增 ⇒ 开门', g.run === true, `run=${g.run} why=${g.why}`)
  rec('④-b 门槛仍是 20（没被偷偷调低）', Number(DEFAULTS.minNewItems) === 20, `minNewItems=${DEFAULTS.minNewItems}`)
}

// ─────────── ⑤ ⭐ 11-26 那次误触发的形态：全是流水+改写 ───────────
{
  reset()
  // 复刻真实现场：14 条 pool + 6 条改写 = 20，旧口径正好判「新增 20 条」
  for (let i = 0; i < 14; i += 1) addItem({ origin: 'pool', version: 1, tier: 'buffer' })
  for (let i = 0; i < 6; i += 1) addItem({ version: 4, origin: null })
  // 旧口径会数出多少（用同一张表复算，证明这个 fixture 确实是"旧判据会误开"的形态）
  const oldWay = db.prepare("SELECT COUNT(*) c FROM items WHERE status!='archived' AND indexed_at > ?").get(LAST).c
  const g = shouldRun(db, { now: LAST + 3600_000 })
  rec('⑤-a 前提：旧口径在这份数据上正好数出 20 条（＝真会误触发）', Number(oldWay) === 20, `旧口径=${oldWay}`)
  rec('⑤-b ⭐ 新口径不开门（这 20 条没有一条是做梦的料）', g.run === false, `run=${g.run} why=${g.why}`)
  rec('⑤-c 新口径数出来是 0', Number(g.newCount) === 0, `newCount=${g.newCount}`)
}

// ─────────── ⑥ 7 天兜底仍然有效 ───────────
{
  reset()
  const eightDaysLater = LAST + 8 * 86400_000
  const g = shouldRun(db, { now: eightDaysLater })
  rec('⑥-a ⭐ 一条新料都没有，但过了 8 天 ⇒ 仍然开门（兜底没被新判据废掉）', g.run === true, `run=${g.run} why=${g.why}`)
  rec('⑥-b 理由是「距上次」，不是「新增」', String(g.why).includes('距上次'), g.why)
}

// ─────────── ⑦ 归档的条目不算 ───────────
{
  reset()
  for (let i = 0; i < 25; i += 1) addItem({ version: 1, status: 'archived' })
  const g = shouldRun(db, { now: LAST + 3600_000 })
  rec('⑦ 25 条已归档的 ⇒ 不算新增（归档的不该再触发整理）', Number(g.newCount) === 0, `newCount=${g.newCount}`)
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
try { db.close() } catch {}
try { rmSync(DBP, { force: true }) } catch {}
process.exit(pass === out.length ? 0 : 1)
