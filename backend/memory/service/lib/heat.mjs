// 热度：用 FSRS 的稳定性衰减模型给"记忆强度"打分
// ⚠️ 取舍（2026-10-31）：FSRS 本来是给"卡片复习"设计的（有 答对/答错 打分），
//    记忆库没有对错，只有"被读过/被用过"。所以**不用它的评分档位**，
//    只借它的思路：每次被使用 → 稳定性增加、难度略降；不使用时按稳定性衰减。
//    这样"常被读的记忆"排前面，"很久没碰的"自然沉下去。
import { createEmptyCard, fsrs, Rating } from 'ts-fsrs'

const f = fsrs({ enable_fuzz: false })

/** 读一次 = FSRS 里的 "Good" 复习一次 */
export function touchHeat(db, itemId, { rating = Rating.Good } = {}) {
  const row = db.prepare('SELECT * FROM heat WHERE item_id = ?').get(itemId)
  const now = new Date()
  if (!row) {
    const c = createEmptyCard(now)
    db.prepare('INSERT INTO heat (item_id, stability, difficulty, last_review, review_cnt, hits) VALUES (?,?,?,?,?,?)')
      .run(itemId, c.stability, c.difficulty, now.getTime(), 1, 1)
    return { created: true }
  }
  // 用现有状态作为"上次复习后的卡片"再复习一次
  const card = {
    due: new Date(row.last_review || now.getTime()),
    stability: row.stability || 0,
    difficulty: row.difficulty || 0,
    elapsed_days: 0,
    scheduled_days: 0,
    reps: row.review_cnt || 0,
    lapses: 0,
    state: row.review_cnt > 0 ? 2 : 0,   // 0=New 1=Learning 2=Review
    last_review: row.last_review ? new Date(row.last_review) : undefined,
  }
  let next
  try {
    next = f.next(card, now, rating).card
  } catch (e) {
    // 状态不合法就重置（宁可丢掉旧热度，也别让接口崩）
    const c = createEmptyCard(now)
    db.prepare('UPDATE heat SET stability=?, difficulty=?, last_review=?, review_cnt=?, hits=? WHERE item_id=?')
      .run(c.stability, c.difficulty, now.getTime(), (row.review_cnt || 0) + 1, (row.hits || 0) + 1, itemId)
    return { reset: true, why: String(e.message).slice(0, 80) }
  }
  db.prepare('UPDATE heat SET stability=?, difficulty=?, last_review=?, review_cnt=?, hits=? WHERE item_id=?')
    .run(next.stability, next.difficulty, now.getTime(), (row.review_cnt || 0) + 1, (row.hits || 0) + 1, itemId)
  return { stability: next.stability, difficulty: next.difficulty }
}

/**
 * 记忆强度分（0~1）：稳定性越高分越高；距上次复习越久，衰减越多。
 * ⚠️ 尺度换算（2026-10-31 实测后调）：FSRS 的「稳定度」单位是**天**，但它给的是
 *    "每天复习一次的卡片"的量级 —— 读 3 次也只有 2.31 天。跟"记忆被用过"不是一个尺度。
 *    所以这里把稳定度按 READ_SCALE 放大再映射，让"读过几次"能立刻看出差别。
 */
export const READ_SCALE = 12   // 稳定度 × 12 后再映射（读 3 次 ≈ 28，分 ≈ 0.6）

export function heatScore(row) {
  if (!row || !row.stability) return 0
  const S = (row.stability || 0) * READ_SCALE
  const base = 1 - Math.exp(-S / 30)    // 放大后稳定 30 ≈ 0.63，稳定 90 ≈ 0.95
  let fresh = 1
  if (row.last_review) {
    const days = (Date.now() - Number(row.last_review)) / 86400000
    fresh = Math.exp(-days / 180)       // 半年没碰分数打折
  }
  return base * fresh
}

/** 全库热度排行（用来自检 + 给 GUI 用）—— ⭐ 两个维度分开给，别混成一个"热度" */
export function heatRanking(db, limit = 20) {
  const rows = db.prepare(`
    SELECT h.item_id AS id, h.stability, h.difficulty, h.last_review, h.review_cnt, h.hits,
           i.title, i.category, i.status, i.read_count, i.read_at
    FROM heat h JOIN items i ON i.id = h.item_id
    WHERE i.status != 'archived'
    ORDER BY COALESCE(i.read_count,0) DESC, h.stability DESC
    LIMIT ?
  `).all(limit)
  return rows.map(r => ({
    id: r.id, title: r.title, category: r.category,
    // ① 被读过几次（简单计数，对应 2.0 的 recall_count）
    readTimes: r.review_cnt || 0,
    readCount: r.read_count || 0,
    lastRead: r.read_at ? new Date(Number(r.read_at)).toLocaleString('zh-CN', { hour12: false }) : null,
    // ② 记忆强度（FSRS 稳定性，读得越勤越难忘）
    stability: +(r.stability || 0).toFixed(2),
    difficulty: +(r.difficulty || 0).toFixed(2),
    strength: +heatScore(r).toFixed(4),
    // ③ 现在还记得的概率（遗忘曲线）—— ⚠️ 用原始 stability，不乘 READ_SCALE
    recallNow: r.stability ? retrievability(Number(r.stability), r.last_review ? (Date.now() - Number(r.last_review)) / 86400000 : 0) : null,
  }))
}

