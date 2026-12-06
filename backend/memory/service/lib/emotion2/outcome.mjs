// 成果度：把英文结算句送进 goemotions 模型，拿 28 维分布 → 正负净和。
//
// 为什么用英文：实测过中文会让模型的 ByteLevel BPE 把每个汉字切成 UTF-8 字节碎片
//   （tokens: ["å¤","ª","æ","£"]），28 个标签全判 neutral(0.97)。
//   结算句是我们自己生成的，写英文零成本，不用为此换模型。
//
// 为什么模型只做这一件事：实测它读「费劲」读不准（Many retries 只给 0.52，
//   First attempt 反而给 0.35 负向），但读「成没成」很准
//   （succeeded → pos=1.38；failed → neg=1.35，差 1.3）。
//   分工：模型读语言，算术读事实。
import fs from 'node:fs'
import { join } from 'node:path'
import { Tokenizer } from 'tokenizers'
import * as ort from 'onnxruntime-node'
import { ROOT_DIR } from '../paths.mjs'

const MODEL_DIR = () => process.env.MEM3_EMO_MODEL || join(ROOT_DIR, 'models', 'goemotions-v1')

/** 正向 / 负向标签分组。neutral 两边都不算，用来判「有没有情绪」。 */
const POS_TAGS = ['joy', 'approval', 'admiration', 'gratitude', 'optimism', 'pride', 'relief', 'excitement', 'amusement', 'love', 'caring']
const NEG_TAGS = ['disappointment', 'annoyance', 'anger', 'sadness', 'disapproval', 'remorse', 'disgust', 'fear', 'nervousness', 'grief', 'embarrassment']

let _tok = null
let _sess = null
let _labels = null
let _temp = 0.72
let _failed = false

/** 异步初始化（InferenceSession.create 必须 await） */
let _initPromise = null
export async function initOutcomeModel() {
  if (_sess) return true
  if (_failed) return false
  if (_initPromise) return _initPromise
  _initPromise = (async () => {
    try {
      const dir = MODEL_DIR()
      const onnx = join(dir, 'model_quantized.onnx')
      const tokFile = join(dir, 'tokenizer.json')
      const calibFile = join(dir, 'calib.json')
      if (!fs.existsSync(onnx) || !fs.existsSync(tokFile) || !fs.existsSync(calibFile)) {
        _failed = true
        return false
      }
      const calib = JSON.parse(fs.readFileSync(calibFile, 'utf8'))
      _labels = calib.labels
      _temp = calib.temp || 0.72
      _tok = Tokenizer.fromFile(tokFile)
      _tok.setTruncation(128)
      _sess = await ort.InferenceSession.create(onnx, { executionProviders: ['cpu'] })
      return true
    } catch (e) {
      _failed = true
      return false
    }
  })()
  return _initPromise
}

/**
 * 给一句英文结算句打分。
 * @returns {Promise<{ok:boolean, pos:number, neg:number, neutral:number, top:Array, reason?:string}>}
 */
export async function scoreOutcome(text) {
  const ready = await initOutcomeModel()
  if (!ready) return { ok: false, pos: 0, neg: 0, neutral: 1, top: [], reason: 'model-not-available' }

  const enc = await _tok.encode(String(text || '').slice(0, 400))
  const ids = enc.getIds()
  const mask = enc.getAttentionMask()
  const L = ids.length
  if (L === 0) return { ok: false, pos: 0, neg: 0, neutral: 1, top: [], reason: 'empty' }

  const T = (arr) => new ort.Tensor('int64', BigInt64Array.from(arr.map((x) => BigInt(x))), [1, L])
  const feeds = { input_ids: T(ids), attention_mask: T(mask) }
  if (_sess.inputNames.includes('token_type_ids')) feeds.token_type_ids = T(new Array(L).fill(0))

  const r = await _sess.run(feeds)
  const logits = Array.from(r[_sess.outputNames[0]].data)
  const probs = logits.map((v) => 1 / (1 + Math.exp(-v / _temp)))

  const idx = (name) => _labels.indexOf(name)
  const sumOf = (tags) => tags.reduce((s, t) => s + (probs[idx(t)] || 0), 0)

  const pos = +sumOf(POS_TAGS).toFixed(4)
  const neg = +sumOf(NEG_TAGS).toFixed(4)
  const neutral = +(probs[idx('neutral')] || 0).toFixed(4)
  const top = probs.map((p, i) => ({ label: _labels[i], p: +p.toFixed(3) }))
    .sort((a, b) => b.p - a.p).slice(0, 4)

  // ⭐ 全量分布也交出去：下游要拿它直接投影到 VA，不能压成正负两个数
  //    （压了会丢信息 —— 实测「disappointment 0.84」压完变成「愤怒」，错得很明显）
  const dist = probs.map((p, i) => ({ label: _labels[i], p: +p.toFixed(4) }))

  return { ok: true, pos, neg, neutral, top, dist }
}

/**
 * 成果度：0=彻底没成，1=完美完成。
 * 规则：正负净和归一化；两边都低（都是 neutral）⇒ 0.5（没明显成败）。
 */
export function outcomeFromScore(score) {
  if (!score || !score.ok) return 0.5
  const { pos, neg } = score
  const total = pos + neg
  if (total < 0.15) return 0.5           // 都没什么情绪 ⇒ 中性
  return +Math.min(1, Math.max(0, pos / total)).toFixed(4)
}

export { POS_TAGS, NEG_TAGS, MODEL_DIR }
