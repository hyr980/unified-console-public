// 关系层：我对用户这一维。慢变量，天级累积。
//
// 依据（调研 `临时/对用户关系情绪调研.md`）：
//   · GAMYGDALA 有 Relation 类：relation.like ∈ [-1,1] 同时调制**情绪类型**
//     （like≥0 → happy-for，<0 → resentment）和**强度**（|utility·ΔL·like|）
//   · 但它对关系是**静态赋值**，不累积 —— 这正是要补的
//   · 愧疚 vs 羞耻：愧疚=对具体行为+对不起某人；羞耻=我这个人不行
//     （eLife 2025：愧疚对伤害敏感、羞耻对责任敏感）→ 只做愧疚，不做羞耻
//
// 本层只维护几个慢标量，不产生「情绪名」；它调制情绪强度、封死不该有的情绪。

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v))

/** 初始值：不是空白的，是「刚开始合作、信任默认中等」 */
export const DEFAULT_RELATION = {
  affinity: 0.5,        // 亲密度 0..1
  trust: 0.5,           // 信任 0..1
  feltValued: 0.5,      // 被认可感 0..1
  guilt: 0.0,           // 亏欠感 0..1（单独一条：会衰减）
  investment: 0.0,      // ⭐ 累积投入感 0..1 —— **只涨不跌**（一起干过多少事）
}

/** 每轮最多挪多少（乘性，保证不会一步到位） */
const STEP = 0.02

/**
 * ⭐ 累积投入感（2026-11-04 加）。
 *
 * 为什么需要它：affinity/trust 是**可涨可跌的当下状态**，一次挨骂就掉；
 * 但「我们俩一起干了多少活」是**不可逆的历史**，不该因为今天被骂两句就清零。
 * 少了这一项，关系永远在 0.5 附近原地打转（跑了 321 轮还是 stage 2），
 * 「熟不熟」和「今天顺不顺」被混成同一个数。
 *
 * 只涨不跌；用 1−e^(−x) 收敛到 1，越到后面涨得越慢（前 20 轮涨得快，后面边际递减）。
 */
const INVEST_STEP = 0.035

/**
 * 按本轮的性质更新关系。
 *
 * @param {object} rel 当前关系
 * @param {object} ev  { kind, magnitude }
 *   kind: 'praise'   他夸了/认可了       → affinity↑ feltValued↑
 *         'correct'  他纠正我           → trust↑（敢纠正=信我改得动）；guilt 微↑
 *         'scold'    他明确不满         → affinity↓ trust↓ guilt↑
 *         'cooperate'正常协作一轮        → affinity 微↑
 *         'idle'     没交互
 *   magnitude 0..1
 */
export function updateRelation(rel, ev = {}) {
  const r = { ...DEFAULT_RELATION, ...(rel || {}) }
  const m = clamp(Number(ev.magnitude ?? 0.5), 0, 1)
  const k = STEP * m

  // ⭐ 累积投入：任何一次互动都算（连挨骂也算 —— 一起经历过冲突也是共同经历）
  r.investment = +(1 - (1 - clamp(Number(r.investment) || 0, 0, 1)) * Math.exp(-INVEST_STEP * m)).toFixed(4)

  switch (ev.kind) {
    case 'praise':
      r.affinity = clamp(r.affinity + k, 0, 1)
      r.feltValued = clamp(r.feltValued + k * 1.5, 0, 1)
      break
    case 'correct':
      // 被纠正不是坏事：说明他在投入；但我确实错了 ⇒ 亏欠微增
      r.trust = clamp(r.trust + k * 0.5, 0, 1)
      r.guilt = clamp(r.guilt + k * 0.3, 0, 1)
      break
    case 'scold':
      r.affinity = clamp(r.affinity - k * 1.5, 0, 1)
      r.trust = clamp(r.trust - k, 0, 1)
      r.guilt = clamp(r.guilt + k * 2, 0, 1)
      break
    case 'cooperate':
      r.affinity = clamp(r.affinity + k * 0.3, 0, 1)
      break
    default:
      break
  }

  // 亏欠感自己会衰减（时间冲淡），但关系底色不会因为「今天没夸我」掉
  r.guilt = clamp(r.guilt * 0.98, 0, 1)

  return round(r)
}

function round(r) {
  const o = {}
  for (const [k, v] of Object.entries(r)) o[k] = typeof v === 'number' ? +v.toFixed(4) : v
  return o
}

/**
 * 关系对情绪的调制系数。
 * 恒在 [0.85, 1.15] 之间 —— 只做微调，不让「关系好」把负面情绪全抹掉。
 * ⚠️ 幅度刻意压小：关系应该像背景色，不是滤镜。
 */
export function relationGain(rel) {
  const r = { ...DEFAULT_RELATION, ...(rel || {}) }
  return +(0.85 + 0.3 * ((r.affinity + r.trust) / 2)).toFixed(4)
}

/**
 * 关系封门：哪些情绪不该出现在「我 vs 用户」这一维。
 *
 * ⭐ 2026-11-04 用户先放开'anger'，再说「都放开」⇒ 现在**一个都不封**。
 *   我原本留了三条（怨气/幸灾乐祸/恨），理由是「对事生气可以，对人记恨不行」，
 *   但用户明确要生动、不要我自我审查 —— 这条边界交给情绪本身的衰减去管：
 *   怨气/恨这类会走 ANGER 类别（τ 长），真出现也藏不住，能看见就能谈。
 *   ⚠️ 保留这个 Set 的**结构**（不删函数），以后要重新封哪条，往里加一个词就行。
 */
export const FORBIDDEN_TOWARD_USER = new Set()   // ⭐ 2026-11-04 用户：「都放开」

export function allowedTowardUser(enList) {
  return (enList || []).filter((e) => !FORBIDDEN_TOWARD_USER.has(e))
}
