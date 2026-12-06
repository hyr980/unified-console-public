// 唤醒链路：办公室 → 插件 → 宿主会话。**真插件、真办公室、真控制面**，只把宿主换成假的。
//
// ⚠️ 为什么原来那套没抓到问题（2026-11-17 gpt 验收第 2/3/4 条）：
//    旧 `smoke-office-e2e.mjs` 用一个"什么都回 200"的假端点当插件，
//    还把所有请求（连 `/dsh-office/challenge` 探活）都算进 `wakes` 计数
//    ⇒ 「唤醒成功」这条断言在**插件路径 404、会话叫错、重试被吞**三种情况下都能通过。
//    这不是"测得不细"，是**判据不成立**：它验证的是"有请求到达"，不是"会话被叫醒"。
//
// 这一套换了判据：
//   · 插件是真的（`host/plugin/lib/index.js`），假宿主只提供 `sessionController.prompt`；
//   · 断言看的是 **`prompt()` 收到的 sessionId**，不是 HTTP 次数；
//   · 三条问题各压一次：端点名、寻址（绑定 vs 最后上报）、失败后重试。
//
// 跑法：node tools/smoke-wake.mjs（需要开发实例已在跑：node tools/dev.mjs）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { createServer } from 'node:http'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const OFFICE = 'http://127.0.0.1:27887'
const CONTROL = 'http://127.0.0.1:29395'
const WAKE_PORT = 27890          // 模拟成员门牌号（办公室推到它，它再转发给真插件）

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ── 真插件 + 假宿主 ──
// 宿主只做一件事：把 `prompt()` 收到的 sessionId 记下来。这正是"叫醒了谁"的那个判据。
const prompts = []
let promptShouldFail = 0        // >0 ⇒ 下一次 prompt 抛错（模拟宿主一时不可用）
let pluginStatus = null
let pluginDispose = null
let preExecute = null
const { apply } = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)

apply({
  tools: { register() { return () => {} } },
  get(name) {
    if (name !== 'sessionController') return undefined
    return {
      async prompt(req, signal) {
        if (!signal) throw new Error('契约要求位置参数 signal')
        if (promptShouldFail > 0) { promptShouldFail -= 1; throw new Error('模拟：宿主暂时不可用') }
        prompts.push({ sessionId: req.sessionId, text: (req.content || []).map((c) => c.text).join('') })
        return { ok: true }
      },
    }
  },
  set(_k, v) { pluginStatus = v },
  // 会话上报挂在工具的 pre-execute 上（插件就是这么拿会话 id 的）—— 接住它，后面手工触发
  on(name, fn) { if (name === 'tools/pre-execute') preExecute = fn; return () => {} },
  effect(fn) { pluginDispose = fn(); return fn },
}, { agentId: 'wake-test', port: 0, autoEnsure: false, autoStartSupervisor: false, consoleUrl: CONTROL })

for (let i = 0; i < 200 && !(pluginStatus && pluginStatus.status().listening); i++) await sleep(20)
const status = () => pluginStatus.status()
if (!status().listening) { console.error('插件反向端点没起来'); process.exit(1) }
const pluginHost = status().hostPort           // 插件自己的门牌号

// ── 办公室侧：把成员卡的门牌号指到"转发器"，它原样转给真插件 ──
const forwarded = []
const relay = createServer(async (req, res) => {
  const chunks = []
  for await (const c of req) chunks.push(c)
  const body = Buffer.concat(chunks).toString('utf8')
  const r = await fetch(`http://${pluginHost}${req.url}`, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body,
  })
  const text = await r.text()
  forwarded.push({ path: req.url, status: r.status, body: text })
  res.writeHead(r.status, { 'content-type': 'application/json' })
  res.end(text)
})
await new Promise((r) => relay.listen(WAKE_PORT, '127.0.0.1', r))

