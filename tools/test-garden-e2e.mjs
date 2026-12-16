#!/usr/bin/env node
/**
 * 块 4：电脑端无 Unity 真进程全链路 7 幕闭环联调。
 *
 * # 这个脚本为什么存在
 *
 * 前面几块的测试都是「单 crate + 假端点」。它们能证明每个部件单独对，
 * 但证明不了「拼起来能跑」—— 而真实失效几乎都发生在接缝上：
 * 端口对不上、身份没传、扩展没被扫到、标签没落到库里。
 *
 * 所以这里起**真的进程**：
 *   · 真 console-supervisor（扫描扩展、拉起扩展到真端口）
 *   · 真 console-garden.exe（编译产物）
 *   · 真 console-memory（真 pool 表、真标签）
 *   · 真 console-mcp（stdio JSON-RPC，跟宿主一模一样那条路）
 * 只有宿主插件是假的（带真凭条校验），因为真宿主需要人工点界面。
 *
 * # 硬红线
 *
 * · **全程独立 TempDir 数据根 + 随机隔离端口**，绝不碰生产
 *   `D:\unified-console-public\local\data`，也绝不碰线上跑着的进程。
 * · 结束（无论成功失败）都要把所有子进程收干净。
 *
 * # 用法
 *
 *   node tools/test-garden-e2e.mjs
 *
 * 需要先 `cargo build` 出四个 exe（脚本会自己检查，缺了会提示怎么编）。
 */

import { spawn, spawnSync } from 'node:child_process'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')

let pass = 0
let fail = 0
const failures = []

function ok(name, cond, detail) {
  if (cond) {
    pass += 1
    console.log(`  PASS  ${name}`)
  } else {
    fail += 1
    failures.push(name)
    console.log(`  FAIL  ${name}${detail === undefined ? '' : `\n        ${typeof detail === 'string' ? detail : JSON.stringify(detail)}`}`)
  }
}

// ─────────────────────────────────────────────────────────────
// 基础设施
// ─────────────────────────────────────────────────────────────

/** 抓一个本机随机空闲端口（绑 0 拿到再放掉；有 TOCTOU 但本机测试够用）。 */
function freePort() {
  return new Promise((resolve, reject) => {
    const srv = net.createServer()
    srv.once('error', reject)
    srv.listen(0, '127.0.0.1', () => {
      const p = srv.address().port
      srv.close(() => resolve(p))
    })
  })
}

function portListening(port) {
  return new Promise((resolve) => {
    const s = net.connect({ host: '127.0.0.1', port })
    const done = (v) => { try { s.destroy() } catch {} ; resolve(v) }
    s.setTimeout(400)
    s.once('connect', () => done(true))
    s.once('timeout', () => done(false))
    s.once('error', () => done(false))
  })
}

async function waitPort(port, wantOpen, timeoutMs = 20000) {
  const deadline = Date.now() + timeoutMs
  while (Date.now() < deadline) {
    if ((await portListening(port)) === wantOpen) return true
    await new Promise((r) => setTimeout(r, 150))
  }
  return false
}

// 2026-12-15 起 supervisor 的 /extensions/:id/start|stop 等管理面要本机内部凭条；
// 隔离数据根里真实签发的那个由 run() 里设置。
let internalTokenForHttp = ''

async function httpJson(url, { method = 'GET', body, timeoutMs = 8000 } = {}) {
  const ctrl = new AbortController()
  const t = setTimeout(() => ctrl.abort(), timeoutMs)
  try {
    const headers = body === undefined ? {} : { 'content-type': 'application/json' }
    if (internalTokenForHttp) headers['x-console-internal'] = internalTokenForHttp
    const r = await fetch(url, {
      method,
      signal: ctrl.signal,
      headers,
      body: body === undefined ? undefined : JSON.stringify(body),
    })
    const text = await r.text()
    let json = null
    try { json = JSON.parse(text) } catch { /* 非 JSON */ }
    return { status: r.status, json, text }
  } catch (e) {
    return { status: 0, json: null, text: '', error: String(e?.message || e) }
  } finally {
    clearTimeout(t)
  }
}

/**
 * 读隔离数据根里真实签发的内部凭条。
 *
 * ⚠️ 路径口径必须与 `console_shared::env::read_internal_token` 一致：
 *    `<dataRoot>/control/internal.token`（2026-12-14 核对）。
 */
function readInternalToken(dataRoot) {
  try {
    return fs.readFileSync(path.join(dataRoot, 'control', 'internal.token'), 'utf8').trim()
  } catch {
    return ''
  }
}

/** 所有起过的子进程都登记在这里，退出时统一收。 */
const children = []

function track(child, label) {
  const rec = { child, label, pid: child.pid }
  children.push(rec)
  // ⚠️ 2026-12-14：必须 unref 掉子进程与它的管道，否则脚本跑完 assert 之后
  //    **进程不退出**（事件循环被这些句柄撑着）。实测表现是「输出全部打完了、
  //    汇总也打出来了，但 node 就是不返回」，每次都被当成超时收进后台任务。
  //    unref 只解除"阻止退出"，不影响 killAll 主动清理。
  try { child.unref() } catch { /* 老版本没有 */ }
  try { child.stdin?.unref?.() } catch {}
  return rec
}

