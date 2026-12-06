// 真实宿主联调第一单：领卡 → 绑会话 → 派发 → MCP 接单 → 交付 → 唤醒落账。
//
// ⚠️ 这一套跟 `smoke-*` 的区别：前面那些压的是"后端自己的行为对不对"，
//    这一套压的是**三方串起来能不能走完一单** —— 真插件（`host/plugin/lib/index.js`）
//    ＋ 真统一 MCP（`control/mcp.mjs`）＋ 真后端（托管起的办公室与记忆库），
//    只有宿主那一层的 `sessionController.prompt` 是模拟的（本机没有第二个真 Harness）。
//
// ⚠️ 判据落在**磁盘与回执**上，不落在"函数返回了什么"：
//    · 领卡：办公室成员列表里真有这张卡、记忆库真建了库文件；
//    · 派发：任务表里真有这一件，且 `to` 是那个 agent；
//    · 接单/交付：账本里真有 task.ack / task.deliver，任务状态跟着变；
//    · 唤醒：插件那一侧的 `prompt()` **真的收到过**，且 sessionId 是绑定的那个。
//
// 跑法（先起联调实例）：
//   node tools/hostproof.mjs
//   node tools/real-host-e2e.mjs
//
// 端口不写死：从环境变量读，默认就是 tools/hostproof.mjs 那一套。

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { readFileSync, readdirSync, existsSync } from 'node:fs'
// ⚠️ 默认值从正本读，别在这里再抄一份字面量（改一处、这里自动跟上）
import { HOSTPROOF_PORTS } from '../shared/hostproof-ports.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL_PORT = process.env.CONSOLE_PORT || String(HOSTPROOF_PORTS.CONSOLE_PORT)
const OFFICE_PORT = process.env.OFFICE_PORT || String(HOSTPROOF_PORTS.OFFICE_PORT)
const MEM3_PORT = process.env.MEM3_PORT || String(HOSTPROOF_PORTS.MEM3_PORT)
// 门牌号是**插件**的端口（`host/plugin/lib/index.js` 的 DEFAULT），不是 hostproof 的，
// 所以仍读 CONSOLE_HOST_PORT；hostproof 那组里没有这一号。
const PLUGIN_PORT = process.env.CONSOLE_HOST_PORT || '19397'
const CONTROL = `http://127.0.0.1:${CONTROL_PORT}`
const OFFICE = `http://127.0.0.1:${OFFICE_PORT}`
const MEMORY = `http://127.0.0.1:${MEM3_PORT}`

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ── 身份：照插件那条路算（宿主名 → 归一化 id） ──
const { normalizeAgentId } = await import(pathToFileURL(join(REPO, 'shared', 'identity.mjs')).href)
/**
 * 本机的宿主进程名。
 * ⚠️ 每次跑换一个（带时间戳）—— 这是**故意的**：办公室的"忙"是按账本现算的
 *    （名下有未收口的子任务 ⇒ busy），用固定 id 连跑第二次就会撞上
 *    「X 现在忙，不能派发」（第一版实撞：第二次 12/19）。
 *    换 id 让每一轮都是干净的，比"跑完记得收口"可靠 —— 后者漏一次就永远红。
 */
const RUN_TAG = Date.now().toString(36)
const HOST_NAME = process.env.SIM_HOST_NAME || `real-host-${RUN_TAG}.exe`
const AGENT = normalizeAgentId(HOST_NAME)
const SESSION = `sess-real-${RUN_TAG}`

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const H = { 'content-type': 'application/json', 'x-console-internal': TOKEN, 'x-mem3-agent': AGENT }

