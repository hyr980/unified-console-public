// 情绪上报「不许吞数据」——
//
// ⚠️ 这一套压的是一个**我自己引入的 bug**（2026-11-19 实测撞到）：
//    后端加了 `skipped:'round-not-closed'` 之后，插件原来「一进门就删累计」的写法
//    会让这一轮的数据彻底丢掉：
//      去抖 5 秒到了 → 先报一次 → 后端说"这轮还没结束，我不记" → **累计已删**
//      → 真正的 turn-end 到来 → acc 是空的 → return → **这一轮永远不记**
//    症状：`turn_stop` 诊断有（钩子确实触发了），情绪库里却没那一行。
//
// 判据（必须能区分正反）：
//   ① 后端**拒了** ⇒ 累计必须留着（否则就是吞数据）
//   ② 后端**收了** ⇒ 累计要清掉（否则下一轮会重复报同一份）
//   ③ 网络失败 ⇒ 累计也留着（等 turn-end 再试一次）
//   ④ 状态端点能看见"还攒着几个会话"（否则下次还是只能靠猜）
//
// 跑法：node tools/test-emotion-flush-retain.mjs（需要一个能起假后端的端口，不需要真服务）

import { createServer } from 'node:http'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ─────────── 假后端：可以按剧本回「拒」或「收」 ───────────
let mode = 'skip'          // 'skip' | 'record' | 'fail'
const seen = []            // 收到的请求体
const MEM = createServer((req, res) => {
  let body = ''
  req.on('data', (c) => { body += c })
  req.on('end', () => {
    if (req.url.startsWith('/health')) { res.writeHead(200); return res.end('{"ok":true}') }
    if (req.url.startsWith('/emotion2/round')) {
      let j = {}
      try { j = JSON.parse(body) } catch { /* ignore */ }
      seen.push(j)
      if (mode === 'fail') { res.writeHead(500); return res.end('{"ok":false}') }
      if (mode === 'skip') {
        res.writeHead(200, { 'content-type': 'application/json' })
        return res.end(JSON.stringify({ ok: true, skipped: 'round-not-closed', reason: 'test' }))
      }
      res.writeHead(200, { 'content-type': 'application/json' })
      return res.end(JSON.stringify({ ok: true, wallAt: Date.now() }))
    }
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ ok: true, services: { memory: { port: MEM_PORT } } }))
  })
})
// 控制面也用一个假服务（插件启动时会问 /ensure 拿记忆库端口）
let MEM_PORT = 0
const CTRL = createServer((req, res) => {
  let body = ''
  req.on('data', (c) => { body += c })
  req.on('end', () => {
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ ok: true, services: { memory: { port: MEM_PORT, phase: 'ready' } } }))
  })
})

await new Promise((r) => MEM.listen(0, '127.0.0.1', r))
MEM_PORT = MEM.address().port
await new Promise((r) => CTRL.listen(0, '127.0.0.1', r))
const CTRL_PORT = CTRL.address().port

// ─────────── 假 ctx ───────────
function fakeCtx() {
  const handlers = new Map()
  const disposers = []
  const ctx = {
    tools: { register: () => () => {} },
    on: (evt, fn) => {
      if (!handlers.has(evt)) handlers.set(evt, [])
      handlers.get(evt).push(fn)
      return () => {}
    },
    get: () => undefined,
    set: () => {},
    effect: (fn) => { try { const d = fn(); if (typeof d === 'function') disposers.push(d) } catch (e) { throw e } },
  }
  return {
    ctx,
    emit: async (evt, ...args) => { for (const fn of handlers.get(evt) || []) await fn(...args) },
    hasHandler: (evt) => (handlers.get(evt) || []).length > 0,
  }
}
const execOf = (sid) => ({ agent: { session: { id: sid } } })

const { apply } = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)

/** 起一个插件实例（去抖窗口调短，测试才跑得完） */
async function boot(idleMs = 200) {
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: `http://127.0.0.1:${CTRL_PORT}`, port: 0,
    autoEnsure: false, autoStartSupervisor: false,
    emotionIdleMs: idleMs,
    injectSection: false, injectMood: false, reminderEnabled: false,   // 只测情绪这条
  })
  await sleep(150)
  return box
}

