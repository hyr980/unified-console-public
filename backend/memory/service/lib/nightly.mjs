// 夜间整理（2026-11-01 第 7 步）—— 见说明书 7.5.1 / 7.6
//
// ⭐ 用户：抄睡眠的**功能**，不抄梦的样子。名字叫「做梦」，干的是「夜间整理」。
//
// 触发（7.6.1）：**事件 ＋ 下限，不按钟点**
//   · 攒够 ≥20 条新条目（自上次整理）才跑
//   · 或距上次超过 N 天（N 默认 7，可配）
//   · 必须设 forward boundary：只处理线之后的新条目；另开「慢道追认」每轮额外处理约 100 条存量
//   ⚠️ 不装 node-cron：本机装依赖要走 pnpm 垫片、还要评风险。用内置 setInterval 每小时问一次
//      「该不该跑」，本质还是事件判断，不是定点定时。
//
// 干三件事（7.6.2）：
//   ① 健康快照（极轻，纯 SQL）：条数/层分布/日期完整率
//   ② 聚类 → 建 same_cluster 链接（中，纯算法，不用模型）
//   ③ 按效用抽查冷条目 → 进待抽查队列（中）
//   ⚠️ **命名（Synthesis）要模型，不在本文件做** —— 它由 Lead / Marvis 完成，本文件只把
//      「哪几簇等着命名」列出来。
//
// 幂等（7.6.5 验伪判据）：**同一批输入连跑两次，第二次必须 0 产出**。靠 jobs 表的 input_hash 保证。

// ⭐ 2026-11-09：缓冲区判据统一走 lifecycle（不要在这里另写一套 SQL，那是 11-09 那个 bug 的来源）
import { realtimeSunk } from './protocol/lifecycle.mjs'

const HOUR = 3600 * 1000
const DAY = 24 * HOUR

export const DEFAULTS = {
  minNewItems: 20,      // ≥20 条新条目才跑
  maxGapDays: 7,        // 或距上次超过 7 天
  backfillPerRun: 100,  // 慢道追认：每轮额外处理多少条存量
  clusterSim: 0.3,      // 标题 bigram Jaccard 阈值（2026-11-01 实测：0.4 太严只出 2 簇，0.3 出 5 簇更合适）
  clusterMin: 3,        // 至少 3 条才算一簇
  clusterMax: 12,       // 一簇最多连多少成员（防炸）
  sampleTop: 20,        // 抽查几条冷条目
  // ⭐ 2026-11-03：缓冲区判据＝实时热度 < sinkPct。聚类只从这里取原料（见 clusterAndLink）。
  //    与 lifecycle.DEFAULTS.sinkPct 必须是同一个数，改一处要改两处 —— 这里是 nightly 自己用的。
  sinkPct: 30,
}

export const SCHEMA_JOBS = `
CREATE TABLE IF NOT EXISTS jobs (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  name        TEXT NOT NULL,
  status      TEXT NOT NULL,           -- running / done / failed
  started_at  INTEGER,
  finished_at INTEGER,
  cursor      TEXT,                    -- 断点续跑用
  input_hash  TEXT,
  result      TEXT,
  note        TEXT
);
CREATE INDEX IF NOT EXISTS idx_jobs_name ON jobs(name, status);
CREATE INDEX IF NOT EXISTS idx_jobs_hash ON jobs(name, input_hash);
`

export function ensureJobs(db) {
  db.exec(SCHEMA_JOBS)
}

/** 简易稳定哈希（同一批 id 顺序无关） */
function hashIds(ids) {
  const s = [...ids].map(Number).sort((a, b) => a - b).join(',')
  let h = 5381
  for (let i = 0; i < s.length; i++) h = ((h * 33) ^ s.charCodeAt(i)) >>> 0
  return h.toString(36) + ':' + ids.length
}

