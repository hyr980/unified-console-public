// 抽样不许饿死任何一组（2026-11-19，维护会话实跑做梦时抓到的真问题）。
//
// ⚠️ 这一套压的是「**哪些条目会永远抽不到**」，不是"能抽出多少条"：
//    ① 旧实现（`seen` 为空的排最后）在大池子上确实会一条 A 组都抽不到
//    ② 新实现（两路各取一半）两边都能抽到
//    ③ 两路互不挤占：A 组再多也不许把 B 组挤成 0
//    ④ 某一路料不够时，另一路可以补上（不是硬留一半空名额）
//    ⑤ A 路优先给 high importance + 入库早的
//    ⑥ 见过/没见过互斥且穷尽 ⇒ 抽中写正 seen 就换组，所以会收敛
//
// ⚠️⚠️ 判据必须压**真源码**，不能在测试里另抄一份 SQL。
//    第一版就是另抄的：改源码里的配额，测试照样全绿（它跑的是自己那份 SQL）——
//    那是自检验，等于没测。⇒ 直接 import `sampleCold`，把一个自造的库喂给它。
//
// ⚠️ 为什么用**自己造的库**而不是开发库：
//    第一版直接拿开发库（28 条：22 没见过 / 6 见过）当 fixture，结果三条判据假红 ——
//    池子比 `LIMIT` 还小，所以"NULL 排最后"根本不会截断掉谁，饥饿现象在那种池子上
//    不存在（不是修好了，是**场景没出现**）。
//    ⇒ 饥饿的判据必须建在"池子远大于 LIMIT"的分布上，只能自己造数据。
//    造的都是临时库，跑完就删，不碰任何真实数据。
//
// ⚠️ 反向验证过（每次都只让对应那条红，别的没跟着红）：
//    · 把两路 UNION 换回单路排序（NULL 排最后）⇒ ①② 红
//    · A 路配额改成 top*4、B 路 0 ⇒ ③ 红
//    · 去掉 A 路的 ORDER BY ⇒ ⑤ 红
//    · `LIMIT` 改成不限 ⇒ ③④ 红
//
// 跑法：node tools/test-sample-cold.mjs（**不需要**开发实例，纯本地造库）

import { mkdtempSync, rmSync } from 'node:fs'
import { join, dirname, resolve } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
// ⭐ 压真源码（不是另抄一份 SQL —— 抄一份就等于自检验）
const { sampleCold } = await import(`file://${join(REPO, 'backend/memory/service/lib/nightly.mjs')}`)

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const dir = mkdtempSync(join(tmpdir(), 'sample-cold-'))
const DB = join(dir, 'fixture.db')
const db = new DatabaseSync(DB)

db.exec(`
CREATE TABLE items (
  id INTEGER PRIMARY KEY, title TEXT, status TEXT DEFAULT 'active',
  tier TEXT, importance INTEGER DEFAULT 3, indexed_at INTEGER
);
CREATE TABLE heat (
  item_id INTEGER PRIMARY KEY, seen_uptime_ms INTEGER
);
`)

// 造一份**和生产同构**的分布：绝大多数没见过，少数见过。
// 生产实测是 2236 / 341（86.8% 没见过），这里同样比例，只是量级小一点。
const N_UNSEEN = 300
const N_SEEN = 45
const UPTIME = 1_600_000_000

const insItem = db.prepare('INSERT INTO items (id, title, status, tier, importance, indexed_at) VALUES (?,?,?,?,?,?)')
const insHeat = db.prepare('INSERT INTO heat (item_id, seen_uptime_ms) VALUES (?,?)')
let id = 1
// A 组：从没被看见（seen 为 NULL），importance 1..5 都有，indexed_at 各不相同
for (let k = 0; k < N_UNSEEN; k++) {
  insItem.run(id, `unseen-${k}`, 'active', 'hot', (k % 5) + 1, 1_700_000_000_000 + k * 1000)
  insHeat.run(id, null)
  id++
}
// B 组：见过，seen 从很旧到很新铺开
for (let k = 0; k < N_SEEN; k++) {
  insItem.run(id, `seen-${k}`, 'active', 'hot', (k % 5) + 1, 1_700_000_000_000 + k * 1000)
  insHeat.run(id, Math.floor(UPTIME * (k + 1) / (N_SEEN + 1)))
  id++
}
// 一条负数的脏数据：必须和 NULL 一起归到 A 组
insItem.run(id, 'dirty-negative', 'active', 'hot', 5, 1_600_000_000_000)
insHeat.run(id, -257226635)
id++
// 一条归档的：两路都不许出现
insItem.run(id, 'archived-one', 'archived', 'hot', 5, 1_600_000_000_000)
insHeat.run(id, null)
id++
// 一条 dynamic tier 的：两路都不许出现（只抽 hot/cold）
insItem.run(id, 'dynamic-one', 'active', 'dynamic', 5, 1_600_000_000_000)
insHeat.run(id, null)
id++

