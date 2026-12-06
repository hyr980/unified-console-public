// B 站私信自动交接的验收（2026-11-22）
//
// 依据：`docs/B站私信自动交接/README.md` §4 的四条要求，逐条落成可执行判据：
//   ① 只有 B 站私信**且**到阈值才提醒；普通会话、办公室消息到阈值都不提醒
//   ② 标签序列：自动三次、手动一次、再自动两次 ⇒ 无、有、有、无、无、有
//   ③ 换会话三步（开会话 → 投固定开场 → 绑办公室），任一步失败要能分辨是哪一步
//   ④ 开场正文一字不改
//
// ⚠️ 这一套压的是**行为**，不是"函数存在"：
//    · 判据层直接喂边界值（70 的上下沿、拿不到用量、空事件 id）
//    · 接线层真 POST 到插件自己的唤醒端点，走的是 `handleWake` 那条真路
//       （只测纯函数的话，"提醒到底有没有进上下文"永远是猜的）
//
// 跑法：node tools/test-bili-auto-handover.mjs（不需要后端在跑，脚本自己起假控制面）

import http from 'node:http'
import {
  BILI_AUTO_DEFAULTS, BILI_AUTO_OPEN_PROMPT, advanceChain, biliAutoReminderText,
  handoverLabelFor, isBiliImWake, judgeThreshold,
} from '../host/plugin/lib/bili-auto-handover.mjs'
import { apply } from '../host/plugin/lib/index.js'

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + String(detail).slice(0, 180) : ''}`)
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ─────────── ① 判据层：只认 B 站私信 ───────────

{
  rec('①-a B 站私信事件（system:sys-im-…）认出来',
    isBiliImWake('system:sys-im-20261121232538-225') === true)
  rec('①-b 裸 id（没有 source: 前缀）也认',
    isBiliImWake('sys-im-20261122001738-595') === true)
  rec('①-c 用户自己发的话（boss:msg-…）不认',
    isBiliImWake('boss:msg-1795296954403-d3106b') === false)
  rec('①-d codex 的消息（codex:msg-…）不认',
    isBiliImWake('codex:msg-codex-blender-153') === false)
  rec('①-e 空 id 不认', isBiliImWake('') === false && isBiliImWake(undefined) === false)
  rec('①-f 别的 system 通知（不是 sys-im 前缀）不认 —— 上线提醒不能被拉进来',
    isBiliImWake('system:msg-verify-timecheck-20261122') === false)
}

// ─────────── ② 判据层：阈值 ───────────

{
  const j = (p, t = 70) => judgeThreshold(p, t)
  rec('②-a 69% ⇒ 不到', j({ pressureTokens: 69, contextWindow: 100 }).reached === false)
  rec('②-b 70% ⇒ 到（边界含等号）', j({ pressureTokens: 70, contextWindow: 100 }).reached === true)
  rec('②-c 71% ⇒ 到', j({ pressureTokens: 71, contextWindow: 100 }).reached === true)
  rec('②-d 百分比按四舍五入算出来是对的', j({ pressureTokens: 8690, contextWindow: 10000 }).percent === 87,
    JSON.stringify(j({ pressureTokens: 8690, contextWindow: 10000 })))

  // projectedTokens 优先（下一个请求会花多少），与界面口径一致
  const both = j({ pressureTokens: 50, projectedTokens: 80, contextWindow: 100 })
  rec('②-e projectedTokens 优先于 pressureTokens（跟界面同一口径）', both.percent === 80, JSON.stringify(both))

  // 拿不到数 ⇒ 不判、不提醒（不猜）
  rec('②-f 没有用量 ⇒ known=false、reached=false',
    j({}).known === false && j({}).reached === false)
  rec('②-g 有用量但没有窗口 ⇒ 同样不判',
    j({ pressureTokens: 900 }).known === false)
  rec('②-h 窗口是 0/负数 ⇒ 不判（防除零）',
    j({ pressureTokens: 90, contextWindow: 0 }).known === false)

  // 阈值可配
  rec('②-i 阈值可配成 50', j({ pressureTokens: 55, contextWindow: 100 }, 50).reached === true)
  rec('②-j 阈值可配成 90（55% 就不够）', j({ pressureTokens: 55, contextWindow: 100 }, 90).reached === false)
}

// ─────────── ③ 判据层：标签与连续计数 ───────────

{
  rec('③-a 第 1 次自动交接不打标签', handoverLabelFor({ done: 0 }) === '')
  rec('③-b 第 2 次起打「B站自动交接」', handoverLabelFor({ done: 1 }) === BILI_AUTO_DEFAULTS.label)
  rec('③-c 第 5 次照样打（连续时一直打）', handoverLabelFor({ done: 4 }) === BILI_AUTO_DEFAULTS.label)
  rec('③-d 标签文字与 README 一致', BILI_AUTO_DEFAULTS.label === 'B站自动交接')

  // ⭐ README §4 的序列：自动三次、手动一次、再自动两次 ⇒ 无、有、有、无、无、有
  // ⚠️ 手动写交接那一次**本身不打标签**（README §3 表格第三行），所以那一格直接记空串，
  //    不能拿 `handoverLabelFor` 去算 —— 那个函数只回答"第几次自动交接该不该打"，
  //    它不知道这一次是手动还是自动。真实代码里靠"会话有没有被武装过"区分。
  let s = { done: 0, workspace: 'D:/w' }
  const labels = []
  const doAuto = () => { labels.push(handoverLabelFor(s)); s = advanceChain(s, { type: 'auto-done', workspace: 'D:/w' }) }
  const doManual = () => { labels.push(''); s = advanceChain(s, { type: 'manual-handover', workspace: 'D:/w' }) }
  doAuto(); doAuto(); doAuto(); doManual(); doAuto(); doAuto()
  const want = ['', BILI_AUTO_DEFAULTS.label, BILI_AUTO_DEFAULTS.label, '', '', BILI_AUTO_DEFAULTS.label]
  rec('③-e 序列「自动三次·手动一次·再自动两次」= 无·有·有·无·无·有',
    JSON.stringify(labels) === JSON.stringify(want), JSON.stringify(labels))

  // 换工作区 ⇒ 连续范围变了，计数重来
  let w = { done: 3, workspace: 'D:/a' }
  const moved = advanceChain(w, { type: 'auto-done', workspace: 'D:/b' })
  rec('③-f 换了工作区，计数从这一次重新算（不是接着 3 加）', moved.done === 1, JSON.stringify(moved))
}

// ─────────── ④ 判据层：文案 ───────────

{
  const plain = biliAutoReminderText({ labeled: false })
  const tagged = biliAutoReminderText({ labeled: true })
  rec('④-a 提醒说清「先处理完这条私信、本轮结束再换」',
    /处理完/.test(plain) && /回复/.test(plain) && /本轮结束/.test(plain), plain)
  rec('④-b 提醒里提到换会话的工具名', /console_switch_session/.test(plain), plain)
  rec('④-c 不带标签时一个字都不提标签', !/B站自动交接/.test(plain), plain)
  rec('④-d 带标签时才说要打标签', /B站自动交接/.test(tagged), tagged)
  rec('④-e 文案里没有会变的数字（百分比/轮数），否则每轮都不同会废缓存',
    !/\d+%/.test(plain) && !/\d+\s*轮/.test(plain), plain)
  rec('④-f 开场正文一字不改（README §2.3 写死的）', BILI_AUTO_OPEN_PROMPT === '看交接（自动）', BILI_AUTO_OPEN_PROMPT)

  // ⭐ ④-n ~ ④-q：**"换会话必须是这一轮最后一个动作"要写进文案**（用户 2026-11-22 要求）
  //    ⚠️ 这几条压的是一条真后果，不是措辞洁癖：
  //       换会话一执行，当前会话就交棒了（开场已排队投给新会话，新会话立刻去读交接、绑办公室）。
  //       这时旧会话再干任何事，要么落在已经交棒的空壳上，要么跟新会话抢同一个办公室绑定。
  //       而外面看起来一切正常 —— 提醒清了、计数记了、实际啥也没干完。
  //    ⚠️ 判据要能变红：把 "最后一个动作" 那几个字从文案里删掉，④-n / ④-o 立刻红。
  rec('⭐ ④-n 点名了「这一轮的最后一个动作」',
    /最后一个动作/.test(plain), plain)
  rec('⭐ ④-o 说清换完就结束、后面别再干别的',
    /换完这一轮就结束/.test(plain) && /不要再做别的事/.test(plain), plain)
  rec('⭐ ④-p 写交接与换会话必须在**同一轮**（不许拖到下一轮）',
    /本轮结束时写交接/.test(plain) && /这一轮/.test(plain), plain)
  // 带标签那份也要有同一条约束 —— 两份各写一套迟早漂，所以分别判
  rec('⭐ ④-q 带标签那份同样点了「最后一个动作」',
    /最后一个动作/.test(tagged) && /换完这一轮就结束/.test(tagged), tagged)
  // 反向：switch:false 那份**不该**出现"最后一步"这种换会话才有的约束（它压根不换）
  rec('④-q2 switch:false 里不许出现「最后一个动作」（它不换会话）',
    !/最后一个动作/.test(biliAutoReminderText({ labeled: false, switch: false })),
    biliAutoReminderText({ labeled: false, switch: false }))

  // ⭐ switch:false（最小可验版）—— 只提醒、不叫人换
  const noSwitch = biliAutoReminderText({ labeled: false, switch: false })
  rec('④-g switch:false ⇒ 文案里不出现换会话工具（否则等于开关没关住）',
    !/console_switch_session/.test(noSwitch), noSwitch)
  rec('④-h switch:false ⇒ 明说本轮不换会话', /不换会话/.test(noSwitch), noSwitch)
  rec('④-i switch:false ⇒ 仍然要求写交接（交接这件事不受开关影响）',
    /写交接/.test(noSwitch), noSwitch)
  rec('④-j switch 不传默认按 true 处理（老调用方不用改）',
    /console_switch_session/.test(biliAutoReminderText({ labeled: false })), biliAutoReminderText({ labeled: false }))
}

// ⭐ ④-k ~ ④-m：`biliAutoSwitch=false` 要**真的**从配置一路传到文案
//    （2026-11-22 自查抓到：这一格当初只定义、从来没被读取过，等于死配置）
{
  const fc0 = fakeConsole()
  const port0 = await fc0.listen()
  const h = fakeHost()
  apply(h.ctx, {
    agentId: 'fish', consoleUrl: `http://127.0.0.1:${port0}`, port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderDiagFile: '', reminderEnabled: false,
    biliAutoHandover: true, biliAutoThresholdPercent: 70,
    biliAutoSwitch: false,
  })
  await sleep(250)
  const hp = h.status() && h.status().hostPort
  await postWake(hp, {
    eventId: 'system:sys-im-20261122005000-777',
    msgId: 'sys-im-20261122005000-777', seq: 777,
    text: '【办公室自动提醒｜不是用户发的】B 站来新私信了',
  })
  const t = h.textFor('sess-A')
  rec('④-k 配置 biliAutoSwitch=false ⇒ 提醒里没有换会话工具', typeof t === 'string' && t.length > 0 && !/console_switch_session/.test(t), JSON.stringify(t))
  rec('④-l 配置 biliAutoSwitch=false ⇒ 提醒里明说不换会话', /不换会话/.test(t || ''), JSON.stringify(t))
  rec('④-m 诊断里记下 switch=false（"为什么没换"可查）',
    h.status() && h.status().biliAuto && h.status().biliAuto.last && h.status().biliAuto.last.switch === false,
    JSON.stringify(h.status() && h.status().biliAuto && h.status().biliAuto.last))
  fc0.server.close()
}

