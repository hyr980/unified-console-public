// 心境层：情绪是快变量（分钟级），心境是慢变量（天级）。
//
// 依据（调研 23 §11.4–§11.6）：
//   · Haslbeck/Ryan/Dablander 2023（835 人 ESM 重分析）：个体内情绪时间序列**多峰、偏态**，
//     存在「平静态」和「激动态」两个 basin —— 一阶线性回归均值＝单峰模型，是统计上被否证的。
//   · van de Leemput 2014 (PNAS)：心境是具吸引子的非线性系统，有替代稳定态。
//   · Nair 2023 (Cell)：生理层面是「积分器维持状态」，不是「衰减器抹平状态」。
//
// ⇒ 所以这一层有两个跟老版本不同的地方：
//   ① **输入换了**：不吃「本轮 VA」，只吃「片段在这段时间里消退掉的量 × 效价」。
//      喂瞬时值等于把事件和底子又混成一锅，那就是 321 轮全「底子平稳」的病根。
//   ② **形状换了**：不是一个均值往回拉，是**双稳态 + 迟滞** —— 过了一条线就被吸进同号那个盆，
//      要拉回来得更大的反向推力。所以心情会「挂」一阵子，不会每轮来回抖。

/**
 * 推力归一：`sumV / (BASE + K*weight)`。
 * ⭐ 2026-11-04 标定（tmp/sweep.mjs + tmp/diag3.mjs）：
 *   单纯除常数（0.8）时，6 小时窗口里有十几条片段 ⇒ sum 常年 -2 上下 ⇒ 心境被怼死在 -0.4，
 *   整天「底子发沉」，跟从头到尾「底子平稳」是同一个毛病翻了个面。
 *   除以 (BASE + K×总幅度) 的效果是：
 *     · **量少而集中**的一阵（2 条重挫）→ 推力接近满格，心境能真被压下去；
 *     · **量大而杂乱**（十几条好坏掺着）→ 分母变大，自动稀释，不会因为"说得多"就一直沉。
 *   这才是我要的：情绪看的是「偏向哪边」，不是「说了多少」。
 */
const DRIVE_BASE = 0.35
const DRIVE_K = 0.6
/** 两个盆的中心位置 */
const BASIN = 0.42
/** 迟滞线：|v| 越过这条才被吸进盆里；以下会被拉回中性 */
const SEED = 0.1
/**
 * 每小时往盆心靠的速率。
 * ⚠️ 2026-11-04 实测定：0.35 会把心境**钉死在盆里**（60h 模拟里从 30h 到 60h 一格没动），
 *    因为它压过了衰减。改成 0.06 —— 盆只提供一点黏着感，让心情挂得住，但不能让它回不了家。
 */
const PULL_PER_H = 0.06

/**
 * 心境回中性的时间常数（小时）。研究给 1–3 天，取 36h（1.5 天）。
 * ⚠️ 2026-11-04：衰减用**真实 Δt**，不是「每轮 ×0.98」——后者把「隔 6 小时」和「隔 6 秒」算成一样。
 */
const DEFAULT_TAU_H = 36
/** 没有 dt 时的退路（粗略） */
const DEFAULT_DT_H = 0.25
/**
 * ⭐ 升/降两个速度：坏消息来得快、去得慢。
 * 2026-11-04 标定发现：单一 τ=36h 时，一小时只走 2.7%，一阵重挫在 48h 里也只把心境拽动 0.1 ——
 * 等于「怎么都不动」，跟原来「永远平稳」是同一个病。真实的状态是**快速反应 + 缓慢恢复**。
 * 上升（被情绪压力拉住）用 2.5h，回落继续用 36h。
 */
const TAU_RISE_H = 2.5
/**
 * 回家的位置：不是 0，是 +0.10。
 * 依据：人的基线心境**略偏正**（positivity offset，伴随型 AI 的实证调法也这么设）。
 * 设成 0 时，实测（sw2 扫参数）他多数话是「困惑/烦躁/不满」⇒ 底子长期压在 -0.2~-0.4，
 * 一整天「发沉」；而事实上他 81% 的消息是中性，不该把我长期按在底下。
 */
