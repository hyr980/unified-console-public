// B 站接进统一控制台（2026-11-20）
//
// 压的是「B 站那些路由现在 agent 真能用了」这件事，以及它的三条边界：
//   A. 后端能被认领（/health 自报 service=bili、dataRoot 落在本仓库 data 下）
//   B. ⭐ B 站是**可选能力**：它挂了，`allReady` 不许跟着变 false
//      （原来 allReady 是"所有服务都 ready"，加一个可选服务就等于给自己埋一个假故障）
//   C. MCP 侧：装载 bili 域才多出 2 个工具，不装载一个都不多
//   D. ⭐ 所有操作目录与转发口读**同一张表**（目录里有的，调过去必须认）
//   E. ⭐「每人一份」的身份由工具补：调用方传别人的 agentId 也必须被覆盖
//   F. 坏操作名必须是硬失败（isError），不许静默返回 ok:false —— 宿主会把后者当成功
//
// ⚠️ 本套自己起/收 B 站后端，不依赖托管，也不需要用户登录。
// ⚠️ 需要 B 站后端代码在 `backend/bili/`。没有就整体跳过并**报红**（跳过了不算过）。
//
// ⚠️ 连哪套环境（2026-12-05，hajimi 经 dot 定「默认只连隔离环境」）：
//   · **A/B 两组验的是启动器与源码**（`/health` 自报、`REQUIRED_SERVICES` 里没有 bili），
//     跟"连哪套"无关 —— 它们只是要一个**活着的** B 站后端，起在哪个端口都一样。
//   · **C/D/E/F/G 组走 MCP**，那就要连一套真实的控制面/记忆库/办公室 —— 默认隔离。
//   ⚠️ 原来 B 站后端和 MCP 都写死生产 19394/8787/19391/19395：
//      这套脚本会自己 spawn 一个 B 站后端抢 **19394**，而 19394 正是日用环境那个
//      ⇒ 跑一次测试就可能把真后端顶掉（或者自己起不来）。现在它只占隔离端口。
//   ⚠️ 隔离实例**没有 B 站登录态**：G 组那条"真调一次 status"在两边都要求后端活着即可
//      （status 不需要登录）；要验账号数据的那套是 `test-bili-im.mjs`，那套必须 live。

