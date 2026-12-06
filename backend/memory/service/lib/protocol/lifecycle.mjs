// 沉降机制（2026-11-01 定稿：指数衰减 + 命中回血）
//
// ⭐ 为什么不是 FSRS：FSRS 是按**闪卡主动回忆**标定的（测试效应），答对一次稳定性
//    能翻十几倍。我们这个场景只是"读了一遍/扫了一眼"（重读效应），拿闪卡的尺子
//    量出来就是"看一次永乐大典能背一年"（实测看一次正文 S 从 2.3 天涨到 59 天）。
//
// ⭐ 采用业界做 AI 记忆的通行结构（三家口径一致）：
//    指数衰减 ＋ 命中回血 ＋ 低于阈值才沉
//    · Stanford Generative Agents（Park et al. 2023, arXiv:2304.03442）recency = 0.995^小时
//    · 常见实现 freshness = exp(−天数/30)
//    · Ebbinghaus S(t)=S₀·e^(−λt)，半衰期按领域 1~30 天
//
// ⭐ 用户 2026-11-01 定的三条：
//    ① **慢慢掉，不是到点跳**：热度连续衰减，tier 只是跟着热度贴的标签；
//    ② **只算有效时间**：t 用「有效小时」——events 里有记录的那个小时才算一小时，
//       一天里挂机的十几个小时不算（用户：「我们不是天，我们是有效时间」）；
//    ③ **同会话重复看不叠加**：30 分钟内反复看只算一次；热度封顶 110，
//       看得再多也只能回到上限，不可能无限涨。

const DAY_MS = 86400 * 1000
const MIN_MS = 60 * 1000

export const DEFAULTS = {
  // ⚠️ 单位是**有效小时**，不是天（用户 2026-11-01：「我们不是天，我们是有效时间」）。
  //    一天里 events 有记录的那几个小时才算数，挂机的那十几个小时不算。
  //    按日均 5 个有效小时算，掉到 30% 要 156 小时 ≈ 31 天；
  //    按日均 11.4 小时算 ≈ 14 天 —— 正好落在「半个月到一个月」。
  halfLifeHours: 90,      // 半衰期（有效小时）
  sinkPct: 30,            // < 30% ⇒ dynamic → buffer
  hotPct: 15,             // < 15% ⇒ buffer → hot
  coldPct: 5,             // < 5%  ⇒ hot → cold
  coldImportanceMax: 2,   // 重要度高的不许进冷
  healRatio: { 1: 0.8, 2: 1.0, 3: 1.1 },  // 命中回血：补回缺口的比例（>1 再多给一点）
  runCap: 6,              // 一次最多改几条 tier
  sameSessionMin: 30,     // 同一场会话的近似窗口（分钟）
  initPct: 100,           // 入库时的初始热度
  basePct: 100,           // 「满热度」的基准：缺口按它算
  maxPct: 110,            // 热度上限（看正文可以多给到 110，多出来的那截会多撑几天）
  // ⭐ 2026-11-03 用户定：攒够这么多条**实时热度 < sinkPct** ⇒ 后端写一张提炼纸条
  //    （data/refine-note.json），插件把它当 context 递到我眼前，让我开子代理去整理提炼。
  //    为什么数实时热度而不是数 tier='buffer'/'hot'：tier 是上一小时沉降贴的标签，
  //    而且 10-31/11-01 按旧口径进去的 373 条现在 heat_pct 全是 100（实测），
  //    拿 tier 当判据＝盯着一批根本不该动的老账。条数掉回阈值以下，纸条自动撤掉。
  refineNoteCount: 100,
  // ⭐ 2026-11-03 用户开闸：`paused` true → false，沉降正式开始落库。
  //    （2026-11-02 20:33 原本是「先别让那 1729 条被淘汰、先让分层在真实使用里拉开」。
  //      用户 11-03 原话：「竞争档里面东西太多了，沉下去就下去吧」「你现在可以把沉降开起来了」。
  //      先沉的会是按工作区给的差异化初值最低的那批，不是「没人搜的」那批 —— 已知，接受。）
  //    true = scan 照跑、照算，但**不落库**（一条 tier 都不动），只报「本该移动多少条」。
  paused: false,
}

