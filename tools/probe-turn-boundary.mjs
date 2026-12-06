// 探针：`agent/turn-stopping` 触发的那一刻，会话日志里那一轮的 `turn/end` 到了没有？
//
// 为什么必须实测：情绪结算想挂到 turn 边界上（那是唯一能保证"这一轮已经结束"的时刻），
// 但如果日志比钩子晚落盘，后端 `latestRound()` 仍然读不到 ⇒ 挂在边界上也白搭。
// 判据：同类事件的 `turn_stop`（诊断日志里，带毫秒）与日志里首次出现该轮 `turn/end` 的墙钟，差多少。
//
// 只读两个文件，不写、不碰库。跑法：node <此文件>   （Ctrl-C 结束）
import fs from 'node:fs'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'

// 路径全部靠环境变量给，不写死本机目录：
//   PROBE_SESS 某个会话的 session.v4.jsonl.zstd 绝对路径
//   PROBE_DIAG console-host 诊断日志路径（默认 <DSH_HOME>/console-host/reminder-diag.jsonl）
const DSH_HOME = process.env.DSH_HOME
  || join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data', 'dsh', 'data')
const SESS = process.env.PROBE_SESS || ''
const DIAG = process.env.PROBE_DIAG || join(DSH_HOME, 'console-host', 'reminder-diag.jsonl')

if (!SESS) {
  console.error('请用 PROBE_SESS 指定一个 session.v4.jsonl.zstd 的绝对路径')
  process.exit(2)
}

const mod = await import(pathToFileURL(join(import.meta.dirname, '..', 'backend', 'memory', 'service', 'lib', 'emotion2', 'session.mjs')).href)

let lastMtime = 0
const closedSeen = new Map()   // turn -> { visibleAt, eventTime }
const stopSeen = new Map()     // turn -> { at, t }
let diagOffset = 0
try { diagOffset = fs.statSync(DIAG).size } catch { /* 没有诊断文件就从 0 读 */ }

console.log('PROBE START', new Date().toISOString())

const readDiag = () => {
  try {
    const st = fs.statSync(DIAG)
    if (st.size <= diagOffset) return
    const fd = fs.openSync(DIAG, 'r')
    const len = st.size - diagOffset
    const buf = Buffer.alloc(len)
    fs.readSync(fd, buf, 0, len, diagOffset)
    fs.closeSync(fd)
    diagOffset = st.size
    for (const line of buf.toString('utf8').split('\n')) {
      if (!line.trim()) continue
      let j; try { j = JSON.parse(line) } catch { continue }
      if (j.tag !== 'turn_stop' || !Number.isFinite(j.turn)) continue
      if (!stopSeen.has(j.turn)) stopSeen.set(j.turn, { at: j.t, wall: new Date(j.t).toISOString() })
    }
  } catch { /* 文件正被写 */ }
}

const readSess = () => {
  try {
    const st = fs.statSync(SESS)
    if (st.mtimeMs === lastMtime) return
    lastMtime = st.mtimeMs
    const rounds = mod.roundsOf(mod.readZstdLines(SESS))
    for (const r of rounds.values()) {
      if (r.lastTime <= 0 || closedSeen.has(r.turn)) continue
      closedSeen.set(r.turn, { visibleAt: Date.now(), eventTime: r.lastTime })
      const stop = stopSeen.get(r.turn)
      const lagFromStop = stop ? (Date.now() - stop.at) : null
      console.log(
        'CLOSED turn=' + r.turn,
        'turnEndTime=' + new Date(r.lastTime).toISOString(),
        'visibleAt=' + new Date().toISOString(),
        stop ? ('stopAt=' + stop.wall + ' lagAfterStopMs=' + lagFromStop) : 'stopAt=(未见)',
        'steps=' + r.steps, 'chars=' + r.reasoningChars,
      )
    }
  } catch { /* 文件正被写 */ }
}

readDiag(); readSess()
setInterval(() => { readDiag(); readSess() }, 120)
setTimeout(() => { console.log('PROBE END'); process.exit(0) }, 3 * 3600 * 1000)