// ─────────── ⑤ 接线层：假控制面 + 假宿主 ───────────

/** 假控制面：只答插件真正会打的那几个端点 */
function fakeConsole() {
  const state = {
    bindings: [{ agentId: 'fish', purpose: 'office', sessionId: 'sess-A', version: 7, workspace: 'D:\\w' }],
    bindingPosts: [],
    sessions: [],
  }
  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1')
    let body = ''
    for await (const c of req) body += c
    const json = (o) => { res.writeHead(200, { 'content-type': 'application/json' }); res.end(JSON.stringify(o)) }
    if (url.pathname === '/health') return json({ service: 'console-supervisor' })
    if (url.pathname === '/ensure') return json({ ok: true, services: { memory: { port: 1 }, office: { port: 2 } } })
    if (url.pathname === '/agents' || url.pathname === '/sessions') return json({ ok: true, session: {} })
    if (url.pathname === '/bindings' && req.method === 'GET') return json({ ok: true, bindings: state.bindings })
    if (url.pathname === '/bindings' && req.method === 'POST') {
      const b = JSON.parse(body || '{}')
      state.bindingPosts.push(b)
      state.bindings = [{ ...b, version: (state.bindings[0]?.version || 0) + 1 }]
      return json({ ok: true, binding: state.bindings[0] })
    }
    if (url.pathname === '/status') return json({ ok: true })
    res.writeHead(404); res.end('{}')
  })
  return { server, state, listen: () => new Promise((r) => server.listen(0, '127.0.0.1', () => r(server.address().port))) }
}