export function heatStats(db) {
  const r = db.prepare(`
    SELECT COUNT(*) AS total,
           SUM(CASE WHEN review_cnt > 0 THEN 1 ELSE 0 END) AS touched,
           AVG(stability) AS avgS,
           MAX(stability) AS maxS
    FROM heat
  `).get()
  return {
    total: r.total || 0,
    touched: r.touched || 0,
    untouched: (r.total || 0) - (r.touched || 0),
    avgStability: +(r.avgS || 0).toFixed(2),
    maxStability: +(r.maxS || 0).toFixed(2),
  }
}

// ───────────────────────── 遗忘曲线 ─────────────────────────
// ⭐ 直接调 ts-fsrs 的实现，**不自己推公式**。
//    FSRS-6 的遗忘曲线：R(t,S) = (1 + factor·t/S)^decay，其中 factor 由 decay 算出
//    （decay 默认 0.1542，factor = exp(ln(0.9)/decay) - 1）
//    ⇒ 公式在 `node_modules/ts-fsrs/dist/fsrs-6-*.mjs` 的 `forgetting_curve()` 里
//
// ⚠️ 踩过的坑：`f.retrievability(card, now)` 里 **elapsed_days 传参是无效的**，
//    它是拿 `card.last_review` 和 `now` 现算的（源码：`date_diff(now, last_review, "days")`）。
//    所以要么把 last_review 设成"上次读它的时间"，要么自己算天数再调底层 forgetting_curve。

/** 用 ts-fsrs 算「隔了 elapsedDays 天，还记得的概率」 */
export function retrievability(stability, elapsedDays) {
  if (!stability || stability <= 0) return 0
  const f = fsrs({ enable_fuzz: false })
  const last = new Date(Date.now() - Math.max(0, elapsedDays) * 86400000)
  const card = {
    stability: Number(stability), difficulty: 5, state: 2, reps: 1, lapses: 0,
    scheduled_days: Math.max(1, Math.round(stability)),
    elapsed_days: Math.max(0, elapsedDays), due: new Date(), last_review: last,
  }
  try {
    return +Number(f.retrievability(card, new Date())).toFixed(4)
  } catch {
    return 0
  }
}

/**
 * 遗忘曲线全貌：当前还记得多少 + 未来几个时间点。
 * @param opts.days 要预测的天数（默认 1/7/30/90/180）
 *
 * ⚠️⚠️ 这里**绝不能乘 READ_SCALE**（我踩过）：READ_SCALE 是给 heatScore 调分数可见度用的，
 *     是人为放大；而遗忘曲线里的 stability 有**物理含义（天）**——含义是"这么多天后还记得 90%"。
 *     放大 12 倍后，读 9 次的条目算出半衰期 2500 天，明摆着不对。
 *     ⇒ 曲线只认原始 stability。
 */
export function forgettingCurve(row, { days = [1, 7, 30, 90, 180] } = {}) {
  if (!row || !row.stability) {
    return { known: false, note: '这条从没被读过，没有稳定性数据，算不出遗忘曲线' }
  }
  const stability = Number(row.stability)          // ⚠️ 原始值，不放大
  const last = row.last_review ? Number(row.last_review) : Date.now()
  const elapsed = Math.max(0, (Date.now() - last) / 86400000)
  const now = retrievability(stability, elapsed)
  const future = days.map(d => ({ afterDays: d, retrievability: retrievability(stability, elapsed + d) }))
  // 找到「掉到 50%」大概是第几天（二分，止于 3650 天）
  let lo = elapsed, hi = elapsed + 3650
  for (let i = 0; i < 40; i++) {
    const mid = (lo + hi) / 2
    if (retrievability(stability, mid) > 0.5) lo = mid
    else hi = mid
  }
  return {
    known: true,
    stabilityDays: +stability.toFixed(2),      // 稳定性：这几天后还记得 ~90%
    elapsedDays: +elapsed.toFixed(2),          // 距上次读已过几天
    now: +now.toFixed(4),                      // 现在还记得的概率
    halfLifeDays: +((lo + hi) / 2).toFixed(1), // 掉到 50% 大约要几天
    future,
    note: 'R(t) = (1 + factor·t/S)^decay，FSRS-6 原公式（不自己推）；S＝稳定性（天，未放大）',
  }
}
