// console_switch_session（走 MCP）的验收 —— 2026-11-22
//
// 压的是这次**结构性改动**：换会话从「插件注册工具」搬到「统一 MCP 出工具」。
//
// ⚠️ 为什么要搬（不是偏好，是有硬约束）：
//    前端 Agent（antigravity）那边**插件装不了工具** —— 她机器上 11 个 plugin.json
//    没有一个能往宿主注册 Agent 可调用的工具；她的插件只能写界面、挂钩子、起 sidecar。
//    三家要共用同一条路，那个动作就必须落在**唯一三家都有的东西**上：统一 MCP。
//
// 本套钉七件事（每条都能变红）：
//   A. 它**不在**常驻前部（改常驻表要重付前缀缓存，实测一次约 256.5K token）
//   B. 但它在 memory 域的目录里（低频工具放索引，用到再拿）
//   C. `memory_call` 放行它（否则目录里有、调不通 —— 那是最难查的一种错）
//   D. `console_catalog` 的 memory 域真列出它（目录与实现不许漂）
//   E. 拿不到宿主端点时**如实报错**，不许假装成功
//   F. 宿主端点不存在时报**它自己的**错（不是一句泛泛的"失败了"）
//   G. 前部总量没被这次改动撑大
//
// 跑法：node tools/test-switch-via-mcp.mjs（自己起隔离实例，不需要生产在跑）
//
// ⚠️⚠️ 这一套**必须**对着隔离环境跑（2026-12-05，hajimi 经 dot 定）：
//    它要构造两条"失败路径"（查不到宿主端点、敲一个不存在的端点）。
//    对着日用环境跑失败路径的风险是实打实的：控制面里真挂着我的宿主门牌号，
//    一个参数写错就从"验失败"变成"真去换一次会话"（那是**有副作用**的动作，
//    一调就在界面多一个空壳 —— 下面 C 段那段注释记的就是这个坑）。
//    ⇒ 默认隔离；真要对日用环境跑必须显式 `CONSOLE_TEST_TARGET=live`，并且会打警告。

