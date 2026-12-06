// 情绪层：费劲 × 成果 → VAD
//
// 为什么要有这一层：老实现是「离散标签 + 硬编码 PAD 坐标」，算出 0.7 和 0.3
// 都只能印同一个词。这一层输出**连续 VAD**，贴词交给外面。
//
// 本层不引用任何具体情绪名 —— 它只产出一个三维坐标。
// 这样 pride 缺 PAD 坐标的问题根本不存在：我们不预先给情绪配坐标，
// 坐标是自己算出来的，词是事后贴上去的。

/**
 * 四象限 → VAD 的锚点。
 * 为什么是这四个坐标：用的是 Russell 环形模型（valence/arousal 二维）+ 支配度。
 * ⚠️ 这四个值是**我定的工作假设**，不是心理学实测值 —— 心理学界没有公认的
 *    「费劲×成果」四象限 PAD 表（那是用户提的工程概念）。校准手段：
 *    跑一段时间后看日志，哪个格子总是不像就调哪个，别当真理。
 */
const ANCHORS = {
  // 费劲低 + 成果高：爽（正面、中高唤醒）
  easyWin:  { v:  0.80, a:  0.50 },
  // 费劲高 + 成果高：成就感（正面，但**沉**——费力过后不亢奋）
  hardWin:  { v:  0.55, a:  0.05 },
  // 费劲高 + 成果低：挫败
  // ⚠️ 坐标按词表实测值定（不是按直觉）：bge 算出「挫败」是 (−1.04, 0.23)，
  //    即**低唤醒**。这跟「绕圈更激动」的直觉相反，但词表是投影实测得来的，
  //    我按实测调，不逼数据服从直觉。
  hardLoss: { v: -1.00, a:  0.25 },
  // 费劲低 + 成果低：懊悔（瞎胡闹、自责）
  // ⚠️ 同理：「懊悔」实测是 (−0.97, 0.53)，比挫败**更**唤醒 —— 自责是带情绪的。
  //    原来定 (−0.70, 0.30) 时贴出来是「愤怒」(−0.73, 0.40)，因为离愤怒更近。
  easyLoss: { v: -0.95, a:  0.55 },
  // 中间：平淡
  flat:     { v:  0.00, a:  0.00 },
}

const lerp = (a, b, t) => a + (b - a) * t
const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v))

/**
 * 由费劲度、成果度算连续 VA（贴词只用这两维）。
 *
 * ⚠️ 为什么没有 dominance：
 *   实测过用 bge 种子词造 dominance 轴，正面词的 dominance 全是负的
 *   （喜悦 −0.48、欣慰 −0.76），正交化后仍反 —— 这是模型语义空间的性质，
 *   再调种子词就是在拟合数据。所以贴词只用 v/a 两维（Russell 环形模型本来也只这两维），
 *   dominance 单独由费劲度给出，见 dominanceOf()。
 */
export function vadOf(effort, outcome) {
  const e = clamp(Number(effort) || 0, 0, 1)
  const o = clamp(Number(outcome) ?? 0.5, 0, 1)

  const wEasy = 1 - e, wHard = e
  const wWin = o, wLoss = 1 - o

  // 四角混合（只用 v/a）
  const mix = (k) =>
    ANCHORS.easyWin[k] * wEasy * wWin +
    ANCHORS.hardWin[k] * wHard * wWin +
    ANCHORS.easyLoss[k] * wEasy * wLoss +
    ANCHORS.hardLoss[k] * wHard * wLoss

  // 成果接近 0.5（没明显成败）⇒ 往「平淡」收敛，否则会凭空造情绪
  const certainty = Math.abs(o - 0.5) * 2
  const certainty2 = certainty * certainty

  const valence = lerp(ANCHORS.flat.v, mix('v'), certainty2)
  const arousal = lerp(ANCHORS.flat.a, mix('a'), certainty2)

  return {
    valence: +clamp(valence, -1, 1).toFixed(4),
    arousal: +clamp(arousal, -1, 1).toFixed(4),
  }
}

/**
 * 支配度：独立算，不靠模型。
 * 有依据的定义：**费力但做成了 = 掌握感强**；轻松搞砸 = 失控。
 * ⚠️ 这条是我定的工作假设，不是心理学实测值；跑久了看不顺眼就调系数。
 */
export function dominanceOf(effort, outcome) {
  const e = clamp(Number(effort) || 0, 0, 1)
  const o = clamp(Number(outcome) ?? 0.5, 0, 1)
  // 成了 ⇒ 正；费力且成了 ⇒ 更正（有分量）；没成 ⇒ 负，且越轻松越负（自责）
  return +clamp((o - 0.5) * 2 * (0.5 + e * 0.5), -1, 1).toFixed(4)
}

/**
 * 损失厌恶：同样的落差，往下掉比往上涨更疼。
 * 前景理论 λ≈2.25（Tversky & Kahneman 1992）。
 * 只作用于 valence：负向放大，正向不动。
 */
export function applyLossAversion(v) {
  const LAMBDA = 2.25
  if (v >= 0) return v
  return clamp(v * Math.sqrt(LAMBDA), -1, 1)   // 用 sqrt 是因为 λ 是「成本」倍数，
                                                // 直接乘会过冲（λ 定义在损失函数斜率上）
}

/**
 * 由「这一轮」和「上一轮基线」算出**落差**（RPE）。
 * 这是整个模型的核心：情绪是「相对基线的差」，不是绝对值。
 * 一直很顺 → 基线很高 → 稍微不顺就掉下来，那才叫情绪。
 *
 * @param {{v:number,a:number,d:number}} current 本轮 VAD
 * @param {{v:number,a:number,d:number}} baseline 基线 VAD
 * @param {number} eta 基线跟得多快（0.02~0.1）
 */
export function rpeOf(current, baseline, eta = 0.05) {
  const cur = { v: current.valence ?? current.v ?? 0, a: current.arousal ?? current.a ?? 0, d: current.dominance ?? current.d ?? 0 }
  const base = { v: baseline?.v ?? 0, a: baseline?.a ?? 0, d: baseline?.d ?? 0 }

  const rpe = {
    v: cur.v - base.v,
    a: cur.a - base.a,
    d: cur.d - base.d,
  }
  // 应用损失厌恶到落差
  rpe.v = applyLossAversion(rpe.v)

  // 基线漂移（享乐适应）：base ← base + η·(cur − base)
  const nextBase = {
    v: base.v + eta * (cur.v - base.v),
    a: base.a + eta * (cur.a - base.a),
    d: base.d + eta * (cur.d - base.d),
  }

  return {
    rpe: { v: +rpe.v.toFixed(4), a: +rpe.a.toFixed(4), d: +rpe.d.toFixed(4) },
    nextBaseline: { v: +nextBase.v.toFixed(4), a: +nextBase.a.toFixed(4), d: +nextBase.d.toFixed(4) },
  }
}

export { ANCHORS }