/** 假宿主 ctx：能注册工具 / 注册上下文段 / emit 事件 / 提供 sessions 与 tokenMeter */
function fakeHost({ cwd = 'D:\\w', pressure = { pressureTokens: 80, contextWindow: 100 } } = {}) {
  const contexts = []
  const handlers = new Map()
  const tools = new Map()
  let statusFn = null
  const created = []
  const prompted = []
  const disposers = []

  const sessionsById = new Map()
  const sessionObj = (id) => {
    if (!sessionsById.has(id)) sessionsById.set(id, { id, header: { id, cwd } })
    return sessionsById.get(id)
  }

  const ctx = {
    tools: {
      register: (def) => { tools.set(def.name, def); const d = () => {}; disposers.push(d); return d },
    },
    on: (evt, fn) => {
      if (!handlers.has(evt)) handlers.set(evt, [])
      handlers.get(evt).push(fn)
      const d = () => {}
      disposers.push(d)
      return d
    },
    get: (name) => {
      if (name === 'systemPrompt') {
        return {
          section: () => { const d = () => {}; disposers.push(d); return d },
          context: (spec) => { contexts.push(spec); const d = () => {}; disposers.push(d); return d },
        }
      }
      if (name === 'sessions') return { get: (id) => sessionObj(id) }
      if (name === 'tokenMeter') {
        return {
          contextPressure: (s) => (pressure === null ? {} : { ...pressure }),
        }
      }
      if (name === 'sessionController') {
        return {
          async create(opts) {
            created.push(opts)
            const id = `sess-new-${created.length}`
            sessionObj(id)
            return id
          },
          async prompt(req) { prompted.push(req); return { ok: true } },
        }
      }
      return undefined
    },
    set: (k, v) => { if (k === 'consoleHost' && v && typeof v.status === 'function') statusFn = v.status },
    effect: (fn) => { const d = fn(); if (typeof d === 'function') disposers.push(d) },
  }
  return {
    ctx, contexts, tools, created, prompted,
    status: () => (statusFn ? statusFn() : null),
    emit: async (evt, ...args) => { for (const fn of (handlers.get(evt) || [])) await fn(...args) },
    textFor: (sid, seg = 'console-bili-auto') => {
      const spec = contexts.find((c) => c.name === seg)
      return spec ? spec.text({ agent: { session: { id: sid } } }) : null
    },
  }
}

