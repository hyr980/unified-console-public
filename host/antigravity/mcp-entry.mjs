import { spawn } from 'node:child_process'
import { join } from 'node:path'
import { resolveServiceBin } from '../../shared/service-bin.mjs'
import { REPO_ROOT, loadConfig, statePaths } from './lib/config.mjs'
import { checkServicesAndEnsure, registerAgent, registerSession, startCallbackServer } from './lib/core.mjs'
import { defaultTurnsState, logDiag, readJson } from './lib/state.mjs'
import { createAgyTranscriptCollector } from './lib/transcript-collector.mjs'
import { reportAntigravityUsage } from './lib/usage-reporter.mjs'

const cfg = loadConfig()
const mcpBin = resolveServiceBin(REPO_ROOT, 'console-mcp')
if (!mcpBin) {
  process.stderr.write('[antigravity-mcp-entry] 找不到 console-mcp：安装版请检查 bin 目录；开发版请先构建后端。\n')
  process.exit(1)
}

// 2026-12-23（fish）：对话记忆升级第二阶段——AGY 会话增量白名单采集（默认关，可配置开启）。
// 只读 transcript_full.jsonl / conversation_summaries.db；失败不影响 MCP 主链路。
let agyTranscriptCollector = null
const transcriptIngestEnabled = process.env.CONSOLE_ANTIGRAVITY_TRANSCRIPT_INGEST === '1'
  || cfg.transcriptIngestEnabled === true
if (transcriptIngestEnabled) {
  try {
    agyTranscriptCollector = createAgyTranscriptCollector({
      agentId: cfg.agentId,
      memoryUrl: cfg.memoryUrl,
      summariesDbPath: process.env.CONSOLE_ANTIGRAVITY_SUMMARIES_DB || '',
      brainRoot: process.env.CONSOLE_ANTIGRAVITY_BRAIN_ROOT || '',
      stateFile: process.env.CONSOLE_ANTIGRAVITY_TRANSCRIPT_STATE || join(cfg.stateDir, 'transcript-collector-state.json'),
      scanMs: Number(process.env.CONSOLE_ANTIGRAVITY_TRANSCRIPT_SCAN_MS) || 30000,
      warn: (m, e) => logDiag(cfg, 'transcript-collector-error', { m, e: String(e || '') }),
    })
    agyTranscriptCollector.start()
  } catch (e) {
    process.stderr.write('[antigravity-mcp-entry] transcript collector 启动失败（不影响 MCP）：' + String(e?.message || e) + '\n')
  }
}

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
  await reportAntigravityUsage(cfg).catch(() => {})
})().catch((e) => {
  logDiag(cfg, 'mcp-boot-error', { error: String(e?.message || e) })
})

const usageTimer = setInterval(() => {
  reportAntigravityUsage(cfg).catch(() => {})
}, 5 * 60 * 1000)
usageTimer.unref?.()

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
  try { clearInterval(usageTimer) } catch { /* ignore */ }
  try { agyTranscriptCollector?.stop() } catch { /* ignore */ }
  try { child.stdin.end() } catch { /* ignore */ }
  try { await cb.close() } catch { /* ignore */ }
  try { child.kill() } catch { /* ignore */ }
  process.exit(code)
}

process.stdin.on('end', () => shutdown(0))
process.stdin.on('close', () => shutdown(0))
child.on('error', (error) => {
  process.stderr.write('[antigravity-mcp-entry] 无法启动 MCP：' + error.message + '\n')
  void shutdown(1)
})
child.on('exit', (code) => shutdown(code ?? 0))
for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => shutdown(0))
}
