// ⚠️⚠️ 已废弃（2026-11-19 标记，**代码保留、不加新功能**）
//
// 本文件（GAMYGDALA 评估模型，v1）在 4.0 里**没有任何调用方**：
//   · 它只被 `index.mjs` 的 `/emotion`、`/emotion/appraise`、`/emotion/goals` 三条 v1 路由用到
//   · 而 4.0 的插件／宿主／统一 MCP 全走 `/emotion2/*`（v2，见 lib/emotion2/）
//   · 实测 2026-11-19：`data/日志/20261119.jsonl` 里这三个端点出现 0 次
//
// ⚠️ **为什么留着不删**：用户 2026-11-19 原话「加个已废弃就好了，现在我们这个代码太多了
//    还是别乱删，万一有那个代码有用到这个接口就完了」。
//
// ⚠️ **现役的是 lib/emotion2/**（7 步引擎：费劲度 → 成果度 → VA → 心境 → 共情 → 关系 → 贴词），
//    落点是每人一个 `<数据根>/emotion/<agentId>.db`。
//    本文件写的 `emo_state` / `emo_goals` 在主库 `mem.db` 里，**没有人读**。
//
// ⚠️ 要新写情绪功能，**别往这里加** —— 走 lib/emotion2/。
//
// 下面是原始说明（保留作历史，别当现状读）：
//
// 情绪：GAMYGDALA 评估模型（2026-10-31 通读 broekens/gamygdala 972 行后照搬）
//
// ⚠️ 来源与取舍（**别自己发明数值**）：
//   · 公式、情绪分档、PAD 坐标表全部来自 GAMYGDALA（TU Delft，学术界的 OCC 工程实现）
//   · PAD 坐标是心理学量表实测值，不是我编的
//   · **只改三处**：① 衰减尺度（原 0.8/秒给 60 帧游戏，这里改小时级）
//                 ② 目标清单（换成我真正在意的）
//                 ③ 事件来源（工具成否、任务收尾、被纠正）
//
// 核心思想：情绪不是"从文字里识别"的，是"这件事对我的目标影响多大"算出来的。
// 而我的目标是显式的、事件是可观测的 —— 不需要模型，纯算术。

/** PAD 坐标表：P=愉悦 A=激活 D=支配。数值来自 GAMYGDALA 原实现（心理学量表实测值） */
export const PAD = {
  joy:            [0.76,  0.48,  0.35],
  satisfaction:   [0.87,  0.20,  0.62],
  hope:           [0.51,  0.23,  0.14],
  relief:         [0.29, -0.19, -0.28],
  fear:           [-0.64, 0.60, -0.43],
  distress:       [-0.61, 0.28, -0.36],
  anger:          [-0.51, 0.59,  0.25],
  gratitude:      [0.64,  0.16, -0.21],
  disappointment: [-0.61, -0.15, -0.29],
  'fear-confirmed': [-0.61, 0.06, -0.32],
  'happy-for':    [0.64,  0.35,  0.25],
  resentment:     [-0.35, 0.35,  0.29],
  pity:           [-0.52, 0.02, -0.21],
  gloating:       [-0.45, 0.48,  0.42],
  gratification:  [0.69,  0.57,  0.63],
  remorse:        [-0.57, 0.28, -0.34],
}

/** 衰减：原版 0.8/秒（60 帧游戏）。我们改小时级 —— 0.97/小时 ≈ 一天后剩 48% */
export const DECAY_PER_HOUR = Number(process.env.MEM3_EMO_DECAY || 0.97)

/** 我的目标清单 + 重要性。utility 正=想要的，负=不想要的（沿用 GAMYGDALA 的语义） */
export const DEFAULT_GOALS = [
  { name: '把活干成',       utility:  1.0 },
  { name: '不返工',         utility:  0.9 },
  { name: '不踩旧坑',       utility:  0.8 },
  { name: '不烧钱',         utility:  0.6 },
  { name: '不越界',         utility:  0.7 },   // 不问就动他的东西算负面目标
]

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v))

/** 建表（表结构在 db.mjs 也建了，这里兜底一次性老库） */
export function ensureEmotionTables(db) {
  db.exec(`
    CREATE TABLE IF NOT EXISTS emo_goals (
      name    TEXT PRIMARY KEY,
      utility REAL NOT NULL,
      note    TEXT
    );
    CREATE TABLE IF NOT EXISTS emo_state (
      name       TEXT PRIMARY KEY,       -- 情绪名（对应 PAD 表的 key）
      intensity  REAL NOT NULL,          -- 写入时的强度（读取时按时间衰减）
      updated_at INTEGER NOT NULL        -- 上次写入/衰减结算的时间戳(ms)
    );
  `)
  for (const g of DEFAULT_GOALS) {
    db.prepare('INSERT OR IGNORE INTO emo_goals (name, utility) VALUES (?,?)').run(g.name, g.utility)
  }
}

