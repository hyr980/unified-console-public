import { spawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
import { REPO_ROOT, loadConfig, statePaths } from './lib/config.mjs'
import { checkServicesAndEnsure, registerAgent, registerSession, startCallbackServer } from './lib/core.mjs'
import { defaultTurnsState, logDiag, readJson } from './lib/state.mjs'

const cfg = loadConfig()
const cb = await startCallbackServer(cfg)

// Non-blocking boot: ensure services (respecting explicit stop), register agent + actual callback port,
// and refresh any active session host entries so fallback ports are reflected everywhere.
;(async () => {
  await checkServicesAndEnsure(cfg)
  if (cb.hostPort) {
    await registerAgent(cfg, cb.hostPort)
    const { turnsFile } = statePaths(cfg)
    const turns = readJson(turnsFile, defaultTurnsState())
    for (const [sid, info] of Object.entries(turns.sessions || {})) {
      if (info && info.registeredAt) {
        await registerSession(cfg, { sessionId: sid, hostPort: cb.hostPort }).catch(() => {})
      }
    }
  } else {
    await registerAgent(cfg, '')
  }
})().catch((e) => {
  logDiag(cfg, 'mcp-boot-error', { error: String(e?.message || e) })
})

const childEnv = {
  ...process.env,
  CONSOLE_AGENT_ID: cfg.agentId,
  CONSOLE_PORT: String(cfg.consolePort),
  OFFICE_PORT: String(cfg.officePort),
  MEM3_PORT: String(cfg.memoryPort),
  // ⚠️ 2026-12-05 加（修复方案第 2 块）：这两个原来漏了，而 control/mcp.mjs 里
  //    biliBase/douyinBase 读的就是 PORTS.bili / PORTS.douyin ⇒ 在猫猫这里调
  //    bili_call / douyin_call 恒打默认端口，不是当前这套实例的。
  BILI_PORT: String(cfg.biliPort),
  DOUYIN_PORT: String(cfg.douyinPort),
  CONSOLE_DATA_ROOT: cfg.dataRoot,
  ...(cb.hostPort ? { CONSOLE_HOST_PORT: cb.hostPort } : {}),
}

const mcpExe = process.platform === 'win32' ? 'console-mcp.exe' : 'console-mcp'
const mcpRel = join(REPO_ROOT, 'rust', 'target', 'release', mcpExe)
const mcpBin = existsSync(mcpRel) ? mcpRel : join(REPO_ROOT, 'rust', 'target', 'debug', mcpExe)

const child = spawn(mcpBin, [], {
  cwd: REPO_ROOT,
  env: childEnv,
  stdio: ['pipe', 'pipe', 'inherit'],
  windowsHide: true,
})

process.stdin.pipe(child.stdin)
child.stdout.pipe(process.stdout)

let shuttingDown = false
async function shutdown(code = 0) {
  if (shuttingDown) return
  shuttingDown = true
  try { child.stdin.end() } catch { /* ignore */ }
  try { await cb.close() } catch { /* ignore */ }
  try { child.kill() } catch { /* ignore */ }
  process.exit(code)
}

process.stdin.on('end', () => shutdown(0))
process.stdin.on('close', () => shutdown(0))
child.on('exit', (code) => shutdown(code ?? 0))
for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => shutdown(0))
}