/**
 * 该不该跑？返回 {run, why}
 *
 * ⚠️⚠️ 2026-11-26 改判据（用户：「怎么又开始做梦了」「你做 3 就好了」）：
 *    **「新增」原来数的是 `indexed_at > boundary` 的全部条目 —— 那是错的。**
 *
 *    实测现场（2026-11-26 01:44）：闸门判「新增 20 条（≥20）」开门、建了一件做梦任务。
 *    但那 20 条里 **14 条是竞争档流水**（我自己往 pool 写的）、**6 条是被我改过的老条目**
 *    （改正文刷新了 `indexed_at`），真正的"新知识入库"只有 1 条。
 *    症状：**每干一轮活就自己触发一次做梦**，烧一次模型调用，复核的还是那批老条目。
 *
 *    两个错因分别修：
 *      ① **改写 ≠ 新增**：`items` 表**根本没有 `created_at` 列**（实测 PRAGMA 确认），
 *         唯一沾边的 `indexed_at` 在 /edit 时也会被刷新 ⇒ 改一条老记忆等于"新增一条"。
 *         判据改用 `version = 1`：编辑必然 `version+1`（`upsertItem` 里那条
 *         `version=version+1`），所以还是 1 ⇒ 这条**从入库到现在没被改过**
 *         ⇒ 它是真的新条目，不是老账换了皮。
 *      ② **竞争档不是做梦的料**：`sampleCold` 只从 `tier IN ('hot','cold')` 取样
 *         （见它那段 SQL），而竞争档全落在 `buffer`/`dynamic`
 *         （实测：pool 条目 1181 条 buffer ＋ 87 条 dynamic，**hot/cold 零条**）
 *         ⇒ 它们永远不可能成为做梦候选，算进「新增」纯属虚增。
 *
 *    ⚠️ **不许因此把门槛调低**：`minNewItems` 仍是 20、`maxGapDays` 仍是 7
 *       （`tools/test-dream-gate.mjs` 第 ④ 段钉死）。新口径下日常每天真新增 1~6 条，
 *       攒到 20 要几天 —— 那正是"料满了才做"的本意；就算一直攒不满，
 *       7 天兜底仍会让它至少每周醒一次，不会永远不跑。
 */
export function shouldRun(db, { uptimeMs, cfg = {}, now = Date.now() } = {}) {
  const c = { ...DEFAULTS, ...cfg }
  let last = null
  try { last = db.prepare("SELECT finished_at AS f FROM jobs WHERE name='nightly' AND status='done' ORDER BY finished_at DESC LIMIT 1").get() } catch { last = null }
  const lastAt = last?.f ? Number(last.f) : 0

  // forward boundary：上次成功整理的完成时刻（没有就用「现在」，避免第一天处理全部存量）
  const boundary = lastAt || now

  // ⚠️ 两个条件缺一不可，理由见函数头注。
  //    `version = 1` 认"没被改过"；`origin != 'pool'` 认"进得了做梦候选池"。
  //    ⚠️ 用 `COALESCE(version,1)`：比 version 列还早的老行可能是 NULL，
  //       按"可能新"算更安全 —— 漏判会让做梦永远不触发，多判只是多复核一轮。
  const brandNew = db.prepare(`
    SELECT COUNT(*) c FROM items
     WHERE status != 'archived'
       AND indexed_at > ?
       AND COALESCE(version, 1) = 1
       AND COALESCE(origin, '') != 'pool'
  `).get(boundary).c
  const gapDays = lastAt ? (now - lastAt) / DAY : Infinity

  if (!lastAt) return { run: true, why: '从没跑过（首次设边界，只做快照+建边界）', boundary: now, newCount: 0, firstRun: true }
  if (brandNew >= c.minNewItems) return { run: true, why: `新增 ${brandNew} 条（≥${c.minNewItems}）`, boundary, newCount: brandNew }
  if (gapDays >= c.maxGapDays) return { run: true, why: `距上次 ${gapDays.toFixed(1)} 天（≥${c.maxGapDays}）`, boundary, newCount: brandNew }
  return { run: false, why: `新增 ${brandNew} 条、距上次 ${gapDays.toFixed(1)} 天，都没到线`, boundary, newCount: brandNew }
}

// ---- 标题 bigram（与 /pending 同一套，避免两处算法漂移）----
function bg(s) {
  const t = String(s || '').replace(/[^\u4e00-\u9fa5a-z0-9]/gi, '').toLowerCase()
  const out = new Set()
  for (let i = 0; i < t.length - 1; i++) out.add(t.slice(i, i + 2))
  return out
}
function jac(a, b) {
  if (!a.size || !b.size) return 0
  let inter = 0
  for (const x of a) if (b.has(x)) inter++
  return inter / (a.size + b.size - inter)
}