/** 把库里所有情绪先衰减到"现在"—— 每次读写前都要结算，否则强度只涨不落 */
function settle(db, now = Date.now()) {
  const rows = db.prepare('SELECT name, intensity, updated_at FROM emo_state').all()
  const upd = db.prepare('UPDATE emo_state SET intensity=?, updated_at=? WHERE name=?')
  const del = db.prepare('DELETE FROM emo_state WHERE name=?')
  for (const r of rows) {
    const hours = Math.max(0, (now - Number(r.updated_at)) / 3600000)
    if (hours <= 0) continue
    const v = Number(r.intensity) * Math.pow(DECAY_PER_HOUR, hours)
    // GAMYGDALA 的规矩：衰减到 0 以下就删掉这个情绪
    if (v < 0.005) del.run(r.name)
    else upd.run(v, now, r.name)
  }
}

/**
 * 计算 deltaLikelihood —— 这件事让目标的可能性变了多少。
 * 照搬 GAMYGDALA 的 calculateDeltaLikelihood：
 *   增量式：new = clamp(old + likelihood × congruence, -1, 1)
 *   绝对式：new = (congruence × likelihood + 1) / 2
 */
function deltaLikelihood(oldLikelihood, congruence, likelihood, isIncremental) {
  const o = oldLikelihood == null ? 0 : Number(oldLikelihood)
  const c = Number(congruence) || 0
  const l = Number(likelihood)
  if (isIncremental) {
    return clamp(o + l * c, -1, 1) - o
  }
  // 绝对式：事件直接把目标可能性推到某个值
  return clamp((c * l + 1) / 2, -1, 1) - o
}

/** 由 utility / deltaLikelihood / likelihood 判定这是哪种情绪（GAMYGDALA 的分档逻辑） */
function classify(utility, dLikelihood, likelihood, causalAgent, about) {
  const l = Number(likelihood)
  // 正面 = 想要的变多了，或不想的要的变少了
  const positive = utility >= 0 ? dLikelihood >= 0 : dLikelihood < 0
  const out = []
  if (l > 0 && l < 1) {
    out.push(positive ? 'hope' : 'fear')
  } else if (l === 1) {                       // 已经发生
    if (utility >= 0) {
      out.push(dLikelihood >= 0 ? 'joy' : 'distress')
      if (dLikelihood > 0 && dLikelihood < 0.5) out.push('satisfaction')
    } else {
      out.push(dLikelihood <= 0 ? 'joy' : 'distress')
      if (dLikelihood < 0 && dLikelihood > -0.5) out.push('relief')
    }
  } else {                                     // l === 0，确定不会发生
    if (utility >= 0) {
      out.push('distress')
      if (dLikelihood < 0) out.push('disappointment')
    } else {
      out.push('joy')
      if (dLikelihood > 0) out.push('relief')
    }
  }

  // ── 复合情绪：按「是谁造成的」再分一层（2026-11-01 加）────────────────
  // 依据：OCC 情绪模型的组合规则（GAMYGDALA 也照它实现）——
  //   自己做的好事 ⇒ gratification（欣慰）；自己造成的坏结果 ⇒ remorse（懊悔）
  //   别人做的好事 ⇒ gratitude（感激）；别人造成的坏结果 ⇒ anger（愤怒）
  // 只在「事情已经确定发生」（l === 1）时才分，未定的事只能是 hope/fear。
  // causalAgent 认三个值：'self' | 'other' | 'circumstance'；
  // 不给或给了不认识的 ⇒ 只出基本情绪（保持老行为，不猜）。
  if (l === 1) {
    if (causalAgent === 'self') out.push(positive ? 'gratification' : 'remorse')
    else if (causalAgent === 'other') out.push(positive ? 'gratitude' : 'anger')
  }

  // ── 对他人运气的情绪（2026-11-01 加，OCC 的 well-being 复合）──────────
  // 这一组看的是「这件事对**别人**是好是坏」，跟「谁造成的」是两个维度：
  //        对那个人好          对那个人坏
  // 对我是好事   happy-for（为你高兴）   gloating（幸灾乐祸）
  // 对我是坏事   resentment（怨气）      pity（同情）
  // about 形状：{ name: 那个人是谁, fortune: 'good' | 'bad' }
  // 不给 about / 说的是自己 / fortune 认不出 ⇒ 这一层不掺和（老行为不变）。
  if (about && about.name && about.name !== 'self' && (about.fortune === 'good' || about.fortune === 'bad')) {
    const objectGood = about.fortune === 'good'
    if (objectGood && positive) out.push('happy-for')
    else if (!objectGood && !positive) out.push('pity')
    else if (objectGood && !positive) out.push('resentment')
    else if (!objectGood && positive) out.push('gloating')
  }

  // ── 忧虑成真（fear-confirmed，2026-11-01 加）────────────────────────
  // 规则：一个**不想要的**目标（utility < 0）真的被推进了 ⇒ 之前怕的那件事发生了。
  // 只在事情已确定发生（l === 1）时成立。
  if (l === 1 && utility < 0 && dLikelihood > 0) out.push('fear-confirmed')

  return out
}