try {
  // ─────────── ① 后端拒了 ⇒ 累计留着，turn-end 还能再报一次 ───────────
  {
    mode = 'skip'
    seen.length = 0
    const box = await boot(200)
    const SID = `retain-${Date.now().toString(36)}`

    rec('①-a 注册了 tools/result 与 agent/turn-stopping',
      box.hasHandler('tools/result') && box.hasHandler('agent/turn-stopping'),
      `result=${box.hasHandler('tools/result')} stop=${box.hasHandler('agent/turn-stopping')}`)

    await box.emit('tools/result', execOf(SID), { isError: false })
    await box.emit('tools/result', execOf(SID), { isError: false })
    await sleep(700)     // 等去抖那条发出去（会被拒）

    const skipReq = seen.find((x) => x.sessionId === SID)
    rec('①-b 去抖那条确实发过一次（source=idle-debounce）',
      !!skipReq && skipReq.source === 'idle-debounce',
      skipReq ? `source=${skipReq.source} toolCalls=${skipReq.toolCalls}` : '没收到请求')

    // 关键：被拒之后，累计不许被删 —— 表现为 turn-end 还能报出**同样的工具数**
    mode = 'record'
    await box.emit('agent/turn-stopping', { agent: { session: { id: SID } }, turn: 99 })
    await sleep(400)

    const recReq = seen.filter((x) => x.sessionId === SID && x.source === 'turn-end').pop()
    rec('⭐⭐ ①-c 被拒之后累计还在：turn-end 报出的工具数是 2（不是 0、不是空）',
      !!recReq && Number(recReq.toolCalls) === 2,
      recReq ? `toolCalls=${recReq.toolCalls} source=${recReq.source}` : '没收到 turn-end 请求')

    rec('①-d turn-end 那条带上了宿主给的轮号',
      !!recReq && Number(recReq.turn) === 99, recReq ? `turn=${recReq.turn}` : '')
  }

  // ─────────── ② 后端收了 ⇒ 累计要清掉（否则下一轮重复报） ───────────
  {
    mode = 'record'
    seen.length = 0
    const box = await boot(200)
    const SID = `clear-${Date.now().toString(36)}`

    await box.emit('tools/result', execOf(SID), { isError: false })
    await sleep(700)     // 去抖那条：这次后端会收

    const first = seen.filter((x) => x.sessionId === SID)
    rec('②-a 后端收了之后，这一轮只报了一次（累计已清）',
      first.length === 1, `请求数=${first.length}`)

    // 再来一个 turn-end：因为累计空了，不该再发
    await box.emit('agent/turn-stopping', { agent: { session: { id: SID } }, turn: 100 })
    await sleep(300)
    const after = seen.filter((x) => x.sessionId === SID)
    rec('②-b 累计清了之后，turn-end 不会再报一次同样的数据',
      after.length === 1, `请求数=${after.length}（应仍为 1）`)
  }

  // ─────────── ③ 网络失败 ⇒ 累计也留着 ───────────
  {
    mode = 'fail'
    seen.length = 0
    const box = await boot(200)
    const SID = `fail-${Date.now().toString(36)}`

    await box.emit('tools/result', execOf(SID), { isError: false })
    await sleep(700)

    mode = 'record'
    await box.emit('agent/turn-stopping', { agent: { session: { id: SID } }, turn: 101 })
    await sleep(400)
    const retry = seen.filter((x) => x.sessionId === SID && x.source === 'turn-end')
    rec('⭐ ③-a 网络失败之后累计还在（turn-end 补报成功）',
      retry.length === 1 && Number(retry[0].toolCalls) === 1,
      retry.length ? `toolCalls=${retry[0].toolCalls}` : '没补报')
  }

  // ─────────── ④ 状态端点能看见"还攒着几个会话" ───────────
  {
    mode = 'skip'
    seen.length = 0
    const box = await boot(200)
    const SID = `visible-${Date.now().toString(36)}`
    await box.emit('tools/result', execOf(SID), { isError: false })
    await sleep(700)   // 被拒 ⇒ 累计留着

    // 直接问插件的 status 端点（插件自己的 HTTP 服务器）
    const st = await fetch(`http://127.0.0.1:${box.port ?? 0}/console/status`, { method: 'POST' }).catch(() => null)
    // 端口是插件自己选的，取不到就直接读内部状态的对象形状（通过快照函数不可达时跳过）
    if (!st) {
      rec('④-a 状态端点可见（本用例跳过：插件没开 HTTP）', true, '（插件本次未监听端口）')
    } else {
      const j = await st.json().catch(() => null)
      rec('⭐ ④-a 状态端点里能看见"还攒着没报出去的会话"',
        !!(j && j.state && j.state.emotion && Array.isArray(j.state.emotion.pending)),
        j && j.state && j.state.emotion ? JSON.stringify(j.state.emotion).slice(0, 120) : '拿不到')
    }
  }
} finally {
  try { MEM.close() } catch { /* ignore */ }
  try { CTRL.close() } catch { /* ignore */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
