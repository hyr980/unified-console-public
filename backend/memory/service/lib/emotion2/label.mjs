// 贴词层。
//
// 【主路】labelFromDistribution：模型的 28 维分布 → 情绪词。
//   为什么不用「VA → 最近邻」：实测那条路走不通。词表实测分布极度不均 ——
//   负向词有 9 个挤在 v≈−1 那一带，而 (−0.75, 0.2) 附近只有「焦虑」一个词，
//   于是任何轻度负面都被贴成「焦虑」。根因是 bge 语义投影把大部分负向词的 v
//   压得一样低，这个坐标系本身分辨力不够。
//   ⇒ 直接用模型原始分布：它说 disappointment 0.83，就是「失望 0.83」。不绕。
//
// 【兜底路】labelOf：连续 VA → 最近词（模型不可用时用，精度差但保证出数）。
import fs from 'node:fs'
import { fileURLToPath } from 'node:url'
import { dirname, join, resolve } from 'node:path'
import { LABEL_TO_WORD } from './vector.mjs'

const HERE = dirname(fileURLToPath(import.meta.url))
const ROOT = resolve(HERE, '..', '..', '..')

let _table = null

/**
 * 懒加载词表（首次用时读一次，之后常驻内存）。
 *
 * ⚠️ 词表是**可选依赖**：它由 NRC-VAD 词典派生，而 NRC-VAD 条款禁止再分发，
 *    所以本仓库不随包提供。缺文件时返回**空表**，让引擎走已有的
 *    「四象限锚点插值」兜底（engine.mjs 里那条纯算术路径），
 *    而不是抛错把情绪整条链炸掉。
 *    想启用：按 NOTICE.md 取得 NRC-VAD 后自行生成此文件。
 */
export function loadLexicon(path) {
  if (_table) return _table
  const p = path || process.env.MEM3_EMO_WORDVAD || join(ROOT, 'models', 'emotion-word-vad.json')
  try {
    const raw = JSON.parse(fs.readFileSync(p, 'utf8'))
    _table = raw.table.map((w) => ({ zh: w.zh, en: w.en, v: w.v, a: w.a, d: w.d ?? 0, category: w.category || 'NA' }))
  } catch {
    _table = []
  }
  return _table
}

const dist2 = (v1, a1, v2, a2) => (v1 - v2) ** 2 + (a1 - a2) ** 2

/**
 * 【主路】28 维分布 → 情绪词。
 * 按映射表把 GoEmotions 标签并到我们的词表（admiration/approval 等合并到具体词），
 * 权重相加后归一化。
 *
 * @param {Array<{label:string,p:number}>} dist 模型 28 维分布
 * @param {object} opts {maxItems, minWeight, lexiconPath}
 */
export function labelFromDistribution(dist, opts = {}) {
  const table = loadLexicon(opts.lexiconPath)
  const byEn = new Map(table.map((w) => [w.en, w]))
  const maxItems = Number(opts.maxItems ?? 3)
  const minWeight = Number(opts.minWeight ?? 0.1)

  const merged = new Map()
  for (const { label, p } of dist || []) {
    const target = LABEL_TO_WORD[label]
    if (!target) continue          // null / 未映射 ⇒ 不参与
    const w = byEn.get(target)
    if (!w) continue
    const cur = merged.get(target) || { zh: w.zh, en: w.en, weight: 0 }
    cur.weight += p
    merged.set(target, cur)
  }

  const total = [...merged.values()].reduce((s, x) => s + x.weight, 0)
  if (total <= 0) return { items: [], primary: null }

  const items = [...merged.values()]
    .map((x) => ({ ...x, weight: +(x.weight / total).toFixed(4) }))
    .sort((a, b) => b.weight - a.weight)

  const kept = items.filter((x) => x.weight >= minWeight).slice(0, maxItems)
  const final = kept.length ? kept : items.slice(0, 1)
  return { items: final, primary: final[0] || null }
}

/**
 * 【兜底路】连续 VA → 情绪词（模型不可用时）。精度差，只为保证能出数。
 */
export function labelOf(va, opts = {}) {
  const table = loadLexicon(opts.lexiconPath)
  const maxItems = Number(opts.maxItems ?? 3)
  const T = Number(opts.softmaxT ?? 0.03)
  const minWeight = Number(opts.minWeight ?? 0.12)

  const v = Number(va.valence) || 0
  const a = Number(va.arousal) || 0

  const scored = table.map((w) => ({
    zh: w.zh, en: w.en,
    dist: dist2(v, a, w.v, w.a),
  })).sort((x, y) => x.dist - y.dist)

  const exps = scored.map((s) => Math.exp(-s.dist / T))
  const sum = exps.reduce((x, y) => x + y, 0) || 1
  const weighted = scored.map((s, i) => ({ ...s, weight: +(exps[i] / sum).toFixed(4) }))

  const items = weighted.filter((w) => w.weight >= minWeight).slice(0, maxItems)
  return { items, primary: items[0] || null }
}

/**
 * 【后处理】四象限修正：模型读不出「费劲程度」对情绪名的影响，用费劲度补。
 *
 * ⚠️ 依据与边界（2026-11-02 实测）：
 *   模型对「The task failed」一律给 disappointment 0.83，
 *   不管前面写的是「绕了很多弯」还是「很快就放弃」——
 *   它读的是结果词，不是过程。而四象限要求这两种失败不一样：
 *     · 费力搞砸 = 挫败（frustration，咬牙）
 *     · 轻松搞砸 = 懊悔/失望（remorse，自责「瞎胡闹」）
 *   ⇒ 只在**失败侧**（valence < −0.3）用费劲度改写词名，成功侧不碰。
 *     这是补偿模型的能力缺口，不是覆盖模型。
 */
export function adjustByEffort(labels, effort, va) {
  const e = Number(effort) || 0
  const v = Number(va?.valence) || 0
  if (!labels?.items?.length) return labels
  // 只在明确失败、且模型贴的是「失望/难过」这一族时才改写
  if (v > -0.3) return labels
  const HEAD = labels.items[0]
  if (!['disappointment', 'sadness', 'dejected', 'gloomy'].includes(HEAD.en)) return labels

  const want = e >= 0.55 ? 'frustration' : 'remorse'
  if (HEAD.en === want) return labels

  // 换成目标词，权重给到模型原主词的 85%（保留一点不确定）
  const replacement = { zh: want === 'frustration' ? '挫败' : '懊悔', en: want, weight: +(HEAD.weight * 0.85).toFixed(4) }
  const rest = labels.items.slice(1).filter((x) => x.en !== replacement.en && x.en !== HEAD.en)
  const items = [replacement, ...rest].slice(0, 3)
  return { items, primary: items[0], adjusted: true }
}

/** 清缓存（测试用） */
export function resetLexicon() { _table = null }