const HOME = 0.1

const clamp = (v, lo, hi) => Math.min(hi, Math.max(lo, v))

/**
 * 心境的「一句话底色」。
 * 分五档而不是三档：三档时中间那档太宽，永远只报「底子平稳」，等于没有信息。
 */
export function moodLabelOf(v) {
  const x = Number(v) || 0
  if (x >= 0.5) return '底子轻快'
  if (x >= 0.18) return '底子偏暖'
  if (x <= -0.5) return '底子压着'
  if (x <= -0.18) return '底子发沉'
  return '底子平稳'
}

/**
 * 更新心境。
 *
 * @param {{v:number,a:number}} prev 上一次心境
 * @param {{vSum:number,aSum:number,decayed:number}} drive 本区间的片段消退量（见 episodes.moodDrive）
 * @param {object} opts {tauH, dtHours}
 * @returns {{v:number, a:number, moodLabel:string}}
 */
export function updateMood(prev, drive, opts = {}) {
  const tauH = Number(opts.tauH ?? DEFAULT_TAU_H)
  const dtH = Number.isFinite(opts.dtHours) ? Math.max(0, Number(opts.dtHours)) : DEFAULT_DT_H

  const pv = Number(prev?.v ?? 0)
  const pa = Number(prev?.a ?? 0)

  // 推力 = 队列的净和（直接相加，同向的会叠加），归一后限幅
  const k = Number(opts.driveK ?? DRIVE_K) || DRIVE_K
  const base = Number(opts.driveBase ?? DRIVE_BASE) || DRIVE_BASE
  const denom = base + k * (Number(drive?.weight) || 0)
  const tv = clamp((Number(drive?.sumV) || 0) / denom, -1, 1)
  const ta = clamp((Number(drive?.sumA) || 0) / denom, -1, 1)

  // ① 按真实流逝时间向「此刻的情绪压力」靠近（τ=36h 的指数滑动平均）
  // 两步：① 先快速跟住「此刻的压力」（2.5h 时间常数）② 再按 36h 缓慢回落。
  // ⚠️ 不能写成 `pv*keep + tv*rise` 一步到位 —— 那样稳态会被算成 tv*rise/(1-keep)≈7×tv，
  //    直接怼到 ±1 不动（2026-11-04 实撞，扫参数时一眼就看见全 -1.00）。
  const keep = Math.exp(-dtH / tauH)
  const follow = 1 - Math.exp(-dtH / TAU_RISE_H)
  let nv = (pv + (tv - pv) * follow) * keep + HOME * (1 - keep)
  let na = (pa + (ta - pa) * follow) * keep

  // ② 双稳态 + 迟滞：越过 SEED 就被盆轻微吸住，否则回中性
  const pull = 1 - Math.exp(-PULL_PER_H * dtH)
  const target = Math.abs(nv) < SEED ? 0 : Math.sign(nv) * BASIN
  nv += (target - nv) * pull

  nv = clamp(nv, -1, 1)
  na = clamp(na, -1, 1)
  return {
    v: +nv.toFixed(4),
    a: +Number(na).toFixed(4),
    moodLabel: moodLabelOf(nv),
  }
}

/**
 * 情绪离基线多远 —— 「情绪强度」的真正来源。
 * 一直很顺（基线被抬到盆里）时，稍微不顺就是明显的负落差；反过来也一样。
 */
export function deviation(va, mood) {
  const dv = (Number(va?.valence) || 0) - (Number(mood?.v) || 0)
  const da = (Number(va?.arousal) || 0) - (Number(mood?.a) || 0)
  return {
    v: +dv.toFixed(4),
    a: +da.toFixed(4),
    magnitude: +Math.sqrt((dv * dv + da * da) / 2).toFixed(4),
  }
}

export { DEFAULT_TAU_H, BASIN, SEED }