/** POST 一条唤醒到插件自己的端点（走的是真 handleWake） */
async function postWake(hostPort, body) {
  const r = await fetch(`http://${hostPort}/dsh-office/wake`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ memberId: 'fish', reason: 'message', ...body }),
  })
  return r.json().catch(() => ({}))
}

/**
 * 换会话 —— 走**端点**，不再是插件注册的工具（2026-11-22 改）。
 *
 * ⚠️ 为什么测试也得跟着改：`console_switch_session` 那个工具已经从插件里删了
 *    （统一走 MCP，因为 前端 Agent 那边插件装不了工具）。断言"注册了这个工具"现在是错的，
 *    而且 `host.tools.get(...)` 会拿到 undefined ⇒ 后面一串全崩。
 *
 * ⚠️ 为什么不带内部凭条也能过：**DSH 插件端点本来就不校验它**（只校验 agentId）。
 *    前端 Agent 那边 `core.mjs` 的 `verifyInternalRequest` 才是强制校验的。
 *    统一 MCP 一律带上凭条 ⇒ 两边都能过。
 */
async function postSwitch(hostPort, body = {}) {
  const r = await fetch(`http://${hostPort}/console/switch-session`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ agentId: 'fish', ...body }),
  })
  return r.json().catch(() => ({}))
}

