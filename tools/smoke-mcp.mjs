// MCP 冒烟测试：起一个 stdio 客户端，走完整 JSON-RPC 握手 + 各域各调一次。
//
// ⚠️ 为什么单独写这个而不是手工敲：MCP 是**有状态的流**（握手 → initialized 通知 →
//    才能调 tools）。手工敲漏掉 initialized 那一步，很多服务端会静默不响应，
//    看起来像"工具挂了"，其实是协议没走完。
//
// 跑法：node tools/smoke-mcp.mjs [--agent=fish] [--hostproof]
//   默认连开发实例（29395/27887/29391/29394），与 tools/dev.mjs 同一组参数。
//   ⚠️ 开发实例没起时会在开场就报「控制面连不上」并退出，不再让后面四条一起红。

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
// ⚠️ hostproof 那组端口**从正本读**，不在这里再抄一份字面量：
//    这套要跟着 hostproof 一起变，抄一份就等于埋一个"改了这边忘那边"的坑。
import { HOSTPROOF_PORTS } from '../shared/hostproof-ports.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const argAgent = process.argv.find((a) => a.startsWith('--agent='))
const AGENT = argAgent ? argAgent.split('=')[1] : 'fish'
const hostproof = process.argv.includes('--hostproof')
const provision = process.argv.includes('--provision-test-account')
if (provision && !hostproof) throw new Error('Test-account provisioning requires --hostproof')

const CONSOLE_PORT = hostproof ? String(HOSTPROOF_PORTS.CONSOLE_PORT) : '29395'
const env = {
  ...process.env,
  CONSOLE_PORT,
  OFFICE_PORT: hostproof ? String(HOSTPROOF_PORTS.OFFICE_PORT) : '27887',
  MEM3_PORT: hostproof ? String(HOSTPROOF_PORTS.MEM3_PORT) : '29391',
  // ⚠️ 2026-11-20 加：B 站后端也是托管的一路，MCP 要知道它在哪个端口
  //    （`bili_call` / `bili_ops` 会打过去）。生产 19394、hostproof 见正本、开发 29394。
  BILI_PORT: hostproof ? String(HOSTPROOF_PORTS.BILI_PORT) : '29394',
  // ⚠️ 2026-12-05 加：抖音同理，不给就会被 env.mjs 的默认 19396 兜住
  //    （那是**生产**的号，hostproof 会误打生产）。
  DOUYIN_PORT: hostproof ? String(HOSTPROOF_PORTS.DOUYIN_PORT) : '29396',
  CONSOLE_DATA_ROOT: join(REPO, '.dev', ...(hostproof ? ['hostproof'] : []), 'data'),
  CONSOLE_AGENT_ID: AGENT,
  CONSOLE_LOG_STDOUT: '0',
}

// ⭐⭐ 前置探测：这套默认连**开发**实例（29395），开发实例没起时后面会连着红 4 条
//    （console_status / console_whoami / memory_list / office_tools），看着像"服务坏了"，
//    其实只是没人起它。2026-11-20 实测踩过：5/9，四条全是 fetch failed。
//    ⇒ 起服务不是这个脚本的职责（run-all 前面几套会起），但**必须先说清楚缺的是什么**。
try {
  const r = await fetch(`http://127.0.0.1:${CONSOLE_PORT}/status`)
  if (!r.ok) throw new Error(`HTTP ${r.status}`)
} catch (e) {
  console.error(
    `\n❌ 控制面 ${CONSOLE_PORT} 连不上（${e.message}）。\n`
    + '   这套默认连开发实例，先跑：node tools/dev.mjs\n'
    + '   （要测生产实例请改用 test-* 里带端口参数的套，别指望这里连上 19395）\n')
  process.exit(1)
}

const child = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
  env,
  stdio: ['pipe', 'pipe', 'inherit'],
  windowsHide: true,
})

let buf = ''
const pending = new Map()
let nextId = 1

child.stdout.on('data', (b) => {
  buf += b.toString('utf8')
  const lines = buf.split('\n')
  buf = lines.pop() || ''
  for (const line of lines) {
    if (!line.trim()) continue
    let msg
    try { msg = JSON.parse(line) } catch { console.log('  [非 JSON 输出]', line); continue }
    if (msg.id !== undefined && pending.has(msg.id)) {
      const { resolve, reject } = pending.get(msg.id)
      pending.delete(msg.id)
      if (msg.error) reject(new Error(`${msg.error.message} (code ${msg.error.code})`))
      else resolve(msg.result)
    }
  }
})

function rpc(method, params) {
  const id = nextId++
  return new Promise((resolve, reject) => {
    pending.set(id, { resolve, reject })
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => {
      if (pending.has(id)) { pending.delete(id); reject(new Error('超时：' + method)) }
    }, 25000)
  })
}

function notify(method, params) {
  child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method, params }) + '\n')
}

