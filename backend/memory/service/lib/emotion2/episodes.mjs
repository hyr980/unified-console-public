// 情绪片段队列：离散事件驱动，替代「一轮一个标量积分」。
//
// 为什么换结构（调研 23 §11.6、§12「不要换 τ，要换结构」）：
//   旧做法每轮把本轮 VA 按固定比例混进一个标量，321 轮里主情绪 318 次是「满足」——
//   这不是「情绪平稳」，是**结构上不可能出现情绪**：
//     · 每轮固定 ×0.98，把轮与轮之间的真实间隔全抹平了（隔了 6 小时和隔了 6 秒一个样）
//     · 恒定混入比例 ⇒ 任何事件都只是一点点噪声，振幅永远起不来
//     · 标签从 mood 里读 ⇒ mood 是慢基线，当然永远「底子平稳」
//   ⇒ 三处都换：离散片段队列（事件驱动、脉冲注入）、真实 Δt 指数衰减、标签从片段 argmax 取。
//
// 关键依据：
//   · Russell & Feldman Barrett 1999：core affect（连续、永远在场）与情绪片段（离散、有成因、
//     随时间展开）是**两种不同对象**，不能用一个标量同时表示。
//   · Verduyn & Lavrijsen 2015：27 种情绪里悲伤最长；τ 不该是全局常数，
//     应是「事件重要度 × 反刍次数」的函数 ⇒ τ_i = τ_base(类别) × (1 + 8·importance)
//   · Frérart et al. 2023：负性情绪隔夜保留、正性没有隔夜延续 ⇒ 效价不对称必须做
//   · Haslbeck et al. 2023：个体内情绪序列多峰偏态，有「平静/激动」两个 basin ⇒ 别指望单峰
//   · Fredrickson & Levenson 1998：一次正性事件能缩短当前负性片段的恢复时间
//
// ⚠️ τ 的具体数值是**区间**，不是定论：人类数据只能给区间，我们的 agent 要对着会话日志回归再标定。
import { randomUUID } from 'node:crypto'

const HOUR = 3600_000
const clamp01 = (x) => Math.min(1, Math.max(0, Number(x) || 0))

/** 类别 → 基础时间常数（小时）。来源见文件头。 */
export const TAU_BASE_H = {
  PA: 2,      // 正性：愉悦、感激、自豪、满足…… 短
  NA: 8,      // 负性（非怒非悲）：失望、焦虑、不安…… 中
  ANGER: 20,  // 愤怒 / 悲伤：最长（Verduyn：悲伤最长）
}

/** 情绪类别归类。en 用 GoEmotions 标签名（与 vector.mjs 同一套）。 */
const PA_TAGS = new Set([
  'admiration', 'amusement', 'approval', 'caring', 'curiosity', 'desire', 'excitement',
  'gratitude', 'joy', 'love', 'optimism', 'pride', 'realization', 'relief', 'surprise',
])
// 悲伤归 ANGER 档：Verduyn 2012 里悲伤的持续时间最长，故意给它最长 τ
const ANGER_TAGS = new Set(['anger', 'annoyance', 'sadness', 'grief', 'disgust', 'disapproval'])
// 其余落 NA：confusion / disappointment / embarrassment / fear / nervousness / remorse

export function categoryOf(en) {
  const k = String(en || '').toLowerCase()
  if (ANGER_TAGS.has(k)) return 'ANGER'
  if (PA_TAGS.has(k)) return 'PA'
  return 'NA'
}

/**
 * 片段的时间常数（小时）。
 * τ_i = τ_base(类别) × (1 + 8·importance)
 * 上限 120h：Verduyn 的「重要事件 + 反刍」实证上限，超过就没证据支撑了。
 */
export function tauOf(en, importance) {
  return tauOfByCategory(categoryOf(en), importance)
}

