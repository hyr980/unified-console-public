// 压「做梦待办有只读出口」——纯数据库层，不需要服务在跑。
//
// ⚠️ 为什么补这一套（2026-11-26）：
//    `dream_pending` 这张表原来**只有写、没有读的口**：
//      · `markPending` 往里记（apply 判 rewrite/merge/archive 时）
//      · `pendingIds` 在抽样时拿它过滤（避免重复判定）
//    但"看看有哪些等着人办"**没有任何出口** —— 只能直接开 mem.db 手写 SQL。
//    后果很具体：人看不见，就永远没人处理，而这表存在的理由恰恰是
//    "别让判定白耗复核额度"（2026-11-19 实测：#19/#519 各被判 3 次，结论一字不变）。
//    ⇒ 加 `GET /dream/pending`（只读），本套压它的**行为**，不是压"路由存在"。
//
// 判据（每条都能区分正反答案）：
//   ① 建了待办 ⇒ 能列出来，且带得上条目标题/当前版本（人要知道改哪条、改到第几版）
//   ② ⭐ 列一次**不改库**（不能是个 GET 就把待办扫掉/刷新时间），这是只读的根
//   ③ 条目被删 ⇒ 待办仍列得出来（不能因为 JOIN 不上就静默消失，那样人会以为没这事）
//   ④ limit 生效且封顶（防止一个请求把几千行全拖出来）
//   ⑤ 条目版本变了 ⇒ 仍列得出来（**清账是 apply 的事**，不是 GET 的事）
//      —— 这条防的是"读的时候顺手 sweep"，那会让"看一眼"变成写操作
//
// 跑法：node tools/test-dream-pending-route.mjs

import { DatabaseSync } from 'node:sqlite'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { rmSync } from 'node:fs'
import {
  ensureTasks, listDreamPending,
} from '../backend/memory/service/lib/protocol/tasks.mjs'
import { markPending, ensureDreamPending, sweepPending } from '../backend/memory/service/lib/protocol/dream-todo.mjs'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const DBP = join(tmpdir(), `dream-pending-route-${process.pid}-${Date.now()}.db`)
const db = new DatabaseSync(DBP)
ensureTasks(db)
ensureDreamPending(db)

// 造几条条目（items 只要够 JOIN 用的列）
db.exec(`
  CREATE TABLE IF NOT EXISTS items (
    id INTEGER PRIMARY KEY, title TEXT, category TEXT, status TEXT, version INTEGER
  )
`)
const mkItem = (id, title, version = 1, status = 'active') =>
  db.prepare('INSERT OR REPLACE INTO items (id,title,category,status,version) VALUES (?,?,?,?,?)')
    .run(id, title, '测试', status, version)

const count = () => db.prepare('SELECT COUNT(*) c FROM dream_pending').get().c

// ─────────── ① 能列出来，且带得上标题与当前版本 ───────────
{
  mkItem(501, '蒙皮与镜像四个坑', 4)
  mkItem(502, '改配置要不要重启', 8)
  markPending(db, { itemId: 501, verdict: 'rewrite', taskId: 'dream-x', versionAt: 1, reason: '第 3 条写错', reviewer: 'fish' })
  markPending(db, { itemId: 502, verdict: 'archive', taskId: 'dream-x', versionAt: 6, reason: '已过期', reviewer: 'fish' })
  const list = listDreamPending(db)
  rec('①-a 两条待办都列出来了', list.length === 2, `共 ${list.length} 条`)
  const a = list.find((x) => x.item_id === 501)
  rec('①-b 带得上条目标题（人要知道改哪条）', String(a?.title || '') === '蒙皮与镜像四个坑', `title=${a?.title}`)
  rec('①-c 带得上当前版本（人要知道改到第几版）', Number(a?.currentVersion) === 4, `current=${a?.currentVersion} 判定时=${a?.version_at}`)
  rec('①-d 带得上判定理由与判定人', String(a?.reason || '').includes('第 3 条') && a?.reviewer === 'fish', '')
  rec('①-e 判定与状态都在（rewrite / archive）',
    list.map((x) => `${x.item_id}:${x.verdict}`).sort().join(',') === '501:rewrite,502:archive',
    list.map((x) => `${x.item_id}:${x.verdict}`).join(','))
}

