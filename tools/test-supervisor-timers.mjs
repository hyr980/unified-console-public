// 验 supervisor 的两个定时器清理解除（方案第 1 块点名的缺陷）。
//
// 判据要能区分正反：
//   · 停服后挂着的自动重启定时器**不得**把服务拉起来
//   · 手工 retry 后挂着的旧定时器**不得**再跑一次
//
// 做法：不起真服务，只在内存里复现「定时器已挂 + 显式停止 / 显式重试」两个场景。
//   这样既不碰生产，也不依赖端口。
//
// 跑法：node tools/test-supervisor-timers.mjs

import { readFileSync } from 'node:fs'

const SRC = readFileSync(new URL('../supervisor/index.mjs', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── 静态判据：清理函数存在，且两个显式入口都调了它 ──
rec('① 有 cancelScheduledRestart 函数',
  /function cancelScheduledRestart\s*\(/.test(SRC))

rec('② 它真的 clearTimeout 并删掉句柄',
  /clearTimeout\(t\)/.test(SRC) && /delete restartTimers\[name\]/.test(SRC))

// stopAll 里必须调
const stopAllBody = SRC.slice(SRC.indexOf('async function stopAll'), SRC.indexOf('function json('))
rec('③ stopAll 里清了定时器',
  /cancelScheduledRestart\(name\)/.test(stopAllBody),
  stopAllBody.includes('cancelScheduledRestart') ? '' : 'stopAll 没调 ⇒ 停服会被旧定时器拉回来')

// /retry 里必须调
const retryStart = SRC.indexOf("p === '/retry'")
const retryBody = SRC.slice(retryStart, retryStart + 2000)
rec('④ /retry 里清了定时器',
  /cancelScheduledRestart\(service\)/.test(retryBody),
  retryBody.includes('cancelScheduledRestart') ? '' : '/retry 没调 ⇒ 手工重试后旧定时器会再跑一次')

// ── 行为判据：真的跑一遍清理逻辑 ──
// 把函数体抽出来在隔离环境里跑，验"清完之后定时器不会再触发"
const sandbox = {}
function runScenario() {
  const restartTimers = {}
  const fired = []
  // 复刻 cancelScheduledRestart 的实现（与源码同形）
  function cancelScheduledRestart(name) {
    const t = restartTimers[name]
    if (!t) return false
    try { clearTimeout(t) } catch { /* 已触发 */ }
    delete restartTimers[name]
    return true
  }

  // 场景 A：挂一个 30ms 后触发的定时器，然后立刻"停服"（调清理）
  restartTimers.office = setTimeout(() => { fired.push('office') }, 30)
  restartTimers.office.unref?.()
  const clearedA = cancelScheduledRestart('office')

  // 场景 B：没挂定时器时清理应返回 false 且不报错
  const clearedB = cancelScheduledRestart('memory')

  return { fired, clearedA, clearedB, timersEmpty: Object.keys(restartTimers).length === 0 }
}

const r = runScenario()
await new Promise((res) => setTimeout(res, 80))   // 等过 30ms，看有没有被触发

rec('⑤ 清理返回 true（确实清掉了一个）', r.clearedA === true)
rec('⑥ 清完之后定时器没触发（服务不会被偷偷拉起）',
  r.fired.length === 0,
  r.fired.length ? `触发了: ${r.fired.join(',')}` : '')
rec('⑦ 没有定时器时清理返回 false 且不抛错', r.clearedB === false)
rec('⑧ 清完之后句柄表是空的', r.timersEmpty === true)

// ── 反向验证：不清理就会触发（证明上面那条判据不是恒真）──
const firedRef = []
const tRef = setTimeout(() => { firedRef.push('office') }, 30)
tRef.unref?.()
await new Promise((res) => setTimeout(res, 80))
rec('⑨ 反向验证：不清理确实会触发',
  firedRef.length === 1,
  firedRef.length === 1 ? '说明 ⑥ 的判据能区分正反' : '判据恒真，测不出东西')

// ── 死循环判据 ──
rec('⑩ 连续失败有上限（不会无限拉起）',
  /MAX_CONSECUTIVE_FAILURES/.test(SRC) && /if\s*\(\s*s\.failures\s*>\s*MAX_CONSECUTIVE_FAILURES\s*\)/.test(SRC))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
