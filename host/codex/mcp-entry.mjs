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
 * ⭐ 为什么是"启动器"而不是"守护进程"（用户定过「不要中间有一个进程」）：
 *    这一层是 MCP 进程的**父壳**，`process.stdin` 直接接给子进程 ——
 *    它**不监听端口、不常驻后台、不做任何转发判断**，MCP 一退它就退。
 *    唤醒那条路**完全不经过它**（办公室直写 `queue_1.sqlite`）。
 *    ⚠️ 别把它和 `wake-daemon.mjs` 搞混：那个是监听 19393 的常驻进程，
 *       已被"直写队列"取代，**不要再拉起来**。
 *
 * 怎么报到的判据：控制面 `/agents` 的 POST 是幂等的（`upsertAgent`），
 *    每次宿主拉起 MCP 都刷一次 —— 模型换了、改名了，下次开机自然就对了。
 */
import { spawn } from 'node:child_process'
import { existsSync, statSync } from 'node:fs'
import { join } from 'node:path'
import { dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { loadConfig } from './lib/codex-config.mjs'
import { queueDbPath } from './lib/codex-queue.mjs'
import { collectCodexWorkspaces } from './lib/workspaces.mjs'

const HERE = dirname(fileURLToPath(import.meta.url))
const REPO_ROOT = resolve(HERE, '..', '..')

const cfg = loadConfig()

/**
 * 报到：把「我是谁、用什么模型、门牌号」告诉控制面。
 *
 * ⚠️ 失败**不许拦住 MCP 启动**：控制面可能还没起来（两边并行启动），
 *    那种时候工具照样要能用 —— 报到只是元数据，不是干活的凭据。
 * ⚠️ 不报 `host`：Codex 桌面端不监听端口（见 `host/codex/README.md`），
 *    这一格报上去只会让办公室以为能 HTTP 推给它。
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
  BILI_PORT: String(cfg.biliPort),
  DOUYIN_PORT: String(cfg.douyinPort),
  CONSOLE_DATA_ROOT: cfg.dataRoot,
}

const mcpExe = process.platform === 'win32' ? 'console-mcp.exe' : 'console-mcp'
const mcpRel = join(REPO_ROOT, 'rust', 'target', 'release', mcpExe)
const mcpDebug = join(REPO_ROOT, 'rust', 'target', 'debug', mcpExe)
const mcpBin = [mcpRel, mcpDebug].find(path => existsSync(path))
if (!mcpBin) {
  process.stderr.write('[codex-mcp-entry] 找不到 console-mcp，请在仓库根目录运行 cargo build --locked --release --manifest-path rust/Cargo.toml -p console-mcp。\n')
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

let shuttingDown = false
function shutdown(code = 0) {
  if (shuttingDown) return
  shuttingDown = true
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
child.on('spawn', () => { void reportIdentity() })
child.on('exit', (code) => shutdown(code ?? 0))
for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, () => shutdown(0))
}
