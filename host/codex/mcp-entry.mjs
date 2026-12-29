/**
 * Codex 的统一 MCP 入口（外层启动器）。
 *
 * ⚠️⚠️ 为什么需要它（2026-11-20 实撞）：
 *    Codex 的 `config.toml` 原来直接拉 `control/mcp.mjs`：
 *        args = ['<仓库>/control/mcp.mjs']
 *    于是**没有任何东西替它报到** —— 另两家都有这一层：
 *        · DSH：`host/plugin/lib/index.js` 启动时 POST /agents（带 model）
 *        · Antigravity：`host/antigravity/mcp-entry.mjs` 启动时 registerAgent
 *        · Codex：**没有** ⇒ 控制面里那张卡 `model` 一直是空串，
 *          而且 `lastSeenAt` 只在 `open_account` 被手动调过才会动。
 *    症状：`console_list_agents` 里 codex 的 model 是 `""`，看着像"它没有模型"。
 *
 * MCP 启动时异步接入本机回调（127.0.0.1:19393），通过官方 `codex queue` CLI 唤醒桌面端会话，随 MCP 退出。
 * 不再依赖 `app-server-proxy` 代理，不启动旧守护的空闲收尾扫描，注册失败不阻断工具调用。
 *
 * 怎么报到的判据：控制面 `/agents` 的 POST 是幂等的（`upsertAgent`），
 *    每次宿主拉起 MCP 都刷一次 —— 模型换了、改名了，下次开机自然就对了。
 */
import { spawn } from 'node:child_process'
import { statSync } from 'node:fs'
import { resolveServiceBin } from '../../shared/service-bin.mjs'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { loadConfig } from './lib/codex-config.mjs'
import { queueDbPath } from './lib/codex-queue.mjs'
import { collectCodexWorkspaces } from './lib/workspaces.mjs'

import { attachDesktopWake } from './lib/desktop-wake.mjs'
import { createCodexTranscriptCollector } from './lib/transcript-collector.mjs'
import { reportCodexUsage } from './lib/usage-reporter.mjs'

const HERE = dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = resolve(HERE, '..', '..')

const cfg = loadConfig()

// 2026-12-23（fish）：对话记忆升级第二阶段——Codex 会话增量白名单采集（默认关，可配置开启）。
// 只读 state_5.sqlite + rollout jsonl；失败不影响 MCP 主链路。
let codexTranscriptCollector = null
if (process.env.CONSOLE_CODEX_TRANSCRIPT_INGEST === '1' || cfg.transcriptIngestEnabled === true) {
  try {
    codexTranscriptCollector = createCodexTranscriptCollector({
      agentId: cfg.agentId,
      memoryUrl: cfg.memoryUrl || `http://${cfg.consoleHost}:${cfg.memoryPort}`,
      codexHome: cfg.codexHome,
      stateFile: process.env.CONSOLE_CODEX_TRANSCRIPT_STATE || resolve(cfg.stateDir, 'transcript-collector-state.json'),
      scanMs: Number(process.env.CONSOLE_CODEX_TRANSCRIPT_SCAN_MS) || 30000,
      warn: (m, e) => process.stderr.write(`[codex-mcp-entry] transcript collector: ${m} ${String(e || '')}\n`),
    })
    codexTranscriptCollector.start()
  } catch (e) {
    process.stderr.write('[codex-mcp-entry] transcript collector 启动失败（不影响 MCP）：' + String(e?.message || e) + '\n')
  }
}

/**
 * 报到：把「我是谁、用什么模型、门牌号」告诉控制面。
 *
 * ⚠️ 失败**不许拦住 MCP 启动**：控制面可能还没起来（两边并行启动），
 *    那种时候工具照样要能用 —— 报到只是元数据，不是干活的凭据。
 * 监听成功后由 desktop-wake 单独登记 host。
 * ⚠️ 不报 `hostName`：那是"证明我在这个宿主里"的凭据，取自宿主进程名；
 *    本进程是独立 node，不知道宿主叫什么，自填等于自己给自己作证（`mcp.mjs` 头注释同理）。
 */