/** ① 健康快照：纯 SQL，极轻 */
export function healthSnapshot(db, { uptimeMs } = {}) {
  const g = (sql, ...p) => db.prepare(sql).get(...p)
  const tiers = {}
  for (const r of db.prepare("SELECT COALESCE(tier,'dynamic') t, COUNT(*) n FROM items WHERE status!='archived' GROUP BY tier").all()) tiers[r.t] = r.n
  const imp = {}
  for (const r of db.prepare("SELECT importance i, COUNT(*) n FROM items GROUP BY importance").all()) imp[r.i] = r.n
  const withDate = g("SELECT COUNT(*) c FROM items WHERE status!='archived' AND (body LIKE '%2026-%' OR title LIKE '%2026-%')").c
  const total = g("SELECT COUNT(*) c FROM items WHERE status!='archived'").c
  const linked = (() => { try { return g("SELECT COUNT(*) c FROM links").c } catch { return 0 } })()
  return {
    uptimeHours: uptimeMs ? +(uptimeMs / HOUR).toFixed(2) : null,
    total, tiers, importance: imp,
    withDatePct: total ? +(withDate / total * 100).toFixed(1) : 0,
    links: linked,
  }
}

/**
 * ② 聚类 → 建 same_cluster 链接（纯算法）
 * ⚠️ 只处理 boundary 之后的「新条目」＋ 慢道追认的存量，不每轮全库重算。
 */
export function clusterAndLink(db, { boundary, backfill = 0, cfg = {}, now = Date.now(), cursor = 0 } = {}) {
  // ⭐⭐ 2026-11-03 用户定，推翻 11-01 的「全量池」写法：**聚类的原料只从缓冲区取**。
  //    缓冲区 ＝ 实时热度已掉到 sinkPct(30%) 以下、还没消化的条目。
  //    静态层（hot/cold）是**消化完的产物**，绝不许翻出来重新聚类命名。
  //
  //    ⚠️ 这条不是优化，是修一个打错靶的 bug（2026-11-03 实测）：
  //       旧池子 `status!='archived'` 含静态层，而聚类靠 `bg(title)`；
  //       竞争档 2465 条**一条标题都没有**（规则明写：竞争档不写标题），
  //       静态层 398 条**全有标题** ⇒ 旧实现结构上只能聚出静态层的簇，
  //       等于每次都在催"命名"已经咽下去的东西。用户原话：「哪有东西吃下去消化完又吐出来的」。
  //
  //    ⭐ 顺带解决"竞争档没标题怎么聚"——用户给了判据：
  //       「同一类事情只要一直没去管都会同一批进到缓冲区，相当于已经帮你分类好了」。
  //       ⇒ 先按 **工作区 × 事件类别** 分桶（这就是"哪类事"），
  //         桶内再用正文相似度细分（防止一个桶把不相干的事硬撮一堆）。
  const c = { ...DEFAULTS, ...cfg }
  // ⚠️⚠️ 2026-11-09 修：这里原来也写 `COALESCE(h.heat_pct,0) < sinkPct`，
  //    读的是 heat 表里**上次结算存的静态值**（2026-11-09 实测全库最小 40，一条 <30 都没有）
  //    ⇒ 聚类池**恒为空**，整条夜间聚类+命名链路一直在空转，而且不报错。
  //    缓冲区真正的判据是 lifecycle.realtimeSunk()（decayedPct 算的实时值，与 scan() 同源）。
  //    原来那套 SQL 还漏了 `event_kind` 过滤（会把静态层捞回来重新命名＝"吃下去又吐出来"），
  //    realtimeSunk 默认 poolOnly=true 正好堵住这个。
  //    ⚠️ 用 indexed_at 判 fresh 的那句要保持能用 ⇒ 这里补回 indexed_at。
  const pool = realtimeSunk(db, { sinkPct: c.sinkPct, now }).map(r => ({
    id: r.id, title: r.title, body: r.body, category: r.category,
    indexed_at: r.indexed_at ?? null,
    ws: r.workspace, ek: r.kind,
  }))
  const fresh = pool.filter(r => (r.indexed_at || 0) > boundary)
  const freshCount = fresh.length

  // 用来聚类的文字：有标题用标题（静态层遗留），没标题用正文首段（竞争档）
  const head = (r) => {
    const t = String(r.title || '').trim()
    if (t) return t
    return String(r.body || '').replace(/\s+/g, ' ').trim().slice(0, 80)
  }

  // 先按「工作区 × 事件类别」分桶 —— 用户说的"天然分类"
  const byBucket = new Map()
  for (const r of pool) {
    const key = `${r.ws}\u0000${r.ek}`
    if (!byBucket.has(key)) byBucket.set(key, { ws: r.ws, ek: r.ek, items: [] })
    byBucket.get(key).items.push(r)
  }

  // 桶内再按相似度聚类（bigram Jaccard，单链接）
  const clusters = []
  for (const bk of byBucket.values()) {
    const local = []
    for (const r of bk.items) {
      const g = bg(head(r))
      let hit = null
      for (const cl of local) if (jac(g, cl.g) >= c.clusterSim) { hit = cl; break }
      if (hit) hit.items.push(r)
      else local.push({ g, items: [r] })
    }
    for (const cl of local) {
      if (cl.items.length < c.clusterMin) continue
      clusters.push({
        category: bk.ek ? `${bk.ws}/${bk.ek}` : (cl.items[0].category || bk.ws),
        bucket: { workspace: bk.ws || null, kind: bk.ek || null },
        items: cl.items,
      })
    }
  }

  // 建链：簇内两两相连（上限 clusterMax）
  let linked = 0
  const ins = db.prepare("INSERT OR IGNORE INTO links (src, dst, kind, created_at) VALUES (?, ?, 'same_cluster', ?)")
  db.exec('BEGIN IMMEDIATE')
  try {
    for (const cl of clusters) {
      const ids = cl.items.map(x => x.id).slice(0, c.clusterMax)
      for (let i = 0; i < ids.length; i++) {
        for (let j = i + 1; j < ids.length; j++) {
          linked += Number(ins.run(ids[i], ids[j], now).changes || 0)
          linked += Number(ins.run(ids[j], ids[i], now).changes || 0)
        }
      }
    }
    db.exec('COMMIT')
  } catch (e) { db.exec('ROLLBACK'); throw e }

  return {
    freshCount, scanned: pool.length,
    // ⚠️ 2026-11-02 19:05：原来这里把配置值 backfill(=100) 原样回显，
    //    看着像「每轮追认了 100 条存量」，其实没有按游标追 —— 是假账。
    //    改成如实报「本轮实际扫过多少条」（全量聚类，扫的就是全池）。
    backfilled: pool.length,
    nextCursor: cursor,
    clusters: clusters.map(x => ({
      category: x.category, bucket: x.bucket,
      count: x.items.length, ids: x.items.map(i => i.id),
    })),
    linksAdded: linked,
    // ⭐ 2026-11-03：名字从 needsNaming 改成 pendingClusters —— 这些簇**是从缓冲区捞出来的、
    //    等着消化的原料**，不是"等着给静态层命名"。改了名是为了让读代码的人不再按旧意思理解。
    needsNaming: clusters.length,
    pendingClusters: clusters.length,
  }
}

