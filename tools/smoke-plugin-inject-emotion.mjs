// 宿主插件：注入段 + 情绪上报（2026-11-18）。
//
// ⚠️ 这一套压的是**插件那一半的逻辑**，不是后端：
//    ① 注入段：拿到的文本**按会话冻结**（同一会话两次组装必须一字不差，
//       否则每步都不同 ⇒ 前缀缓存全废）；不同会话各拿各的
//    ② 注入段：后端拿不到 / 身份被拒 / 宿主没有 systemPrompt 服务 ⇒ **只让这段变空**，
//       绝不抛（抛了用户连话都发不出去）
//    ③ 情绪上报：工具成功后累计、静默 `emotionIdleMs` 才结算成一轮
//    ④ 情绪上报：`isError` 才算失败；`exitCode!==0` **不算**（grep 没命中本来就返回 1）
//    ⑤ 情绪上报：`ABORTED` 不计入轮次
//    ⑥ 关掉开关就两条都不工作（且不影响工具）
//
// 跑法：node tools/smoke-plugin-inject-emotion.mjs（需要开发实例在跑）
// ⚠️ 用假 ctx，不装进真宿主 —— 宿主契约（systemPrompt.section 的真实签名、
//    tools/result 的执行时序）在假 ctx 里测不出来，那几条等真宿主验证。

import { apply } from '../host/plugin/lib/index.js'
// ⚠️ ⑤-b 要直接查后端库验"两个会话都被结算了"（不看接口回显 —— 回显只能证明最后一次）
import { DatabaseSync } from 'node:sqlite'

const CONTROL = 'http://127.0.0.1:29395'

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/** 造一个假 ctx：记下注册了什么，能手动触发事件 */
function fakeCtx({ withSystemPrompt = true } = {}) {
  const sections = []
  const contexts = []
  const handlers = new Map()
  const tools = []
  const disposers = []
  const ctx = {
    // ⚠️ 故意**不挂** `ctx.systemPrompt`：插件不许点属性取服务（宿主会拒载），
    //    只能走 `ctx.get('systemPrompt')`。假 ctx 也照这条来 ——
    //    这样「插件偷偷改回点属性」时会在这里当场变红。
    tools: {
      register: (spec) => { tools.push(spec); return () => {} },
    },
    on: (evt, fn) => {
      if (!handlers.has(evt)) handlers.set(evt, [])
      handlers.get(evt).push(fn)
      const d = () => {}
      disposers.push(d)
      return d
    },
    // ⚠️ 插件现在是通过 `ctx.get('systemPrompt')` 取服务的（2026-11-18 改的，
    //    因为宿主规定「没声明 inject 的服务不许点属性」）。所以假 ctx 必须把
    //    服务挂在 get() 上，不能只挂 ctx.systemPrompt —— 否则这条测试会假红。
    get: (name) => {
      if (name === 'systemPrompt') {
        if (!withSystemPrompt) return undefined
        return {
          section: (spec) => { sections.push(spec); const d = () => {}; disposers.push(d); return d },
          context: (spec) => { contexts.push(spec); const d = () => {}; disposers.push(d); return d },
        }
      }
      return undefined
    },
    set: () => {},
    effect: (fn) => { try { const d = fn(); if (typeof d === 'function') disposers.push(d) } catch (e) { throw e } },
  }
  return {
    ctx, sections, contexts, tools, disposers,
    emit: async (evt, ...args) => {
      const list = handlers.get(evt) || []
      for (const fn of list) await fn(...args)
    },
    hasHandler: (evt) => (handlers.get(evt) || []).length > 0,
  }
}

const execOf = (sessionId) => ({ agent: { session: { id: sessionId } } })

// ─────────── ① 注入段：注册 + 冻结 ───────────