/** 直接按类别算 τ（共情片段要按「我的类别」算，不按原标签反推） */
export function tauOfByCategory(category, importance) {
  const imp = clamp01(importance)
  const base = TAU_BASE_H[category] ?? TAU_BASE_H.NA
  return Math.min(120, base * (1 + 8 * imp))
}

/** 脉冲幅度：命中就给 k·importance，不是混入比例。k 取 0.8（区间 0.6–1.0 中值）。 */
export const PULSE_K = 0.8
export const amp0Of = (importance) => +(PULSE_K * clamp01(importance)).toFixed(4)

/** 低于这个幅度就当它已经过去了（不显示、不参与心境）。 */
export const AMP_FLOOR = 0.01

/**
 * 片段当前幅度：amp0 · exp(−Δt/τ)。
 * Δt 用**真实流逝时间**，单位小时。
 */
export function ampAt(ep, nowMs = Date.now()) {
  const t0 = Number(ep.t0) || 0
  const tau = Number(ep.tauH) || TAU_BASE_H.NA
  const hours = Math.max(0, (nowMs - t0) / HOUR)
  return +(Number(ep.amp0 || 0) * Math.exp(-hours / tau)).toFixed(4)
}

/**
 * 心境驱动力：活跃片段此刻的**总幅度**与它们的效价/唤醒加权方向。
 * ⭐ 调研硬规矩（23 §11.6 B）：心境「只接受片段的积分面积做输入，不接受本轮 VA」。
 *   喂本轮瞬时 VA ＝ 把「事件」和「底子」又混成一锅，321 轮全「底子平稳」就是这么来的。
 *
 * ⚠️ 2026-11-04 第一次写成「只喂区间内消退量」，实测两个毛病（60h 时间线跑出来）：
 *   ① 消退量是每小时千分之几，推力太小，一条重要度 0.9 的愤怒推不动心境；
 *   ② 加上盆的吸力以后，心境从 30h 到 60h 一格没动（被钉在 0.394）。
 *   ⇒ 改成喂**当前幅度**（丰厚得多），并让「盆」只是轻微黏着、不跟衰减对抗。
 *
 * @param {object} db
 * @param {number} nowMs
 * @returns {{targetV:number, targetA:number, weight:number}} weight = 队列总幅度（0..）
 */
export function moodDrive(db, nowMs, opts = {}) {
  // 指数放大：让「几条强的」压过「一把弱的」，否则好坏一掺就和成 0（2026-11-04 标定）
  const expo = Number(opts.expo ?? 2)
  const eps = activeEpisodes(db, nowMs, { windowH: 24 * 7 })
  let sv = 0, sa = 0, sw = 0
  for (const e of eps) {
    // 只有「够分量」的情绪才动底子。温和的（困惑 -0.13、恍然 +0.11）不算 ——
    // 它们在实测里占 19%（困惑就有 241 条），一掺进来就把净方向压偏，
    // 而且「我有点没懂」本来也不该改变我对他的底色。
    if (Math.abs(Number(e.valence) || 0) < MOOD_MIN_VALENCE) continue
    // ⭐⭐ 2026-11-04 用户拍板：**任务摩擦不压底子**。
    //   「这破玩意儿又崩了」是骂工具，不是骂我；把它算进底色，我就长期发沉、口气偏低。
    //   只有「冲着我／冲着我们两个」的情绪（scope='relation'）才动我的底子。
    if ((e.scope || 'task') !== 'relation') continue
    if (e.owner !== 'self') continue
    // ⭐⭐ 关键：心境用**自己的短窗口**衰减，不是片段那个长尾。
    //   2026-11-04 实测两版都不对：
    //     · 用片段原 τ（愤怒最长 120h）⇒ 一条愤怒在底子上压五天，心境永远「发沉」；
    //     · 用区间消退量 ⇒ 每小时千分之几，推不动。
    //   心境的物理意义是「最近这几个小时过得怎么样」，片段的意义是「这件事我还没过去」。
    //   两件事，两个时间常数：心境窗口封顶 6h。
    const ageH = Math.max(0, (nowMs - (Number(e.t0) || 0)) / HOUR)
    const moodTau = Math.min(Number(e.tauH ?? e.tau_h) || TAU_BASE_H.NA, MOOD_WINDOW_H)
    const raw = Number(e.amp0 || 0) * Math.exp(-ageH / moodTau)
    const amp = +(Math.pow(raw, expo) * (expo === 1 ? 1 : 1 / Math.pow(0.45, expo - 1))).toFixed(4)
    if (amp <= 0) continue
    sv += amp * (Number(e.valence) || 0)
    sa += amp * (Number(e.arousal) || 0)
    sw += amp
  }
  // ⚠️ 返回**净和**，不是加权平均。
  //    2026-11-04 实测：用平均时，一天里正面/负面片段数量差不多 ⇒ 方向互相抵消 ⇒ 心境恒定 ±0.03，
  //    又是「底子平稳」。情绪不是投票看哪边人多，是**叠加**：一阵烦心事堆起来会把底子压下去，
  //    等它们消退才慢慢浮回来。所以按幅度直接相加，交给 mood 层去归一。
  if (!sw) return { sumV: 0, sumA: 0, weight: 0 }
  return { sumV: +sv.toFixed(4), sumA: +sa.toFixed(4), weight: +sw.toFixed(4) }
}