const post = async (url, body, headers) => {
  const r = await fetch(url, { method: 'POST', headers: { ...H, ...(headers || {}) }, body: JSON.stringify(body), signal: AbortSignal.timeout(25000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}
const officeCall = (memberId, tool, args) => post(`${OFFICE}/api/call`, { memberId, tool, args })

/** 统一 MCP 客户端：真的起一个 stdio 进程，走完握手再调工具 */
function mcpClient() {
  const child = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
    env: {
      ...process.env,
      CONSOLE_PORT: CONTROL_PORT,
      OFFICE_PORT: OFFICE_PORT,
      MEM3_PORT: MEM3_PORT,
      CONSOLE_AGENT_ID: AGENT,
      CONSOLE_HOST_NAME: HOST_NAME,
      CONSOLE_HOST_PORT: `127.0.0.1:${PLUGIN_PORT}`,
      CONSOLE_LOG_STDOUT: '0',
    },
    stdio: ['pipe', 'pipe', 'inherit'],
    windowsHide: true,
  })
  let buf = ''
  const pending = new Map()
  let nextId = 1
  child.stdout.on('data', (b) => {
    buf += b.toString('utf8')
    const lines = buf.split('\n'); buf = lines.pop() || ''
    for (const line of lines) {
      if (!line.trim()) continue
      let m; try { m = JSON.parse(line) } catch { continue }
      if (m.id !== undefined && pending.has(m.id)) {
        const { res, rej } = pending.get(m.id); pending.delete(m.id)
        m.error ? rej(new Error(m.error.message)) : res(m.result)
      }
    }
  })
  const rpc = (method, params) => new Promise((res, rej) => {
    const id = nextId++
    pending.set(id, { res, rej })
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时 ' + method)) } }, 30000)
  })
  return {
    async init() {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'real-host-e2e', version: '0' } })
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
    },
    async call(name, args = {}) {
      const r = await rpc('tools/call', { name, arguments: args })
      const t = (r.content && r.content[0] && r.content[0].text) || ''
      let d; try { d = JSON.parse(t) } catch { d = t }
      return { isError: r.isError === true, data: d }
    },
    close() { child.stdin.end(); setTimeout(() => child.kill(), 300) },
  }
}

// ── 真插件 + 假宿主（唯一假的只有 prompt）──
const prompts = []
let pluginStatus = null
let pluginDispose = null
let preExecute = null
const { apply } = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)