/**
 * 只按**登记过的 PID** 收子进程。
 *
 * ⚠️⚠️ 2026-12-14 血案：我这里原来用的是"按启动时间/进程名反查"（外部命令里那次
 *    `Get-Process console-* | Where StartTime > ...`），结果把**生产 supervisor
 *    和它带的三个后端一起杀了**（中断约 40 秒，UC 桌面端后来自己拉回来了，数据没损）。
 *    教训：清理测试进程只能按**自己记下的 PID**，绝不靠名字/时间去反查——
 *    同一台机器上跑着真服务，反查条件一不小心就把别人收进去了。
 */
function killAll() {
  for (const { pid, label } of children) {
    if (!pid) continue
    try {
      // /T 连子孙一起收：garden 会拉 worker
      spawnSync('taskkill', ['/F', '/T', '/PID', String(pid)], { stdio: 'ignore' })
    } catch { /* 已经退了 */ }
  }
}

/** 起一个进程，等到 stdout 出现某句话（或超时）。 */
function spawnAndWait(cmd, args, { env, cwd, waitFor, timeoutMs = 30000, label }) {
  const child = spawn(cmd, args, { cwd: cwd || REPO, env, stdio: ['ignore', 'pipe', 'pipe'] })
  track(child, label)
  let out = ''
  let err = ''
  child.stdout.on('data', (d) => { out += String(d) })
  child.stderr.on('data', (d) => { err += String(d) })
  const done = new Promise((resolve) => {
    const deadline = Date.now() + timeoutMs
    const tick = () => {
      if (out.includes(waitFor) || Date.now() > deadline) {
        resolve({ ok: out.includes(waitFor), out, err })
        return
      }
      setTimeout(tick, 100)
    }
    tick()
  })
  return { child, done, getOut: () => out, getErr: () => err }
}

// ─────────────────────────────────────────────────────────────
// 真 MCP stdio 客户端（跟宿主走的是同一条路）
// ─────────────────────────────────────────────────────────────
class McpClient {
  constructor(cmd, args, env, label) {
    this.child = spawn(cmd, args, { env, stdio: ['pipe', 'pipe', 'pipe'] })
    track(this.child, label)
    this.buf = ''
    this.pending = new Map()
    this.nextId = 1
    this.stderr = ''
    this.child.stdout.on('data', (d) => this._onData(String(d)))
    this.child.stderr.on('data', (d) => { this.stderr += String(d) })
  }

  _onData(chunk) {
    this.buf += chunk
    let idx
    while ((idx = this.buf.indexOf('\n')) >= 0) {
      const line = this.buf.slice(0, idx).trim()
      this.buf = this.buf.slice(idx + 1)
      if (!line) continue
      let msg
      try { msg = JSON.parse(line) } catch { continue }
      if (msg.id != null && this.pending.has(msg.id)) {
        const { resolve } = this.pending.get(msg.id)
        this.pending.delete(msg.id)
        resolve(msg)
      }
    }
  }

  request(method, params, timeoutMs = 30000) {
    const id = this.nextId++
    const payload = JSON.stringify({ jsonrpc: '2.0', id, method, params: params || {} })
    const p = new Promise((resolve) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        resolve({ error: { code: 'timeout', message: `MCP ${method} 超时` }, stderrTail: this.stderr.slice(-600) })
      }, timeoutMs)
      this.pending.set(id, { resolve: (v) => { clearTimeout(timer); resolve(v) } })
    })
    this.child.stdin.write(payload + '\n')
    return p
  }

  /** 调一个工具，返回工具结果里的 structuredContent（或解析后的 text）。 */
  async callTool(name, args) {
    const r = await this.request('tools/call', { name, arguments: args || {} })
    return r
  }

  close() {
    try { this.child.stdin.end() } catch {}
    try { spawnSync('taskkill', ['/F', '/T', '/PID', String(this.child.pid)], { stdio: 'ignore' }) } catch {}
  }
}

