// 中文/多语情绪分类：把「用户说了什么」读成 28 维情绪分布。
//
// 为什么需要它（2026-11-03 起因）：
//   现有情绪只读「我自己这一轮的结算句」，完全没有读用户说了什么。
//   实测 A 路（bge-small-zh 词表投影）分辨不出「愤怒/失望/中性」——
//   「你他妈怎么又搞错了」投到焦虑(距0.041)、「算了，不用管了」投到期待。
//   词表只有 25 个词、bge 语义轴把负向词压成一坨，这条路做不成事。
//
// 选型：Horizon-Labs/multilingual-emotions-small（Apache-2.0，141M，mmBERT-small）
//   · 28 个 GoEmotions 标签，与 vector.mjs 的 LABEL_TO_WORD **完全对得上**，零改动映射
//   · README 明确列 zh；BRIGHTER 中文 macro-F1 0.432(6类)/0.493(4类)
//   · 有 int8 onnx（256MB）+ tokenizer.json + 每标签独立阈值 thresholds.json
//   · ⚠️ 同候选里 jdp8/multilingual_go_emotions-ONNX 下载量只有 105、训练语言不含中文，
//     Johnson8187/Chinese-Emotion 无 onnx（要 Python + torch）⇒ 都不适配本机。
//
// 为什么用 thresholds.json 而不是 0.5：
//   GoEmotions 是**多标签 sigmoid**，稀有标签（grief/pride/relief/nervousness）
//   的概率天然偏低，用 0.5 会永远判不出来。作者在验证集上逐标签调过阈值。
import fs from 'node:fs'
import { join } from 'node:path'
import { Tokenizer } from 'tokenizers'
import * as ort from 'onnxruntime-node'
import { ROOT_DIR } from '../paths.mjs'

const MODEL_DIR = () => process.env.MEM3_TEXTEMO_MODEL || join(ROOT_DIR, 'models', 'emomult-v1')

let _tok = null
let _sess = null
let _labels = null
let _thr = null
let _ekman = null
let _failed = false
let _initPromise = null

export async function initTextEmoModel() {
  if (_sess) return true
  if (_failed) return false
  if (_initPromise) return _initPromise
  _initPromise = (async () => {
    try {
      const dir = MODEL_DIR()
      const onnx = join(dir, 'model_quantized.onnx')
      const tokFile = join(dir, 'tokenizer.json')
      const cfgFile = join(dir, 'config.json')
      if (!fs.existsSync(onnx) || !fs.existsSync(tokFile) || !fs.existsSync(cfgFile)) {
        _failed = true
        return false
      }
      const cfg = JSON.parse(fs.readFileSync(cfgFile, 'utf8'))
      _labels = Object.entries(cfg.id2label || {})
        .sort((a, b) => Number(a[0]) - Number(b[0]))
        .map(([, v]) => v)
      const thrFile = join(dir, 'thresholds.json')
      _thr = fs.existsSync(thrFile) ? JSON.parse(fs.readFileSync(thrFile, 'utf8')) : {}
      const ekFile = join(dir, 'ekman_mapping.json')
      _ekman = fs.existsSync(ekFile) ? JSON.parse(fs.readFileSync(ekFile, 'utf8')) : null

      _tok = Tokenizer.fromFile(tokFile)
      _tok.setTruncation(128)
      _sess = await ort.InferenceSession.create(onnx, { executionProviders: ['cpu'] })
      return true
    } catch (e) {
      _failed = true
      _err = String(e && e.message)
      return false
    }
  })()
  return _initPromise
}

let _err = null
export function textEmoError() { return _err }

/**
 * 读一句中文 → 28 维分布 + 过阈值的标签。
 * @param {string} text
 * @param {object} opts {topK, minP}
 * @returns {Promise<{ok:boolean, dist:Array<{label,p}>, items:Array<{label,p}>, ekman:object, reason?:string}>}
 */
export async function classifyText(text, opts = {}) {
  const ready = await initTextEmoModel()
  if (!ready) return { ok: false, dist: [], items: [], ekman: null, reason: 'model-not-available: ' + (_err || '') }

  const s = String(text || '').slice(0, 500)
  if (!s.trim()) return { ok: false, dist: [], items: [], ekman: null, reason: 'empty' }

  const enc = await _tok.encode(s)
  const ids = enc.getIds()
  const mask = enc.getAttentionMask()
  const L = ids.length
  if (L === 0) return { ok: false, dist: [], items: [], ekman: null, reason: 'empty-ids' }

  const T = (arr) => new ort.Tensor('int64', BigInt64Array.from(arr.map((x) => BigInt(x))), [1, L])
  const feeds = { input_ids: T(ids), attention_mask: T(mask) }
  // ModernBERT 通常不吃 token_type_ids；按模型实际输入名喂，别硬塞
  if (_sess.inputNames.includes('token_type_ids')) feeds.token_type_ids = T(new Array(L).fill(0))

  const r = await _sess.run(feeds)
  const outName = _sess.outputNames[0]
  const logits = Array.from(r[outName].data)

  // GoEmotions 是多标签 sigmoid（不是 softmax）
  const probs = logits.map((v) => 1 / (1 + Math.exp(-v)))
  const dist = probs.map((p, i) => ({ label: _labels[i] || `#${i}`, p: +p.toFixed(4) }))
    .sort((a, b) => b.p - a.p)

  const topK = Number(opts.topK ?? 5)
  // ⚠️ minP 是**下限**，不是替代阈值（2026-11-04 改）：
  //    读他的话要「宁可漏、不要乱报」，所以给一个绝对下限 0.3；
  //    但仍要满足该标签自己的阈值（nervousness 阈值 0.62，0.4 不该算命中）。
  //    ⇒ 实际门槛 = max(minP, 该标签阈值)。
  const minP = opts.minP == null ? 0 : Number(opts.minP)
  const items = dist
    .filter((x) => x.label !== 'neutral')
    .filter((x) => x.p >= Math.max(minP, _thr[x.label] ?? 0.3))
    .slice(0, topK)
    // 把该标签的阈值一起交出去：下游算 importance 要「超出阈值多少倍」，
    // 不是裸概率（28 个标签阈值差 0.1–0.62，裸概率没可比性）
    .map((x) => ({ ...x, thr: _thr[x.label] ?? 0.3 }))

  const byLabel = Object.fromEntries(probs.map((p, i) => [_labels[i], p]))
  const ekman = _ekman
    ? Object.fromEntries(Object.entries(_ekman).map(([emo, ls]) => [emo, +Math.max(...ls.map((l) => byLabel[l] || 0)).toFixed(4)]))
    : null

  const neutralP = +(byLabel['neutral'] || 0).toFixed(4)
  return { ok: true, dist, items, ekman, neutral: neutralP, top: dist.slice(0, 4) }
}

/** 主情绪（过了阈值的最高那条），没有就 null */
export function primaryOf(res) {
  if (!res || !res.ok || !res.items?.length) return null
  return res.items[0]
}

export { MODEL_DIR }
