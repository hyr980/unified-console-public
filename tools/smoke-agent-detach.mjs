// 验收核心要求：关 Agent 不影响服务。
//
// ⚠️ 这条是整个 4.0 的第一条已定要求（架构 §1），但它**最难测**：
//   要模拟"Agent 的宿主进程死掉"，而不是"托管进程死掉"。
//   两者的分界线就是 `detached` —— 托管若挂在 Agent 的进程树里，
//   关 Agent 时整棵树被清，服务跟着没。
//
// 这个脚本干的事：
//   ① 起一个"假 Agent"进程，让它用**和真行为一致的方式**拉起托管（detached）
//   ② 杀掉这个假 Agent
//   ③ 检查托管和两个后端**都还在**，且接口还能应答

import { spawn } from 'node:child_process'
import { openSync, writeFileSync } from 'node:fs'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const DATA = join(REPO, '.dev', 'agentdetach')
const PORT = '29302'
const OFFPORT = '27694'
const MEMPORT = '29198'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// 造一个"假 Agent"：它干的事就是插件 apply 时干的 —— 用 detached 起托管，然后自己等着被杀
const FAKE = join(REPO, '.dev', 'fake-agent.mjs')
writeFileSync(FAKE, [
  "import { spawn } from 'node:child_process'",
  "import { openSync } from 'node:fs'",
  `const fd = openSync('${join(REPO, '.dev', 'fake-agent-sup.log').replace(/\\/g, '/')}', 'a')`,
  `const c = spawn(process.execPath, ['${join(REPO, 'supervisor', 'index.mjs').replace(/\\/g, '/')}'], {`,
  "  env: { ...process.env },",
  "  stdio: ['ignore', fd, fd],",
  "  detached: true,          // ← 这就是关键：Agent 死了不管它",
  "  windowsHide: true,",
  "})",
  "c.unref()",
  "console.log('fake-agent 起了托管 ' + c.pid)",
  "// 假 Agent 就这么挂着，等被杀",
  "setInterval(() => {}, 1000)",
].join('\n'), 'utf8')

const agentEnv = {
  ...process.env,
  CONSOLE_DATA_ROOT: DATA,
  CONSOLE_PORT: PORT,
  OFFICE_PORT: OFFPORT,
  MEM3_PORT: MEMPORT,
  CONSOLE_LOG_STDOUT: '0',
}

// ⚠️ 前置清理：上一轮跑完留下的托管可能还在监听（stopped 状态）。
//    不清的话，本轮的 fake-agent 探到"托管在跑"就不会重新拉服务，
//    于是读到 stopped/stopped —— 那会把**上轮的残留**误报成本轮的失败
//    （2026-11-17 实际撞到：第二次跑这条就红了）。
{
  const { execSync } = await import('node:child_process')
  try {
    const c = execSync(
      `powershell -NoProfile -Command "Get-NetTCPConnection -LocalPort ${PORT} -State Listen -ErrorAction SilentlyContinue | ForEach-Object { $_.OwningProcess }"`,
      { encoding: 'utf8' }
    )
    for (const p of c.split(/\s+/).filter(Boolean)) { try { process.kill(Number(p), 'SIGKILL') } catch { /* */ } }
  } catch { /* 没有残留 */ }
  await sleep(1200)
}

const agent = spawn(process.execPath, [FAKE], { env: agentEnv, stdio: ['ignore', 'pipe', 'pipe'] })
let agentOut = ''
agent.stdout.on('data', (b) => { agentOut += b.toString() })
agent.stderr.on('data', (b) => { agentOut += b.toString() })

// 等托管就绪
let ready = false
for (let i = 0; i < 50; i += 1) {
  await sleep(500)
  try {
    const r = await fetch(`http://127.0.0.1:${PORT}/status`, { signal: AbortSignal.timeout(800) })
    const d = await r.json()
    if (d.allReady) { ready = true; break }
  } catch { /* 还没起 */ }
}
rec('假 Agent 把托管起起来了', ready, ready ? agentOut.trim().slice(0, 60) : agentOut.slice(-200))

const st = await fetch(`http://127.0.0.1:${PORT}/status`).then((r) => r.json())
const supInstance = st.instanceId

console.log(`\n杀掉假 Agent ${agent.pid}（模拟关掉这个 Agent）`)
agent.kill('SIGKILL')
await sleep(4000)

// 托管必须还活着
let stillUp = false
try {
  const r = await fetch(`http://127.0.0.1:${PORT}/status`, { signal: AbortSignal.timeout(2000) })
  const d = await r.json()
  stillUp = d.instanceId === supInstance
  rec('关 Agent 后托管仍在', stillUp, `instanceId=${d.instanceId}`)
  rec('关 Agent 后两路仍 ready', d.allReady === true,
    `${d.services.office.phase}/${d.services.memory.phase}`)
} catch (e) {
  rec('关 Agent 后托管仍在', false, String(e.message || e))
}

// 两个后端必须还能应答
for (const [n, p] of [['办公室', OFFPORT], ['记忆库', MEMPORT]]) {
  let ok = false
  try {
    const r = await fetch(`http://127.0.0.1:${p}/health`, { signal: AbortSignal.timeout(1500) })
    ok = r.ok
  } catch { ok = false }
  rec(`关 Agent 后${n}仍应答`, ok, `端口 ${p}`)
}

// 清理：停掉这个测试实例
if (stillUp) {
  try { await fetch(`http://127.0.0.1:${PORT}/stop`, { method: 'POST', signal: AbortSignal.timeout(15000) }) } catch { /* */ }
}
// 托管本身可能还挂着（stop 只停后端），把它也收掉
const { execSync } = await import('node:child_process')
try {
  const txt = execSync(`powershell -NoProfile -Command "Get-CimInstance Win32_Process -Filter \\"Name='node.exe'\\" | Where-Object { $_.CommandLine -like '*${PORT}*' -or $_.CommandLine -like '*agentdetach*' } | ForEach-Object { $_.ProcessId }"`, { encoding: 'utf8' })
  for (const p of txt.split(/\s+/).filter(Boolean)) { try { process.kill(Number(p), 'SIGKILL') } catch { /* */ } }
} catch { /* */ }

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