try {
  // ── 0. 前置：联调实例得是好的 ──
  rec('联调实例就绪', st.allReady === true, `instance=${st.instanceId} dataRoot=${st.dataRoot}`)
  rec('没有打到生产端口', !CONTROL.includes('19395') && !OFFICE.includes('8787') && !MEMORY.includes('19391'),
    `控制面 ${CONTROL_PORT} / 办公室 ${OFFICE_PORT} / 记忆库 ${MEM3_PORT}`)

  // ── 0.5 清场：把上一轮没收口的主任务收掉 ──
  //
  // ⚠️ 办公室有条规矩：**一次只跑一包**（`envelope` 第 7 条，新建主任务时若无未收口主任务则拒）。
  //    联调脚本每跑一次就留一包没收口的 ⇒ 第二次直接被拒「已有主任务在跑」。
  //    正确做法是从**上一轮的收口**开始（用户验收 → over），而不是靠"跑完记得手动清"。
  //    ⚠️ 这里只在**联调数据根**上做，绝不碰生产。
  {
    const list = await officeCall('boss', 'list_tasks', {})
    const active = (list.body?.data?.tasks || []).filter((t) => !t.closed)
    for (const t of active) {
      // 把没到终态的子任务标 done（模拟用户验收通过），再报 over
      //
      // ⚠️ 判据是"**不是终态就标**"，不能写"只有 delivered 才标"（2026-11-17 实撞）：
      //    上一轮留下的那件 `state` 是 **null**（ack/deliver 都没落上状态），
      //    按"只有 delivered 才标"就跳过了它 ⇒ over 被拒 ⇒ 新派发又被"一次只跑一包"拒。
      //    清场这条要**幂等且兜底**：认的是"能不能收口"，不是"它现在长什么样"。
      for (const sub of t.subtasks || []) {
        if (sub.state === 'done' || sub.state === 'cancelled') continue
        await officeCall('boss', 'send_message', {
          memberId: 'boss',
          envelope: {
            id: `accept-${sub.id}-${Date.now()}`,
            source: 'boss', specversion: '1.0', type: 'task.status',
            to: [sub.to], time: new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14),
            data: { task: sub.id, state: 'done' },
          },
        })
      }
      const o = await officeCall('boss', 'over', { memberId: 'boss', taskId: t.id })
      if (o.body?.ok === false) {
        console.log(`  （上一轮 ${t.id} 收口没成：${String(o.body?.error || '').slice(0, 100)}）`)
      }
    }
    const after = await officeCall('boss', 'list_tasks', {})
    const still = (after.body?.data?.tasks || []).filter((t) => !t.closed)
    rec('前置：没有未收口主任务（否则"一次只跑一包"会拒新派发）', still.length === 0,
      still.length ? `还剩 ${still.map((t) => t.id).join(',')}` : `清掉 ${active.length} 包`)
  }

  // ── 1. 起真插件（拿到门牌号），只做"报会话"──
  apply({
    tools: { register() { return () => {} } },
    get(name) {
      // 只给 sessionController；别的服务一律返回 undefined（跟真宿主一样的取法）
      if (name !== 'sessionController') return undefined
      return {
        async prompt(req, signal) {
          if (!signal) throw new Error('契约要求位置参数 signal')
          prompts.push({ sessionId: req.sessionId, text: (req.content || []).map((c) => c.text).join('') })
          return { ok: true }
        },
      }
    },
    set(_k, v) { pluginStatus = v },
    on(name, fn) { if (name === 'tools/pre-execute') preExecute = fn; return () => {} },
    effect(fn) { pluginDispose = fn(); return fn },
  }, {
    agentId: AGENT,
    hostName: HOST_NAME,
    port: Number(PLUGIN_PORT),
    autoEnsure: false,          // 联调实例已经起来了，不要再拉一份
    autoStartSupervisor: false,
    consoleUrl: CONTROL,
  })

  for (let i = 0; i < 300 && !(pluginStatus && pluginStatus.status().listening); i++) await sleep(20)
  const pst = pluginStatus && pluginStatus.status()
  rec('插件反向端点起来了（门牌号拿到了）', !!(pst && pst.listening),
    pst ? `hostPort=${pst.hostPort} agentId=${pst.agentId}` : '没起来')

  // ── 2. 领卡：走统一 MCP 的 open_account（这是新 agent 的第一件事）──
  const mcp = mcpClient()
  await mcp.init()
  const open = await mcp.call('open_account', { nick: '联调测试员', model: 'e2e' })
  const od = open.data || {}
  rec('open_account 三步都成', od.ok === true,
    `control=${od.steps?.control?.ok} office=${od.steps?.office?.ok} memory=${od.steps?.memory?.ok}`)
  rec('控制面／记忆库用的是同一个 id',
    od.steps?.control?.agent?.id === AGENT && od.steps?.memory?.agentId === AGENT,
    `control=${od.steps?.control?.agent?.id} memory=${od.steps?.memory?.agentId}（期望 ${AGENT}）`)

  // 磁盘核对：库文件真的建了
  const agentDb = join(st.dataRoot, 'memory', 'agents', `${AGENT}.db`)
  rec('永久层库文件在磁盘上', existsSync(agentDb), agentDb)

  // ── 3. 报会话 + 绑办公入口 ──
  await post(`${CONTROL}/agents`, { id: AGENT, nick: '联调测试员', model: 'e2e', host: `127.0.0.1:${PLUGIN_PORT}`, hostName: HOST_NAME })
  await post(`${CONTROL}/sessions`, { agentId: AGENT, sessionId: SESSION, host: `127.0.0.1:${PLUGIN_PORT}`, hostName: HOST_NAME })
  const bind = await post(`${CONTROL}/bindings`, {
    agentId: AGENT, purpose: 'office', sessionId: SESSION,
    host: `127.0.0.1:${PLUGIN_PORT}`, hostName: HOST_NAME,
  })
  rec('绑定办公入口', bind.body?.ok === true, `session=${SESSION} host=${bind.body?.binding?.host} v=${bind.body?.binding?.version}`)

  // 插件也把"当前会话"记一下（真链路是 tools/pre-execute 触发）
  if (typeof preExecute === 'function') { await preExecute({ agent: { session: SESSION } }); await sleep(300) }

  // ── 3.5 在线：**不显式上线**，让它靠自己被算成在线 ──
  //
  // ⚠️ 这一段是本轮最关键的断言（2026-11-17 用户拍板「把 MCP 连接当在线证据」）：
  //    上面 `open_account` 与 `office_send` 都是**经统一 MCP** 调的（带内部凭条），
  //    那正是"它的 MCP 进程活着且通得到后端"的唯一可观测证据。
  //    ⇒ 此刻 `status.isOnline(AGENT)` 必须已经为真，**一行 presence 都不该调**。
  //
  // ⚠️ 反过来说：如果这里还要靠显式 `presence` 才通，
  //    就说明"MCP 当在线证据"这条没接上 —— 而真实 Harness 里**没有人会去点那个按钮**。
  {
    const online = await officeCall('boss', 'list_members', { byMemberId: 'boss' })
    const ids = (online.body?.data || []).map((m) => m.id)
    rec('没调 presence 也被算成在线（MCP 活动即证据）', ids.includes(AGENT),
      ids.length ? `可派发名单：${ids.join(',')}` : '名单是空的')
    const cards = await officeCall('boss', 'get_members', {})
    const me = ((cards.body?.data?.members) || []).find((m) => m.id === AGENT)
    // ⚠️ 卡上的 `presence` 仍显示 offline —— 这是**故意的**：
    //    在线与否由派发判据（isOnline）说，卡的显示仍由 presence 说，不伪造状态。
    rec('卡上 presence 仍是 offline（活动只作判据，不伪造显示状态）', me?.presence === 'offline',
      me ? `presence=${me.presence}` : '没卡')
  }

  // ── 4. 用户派活（经办公室 /api/message，source=boss）──
  const mainId = `task-${Date.now().toString(36)}`
  const subId = `${mainId}-1`
  const assignEnv = {
    id: `msg-assign-${Date.now()}`,
    source: 'boss',
    specversion: '1.0',
    type: 'task.assign',
    to: [AGENT],
    time: new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14),
    data: {
      task: mainId,
      title: '真实宿主联调第一单',
      note: '请接单后交付一段话',
      subtasks: [{ id: subId, to: AGENT, timeout: 10, note: '交付一段话' }],
    },
  }
  const assigned = await officeCall('boss', 'send_message', { memberId: 'boss', envelope: assignEnv })
  rec('派发被收下', assigned.body?.ok !== false, JSON.stringify(assigned.body?.data || assigned.body).slice(0, 220))

  await sleep(800)
  // 判据落在任务表：这一件真在，且 to 是这个人
  const tasks = await officeCall('boss', 'list_tasks', {})
  const task = (tasks.body?.data?.tasks || []).find((t) => t.id === mainId || (t.subtasks || []).some((s) => s.id === subId))
  rec('任务表里有这一件', !!task,
    task ? `id=${task.id} from=${task.from} 子任务=${(task.subtasks || []).map((s) => s.to).join(',')}` : `count=${tasks.body?.data?.count}`)
  rec('子任务派给了这个 agent', !!(task && (task.subtasks || []).some((s) => s.to === AGENT)))

  // 唤醒：派发应该把这个 agent 叫起来（判据 = prompt 真收到）
  rec('派发唤醒了绑定会话', prompts.some((p) => p.sessionId === SESSION),
    prompts.length ? prompts.map((p) => p.sessionId).join(',') : '一次都没叫')

  // ── 5. 接单（走统一 MCP 的 office_send，source 由后端按身份填）──
  prompts.length = 0
  const ack = await mcp.call('office_send', {
    to: ['boss'], type: 'task.ack',
    // ⚠️ `data.task` 填**子任务 id**，不是主任务 id（2026-11-17 实撞）：
    //    入账那段是 `findSubtask(msg.data.task)` 按**子任务**找，
    //    填主任务 id ⇒ 找不到 ⇒ 状态一格都不记（`state` 永远是 null，
    //    而 `checkOver` 认 `null` 为未完成 ⇒ 这包永远收不了口）。
    //    第一版我填了主任务 id，断言写的是"state !== 'assigned'"⇒ 恰好蒙混过关。
    data: { task: subId, subtask: subId, inreplyto: assignEnv.id },
  })
  rec('MCP 发接单回执', ack.data?.ok !== false, JSON.stringify(ack.data?.data || ack.data).slice(0, 220))

  // ── 6. 交付 ──
  await sleep(300)
  const deliver = await mcp.call('office_send', {
    to: ['boss'], type: 'task.deliver',
    // 同上：`data.task` = 子任务 id
    data: { task: subId, subtask: subId, inreplyto: assignEnv.id, text: '联调交付：这一单从派发走到交付，链路是通的。' },
  })
  rec('MCP 发交付', deliver.data?.ok !== false, JSON.stringify(deliver.data?.data || deliver.data).slice(0, 220))

  await sleep(900)
  const tasks2 = await officeCall('boss', 'list_tasks', {})
  const task2 = (tasks2.body?.data?.tasks || []).find((t) => t.id === mainId || (t.subtasks || []).some((s) => s.id === subId))
  const sub2 = task2 && (task2.subtasks || []).find((s) => s.id === subId)
  // ⚠️ 判据取 `delivered` 或 `done` 两个值，且**必须排除 null**（2026-11-17 实撞）：
  //    ① 用户派的任务，交付那一刻会被 `handleBossDeliver` **自动验收** ⇒ 直接变 `done`，
  //       永远看不到 `delivered`（我第一版写死 `=== 'delivered'`，明明是对的却判红）；
  //    ② 第一版写的是"不等于 assigned" ⇒ `state=null`（压根没落上）照样通过。
  //    两种错法各占一边，所以判据要写成"落到了那两个终态之一"。
  rec('子任务状态落到了 delivered／done', !!sub2 && (sub2.state === 'delivered' || sub2.state === 'done'),
    sub2 ? `state=${JSON.stringify(sub2.state)} rounds=${sub2.rounds}` : '找不到那件子任务')
  rec('用户派的任务交付即自动验收（所以常见 done）', !!sub2 && sub2.state === 'done',
    sub2 ? `state=${JSON.stringify(sub2.state)}` : '')

  // 账本核对：三条消息都在
  const msgs = await officeCall('boss', 'read_messages', { limit: 100 })
  const ledger = msgs.body?.data?.messages || []
  const kinds = ['task.assign', 'task.ack', 'task.deliver']
  const seen = kinds.map((k) => ({ k, n: ledger.filter((m) => m.type === k && JSON.stringify(m).includes(mainId)).length }))
  rec('账本里 assign／ack／deliver 都在', seen.every((x) => x.n >= 1),
    seen.map((x) => `${x.k}=${x.n}`).join(' '))

  // ── 7. 复验"关窗重开"之后还在：重读一遍控制面与办公室 ──
  const agents2 = await fetch(`${CONTROL}/agents`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
  const me2 = (agents2.agents || []).find((a) => a.id === AGENT)
  const bindings2 = await fetch(`${CONTROL}/bindings`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
  const b2 = (bindings2.bindings || []).find((b) => b.agentId === AGENT && b.purpose === 'office')
  const tasks3 = await officeCall('boss', 'list_tasks', {})
  const stillThere = (tasks3.body?.data?.tasks || []).some((t) => t.id === mainId || (t.subtasks || []).some((s) => s.id === subId))
  rec('重读后成员还在', !!me2, me2 ? `nick=${me2.nick}` : '没了')
  rec('重读后绑定还在', !!(b2 && b2.sessionId === SESSION), b2 ? `→ ${b2.sessionId} v=${b2.version}` : '没了')
  rec('重读后任务记录还在', stillThere)

  mcp.close()
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
} finally {
  try { if (typeof pluginDispose === 'function') pluginDispose() } catch { /* 已释放 */ }
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