async function callTool(name, args = {}) {
  const r = await rpc('tools/call', { name, arguments: args })
  const text = (r.content && r.content[0] && r.content[0].text) || ''
  let parsed = null
  try { parsed = JSON.parse(text) } catch { parsed = text }
  return { isError: r.isError === true, data: parsed }
}

const results = []
function record(name, ok, detail) {
  results.push({ name, ok, detail })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

try {
  // 1. 握手
  const init = await rpc('initialize', {
    protocolVersion: '2024-11-05',
    capabilities: {},
    clientInfo: { name: 'smoke', version: '0' },
  })
  record('initialize', init && init.serverInfo && init.serverInfo.name === 'console',
    `server=${init && init.serverInfo && init.serverInfo.name}`)
  notify('notifications/initialized')

  // 2. 工具清单
  // ⚠️ 2026-11-20 **再改一次**：上一版是「常驻 7 个 + tools_load 按域装」，
  //    那一版是错的 —— `tools_load` 换的是请求前部的 `tools`，
  //    会让整个前缀缓存失效（实测一次 ~256K token）。已删。
  //    现在：**前部 13 个一次定死**，其余工具没消失、按名字直接调得通，
  //    只是不在前部（省钱），用 `console_catalog` 查有哪些。
  const list = await rpc('tools/list', {})
  const names = (list.tools || []).map((t) => t.name)
  const CORE = [
    'now', 'console_status', 'console_whoami', 'memory_search', 'memory_get', 'memory_write',
    'console_register_session', 'console_bind_session',
    'office_call', 'office_tools', 'bili_call', 'bili_ops', 'console_catalog',
  ]
  const missingCore = CORE.filter((n) => !names.includes(n))
  record('tools/list 常驻齐全（13 个）', missingCore.length === 0,
    `${names.length} 个${missingCore.length ? ` ｜ 缺 ${missingCore.join(',')}` : ''}`)

  // 2b. 前部必须**永远**是这一串：调目录改变不了它（这是"不破缓存"的判据）
  const snapA = JSON.stringify(names)
  await callTool('console_catalog', { group: 'office' })
  const list2 = await rpc('tools/list', {})
  const names2 = (list2.tools || []).map((t) => t.name)
  record('⭐ 调目录后前部一字不差', JSON.stringify(names2) === snapA,
    `${names.length} → ${names2.length}`)
  record('⭐ 没有 tools_load 这个开关', !names.includes('tools_load'), '')
  record('⭐ 目录工具在常驻里', names.includes('console_catalog'), '')

  // 3. 状态
  const st = await callTool('console_status')
  record('console_status', !st.isError && st.data && st.data.services,
    `office=${st.data?.services?.office?.phase} memory=${st.data?.services?.memory?.phase}`)

  if (provision) {
    const account = await callTool('open_account', { nick: `4.0 联调 ${AGENT}` })
    record('open_account', !account.isError && account.data?.ok === true && account.data.agentId === AGENT)
    const members = await callTool('office_members')
    record('office_members', !members.isError && members.data?.ok !== false)
  }

  // 4. whoami（agent 没注册时应当明确报 unknown-agent，而不是假装成功）
  // ⚠️ 这条原来写死 true —— 不管回什么都算通过，等于没测。
  //    判据改成：必须有明确的二选一结果（已注册，或报出 unknown-agent/no-identity），
  //    而不是连"服务没响应"也算通过。
  const who = await callTool('console_whoami')
  const whoOk = !who.isError && who.data
    && (who.data.ok === true ? !!who.data.agent : (who.data.code === 'unknown-agent' || who.data.code === 'no-identity'))
  record('console_whoami', whoOk,
    who.data && who.data.ok ? `已注册 ${who.data.agent.id}` : JSON.stringify(who.data).slice(0, 120))

  // 5. 记忆库类目
  // ⚠️ 2026-11-20：`memory_list` 不在前部（省钱），但**按名字直接调得通**；
  //    它也没消失，用 `console_catalog({group:"memory"})` 能查到。
  const cats = await callTool('memory_list', { categories: true })
  record('memory_list', !cats.isError, Array.isArray(cats.data?.categories) ? `${cats.data.categories.length} 个类目` : JSON.stringify(cats.data).slice(0, 80))

  // 6. 办公室工具清单（office 域已在 2b 装过）
  const ot = await callTool('office_tools')
  record('office_tools', !ot.isError && ot.data && typeof ot.data.count === 'number', `count=${ot.data && ot.data.count}`)
} catch (e) {
  record('执行中断', false, String(e.message || e))
} finally {
  child.stdin.end()
  setTimeout(() => child.kill(), 300)
}

const bad = results.filter((r) => !r.ok)
console.log(`\n${results.length - bad.length}/${results.length} 通过`)
process.exit(bad.length ? 1 : 0)
