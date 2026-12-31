// 从 Antigravity 的会话库里读上下文用量（2026-11-22）
//
// ⚠️⚠️ **为什么需要这个文件**（这是两宿主最大的真差别，别以为能照抄 DSH）：
//    DSH 那边有现成接口：`ctx.get('tokenMeter').contextPressure(session)`。
//    Antigravity 这边**钩子 payload 里没有任何 token 字段** ——
//    `hook.mjs` 能拿到的是 conversationId / workspacePaths / modelName / invocationNum /
//    initialNumSteps / lastUserInput / transcriptPath / stepIdx / toolName / toolInput /
//    terminationReason / continuationActive。**没有用量**。
//
//    用量藏在 `~/.gemini/antigravity/conversations/<conversationId>.db` 里，
//    表 `gen_metadata`，列 `data` 是 **protobuf BLOB**，得手解。
//
// ⚠️ 解析口径是**照 agy-capsule 那个现成插件反推的**（`sidecars/agy_capsule/server.mjs`
//    的 `parseGenRow` / `recordedTokenUsage`），不是我瞎猜字段号：
//      · `top.1`      → 本次生成记录的主结构 m1
//      · `m1.4`       → usage 子结构
//      · `usage.2`    → uncachedIn（未命中缓存的输入 token）
//      · `usage.5`    → cachedIn（命中缓存的输入 token）
//      · 上下文占用   = uncachedIn + cachedIn
//      · 窗口大小     = `m1.9.10.4`
//
// ⚠️⚠️ **这是脆的地方，必须在代码里写明**：那些字段号是从真实数据反推的，
//    宿主版本一变就可能失效。所以：
//      · 解不出来一律返回 null（**不猜**），绝不让"解错了"变成"报个假百分比去换会话"；
//      · 拿不到窗口大小时宁可放弃（判据层会当 `known:false` 处理，不提醒）。
//
// 实测（2026-11-22）：真实会话 09953e27… 连续三个样本
//   idx=322 上下文 142544 / 窗口 512000 = 27.8%
//   idx=323 上下文 143663 / 窗口 512000 = 28.1%
//   idx=324 上下文 144356 / 窗口 512000 = 28.2%
// 三个样本单调递增、数值合理 ⇒ 解析正确。

import { DatabaseSync } from 'node:sqlite'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import os from 'node:os'

/** 会话库所在目录（用户自定义安装时可用配置覆盖） */
export const DEFAULT_CONVERSATIONS_DIR = join(os.homedir(), '.gemini', 'antigravity', 'conversations')

// ─────────────── protobuf 最小手解 ───────────────
//
// ⚠️ 不引第三方库：这个宿主插件是零依赖的（`package.json` 里只有自己的名字），
//    而 protobuf 只需要读 varint 和 length-delimited 两种 wire type，几十行就够。

function readVarint(buf, i) {
  let v = 0
  let shift = 0
  while (i < buf.length) {
    const b = buf[i++]
    v += (b & 0x7f) * (2 ** shift)
    if (!(b & 0x80)) return [v, i]
    shift += 7
    if (shift > 63) break
  }
  throw new Error('varint-too-long')
}

/** 把一段 protobuf 解成 `Map<字段号, 值数组>`；解不动就停在那（不抛） */
function parsePbMap(buf) {
  const fields = new Map()
  if (!Buffer.isBuffer(buf) || !buf.length) return fields
  let i = 0
  while (i < buf.length) {
    let key
    try { [key, i] = readVarint(buf, i) } catch { break }
    const fn = Math.floor(key / 8)
    const wt = key % 8
    if (fn <= 0) break
    if (!fields.has(fn)) fields.set(fn, [])
    try {
      if (wt === 0) {
        let v
        ;[v, i] = readVarint(buf, i)
        fields.get(fn).push(v)
      } else if (wt === 2) {
        let len
        ;[len, i] = readVarint(buf, i)
        if (len < 0 || i + len > buf.length) break
        fields.get(fn).push(buf.subarray(i, i + len))
        i += len
      } else if (wt === 5) {
        if (i + 4 > buf.length) break
        fields.get(fn).push(buf.subarray(i, i + 4))
        i += 4
      } else if (wt === 1) {
        if (i + 8 > buf.length) break
        fields.get(fn).push(buf.subarray(i, i + 8))
        i += 8
      } else {
        // wire type 3/4/6/7：不认识就停 —— 继续读只会解出垃圾
        break
      }
    } catch { break }
  }
  return fields
}

/**
 * 从一条 `gen_metadata.data` 里取出用量。
 * @returns {{usedTokens:number, contextWindow:number}|null} 解不出就 null
 */
export function parseGenUsage(data) {
  if (!data) return null
  const buf = Buffer.isBuffer(data) ? data : Buffer.from(data)
  const top = parsePbMap(buf)
  if (!top.has(1)) return null
  const m1 = parsePbMap(top.get(1)[0])

  // 上下文占用 = 未命中缓存 + 命中缓存（两个都缺 ⇒ 这条没有用量，返回 null）
  if (!m1.has(4)) return null
  const usage = parsePbMap(m1.get(4)[0])
  if (!usage.has(2) && !usage.has(5)) return null
  const uncachedIn = Number(usage.get(2)?.[0] || 0)
  const cachedIn = Number(usage.get(5)?.[0] || 0)
  const usedTokens = uncachedIn + cachedIn
  if (!Number.isFinite(usedTokens) || usedTokens <= 0) return null

  // 窗口大小：m1.9.10.4。拿不到就是拿不到 —— 没有它算不出百分比
  let contextWindow = 0
  if (m1.has(9)) {
    const m9 = parsePbMap(m1.get(9)[0])
    if (m9.has(10)) {
      const m10 = parsePbMap(m9.get(10)[0])
      if (m10.has(4)) contextWindow = Number(m10.get(4)[0] || 0)
    }
  }
  if (!Number.isFinite(contextWindow) || contextWindow <= 0) return null

  return { usedTokens, contextWindow }
}

/**
 * 读某个会话**最近一次**生成记录的上下文用量。
 *
 * ⚠️ 只读（`readOnly: true`）：这是宿主的活数据，插件绝不写它。
 * ⚠️ 打不开（会话还没落盘、文件被占）就返回 null，不抛 —— 钩子里抛异常会影响对话。
 *
 * @param {string} conversationId
 * @param {{conversationsDir?: string}} [opts]
 * @returns {{usedTokens:number, contextWindow:number, percent:number}|null}
 */
export function readContextUsage(conversationId, opts = {}) {
  const dir = opts.conversationsDir || DEFAULT_CONVERSATIONS_DIR
  const id = String(conversationId || '').trim()
  if (!id) return null
  // 防路径穿越：会话 id 只该是 uuid 形态
  if (!/^[0-9a-zA-Z_-]+$/.test(id)) return null

  const file = join(dir, `${id}.db`)
  if (!existsSync(file)) return null

  let db = null
  try {
    db = new DatabaseSync(file, { readOnly: true })
    // 从新往旧找：最新那条才反映"现在用了多少"
    const rows = db.prepare('SELECT data FROM gen_metadata ORDER BY idx DESC LIMIT 5').all()
    for (const r of rows) {
      const u = parseGenUsage(r && r.data)
      if (u) {
        return { ...u, percent: +((u.usedTokens / u.contextWindow) * 100).toFixed(2) }
      }
    }
    return null
  } catch {
    // ⚠️ 一律吞掉：这个函数跑在钩子热路径上，抛异常会把整轮对话搞坏
    return null
  } finally {
    try { if (db) db.close() } catch { /* ignore */ }
  }
}