// ---- 有效天：只在「这一天真的有人干活」时才往前走 ----

/** 所有「有效小时」的零点（毫秒），升序。判据＝events 里那一小时有记录 */
export function activeHourMarks(db) {
  let rows = []
  try {
    rows = db.prepare(`
      SELECT DISTINCT strftime('%Y-%m-%d %H', ts / 1000, 'unixepoch', 'localtime') AS h
      FROM events ORDER BY h
    `).all()
  } catch { return [] }
  return rows
    .map((r) => new Date(r.h.replace(' ', 'T') + ':00:00').getTime())
    .filter(Number.isFinite)
}

/** 从 fromMs 到 toMs 之间过了几个「有效小时」（二分；marks 已升序） */
export function effectiveHoursBetween(marks, fromMs, toMs) {
  if (!marks.length) return 0
  const from = Number(fromMs) || 0
  const to = Number(toMs) || 0
  if (to <= from) return 0
  const upper = (x) => {
    let lo = 0, hi = marks.length
    while (lo < hi) { const mid = (lo + hi) >> 1; if (marks[mid] <= x) lo = mid + 1; else hi = mid }
    return lo
  }
  return Math.max(0, upper(to) - upper(from))
}

/** 热度衰减：h0 是上次结算时的热度，过了 hours 个有效小时之后还剩多少 */
export function decayedPct(h0, hours, { halfLifeHours = DEFAULTS.halfLifeHours } = {}) {
  const base = Number(h0)
  const v = Number.isFinite(base) ? base : DEFAULTS.initPct
  const h = Math.max(0, Number(hours) || 0)
  return v * Math.pow(0.5, h / halfLifeHours)
}

/**
 * ⭐⭐ 2026-11-09 新加：**按实时热度筛条目**——所有"谁在缓冲区里"的判据都走这一个函数。
 *
 * 为什么必须抽出来（这条是真 bug，不是重构）：
 *   `heat.heat_pct` 存的是**上次结算时的热度**，是个静态值，不会自己掉；
 *   而"在不在缓冲区"看的是 `decayedPct(heat_pct, 距上次结算过了几个有效小时)` 算出来的**实时值**。
 *   这两个量天差地别：2026-11-09 实测全库 heat_pct 最小 40（一条 <30 都没有），
 *   而同一时刻实时值 <30 的有 291 条 —— 全在缓冲区里躺着。
 *   ⇒ 凡是直接写 `COALESCE(h.heat_pct,0) < sinkPct` 的地方，**恒回 0 条**。
 *     `/buffer`（子代理的取料口）和 `nightly.clusterAndLink` 都踩了这个，
 *     表现是"纸条说该消化了，但一条料都拉不到"的死结。
 *
 * 判据与 scan() 逐字同源（sinkPct / halfLifeHours / pinned / status），
 * 区别只是它**不回传 tier、不改库**，纯粹回答"这条现在算不算凉了"。
 *
 * @param {object}  opts
 * @param {number}  opts.sinkPct   默认 30
 * @param {boolean} opts.poolOnly  true＝只要竞争档（event_kind 非空＝还没消化）；默认 true
 * @param {boolean} opts.activeOnly true＝只要 status='active'；默认 true
 *   ⚠️ superseded 的意思是「已被消化取代」，**不能再回到缓冲区**——
 *      否则消化完的原料会立刻"沉回来"，纸条永远撤不掉（2026-11-09 实测踩到：
 *      291 条刚消化完标了 superseded，realtimeSunk 又把它们全捞回来）。
 *      archived 同理（逻辑上 status!='active' 就排除）。原 /buffer 的明细段只写
 *      `status != 'archived'`、分组段才写 `= 'active'`，两段自相矛盾，这里统一成 active。
 * @returns {Array<{id,workspace,kind,title,body,category,event_at,heat,status,tier}>} 按 heat 升序（最凉的在前）
 */
