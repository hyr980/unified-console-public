// 费劲度：纯算术，不碰模型。
//
// 为什么不用模型读「费不费劲」：实测过，模型对「Many retries」只给 0.52 负向，
// 对「First attempt」反而给 0.35 —— 它读的是词的情感色彩，不是这轮干活顺不顺。
// 费劲是**客观事实**（几步、几次失败、想了多少字），交给算术。
//
// 核心：不比绝对值，比「和最近比」。这是享乐适应的工程版——
// 参照点自己会漂（一直很顺时，稍微不顺就觉得费劲；一直很难时，正常难度反而觉得轻松）。

/** 滑动窗口：用最近多少轮当参照点 */
const BASELINE_WINDOW = 20

/** 把一组数归一化到 z-score（均值 0、标准差 1） */
function zscores(values) {
  const n = values.length
  if (n === 0) return []
  const mean = values.reduce((a, b) => a + b, 0) / n
  const variance = values.reduce((a, b) => a + (b - mean) ** 2, 0) / n
  const sd = Math.sqrt(variance) || 1
  return values.map((v) => (v - mean) / sd)
}

/**
 * 从一轮的客观事实算出「费劲度」。
 * @param {object} round  本轮事实 {steps, toolCalls, toolFails, reasoningChars}
 * @param {object[]} history 最近的历史轮（含本轮也可）
 * @returns {{ effort: number, parts: object }}
 *   effort ∈ [0,1]，0=轻松，1=极费劲
 */
export function effortOf(round, history = []) {
  const window = history.slice(-BASELINE_WINDOW)
  const pool = window.length >= 3 ? window : []   // 少于 3 条就别比，先给中间值

  // 三个原始指标。都用「每步平均」的形态，避免长轮天然显大。
  const steps = Number(round.steps) || 0
  const tools = Number(round.toolCalls) || 0
  const fails = Number(round.toolFails) || 0
  const chars = Number(round.reasoningChars) || 0

  // ① 每步工具数
  const toolsPerStep = steps > 0 ? tools / steps : 1
  // ② 总思考字数（⚠️ 用总数不用每步平均：绕圈的表现就是「想得多」，
  //    除以步数会把长轮压平 —— 实测「慢慢推进」40 步想 4 万字，
  //    每步平均只有 1000，跟轻松轮没差别，导致费劲度算成 0.07）
  const charsTotal = chars
  // ③ 失败率（最硬的负面信号）
  const failRate = tools > 0 ? Math.min(1, fails / tools) : 0

  const raw = { steps, toolsPerStep, charsTotal, failRate, fails }

  if (!pool.length) {
    // 没有历史：用绝对阈值粗判。思考量用**对数**压一下，避免长轮直接顶格。
    const charsScore = charsTotal > 0 ? Math.min(1, Math.log10(1 + charsTotal) / 5) : 0   // 10万字≈1
    const effort = Math.min(1, failRate * 0.55 + charsScore * 0.45)
    // 过程费劲度：同样不含失败率
    const stepScore = Math.min(1, Math.log10(1 + steps) / 2)   // 100步≈1
    const processEffort = Math.min(1, charsScore * 0.7 + stepScore * 0.3)
    return { effort: +effort.toFixed(4), processEffort: +processEffort.toFixed(4), parts: { ...raw, charsScore: +charsScore.toFixed(3), mode: 'absolute' } }
  }

  // 有历史：每个指标各自相对历史标准化，再按权重合成。
  // 权重：失败率最硬（0.5），思考量次之（0.35），工具密度最小（0.15）。
  const zTools = zscores([...pool.map((r) => (r.steps > 0 ? r.toolCalls / r.steps : 1)), toolsPerStep])
  const zChars = zscores([...pool.map((r) => r.reasoningChars || 0), charsTotal])
  const zFail = zscores([...pool.map((r) => (r.toolCalls > 0 ? Math.min(1, r.toolFails / r.toolCalls) : 0)), failRate])

  const zAvg = zTools.at(-1) * 0.15 + zChars.at(-1) * 0.35 + zFail.at(-1) * 0.5
  const effort = 1 / (1 + Math.exp(-zAvg))

  // ⭐ 另给一个「过程费劲度」：只含步数和思考量，**不含失败率**。
  //    为什么分开：四象限区分「挫败」和「懊悔」时问的是「过程费不费劲」，
  //    不是「结果坏不坏」。失败率已经体现在结果里了，再算进过程会把
  //    「4 步就放弃的失败」也判成费力 —— 实测出过这个错。
  const procZ = zTools.at(-1) * 0.3 + zChars.at(-1) * 0.7
  const processEffort = 1 / (1 + Math.exp(-procZ))

  return {
    effort: +effort.toFixed(4),
    processEffort: +processEffort.toFixed(4),
    parts: { ...raw, zTools: +zTools.at(-1).toFixed(3), zChars: +zChars.at(-1).toFixed(3), zFail: +zFail.at(-1).toFixed(3), procZ: +procZ.toFixed(3), mode: 'relative' },
  }
}

/**
 * 成果度：0=彻底没成，1=完美完成。
 * 来自模型对英文结算句的判断（后端算完 28 维分布后，把正负标签净和归一化）。
 * 这里只做归一化，不含逻辑。
 */
export function outcomeOf(posMass, negMass) {
  const total = posMass + negMass
  if (total <= 0) return 0.5            // 全是 neutral ⇒ 中性
  return +(posMass / total).toFixed(4)
}