/** 还剩几成（给「已持续 14h」这种描述用不到，但调试要） */
export function remainRatio(ep, nowMs = Date.now()) {
  const a0 = Number(ep.amp0) || 0
  if (a0 <= 0) return 0
  return +(ampAt(ep, nowMs) / a0).toFixed(4)
}

/**
 * 效价不对称：负性片段隔夜保留，正性片段隔夜清零。
 * 判据用**本地日期**跨越（不是 24 小时窗口）——「过了一夜」在心理上是日历事件。
 * @returns {boolean} true = 该清掉
 */
export function clearedOvernight(ep, nowMs = Date.now()) {
  if ((ep.category || categoryOf(ep.en)) !== 'PA') return false
  const t0ms = Number(ep.t0) || 0
  const dtH = Math.max(0, (nowMs - t0ms) / HOUR)
  // ⚠️ 光看「跨了日历日」太狠（2026-11-04 实撞）：用户半夜 23:57 的一句好话，
  //    00:01 就没了 —— 那不是「隔夜」，那是跨了个午夜。
  //    隔夜要的是「中间睡过一觉」⇒ 必须跨日 **且** 隔了足够久（≥6h）才算。
  if (new Date(t0ms).toDateString() === new Date(nowMs).toDateString()) return false
  return dtH >= PA_CLEAR_MIN_H
}

/** 正性片段被「隔夜清零」所需的最小间隔（小时） */
export const PA_CLEAR_MIN_H = 6

/**
 * 心境驱动的窗口封顶（小时）。
 * 片段可以挂很久（「这件事我还没过去」），但心境只反映最近几小时 —— 这是两个时间尺度。
 */
export const MOOD_WINDOW_H = 6

/** 情绪的「分量」线：|效价| 低于它不影响心境（只影响队列显示） */
export const MOOD_MIN_VALENCE = 0.2

/**
 * 正性事件对当前负性片段的缩短效应（Fredrickson & Levenson 1998）。
 * 不删除片段，只把它的 τ 压到 SOOTHE_RATIO 倍。
 */
export const SOOTHE_RATIO = 0.5

// ───────────────────────── 存储 ─────────────────────────