export function realtimeSunk(db, { now = Date.now(), sinkPct = DEFAULTS.sinkPct, halfLifeHours = DEFAULTS.halfLifeHours, poolOnly = true, activeOnly = true } = {}) {
  const marks = activeHourMarks(db)
  const rows = db.prepare(`
    SELECT i.id, i.status, i.pinned, i.tier, i.importance, i.title, i.body, i.category, i.event_at,
           i.indexed_at,
           COALESCE(i.workspace_key,'') AS workspace, COALESCE(i.event_kind,'') AS kind,
           h.heat_pct AS pct, h.last_review AS lr
      FROM items i LEFT JOIN heat h ON h.item_id = i.id
     WHERE i.status != 'archived'
       AND COALESCE(i.pinned,0) <> 1
       AND COALESCE(i.domain,'memory') = 'memory'
  `).all()

  const out = []
  for (const r of rows) {
    if (activeOnly && r.status !== 'active') continue
    // ⚠️ poolOnly 必须在 SQL 外判：event_kind 为空是"静态层"（已消化），
    //    把它当待消化原料就是"吃下去又吐出来"（用户 2026-11-03 原话）。
    if (poolOnly && !r.kind) continue
    const hours = effectiveHoursBetween(marks, r.lr || 0, now)
    const pct = decayedPct(r.pct, hours, { halfLifeHours })
    if (pct >= sinkPct) continue
    out.push({
      id: r.id, workspace: r.workspace, kind: r.kind, title: r.title || '', body: r.body,
      category: r.category, event_at: r.event_at, indexed_at: r.indexed_at, status: r.status, tier: r.tier,
      heat: Math.round(pct * 10) / 10, hours,
    })
  }
  out.sort((a, b) => a.heat - b.heat)
  return out
}

// ---- 库操作 ----

function ensureHeatRow(db, itemId, now) {
  // heat.item_id 是主键：行已存在时必须 IGNORE，否则 UNIQUE 冲突
  db.prepare(`INSERT OR IGNORE INTO heat (item_id, heat_pct, last_review, review_cnt, hits) VALUES (?,?,?,0,0)`)
    .run(itemId, DEFAULTS.initPct, now)
}

/** 补 heat 行；给还没有热度的条目设初值 100 */
export function initSeen(db, { now = Date.now(), cfg = {} } = {}) {
  const c = { ...DEFAULTS, ...cfg }
  const ins = db.prepare(`
    INSERT INTO heat (item_id, heat_pct, last_review, review_cnt, hits)
    SELECT i.id, ?, COALESCE(i.indexed_at, ?), 0, 0
    FROM items i LEFT JOIN heat h ON h.item_id = i.id
    WHERE h.item_id IS NULL
  `).run(c.initPct, now)

  const seeded = db.prepare(`
    UPDATE heat SET heat_pct = ?, last_review = COALESCE(last_review, ?)
    WHERE heat_pct IS NULL
      AND item_id IN (SELECT id FROM items WHERE status != 'archived')
  `).run(c.initPct, now)

  return { inserted: Number(ins.changes || 0), seeded: Number(seeded.changes || 0) }
}

/** 全部重置成满热度（一次性维护操作） */
export function reseed(db, { now = Date.now(), cfg = {} } = {}) {
  const c = { ...DEFAULTS, ...cfg }
  const cleared = db.prepare(`
    UPDATE heat SET heat_pct = ?, last_review = (SELECT indexed_at FROM items WHERE items.id = heat.item_id),
                    review_cnt = 0, hits = 0
    WHERE item_id IN (SELECT id FROM items WHERE status != 'archived')
  `).run(c.initPct)
  const r = initSeen(db, { now, cfg })
  return { cleared: Number(cleared.changes || 0), ...r }
}