const TOP = 20
const PER_LANE = TOP * 2

/** 旧实现（单路排序、NULL 排最后）—— 只用于"证明问题真实存在"，复刻自 git 历史那一版 */
function oldPool(limit) {
  return db.prepare(`
    SELECT i.id, i.title, i.importance, h.seen_uptime_ms AS seen
    FROM items i LEFT JOIN heat h ON h.item_id = i.id
    WHERE i.status != 'archived' AND COALESCE(i.tier,'dynamic') IN ('hot','cold')
    ORDER BY CASE WHEN h.seen_uptime_ms IS NULL OR h.seen_uptime_ms <= 0 THEN 1 ELSE 0 END ASC,
             h.seen_uptime_ms ASC, i.importance DESC
    LIMIT ?
  `).all(limit)
}
/** ⭐ 新实现：直接调真源码（不是另抄 SQL） */
function newPool(top) {
  return sampleCold(db, { uptimeMs: UPTIME, top })
}
const isA = (r) => r.seen == null || Number(r.seen) <= 0

console.log(`造的库：没见过 ${N_UNSEEN + 1}（含 1 条负数）｜见过 ${N_SEEN}｜另有归档 1、dynamic 1`)

// ── ① 旧实现：A 组一条都抽不到（这就是真问题的判据）──
{
  const old = oldPool(PER_LANE)
  const a = old.filter(isA).length
  rec('⭐ 旧实现（NULL 排最后）在这样的大池子上一条 A 组都抽不到 —— 问题真实存在',
    a === 0, `前 ${old.length} 名里 A 组 ${a} 条`)
  // 附带：旧实现全部是 B 组，且按 seen 升序
  const allB = old.every((r) => Number(r.seen) > 0)
  rec('旧实现抽到的确实全是 B 组（所以 A 组那 301 条永远轮不到）', allB, `B 组 ${old.filter((r) => !isA(r)).length} 条`)
}

// ── ② 新实现：多跑几次，A 组和 B 组都必须能出现 ──
//
// ⚠️ 判据为什么是"多跑几次统计"而不是"一次里各占一半"：
//    `sampleCold` 返回的是**已经抽完的结果**（内部还做了池内随机 + 按池子 1/3 截断），
//    不是那个 80 条的候选池。所以单次结果里两组各出现多少是随机的，
//    写死"各 40 条"必然假红。真正要证的是：**两组都有机会被抽到**。
//    第一版就是错在这儿（直接比单次长度，结果 B 组 0 条 —— 那是随机不是 bug）。
const RUNS = 40
function tally(runs = RUNS) {
  let aHit = 0, bHit = 0, total = 0
  const ids = new Set()
  for (let i = 0; i < runs; i++) {
    const got = newPool(TOP)
    total += got.length
    if (got.some(isA)) aHit++
    if (got.some((r) => !isA(r))) bHit++
    for (const r of got) ids.add(Number(r.id))
  }
  return { aHit, bHit, total, distinct: ids.size, avg: total / runs }
}
{
  const t = tally()
  rec('⭐ A 组（从没被看见过）能被抽到', t.aHit > 0, `${RUNS} 次里命中 ${t.aHit} 次`)
  rec('⭐ B 组（已经见过）能被抽到 —— 两路都没被饿死', t.bHit > 0, `${RUNS} 次里命中 ${t.bHit} 次`)
  rec('平均每次抽出的条数 ≈ top', Math.abs(t.avg - TOP) <= 3, `平均 ${t.avg.toFixed(1)} 条（top=${TOP}）`)
  rec('多跑几轮能覆盖到足够多的不同条目（不是反复盯同一批）', t.distinct >= TOP,
    `${RUNS} 次共覆盖 ${t.distinct} 条不同条目`)

  // 抽出来的每一条分组都必须正确
  let allCorrect = true
  for (let i = 0; i < 5; i++) {
    for (const r of newPool(TOP)) {
      const seen = r.seen
      if (isA(r) !== (seen == null || Number(seen) <= 0)) { allCorrect = false; break }
    }
  }
  rec('抽出来的条目分组归属都对（没有混组）', allCorrect, '抽查 5 轮')
}