/**
 * ③ 抽查静态层（hot / cold）＋ 保活（7.6.3 ＋ 2026-11-02 用户「随机给一些记忆保活」）
 *
 * 📌 **tier 的真实语义**（D1→D3，别按字面误解）：
 *    动态层(59) ─D1 80小时没见─▶ 缓冲区 buffer(24) ─D2 满/168场─▶ 静态热 hot(374) ─D3─▶ 静态冷 cold(0)
 *    ⇒ `hot` 不是「热门的活跃条目」，是**静态热**；`cold` 是**静态冷**。
 *    做梦要回头看的是**已经沉下去的静态层**（hot/cold），不是中转站 buffer。
 *
 * ⚠️ 2026-11-02 19:22 改回来了：19:05 我曾把这里改成 `= 'buffer'`，
 *    理由是「cold 不存在、hot 只是热的普通知识」——**那个理由是我把 tier 语义理解错了**。
 *    buffer 归 D2 管（攒满/168 场归档进 hot），做梦插进去只会放生真正的静态层。
 *
 * ⭐ 三处保留的改进（这几条跟层级无关，是真问题）：
 *   ① **池内随机**：候选按「最久没被看见」排好取前 top×4，再在候选内部随机抽。
 *      全库随机抽会抽到无关紧要的，固定顺序抽又永远盯同一批。
 *   ② **主排序键用 seen**（最久未见优先），importance 只做同分次序。
 *      用 importance 当主键的话，高 importance 的每轮被抽中、每轮被保活，
 *      底下永远轮不到 —— 保活要的是轮换，不是反复照顾尖子。
 *   ③ **抽多少跟池子挂钩**（pool/3）：池子 24 条时抽 20 条等于每轮全刷一遍。
 *
 * ⚠️⚠️ 2026-11-19 修（实测抓到的 starvation，比 B5 更严重）：
 *    原来排序是 `CASE WHEN seen IS NULL OR seen <= 0 THEN 1 ELSE 0 END ASC`
 *    ⇒ **`seen` 为空的排在最后**。而 `seen` 一旦有了正数就永远不会回到 NULL，
 *    于是"没有 seen 的那批"**永久排在任何有 seen 的后面**，一条都抽不到。
 *
 *    实测（生产库，2026-11-19 17:47）：
 *      静态池 2577 条，其中 **2236 条 `seen_uptime_ms IS NULL`（86.8%）**、
 *      有有效 seen 的只有 341 条；照抄这条 SQL 取前 80 名，**80 条全是有 seen 的**。
 *      而 2236 条里 importance=5 的就有：`core.md 常驻注入`、`Marvis`、`微信通道`、
 *      `技术资产`、`桌面端账本` —— 恰恰是最该被定期复核的那批。
 *
 *    为什么会这样：`initSeen`（lifecycle.mjs）插 heat 行时只给
 *    `heat_pct/last_review/review_cnt/hits`，**不写 `seen_uptime_ms`** ⇒ 凡是被它补出来的行
 *    这一列都是 NULL。而只有 nightly 的保活和 reinforce 会写这一列。
 *    ⇒ 补出来的那批永远进不了抽样池，也就永远不会被保活 —— 死循环。
 *
 *    ⚠️⚠️ 第一版修法（把 NULL 映射成 0 排最前）**是错的，会造出反向饥饿**：
 *        NULL 组有 2236 条，永远占满 `top*4` 那 80 个候选名额，
 *        341 条有 seen 的在接下来 100 多轮里一条都抽不到 —— 只是把饥饿换了一边。
 *
 *    ⇒ 正解是**两路各取一半，互不挤占**：
 *        A 路（从没被看见过）：按 importance DESC, indexed_at ASC
 *            —— 它们没有任何"上次看见"的痕迹，importance 高、入库早的先看
 *        B 路（看见过）：按 seen ASC —— 就是原来那条"最久未见优先"
 *        两路各取 `top*2` 条合成候选池，再池内随机、按池子 1/3 抽。
 *    ⚠️ 收敛性：抽中就会保活写上一个正数 seen ⇒ 下一轮从 A 路挪到 B 路。
 *      所以 A 路的积压会持续下降，不会永久霸占一半名额。
 *    ⚠️ 负数是脏老数据（实测 min ≈ −257,226,635），归到 A 路一起当"未知/极老"。
 */
