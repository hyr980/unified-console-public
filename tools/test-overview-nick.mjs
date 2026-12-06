// 验 /overview 的昵称读的是真实字段（修复方案第 8 块）。
//
// 判据要能区分正反：
//   · agent 记录里只有 nick（见 shared/store.mjs 的 upsertAgent）
//   · 旧写法读 a.displayName ⇒ 恒 undefined ⇒ JSON 里整个字段消失
//   · 新写法读 a.nick ⇒ 有值，且兼容字段 displayName 也给同一个值
//
// 跑法：node tools/test-overview-nick.mjs

import { readFileSync } from 'node:fs'

const SRC = readFileSync(new URL('../supervisor/index.mjs', import.meta.url), 'utf8')
const STORE = readFileSync(new URL('../shared/store.mjs', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── ① 事实：agent 记录里没有 displayName 这个键 ──
const upsertSig = STORE.match(/export function upsertAgent\(\{([^}]*)\}\)/)
const fields = upsertSig ? upsertSig[1] : ''
rec('① upsertAgent 的字段里确实没有 displayName',
  fields.length > 0 && !/displayName/.test(fields),
  `实得: ${fields.trim().slice(0, 80)}`)

// ── ② 反向验证：旧写法读一个不存在的键 ⇒ undefined ⇒ JSON 里消失 ──
const fakeAgent = { id: 'fish', nick: '维护 Agent', model: 'x' }
const oldShape = { id: fakeAgent.id, displayName: fakeAgent.displayName, model: fakeAgent.model }
rec('② 反向验证：旧写法取到 undefined',
  oldShape.displayName === undefined)
rec('③ 反向验证：JSON.stringify 会把 undefined 字段整个丢掉',
  !('displayName' in JSON.parse(JSON.stringify(oldShape))),
  `序列化后: ${JSON.stringify(oldShape)}`)

// ── ④ 新写法：读 nick，两个字段都有值 ──
const newShape = {
  id: fakeAgent.id,
  displayName: (fakeAgent.nick || fakeAgent.id || ''),
  nick: fakeAgent.nick || '',
  model: fakeAgent.model ?? null,
}
rec('④ 新写法 displayName 有值', newShape.displayName === '维护 Agent', newShape.displayName)
rec('⑤ 新写法 nick 有值', newShape.nick === '维护 Agent')
rec('⑥ 序列化后两个字段都在',
  'displayName' in JSON.parse(JSON.stringify(newShape)) && 'nick' in JSON.parse(JSON.stringify(newShape)))

// ── ⑦ 兜底：nick 为空时退回 id，不留空串 ──
const noNick = { id: 'ghost', nick: '' }
const fallback = (noNick.nick || noNick.id || '')
rec('⑦ nick 为空时退回 id（不留空）', fallback === 'ghost', fallback)

// ── ⑧ 源码判据 ──
rec('⑧ 源码不再读 a.displayName', !/displayName:\s*a\.displayName/.test(SRC))
rec('⑨ 源码读的是 a.nick', /displayName:\s*\(a\.nick \|\| a\.id \|\| ''\)/.test(SRC))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