// ── ③ 两路互不挤占：A 组 301 条，也不许把 B 组挤成 0 ──
{
  const t = tally()
  rec('⭐ A 组料是 B 组的 6 倍多，B 组照样能抽到（没被挤死）',
    t.bHit > 0, `A 组 ${N_UNSEEN + 1} 条 / B 组 ${N_SEEN} 条；B 命中 ${t.bHit}/${RUNS}`)
  // 反向对照：旧实现跑同样次数，B 组必然 100% 命中（它只会抽 B），A 组 0%
  let oldA = 0, oldB = 0
  for (let i = 0; i < RUNS; i++) {
    const got = oldPool(TOP)
    if (got.some(isA)) oldA++
    if (got.some((r) => !isA(r))) oldB++
  }
  rec('⭐ 对照：旧实现跑同样次数，A 组 0% 命中（这就是原来的饥饿）',
    oldA === 0 && oldB === RUNS, `旧实现 A 命中 ${oldA}/${RUNS}，B 命中 ${oldB}/${RUNS}`)
}

// ── ④ 某一路料不够时，另一路照常出（不报错、不填充垃圾）──
{
  // 把 B 组砍到只剩 2 条
  db.prepare("UPDATE heat SET seen_uptime_ms = NULL WHERE item_id IN (SELECT id FROM items WHERE title LIKE 'seen-%' AND id NOT IN (SELECT id FROM items WHERE title LIKE 'seen-%' ORDER BY id LIMIT 2))").run()
  let ok = true, err = ''
  try { const got = newPool(TOP); ok = Array.isArray(got) && got.length > 0 } catch (e) { ok = false; err = String(e.message) }
  rec('⭐ B 路只剩 2 条料时不报错、仍能出结果', ok, err || '正常返回')
  const t = tally(20)
  rec('此时 A 路仍能正常出（A 组命中率 > 0）', t.aHit > 0, `A 命中 ${t.aHit}/20`)
  // 还原
  db.prepare("UPDATE heat SET seen_uptime_ms = NULL WHERE item_id IN (SELECT id FROM items WHERE title LIKE 'seen-%')").run()
  let k = 0
  for (const r of db.prepare("SELECT id FROM items WHERE title LIKE 'seen-%' ORDER BY id").all()) {
    k++
    db.prepare('UPDATE heat SET seen_uptime_ms = ? WHERE item_id = ?').run(Math.floor(UPTIME * k / (N_SEEN + 1)), r.id)
  }
}

// ── ⑤ A 路优先给 high importance（多轮累计看比例）──
{
  const poolA = new Set()
  for (let i = 0; i < RUNS; i++) for (const r of newPool(TOP)) if (isA(r)) poolA.add(Number(r.id))
  const imps = [...poolA].map((id) => Number(db.prepare('SELECT importance FROM items WHERE id = ?').get(id).importance))
  const hi = imps.filter((x) => x >= 4).length
  rec('⭐ A 路覆盖到的条目里，高 importance 占多数（不是随机瞎给）',
    imps.length > 0 && hi / imps.length >= 0.5,
    `覆盖 ${imps.length} 条，imp>=4 占 ${(hi / imps.length * 100).toFixed(0)}%`)
}

// ── ⑥ 归档的、dynamic 的一个都不许出现 ──
{
  const pool = newPool(TOP)
  const titles = pool.map((r) => r.title)
  rec('⭐ 归档条目不进抽样池', !titles.includes('archived-one'), `池里 ${pool.length} 条`)
  rec('⭐ dynamic 层不进抽样池（只抽 hot/cold）', !titles.includes('dynamic-one'), '没有 dynamic-one')
  rec('⭐ 负数的脏 seen 归到 A 组（当未知/极老）',
    (() => {
      // ⚠️ 同样要多次跑：池子 80 取 20，单次命中率约 25%
      for (let i = 0; i < 60; i++) if (newPool(TOP).some((r) => r.title === 'dirty-negative')) return true
      return false
    })(),
    `dirty-negative 60 次里${newPool(TOP).some((r) => r.title === 'dirty-negative') ? '能' : '没'}抽到（最后一次）`)
}