const conns = []
async function openAlive(memberId, card) {
  const ac = new AbortController()
  const headers = { accept: 'text/event-stream' }
  if (card) headers['x-office-card'] = Buffer.from(JSON.stringify(card), 'utf8').toString('base64')
  const res = await fetch(`${OFFICE}/api/alive?memberId=${encodeURIComponent(memberId)}`, { headers, signal: ac.signal })
  const draining = (async () => {
    try {
      const reader = res.body?.getReader()
      if (!reader) return
      for (;;) { const { done } = await reader.read(); if (done) break }
    } catch { /* abort */ }
  })()
  return { res, ac, draining }
}

const AGENT = 'wake-test'
const BOUND = 'sess-bound-office'
const OTHER = 'sess-last-used-other'

try {
  // ── 0. 已有卡就带上手续（不然会被判 none 拒掉）──
  const before = await fetch(`${OFFICE}/api/call`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ memberId: 'boss', tool: 'get_members', args: {} }),
  }).then((r) => r.json())
  const m0 = ((before.data && before.data.members) || []).find((x) => x.id === AGENT)
  const card0 = m0 ? { id: m0.id, joined: String(m0.joined || ''), name: String(m0.name || ''), icon: String(m0.icon || '') } : null

  // ── 1. 挂连接 → 报到 ──
  conns.push(await openAlive(AGENT, card0))
  await sleep(400)
  const reg = await fetch(`${OFFICE}/api/call`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      memberId: AGENT, tool: 'register',
      args: { memberId: AGENT, sessionId: OTHER, name: AGENT, nick: '唤醒测试', model: 'x', host: `127.0.0.1:${WAKE_PORT}` },
    }),
  }).then((r) => r.json())
  rec('报到成功', reg.ok !== false, JSON.stringify(reg).slice(0, 120))

  // 报到完重新挂一次（带手续）
  const after = await fetch(`${OFFICE}/api/call`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ memberId: 'boss', tool: 'get_members', args: {} }),
  }).then((r) => r.json())
  const m1 = ((after.data && after.data.members) || []).find((x) => x.id === AGENT)
  const card1 = { id: m1.id, joined: String(m1.joined || ''), name: String(m1.name || ''), icon: String(m1.icon || '') }
  for (const c of conns) { try { c.ac.abort() } catch { /* 已断 */ } }
  conns.length = 0
  await sleep(300)
  conns.push(await openAlive(AGENT, card1))
  await sleep(600)

  // ── 2. 控制面上登记两个会话 + 把 office 绑定指到 BOUND ──
  //    ⚠️ 这一步是第 3 条问题的核心：插件"最后上报的会话"是 OTHER，
  //    而办公绑定是 BOUND。正确行为是**叫 BOUND**。
  for (const sid of [BOUND, OTHER]) {
    await fetch(`${CONTROL}/sessions`, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ agentId: AGENT, sessionId: sid, host: pluginHost }),
    })
  }
  await fetch(`${CONTROL}/agents`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ id: AGENT, nick: '唤醒测试', model: 'x', host: pluginHost }),
  })
  // ⚠️ 绑定里的 host 要写**转发器**的地址，不是插件的真地址（2026-11-17 改）：
  //    这一套测的是"叫哪个**会话**"，不是"往哪个**地址**推"（那是 `smoke-rehost` 的事）。
  //    原来绑定写 pluginHost、卡里写转发器，两处不一致 —— 旧代码固定先看卡，所以转发器能收到；
  //    改成按时间比新旧之后，绑定更新时间更晚 ⇒ 直接推插件，转发器零命中，这一套就红了。
  //    ⚠️ 那不是代码坏了，是**这一套的前提塌了**：它依赖"地址总能到转发器"这个与主题无关的巧合。
  //    既然转发器在这里扮演的就是"插件门牌号"，绑定也该写它 —— 两处一致，主题才干净。
  const relayHost = `127.0.0.1:${WAKE_PORT}`
  const bind = await fetch(`${CONTROL}/bindings`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ agentId: AGENT, purpose: 'office', sessionId: BOUND, host: relayHost }),
  })
  rec('控制面绑定成功', bind.ok, `office → ${BOUND}（门牌 ${relayHost}）`)

  // 让插件"最后上报"变成 OTHER（模拟用户刚在另一个会话里干过活）
  //   ⚠️ 这一步**必须真的走到插件自己的上报路径**（`tools/pre-execute`），不能只往控制面登记：
  //      第 3 条问题的原形就是"插件认的会话"与"办公绑定"不一致。
  //      只登记不触发的话，插件记的还是空字符串 —— 那种情形旧代码也会"碰巧"叫对，
  //      测试就失去了区分力（这正是旧 e2e 的毛病）。
  if (typeof preExecute === 'function') {
    await preExecute({ agent: { session: OTHER } })
    await sleep(600)
  }
  const stNow = status()
  rec('插件已把"最后上报"记成另一个会话', stNow.sessionId === OTHER,
    `插件记的是 ${stNow.sessionId || '(空)'}（应为 ${OTHER}），绑定的却是 ${BOUND}`)

  // ── 3. 走真办公室发一条消息（source=system 不行，必须是真成员）──
  //    这里直接用办公室的 `send_message` 工具，source 用 boss（界面身份不需要挂连接）
  const stamp = Date.now()
  const sent = await fetch(`${OFFICE}/api/message`, {
    method: 'POST', headers: { 'content-type': 'application/json' },
    body: JSON.stringify({
      memberId: 'boss',
      envelope: {
        id: `wake-smoke-${stamp}`, source: 'boss', specversion: '1.0', type: 'chat.message',
        to: [AGENT], time: new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14),
        data: { text: `唤醒验收 ${stamp}` },
      },
    }),
  }).then((r) => r.json())
  rec('办公室落账', sent.ok !== false, JSON.stringify(sent).slice(0, 200))

  await sleep(800)

  // ── 4. 三条判据 ──
  const hit = prompts.filter((p) => p.sessionId === BOUND)
  const hitOther = prompts.filter((p) => p.sessionId === OTHER)

  // ① 端点名对上了：转发器收到的是 /dsh-office/wake 且插件回了 ok:true
  const wakeCalls = forwarded.filter((f) => f.path === '/dsh-office/wake')
  rec('插件认得办公室的端点名 /dsh-office/wake',
    wakeCalls.length >= 1 && wakeCalls.every((f) => f.status === 200),
    wakeCalls.length ? wakeCalls.map((f) => `${f.path}→${f.status}`).join(',') : '一次都没推到 /dsh-office/wake')
  rec('插件回话说叫醒了（不是 404、也不是 {ok:false}）',
    wakeCalls.length >= 1 && wakeCalls.every((f) => { try { return JSON.parse(f.body).ok === true } catch { return false } }),
    wakeCalls.map((f) => f.body.slice(0, 120)).join(' | '))

  // ② 寻址正确：叫的是绑定会话，不是"最后上报的那个"
  rec('叫醒的是**绑定**会话', hit.length >= 1, `prompt∈BOUND ${hit.length} 次；prompt∈OTHER ${hitOther.length} 次`)
  rec('没有叫错到"最后上报的会话"', hitOther.length === 0,
    hitOther.length ? `错叫了 ${hitOther.length} 次 ${OTHER}` : '')

  // ②-b 叫醒话术必须自带来源标识（2026-11-19 用户报的）
  //
  //   办公室推 wake 时只带 reason/msgId/seq/eventId，**不带 text**
  //   （见 bridge.js 的 pushToPlugin 调用）⇒ 插件走兜底话术。
  //   原来那句就是光秃秃的「有事情需要你看一眼」，跟用户自己说的话一起进上下文，
  //   用户连着几次以为自己发了消息，实际是办公室叫的。
  //
  //   ⚠️ 判据要能区分正反：把前缀删掉这条必须红。
  //      「非空」不算判据 —— 原来那句本来就非空。
  const firstHit = hit[0] || {}
  rec('②-b 兜底叫醒话术带「不是用户发的」标识',
    /不是用户发的/.test(String(firstHit.text || '')),
    String(firstHit.text || '').slice(0, 60))

  // ②-c 更强的判据：**办公室自己带的正文**优先于插件的兜底
  //
  //   ⚠️ 这条比 ②-b 更靠前：只要办公室带了 text，插件就不会落到兜底，
  //      而办公室在后端进程里 —— 改完 `/retry` 就生效，不用重启 DSH。
  //      ②-b 保的是"插件单独被调时也不裸"（别的调用方不带 text 的场合）。
  //
  //   判据两点，缺一个都不算：
  //     · 带来源标识（分得清谁发的）
  //     · 带 msgId（收到就能直接定位，不用再翻一遍账本）
  rec('②-c 办公室推的是自带正文（不是插件兜底那句）',
    /msgId=/.test(String(firstHit.text || '')) && /不是用户发的/.test(String(firstHit.text || '')),
    String(firstHit.text || '').slice(0, 90))

  // ②-d seq 必须是真的数字，不是 `seq=-`
  //
  //   ⚠️ 这条单独拎出来，因为它第一次跑就是错的：
  //      `seq` 是 `envelope.receive()` 入账时才追加的（返回值 `r.seq`），
  //      而 `deliver(msg)` 拿到的是**调用方传进来的那个对象**，里面没有 seq。
  //      ⇒ 实测 16:14:11 那条推送正文写着 `seq=-`，而账本里那条明明是 seq=79。
  //   判据要看"是不是数字"，看"有没有 seq=" 是判不出来的（`seq=-` 也匹配）。
  rec('②-d 话术里的 seq 是真数字（不是 seq=-）',
    /seq=\d+/.test(String(firstHit.text || '')),
    (String(firstHit.text || '').match(/seq=[^\s]*/) || ['(无)'])[0])

  // ③ 回执如实：办公室的收据里 delivered 应该真有它
  const sentData = sent.data || {}
  rec('办公室回执里 delivered 落了这一条',
    Array.isArray(sentData.delivered) && sentData.delivered.length >= 1,
    JSON.stringify(sentData).slice(0, 240))

  // ── 5. 失败后重试必须能再叫一次（第 4 条）──
  promptShouldFail = 1
  const beforeRetry = prompts.length
  const eventId = `evt-retry-${Date.now()}`
  const payload = { memberId: AGENT, eventId, text: '重试验收', sessionId: BOUND }
  const pluginUrl = `http://${pluginHost}/console/wake`

  const r1 = await fetch(pluginUrl, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload),
  }).then((r) => r.json())
  const r2 = await fetch(pluginUrl, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload),
  }).then((r) => r.json())

  rec('第一次失败如实回 ok:false', r1.ok === false, JSON.stringify(r1).slice(0, 140))
  rec('同一事件重试真的再叫了一次（不是 duplicate）',
    r2.ok === true && r2.duplicate !== true && prompts.length === beforeRetry + 1,
    `第二次 ${JSON.stringify(r2).slice(0, 140)}；prompt ${beforeRetry} → ${prompts.length}`)

  // ── 6. 成功之后的重复投递要被去重（不能变成每重试一次就叫一次）──
  const beforeDup = prompts.length
  const r3 = await fetch(pluginUrl, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: JSON.stringify(payload),
  }).then((r) => r.json())
  rec('叫醒成功后的重复投递被去重',
    r3.duplicate === true && prompts.length === beforeDup,
    `第三次 ${JSON.stringify(r3).slice(0, 120)}；prompt ${beforeDup} → ${prompts.length}`)
} catch (e) {
  rec('执行中断', false, String(e.message || e))
} finally {
  for (const c of conns) { try { c.ac.abort() } catch { /* 已断 */ } }
  await new Promise((r) => relay.close(r))
  try { if (typeof pluginDispose === 'function') pluginDispose() } catch { /* 已释放 */ }
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