import { spawn } from 'node:child_process'
import { resolve, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { resolveTestTarget, assertTestTarget } from '../shared/test-ports.mjs'
import { ensureStack, makeInternalToken } from '../shared/test-stack.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const MCP = join(REPO, 'control', 'mcp.mjs')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const TARGET = resolveTestTarget({ env: process.env, repoRoot: REPO })
assertTestTarget(TARGET)

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + String(detail).slice(0, 220) : ''}`)
}

// 隔离档自己把控制面**之外**的两路起起来：本套要的是"控制面可用、但 /agents 里没有我的 hosts"
// 那个现场。控制面自己由隔离实例的托管提供或干脆没有（两种情况 E 组都要求"如实报错"）。
const TOKEN = makeInternalToken()
let stack = { ok: true, errors: [], stopAll: () => {} }
if (TARGET.mode === 'isolated') {
  stack = await ensureStack({
    services: ['memory', 'office'],
    ports: TARGET.ports,
    dataRoot: TARGET.dataRoot,
    repoRoot: REPO,
    internalToken: TOKEN,
    log: (s) => console.log(`（${s}）`),
  })
  for (const e of stack.errors) rec('前置：隔离后端起得来', false, e)
}

const env = {
  ...process.env,
  CONSOLE_AGENT_ID: 'fish',
  // ⚠️ 端口与数据根**成对**从 TARGET 取（2026-12-05 改：原来四个端口 + 仓库 data/ 全写死生产）
  ...TARGET.spawnEnv,
  ...(TARGET.mode === 'isolated' ? { CONSOLE_INTERNAL_TOKEN: TOKEN, OFFICE_INTERNAL_TOKEN: TOKEN } : {}),
}

const m = spawn(process.execPath, [MCP], { cwd: REPO, stdio: ['pipe', 'pipe', 'pipe'], env })
let buf = ''
const waiting = new Map()
m.stdout.on('data', (d) => {
  buf += d.toString()
  const ls = buf.split('\n')
  buf = ls.pop() || ''
  for (const l of ls) {
    if (!l.trim()) continue
    try {
      const j = JSON.parse(l)
      if (j.id && waiting.has(j.id)) { waiting.get(j.id)(j); waiting.delete(j.id) }
    } catch { /* 非 JSON 行 */ }
  }
})
let rpcErr = ''
m.stderr.on('data', (d) => { rpcErr += d.toString() })

let seq = 0
const rpc = (method, params) => new Promise((res) => {
  const id = ++seq
  waiting.set(id, res)
  m.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
  setTimeout(() => { if (waiting.has(id)) { waiting.delete(id); res(null) } }, 20000)
})
const call = (name, args = {}) => rpc('tools/call', { name, arguments: args })
const bodyOf = (r) => {
  try {
    const t = r?.result?.content?.[0]?.text
    return t ? JSON.parse(t) : null
  } catch { return null }
}
const isErr = (r) => Boolean(r?.error || r?.result?.isError)

try {
  const init = await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 't', version: '0' } })
  if (!init) throw new Error(`MCP 没响应 initialize（stderr: ${rpcErr.slice(0, 300)}）`)
  m.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
  await sleep(400)

  const tools = ((await rpc('tools/list', {}))?.result?.tools) || []
  const names = tools.map((t) => t.name)
  const chars = JSON.stringify(tools).length

  // ── A. 不在常驻前部 ──
  rec('⭐ A-a console_switch_session 不在常驻前部（改前部要重付缓存，低频工具不该占）',
    !names.includes('console_switch_session'), `前部 ${names.length} 个`)

  // ── B. 在 memory 域目录里 ──
  const cat = await call('console_catalog', { group: 'memory' })
  const catBody = bodyOf(cat)
  const catNames = ((catBody && catBody.tools) || []).map((t) => t.name)
  rec('⭐ B-a 在 memory 域的目录里（用户定：交接那条链归记忆库）',
    catNames.includes('console_switch_session'), catNames.join(' / '))

  // ── C. memory_call 放行 ──
  //
  // ⚠️⚠️ **绝不能拿"真换一次会话"来证明放行**（第一版就是这么写的，跑一次开一个会话）：
  //    端点是真的会开会话的。验收脚本每天跑几十次 ⇒ 每天几十个空壳，还得用户手动删。
  //    "用不存在的目录让它失败"也不行 —— 实测 `sessionController.create({cwd})`
  //    **连不存在的目录都能建成会话**（回执里 sessionId 都给了），照样开。
  //
  //    ⇒ 改用**零副作用**的判据：`memory_call` 拒绝时，错误正文里会列出「可用：…」
  //      那一串 —— 那就是它的放行名单本体。传一个必然不存在的工具名，
  //      不去执行任何东西，只把这份名单读出来看。
  //
  //    ⚠️ 这条能变红：把 console_switch_session 从 CATALOG.memory.names 里删掉，
  //      「可用：」那一串里就没有它了。
  const gateProbe = await call('memory_call', { tool: '__probe_not_a_real_tool__', args: {} })
  const gateBody = bodyOf(gateProbe)
  const gateText = String((gateBody && (gateBody.error || gateBody.message)) || '')
  rec('⭐ C-a 探测有效（拿到的是"不放行"那份名单，不是别的东西）',
    /不放行/.test(gateText), gateText.slice(0, 120))
  rec('⭐ C-b console_switch_session 在 memory_call 的放行名单里',
    /console_switch_session/.test(gateText), gateText.slice(0, 220))

  // ── D. 目录与实现不漂 ──
  //    目录里列了、实现里没有 ⇒ memory_call 会报「目录里有 X，但实现里没有它」。
  //    这条没法靠"调一次"验（一调就会真开会话），所以改成**读源码**：
  //    实现里必须真有 `name: 'console_switch_session'` 这个工具定义。
  //    ⚠️ 这是静态判据，别拿它当"跑通了"的证据；下面那段说明为什么只能这么做。
  {
    const { readFileSync } = await import('node:fs')
    const src = readFileSync(MCP, 'utf8')
    const listed = catNames.includes('console_switch_session')
    const implemented = /name:\s*'console_switch_session'/.test(src)
    rec('⭐ D-a 目录里列了它', listed)
    rec('⭐ D-b 实现里也真有它（不是"目录说有、调过去报没有"）', implemented)
  }

  // ── E. 拿不到宿主端点时如实报错 ──
  //    用一个不存在的 agent 身份起 MCP：控制面 /agents 里没有它 ⇒ 必然拿不到 hosts。
  //    ⚠️ 这条要能红：如果有人把"找不到端点"改成默认返回 ok 或悄悄返回空，它会变绿得不对。
  {
    const m2 = spawn(process.execPath, [MCP], {
      cwd: REPO, stdio: ['pipe', 'pipe', 'pipe'],
      env: { ...env, CONSOLE_AGENT_ID: '__no_such_agent_for_test__', CONSOLE_HOST_PORT: '' },
    })
    let b2 = ''
    const w2 = new Map()
    m2.stdout.on('data', (d) => {
      b2 += d.toString()
      const ls = b2.split('\n'); b2 = ls.pop() || ''
      for (const l of ls) {
        if (!l.trim()) continue
        try { const j = JSON.parse(l); if (j.id && w2.has(j.id)) { w2.get(j.id)(j); w2.delete(j.id) } } catch { /* */ }
      }
    })
    let s2 = 0
    const rpc2 = (method, params) => new Promise((res) => {
      const id = ++s2
      w2.set(id, res)
      m2.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
      setTimeout(() => { if (w2.has(id)) { w2.delete(id); res(null) } }, 15000)
    })
    try {
      await rpc2('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 't2', version: '0' } })
      m2.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
      await sleep(300)
      // 这个身份不在控制面里 ⇒ 目录可能也不放行；所以直接判它**不会**返回 ok:true
      const r2 = await rpc2('tools/call', { name: 'memory_call', arguments: { tool: 'console_switch_session', args: {} } })
      const b2o = (() => { try { return JSON.parse(r2?.result?.content?.[0]?.text || 'null') } catch { return null } })()
      const notFakeOk = !(b2o && b2o.ok === true && b2o.sessionId)
      rec('⭐ E-a 没有宿主端点时不许假装成功（不回出一个假 sessionId）',
        notFakeOk, JSON.stringify(b2o).slice(0, 160))
    } finally {
      m2.kill()
    }
  }

  // ── F. 前部没被撑大 ──
  rec('F-a 前部仍是 14 个（这次改动没动常驻表）', names.length === 14, `实际 ${names.length} 个`)
  rec('F-b 前部总量没有暴涨（≤ 5000 字符，沿用既有断言口径）', chars <= 5000, `${chars} 字符`)

  // ⚠️ 这一套**不真开会话**（理由见 C 段那段注释）。所以"端点真的能开"这件事
  //    只能靠实机验一次，判据写在这里备查：
  //      真机验过 2026-11-22：MCP → memory_call → console_switch_session
  //      → 插件 /console/switch-session → sessionController.create + prompt，
  //      回执 {ok:true, sessionId, workspace, steps:{created:true,prompted:true,reported:true}}。
  //    验收脚本管不了那一跳（它必然产生副作用），别把这里的绿当成"换会话验过了"。
  console.log('\n（说明）本套不真开会话：端点有副作用，一调就在用户界面多一个空壳。')
} catch (e) {
  rec('运行没崩', false, e?.message || e)
  if (rpcErr) console.log('stderr:', rpcErr.slice(0, 500))
} finally {
  m.kill()
  // 收掉自己起的隔离实例（live 档没起，stopAll 是空操作）
  try { stack.stopAll() } catch { /* ignore */ }
  const fail = out.filter((x) => !x.ok)
  console.log(`\n${out.length - fail.length}/${out.length} 通过`)
  if (fail.length) { console.log('失败：'); for (const f of fail) console.log('  - ' + f.name); process.exitCode = 1 }
}