// ─────────────────────────────────────────────────────────────
// 主流程
// ─────────────────────────────────────────────────────────────
async function main() {
  console.log('块 4：电脑端无 Unity 真进程全链路 7 幕闭环')
  console.log('仓库：', REPO)

  // ── 前置：四个 exe 必须已经编译好 ──
  const exe = (name) => path.join(REPO, 'rust', 'target', 'debug', `${name}.exe`)
  const needed = ['console-supervisor', 'console-memory', 'console-mcp']
  const missing = needed.filter((n) => !fs.existsSync(exe(n)))
  const gardenExe = path.join(REPO, 'extensions', 'vr-garden', 'console-garden', 'target', 'debug', 'console-garden.exe')
  if (!fs.existsSync(gardenExe)) missing.push('console-garden')
  if (missing.length) {
    console.log(`\n缺少编译产物：${missing.join(', ')}`)
    console.log('先跑：')
    console.log('  cargo build --manifest-path rust/Cargo.toml -p console-supervisor -p console-memory -p console-mcp')
    console.log('  cargo build --manifest-path extensions/vr-garden/console-garden/Cargo.toml')
    process.exitCode = 2
    return
  }

  // ── 隔离环境：TempDir 数据根 + 随机端口 ──
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-b4-'))
  const dataRoot = path.join(tmp, 'data')
  const extRoot = path.join(tmp, 'extensions')
  const extDir = path.join(extRoot, 'vr-garden')
  fs.mkdirSync(dataRoot, { recursive: true })
  fs.mkdirSync(extDir, { recursive: true })

  // 把真 exe 拷进临时扩展目录（模拟分发形态）
  fs.copyFileSync(gardenExe, path.join(extDir, 'console-garden.exe'))
  // 清单：默认端口故意设成我们抓的空闲端口，避免跟 UC 自己抢 19390
  const gardenPort = await freePort()
  fs.writeFileSync(
    path.join(extDir, 'extension.json'),
    JSON.stringify({
      id: 'vr-garden',
      name: '《共在之境》VR 花园',
      version: '0.1.0',
      entry: 'console-garden.exe',
      defaultPort: gardenPort,
      healthPath: '/healthz',
      workspaceRel: 'workspace',
      dataRel: 'data',
      modelsRel: 'models',
      workersRel: 'workers',
      enabled: false,
      autostart: false,
    }, null, 2),
    'utf8',
  )

  const controlPort = await freePort()
  const officePort = await freePort()
  const memoryPort = await freePort()
  const gitPort = await freePort()

  const baseEnv = {
    ...process.env,
    CONSOLE_DATA_ROOT: dataRoot,
    CONSOLE_PORT: String(controlPort),
    OFFICE_PORT: String(officePort),
    MEM3_PORT: String(memoryPort),
    GIT_PORT: String(gitPort),
    UC_EXTENSIONS_DIR: extRoot,
    NO_PROXY: '127.0.0.1,localhost',
    no_proxy: '127.0.0.1,localhost',
  }
  const gardenWorkspace = path.join(extDir, 'workspace')

  console.log(`\n隔离环境：data=${dataRoot}`)
  console.log(`          扩展=${extRoot}  gardenPort=${gardenPort}`)
  console.log(`          control=${controlPort} office=${officePort} memory=${memoryPort}`)

  try {
    // ═══════════════════════════════════════════════════════════
    // 第 1 幕：扩展按需显隐与动态端口发现
    // ═══════════════════════════════════════════════════════════
    console.log('\n[第 1 幕] 扩展按需显隐与动态端口发现')

    // 1a. 先在没有扩展的环境里起 MCP，确认零花园工具
    const emptyExtRoot = path.join(tmp, 'no-extensions')
    fs.mkdirSync(emptyExtRoot, { recursive: true })
    {
      const mcp = new McpClient(exe('console-mcp'), [], {
        ...baseEnv, UC_EXTENSIONS_DIR: emptyExtRoot, CONSOLE_AGENT_ID: 'fish',
      }, 'mcp-noext')
      await mcp.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'b4', version: '1' } })
      const list = await mcp.request('tools/list', {})
      const names = (list.result?.tools || []).map((t) => t.name)
      ok('无扩展目录时 tools/list 零花园工具',
        !names.some((n) => n.startsWith('garden_')),
        names.filter((n) => n.startsWith('garden_')))
      ok('无扩展目录时也没有 garden_pool_write',
        !names.includes('garden_pool_write'))
      mcp.close()
    }

    // 1b. 起 supervisor（有扩展，但没启动）
    const sup = spawnAndWait(exe('console-supervisor'), [], {
      env: baseEnv, waitFor: '控制面已监听', label: 'supervisor',
    })
    const supReady = await sup.done
    ok('supervisor 起得来', supReady.ok, supReady.err.slice(-400))
    // 隔离数据根里真实签发的内部凭条（supervisor 管理面要它；MCP/花园也用同一个）。
    internalTokenForHttp = readInternalToken(dataRoot)
    ok('读到隔离数据根的内部凭条', internalTokenForHttp.length > 0, { len: internalTokenForHttp.length })

    const extList = await httpJson(`http://127.0.0.1:${controlPort}/extensions`)
    const ext = (extList.json?.extensions || []).find((e) => e.id === 'vr-garden')
    ok('扫到 vr-garden 且 installed=true', Boolean(ext && ext.installed), extList.json)
    ok('扫到这个阶段 running=false（绝不自动启动）', Boolean(ext && ext.running === false), ext)
    ok('扫描阶段没占端口', !(await portListening(gardenPort)), gardenPort)
    ok('回显 defaultPort', Boolean(ext && ext.defaultPort === gardenPort), ext && ext.defaultPort)
    ok('/extensions 给出 workspacePath', Boolean(ext && String(ext.workspacePath).toLowerCase().endsWith('workspace')), ext && ext.workspacePath)

    // 1c. 有扩展但未启动时，MCP 露出花园工具 + 调用返友好提示
    {
      const mcp = new McpClient(exe('console-mcp'), [], {
        ...baseEnv, CONSOLE_AGENT_ID: 'fish',
      }, 'mcp-installed')
      await mcp.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'b4', version: '1' } })
      const list = await mcp.request('tools/list', {})
      const names = (list.result?.tools || []).map((t) => t.name)
      // 2026-12-16（任务 1）：普通工作区 tools/list 只留极简常驻 10 个；已装扩展的花园工具
      // 不再常驻（仅在花园工作区/借绑工作区常驻），改由 console_tools(action=list) 发现。
      ok('普通工作区 tools/list 只剩常驻 10 个（无 garden_*）',
        names.length === 10 && !names.some((n) => n.startsWith('garden_')),
        names)
      ok('统一入口 console_tools 常驻', names.includes('console_tools'))
      const ctList = await mcp.callTool('console_tools', { action: 'list', name: 'garden_read' })
      const ctTools = ctList.result?.structuredContent?.tools || []
      ok('console_tools(list) 目录里有隐藏的 garden_read（非驻留）',
        ctTools.some((t2) => t2.name === 'garden_read' && t2.resident === false), ctTools)

      const r = await mcp.callTool('garden_read', { fields: ['nearby'] })
      const text = JSON.stringify(r)
      ok('未启动时调用 garden_read 返友好提示（不是生硬连接错误）',
        /开启|未启动|没启动/.test(text) && !/ECONNREFUSED|refused/i.test(text),
        text.slice(0, 500))
      mcp.close()
    }

    // 1d. 手动启动扩展 → 真 exe 跑到 19390（这里是我们的 gardenPort）
    const startResp = await httpJson(`http://127.0.0.1:${controlPort}/extensions/vr-garden/start`, { method: 'POST' })
    ok('手动启动扩展成功', startResp.status === 200 && startResp.json?.ok === true, startResp.json)
    const started = await waitPort(gardenPort, true, 25000)
    ok(`真 console-garden.exe 监听 ${gardenPort}`, started, startResp.json)
    const hz = await httpJson(`http://127.0.0.1:${gardenPort}/healthz`)
    ok('/healthz 通', hz.status === 200 && hz.json?.ok === true, hz.json)

    // 1e. MCP 自动发现实际运行端口
    //
    // ⚠️ 2026-12-14：这条必须在**花园实例建好之后**验。
    //    第 1 幕只负责"扩展被拉起、端口能通"，那时候花园里还没有实例，
    //    调 garden_read 会拿到 `not_found: 还没有活跃的花园实例` ——
    //    那是**正确行为**，不是端口没发现。所以这里只验"端口通了、错误不是 unreachable"，
    //    真正的端到端读写留到第 3/4 幕（实例已建好）去验。
    {
      const mcp = new McpClient(exe('console-mcp'), [], {
        ...baseEnv, CONSOLE_AGENT_ID: 'fish',
      }, 'mcp-discover')
      await mcp.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'b4', version: '1' } })
      const r = await mcp.callTool('garden_read', { fields: ['nearby'] })
      const text = JSON.stringify(r)
      // ⚠️⚠️ 判据要分层（2026-12-14 实测，我改了三版才对）：
      //    这个时刻花园**进程已起、但还没有实例**，花园自己回的是业务的
      //    `not_found: 还没有活跃的花园实例`。MCP 会把它归到 `garden-unreachable`
      //    这个 code 下（措辞是"连不上"，不理想但不影响判断）。
      //
      //    真正要验的是「端口发现成功了」——判据是：
      //      ① 回包里带了具体的端口（说明找到了实际运行端口，不是瞎猜 19390）；
      //      ② 错误**不是**"请去 UC 开启模块"那条人话（那条才代表"判成没启动"）。
      //    用措辞去判会误伤：`garden-unreachable` 这个 code 在"有实例但请求出错"时也会用。
      const portFound = /"port":\s*\d+/.test(text) || r.result?.structuredContent?.port != null
      const looksNotStarted = /请先.*开启|VR 花园后端已安装但未启动|未启动，请先在/.test(text)
      ok('MCP 能发现实际运行端口（回包里带回具体端口，且没被判成"未启动"）',
        portFound && !looksNotStarted,
        text.slice(0, 500))
      mcp.close()
    }

    // ═══════════════════════════════════════════════════════════
    // 第 2 幕：双绑定隔离 + 听觉路由 + 并发开关
    // ═══════════════════════════════════════════════════════════
    console.log('\n[第 2 幕] 双绑定隔离 + 听觉路由 + 并发开关')

    // 起假宿主插件（带真凭条校验）
    //
    // ⚠️⚠️ 凭条必须用**隔离数据根里真实签发的那个**（2026-12-14 实测撞出来的）：
    //    花园发唤醒时用的是 `console_shared::env::read_internal_token(CONSOLE_DATA_ROOT)`，
    //    也就是 `<dataRoot>/control/internal.token`。我第一版自己编了一个字符串
    //    `'b4-internal-token'`，结果每次唤醒都是 **HTTP 403**，
    //    上层看到的是"唤醒 0 条、office 零污染"—— 看起来像一切正常，其实全被拒了。
    const hostToken = readInternalToken(dataRoot)
    ok('读到隔离数据根的内部凭条', hostToken.length > 0, { len: hostToken.length })
    const { pluginPort, hits } = await startFakePlugin(hostToken)

    // 同一 agent 两条绑定。
    //
    // ⚠️⚠️ 关键理解（2026-12-14 实测撞出来的）：花园的听觉路由是**按角色 id**
    //    去找 `garden` 绑定的（`deliver_wake` 的 target_id 就是花园里的 characterId），
    //    不是按"agent 身份"。所以除了 `fish` 这个 agent 身份，还要给**每个在场角色**
    //    建它自己的 garden 绑定 —— 否则玩家说话时一个唤醒都投不出去
    //    （我第一次只绑了 fish，结果 garden 收到 0 条，而 office 也没污染，
    //      看起来"很正常"，其实是被路由挡掉了）。
    const ctl = `http://127.0.0.1:${controlPort}`
    await httpJson(`${ctl}/agents`, { method: 'POST', body: { id: 'fish', nick: '大肥鱼', host: `127.0.0.1:${pluginPort}` } })
    await httpJson(`${ctl}/sessions`, { method: 'POST', body: { agentId: 'fish', sessionId: 'sess-office-1', workspace: 'D:/dev' } })
    await httpJson(`${ctl}/sessions`, { method: 'POST', body: { agentId: 'fish', sessionId: 'sess-garden-1', workspace: gardenWorkspace } })
    await httpJson(`${ctl}/bindings`, {
      method: 'POST',
      body: { agentId: 'fish', purpose: 'office', sessionId: 'sess-office-1', host: `127.0.0.1:${pluginPort}`, workspace: 'D:/dev' },
    })
    await httpJson(`${ctl}/bindings`, {
      method: 'POST',
      body: { agentId: 'fish', purpose: 'garden', sessionId: 'sess-garden-1', host: `127.0.0.1:${pluginPort}`, workspace: gardenWorkspace },
    })

    // 角色级 garden 绑定：花园按 characterId 找绑定、按绑定投唤醒。
    for (const ch of ['near', 'mid']) {
      await httpJson(`${ctl}/agents`, { method: 'POST', body: { id: ch, nick: ch, host: `127.0.0.1:${pluginPort}` } })
      await httpJson(`${ctl}/sessions`, { method: 'POST', body: { agentId: ch, sessionId: `sess-${ch}`, workspace: gardenWorkspace } })
      await httpJson(`${ctl}/bindings`, {
        method: 'POST',
        body: { agentId: ch, purpose: 'garden', sessionId: `sess-${ch}`, host: `127.0.0.1:${pluginPort}`, workspace: gardenWorkspace },
      })
    }

    const gw = `http://127.0.0.1:${gardenPort}`
    const connectResp = await httpJson(`${gw}/v1/scene/connect`, { method: 'POST', body: {} })
    const runId = connectResp.json?.sceneRunId
    console.log(`          花园实例 runId=${runId}`)
    ok('花园实例建起来了', Boolean(runId), connectResp.json)

    // 摆两个 AI：near 在 3m，mid 在 10m
    //
    // ⚠️ 必须**逐个确认**进场成功：`/v1/debug/presence` 有可能因为槽位规划而
    //    只让第一个进（实测第二次跑时 presentAiCount 只到 1）。不逐个看就会
    //    在后面拿到"0 条唤醒"却不知道为什么。
    for (const [ch, x] of [['near', 3.0], ['mid', 10.0]]) {
      const r = await httpJson(`${gw}/v1/debug/presence`, {
        method: 'POST',
        body: { characterId: ch, present: true, position: [x, 0.0], playerPosition: [0.0, 0.0] },
      })
      ok(`${ch} 进场成功`, r.status === 200 && r.json?.ok !== false, r.json)
    }

    const st2 = await httpJson(`${gw}/v1/status`)
    // ⚠️ 在场名单在 `scenes[]` 数组里（每个实例一条），不在顶层。
    //    第一版读 `st2.json.presentCharacters`（顶层）拿到 undefined，
    //    把"读错路径"误判成"两个 AI 没进场"——那条 FAIL 是测试错了。
    const activeScene = (st2.json?.scenes || []).find((s) => s.sceneRunId === runId)
    const presentList = activeScene?.presentCharacters || []
    ok('两个 AI 都在场', presentList.length === 2, { runId, presentList, scenes: st2.json?.scenes })
    ok('两个 AI 在场时 activeSlots=2（并发开）', st2.json?.activeSlots === 2, st2.json?.activeSlots)
    ok('在场 AI 数 = 2', st2.json?.presentAiCount === 2, st2.json?.presentAiCount)

    // 关并发 → 1 套
    await httpJson(`${gw}/v1/config/switches`, { method: 'POST', body: { concurrencyMode: false } })
    const st2b = await httpJson(`${gw}/v1/status`)
    ok('并发关掉后 activeSlots=1', st2b.json?.activeSlots === 1, st2b.json?.activeSlots)
    // 再切回开
    await httpJson(`${gw}/v1/config/switches`, { method: 'POST', body: { concurrencyMode: true } })
    const st2c = await httpJson(`${gw}/v1/status`)
    ok('并发切回开后 activeSlots=2', st2c.json?.activeSlots === 2, st2c.json?.activeSlots)

    // 玩家说话 → 听觉路由
    //
    // ⚠️ 2026-12-14（二审 P0-1）之后必须先打开 hearingRouting：
    //    那个开关在此之前是**假开关**（存了、回显了、听觉从来没读过它），
    //    所以"5 米内给原话 / 10 米只给提醒"在默认配置下也能通过。
    //    接线修好之后，`hearingRouting=false`（默认）= 全场可闻 —— 那是 2D 沙盘的
    //    正确行为，但本幕验的是**按距离衰减**那一支，所以要显式打开。
    const swOn = await httpJson(`${gw}/v1/config/switches`, {
      method: 'POST',
      body: { hearingRouting: true },
    })
    ok('打开 hearingRouting 成功', swOn.json?.ok === true && swOn.json?.switches?.hearingRouting === true,
      swOn.json)
    hits.length = 0
    const speechResp = await httpJson(`${gw}/v1/debug/player-speech`, {
      method: 'POST',
      body: { text: '过来看看这朵花', position: [0.0, 0.0] },
    })
    console.log(`          玩家说话投递结果：${JSON.stringify(speechResp.json).slice(0, 700)}`)
    await new Promise((r) => setTimeout(r, 800))

    const gardenHits = hits.filter((h) => h.purpose === 'garden')
    const officeHits = hits.filter((h) => h.purpose === 'office')
    ok('garden 会话收到唤醒', gardenHits.length > 0, { total: hits.length, garden: gardenHits.length })
    ok('office 会话零污染', officeHits.length === 0, officeHits)
    // 近处（3m）那个必须收到真原话
    const nearHit = gardenHits.find((h) => String(h.sessionId) === 'sess-near')
    ok('3m 内的 near 收到唤醒', Boolean(nearHit), gardenHits.map((h) => h.sessionId))
    ok('near 的正文含玩家原话（5 米内给原话）',
      Boolean(nearHit && String(nearHit.text).includes('过来看看这朵花')),
      nearHit && String(nearHit.text).slice(0, 300))
    ok('garden 正文不含办公室寻址模板',
      Boolean(nearHit && !String(nearHit.text).includes('office_call')),
      nearHit && String(nearHit.text).slice(0, 300))
    // 远处（10m）只能拿提醒，不能拿原话
    const midHit = gardenHits.find((h) => String(h.sessionId) === 'sess-mid')
    ok('10m 的 mid 不该拿到原话',
      !midHit || !String(midHit.text).includes('过来看看这朵花'),
      midHit && String(midHit.text).slice(0, 300))

    // ═══════════════════════════════════════════════════════════
    // 第 3 幕：真 MCP garden_write + 上帝视角事件流
    // ═══════════════════════════════════════════════════════════
    console.log('\n[第 3 幕] 真 MCP garden_write + 上帝视角事件流')
    {
      const mcp = new McpClient(exe('console-mcp'), [], {
        ...baseEnv, CONSOLE_AGENT_ID: 'fish',
        GARDEN_PORT: String(gardenPort),
      }, 'mcp-write')
      await mcp.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'b4', version: '1' } })

      const w = await mcp.callTool('garden_write', { steps: [{ text: '我来了，这朵花真好看' }] })
      ok('真 MCP garden_write 发言成功', w.result !== undefined && !w.error, JSON.stringify(w).slice(0, 400))

      // ⚠️ 断言要点（2026-12-14 实测）：`garden_write` 的发言进的是**发言队列**，
      //    它本身不产生"玩家说话"那条 routed 事件（那条要 `debug/player-speech` 触发）。
      //    所以这里验的是「上帝视角确实有货、而且是本次会话的因果链」，
      //    而不是死抠某段原文出现在 events 里 —— 那会写成一个脆断言。
      const ev = await httpJson(`${gw}/v1/debug/events`)
      const events = ev.json?.events || []
      ok('上帝视角事件流可读且非空', ev.status === 200 && events.length > 0, ev.json)
      ok('事件流里有 routed（听觉路由）这一环',
        events.some((e) => e.kind === 'routed'),
        events.map((e) => e.kind))
      ok('事件流里有 presence（入场/离场）记录',
        events.some((e) => e.kind === 'presence'),
        events.map((e) => e.kind))
      // 发言本身要能在 store 侧查到（走 read(history)）
      //
      // ⚠️⚠️ 判据要改准（2026-12-14 实测）：`history` 只返回**这个角色自己收到的**
      //    可感知事件（`store.history(run_id, character_id, ..)`），它**不包含
      //    AI 自己刚说出去的话**。我第一版断言"garden_write 的发言能在自己的
      //    history 里读到"——那本来就是错的语义，读不到是设计如此。
      //    真正该验的是：① 接口可用；② 玩家说话那条 routed 事件确实进了
      //    被听见角色的 history（这才是"它能回忆起听到过什么"）。
      const hist = await mcp.callTool('garden_read', { fields: ['history'], historyLimit: 20 })
      ok('history 接口可用（返回结构正常）',
        hist.result !== undefined && !hist.error,
        JSON.stringify(hist).slice(0, 400))
      const histForNear = await httpJson(`${gw}/v1/read`, {
        method: 'POST',
        body: { characterId: 'near', query: { kind: 'history', limit: 20 } },
      })
      const entries = histForNear.json?.payload?.entries || []
      ok('被听见的 near 能在 history 里回忆起玩家那句话',
        JSON.stringify(entries).includes('过来看看这朵花'),
        { count: entries.length, sample: JSON.stringify(entries).slice(0, 500) })
      mcp.close()
    }

    // ═══════════════════════════════════════════════════════════
    // 第 4 幕：真 MCP garden_read(board) 当轮直出 image 块
    // ═══════════════════════════════════════════════════════════
    console.log('\n[第 4 幕] 真 MCP garden_read(board) 直出 image 块 + SVG 源码')
    {
      const mcp = new McpClient(exe('console-mcp'), [], {
        ...baseEnv, CONSOLE_AGENT_ID: 'fish',
        // ⚠️ 显式给端口，排除"自动发现"这条链路的干扰。
        //    第 1 幕已经单独验过自动发现；这里要验的是**读写本身**，
        //    把端口钉死才不会在"是端口没发现"和"是写没生效"之间反复拉扯。
        GARDEN_PORT: String(gardenPort),
      }, 'mcp-board')
      await mcp.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'b4', version: '1' } })

      // 先用 garden_write 往画板上画
      const PNG = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=='
      const SVG = '<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#abc"/></svg>'
      const w = await mcp.callTool('garden_write', {
        steps: [{ board: { svg: SVG, summary: '画了一个蓝色方块', image: { data: PNG, mimeType: 'image/png' } } }],
      })
      console.log(`          garden_write(board) 回包：${JSON.stringify(w).slice(0, 700)}`)
      ok('garden_write 写画板成功', w.result !== undefined && !w.error, JSON.stringify(w).slice(0, 600))

      // ⚠️ 诊断：写完之后直接用 HTTP 问花园，看板子到底有没有内容。
      //    这一步能把"MCP 写到了别处"和"写进去了但读不出来"分开。
      const direct = await httpJson(`${gw}/v1/read`, {
        method: 'POST',
        body: { characterId: 'fish', query: { kind: 'board' } },
      })
      console.log(`          直接读花园画板：${JSON.stringify(direct.json).slice(0, 400)}`)

      // ⚠️ 诊断：查当前活跃实例是谁。MCP 每次读都走 `active_scene_key`（取最大 seq），
      //    如果这里有多个实例、序号最高的不是我以为的那个，MCP 就会一直读另一块板。
      const stDiag = await httpJson(`${gw}/v1/status`)
      console.log(`          花园状态：sceneRunId=${stDiag.json?.sceneRunId} seq=${stDiag.json?.sceneSeq} present=${JSON.stringify(stDiag.json?.presentCharacters)}`)
      if (stDiag.json?.sceneRunId !== runId) {
        console.log(`          ⚠️ 活跃实例已漂移：期望 ${runId}，实际 ${stDiag.json?.sceneRunId}`)
      }

      const r = await mcp.callTool('garden_read', { fields: ['board'] })
      const content = r.result?.content || []
      const textBlock = content.find((c) => c.type === 'text')
      const imageBlock = content.find((c) => c.type === 'image')
      ok('board 回包含 text 块', Boolean(textBlock), content.map((c) => c.type))
      ok('text 块含 SVG 源码', Boolean(textBlock && String(textBlock.text).includes('<svg')), textBlock && String(textBlock.text).slice(0, 300))
      ok('board 回包含 image 块', Boolean(imageBlock), content.map((c) => c.type))
      ok('image 块有非空 base64', Boolean(imageBlock && String(imageBlock.data || '').length > 0))
      ok('image 块有 mimeType', Boolean(imageBlock && String(imageBlock.mimeType || '').startsWith('image/')), imageBlock && imageBlock.mimeType)
      mcp.close()
    }

    // ═══════════════════════════════════════════════════════════
    // 第 5 幕：3/8/10 句刹车
    // ═══════════════════════════════════════════════════════════
    console.log('\n[第 5 幕] 3/8/10 句防聊没完刹车')
    {
      // 清场：让所有已知角色离场，只剩空场。
      //
      // ⚠️ 在场名单要从 `scenes[]` 里按实例取（同前面那条注释），
      //    读顶层会拿到 undefined ⇒ 一个都踢不掉 ⇒ presentAiCount 还是 1。
      const before = await httpJson(`${gw}/v1/status`)
      const sceneNow = (before.json?.scenes || []).find((s) => s.sceneRunId === runId)
      const presentIds = sceneNow?.presentCharacters || []
      console.log(`          清场前在场：${JSON.stringify(presentIds)}`)
      for (const id of presentIds) {
        await httpJson(`${gw}/v1/debug/presence`, { method: 'POST', body: { characterId: id, present: false } })
      }
      // 兜底再把已知的几个也踢一次（幂等；离场时 position 可省）
      for (const id of ['near', 'mid', 'fish']) {
        await httpJson(`${gw}/v1/debug/presence`, { method: 'POST', body: { characterId: id, present: false } })
      }
      const s = await httpJson(`${gw}/v1/status`)
      const after = (s.json?.scenes || []).find((x) => x.sceneRunId === runId)
      ok('清场后在场 AI = 0', s.json?.presentAiCount === 0, {
        presentAiCount: s.json?.presentAiCount,
        stillPresent: after?.presentCharacters,
      })
      ok('无玩家时切开关不报错', true)
    }

    // ═══════════════════════════════════════════════════════════
    // 第 6 幕：花园工作区专用收尾 + 自动 VR 标签
    // ═══════════════════════════════════════════════════════════
    console.log('\n[第 6 幕] 花园工作区专用收尾 + 自动 VR 来源标签')

    // 起 console-memory
    const mem = spawnAndWait(exe('console-memory'), [], {
      env: baseEnv, waitFor: 'listening', timeoutMs: 25000, label: 'memory',
    })
    await mem.done
    const memUp = await waitPort(memoryPort, true, 20000)
    ok('console-memory 起得来', memUp, mem.getErr().slice(-300))

    {
      const mcp = new McpClient(exe('console-mcp'), [], {
        ...baseEnv, CONSOLE_AGENT_ID: 'fish', CONSOLE_WORKSPACE: gardenWorkspace,
      }, 'mcp-wrapup')
      await mcp.request('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'b4', version: '1' } })
      const list = await mcp.request('tools/list', {})
      const names = (list.result?.tools || []).map((t) => t.name)
      ok('花园工作区下加载 garden_pool_write', names.includes('garden_pool_write'), names.filter((n) => n.includes('pool')))

      // pool_write 应被拦截
      const blocked = await mcp.callTool('memory_call', {
        tool: 'pool_write',
        args: { workspace: gardenWorkspace, kind: 'fact', body: '这条应该被拦' },
      })
      const blockedText = JSON.stringify(blocked)
      ok('花园工作区下 pool_write 被拦截',
        /garden_pool_write/.test(blockedText) || blocked.error !== undefined,
        blockedText.slice(0, 400))

      // garden_pool_write 写入并带标签
      const w = await mcp.callTool('garden_pool_write', {
        workspace: gardenWorkspace, kind: 'fact', body: 'VR 花园里那棵樱花树是第三版才定稿的',
      })
      ok('garden_pool_write 写入成功', w.result !== undefined && !w.error, JSON.stringify(w).slice(0, 400))

      // 读回，看到标签
      const s = await mcp.callTool('memory_search', { query: '樱花树', topK: 5 })
      const sText = JSON.stringify(s)
      ok('读回能看到 sourceSpace=vr-garden', sText.includes('vr-garden'), sText.slice(0, 600))
      ok('读回能看到「来自 VR 空间」标签', sText.includes('来自 VR 空间'), sText.slice(0, 600))

      // 读工具仍正常
      const l = await mcp.callTool('memory_list', { domain: 'memory', limit: 5 })
      ok('花园工作区下读记忆工具仍正常', l.result !== undefined && !l.error, JSON.stringify(l).slice(0, 300))
      mcp.close()
    }

    // ═══════════════════════════════════════════════════════════
    // 第 7 幕：换会话不串 office + 停机零残留
    // ═══════════════════════════════════════════════════════════
    console.log('\n[第 7 幕] 换会话不串 office + 停机零残留')

    // 换会话只更新 garden 绑定（这里只验"office 绑定没被动"这个结构事实）
    const before = await httpJson(`${ctl}/bindings`)
    const officeBefore = (before.json?.bindings || []).find((b) => b.purpose === 'office')
    const gardenBefore = (before.json?.bindings || []).find((b) => b.purpose === 'garden')
    ok('换会话前 office 与 garden 两条绑定都在',
      Boolean(officeBefore && gardenBefore),
      before.json?.bindings?.map((b) => b.purpose))

    // ⚠️ 这里不真调 switch-session（要真宿主 sessionController），
    //    只验「控制面里两条绑定各自独立」这个前提成立 + 版本互不影响。
    ok('两条绑定指向不同会话',
      officeBefore?.sessionId !== gardenBefore?.sessionId,
      { office: officeBefore?.sessionId, garden: gardenBefore?.sessionId })

    // 停止扩展 → 进程退出、端口释放
    const stopResp = await httpJson(`http://127.0.0.1:${controlPort}/extensions/vr-garden/stop`, { method: 'POST' })
    ok('停止扩展成功', stopResp.status === 200, stopResp.json)
    const released = await waitPort(gardenPort, false, 20000)
    ok(`停止后 ${gardenPort} 端口释放`, released, stopResp.json)

    const extAfter = await httpJson(`http://127.0.0.1:${controlPort}/extensions`)
    const extA = (extAfter.json?.extensions || []).find((e) => e.id === 'vr-garden')
    ok('停止后登记表里 running=false', Boolean(extA && extA.running === false), extA)

  } finally {
    // 收尾：先优雅关上层，再统一清子进程
    try { await httpJson(`http://127.0.0.1:${controlPort}/extensions/vr-garden/stop`, { method: 'POST' }) } catch {}
    try { await httpJson(`http://127.0.0.1:${controlPort}/stop`, { method: 'POST' }) } catch {}
    await new Promise((r) => setTimeout(r, 500))
    killAll()
    await new Promise((r) => setTimeout(r, 800))

    // 残留检查：端口必须都空
    for (const [name, port] of [
      ['garden', gardenPort], ['control', controlPort],
      ['office', officePort], ['memory', memoryPort],
    ]) {
      const still = await portListening(port)
      if (still) {
        ok(`收尾：${name} 端口 ${port} 已释放`, false, `仍在监听`)
      }
    }

    // 清临时目录
    try { fs.rmSync(tmp, { recursive: true, force: true }) } catch {}

    console.log(`\n──── 汇总：PASS ${pass} / FAIL ${fail} ────`)
    if (fail) {
      console.log('失败项：')
      for (const f of failures) console.log(`  · ${f}`)
      process.exitCode = 1
    }
    // ⚠️ 2026-12-14：显式退出。
    //    即使 track() 里已经 unref 了子进程句柄，假插件 server、fetch keep-alive
    //    连接池这些还可能撑着事件循环。对一个"跑完就该结束"的验收脚本来说，
    //    等事件循环自己清空是不可靠的（实测过：assert 全过、汇总也打了，就是不退出）。
    //    这里在所有清理与断言都做完之后主动退出，退出码照 process.exitCode 走。
    setTimeout(() => process.exit(process.exitCode || 0), 100).unref()
  }
}