export function sampleCold(db, { uptimeMs, top = 20 } = {}) {
  // 每路各取一半（再 ×2 给池内随机留空间）—— 两路**配额相等**是关键，
  // 谁都不许独占候选池，否则就是换一种饥饿。
  const perLane = Math.max(top * 2, 1)
  const pool = db.prepare(`
    SELECT * FROM (
      SELECT i.id, i.title, i.importance, i.tier, h.seen_uptime_ms AS seen
      FROM items i LEFT JOIN heat h ON h.item_id = i.id
      WHERE i.status != 'archived' AND COALESCE(i.tier,'dynamic') IN ('hot','cold')
        AND (h.seen_uptime_ms IS NULL OR h.seen_uptime_ms <= 0)
      ORDER BY i.importance DESC, COALESCE(i.indexed_at, 0) ASC
      LIMIT ?
    )
    UNION ALL
    SELECT * FROM (
      SELECT i.id, i.title, i.importance, i.tier, h.seen_uptime_ms AS seen
      FROM items i JOIN heat h ON h.item_id = i.id
      WHERE i.status != 'archived' AND COALESCE(i.tier,'dynamic') IN ('hot','cold')
        AND h.seen_uptime_ms > 0
      ORDER BY h.seen_uptime_ms ASC, i.importance DESC
      LIMIT ?
    )
  `).all(perLane, perLane)
  // Fisher–Yates，只打乱候选池
  for (let i = pool.length - 1; i > 0; i--) {
    const j = Math.floor(Math.random() * (i + 1))
    const t = pool[i]; pool[i] = pool[j]; pool[j] = t
  }
  // 抽多少条跟池子大小挂钩：池子只有 24 条时抽 20 条等于每轮几乎全刷一遍，
  // 保活就变成了「反复照顾同一批」。按 1/3 抽，三轮覆盖一轮。
  const n = Math.min(top, Math.max(1, Math.floor(pool.length / 3)))
  return pool.slice(0, n).map(r => ({
    id: r.id, title: r.title, importance: r.importance, tier: r.tier,
    // ⚠️ 2026-11-19 加：**把原始 seen 也交出去**。
    //    原来只给 idleHours，而 idleHours 在 `uptimeMs` 没传时恒为 null ⇒
    //    调用方分不出"从没被看见过"（seen 是 NULL）和"见过但没算里程"。
    //    实测代价：写测试时想验"两路都在轮换"，因为返回值里没有 seen，
    //    只能拿 `seen == null` 判分组 ⇒ 所有条目都被当成 A 组，B 组命中恒 0（假红）。
    //    这个字段本身也是抽样语义的一部分（"这条多久没见了"），不该藏起来。
    seen: r.seen == null ? null : Number(r.seen),
    // seen 为负是脏老数据（实测 min ≈ −257,226,635）⇒ 当未知，不报假的小时数
    idleHours: (uptimeMs && r.seen != null && Number(r.seen) >= 0 && uptimeMs >= Number(r.seen))
      ? Math.round((uptimeMs - Number(r.seen)) / HOUR) : null,
  }))
}