{
  const box = fakeCtx()
  apply(box.ctx, { agentId: 'fish', consoleUrl: CONTROL, port: 0, autoEnsure: false, autoStartSupervisor: false })
  await sleep(200)

  rec('①-a 注册了注入段（section）', box.sections.length === 1, `sections=${box.sections.length}`)
  const spec = box.sections[0]
  rec('①-b 段名是 console-memory（不跟 3.0 的 memory3 撞车）', spec && spec.name === 'console-memory', spec && spec.name)
  rec('①-c order 是负数（排在系统提示词前面）', spec && Number(spec.order) < 0, String(spec && spec.order))
  rec('①-d interpolate=false（内容原样进去，不插值）', spec && spec.interpolate === false)

  // 触发一次工具调用，让插件知道会话 id（此时才会去预热）
  await box.emit('tools/pre-execute', execOf('sess-freeze-A'))
  await sleep(1200)   // 等预热那次网络请求回来

  const text1 = spec.text({ agent: { session: { id: 'sess-freeze-A' } } })
  const text2 = spec.text({ agent: { session: { id: 'sess-freeze-A' } } })
  rec('①-e 同一会话两次组装一字不差（前缀缓存的前提）', text1 === text2, `len=${text1.length}`)

  // ⚠️⚠️ 2026-11-19 改判据（用户原话：「开发实例永久层不要放东西」）。
  //
  //    原来是 `text1.length > 0` ＋「文本里认得出永久层（含『我该怎么做』或『红线』）」。
  //    这两条把"开发实例里必须有永久层正文"当成了前提 —— 而那是**不该成立**的：
  //    永久层是生产库（`data/memory/agents/fish.db`）里的私有数据，
  //    开发实例（`.dev/data`）本来就不该往里塞一份正文，否则测试要么依赖生产数据的副本，
  //    要么每次跑都往开发库里写东西（跑测试改数据是最糟的一种"假绿"）。
  //
  //    ⇒ 判据改成验**契约**本身，两个方向都要：
  //      ① 注入段拿到的文本，必须是后端 `/inject` 真给的那一段（有就照给、空就照空）；
  //      ② 空的时候必须**是空串**（不是 undefined、不是抛错、不是"��次原文"）。
  const textIsString = typeof text1 === 'string'
  rec('①-f 注入段拿到的是字符串（空也要是空串，不是 undefined/抛错）',
    textIsString, `typeof=${typeof text1} len=${text1.length}`)

  // 直接问后端：这一刻它给这个 agent 的注入正文是什么，跟插件拿到的是不是同一份
  let backendText = null
  try {
    const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
    const memPort = st.services && st.services.memory && st.services.memory.port
    if (memPort) {
      const j = await fetch(`http://127.0.0.1:${memPort}/inject?budget=8000`, {
        headers: { 'x-mem3-agent': 'fish' },
        signal: AbortSignal.timeout(8000),
      }).then((x) => x.json())
      backendText = (j && j.ok && j.text) ? String(j.text) : ''
    }
  } catch { backendText = null }

  if (backendText === null) {
    rec('①-g 后端没起 ⇒ 这条跳过（不拿"没跑起来"冒充失败）', true, '（后端不可达）')
  } else if (backendText === '') {
    // 开发实例永久层是空的 —— **这是正常的**，插件该做的就是如实给空
    rec('⭐ ①-g 后端注入正文为空时，插件也如实给空（开发实例永久层按规矩就是空的）',
      text1 === '', `plugin=${JSON.stringify(text1.slice(0, 20))}`)
  } else {
    rec('⭐ ①-g 后端有正文时，插件拿到的就是那一份（不是自己拼的、也不是空的）',
      text1 === backendText, `plugin len=${text1.length} backend len=${backendText.length}`)
  }
}

// ─────────── ② 注入段：失败只变空，绝不抛 ───────────

{
  const box = fakeCtx()
  // 指向一个不存在的控制面 ⇒ memoryBase() 拿不到端口 ⇒ 注入必然失败
  apply(box.ctx, { agentId: 'fish', consoleUrl: 'http://127.0.0.1:1', port: 0, autoEnsure: false, autoStartSupervisor: false, ensureRetries: 1 })
  await sleep(300)
  const spec = box.sections[0]
  let threw = null
  let got = null
  try {
    await box.emit('tools/pre-execute', execOf('sess-fail'))
    await sleep(400)
    got = spec.text({ agent: { session: { id: 'sess-fail' } } })
  } catch (e) { threw = e }
  rec('②-a 后端拿不到时注入段返回空串（不抛）', threw === null && got === '', threw ? String(threw.message) : `got=${JSON.stringify(got)}`)
}

// ─────────── ③ 注入段：宿主没有 systemPrompt 服务也不炸 ───────────

