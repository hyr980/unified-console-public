// 专门压一条判据：插件挂的每个钩子都必须给出**契约要求的返回值**。
//
// ⚠️ 为什么单独写这个（2026-11-18 血案）：
//   `tools/pre-execute` 是 **waterfall**，监听器必须返回 `{kind:...}` 或调 `next()`。
//   我原来那个"只是观察一下、不拦截"的监听器写了 `async (exec) => {...}`、没有 return
//   ⇒ 返回 undefined ⇒ 宿主读 `decision.kind` 抛错
//   ⇒ **所有工具（含 plugin_manager）全线报错，重启也不好**。
//
//   而这类错的可怕之处是：写的时候完全"看起来正常"——它不报错、不警告，
//   只在别人（宿主）去读返回值时才炸，而且炸的是**全局**，不是这个插件自己。
//
// ⇒ 判据：**凡是挂在 waterfall 上的钩子，逐个调用一次，断言返回值不是 undefined。**
//
// 跑法：node tools/test-plugin-hook-contract.mjs（不需要后端在跑）

import { apply } from '../host/plugin/lib/index.js'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

/** 假 ctx：记下每种钩子的监听器，能手动触发并拿到返回值 */
function fakeCtx() {
  const handlers = new Map()
  return {
    ctx: {
      get: (name) => {
        if (name === 'systemPrompt') {
          return { section: () => () => {}, context: () => () => {} }
        }
        if (name === 'sessionController') return undefined
        return undefined
      },
      tools: { register: () => () => {} },
      on: (evt, fn) => {
        if (!handlers.has(evt)) handlers.set(evt, [])
        handlers.get(evt).push(fn)
        return () => {}
      },
      set: () => {},
      effect: (fn) => fn(),
    },
    handlers,
  }
}

const box = fakeCtx()
apply(box.ctx, {
  agentId: 'fish',
  consoleUrl: 'http://127.0.0.1:1',   // 故意连不上：钩子不该因此抛或返回 undefined
  port: 0,
  autoEnsure: false,
  autoStartSupervisor: false,
  maintenancePollMs: 0,
})
await new Promise((r) => setTimeout(r, 200))

// ─────────── ① tools/pre-execute 是 waterfall：必须给 decision ───────────

{
  const list = box.handlers.get('tools/pre-execute') || []
  rec('①-a 挂了 tools/pre-execute', list.length > 0, `count=${list.length}`)

  const fn = list[0]
  if (fn) {
    const exec = { agent: { session: { id: 'sess-1' } } }

    // 有 next：必须把 next 的返回原样传出去
    let nextCalled = false
    const viaNext = await fn(exec, async () => { nextCalled = true; return { kind: 'allow' } })
    rec('①-b 有 next 时调了 next（不拦截就委托出去）', nextCalled, '')
    rec('①-c 有 next 时返回值就是 next 的结果', viaNext && viaNext.kind === 'allow', JSON.stringify(viaNext))

    // ⭐ 2026-11-18 补（GPT 评审第 1 条）：**下游给什么就该原样穿透什么**。
    //    原来只测了 allow，等于只验证了"最不容易出错的那一种"。
    //    deny / ask / cancel 才是有语义的三种：
    //      deny   ＝ 拦下来（不许执行）
    //      ask    ＝ 要人点头（宿主会弹审批）
    //      cancel ＝ 取消整轮
    //    观察型监听器一旦"顺手返回个 allow"，就会把别人做的拦截悄悄放行 ——
    //    这比 undefined 更隐蔽：不报错，只是红线不再生效。
    for (const kind of ['deny', 'ask', 'cancel']) {
      const marker = { kind, __probe: kind }
      const got = await fn(exec, async () => marker)
      rec(`①-c2 下游 ${kind} 原样穿透（不被插件改写）`,
        got === marker && got.kind === kind,
        JSON.stringify(got))
    }

    // ⚠️ 没有 next：也必须给合法 decision，绝不能 undefined。
    //    ⚠️⚠️ 但这一条**不是宿主契约**，别读成"宿主可以不传 next"（2026-11-18 GPT 评审指出）：
    //    真宿主一定会传 next；这里测的是**假宿主/老宿主漏传时的兜底**。
    //    兜底给 `{kind:'allow'}` 的代价是"该拦的没拦"，所以它只能是最后一层保险，
    //    不能当成正常路径来依赖 —— 正常路径永远是 `return next()`。
    const noNext = await fn(exec, undefined)
    rec('①-d 没有 next 时返回合法 decision（兜底，不是契约）',
      noNext !== undefined && noNext !== null, String(noNext))
    rec('①-e 那个 decision 带 kind 字段（宿主就是读它）',
      noNext && typeof noNext.kind === 'string', JSON.stringify(noNext))

    // 没有会话 id：同样不许 undefined
    const noSid = await fn({ agent: undefined }, async () => ({ kind: 'allow' }))
    rec('①-f 拿不到会话 id 时也返回合法 decision',
      noSid !== undefined && noSid !== null && typeof noSid.kind === 'string', JSON.stringify(noSid))
  } else {
    rec('①-b~f pre-execute 行为', false, '没挂上')
  }
}