/**
 * 把「这一轮抽到了哪些」写进 `heat.seen_uptime_ms` —— 也就是**保活**。
 *
 * ⚠️ 为什么抽成独立函数（2026-11-19 实撞）：这段原来只写在 `runOnce` 里，
 *    而 `dreamCandidates` 走的是**另一条调用路**（index.mjs 的 tick 里先跑 nightly、
 *    把名单用 `preSampled` 传过去）。一旦 nightly 本轮没跑（闸门没开），
 *    dream 就自己调 `sampleCold` 抽一批 —— 而**抽完没人保活** ⇒ `seen` 一个都不写。
 *    后果是 A 路（`seen IS NULL` 那 2227 条）永远停在同一批前 40 条：
 *    排序按 `importance DESC, indexed_at ASC` 是**固定的**，抽完又没写 seen，
 *    下一轮还是同一批 ⇒ 实测连续 4 批候选里有 9~10 条来自同一组 id。
 *    ⇒ 抽到谁就得记一笔，否则「最久没见优先」这条判据永远不前进。
 *
 * ⚠️ 只刷新 `seen_uptime_ms`，不动 stability / difficulty / review_cnt / hits ——
 *    保活是"看过了"，不是"用过了"，不该污染热度与命中率。
 *
 * @returns {number} 真的变了几行（同值的行不算，方便调用方如实报数）
 */
export function markSampled(db, ids, uptimeMs) {
  const list = (Array.isArray(ids) ? ids : []).map(Number).filter(Number.isFinite)
  if (!list.length || !(Number(uptimeMs) > 0)) return 0
  const up = db.prepare(
    'INSERT INTO heat (item_id, seen_uptime_ms) VALUES (?, ?) ' +
    'ON CONFLICT(item_id) DO UPDATE SET seen_uptime_ms = excluded.seen_uptime_ms ' +
    // ⚠️ 2026-11-02 19:11：加这个 WHERE，changes 才等于「真的变了几行」。
    //    不加的话，抽到刚保活过的条目也各算 1 次 —— 实测第二轮 keptAlive 报 8，
    //    实际只有 5 条的值变了（另 3 条本来就是当前里程）。
    'WHERE heat.seen_uptime_ms IS NOT excluded.seen_uptime_ms'
  )
  let changed = 0
  for (const id of list) changed += Number(up.run(id, Number(uptimeMs)).changes || 0)
  return changed
}