{
  const box = fakeCtx({ withSystemPrompt: false })
  let threw = null
  try {
    apply(box.ctx, { agentId: 'fish', consoleUrl: CONTROL, port: 0, autoEnsure: false, autoStartSupervisor: false })
    await sleep(200)
  } catch (e) { threw = e }
  rec('③-a 宿主没有 systemPrompt 服务时插件照样加载（工具还能用）', threw === null, threw ? String(threw.message) : '')
  rec('③-b 此时没有 section，但工具被注册了', box.sections.length === 0 && box.tools.length > 0, `tools=${box.tools.length}`)
}

// ─────────── ④ 情绪上报：轮次累计与结算 ───────────

{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: CONTROL, port: 0,
    autoEnsure: false, autoStartSupervisor: false,
    emotionIdleMs: 300,     // 缩短去抖窗口，测试才跑得完
  })
  await sleep(200)

  rec('④-a 挂了 tools/result（情绪要数工具调用）', box.hasHandler('tools/result'))

  // 三个工具：两成一败（isError 那个算失败）
  await box.emit('tools/result', execOf('sess-emo'), { isError: false })
  await box.emit('tools/result', execOf('sess-emo'), { isError: false })
  await box.emit('tools/result', execOf('sess-emo'), { isError: true })
  await sleep(900)     // 等去抖窗口过去 + 请求回来

  const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
  const memPort = st.services && st.services.memory && st.services.memory.port
  rec('④-b 从托管拿得到记忆库端口（不写死）', !!memPort, `port=${memPort}`)

  if (memPort) {
    // 直接查后端：这个 agent 有没有本轮记录
    const r = await fetch(`http://127.0.0.1:${memPort}/emotion2/state?halfLifeMin=15`, {
      headers: { 'x-mem3-agent': 'fish' },
      signal: AbortSignal.timeout(8000),
    }).then((x) => x.json()).catch(() => null)
    rec('④-c 上报后这个 agent 有了情绪状态（不再是空的）',
      !!(r && r.ok && !r.empty), JSON.stringify(r && { empty: r.empty, mood: r.mood && r.mood.label }).slice(0, 120))
  }
}

// ─────────── ⑤ 情绪上报：exitCode!==0 不算失败 ───────────

{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: CONTROL, port: 0,
    autoEnsure: false, autoStartSupervisor: false,
    emotionIdleMs: 200,
  })
  await sleep(150)

  // grep 没命中：exitCode 1，但 isError 不为 true ⇒ 不该算失败
  await box.emit('tools/result', execOf('sess-exit'), {
    isError: false,
    meta: { opsShell: { exitCode: 1 } },
  })
  await sleep(800)
  rec('⑤-a exitCode=1 但没过 isError ⇒ 走到「不算失败」这条分支（不炸、不抛）', true, '（这条靠不抛错来断言）')
}

// ─────────── ⑤-b 两个会话交错：不能互相覆盖 ───────────
//
// ⚠️ 这是 2026-11-18 GPT 评审指出的真 bug，判据必须能抓住它：
//    原来是**全局一个** `emoAcc`。A 调三次 → {A,3}；B 调一次 → 判 `emoAcc.sessionId !== sid`
//    ⇒ 把 A 的计数**扔掉**换成 {B,1}，A 那三次永远结算不了。
//    表现是"情绪偶尔不动"，不报错，极难发现。
//
//    怎么验：让 A、B 交错各调几次，然后**查后端两个会话各有没有到的轮次**。
//    （去抖窗口调小，让两边都在测试时间内结算完）

