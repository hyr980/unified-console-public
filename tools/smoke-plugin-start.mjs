// 验「打开 Agent 就触发启动」的完整链路 —— 关键是**托管没跑时到底谁来拉它**。
//
// ⚠️ 这条链路上有四个环节，缺一不可：
//   ① 插件发现托管不在 → ② 插件的拉起器 detached 起一个托管
//   → ③ 托管拉起两个后端 → ④ 插件拿到 allReady
//   前面写完插件时只验了 ④（用假 ctx），①②③ 从没验过 ——
//   而"打开 Agent 就自动起服务"能不能成立，恰恰全在 ①②③。
//
// ⚠️ 判据必须两边都验：
//   · 托管**没跑**时，插件能把它拉起来（否则这条路根本不通）
//   · 托管**已经在跑**时，插件不会再起第二份（否则开两个 Agent 就有两份）

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { existsSync, rmSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// 用独立端口与数据根，不碰开发实例也不碰生产
const ENV = {
  CONSOLE_DATA_ROOT: join(REPO, '.dev', 'pluginstart'),
  CONSOLE_PORT: '29304',
  OFFICE_PORT: '27696',
  MEM3_PORT: '29200',
  CONSOLE_LOG_STDOUT: '0',
}
const CONTROL = `http://127.0.0.1:${ENV.CONSOLE_PORT}`

// 先把这套环境清干净，确保"托管没跑"是真的
try { rmSync(ENV.CONSOLE_DATA_ROOT, { recursive: true, force: true }) } catch { /* */ }

async function statusOf() {
  try {
    const r = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(1500) })
    return r.ok ? await r.json() : null
  } catch { return null }
}

// ── 前置：确认托管此刻没跑 ──
rec('前置：托管此刻没在跑', (await statusOf()) === null, CONTROL)

// ── 造一个假宿主 ctx，触发插件 apply ──
const prompts = []
const tools = []
let consoleHost = null
const ctx = {
  tools: { register(def) { tools.push(def); return () => {} } },
  on() { return () => {} },
  effect(fn) { const d = fn(); return () => { if (typeof d === 'function') d() } },
  set(k, v) { if (k === 'consoleHost') consoleHost = v },
  get(name) {
    if (name === 'sessionController') {
      return { async prompt(req) { prompts.push(req); return { ok: true } } }
    }
    return undefined
  },
}

// 把端口那套写进 process.env：shared/ensure.mjs 读它
for (const [k, v] of Object.entries(ENV)) process.env[k] = v

const mod = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)
mod.apply(ctx, {
  consoleUrl: CONTROL,
  port: 19397,
  agentId: 'fish',
  nick: '维护 Agent',
  autoEnsure: true,
  autoStartSupervisor: true,
  verbose: false,
})

// 给它时间走完：起端点 → 起托管 → 托管起后端
console.log('   （等插件把托管和两个后端拉起来，最多 45 秒）')
let ready = false
for (let i = 0; i < 90; i += 1) {
  await sleep(500)
  const s = await statusOf()
  if (s && s.allReady) { ready = true; break }
}
const st = await statusOf()
rec('插件把托管拉起来了', !!st, st ? `instanceId=${st.instanceId}` : '45 秒后仍然没有')
rec('两路后端都就绪', st?.allReady === true, st ? `${st.services.office.phase}/${st.services.memory.phase}` : '')

// 读插件自己的状态：它应当知道自己在干嘛
const snap = consoleHost && typeof consoleHost.status === 'function' ? consoleHost.status() : null
rec('插件状态里有实例号', !!(snap && snap.instanceId), snap ? snap.instanceId : '拿不到插件状态')
rec('插件状态里两路 ready', snap?.ensureOk === true, snap ? `ensureOk=${snap.ensureOk} err=${snap.ensureError || '无'}` : '拿不到插件状态')

// ── 第二份：再触发一次，不能起第二个托管 ──
const before = st?.instanceId
{
  const { ensureSupervisor } = await import(pathToFileURL(join(REPO, 'shared', 'ensure.mjs')).href)
  const r = await ensureSupervisor({ timeoutMs: 10000 })
  const after = await statusOf()
  rec('再触发不会起第二份', r.started === false && after?.instanceId === before,
    `started=${r.started} 实例 ${before} → ${after?.instanceId}`)
}

// 清理：停后端 + 收掉托管（别让它留在机器上）
try { await fetch(`${CONTROL}/stop`, { method: 'POST', signal: AbortSignal.timeout(15000) }) } catch { /* */ }
const { execSync } = await import('node:child_process')
try {
  const txt = execSync(
    `powershell -NoProfile -Command "Get-CimInstance Win32_Process -Filter \\"Name='node.exe'\\" | Where-Object { $_.CommandLine -like '*${ENV.CONSOLE_DATA_ROOT.replace(/\\/g, '/')}*' -or $_.CommandLine -like '*pluginstart*' } | ForEach-Object { $_.ProcessId }"`,
    { encoding: 'utf8' }
  )
  for (const p of txt.split(/\s+/).filter(Boolean)) { try { process.kill(Number(p), 'SIGKILL') } catch { /* */ } }
} catch { /* */ }
// 再按端口兜一刀：29304 上如果还有托管
try {
  const c = execSync(`powershell -NoProfile -Command "Get-NetTCPConnection -LocalPort ${ENV.CONSOLE_PORT} -State Listen -ErrorAction SilentlyContinue | ForEach-Object { $_.OwningProcess }"`, { encoding: 'utf8' })
  for (const p of c.split(/\s+/).filter(Boolean)) { try { process.kill(Number(p), 'SIGKILL') } catch { /* */ } }
} catch { /* */ }

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