/** 完整跑一轮（幂等：同批输入第二次 0 产出） */
export function runOnce(db, { uptimeMs = 0, cfg = {}, dry = false, now = Date.now(), force = false } = {}) {
  const c = { ...DEFAULTS, ...cfg }
  ensureJobs(db)
  const gate = shouldRun(db, { uptimeMs, cfg, now })
  // ⚠️ force 只给手动触发用：gate 说不该跑也照跑（否则手动测都没法测）

  // 首次只设边界：不处理任何存量，避免第一天全量重算
  if (gate.firstRun) {
    const r = { first: true, boundary: gate.boundary, snapshot: healthSnapshot(db, { uptimeMs }) }
    if (!dry) {
      db.prepare("INSERT INTO jobs (name, status, started_at, finished_at, cursor, input_hash, result, note) VALUES ('nightly','done',?,?,?,?,?,?)")
        .run(now, now, '0', 'first-run', JSON.stringify({ first: true, boundary: gate.boundary }), '首次：只设边界')
    }
    return { ok: true, ran: true, why: gate.why, ...r, produced: 0 }
  }

  if (!gate.run && !force) return { ok: true, ran: false, why: gate.why, produced: 0 }
  if (!gate.run && force) gate.why = `手动强制（原判据：${gate.why}）`

  // 幂等：同批输入只跑一次
  const inputHash = hashIds([gate.boundary, gate.newCount])
  const dup = db.prepare("SELECT id FROM jobs WHERE name='nightly' AND status='done' AND input_hash=? LIMIT 1").get(inputHash)
  if (dup) return { ok: true, ran: false, why: `同批输入已跑过（job #${dup.id}），本次 0 产出`, produced: 0, idempotentSkip: true }

  const jid = dry ? null : Number(db.prepare("INSERT INTO jobs (name, status, started_at, input_hash) VALUES ('nightly','running',?,?)").run(now, inputHash).lastInsertRowid)

  try {
    const snap = healthSnapshot(db, { uptimeMs })
    let cursor = 0
    try {
      const lastJob = db.prepare("SELECT cursor FROM jobs WHERE name='nightly' AND status='done' ORDER BY id DESC LIMIT 1").get()
      const n = Number(lastJob?.cursor)
      if (Number.isFinite(n)) cursor = n
    } catch (e) { /* ignore */ }
    const cl = clusterAndLink(db, { boundary: gate.boundary, backfill: c.backfillPerRun, cfg, now, cursor })
    const cold = sampleCold(db, { uptimeMs, top: c.sampleTop })
    // ⭐ 2026-11-02 19:05 加：抽样之后**标记已看** —— 这才是「保活」。
    //    不标记的话下一轮还会抽到同一批（旧实现就是这样，永远盯着固定前 20 条）。
    //    只刷新 seen_uptime_ms（＝最近一次被看见的里程），不动 stability / difficulty，
    //    所以不会污染检索的分数。
    let keptAlive = 0
    if (!dry && cold.length && uptimeMs > 0) {
      try { keptAlive = markSampled(db, cold.map((r) => r.id), uptimeMs) } catch { /* 保活失败不拖垮整理，下一轮再来 */ }
    }
    const produced = cl.linksAdded + keptAlive
    const result = { snapshot: snap, clusters: cl.clusters.length, linksAdded: cl.linksAdded, needsNaming: cl.needsNaming, sampleCold: cold.length, keptAlive, backfilled: cl.backfilled, nextCursor: cl.nextCursor }

    if (!dry && jid) {
      db.prepare("UPDATE jobs SET status='done', finished_at=?, result=?, note=?, cursor=? WHERE id=?")
        .run(Date.now(), JSON.stringify(result), gate.why, String(cl.nextCursor), jid)
    }
    // ⚠️ 2026-11-19 加 `sampleColdIds`（B5）：**本轮真抽出来的完整 id 名单**。
    //
    //    为什么不能只给 `sampleColdList`（那个截断到 10 条）：做梦那条路要**复用这批人**，
    //    而"先跑完 nightly 再自己调一次 sampleCold"是错的 —— 此刻 seen 已经被推过，
    //    重抽拿到的是**下一批最久没看见的**，不是刚才那批。那等于换了一批料，B5 没修好。
    //    ⇒ 名单在抽完的地方就地记下，让调用方直接拿。
    const sampleColdIds = cold.map((r) => Number(r.id))
    return { ok: true, ran: true, why: gate.why, jobId: jid, ...result, sampleColdList: cold.slice(0, 10), sampleColdIds, produced }
  } catch (e) {
    if (!dry && jid) db.prepare("UPDATE jobs SET status='failed', finished_at=?, note=? WHERE id=?").run(Date.now(), String(e.message).slice(0, 300), jid)
    throw e
  }
}

export default { DEFAULTS, ensureJobs, shouldRun, healthSnapshot, clusterAndLink, sampleCold, markSampled, runOnce }