// 向量编码：bge-small-zh-v1.5（ONNX）+ CLS 池化 + L2 归一化
// 与记忆库2.0 的 语义.py 保持同一套口径（同一 tokenizer.json、同一量化模型、同一池化方式），
// 这样两边的检索数字才可比。
import { Tokenizer } from 'tokenizers'
import * as ort from 'onnxruntime-node'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { modelDir as defaultModelDir } from './paths.mjs'

const MAX_LEN = 512

let _tok = null
let _sess = null
let _dim = 0

function assertModel(dir) {
  const onnx = join(dir, 'onnx', 'model_quantized.onnx')
  const tok = join(dir, 'tokenizer.json')
  if (!existsSync(onnx)) throw new Error('找不到模型文件: ' + onnx)
  if (!existsSync(tok)) throw new Error('找不到分词器: ' + tok)
  return { onnx, tok }
}

/** 懒加载：第一次调用时才载入模型（服务启动快，不卡启动） */
export async function init(modelDir = defaultModelDir()) {
  if (_sess) return { dim: _dim, loaded: true }
  const { onnx, tok } = assertModel(modelDir)
  _tok = Tokenizer.fromFile(tok)
  _tok.setTruncation(MAX_LEN)
  _sess = await ort.InferenceSession.create(onnx, { executionProviders: ['cpu'] })
  _dim = 0
  return { dim: 0, loaded: true }
}

/** 编码一批文本 → 归一化后的向量数组（每个是 Float32Array） */
export async function embed(texts) {
  if (!_sess) await init()
  const list = Array.isArray(texts) ? texts : [texts]
  if (list.length === 0) return []

  // ⚠️ 2026-10-31 实测：tokenizers 的 encode 返回的是 Promise（不是同步 Encoding），
  //    必须 await；这里改用 encodeBatch，一次批量更快。
  const encodings = await _tok.encodeBatch(list)
  const maxLen = Math.max(...encodings.map(e => e.getIds().length))
  const n = encodings.length

  const ids = new BigInt64Array(n * maxLen)
  const mask = new BigInt64Array(n * maxLen)
  for (let i = 0; i < n; i++) {
    const e = encodings[i]
    const ei = e.getIds()
    const em = e.getAttentionMask()
    for (let j = 0; j < maxLen; j++) {
      ids[i * maxLen + j] = BigInt(j < ei.length ? ei[j] : 0)
      mask[i * maxLen + j] = BigInt(j < em.length ? em[j] : 0)
    }
  }

  const feeds = {
    input_ids: new ort.Tensor('int64', ids, [n, maxLen]),
    attention_mask: new ort.Tensor('int64', mask, [n, maxLen]),
  }
  // 有些导出模型要 token_type_ids，有就喂
  const inputNames = _sess.inputNames || []
  if (inputNames.includes('token_type_ids')) {
    feeds.token_type_ids = new ort.Tensor('int64', new BigInt64Array(n * maxLen), [n, maxLen])
  }

  const out = await _sess.run(feeds)
  const hidden = out[Object.keys(out)[0]]           // [n, maxLen, dim]
  const dim = hidden.dims[2]
  const data = hidden.data
  _dim = dim

  const vecs = []
  for (let i = 0; i < n; i++) {
    // BGE 用 CLS 池化：取第 0 个 token
    const v = new Float32Array(dim)
    const base = i * maxLen * dim
    for (let d = 0; d < dim; d++) v[d] = data[base + d]
    // L2 归一化
    let norm = 0
    for (let d = 0; d < dim; d++) norm += v[d] * v[d]
    norm = Math.sqrt(norm) || 1
    for (let d = 0; d < dim; d++) v[d] = v[d] / norm
    vecs.push(v)
  }
  return vecs
}

/** 便于外部判断有没有初始化过 */
export function status() {
  return { loaded: _sess !== null, dim: _dim, maxLen: MAX_LEN }
}
