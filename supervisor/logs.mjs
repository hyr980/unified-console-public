// 日志：内存环形缓冲 + 按天落盘。
//
// ⚠️ 为什么要有 seq：桌面界面的日志页要「断线按序号续接」。
//    没有序号就只能按时间去猜，而同一毫秒可能有十几行（启动阶段就是），
//    猜出来的续接会重复或漏行。序号由写入方单调递增分配，读者传 sinceSeq 即可。
//
// ⚠️ 为什么不只写到文件：日志页要实时追加，每次扫文件既慢又会读到半行。
//    内存里存最近 RING 条供实时接口用；文件只当历史归档（人工查、出事故时翻）。

import { appendFileSync, mkdirSync, existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { CONTROL_DATA } from '../shared/env.mjs'

const RING = 2000
const LOG_DIR = join(CONTROL_DATA, 'logs')

const buf = []
// ⚠️ seq 必须跨重启单调（2026-11-17 修）：
//    界面的日志页靠 `sinceSeq` 续接，重启后 seq 若从 1 重新数，
//    客户端拿着重启前的 lastSeq(比如 188) 来问 ⇒ **一条都拿不到**，
//    而且它不会发现自己在丢东西（只会觉得"重启后没日志了"）。
//    做法：启动时把今天那份日志的最后一行读出来，用它的 seq 当起点。
//    ⚠️ 只读**今天**的：跨天重启时昨天那批序号本来就该作废
//       （客户端也会因为日期变了重新拉全量）。
function seedSeq() {
  try {
    const f = dayFile()
    if (!existsSync(f)) return 0
    const text = readFileSync(f, 'utf8')
    const lines = text.trimEnd().split('\n')
    for (let i = lines.length - 1; i >= 0; i -= 1) {
      try {
        const o = JSON.parse(lines[i])
        if (Number.isFinite(o.seq)) return Number(o.seq)
      } catch { /* 半行（进程被砍在写入中间）：往上找 */ }
    }
  } catch { /* 读不到就从 0 开始，最坏情况是这一次续接丢几行 */ }
  return 0
}

let seq = seedSeq()

function dayFile(d = new Date()) {
  const p = (x) => String(x).padStart(2, '0')
  return join(LOG_DIR, `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}.jsonl`)
}

export function log(level, service, message, extra) {
  const row = {
    seq: ++seq,
    ts: new Date().toISOString(),
    level,          // debug | info | warn | error
    service,        // supervisor | office | memory | mcp | host
    message: String(message),
  }
  if (extra !== undefined) row.extra = extra
  buf.push(row)
  if (buf.length > RING) buf.splice(0, buf.length - RING)
  // ⭐ 先推给 SSE 订阅者，再落盘：实时性优先，落盘是旁路（失败也不影响推送）
  fanout(row)
  // 落盘失败不影响服务：日志是旁路，不该把主链路带崩
  try {
    mkdirSync(LOG_DIR, { recursive: true })
    appendFileSync(dayFile(), JSON.stringify(row) + '\n', 'utf8')
  } catch { /* 旁路 */ }
  // 控制台输出（前台跑时看得见）
  if (process.env.CONSOLE_LOG_STDOUT !== '0') {
    const t = row.ts.slice(11, 19)
    process.stdout.write(`[${t}] ${level.toUpperCase().padEnd(5)} ${service.padEnd(10)} ${row.message}\n`)
  }
  return row
}

export const info = (svc, msg, extra) => log('info', svc, msg, extra)
export const warn = (svc, msg, extra) => log('warn', svc, msg, extra)
export const error = (svc, msg, extra) => log('error', svc, msg, extra)
export const debug = (svc, msg, extra) => log('debug', svc, msg, extra)

/** 缓冲里还能给的最老 seq（前端拿它判断"我漏的那段还在不在"） */
export function oldestSeq() {
  return buf.length ? buf[0].seq : seq
}

/** 缓冲里 seq > fromSeq 的那些（SSE 连上时先补这一段） */
export function since(fromSeq = 0) {
  const n = Number(fromSeq) || 0
  return buf.filter((r) => r.seq > n)
}
export function readLogs({ sinceSeq = 0, service, level, limit = 500 } = {}) {
  const out = []
  for (const r of buf) {
    if (r.seq <= sinceSeq) continue
    if (service && r.service !== service) continue
    if (level && r.level !== level) continue
    out.push(r)
  }
  const total = out.length
  const sliced = out.length > limit ? out.slice(out.length - limit) : out
  return { lines: sliced, lastSeq: seq, dropped: total - sliced.length }
}

export function currentSeq() {
  return seq
}

// ─────────────── 实时订阅（SSE）───────────────
//
// ⭐ 为什么要有它（2026-11-18）：日志页原来是每秒轮询 `/logs?sinceSeq=`。
//    三个具体代价：
//      ① 没新日志时也在打请求，界面开着一天就是几万次空请求；
//      ② 轮询间隔决定延迟，调小就费，调大就"日志卡着不动"；
//      ③ 每次都要重新走一遍过滤 + 切片，而绝大多数时候返回空。
//    SSE 反过来：**有日志才推**，没日志时连接上什么都不发生。
//
// ⚠️ 但**轮询那条路不能删**（别顺手清理它）：
//      · 它按 seq 续接，是"断线补齐"的唯一手段（SSE 断线期间的事件没人存着）；
//      · 它支持服务端过滤（service/level），SSE 每个订阅者只看自己那份过滤结果；
//      · 有些客户端（脚本、curl）拿不了 SSE。
//    ⇒ 两条并存：SSE 管实时，轮询管补齐。客户端连上 SSE 时先按 lastSeq 用**一次**轮询补齐缺口。
const subscribers = new Set()

/**
 * 订阅。返回取消函数。
 *
 * @param {object} opts {service, level, fromSeq}
 *   ⚠️ 事件是**内存环形缓冲里的**（2000 条），不是全部历史。fromSeq 比缓冲还旧时，
 *      会把缓冲里能给的都给出去，并在开头明说"中间可能缺了一段"。
 */
export function subscribe(opts = {}, onEvent) {
  const sub = {
    service: opts.service || null,
    level: opts.level || null,
    fromSeq: Number(opts.fromSeq || 0),
  }
  const entry = { sub, onEvent }
  subscribers.add(entry)
  return () => { subscribers.delete(entry) }
}

/** 新日志落进来时推给谁（由 log() 调） */
function fanout(row) {
  if (!subscribers.size) return
  for (const { sub, onEvent } of subscribers) {
    if (sub.service && row.service !== sub.service) continue
    if (sub.level && row.level !== sub.level) continue
    try { onEvent(row) } catch { /* 某个订阅者死了不该影响别人 */ }
  }
}