/** 扫描：按当前热度算出该往哪一档走，**不改库** */
export function scan(db, { now = Date.now(), cfg = {} } = {}) {
  const c = { ...DEFAULTS, ...cfg }
  const marks = activeHourMarks(db)
  const rows = db.prepare(`
    SELECT i.id, i.title, i.pinned, i.importance, i.tier, i.status, i.event_kind,
           COALESCE(i.domain,'memory') AS domain,
           h.heat_pct AS pct, h.last_review AS lr
    FROM items i LEFT JOIN heat h ON h.item_id = i.id
    WHERE i.status != 'archived'
  `).all()

  const want = { dynamic: [], buffer: [], hot: [], cold: [] }
  const pcts = []          // 全量热度，用来算分布散度（判断「分层拉开了没有」）
  const stats = { total: rows.length, dynamic: 0, buffer: 0, hot: 0, cold: 0, minPct: 100, maxHours: 0, belowSink: 0 }

  for (const r of rows) {
    const hours = effectiveHoursBetween(marks, r.lr || 0, now)
    const pct = decayedPct(r.pct, hours, c)
    if (pct < stats.minPct) stats.minPct = pct
    pcts.push(pct)
    if (hours > stats.maxHours) stats.maxHours = hours
    stats[r.tier || 'dynamic'] = (stats[r.tier || 'dynamic'] || 0) + 1
    // ⭐ 提炼纸条的分子：**实时**热度已掉到 sinkPct 以下、还在架上、还没消化过、且不是永久层。
    //    为什么不算 pinned：永久层是钉死的，永远不会「该被提炼」；算进去会把
    //    红线条目混进提炼任务包里（实测 pinned 的都在 low 区，一沉就误判）。
    //    ⚠️⚠️ 2026-11-09 补 event_kind 过滤：原来只写 `status==='active'`，
    //       把**静态层**也算进了 belowSink —— 而静态层永远不进缓冲区（见下面那段），
    //       ⇒ 一旦静态层凉下来，纸条会**永远报警**，但取料口一条也取不到。
    //       这跟同日修的 /buffer 恒 0 是同一个 bug 的两面：判据各写一套，必然走岔。
    //       现在 belowSink 与 realtimeSunk(poolOnly=true) 逐条对得上（test/buffer.test.mjs 钉死）。
    //    ⚠️ 同时补 domain 过滤：scan() 是全库扫（交接库物理分开、这里不会混进来），
    //       但 mem.db 里确实躺着一条 domain='handover' 的条目（#1978，历史遗留）。
    //       realtimeSunk 认 `domain='memory'`，两边不加同一个过滤就会差一条。
    if (pct < c.sinkPct && Number(r.pinned) !== 1 && r.status === 'active'
        && r.event_kind != null && String(r.event_kind) !== ''
        && String(r.domain || 'memory') === 'memory') stats.belowSink++

    // ⭐⭐ 2026-11-03 用户定：**缓冲区 ＝ 实时热度 < sinkPct(30%) 的条目**，这是定义。
    //    同一条判据下有两种条目，走向不同，别混：
    //      · 竞争档（`event_kind` 有值＝还没消化）：热度掉了才进 buffer；回血了就回 dynamic。
    //      · 静态层（`event_kind` 为空＝已经消化完）：它**永远不进 buffer** ——
    //        静态层是"放消化好的东西的地方"，再拿它当待消化原料就是"吃下去又吐出来"。
    //        它只在 hot / cold 之间按热度与重要度走。
    //
    //    ⚠️ 这条修的是一个真 bug（2026-11-03 实测）：旧 scan 只在 pct<30 时给 target，
    //       于是**热度 100% 却顶着 tier='buffer' 的 76 条永远出不去**（全是 2.0 迁移带来的旧标签），
    //       缓冲区里装的净是已经消化完的东西。现在两个方向都算，旧标签会被自动纠正。
    const imp = Number(r.importance || 3)
    const cur = r.tier || 'dynamic'
    const isPool = r.event_kind != null && String(r.event_kind) !== ''   // 竞争档＝未消化
    let target
    if (isPool) {
      // 竞争档：只有「热度带」这一维 —— 掉了进缓冲，回血了回动态
      target = pct < c.sinkPct ? 'buffer' : 'dynamic'
    } else {
      // 静态层：已消化，只在 hot / cold 之间走，**不碰 buffer**
      target = (pct < c.coldPct && imp <= c.coldImportanceMax) ? 'cold' : 'hot'
    }

    if (target && target !== cur && Number(r.pinned) !== 1) {
      want[target].push({ id: r.id, title: r.title, pct: Math.round(pct * 10) / 10, from: cur, to: target, hours })
    }
  }

  const cap = (arr) => [...arr].sort((a, b) => a.pct - b.pct).slice(0, c.runCap)
  return {
    toDynamic: cap(want.dynamic),
    toBuffer: cap(want.buffer),
    toHot: cap(want.hot),
    toCold: cap(want.cold),
    pcts,
    pending: { dynamic: want.dynamic.length, buffer: want.buffer.length, hot: want.hot.length, cold: want.cold.length },
    stats, activeHours: marks.length,
  }
}