// ─────────── ② tools/result 是 emit：返回 undefined 才对 ───────────

{
  const list = box.handlers.get('tools/result') || []
  rec('②-a 挂了 tools/result', list.length > 0, `count=${list.length}`)
  const fn = list[0]
  if (fn) {
    // emit 型钩子的返回值被忽略，这里只断言"不抛"
    let threw = null
    try { fn({ agent: { session: { id: 'sess-1' } } }, { isError: false }) } catch (e) { threw = e }
    rec('②-b tools/result 是 emit（返回值不看），不抛就行', threw === null, threw ? String(threw.message) : '')
  }
}

// ─────────── ③ 钩子清单对得上：新增钩子必须在这里登记 ───────────
//
// ⚠️ 这条原来是 `rec(..., true, names.join())` —— **永远为真**，只打印一行字。
//    2026-11-19 反向验证时抓到：把 `agent/turn-stopping` 那条监听整个拆掉，
//    它照样打 12/12 全绿。清单型断言只要判据是 `true`，就等于没写。
//    ⇒ 改成真断言：**必须有**的那几个逐个点名，**不许多出**没登记过的。
{
  const names = [...box.handlers.keys()].sort()
  const REQUIRED = [
    'tools/pre-execute',     // 观察 + 会话上报（waterfall，必须交代 decision）
    'tools/result',          // 情绪累计 + 收尾提醒累计（emit，两个监听器）
    'agent/turn-stopping',   // 收尾提醒的**真轮次边界**（serial）
  ]
  const missing = REQUIRED.filter((n) => !names.includes(n))
  rec('③-a 必需的钩子都在（少一个就是某条链悄悄断了）',
    !missing.length, missing.length ? `缺 ${missing.join(' / ')}` : REQUIRED.join(', '))

  // tools/result 上现在是**四个**监听器，各自管一条链：
  //   ① 情绪注入预热刷新（`registerMood`：工具跑完就拉一次 `/emotion2/state` 更新缓存）
  //   ② 情绪累计（只数，结算等 `agent/turn-stopping`）
  //   ③ 收尾提醒累计（数工具调用、判"记过没有"）
  //   ④ B 站自动交接（`registerBiliAutoContext`：数私信处理进度、到阈值武装提醒）
  // ⚠️ 少数一个不会报错，只会"情绪注入滞后一轮""永远不提醒""自动交接从不武装"—— 所以数一下。
  // ⚠️ 2026-11-19 从 2 改成 3：①是后来加情绪注入段时新增的，判据没跟着改，
  //    于是这一套自己变红了一整天（58/59 里唯一那条）。**判据要跟着新增的链走**，
  //    否则下一个人会以为代码坏了，去查一个根本不存在的 bug。
  // ⚠️ 2026-11-22 从 3 改成 4：④ 是 B 站私信自动交接加的。这次同样的错又犯了一遍
  //    （判据没跟着走），所以 ⑥-b 那边把「四项开关全关就得一个不剩」也压住了 ——
  //    只数个数的话，拆掉一条、又新加一条，数目照样对，红不了。
  const resList = box.handlers.get('tools/result') || []
  rec('③-b tools/result 上挂着四个监听器（情绪预热 + 情绪累计 + 收尾提醒 + B站自动交接）', resList.length === 4, `count=${resList.length}`)

  const allowed = new Set([...REQUIRED, 'system-prompt/assemble'])
  const extra = names.filter((n) => !allowed.has(n))
  rec('③-c 没有登记外的新钩子（多了就先想清楚它该不该在这儿）',
    !extra.length, extra.length ? `多出 ${extra.join(' / ')}` : names.join(', '))
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