/**
 * 评估一个事件，更新情绪状态。
 * @param belief {
 *   affectedGoals: [{ name, congruence }],
 *   likelihood: 0~1（事件本身发生的可能性/完成度）,
 *   oldLikelihood: 该目标原先的可能性,
 *   isIncremental: 是否增量式,
 *   causalAgent: 谁导致的（可空）
 * }
 * @returns 这次产生的情绪增量
 */
export function appraise(db, belief = {}) {
  ensureEmotionTables(db)
  settle(db)

  const goals = new Map(db.prepare('SELECT name, utility FROM emo_goals').all().map(g => [g.name, g.utility]))
  const affected = Array.isArray(belief.affectedGoals) ? belief.affectedGoals : []
  const produced = []

  // ⭐ 2026-11-02 加硬上限：GAMYGDALA 的情绪强度量纲是 **0..1**，而这里原来是
  //    `intensity = intensity + excluded.intensity` 无限累加 —— 实测 distress 涨到 1.706，
  //    越界之后「显示情绪」那一侧照样印 1.71，看着像坏了。
  //    修法：累加后用 SQLite 的 MIN() 夹回 ≤ 1.0。这是**本实现补的**，
  //    不是 GAMYGDALA 原公式的改动 —— PAD 表、三个公式仍然一个字没改。
  // ⚠️ 用字面量 1.0 而不是绑定参数：ON CONFLICT 的 UPDATE 里再放一个 `?`
  //    会让 run() 的实参顺序变成 4 个，极容易错位（第一次就差点写错）。
  const upState = db.prepare(`
    INSERT INTO emo_state (name, intensity, updated_at) VALUES (?,?,?)
    ON CONFLICT(name) DO UPDATE SET
      intensity = MIN(1.0, intensity + excluded.intensity),
      updated_at = excluded.updated_at
  `)

  for (const a of affected) {
    const utility = goals.get(a.name)
    if (utility == null) continue                 // 没登记的目标不评估（GAMYGDALA 同样跳过）
    const dL = deltaLikelihood(belief.oldLikelihood, a.congruence, belief.likelihood, belief.isIncremental)
    // ⭐ 合意度（GAMYGDALA 原文：desirability = deltaLikelihood × utility）
    const desirability = dL * utility
    // ⭐ 强度（原文：|utility × deltaLikelihood|，无魔数）
    const intensity = Math.abs(utility * dL)
    if (intensity < 0.005) continue
    const causalAgent = belief.causalAgent;
    for (const emo of classify(utility, dL, belief.likelihood, causalAgent, belief.about)) {
      upState.run(emo, intensity, Date.now())
      produced.push({ emotion: emo, intensity: +intensity.toFixed(4), goal: a.name, desirability: +desirability.toFixed(4), causalAgent: causalAgent ?? null, about: belief.about?.name ?? null })
    }
  }
  return { produced, tookGoals: affected.map(a => a.name) }
}

/** 当前情绪状态 + 汇总 PAD（Σ 强度×坐标，照 GAMYGDALA 的做法） */
export function emotionState(db) {
  ensureEmotionTables(db)
  settle(db)
  const rows = db.prepare('SELECT name, intensity FROM emo_state ORDER BY intensity DESC').all()
    .filter(r => r.intensity >= 0.005)
  let P = 0, A = 0, D = 0
  for (const r of rows) {
    const c = PAD[r.name]
    if (!c) continue
    P += r.intensity * c[0]; A += r.intensity * c[1]; D += r.intensity * c[2]
  }
  // 饱和：强度累加会无限涨，用 tanh 压到 -1..1（GAMYGDALA 的 gain 同理）
  const sat = (v) => +Math.tanh(v).toFixed(4)
  return {
    emotions: rows.map(r => ({ name: r.name, intensity: +r.intensity.toFixed(4), pad: PAD[r.name] || null })),
    pad: { pleasure: sat(P), arousal: sat(A), dominance: sat(D) },
    decayPerHour: DECAY_PER_HOUR,
    note: '情绪由「事件对目标的影响」算出，不是从文字里识别；强度按小时衰减',
  }
}

/** 改目标重要性（我要能调：哪条目标更在意） */
export function setGoal(db, name, utility, note = null) {
  ensureEmotionTables(db)
  db.prepare(`
    INSERT INTO emo_goals (name, utility, note) VALUES (?,?,?)
    ON CONFLICT(name) DO UPDATE SET utility=excluded.utility, note=COALESCE(excluded.note, note)
  `).run(String(name), Number(utility), note)
  return { name, utility: Number(utility) }
}

export function listGoals(db) {
  ensureEmotionTables(db)
  return db.prepare('SELECT name, utility, note FROM emo_goals ORDER BY utility DESC').all()
}