/** 执行扫描结果（幂等） */
export function apply(db, plan) {
  const out = { toDynamic: 0, toBuffer: 0, toHot: 0, toCold: 0 }
  const setTier = db.prepare('UPDATE items SET tier = ? WHERE id = ? AND tier = ?')
  db.exec('BEGIN IMMEDIATE')
  try {
    for (const x of (plan.toDynamic || [])) out.toDynamic += Number(setTier.run('dynamic', x.id, x.from).changes || 0)
    for (const x of plan.toBuffer) out.toBuffer += Number(setTier.run('buffer', x.id, x.from).changes || 0)
    for (const x of plan.toHot) out.toHot += Number(setTier.run('hot', x.id, x.from).changes || 0)
    for (const x of plan.toCold) out.toCold += Number(setTier.run('cold', x.id, x.from).changes || 0)
    db.exec('COMMIT')
  } catch (e) { db.exec('ROLLBACK'); throw e }
  return out
}

/**
 * 被看见 ⇒ 回血。
 * depth：1＝扫到标题（一眼）／2＝看摘要／3＝读正文。
 * 回血＝补回缺口的 80% / 100% / 100%＋10 点，**封顶 100**（看再多也只能回满）。
 * 同一场会话（距上次不足 sameSessionMin 分钟）只刷新时间，不重复回血。
 *
 * ⭐ 2026-11-03 加 `healDelta`：**固定加点式回血**，给竞争档用。
 *    为什么需要它：池子条目的初值就是 40~90（按工作区给的差异化初值），
 *    而 depth=2 的默认回血是「补满到 100」——池子里任何一条被搜到一次就跳到 100，
 *    组内区分度当天就没了，等于把刚做好的初值清零。
 *    竞争档的「被搜到」也本就比 /find 的「被搜到」弱一档：
 *    它不是主动检索命中，而是「按工作区+类别翻到前 N 条」，一次翻 5 条，不算是「用上了」。
 *    ⇒ 传了 healDelta 就忽略 depth 比例，回血 = min(cap, max(cur, cur + healDelta))。
 *    不传时行为与以前**逐字节相同**（/find /recall /get /注入 四条老路的调用点都不传）。
 */
export function reinforce(db, itemId, depth, { now = Date.now(), cfg = {}, healDelta = null, bumpHits = true } = {}) {
  const c = { ...DEFAULTS, ...cfg }
  const d = Math.max(0, Math.min(3, Number(depth) || 0))
  if (d === 0) return { skipped: 'no-depth' }

  const it = db.prepare('SELECT tier, pinned, event_kind FROM items WHERE id = ?').get(itemId)
  if (!it) return { skipped: 'no-item' }
  ensureHeatRow(db, itemId, now)

  const h = db.prepare('SELECT heat_pct pct, last_review lr FROM heat WHERE item_id = ?').get(itemId)
  const gapMin = h.lr ? (now - Number(h.lr)) / MIN_MS : Infinity
  if (gapMin < c.sameSessionMin) {
    db.prepare('UPDATE heat SET last_review = ? WHERE item_id = ?').run(now, itemId)
    return { sameSession: true, gapMin: Math.round(gapMin) }
  }

  const marks = activeHourMarks(db)
  const hours = effectiveHoursBetween(marks, h.lr || 0, now)
  const cur = decayedPct(h.pct, hours, c)

  // 回血：看一眼补缺口的 80%；看摘要补满 100；看正文补满再多给到 110。
  // 只升不降（Math.max(cur, …)），所以反复看也不会把已经更高的热度压回去。
  const base = Number(c.basePct ?? 100)
  const cap = Number(c.maxPct ?? 110)
  let next
  if (healDelta != null) {
    // 竞争档专用：固定加一点，不补满（见函数头注释）。封顶仍是 maxPct。
    next = Math.min(cap, Math.max(cur, cur + Number(healDelta)))
  } else if (d === 1) next = cur + Math.max(0, base - cur) * Math.min(1, Number(c.healRatio?.[1] ?? 0.8))
  else if (d === 2) next = Math.max(cur, base)
  else next = Math.max(cur, cap)
  next = Math.min(cap, next)

  // ⚠️ bumpHits=false 时只改热度与时间，**不动 review_cnt / hits**：
  //    竞争档的 hits 由 pool.mjs 自己记（pool_hit 的分子），两处都加会一次搜记两次。
  if (bumpHits) {
    db.prepare(`
      UPDATE heat SET heat_pct = ?, last_review = ?, last_seen_depth = ?,
                      review_cnt = COALESCE(review_cnt,0) + 1, hits = COALESCE(hits,0) + 1
      WHERE item_id = ?
    `).run(next, now, d, itemId)
  } else {
    db.prepare(`
      UPDATE heat SET heat_pct = ?, last_review = ?, last_seen_depth = ?
      WHERE item_id = ?
    `).run(next, now, d, itemId)
  }

  // 升一层（永久档不动）
  // ⭐ 2026-11-03：静态层（event_kind 为空）是"消化完的成品"，只看不升级别——
  //    它只有 hot / cold 两档，且由 scan 按热度判；被看见了就把热度补回来即可。
  //    竞争档（event_kind 有值）才走这条"回血→往活跃方向升"的阶梯。
  let promoted = false
  const isPool = it.event_kind != null && String(it.event_kind) !== ''
  if (Number(it.pinned) !== 1 && isPool) {
    const up = { cold: 'hot', hot: 'buffer', buffer: 'dynamic' }[it.tier]
    if (up) {
      db.prepare('UPDATE items SET tier = ? WHERE id = ? AND tier = ?').run(up, itemId, it.tier)
      promoted = true
    }
  }
  return { depth: d, pctBefore: Math.round(cur * 10) / 10, pctAfter: Math.round(next * 10) / 10, elapsedHours: hours, promoted }
}

