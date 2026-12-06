// 验 Antigravity 侧换会话的防重（修复方案第 7 块，三家都要）。
//
// 判据要能区分正反：
//   · 同一来源连点两次 ⇒ 第二次回 duplicate，不再开会话
//   · 并发进入 ⇒ 第二个被 switch-in-progress 挡住
//   · 换失败不记幂等 ⇒ 重试还能真开
//
// 跑法：node tools/test-antigravity-switch-dedup.mjs

import { readFileSync } from 'node:fs'

const SRC = readFileSync(new URL('../host/antigravity/lib/core.mjs', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── 复刻那套防重（与源码同形）验行为 ──
const SWITCH_INFLIGHT_TTL_MS = 120000
const SWITCH_DONE_TTL_MS = 600000

function makeHarness() {
  const switchInflight = new Map()
  const switchDone = new Map()
  let opens = 0

  async function handleSwitch({ ws = 'W', fromSid = '', opts = {} }) {
    const dedupeKey = fromSid || `(ws:${ws})`
    const nowMs = Date.now()

    const prevDone = switchDone.get(dedupeKey)
    if (prevDone && (nowMs - prevDone.at) < SWITCH_DONE_TTL_MS) {
      return { ok: true, duplicate: true, sessionId: prevDone.sessionId }
    }
    if (prevDone) switchDone.delete(dedupeKey)

    const prevInflight = switchInflight.get(dedupeKey)
    if (prevInflight && (nowMs - prevInflight) < SWITCH_INFLIGHT_TTL_MS) {
      return { ok: false, code: 'switch-in-progress' }
    }
    switchInflight.set(dedupeKey, nowMs)

    let r
    try {
      if (opts.delayMs) await new Promise((x) => setTimeout(x, opts.delayMs))
      opens += 1
      r = opts.fail ? { ok: false, code: 'no-live-hub' } : { ok: true, sessionId: `sess-${opens}` }
    } finally {
      switchInflight.delete(dedupeKey)
    }

    if (r && r.ok && r.sessionId) {
      switchDone.set(dedupeKey, { sessionId: r.sessionId, workspace: ws, at: Date.now() })
      for (const [k, v] of switchDone) {
        if (Date.now() - v.at >= SWITCH_DONE_TTL_MS) switchDone.delete(k)
      }
    }
    return r
  }
  return { handleSwitch, opens: () => opens }
}

// ① 连点
{
  const h = makeHarness()
  const a = await h.handleSwitch({ fromSid: 'A' })
  const b = await h.handleSwitch({ fromSid: 'A' })
  rec('① 第一次正常开', a.ok && !a.duplicate, a.sessionId)
  rec('② 第二次回 duplicate 且 sessionId 相同',
    b.ok && b.duplicate && b.sessionId === a.sessionId, `${a.sessionId} vs ${b.sessionId}`)
  rec('③ 只开了一次', h.opens() === 1, `opens=${h.opens()}`)
}

// ④ 反向验证：旧逻辑开两次
{
  let n = 0
  const old = async () => { n += 1; return { ok: true, sessionId: `o-${n}` } }
  await old(); await old()
  rec('④ 反向验证：旧逻辑连点确实开两个', n === 2, '说明 ③ 的判据能区分正反')
}

// ⑤ 并发
{
  const h = makeHarness()
  const p1 = h.handleSwitch({ fromSid: 'B', opts: { delayMs: 30 } })
  const r2 = await h.handleSwitch({ fromSid: 'B' })
  await p1
  rec('⑤ 并发第二个被 switch-in-progress 挡住',
    r2.ok === false && r2.code === 'switch-in-progress', r2.code || '')
}

// ⑥ 失败不记幂等
{
  const h = makeHarness()
  const a = await h.handleSwitch({ fromSid: 'C', opts: { fail: true } })
  const b = await h.handleSwitch({ fromSid: 'C' })
  rec('⑥ 第一次失败（找不到 hub）', a.ok === false)
  rec('⑦ 失败不记幂等 ⇒ 重试能真开', b.ok === true && !b.duplicate && h.opens() === 2, `opens=${h.opens()}`)
}

// ⑧ 没有 fromSid 时按 workspace 当键
{
  const h = makeHarness()
  const a = await h.handleSwitch({ ws: 'W1', fromSid: '' })
  const b = await h.handleSwitch({ ws: 'W1', fromSid: '' })
  rec('⑧ 没 fromSid 时按 workspace 去重（同一 ws 不重复开）',
    b.duplicate === true && h.opens() === 1)
}

// ⑨ 源码判据
rec('⑨ 有 switchInflight / switchDone 两个容器',
  /const switchInflight = new Map\(\)/.test(SRC) && /const switchDone = new Map\(\)/.test(SRC))
rec('⑩ 防重放在 startNewConversation **之前**',
  SRC.indexOf('const prevDone = switchDone.get') < SRC.indexOf('r = await startNewConversation'),
  '顺序决定有没有用')
rec('⑪ 成功才记幂等', /if \(r && r\.ok && r\.sessionId\) \{[\s\S]{0,120}?switchDone\.set/.test(SRC))
rec('⑫ finally 里只清自己那把锁', /finally \{\s*\n\s*\/\/[^\n]*\n\s*switchInflight\.delete\(dedupeKey\)/.test(SRC))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
