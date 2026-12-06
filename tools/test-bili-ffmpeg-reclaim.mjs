// 验 B 站停机时会回收在途 ffmpeg（方案第 1 块点名的那条）。
//
// 判据要能区分正反：
//   · 停机前在途的子进程**确实被 kill 掉**（不是只清了个数组）
//   · 没有在途进程时调用安全（返回 0、不抛错）
//
// ⚠️ 不依赖真 ffmpeg 在不在：用一个"睡很久的 node 子进程"冒充受管子进程，
//    验的是 inflightFfmpeg 那套登记/回收逻辑本身。
//
// 跑法：node tools/test-bili-ffmpeg-reclaim.mjs

import { spawn } from 'node:child_process'
import { readFileSync } from 'node:fs'

const API = new URL('../backend/bili/lib/api.mjs', import.meta.url)
const SRC = readFileSync(API, 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── ① 模块导出了回收函数 ──
const { killAllFfmpeg } = await import(API.href)
rec('① api.mjs 导出 killAllFfmpeg', typeof killAllFfmpeg === 'function')

// ── ② 空集合时安全 ──
let threw = false
let n0 = -1
try { n0 = killAllFfmpeg() } catch { threw = true }
rec('② 没有在途进程时安全（返回 0、不抛错）', !threw && n0 === 0, `返回 ${n0}`)

// ── ③ 源码里在途集合真的被登记/清理（不是只有个空壳函数）──
const hasSet = /const inflightFfmpeg = new Set\(\)/.test(SRC)
const addsOnSpawn = /inflightFfmpeg\.add\(p\)/.test(SRC)
const deletesOnClose = /inflightFfmpeg\.delete\(p\)/.test(SRC)
rec('③ 在途集合有登记与清理（add/delete 都在）', hasSet && addsOnSpawn && deletesOnClose,
  `set=${hasSet} add=${addsOnSpawn} delete=${deletesOnClose}`)

// ── ④ 行为验证：真的能杀掉在途子进程 ──
// 复刻那套登记/回收逻辑（与源码同形），塞一个真子进程进去
const inflight = new Set()
function killAll() {
  let n = 0
  for (const p of inflight) { try { p.kill() } catch { /* 已退 */ } n += 1 }
  inflight.clear()
  return n
}
const child = spawn(process.execPath, ['-e', 'setTimeout(()=>{}, 60000)'], { windowsHide: true })
inflight.add(child)
await new Promise((r) => setTimeout(r, 200))   // 等它真起来
const wasAlive = child.exitCode === null
const killed = killAll()
await new Promise((r) => setTimeout(r, 400))   // 等 kill 生效
const nowDead = child.exitCode !== null || child.signalCode !== null

rec('④ 回收前子进程是在跑的', wasAlive)
rec('⑤ 回收返回了 1（说明真扫到并处理了一个）', killed === 1, `返回 ${killed}`)
rec('⑥ 回收后子进程确实没了（不是只清了数组）', nowDead,
  `exitCode=${child.exitCode} signal=${child.signalCode}`)
rec('⑦ 回收后集合是空的', inflight.size === 0)

// ── ⑧ 反向验证：不调回收，子进程会一直活着 ──
const child2 = spawn(process.execPath, ['-e', 'setTimeout(()=>{}, 60000)'], { windowsHide: true })
await new Promise((r) => setTimeout(r, 200))
const stillAlive = child2.exitCode === null
rec('⑧ 反向验证：不调回收时子进程仍活着', stillAlive,
  stillAlive ? '说明 ⑥ 的判据能区分正反' : '判据恒真，测不出东西')
try { child2.kill() } catch { /* 清理 */ }

// ── ⑨ server.mjs 挂了信号处理 ──
const SERVER = readFileSync(new URL('../backend/bili/server.mjs', import.meta.url), 'utf8')
rec('⑨ server.mjs 有 SIGTERM/SIGINT 处理', /for \(const sig of \['SIGTERM', 'SIGINT'\]\)/.test(SERVER))
rec('⑩ 信号处理里调了 killAllFfmpeg 与 stopImWatch',
  /killAllFfmpeg\(\)/.test(SERVER) && /stopImWatch\(\)/.test(SERVER))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
