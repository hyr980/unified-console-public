// 验办公室"打断"的语义：队列型宿主不能记成"已打断"。
// 对应修复方案第 4 块「收到打断确认才记为已执行，无确认标明失败/待处理」。
//
// 判据要能区分正反：
//   · 宿主答 {ok:true, interruptMode:'queued-only'} ⇒ queued，**不是** confirmed
//   · 宿主答 {ok:true} 且无 queued 标记      ⇒ confirmed
//   · 推不动 / 宿主 ok:false / 抛错           ⇒ failed
//   · 没接打断通道                            ⇒ skipped
//
// 跑法：node tools/test-interrupt-semantics.mjs

import { readFileSync } from 'node:fs'

const TIMEOUT = readFileSync(new URL('../backend/office/timeout.js', import.meta.url), 'utf8')
const BRIDGE = readFileSync(new URL('../backend/office/bridge.js', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── 复刻 classifyInterrupt（与源码同形）──
function classifyInterrupt(r) {
  if (r === true) return 'confirmed'
  if (r === false || r === null || r === undefined) return 'failed'
  if (typeof r === 'object') {
    if (r.ok === false) return 'failed'
    if (r.queuedOnly === true) return 'queued'
    const mode = String((r.body && (r.body.interruptMode || r.body.mode)) || r.interruptMode || r.mode || '').toLowerCase()
    if (mode.includes('queued')) return 'queued'
    if (r.ok === true) return 'confirmed'
  }
  return 'failed'
}

// ① 真打断
rec('① {ok:true} 且无 queued 标记 ⇒ confirmed',
  classifyInterrupt({ ok: true, status: 200, body: { ok: true } }) === 'confirmed')

// ② 队列型（Antigravity 那种）
rec('② interruptMode:queued-only ⇒ queued（不许说成 confirmed）',
  classifyInterrupt({ ok: true, status: 200, body: { ok: true, interruptMode: 'queued-only' } }) === 'queued')
rec('③ bridge 打了 queuedOnly 标记 ⇒ queued',
  classifyInterrupt({ ok: true, queuedOnly: true, status: 200 }) === 'queued')

// ④ 推不动
rec('④ 宿主不在线/没门牌号（ok:false）⇒ failed',
  classifyInterrupt({ ok: false, status: 0, reason: '没有门牌号' }) === 'failed')
rec('⑤ 宿主自己说不行（body.ok:false）⇒ failed',
  classifyInterrupt({ ok: false, status: 200, body: { ok: false, code: 'unsupported' } }) === 'failed')

// ⑤ 老写法的布尔返回
rec('⑥ 老写法 true ⇒ confirmed', classifyInterrupt(true) === 'confirmed')
rec('⑦ 老写法 false ⇒ failed', classifyInterrupt(false) === 'failed')
rec('⑧ 返回 undefined ⇒ failed', classifyInterrupt(undefined) === 'failed')

// ── ⑨ 反向验证：旧写法（只看 ok）会把 queued 算成功 ──
const oldWay = (r) => (r && r.ok === true)
rec('⑨ 反向验证：旧判据把 queued-only 也当成成功',
  oldWay({ ok: true, body: { ok: true, interruptMode: 'queued-only' } }) === true,
  '说明 ② 的判据能区分正反')

// ── ⑩ 源码判据 ──
rec('⑩ timeout.js 不再 fire-and-forget（有 classifyInterrupt 且记录 outcome）',
  /function classifyInterrupt/.test(TIMEOUT) && /outcome/.test(TIMEOUT))
rec('⑪ 打断结果写进日志事件', /event: 'interrupt'/.test(TIMEOUT))
rec('⑫ 不再用 presence === online 预判（那个会漏掉纯 MCP 接入的 agent）',
  !/presence === 'online'\s*\)\s*\{[\s\S]{0,80}interruptFn/.test(TIMEOUT))
rec('⑬ bridge 的 pushToPlugin 标了 queuedOnly', /queuedOnly/.test(BRIDGE))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