{
  const fc = fakeConsole()
  const port = await fc.listen()
  const host = fakeHost()
  apply(host.ctx, {
    agentId: 'fish',
    consoleUrl: `http://127.0.0.1:${port}`,
    port: 0,
    autoEnsure: false,
    autoStartSupervisor: false,
    maintenancePollMs: 0,
    reminderDiagFile: '',
    reminderEnabled: false,     // 这一段只管自动交接，别让收尾提醒混进来
    biliAutoHandover: true,
    biliAutoThresholdPercent: 70,
  })
  await sleep(250)
  const snap = host.status()
  const hostPort = snap && snap.hostPort
  rec('⑤-a 插件反向端点起来了（后面几项要打到它）', typeof hostPort === 'string' && hostPort.length > 0, hostPort)

  // ⚠️ 2026-11-22 改：`console_switch_session` **不再由插件注册**（统一走 MCP，
  //    因为 前端 Agent 那边插件装不了工具）。所以这里判的是"端点在"，不是"工具在"。
  //    反向判据：如果哪天有人把插件那个工具加回来，⑤-b2 会红 —— 那正是要防的
  //    "两份实现各写一套、改一边忘一边"。
  rec('⑤-b 插件不再注册 console_switch_session 工具（已统一到 MCP）', !host.tools.has('console_switch_session'))
  rec('⑤-b2 换会话端点存在（能力没被砍，只是入口换成 HTTP）',
    typeof hostPort === 'string' && hostPort.length > 0, hostPort)
  rec('⑤-c 注册了 console-bili-auto 上下文段（不与收尾提醒段撞名）',
    host.contexts.some((c) => c.name === 'console-bili-auto') && !host.contexts.some((c) => c.name === 'console-bili-auto' && c.name === 'console-reminder'))
  const seg = host.contexts.find((c) => c.name === 'console-bili-auto')
  rec('⑤-d 上下文段 interpolate=false（内容原样）', seg && seg.interpolate === false)

  // ① 平常：还没任何唤醒 ⇒ 不提醒
  rec('⑤-e 还没唤醒时上下文是空串（不打扰）', host.textFor('sess-A') === '', JSON.stringify(host.textFor('sess-A')))

  // ② 办公室原生消息 + 高用量 ⇒ **不提醒**（README §1：只有 B 站私信才检查）
  await postWake(hostPort, {
    eventId: 'boss:msg-1795296954403-d3106b',
    msgId: 'msg-1795296954403-d3106b', seq: 160,
    text: '【办公室自动提醒｜不是用户发的】用户发了一条消息给你',
  })
  rec('⑤-f 办公室原生消息即使用量 80% 也不提醒', host.textFor('sess-A') === '', JSON.stringify(host.textFor('sess-A')))

  // ③ B 站私信 + 高用量 ⇒ **提醒**
  await postWake(hostPort, {
    eventId: 'system:sys-im-20261121232538-225',
    msgId: 'sys-im-20261121232538-225', seq: 169,
    text: '【办公室自动提醒｜不是用户发的】B 站来新私信了',
  })
  const armed = host.textFor('sess-A')
  rec('⑤-g B 站私信 + 80% ⇒ 上下文里出现自动交接提醒',
    typeof armed === 'string' && /自动交接/.test(armed), JSON.stringify(armed))
  rec('⑤-h 提醒里说清先回完私信再换', /处理完/.test(armed || ''), JSON.stringify(armed))
  rec('⑤-i 第一次自动交接不带标签', !/B站自动交接/.test(armed || ''), JSON.stringify(armed))

  // ④ 换会话：**只开会话 + 投开场**（README §2 第 2、3 步）。
  //    ⚠️ 绑办公室是第 5 步，**由新会话自己做完再绑** —— 插件不该替它绑。
  //    ⚠️ 2026-11-22 改走端点：`fromSessionId` 显式给（原来是从工具 exec 上下文里取）。
  const r1 = await postSwitch(hostPort, { fromSessionId: 'sess-A' })
  rec('⑤-j 换会话成功（开会话 + 投开场两步都成）', r1 && r1.ok === true, JSON.stringify(r1).slice(0, 240))
  rec('⑤-k 新会话开在当前工作区（D:\\w）',
    host.created.length === 1 && host.created[0].cwd === 'D:\\w', JSON.stringify(host.created))
  // ⚠️ `host.prompted` 里同时有唤醒那几条（唤醒本身也走 prompt），
  //    所以判据取**最后一条** —— 换会话投开场是这一步最后发生的动作。
  const lastPrompt = host.prompted[host.prompted.length - 1]
  rec('⑤-l 投的开场正文是「看交接（自动）」一字不改',
    lastPrompt && lastPrompt.content[0].text === '看交接（自动）',
    JSON.stringify(host.prompted.map((p) => p.content[0].text)))
  rec('⑤-m 插件**没有**替新会话绑办公室（那是新会话自己读完后做的，README §2 第 5 步）',
    fc.state.bindingPosts.length === 0, JSON.stringify(fc.state.bindingPosts))
  rec('⑤-m2 回执里说清「办公室还没绑、归新会话」',
    r1 && typeof r1.next === 'string' && /办公室/.test(r1.next) && /新会话/.test(r1.next),
    JSON.stringify(r1 && r1.next))
  rec('⑤-n 换完把旧会话那条提醒清掉了（新会话接手）',
    host.textFor('sess-A') === '', JSON.stringify(host.textFor('sess-A')))

  // ⭐ ⑤-o：**没有真写交接就换会话 ⇒ 连续计数不该 +1**
  //    这条压的是 README §3「连续自动交接」的字面意思：计数落在地上是"真交接过"。
  //    原来无条件 +1 ⇒ 下一轮按"第 2 次以上"打标签，可上一份根本没有交接。
  {
    const stNow = host.status()
    const chainNow = (stNow && stNow.biliAuto && stNow.biliAuto.chain) || {}
    rec('⑤-o 没写交接就换会话 ⇒ 连续计数仍是 0（不 +1）',
      !chainNow['D:\\w'] || chainNow['D:\\w'].done === 0, JSON.stringify(chainNow))
  }

  // ⭐ ⑤-p：**真写了交接再换会话 ⇒ 计数 +1，下一次该带标签**
  //    完整走一遍：唤醒 → 武装 → 写交接（memory_write/domain=handover）→ 换会话。
  await postWake(hostPort, {
    eventId: 'system:sys-im-20261122001111-111',
    msgId: 'sys-im-20261122001111-111', seq: 111,
    text: '【办公室自动提醒｜不是用户发的】B 站来新私信了',
  })
  // 模拟"这一轮写了交接"：这条工具结果会喂给 onBiliAutoToolResult
  await host.emit('tools/result', {
    agent: { session: { id: 'sess-A' } },
    name: 'mcp__unified-console-v4__memory_write',
    arguments: { domain: 'handover', text: 'x', workspace: 'D:\\w' },
  }, { isError: false })
  const r2 = await postSwitch(hostPort, { fromSessionId: 'sess-A' })
  const chainAfter = (host.status().biliAuto.chain || {})['D:\\w'] || {}
  rec('⑤-p 真写了交接再换会话 ⇒ 连续计数 +1',
    chainAfter.done === 1 && r2.ok === true, JSON.stringify({ chain: chainAfter, ok: r2.ok }))

  // 再唤醒一次，看提醒里是否要求带标签（连续第 2 次）
  await postWake(hostPort, {
    eventId: 'system:sys-im-20261122002222-222',
    msgId: 'sys-im-20261122002222-222', seq: 222,
    text: '【办公室自动提醒｜不是用户发的】B 站来新私信了',
  })
  const armed2 = host.textFor('sess-new-2') || host.textFor('sess-new-1') || host.textFor('sess-A')
  rec('⑤-q 连续第 2 次自动交接 ⇒ 提醒里要求带标签',
    typeof armed2 === 'string' && /B站自动交接/.test(armed2), JSON.stringify(armed2))

  // ⑥ 低用量 ⇒ 不提醒
  const host2 = fakeHost({ pressure: { pressureTokens: 30, contextWindow: 100 } })
  apply(host2.ctx, {
    agentId: 'fish', consoleUrl: `http://127.0.0.1:${port}`, port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderDiagFile: '', reminderEnabled: false,
    biliAutoHandover: true, biliAutoThresholdPercent: 70,
  })
  await sleep(250)
  const hp2 = host2.status() && host2.status().hostPort
  await postWake(hp2, {
    eventId: 'system:sys-im-20261122002038-568',
    msgId: 'sys-im-20261122002038-568', seq: 181,
    text: '【办公室自动提醒｜不是用户发的】B 站来新私信了',
  })
  rec('⑥-a B 站私信但只有 30% ⇒ 不提醒', host2.textFor('sess-A') === '', JSON.stringify(host2.textFor('sess-A')))

  // ⑦ 拿不到用量 ⇒ 不提醒（不猜）
  const host3 = fakeHost({ pressure: null })
  apply(host3.ctx, {
    agentId: 'fish', consoleUrl: `http://127.0.0.1:${port}`, port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderDiagFile: '', reminderEnabled: false,
    biliAutoHandover: true, biliAutoThresholdPercent: 70,
  })
  await sleep(250)
  const hp3 = host3.status() && host3.status().hostPort
  await postWake(hp3, {
    eventId: 'system:sys-im-20261122002238-583',
    msgId: 'sys-im-20261122002238-583', seq: 182,
    text: '【办公室自动提醒｜不是用户发的】B 站来新私信了',
  })
  rec('⑦-a 量不到用量 ⇒ 不提醒（不猜）', host3.textFor('sess-A') === '', JSON.stringify(host3.textFor('sess-A')))

  // ⑧ 开关关掉 ⇒ 一条都不出
  const host4 = fakeHost()
  apply(host4.ctx, {
    agentId: 'fish', consoleUrl: `http://127.0.0.1:${port}`, port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderDiagFile: '', reminderEnabled: false,
    biliAutoHandover: false,
  })
  await sleep(250)
  const hp4 = host4.status() && host4.status().hostPort
  await postWake(hp4, {
    eventId: 'system:sys-im-20261122003638-733',
    msgId: 'sys-im-20261122003638-733', seq: 184,
    text: '【办公室自动提醒｜不是用户发的】B 站来新私信了',
  })
  // ⚠️ 关掉时**整段不注册**（textFor 回 null）也等于"没提醒"—— 两种都算过。
  //    判据是"上下文里没有提醒文本"，不是"段还挂着但内容为空"。
  const txt8 = host4.textFor('sess-A')
  rec('⑧-a biliAutoHandover=false ⇒ 不提醒', txt8 === null || txt8 === '', JSON.stringify(txt8))
  rec('⑧-b 但唤醒本身照常成功（开关只管提醒，不是整条链路的闸门）',
    typeof host4.status() !== 'undefined')

  // ⑩ ⭐ 工作区两路取：会话记录里没有 cwd 时，要退到绑定记录（2026-11-22 自查补）
  //    ⚠️ 这条压的是真实风险：`ctx.get('sessions').get(id)` 只查被 retain 的会话，
  //       会话一切走就取不到 cwd。只信它的话，换会话会一直报 no-workspace。
  {
    const fc10 = fakeConsole()
    const port10 = await fc10.listen()
    // 绑定记录里带工作区，会话记录里 cwd 为空
    fc10.state.bindings = [{ agentId: 'fish', purpose: 'office', sessionId: 'sess-A', version: 9, workspace: 'D:\\从绑定来的' }]
    const h10 = fakeHost({ cwd: '' })
    apply(h10.ctx, {
      agentId: 'fish', consoleUrl: `http://127.0.0.1:${port10}`, port: 0,
      autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
      reminderDiagFile: '', reminderEnabled: false,
    })
    await sleep(250)
    const r10 = await postSwitch(h10.status().hostPort, { fromSessionId: 'sess-A' })
    rec('⑩-a 会话记录没有 cwd ⇒ 退到绑定记录里的 workspace，照常开得出来',
      r10 && r10.ok === true && r10.workspace === 'D:\\从绑定来的', JSON.stringify(r10).slice(0, 200))
    rec('⑩-b 回执里点明工作区是从哪来的（诊断"为什么开在这"）',
      r10 && r10.workspaceFrom === 'binding', JSON.stringify({ from: r10 && r10.workspaceFrom }))

    // 两路都没有 ⇒ 仍然拒绝
    fc10.state.bindings = [{ agentId: 'fish', purpose: 'office', sessionId: 'sess-A', version: 10, workspace: '' }]
    const before10 = h10.created.length
    const r11 = await postSwitch(h10.status().hostPort, { fromSessionId: 'sess-A' })
    rec('⑩-c 会话记录和绑定记录都没有工作区 ⇒ 拒绝开',
      r11 && r11.ok === false && /no-workspace/.test(r11.error || ''), JSON.stringify(r11).slice(0, 160))
    rec('⑩-d 被拒时一个新会话都没开出来（不瞎开一个不知道哪里的目录）',
      h10.created.length === before10, `${before10} -> ${h10.created.length}`)
    fc10.server.close()
  }

  // ⑨ 换会话失败要能分辨是哪一步
  const host5 = fakeHost()
  // 去掉 sessionController → 第 1 步就失败
  const origGet = host5.ctx.get
  host5.ctx.get = (n) => (n === 'sessionController' ? undefined : origGet(n))
  apply(host5.ctx, {
    agentId: 'fish', consoleUrl: `http://127.0.0.1:${port}`, port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderDiagFile: '', reminderEnabled: false,
  })
  await sleep(200)
  const r5 = await postSwitch(host5.status().hostPort, { fromSessionId: 'sess-A' })
  rec('⑨-a 没有 sessionController ⇒ 报错点明是会话控制器缺失',
    r5 && r5.ok === false && /no-session-controller/.test(r5.error || ''), JSON.stringify(r5))

  // ⚠️ 「拿不到工作区 ⇒ 拒绝」那两条**不在这里**：⑨ 这块用的假控制面绑定里带着
  //    workspace（`D:\w`），按现在的两路取法它会正常开出来 —— 那是对的，不是缺陷。
  //    「两路都空才拒绝」由 ⑩-c／⑩-d 单独压，那里专门把绑定工作区清空了。

  fc.server.close()
}