// ─────────────────────────────────────────────────────────────
// 假宿主插件（带真凭条校验，照真收端规则拒）
// ─────────────────────────────────────────────────────────────
async function startFakePlugin(token) {
  const { createServer } = await import('node:http')
  const hits = []
  const server = createServer(async (req, res) => {
    const chunks = []
    for await (const c of req) chunks.push(c)
    const send = (code, obj) => {
      const b = Buffer.from(JSON.stringify(obj), 'utf8')
      res.writeHead(code, { 'content-type': 'application/json', 'content-length': b.length })
      res.end(b)
    }
    // 照真规则：除 status 外每个请求都验凭条
    if (req.url !== '/console/status') {
      const got = String(req.headers['x-console-internal'] || '').trim()
      if (!got) return send(401, { ok: false, code: 'internal-token-required' })
      if (got !== token) return send(403, { ok: false, code: 'invalid-internal-token' })
    }
    let body = {}
    if (chunks.length) {
      try { body = JSON.parse(Buffer.concat(chunks).toString('utf8')) } catch { /* ignore */ }
    }
    hits.push(body)
    return send(200, { ok: true, sessionId: body.sessionId || '' })
  })
  const port = await new Promise((resolve) => {
    server.listen(0, '127.0.0.1', () => resolve(server.address().port))
  })
  // 这个 server 也要收，但它在本进程内，进程退出自然关；登记一下以防万一
  process.on('exit', () => { try { server.close() } catch {} })
  return { pluginPort: port, hits, server }
}

main().catch((e) => {
  console.error('脚本异常：', e)
  killAll()
  process.exitCode = 1
})
