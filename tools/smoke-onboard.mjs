// 第三轮验收的两条：新成员不经办公室 register 也能被收信；并发在途失败后能补投。
//
// ⚠️ 两条的共同点：**都是"看上去已经成功"的假象**。
//    ① 插件把登记报给控制面了、绑定也成了，但办公室发信前的收件人校验读的是**另一份**
//       成员卡 ⇒ 回「收件人不存在」。旧的 smoke-relay 预先调过一次旧 register，正好绕开。
//    ② 并发第二个请求因为 inflight 回了 `{ok:true, duplicate:true}` ⇒ 办公室记成功、
//       写进防重表；而在途那个最后失败了 ⇒ 这条唤醒彻底丢（重发被"已叫醒过"挡）。
//
// ⇒ 判据必须从**干净数据**起、且**不调旧 register**，否则测不到。
//
// 跑法：node tools/smoke-onboard.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const OFFICE = 'http://127.0.0.1:27887'
const CONTROL = 'http://127.0.0.1:29395'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

async function loadToken() {
  try {
    const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(4000) }).then((r) => r.json())
    return readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
  } catch { return '' }
}
const TOKEN = await loadToken()
if (!TOKEN) { console.error('没拿到内部凭条（控制面没起来？）'); process.exit(1) }

const post = async (url, body, headers) => {
  const r = await fetch(url, {
    method: 'POST', headers: { 'content-type': 'application/json', ...(headers || {}) },
    body: JSON.stringify(body), signal: AbortSignal.timeout(20000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}
const officeSend = (memberId, env) =>
  post(`${OFFICE}/api/message`, { memberId, envelope: env }, { 'x-console-internal': TOKEN })

// 每次跑用唯一的 agent id，保证"办公室没见过这张卡"
const tag = Date.now().toString(36)
const NEW_AGENT = `new-${tag}`
const SENDER = 'fish'
let seq = 0
const envelope = (to, text) => ({
  id: `onb-${tag}-${++seq}`, source: SENDER, specversion: '1.0', type: 'chat.message',
  to, time: new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14), data: { text },
})

try {
  // ── 1. 起真插件，只做"控制面登记 + 绑定"，**绝不调办公室 register** ──
  const { apply } = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)
  const prompts = []
  let status = null
  let preExec = null
  let dispose = null
  apply({
    tools: { register() { return () => {} } },
    get() {
      return {
        async prompt(req) {
          prompts.push({ sessionId: req.sessionId, text: (req.content || []).map((c) => c.text).join('') })
          return { ok: true }
        },
      }
    },
    set(_k, v) { status = v },
    on(n, fn) { if (n === 'tools/pre-execute') preExec = fn; return () => {} },
    effect(fn) { dispose = fn(); return fn },
  }, { agentId: NEW_AGENT, port: 0, autoEnsure: false, autoStartSupervisor: false, consoleUrl: CONTROL })

  for (let i = 0; i < 200 && !(status && status.status().listening); i++) await sleep(20)
  if (!status || !status.status().listening) throw new Error('插件没起来')
  const hostPort = status.status().hostPort
  const SID = `sess-${tag}`

  // 插件自己的上报路径（真实链路就是这样：tools/pre-execute 里报会话）
  await preExec({ agent: { session: SID } })
  await sleep(600)

  // 办公绑定（这一步插件自己也做，这里直接调控制面保证顺序）
  await post(`${CONTROL}/bindings`, { agentId: NEW_AGENT, purpose: 'office', sessionId: SID, host: hostPort })

  // ⚠️ 关键检查：办公室此刻**没有**这张卡
  const beforeCards = await post(`${OFFICE}/api/call`, { memberId: 'boss', tool: 'get_members', args: {} }, { 'x-console-internal': TOKEN })
  const hasCard = ((beforeCards.body?.data?.members) || []).some((m) => m.id === NEW_AGENT)
  rec('前置：办公室本来没有这张卡', !hasCard, hasCard ? '（已有卡 ⇒ 前一跑留下的，这条测不干净）' : '')

  // ── 2. 另一个 agent 经 MCP 语义发信 → 不能被「收件人不存在」拒 ──
  prompts.length = 0
  const r1 = await officeSend(SENDER, envelope([NEW_AGENT], '新成员第一条'))
  rec('新成员不经旧 register 也能被收信', r1.body?.ok !== false,
    r1.body?.ok === false ? JSON.stringify(r1.body).slice(0, 200) : `seq=${r1.body?.seq}`)
  await sleep(800)
  rec('插件真的收到了唤醒', prompts.length >= 1, prompts.length ? `prompt ${prompts.length} 次` : '一次都没有')

  // 补卡之后能 push 还得靠门牌号 —— 插件没报过 host，这里要确认办公室记下了
  const afterCards = await post(`${OFFICE}/api/call`, { memberId: 'boss', tool: 'get_members', args: {} }, { 'x-console-internal': TOKEN })
  const card = ((afterCards.body?.data?.members) || []).find((m) => m.id === NEW_AGENT)
  rec('办公室按控制面补齐了成员卡', !!card, card ? `host=${card.host || '(无)'}` : '没补上！')

  // 这条要单列：补了卡但**没有门牌号**的话，推送仍然到不了 —— gpt 也提到"补上同一个地址"
  if (card && !card.host) {
    // 控制面知道它的门牌号（插件上报时带了），办公室的卡得跟上
    const ctl = await fetch(`${CONTROL}/agents`, { signal: AbortSignal.timeout(4000) }).then((r) => r.json())
    const me = (ctl.agents || []).find((a) => a.id === NEW_AGENT)
    if (me && me.host) {
      // ⚠️ 这里**不**手工补——只报告差异。"补卡要不要连门牌号一起补"是设计决定，
      //    得让 gpt 和用户看到现状再定，不在这里偷偷补上把问题盖掉。
      rec('补卡时顺带补门牌号', false,
        `控制面有 ${me.host}，办公室卡上为空 ⇒ 推送到不了（这条要修）`)
    }
  }

  // ── 3. 并发：在途失败，两个回执都不能算成功（第二轮修的延续）──
  {
    const promptsBefore = prompts.length
    const url = `http://${hostPort}/console/wake`
    const evId = `inflight-${tag}`
    const payload = { memberId: NEW_AGENT, eventId: evId, text: '并发在途' }

    // 让插件的 prompt 慢一点并失败 —— 用一个**新起的**插件实例做这件事，
    // 免得把上面那个好插件弄坏。
    const slow = []
    let slowStatus = null
    let slowDispose = null
    let failCount = 0
    apply({
      tools: { register() { return () => {} } },
      get() {
        return {
          async prompt(req) {
            await sleep(250)
            if (failCount > 0) { failCount -= 1; throw new Error('模拟：宿主暂时不可用') }
            slow.push(req.sessionId)
            return { ok: true }
          },
        }
      },
      set(_k, v) { slowStatus = v },
      on() { return () => {} },
      effect(fn) { slowDispose = fn(); return fn },
    }, { agentId: NEW_AGENT, port: 0, autoEnsure: false, autoStartSupervisor: false, consoleUrl: CONTROL })
    for (let i = 0; i < 200 && !(slowStatus && slowStatus.status().listening); i++) await sleep(20)
    const slowHost = slowStatus && slowStatus.status().hostPort
    if (!slowHost) throw new Error('慢插件没起来')

    // 重新绑到慢插件（门牌号变了）
    await post(`${CONTROL}/bindings`, { agentId: NEW_AGENT, purpose: 'office', sessionId: SID, host: slowHost })

    failCount = 1
    const slowUrl = `http://${slowHost}/console/wake`
    const [ra, rb] = await Promise.all([post(slowUrl, payload), post(slowUrl, payload)])
    await sleep(500)

    rec('并发时只调用一次 prompt', slow.length === 0 && failCount === 0,
      `成功 ${slow.length} 次（这次故意让它失败）`)
    // ⚠️ 核心判据：两个回执里**不能有 ok:true**
    const anyOk = (ra.body?.ok === true) || (rb.body?.ok === true)
    rec('在途的那个不假装成功', !anyOk,
      `${JSON.stringify(ra.body)} / ${JSON.stringify(rb.body)}`)

    // 恢复后重发同一事件 → 必须真能补投
    const before = slow.length
    const r3 = await post(slowUrl, payload)
    await sleep(400)
    rec('宿主恢复后同一事件能补投', slow.length > before && r3.body?.ok === true,
      `回执 ${JSON.stringify(r3.body)}；prompt ${before} → ${slow.length}`)

    try { if (typeof slowDispose === 'function') slowDispose() } catch { /* 已释放 */ }
  }

  try { if (typeof dispose === 'function') dispose() } catch { /* 已释放 */ }
} catch (e) {
  rec('执行中断', false, String(e.message || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