import { spawn } from 'node:child_process'
import { resolve, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { existsSync } from 'node:fs'
import { resolveTestTarget, assertTestTarget } from '../shared/test-ports.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const BILI_SERVER = join(REPO, 'backend', 'bili', 'server.mjs')
const MCP = join(REPO, 'control', 'mcp.mjs')

const TARGET = resolveTestTarget({ env: process.env, repoRoot: REPO })
assertTestTarget(TARGET)

// B 站后端端口跟着 TARGET 走（隔离 19378 / 日用 19394）—— 不再硬写 19394
const BILI_PORT = TARGET.ports.BILI_PORT

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

if (!existsSync(BILI_SERVER)) {
  rec('前置：backend/bili/server.mjs 存在', false, '没有这个文件 ⇒ 本套什么都没验')
  console.log(`\n===== 0 通过 / 1 失败 / 共 1 =====`)
  process.exit(1)
}

// ── 起 B 站后端（本套自己收）──────────────────────────────
//
// ⚠️ 数据根也跟 TARGET 走（2026-12-05）：原来写死 `join(REPO,'data')`，
//    那是**日用环境的数据根** —— 跑一次测试就会往真的 `data/bili` 里写东西。
//    隔离档落在 `.dev/test/data/bili`，跑完即弃。
const BILI_DATA = join(TARGET.dataRoot, 'bili')
const backend = spawn(process.execPath, [BILI_SERVER], {
  cwd: join(REPO, 'backend', 'bili'),
  stdio: ['ignore', 'ignore', 'ignore'],
  env: {
    ...process.env,
    BILI_PORT: String(BILI_PORT),
    BILI_DATA_DIR: BILI_DATA,
    CONSOLE_DATA_ROOT: TARGET.dataRoot,
  },
})

async function waitHealth() {
  for (let i = 0; i < 40; i++) {
    await sleep(200)
    try {
      const r = await fetch(`http://127.0.0.1:${BILI_PORT}/health`, { signal: AbortSignal.timeout(800) })
      if (r.ok) return await r.json()
    } catch { /* 还没起来 */ }
  }
  return null
}

const health = await waitHealth()

// ── A. 后端能被认领 ──────────────────────────────────────
rec('A-a B 站后端起来了（/health 有应答）', !!health, health ? `pid=${health.pid}` : '20 秒内没起来')
rec('⭐ A-b /health 自报 service=bili（托管靠这条认"是不是我这套"）',
  health?.service === 'bili', `service=${health?.service}`)
// ⚠️ 判据从"落在仓库 data 下"改成"落在**本次目标**的数据根下"（2026-12-05）：
//    原句在隔离档下必然假红（隔离根是 `.dev/test/data`）。
//    而它真正要验的事没变：**后端起在了我们指定的那个数据根**，
//    不是某个老进程残留、也不是回落到包内默认目录。
rec('⭐ A-c /health 报的 dataRoot 就是本次目标的数据根（不会去写别处的库）',
  String(health?.dataRoot || '').toLowerCase() === BILI_DATA.toLowerCase(),
  `dataRoot=${health?.dataRoot} 期望=${BILI_DATA}`)

// ── B. 可选能力不许污染 allReady ─────────────────────────
{
  // 直接读代码判据：REQUIRED_SERVICES 里不许包含 bili
  const { readFileSync } = await import('node:fs')
  const src = readFileSync(join(REPO, 'supervisor', 'index.mjs'), 'utf8')
  const m = src.match(/const REQUIRED_SERVICES\s*=\s*\[([^\]]*)\]/)
  const names = m ? m[1].split(',').map((s) => s.trim().replace(/['"]/g, '')).filter(Boolean) : null
  rec('⭐ B-a 有 REQUIRED_SERVICES 这一格（就绪判据要能点名）', Array.isArray(names), m ? m[0] : '没找到')
  rec('⭐⭐ B-b bili **不在**必需清单里（它挂了不许把 allReady 拉红）',
    Array.isArray(names) && !names.includes('bili'), `必需=${JSON.stringify(names)}`)
  rec('B-c 必需清单里仍是 office 与 memory（另两路不许被顺手删掉）',
    Array.isArray(names) && names.includes('office') && names.includes('memory'), JSON.stringify(names))
  rec('B-d 两处 allReady 都用必需清单、不是"所有服务"',
    // ⚠️ 必须数**实际赋值**，不能只测有没有出现过那个字符串 ——
    //    我在注释里写过 `Object.values(out).every(...)`，只测字符串会永远"命中"。
    (src.match(/allReady:\s*REQUIRED_SERVICES\.every/g) || []).length === 2,
    `实际赋值用必需清单的有 ${(src.match(/allReady:\s*REQUIRED_SERVICES\.every/g) || []).length} 处（应为 2：对外 / 对内各一）`)
}

// ── C/D/E. MCP 侧 ────────────────────────────────────────
if (!health) {
  rec('C/D/E 前置：后端已起（没起则这几组没验）', false, '后端没起来')
} else {
  const mcp = spawn(process.execPath, [MCP], {
    cwd: REPO,
    stdio: ['pipe', 'pipe', 'ignore'],
    env: {
      ...process.env,
      CONSOLE_AGENT_ID: 'fish',
      // ⚠️ 端口与数据根**成对**从 TARGET 取（2026-12-05 改）：
      //    原来写死 19395/8787/19391/19394 + 仓库 data/ ⇒ MCP 直接连日用环境。
      //    BILI_PORT 这里是**本套自己起的那个后端**的端口，所以最后再覆盖一次，
      //    保证 MCP 敲的是这套的 B 站后端（不是托管里的那一路）。
      ...TARGET.spawnEnv,
      BILI_PORT: String(BILI_PORT),
      BILI_DATA_DIR: BILI_DATA,
    },
  })

  let buf = ''
  const waiters = new Map()
  mcp.stdout.on('data', (d) => {
    buf += d.toString()
    const lines = buf.split('\n')
    buf = lines.pop() || ''
    for (const l of lines) {
      if (!l.trim()) continue
      try {
        const m = JSON.parse(l)
        if (m.id && waiters.has(m.id)) { waiters.get(m.id)(m); waiters.delete(m.id) }
      } catch { /* 非 JSON 行 */ }
    }
  })
  let seq = 100
  const rpc = (method, params) => new Promise((res) => {
    const id = ++seq
    waiters.set(id, res)
    mcp.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => { if (waiters.has(id)) { waiters.delete(id); res(null) } }, 15000)
  })
  const callTool = (name, args = {}) => rpc('tools/call', { name, arguments: args })
  const bodyOf = (resp) => {
    try { return JSON.parse(resp.result.content[0].text) } catch { return null }
  }

  try {
    await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 't', version: '0' } })
    mcp.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
    await sleep(400)

    const before = await rpc('tools/list', {})
    const beforeNames = (before?.result?.tools || []).map((t) => t.name)
    // ⚠️ 2026-11-20 改：B 站两个索引口现在是**常驻**（前部一次定死，不走装载）。
    //    上一版判据是"装载后多出 2 个"，那套机制已删 —— 见 test-tools-load.mjs 里 v1/v2/v3 那段。
    const biliTools = beforeNames.filter((n) => n.startsWith('bili_')).sort()
    rec('⭐ C-a B 站只有 2 个工具在工具表里（bili_call / bili_ops）—— 操作不铺成一个个工具',
      JSON.stringify(biliTools) === JSON.stringify(['bili_call', 'bili_ops']), JSON.stringify(biliTools))

    const catBili = bodyOf(await callTool('console_catalog', { group: 'bili' }))
    rec('C-b 目录能指到 bili_ops（op 的清单在它那里，不抄成一个个工具名）',
      Array.isArray(catBili?.seeAlso) && catBili.seeAlso.includes('bili_ops'),
      JSON.stringify(catBili?.seeAlso || catBili?.what || '').slice(0, 80))

    // ── D. 目录与转发口读同一张表 ──
    const ops = bodyOf(await callTool('bili_ops'))
    // ⚠️ 别把操作数写死成 18 —— 每加一个 op 就得改一次测试，
    //    那种"数字对不上"的失败跟设计无关，只会逼人把测试改松。
    //    判据改成：① 有个合理下限（不至于一个都没登记）；② 下面逐个都能被转发口认。
    rec('⭐ D-a bili_ops 列出了操作（至少 15 个）', (ops?.count || 0) >= 15, `count=${ops?.count}`)
    rec('D-b 目录里带着后端在不在（"有目录但后端没起"最容易误判成功能坏了）',
      ops?.backend && typeof ops.backend.ok === 'boolean', JSON.stringify(ops?.backend)?.slice(0, 60))

    // 目录里每一个操作，转发口都必须认（不许出现"目录说有、调过去报没有"）
    const unknown = []
    for (const o of ops?.ops || []) {
      // 只验"认不认这个 op"，不真跑业务（真跑要账号、要网络、会烧限流）
      const r = await callTool('bili_call', { op: o.op, args: {} })
      const txt = JSON.stringify(r)
      if (txt.includes('没有这个操作')) unknown.push(o.op)
    }
    rec('⭐⭐ D-c 目录里每个操作，转发口**全部认得**（同一张表，不会各写一份）',
      unknown.length === 0, unknown.length ? `不认：${unknown.join(',')}` : `${(ops?.ops || []).length} 个全认`)

    // ── E. 每人一份的身份由工具补 ──
    const forged = await callTool('bili_call', { op: 'profile_get', args: { agentId: 'codex' } })
    const forgedBody = bodyOf(forged)
    rec('⭐⭐ E-a 「每人一份」的操作：调用方传别人的 agentId 也**压不过**身份（返回的是我的）',
      forgedBody?.agentId === 'fish', `返回 agentId=${JSON.stringify(forgedBody?.agentId)}（传的是 codex）`)

    // ── F. 坏操作名必须硬失败 ──
    const bad = await callTool('bili_call', { op: '__nope__' })
    rec('⭐ F-a 坏操作名 ⇒ 硬失败（isError），不是返回 ok:false 让宿主当成功',
      Boolean(bad?.result?.isError || bad?.error), `isError=${Boolean(bad?.result?.isError || bad?.error)}`)

    // ── 真查一次（后端在线、有登录态时才有意义；失败不判红，只记录） ──
    const st = bodyOf(await callTool('bili_call', { op: 'status' }))
    rec('G-a 真调一次 status 能通（后端活着）', st?.ok === true, JSON.stringify(st)?.slice(0, 70))
  } catch (e) {
    rec('C/D/E/F 组跑完', false, String(e?.message || e))
  } finally {
    try { mcp.kill() } catch { /* ignore */ }
    await sleep(300)
  }
}

try { backend.kill() } catch { /* ignore */ }
await sleep(400)

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