async function reportIdentity() {
  if (!cfg.agentId) return
  try {
    const queue = queueDbPath(cfg)
    const wakeQueueDb = queue && statSync(queue, { throwIfNoEntry: false })?.isFile() ? queue : ''
    const r = await fetch(`${cfg.consoleUrl}/agents`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({
        id: cfg.agentId,
        nick: cfg.nick,
        model: cfg.model,
        wakeQueueDb,
      }),
      signal: AbortSignal.timeout(3000),
    })
    if (r.ok) {
      await reportWorkspaces()
      return
    }
    process.stderr.write(`[codex-mcp-entry] 报到被拒 HTTP ${r.status}\n`)
    if (r.status < 500 && r.status !== 429) return
  } catch (e) {
    process.stderr.write(`[codex-mcp-entry] 报到没成：${String(e?.message || e)}\n`)
  }
  setTimeout(reportIdentity, 5000).unref()
}

async function reportWorkspaces() {
  try {
    const workspaces = collectCodexWorkspaces(cfg.codexHome)
    await fetch(`${cfg.consoleUrl}/agents/${encodeURIComponent(cfg.agentId)}/workspaces`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ workspaces, updatedAt: Date.now() }),
      signal: AbortSignal.timeout(3500),
    })
  } catch { /* 上报失败不影响 MCP */ }
}

const childEnv = {
  ...process.env,
  CONSOLE_AGENT_ID: cfg.agentId,
  CONSOLE_PORT: String(cfg.consolePort),
  OFFICE_PORT: String(cfg.officePort),
  MEM3_PORT: String(cfg.memoryPort),
  MEDIA_PORT: String(cfg.mediaPort),
  CONSOLE_DATA_ROOT: cfg.dataRoot,
}

const mcpBin = resolveServiceBin(REPO_ROOT, 'console-mcp')
if (!mcpBin) {
  process.stderr.write('[codex-mcp-entry] 找不到 console-mcp：安装版请检查 bin 目录；开发版请先构建后端。\n')
  process.exit(1)
}

const child = spawn(mcpBin, [], {
  cwd: REPO_ROOT,
  env: childEnv,
  stdio: ['pipe', 'pipe', 'inherit'],
  windowsHide: true,
})

process.stdin.pipe(child.stdin)
child.stdout.pipe(process.stdout)

// 2026-12-29：旧 wake-daemon.mjs 不再随 Codex 启动；用量上报改由这里持有（spawn 后一次 + 每 5 分钟），
// 否则 Codex 用量会停在最后一次守护运行那天。扫描是离线只读原生日志，失败静默。
const usageTimer = setInterval(() => {
  reportCodexUsage(cfg).catch(() => {})
}, 5 * 60 * 1000)
usageTimer.unref?.()

let detachWake
let shuttingDown = false
function shutdown(code = 0) {
  if (shuttingDown) return
  shuttingDown = true
  try { clearInterval(usageTimer) } catch { /* ignore */ }
  try { codexTranscriptCollector?.stop() } catch { /* ignore */ }
  void detachWake?.()
  try { child.stdin.end() } catch { /* ignore */ }
  try { child.kill() } catch { /* ignore */ }
  process.exit(code)
}

process.stdin.on('end', () => shutdown(0))
process.stdin.on('close', () => shutdown(0))
child.on('error', (error) => {
  process.stderr.write(`[codex-mcp-entry] 无法启动 ${mcpBin}：${error.message}\n`)
  shutdown(1)
})
child.stdin.on('error', (error) => {
  if (error.code !== 'EPIPE' && error.code !== 'ERR_STREAM_DESTROYED') {
    process.stderr.write(`[codex-mcp-entry] 写入 MCP 失败：${error.message}\n`)
    shutdown(1)
  }
})
child.on('spawn', () => {
  void reportIdentity()
  reportCodexUsage(cfg).catch(() => {})
  detachWake = attachDesktopWake(cfg)
})
child.on('exit', (code) => shutdown(code ?? 0))
for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => shutdown(0))
}