// ─────────── ② ⭐ 列一次不改库（只读的根）───────────
//
// ⚠️ 这段**必须自己摆料**，不能蹭上面 ① 留下的数据：
//    第一版就蹭了，结果打桩（读时清账）之后 ① 已经把表清空，
//    到这里快照是「0 行 → 0 行」，看着"一个字节都没动" ⇒ **假绿**。
//    ⇒ 摆一条**版本对不上**的待办：它正是 `sweepPending` 会清的形态，
//      读一次若没被清掉，才证明"读这个动作真的没写库"。
{
  mkItem(801, '版本对不上、本该被清掉的条目', 5)
  markPending(db, { itemId: 801, verdict: 'rewrite', taskId: 'dream-x', versionAt: 1, reason: 'r', reviewer: 'fish' })
  const before = db.prepare('SELECT * FROM dream_pending ORDER BY item_id').all()
  listDreamPending(db)
  listDreamPending(db)
  const after = db.prepare('SELECT * FROM dream_pending ORDER BY item_id').all()
  rec('②-a 前提：摆的这条确实是 sweep 会清的形态（版本对不上）',
    before.some((r) => r.item_id === 801) && Number(before.find((r) => r.item_id === 801).version_at) === 1, '')
  rec('②-b ⭐ 连列两次，待办表一个字节都没动', JSON.stringify(before) === JSON.stringify(after),
    `rows ${before.length} → ${after.length}`)
  rec('②-c ⭐ 那条该清的还在（没被"看一眼就清账"扫掉）', count() === before.length && after.some((r) => r.item_id === 801),
    `count=${count()}`)
}

// ─────────── ③ 条目被删 ⇒ 待办仍列得出来 ───────────
{
  mkItem(503, '会被删掉的条目', 1)
  markPending(db, { itemId: 503, verdict: 'merge', taskId: 'dream-x', versionAt: 1, reason: '与别的合并', reviewer: 'fish' })
  db.prepare('DELETE FROM items WHERE id = 503').run()
  const list = listDreamPending(db)
  const orphan = list.find((x) => x.item_id === 503)
  rec('③ ⭐ 条目没了也列得出来（不能静默消失，否则人会以为没这事）',
    !!orphan && orphan.title == null, `在列表里=${!!orphan} title=${orphan?.title}`)
}

// ─────────── ④ limit 生效且封顶 ───────────
{
  for (let i = 600; i < 620; i += 1) {
    mkItem(i, `批量条目 ${i}`, 1)
    markPending(db, { itemId: i, verdict: 'rewrite', taskId: 'dream-x', versionAt: 1, reason: 'r', reviewer: 'fish' })
  }
  const total = count()
  const five = listDreamPending(db, { limit: 5 })
  rec('④-a limit=5 真的只回 5 条', five.length === 5, `回 ${five.length}，库里共 ${total}`)

  // ⚠️ 封顶这条**必须真的超过 500 条才验得出来**：
  //    第一版我只造了 23 条，`limit:99999` 回 23 条也算"绿" —— 那是假绿，
  //    因为上限根本没被碰到。实测打回后把数据补到 600 条。
  for (let i = 2000; i < 2600; i += 1) {
    mkItem(i, `封顶测试 ${i}`, 1)
    markPending(db, { itemId: i, verdict: 'rewrite', taskId: 'dream-x', versionAt: 1, reason: 'r', reviewer: 'fish' })
  }
  const big = count()
  const huge = listDreamPending(db, { limit: 99999 })
  rec('④-b 前提：库里确实超过 500 条（否则这条验不出来）', big > 500, `库里共 ${big}`)
  rec('④-c ⭐ limit 封顶 500（防止一个请求拖全库）', huge.length === 500, `回 ${huge.length}（要 99999，给 500）`)
}

// ─────────── ⑤ 版本变了仍列得出来（清账归 apply，不归 GET）───────────
{
  mkItem(701, '版本会变的条目', 1)
  markPending(db, { itemId: 701, verdict: 'rewrite', taskId: 'dream-x', versionAt: 1, reason: 'r', reviewer: 'fish' })
  db.prepare('UPDATE items SET version = 3 WHERE id = 701').run()
  const list = listDreamPending(db)
  rec('⑤-a ⭐ 版本变过之后 GET 仍然列它（读不该顺手清账）',
    list.some((x) => x.item_id === 701), `在列表里=${list.some((x) => x.item_id === 701)}`)
  // 真正的清账在 apply 里（sweepPending）—— 这里直接调它，验"该清的是那个动作"
  const cleared = sweepPending(db)
  rec('⑤-b 清账交给 sweepPending（apply 走的那个），它真把它清掉',
    cleared >= 1 && !listDreamPending(db).some((x) => x.item_id === 701), `清掉 ${cleared} 条`)
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
try { db.close() } catch {}
try { rmSync(DBP, { force: true }) } catch {}
process.exit(pass === out.length ? 0 : 1)