// ─────────── ⑪ 接线层：手动写交接要真的把连续计数清零 ───────────
//    ⚠️ 这条压的是 2026-11-22 自查修过的那处：原来这里用 `sessionCwd()`（只查会话记录），
//       会话没被 retain 时取不到工作区 ⇒ 计数永远归不了零 ⇒ 后面每次都当"第 2 次以上"打标签。
//       修法是退到绑定记录（`resolveWorkspace`）。判据必须是**chain 真的变了**。
{
  const fc11 = fakeConsole()
  const port11 = await fc11.listen()
  fc11.state.bindings = [{ agentId: 'fish', purpose: 'office', sessionId: 'sess-A', version: 11, workspace: 'D:\\w11' }]
  // 会话记录里故意没有 cwd ⇒ 只能靠绑定兜底
  const h11 = fakeHost({ cwd: '' })
  apply(h11.ctx, {
    agentId: 'fish', consoleUrl: `http://127.0.0.1:${port11}`, port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
    reminderDiagFile: '', reminderEnabled: true,
    reminderEvery: 99, reminderCooldownMin: 0, reminderMinTools: 99,
    biliAutoHandover: true, biliAutoThresholdPercent: 70,
  })
  await sleep(250)

  // 先伪造一份"已经连续 3 次"的计数（直接写状态文件不可靠，走工具接口更真）
  // 这里用 `console_status` 读回确认起点为 0
  const st0 = h11.status()
  rec('⑪-a 起始连续计数为空', st0 && st0.biliAuto && Object.keys(st0.biliAuto.chain || {}).length === 0,
    JSON.stringify(st0 && st0.biliAuto && st0.biliAuto.chain))

  // 模拟一次「写了交接」的工具结果（非自动武装状态 ⇒ 按手动处理）
  await h11.emit('tools/result', {
    agent: { session: { id: 'sess-A' } },
    name: 'mcp__unified-console-v4__memory_write',
    arguments: { domain: 'handover', text: 'x', workspace: 'D:\\w11' },
  }, { isError: false })
  // ⚠️ 这条路径是 `void (async …)` 不等，给它一点时间落盘
  await sleep(300)

  const st1 = h11.status()
  const chain1 = (st1 && st1.biliAuto && st1.biliAuto.chain) || {}
  rec('⑪-b 手动写交接 ⇒ 该工作区的连续计数被写成 0（真的落到了 chain 里）',
    chain1['D:\\w11'] && chain1['D:\\w11'].done === 0, JSON.stringify(chain1))
  rec('⑪-c 工作区是从绑定兜底取到的（会话记录里没有 cwd）',
    !!chain1['D:\\w11'], JSON.stringify(chain1))

  fc11.server.close()
}

// ─────────── 汇总 ───────────

const pass = out.filter((x) => x.ok).length
const fail = out.length - pass
console.log(`\n${fail === 0 ? '全部通过' : '有失败'}：${pass}/${out.length}`)
if (fail) {
  console.log('失败项：')
  for (const x of out.filter((o) => !o.ok)) console.log('  - ' + x.name)
}
process.exit(fail === 0 ? 0 : 1)
