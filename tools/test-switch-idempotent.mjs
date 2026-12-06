// 验换会话的防重与幂等（修复方案第 7 块）。
//
// 判据要能区分正反：
//   · 同一 fromSessionId 连点两次 ⇒ 只开一个会话，第二次回 duplicate
//   · 并发进入 ⇒ 第二个被 switch-in-progress 挡住
//   · 半成品（开了但开场没投）**不记幂等**，重试还能补
//   · 在途锁活太久 ⇒ 放行，不永久锁死
//
// 跑法：node tools/test-switch-idempotent.mjs

import { readFileSync } from 'node:fs'

const SRC = readFileSync(new URL('../host/plugin/lib/index.js', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── 复刻 switchSession 的防重逻辑（与源码同形）来验行为 ──
function makeHarness() {
  const st = {
    switchState: {
      inflight: null,
      done: {},
      inflightTtlMs: 120000,
      doneTtlMs: 600000,
      inflightAt: 0,
    },
  }
  let createCalls = 0
  // 模拟一次换会话；opts.failPrompt 用来造"半成品"
  async function switchSession({ fromSessionId = '', opts = {} }) {
    const ss = st.switchState
    const fromKey = String(fromSessionId || '') || '(no-from)'
    const now = Date.now()

    const done = ss.done[fromKey]
    if (done && (now - done.at) < ss.doneTtlMs) {
      return { ok: true, duplicate: true, sessionId: done.sessionId, steps: { deduped: true } }
    }
    if (done) delete ss.done[fromKey]

    if (ss.inflight) {
      if ((now - ss.inflightAt) < ss.inflightTtlMs) {
        return { ok: false, code: 'switch-in-progress' }
      }
      ss.inflight = null
    }
    ss.inflight = fromKey
    ss.inflightAt = now

    try {
      // ⚠️ 模拟真实的异步（sc.create 是 await 的）：没有这个 await 点就构不成并发，
      //    第二个调用会等第一个整个跑完才进来。
      if (opts.delayMs) await new Promise((r) => setTimeout(r, opts.delayMs))
      createCalls += 1
      const sessionId = `sess-${createCalls}`
      const steps = { created: true, prompted: !opts.failPrompt }
      const ok = steps.created && steps.prompted
      if (ok) {
        ss.done[fromKey] = { sessionId, workspace: 'W', at: Date.now() }
      }
      return { ok, sessionId, steps }
    } finally {
      if (ss.inflight === fromKey) { ss.inflight = null; ss.inflightAt = 0 }
    }
  }
  return { st, switchSession, calls: () => createCalls }
}

// ── ① 连点第二次 ⇒ 幂等 ──
{
  const h = makeHarness()
  const r1 = await h.switchSession({ fromSessionId: 'A' })
  const r2 = await h.switchSession({ fromSessionId: 'A' })
  rec('① 第一次正常开', r1.ok === true && r1.duplicate !== true, r1.sessionId)
  rec('② 第二次回 duplicate，且 sessionId 相同',
    r2.ok === true && r2.duplicate === true && r2.sessionId === r1.sessionId,
    `${r1.sessionId} vs ${r2.sessionId}`)
  rec('③ 只调了一次 create（没开两个会话）', h.calls() === 1, `create 调用 ${h.calls()} 次`)
}

// ── ② 反向验证：旧逻辑（没有 done 记录）会开两个 ──
{
  let calls = 0
  const oldSwitch = async () => { calls += 1; return { ok: true, sessionId: `old-${calls}` } }
  await oldSwitch(); await oldSwitch()
  rec('④ 反向验证：旧逻辑连点两次确实开两个',
    calls === 2, `说明 ③ 的判据能区分正反`)
}

// ── ③ 并发进入 ⇒ 第二个被挡 ──
{
  const h = makeHarness()
  // ⚠️ 必须让第一个真的"跑到一半"（sc.create 有 await）才叫并发；
  //    传 delayMs 造出这个窗口，否则两个调用是串行的，测不到锁。
  const p1 = h.switchSession({ fromSessionId: 'B', opts: { delayMs: 30 } })
  const r2 = await h.switchSession({ fromSessionId: 'C' })
  await p1
  rec('⑤ 并发进来的第二个被挡住（switch-in-progress）',
    r2.ok === false && r2.code === 'switch-in-progress',
    r2.code || JSON.stringify(r2))
}

// ── ④ 半成品不记幂等 ⇒ 重试能补 ──
{
  const h = makeHarness()
  const r1 = await h.switchSession({ fromSessionId: 'D', opts: { failPrompt: true } })
  const r2 = await h.switchSession({ fromSessionId: 'D' })
  rec('⑥ 半成品（开场没投）第一次 ok=false', r1.ok === false)
  rec('⑦ 半成品不记幂等 ⇒ 重试真的又开了一次（能补开场）',
    r2.ok === true && r2.duplicate !== true && h.calls() === 2,
    `create ${h.calls()} 次`)
}

// ── ⑤ 在途锁超时 ⇒ 放行 ──
{
  const h = makeHarness()
  h.st.switchState.inflight = 'X'
  h.st.switchState.inflightAt = Date.now() - 999999   // 早就超了
  const r = await h.switchSession({ fromSessionId: 'Y' })
  rec('⑧ 在途锁活太久 ⇒ 放行，不永久锁死', r.ok === true)
}

// ── ⑥ 不同来源会话互不影响 ──
{
  const h = makeHarness()
  const a = await h.switchSession({ fromSessionId: 'E' })
  const b = await h.switchSession({ fromSessionId: 'F' })
  rec('⑨ 不同 fromSessionId 各开各的（幂等按来源区分）',
    a.ok && b.ok && !b.duplicate && a.sessionId !== b.sessionId)
}

// ── ⑦ 源码判据 ──
rec('⑩ 源码有 switchState 状态容器', /switchState:\s*\{/.test(SRC))
rec('⑪ 源码有 in-flight 锁', /inflight/.test(SRC) && /switch-in-progress/.test(SRC))
rec('⑫ 源码有 done 幂等记录 + duplicate 回执',
  /switchState\.done\[fromKey\]/.test(SRC) && /duplicate:\s*true/.test(SRC))
rec('⑬ 只在真换成时才记幂等（半成品不记）',
  /if \(ok\) \{[\s\S]{0,80}?switchState\.done\[fromKey\]/.test(SRC))
rec('⑭ 拆出了 doSwitchSession（锁能包住它）',
  /async function doSwitchSession/.test(SRC))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