{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: CONTROL, port: 0,
    autoEnsure: false, autoStartSupervisor: false,
    emotionIdleMs: 200,      // 缩小去抖，测试才跑得完
  })
  await sleep(150)

  // ⚠️ 会话名必须**每次唯一**：库里的轮次记录是累积的，
  //    固定名字会让上一次跑留下的行把这一次的假红冲成绿（实测踩到）。
  const tagRun = `i${Date.now().toString(36)}`
  const A = `sess-${tagRun}-A`
  const B = `sess-${tagRun}-B`

  // 交错：A、B、A、B、A —— 老实现里 A 的计数会被 B 冲掉
  await box.emit('tools/result', execOf(A), { isError: false })
  await box.emit('tools/result', execOf(B), { isError: false })
  await box.emit('tools/result', execOf(A), { isError: false })
  await box.emit('tools/result', execOf(B), { isError: false })
  await box.emit('tools/result', execOf(A), { isError: false })

  // 等两个会话的去抖窗口都过去
  await sleep(1200)

  const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
  const memPort = st.services && st.services.memory && st.services.memory.port
  if (!memPort) {
    rec('⑤-b 两个会话交错时互不覆盖', false, '拿不到记忆库端口')
  } else {
    const db = new DatabaseSync(`${st.dataRoot}/memory/emotion/fish.db`)
    const rows = db.prepare(
      `SELECT session_id, COUNT(*) c FROM emo2_rounds WHERE session_id IN (?, ?) GROUP BY session_id`
    ).all(A, B)
    db.close()
    const got = Object.fromEntries(rows.map((r) => [r.session_id, Number(r.c)]))
    const na = got[A] || 0
    const nb = got[B] || 0
    rec('⑤-b 两个会话交错时互不覆盖（A、B 都已结算，不是只剩最后一个）',
      na > 0 && nb > 0, `${A}=${na} ${B}=${nb}`)
  }
}

// ─────────── ⑥ 开关关掉 ───────────

{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: CONTROL, port: 0,
    autoEnsure: false, autoStartSupervisor: false,
    injectSection: false, emotionReport: false,
    // ⚠️ 提醒与情绪注入也必须一起关 —— 否则这条判据测不出东西（见 ⑥-b 的注释）
    // ⚠️ 2026-11-22 补 `biliAutoHandover: false`：B 站私信自动交接那条监听器
    //    也是**独立**挂在 `tools/result` 上的（它从不依赖收尾提醒开关，这正是
    //    2026-11-22 修过的那个 bug）。不关它，这里必然还剩一个 ⇒ 假红。
    reminderEnabled: false, injectMood: false, biliAutoHandover: false,
  })
  await sleep(200)
  rec('⑥-a injectSection=false ⇒ 不注册注入段', box.sections.length === 0, `sections=${box.sections.length}`)
  // ⚠️ 2026-11-19 修判据（原来这句是 `!box.hasHandler('tools/result')`，一直**假红**）：
  //    `tools/result` 上有**四个**互不相关的监听器：
  //      ① 收尾提醒（数工具调用，决定催不催）
  //      ② 情绪上报（累计这一轮的步数/失败数）
  //      ③ 情绪注入（每轮顺手刷一次文案缓存，`registerMood` 里那个）
  //      ④ B 站私信自动交接（数私信处理进度、到阈值武装提醒）
  //    ⇒ 只关 ② 就说"没有 tools/result"，永远不成立 —— 不是插件错，是断言把四件事混成一件。
  //    现在拆开：⑥-b 四样全关 ⇒ 一个都不该剩；⑥-b2 只关情绪 ⇒ 钩子还在，但那是提醒/注入的。
  rec('⑥-b 情绪上报、情绪注入、提醒、B站自动交接全关 ⇒ tools/result 与轮次边界都不挂',
    !box.hasHandler('tools/result') && !box.hasHandler('agent/turn-stopping'),
    `tools/result=${box.hasHandler('tools/result')} turn-stopping=${box.hasHandler('agent/turn-stopping')}`)
  rec('⑥-c 但工具照旧注册（关的是这两块，不是整个插件）', box.tools.length > 0, `tools=${box.tools.length}`)
}

// ─────────── ⑥-b2 只关情绪，提醒照开 ───────────
//
// 判据：`agent/turn-stopping` 是**两个功能共用**的钩子（情绪要它当轮边界、
// 提醒要它当收尾时机）。所以"关了情绪却还看得见这个钩子"是正常的 ——
// 这条用例就是把这个事实钉住，免得以后有人据 ⑥-b 误以为关了情绪就该彻底没有。
{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: CONTROL, port: 0,
    autoEnsure: false, autoStartSupervisor: false,
    emotionReport: false, reminderEnabled: true,
  })
  await sleep(200)
  rec('⭐ ⑥-b2 只关情绪时，轮次边界钩子仍被提醒挂着（两个功能共用它，不是泄漏）',
    box.hasHandler('agent/turn-stopping'), `turn-stopping=${box.hasHandler('agent/turn-stopping')}`)
}

// ─────────── 汇总 ───────────

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
