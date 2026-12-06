// 把 goemotions 的 28 维分布直接当**情绪向量**：每个标签有 VA 坐标，加权平均出连续 VA。
//
// 为什么这么做（2026-11-02 实测教训）：
//   最初我把 28 维压成「正 / 负」两个标量，再自己造四象限锚点映射回 VA。
//   结果：模型明明读出来是 disappointment(0.84)，压成正负后丢掉具体情绪，
//   算出的 VA 落在「焦虑/愤怒」那片，贴出「轻松搞砸 ⇒ 愤怒」——错的。
//   ⇒ 不压缩。28 维分布本身就是向量，直接投影到 VA 空间，信息不丢。
//
// 标签坐标从哪来：GoEmotions 的 28 个英文标签 → 我们词表里的中文词 → 用词表的 VA。
//   没有直接对应的（如 admiration）用语义最近的词顶上，并标明是近似。

/** GoEmotions 标签 → 我们词表的英文 key（null = 该标签不参与 VA 计算，如 neutral） */
export const LABEL_TO_WORD = {
  // ⭐ 2026-11-04 重建：词表直接就是 GoEmotions 的 28 个标签（NRC-VAD 人类评分取 VA），
  //   所以映射变成恒等 —— 不再「approval 近似成满足」这种牵强对应。
  //   原来那套近似映射的三个病：① 正面词只有 9 个、最高效价 0.55 而负面到 -1.21（正负不对称）；
  //   ② 感激/期待被 bge 投影算成负数；③ 踏实/平静/欣慰 三个词没有任何标签喂给它，永远是死词。
  admiration: 'admiration', amusement: 'amusement', anger: 'anger', annoyance: 'annoyance',
  approval: 'approval', caring: 'caring', confusion: 'confusion', curiosity: 'curiosity',
  desire: 'desire', disappointment: 'disappointment', disapproval: 'disapproval', disgust: 'disgust',
  embarrassment: 'embarrassment', excitement: 'excitement', fear: 'fear', gratitude: 'gratitude',
  grief: 'grief', joy: 'joy', love: 'love', nervousness: 'nervousness', optimism: 'optimism',
  pride: 'pride', realization: 'realization', relief: 'relief', remorse: 'remorse',
  sadness: 'sadness', surprise: 'surprise',
  neutral: null,      // 不参与 VA（它是「没有情绪」）
}

/**
 * 28 维分布 → 连续 VA（加权平均）。
 * @param {object[]} probs [{label, p}] 归一化后的概率
 * @param {object[]} wordTable 词表 [{en, v, a}]
 * @returns {{va:{valence,arousal}, weight:number}}
 */
export function vaFromDistribution(probs, wordTable) {
  const byEn = new Map(wordTable.map((w) => [w.en, w]))
  let sw = 0, sv = 0, sa = 0

  for (const { label, p } of probs) {
    const mapped = LABEL_TO_WORD[label]
    if (!mapped) continue
    const w = byEn.get(mapped)
    if (!w) continue
    sw += p
    sv += p * w.v
    sa += p * w.a
  }

  if (sw <= 0) return { va: { valence: 0, arousal: 0 }, weight: 0 }
  return {
    va: { valence: +(sv / sw).toFixed(4), arousal: +(sa / sw).toFixed(4) },
    weight: +sw.toFixed(4),
  }
}

/**
 * 费劲度调制：模型只读了「结果句」，费劲带来的唤醒和低沉得我们自己加。
 * 有依据：唤醒度本来就跟投入强度相关（用力做过的事记得更牢、情绪更烈）。
 * 幅度刻意压小（±0.2），不让算术盖过模型。
 */
export function modulateByEffort(va, effort) {
  const e = Math.min(1, Math.max(0, Number(effort) || 0))
  const arousal = Math.min(1, Math.max(-1, va.arousal + (e - 0.5) * 0.4))
  // ⚠️ 符号别写反：费力应该把**正面压低、负面压深**（两头都往「更重」走）。
  //   一开始写成 `v - (v>0 ? e*0.12 : -e*0.12)`，负向那支等于 v+0.12（减轻），
  //    实测导致「绕圈搞砸」反而没「轻松搞砸」负 —— 明显不合常理。
  const valence = Math.min(1, Math.max(-1, va.valence - Math.sign(va.valence || 1) * e * 0.12))
  return { valence: +valence.toFixed(4), arousal: +arousal.toFixed(4) }
}