// ── ⑦ 收敛性：抽中写正 seen 就换组（两组互斥且穷尽）──
{
  const partition = (seen) => ((seen == null || Number(seen) <= 0) ? 'A' : 'B')
  rec('⭐ 见过/没见过互斥且穷尽（写一个正 seen 就换组 ⇒ 会收敛，不是换个坑）',
    partition(null) === 'A' && partition(0) === 'A' && partition(-5) === 'A'
      && partition(1) === 'B' && partition(UPTIME) === 'B',
    `null→${partition(null)} 0→${partition(0)} -5→${partition(-5)} 1→${partition(1)}`)

  // 真验一次收敛：把 A 组某条的 seen 写成一个正数，它必须从 A 路消失、并且归入 B 组
  const before = newPool(TOP)
  const victim = before.filter(isA)[0]
  db.prepare('UPDATE heat SET seen_uptime_ms = ? WHERE item_id = ?').run(UPTIME, victim.id)
  const after = newPool(TOP)
  const stillA = after.filter(isA).some((r) => r.id === victim.id)
  rec('⭐ 实测收敛：保活写进正 seen 后，这条从 A 路消失', !stillA, `id=${victim.id} 还在 A 路=${stillA}`)

  // ⚠️ 判据不能写"它出现在 B 路取出的 40 条里"：我这把 seen 写成了 UPTIME（最大值），
  //    而 B 路按 seen ASC 取前 40 ⇒ 它排最后、本来就不该被取到。
  //    它"被保活了 = 暂时不用再照顾"也是对的语义。所以判据换成**分组归属**：
  const nowSeen = db.prepare('SELECT seen_uptime_ms s FROM heat WHERE item_id = ?').get(victim.id)
  const inBGroup = Number(nowSeen.s) > 0
  rec('⭐ 并且它归入了 B 组（不是凭空消失）', inBGroup, `id=${victim.id} seen=${nowSeen.s}（B 组按 seen 升序取前 40，它刚被保活所以在队尾）`)

  // 再验一条更强的：把它写成**最旧**的那个值，它必须真能被 B 路取到
  //
  // ⚠️ 判据要**多跑几次**：sampleCold 会先把整个池子 Fisher-Yates 打乱、再取前 n 条，
  //    所以单次命中率 ≈ n/pool（20/80 ≈ 25%）。写"一次就必须命中"必然假红。
  db.prepare('UPDATE heat SET seen_uptime_ms = ? WHERE item_id = ?').run(1, victim.id)
  let hit = 0
  const TRIES = 60
  for (let i = 0; i < TRIES; i++) {
    if (newPool(TOP).some((r) => Number(r.id) === victim.id)) hit++
  }
  rec('⭐ 把它写成"最久没见"，B 路能取到它（两路是真在轮换，不是单向的门）',
    hit > 0, `${TRIES} 次里命中 ${hit} 次（池子 80 取 20，期望约 25%）`)
}

// ── ⑧ 生产库现状（只是把真实分布报出来，不作判据）──
try {
  const prod = new DatabaseSync('C:/REPO/data/memory/mem.db', { readOnly: true })
  const s = prod.prepare(`
    SELECT COUNT(*) total,
      SUM(CASE WHEN h.seen_uptime_ms IS NULL OR h.seen_uptime_ms <= 0 THEN 1 ELSE 0 END) unseen,
      SUM(CASE WHEN h.seen_uptime_ms > 0 THEN 1 ELSE 0 END) seen
    FROM items i LEFT JOIN heat h ON h.item_id = i.id
    WHERE i.status != 'archived' AND COALESCE(i.tier,'dynamic') IN ('hot','cold')
  `).get()
  prod.close()
  console.log(`\n（信息）生产库现状：总 ${s.total}｜没见过 ${s.unseen}｜见过 ${s.seen}`)
  rec('（信息）生产库确实是"绝大多数没见过"的分布 —— 修之前那批一条都抽不到',
    Number(s.unseen) > Number(s.seen), `unseen=${s.unseen} seen=${s.seen}`)
} catch (e) {
  rec('（信息）读生产库失败，跳过', true, String(e.message).slice(0, 60))
}

db.close()
rmSync(dir, { recursive: true, force: true })

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
if (bad.length) console.log('红的：\n' + bad.map((b) => `  ❌ ${b.name}`).join('\n'))
process.exit(bad.length ? 1 : 0)