/** 定时入口：initSeen → scan → apply。热度自己随时间掉，这里只负责把标签跟上 */
export function tick(db, { now = Date.now(), cfg = {} } = {}) {
  const c = { ...DEFAULTS, ...cfg }
  const seeded = initSeen(db, { now, cfg })
  const plan = scan(db, { now, cfg })
  const hasWork = plan.toDynamic.length + plan.toBuffer.length + plan.toHot.length + plan.toCold.length > 0
  // ⭐ paused 时只算不落：plan 照出，tier 一条都不动。
  //    用途＝先让分层在真实使用里拉开，别拿 2.0 的旧热度把人往错的地方推。
  const moved = (!hasWork || c.paused)
    ? { toDynamic: 0, toBuffer: 0, toHot: 0, toCold: 0 }
    : apply(db, plan)

  // 热度分布：判断「分层拉开了没有」的判据。
  // 散度 = p90 − p10。挤在一起 ⇒ 小；前面 80 后面 10 几 ⇒ 大。
  let dist = null
  try {
    const arr = (plan.pcts || []).slice().sort((a, b) => a - b)
    if (arr.length) {
      const at = (q) => arr[Math.min(arr.length - 1, Math.max(0, Math.floor(q * (arr.length - 1))))]
      const p90 = Math.round(at(0.9) * 10) / 10
      const p50 = Math.round(at(0.5) * 10) / 10
      const p10 = Math.round(at(0.1) * 10) / 10
      dist = { p90, p50, p10, spread: Math.round((p90 - p10) * 10) / 10 }
    }
  } catch { /* 分布算不出来不影响主流程 */ }

  return {
    seeded,
    paused: c.paused === true,
    plan: {
      toDynamic: plan.toDynamic.length,
      toBuffer: plan.toBuffer.length, toHot: plan.toHot.length, toCold: plan.toCold.length,
      pending: plan.pending, minPct: Math.round(plan.stats.minPct * 10) / 10,
      activeHours: plan.activeHours, maxHours: plan.stats.maxHours,
      // ⭐ 提炼纸条的判据（2026-11-03）：实时热度已掉到 sinkPct 以下的活跃条目数。
      belowSink: plan.stats.belowSink, sinkPct: c.sinkPct, refineNoteCount: c.refineNoteCount,
      refineDue: plan.stats.belowSink >= c.refineNoteCount,
    },
    dist,
    moved,
  }
}

export default { DEFAULTS, activeHourMarks, effectiveHoursBetween, decayedPct, realtimeSunk, initSeen, reseed, scan, apply, reinforce, tick }