export function ensureEpisodeTable(db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS emo2_episodes (
      id          TEXT PRIMARY KEY,
      owner       TEXT NOT NULL,          -- 'self' 我这一轮 / 'user' 用户说的话
      turn        INTEGER,
      session_id  TEXT,
      en          TEXT NOT NULL,          -- 情绪英文标签（GoEmotions）
      zh          TEXT,                   -- 中文显示名
      category    TEXT NOT NULL,
      valence     REAL NOT NULL,
      arousal     REAL NOT NULL,
      importance  REAL NOT NULL,
      amp0        REAL NOT NULL,
      tau_h       REAL NOT NULL,
      t0          INTEGER NOT NULL,       -- 起始时刻（反刍时往前挪）
      round_key   TEXT,                   -- 同一轮重算时原地替换，避免重复投
      source_text TEXT,                   -- 触发它的原文（证据）
      cause_zh    TEXT,                   -- ⭐ 为什么会这样（一句中文，注入时给人看）
      scope       TEXT DEFAULT 'task',    -- 'task' 任务摩擦 / 'relation' 冲着我来的
      last_replay_at INTEGER,             -- 上次反刍（重放）的时刻，用来算每日预算与最小间隔
      rumination  INTEGER DEFAULT 0,
      created_at  INTEGER NOT NULL
    );
    CREATE INDEX IF NOT EXISTS idx_emo2_ep_t0 ON emo2_episodes(t0);
    CREATE INDEX IF NOT EXISTS idx_emo2_ep_owner ON emo2_episodes(owner);
  `)

  // 迁移：老表没有 round_key（去重抓手），补列
  const cols = db.prepare('PRAGMA table_info(emo2_episodes)').all().map((c) => c.name)
  if (!cols.includes('round_key')) db.exec('ALTER TABLE emo2_episodes ADD COLUMN round_key TEXT')
  // 迁移（2026-11-04）：原因。分数表看不出「为什么」，注入时也就不带动语气。
  if (!cols.includes('cause_zh')) db.exec('ALTER TABLE emo2_episodes ADD COLUMN cause_zh TEXT')
  // 迁移（2026-11-04，用户拍板）：把「任务摩擦」和「冲着我来的」分开。
  // 缘由：他说「这破玩意儿又崩了」是骂工具，我却把底子压下去了 —— 不合理，也会让口气长期偏低。
  if (!cols.includes('scope')) db.exec("ALTER TABLE emo2_episodes ADD COLUMN scope TEXT DEFAULT 'task'")
  if (!cols.includes('last_replay_at')) db.exec('ALTER TABLE emo2_episodes ADD COLUMN last_replay_at INTEGER')
}

/**
 * 投一个新片段。
 *
 * @param {object} db
 * @param {object} inp {owner, en, zh, valence, arousal, importance, turn, sessionId, sourceText, now}
 * @returns {object|null} 新片段；importance 太低（< MIN_IMPORTANCE）时不投，返回 null
 */
export const MIN_IMPORTANCE = 0.15

/**
 * 「我干了什么」这一路的门槛，比读他话那条高得多。
 *
 * 为什么（2026-11-04 实撞）：结算句永远是「任务成功了」⇒ 成果模型恒给正性 ⇒
 * 每一轮都投一条「满足 0.19」。这就是老毛病（321 轮 318 次满足）换个壳复发：
 * 结构上还是「每轮必有一条」。
 * ⇒ 干活这一路只认**明显有落差**的轮次（≈0.3 以上），日常顺利轮次**不投**，
 *    队列空了就不显示情绪 —— 平淡的时候本来就没有情绪，这才是对的。
 */
export const WORK_MIN_IMPORTANCE = 0.3

/**
 * 干活这一路，**正面**成果还要够费劲（0..1，由步数/工具数/思考量算）。
 * 一轮 5 步办完的活儿不产生「认可」——费那劲才叫成就，顺手做完不算情绪事件。
 * 负性不看这个（干砸了、被掐断，哪怕一步也投）。
 */
export const WORK_MIN_EFFORT = 0.5

export function pushEpisode(db, inp) {
  ensureEpisodeTable(db)
  const importance = clamp01(inp.importance)
  if (importance < MIN_IMPORTANCE) return null

  const now = Number(inp.now) || Date.now()
  const en = String(inp.en || 'neutral')
  const owner = inp.owner === 'user' ? 'user' : 'self'
  const roundKey = inp.roundKey ? String(inp.roundKey) : null

  // ⚠️ 同一轮重算（插件 5 秒去抖会把一轮拆成好几次发上来）：先删同轮同主的旧片段，
  //    否则一轮被投 4 次，幅度叠成 4 倍 —— 这正是老版本 mood 被刷偏的那个坑。
  if (roundKey) {
    db.prepare('DELETE FROM emo2_episodes WHERE round_key = ? AND owner = ?').run(roundKey, owner)
  }

  const ep = {
    id: randomUUID(),
    owner,
    turn: Number.isFinite(inp.turn) ? Number(inp.turn) : null,
    session_id: inp.sessionId || null,
    en,
    zh: inp.zh || null,
    // ⚠️ category 可以被调用方显式指定：共情反应里「他愤怒 → 我不安」，
    //    我的情绪类别是 NA，不能按他的 en 反推成 ANGER（那会给 20h 的长 τ）
    category: inp.category || categoryOf(en),
    valence: Number(inp.valence) || 0,
    arousal: Number(inp.arousal) || 0,
    importance,
    // ⚠️ 共情片段显式给 category 时，τ 也要按「我的类别」算，不能按他的 en 算。
    //    （en 记的是他的原情绪标签，只作证据用）
    amp0: amp0Of(importance),
    tau_h: tauOfByCategory(inp.category || categoryOf(en), importance),
    t0: now,
    round_key: roundKey,
    source_text: inp.sourceText ? String(inp.sourceText).slice(0, 300) : null,
    cause_zh: inp.cause ? String(inp.cause).slice(0, 60) : null,
    // 'task' = 任务摩擦（办砸/工具出事/干活费劲），只进当下情绪，不压底子
    // 'relation' = 冲着我／冲着我们两个（他夸我、骂我、跟我亲近），才动底子
    scope: inp.scope === 'relation' ? 'relation' : 'task',
    rumination: 0,
    created_at: now,
  }
  db.prepare(`INSERT INTO emo2_episodes
    (id, owner, turn, session_id, en, zh, category, valence, arousal, importance, amp0, tau_h, t0, round_key, source_text, cause_zh, scope, rumination, created_at)
    VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`).run(
    ep.id, ep.owner, ep.turn, ep.session_id, ep.en, ep.zh, ep.category,
    ep.valence, ep.arousal, ep.importance, ep.amp0, ep.tau_h, ep.t0, ep.round_key,
    ep.source_text, ep.cause_zh, ep.scope, ep.rumination, ep.created_at,
  )
  return ep
}

/**
 * 读活跃片段：按当前幅度降序，滤掉低于底噪的。
 *
 * 这里一次性做完三件事，避免调用方各写一遍：
 *   ① 正性片段隔夜清零（效价不对称）
 *   ② 真实 Δt 指数衰减算当前幅度
 *   ③ 低于 AMP_FLOOR 的丢掉
 */
export function activeEpisodes(db, nowMs = Date.now(), opts = {}) {
  ensureEpisodeTable(db)
  const windowH = Number(opts.windowH ?? 24 * 30)   // 一个月以外的连表都别扫
  const since = nowMs - windowH * HOUR
  // ⚠️ owner 必须能筛：'user' 片段记的是「他现在什么情绪」，是事实层，
  //    绝不能混进「我的情绪」显示（那是两码事，混了就变成我复读他的情绪）
  const rows = opts.owner
    ? db.prepare('SELECT * FROM emo2_episodes WHERE t0 >= ? AND owner = ? ORDER BY t0 DESC').all(since, opts.owner)
    : db.prepare('SELECT * FROM emo2_episodes WHERE t0 >= ? ORDER BY t0 DESC').all(since)

  const out = []
  for (const r of rows) {
    if (clearedOvernight(r, nowMs)) continue
    const amp = ampAt(r, nowMs)
    if (amp < AMP_FLOOR) continue
    out.push({
      ...r,
      amp,
      remain: remainRatio(r, nowMs),
      ageH: +Math.max(0, (nowMs - Number(r.t0)) / HOUR).toFixed(2),
    })
  }
  out.sort((a, b) => b.amp - a.amp)
  return out
}

/**
 * 正性事件抚平当前负性片段：把它们的 τ 压到 SOOTHE_RATIO 倍（只做一次，别反复压）。
 * 返回改了几条。
 */
export function sootheNegatives(db, nowMs = Date.now()) {
  ensureEpisodeTable(db)
  const rows = db.prepare(
    "SELECT id, tau_h FROM emo2_episodes WHERE category <> 'PA' AND t0 >= ?",
  ).all(nowMs - 30 * 24 * HOUR)
  let n = 0
  for (const r of rows) {
    const next = +(Number(r.tau_h) * SOOTHE_RATIO).toFixed(3)
    if (next < 0.5) continue
    db.prepare('UPDATE emo2_episodes SET tau_h = ? WHERE id = ?').run(next, r.id)
    n++
  }
  return n
}

/**
 * 反刍＝重放：把选中片段的 t0 往前提（等于幅度回升），但 amp ← amp·0.9，不重新满值。
 * 选谁：p ∝ importance × recencyWeight（这里用「剩余幅度」当代替，幅度大说明还相关）。
 */
export function replayEpisode(db, id, nowMs = Date.now()) {
  ensureEpisodeTable(db)
  const r = db.prepare('SELECT * FROM emo2_episodes WHERE id = ?').get(id)
  if (!r) return null
  const cur = ampAt(r, nowMs)
  const newAmp0 = +(cur * 0.9).toFixed(4)
  // 把 t0 挪到现在：等价于「从现在重新开始按新的初始幅度衰减」
  db.prepare('UPDATE emo2_episodes SET t0 = ?, amp0 = ?, rumination = rumination + 1, last_replay_at = ? WHERE id = ?')
    .run(nowMs, newAmp0, nowMs, id)
  return { id, amp0: newAmp0, rumination: Number(r.rumination || 0) + 1 }
}

/**
 * ⭐ 反刍（重放）—— 2026-11-04 接线，之前只写了没被调过。
 *
 * 依据（调研 23 §11.6）：「反刍＝重放（amp ← amp·0.9，不重新满值），
 *   **这才是『影响好几天』的唯一机制**，别指望长尾」。
 * 没有它，负性片段只是一条平滑的衰减曲线 —— 曲线图，不是人。
 *
 * 我自己定的节制规则（用户 2026-11-04 说「你想怎么做就怎么做，我不插手」）：
 *   · **按真实时间抽签**，不按轮数：p = Δt(小时) × 0.08，所以聊得再密也不会越抽越多；
 *   · **每天最多 3 次**，且同一条 ≥3 小时才能再重放；
 *   · 只挑重要度 ≥0.5、还没消退、反刍次数 <3 的；
 *   · 负性权重 ×1.6、正性 ×0.6 —— 人确实更容易反复咀嚼不好的事；
 *   · 重放幅度只给当次衰减后的 0.9，**不重新满值**（否则会越嚼越大，变成焦虑机器）。
 *
 * @returns {{id, amp0, rumination}|null}
 */
export function maybeRuminate(db, nowMs = Date.now(), opts = {}) {
  ensureEpisodeTable(db)
  const dtH = Math.max(0, Number(opts.dtHours) || 0)
  if (dtH <= 0) return null

  const day = new Date(nowMs)
  day.setHours(0, 0, 0, 0)
  const usedToday = db.prepare('SELECT COUNT(*) c FROM emo2_episodes WHERE last_replay_at >= ?').get(day.getTime()).c
  if (usedToday >= (opts.maxPerDay ?? RUMINATION_MAX_PER_DAY)) return null

  const eps = activeEpisodes(db, nowMs, { windowH: 24 * 7 }).filter((e) => {
    if (Number(e.importance) < (opts.minImportance ?? RUMINATION_MIN_IMPORTANCE)) return false
    if (Number(e.rumination || 0) >= RUMINATION_MAX_PER_ITEM) return false
    if (Number(e.last_replay_at || 0) > nowMs - RUMINATION_MIN_GAP_H * HOUR) return false
    return true
  })
  if (!eps.length) return null

  const p = Math.min(1, dtH * (opts.ratePerHour ?? RUMINATION_RATE_PER_H))
  if (Math.random() > p) return null

  // 按「重要度 × 好恶偏置」加权抽一条
  const pool = eps.map((e) => ({
    e,
    w: Number(e.importance) * (e.category === 'PA' ? 0.6 : 1.6),
  }))
  const total = pool.reduce((a, x) => a + x.w, 0)
  let r = Math.random() * total
  let hit = pool[pool.length - 1].e
  for (const x of pool) { if ((r -= x.w) <= 0) { hit = x.e; break } }

  return replayEpisode(db, hit.id, nowMs)
}

/** 反刍：每小时抽签概率（Δt 小时数 × 它） */
export const RUMINATION_RATE_PER_H = 0.08
/** 反刍：每天总预算 */
export const RUMINATION_MAX_PER_DAY = 3
/** 反刍：同一条的最小间隔（小时） */
export const RUMINATION_MIN_GAP_H = 3
/** 反刍：够格被反复咀嚼的最小重要度 */
export const RUMINATION_MIN_IMPORTANCE = 0.5
/** 反刍：同一条最多咀嚼几次（防焦虑机器） */
export const RUMINATION_MAX_PER_ITEM = 3

/**
 * 片段的积分面积（给心境用）。
 * ∫₀^∞ amp0·e^(−t/τ) dt = amp0·τ（小时）。
 * ⚠️ 只算「还没消退的部分」，所以从当前幅度重新积：
 *    ∫₀^∞ amp(t)·e^(−s/τ) ds = amp(t)·τ
 */
export function episodeArea(ep, nowMs = Date.now()) {
  const amp = ampAt(ep, nowMs)
  return +(amp * (Number(ep.tauH ?? ep.tau_h) || TAU_BASE_H.NA)).toFixed(4)
}

/**
 * 队列 → 显示用的情绪条目。
 * ⭐ 硬规矩 2：标签来自片段的 argmax 与幅度阈值，**不来自 mood**。
 *    队列非空就报「还在为 X 生气」；空了才报「底子平稳」。
 *
 * @returns {{items: Array<{zh,en,intensity,ageH,amp,importance}>, empty: boolean}}
 */
export function queueToItems(db, nowMs = Date.now(), opts = {}) {
  const eps = activeEpisodes(db, nowMs, opts)
  if (!eps.length) return { items: [], empty: true }

  // 同名情绪合并（同一类情绪可能连着来好几条）：取最高幅度那条的幅度作强度，其余折半累加
  const byEn = new Map()
  for (const e of eps) {
    const cur = byEn.get(e.en)
    if (!cur) byEn.set(e.en, { ...e })
    else {
      cur.amp = +(cur.amp + e.amp * 0.5).toFixed(4)
      cur.importance = Math.max(cur.importance, e.importance)
      cur.ageH = Math.max(cur.ageH, e.ageH)
      cur.zh = cur.zh || e.zh
      cur.cause_zh = cur.cause_zh || e.cause_zh
    }
  }

  const items = [...byEn.values()]
    .sort((a, b) => b.amp - a.amp)
    .slice(0, Number(opts.maxItems ?? 3))
    .map((e) => ({
      zh: e.zh || e.en,
      en: e.en,
      intensity: +Math.min(1, e.amp).toFixed(4),
      ageH: e.ageH,
      importance: e.importance,
      causeZh: e.cause_zh || null,
      sourceText: e.source_text || null,
    }))
    .filter((x) => x.intensity > 0)

  return { items, empty: items.length === 0 }
}
