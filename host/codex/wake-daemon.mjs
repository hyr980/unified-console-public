/**
 * Codex 唤醒守护：常驻一个本地回调端点，让办公室的唤醒能真正落到桌面会话里。
 *
 * 为什么是独立进程而不是"插件"：Codex 桌面端没有插件/钩子机制可以挂
 * （`codex plugin` 管的是它自己的 marketplace 插件，没有加载任意本地代码的入口），
 * 所以只能用最朴素的办法——一个常驻 node 进程，开机跟着起、挂了由托管重拉。
 *
 * 启动方式（必须后台常驻）：
 *   node host/codex/wake-daemon.mjs
 * ⚠️ 别用 `Start-Process` 从命令里起，也别用会随命令结束就被清掉的方式
 *    （本机进程树限制，见 AGENTS.md 第 9 条）。
 */
import { loadConfig } from './lib/codex-config.mjs'
import { registerSessionWithConsole, registerWithConsole, startWakeServer } from './lib/wake-endpoint.mjs'
import { collectCodexWorkspaces } from './lib/workspaces.mjs'
import { reportCodexBoundContext, reportCodexUsage } from './lib/usage-reporter.mjs'

const cfg = loadConfig()
const claimed = new Set()

const log = (ev, f = {}) => {
  const line = { at: new Date().toISOString(), event: ev, ...f }
  try { process.stdout.write(JSON.stringify(line) + '\n') } catch { /* ignore */ }
}

log('boot', {
  agentId: cfg.agentId,
  consoleUrl: cfg.consoleUrl,
  dataRoot: cfg.dataRoot,
  callbackPort: cfg.callbackPort,
  codexExe: cfg.codexExe,
  codexHome: cfg.codexHome,
})

const srv = await startWakeServer({ ...cfg, claimed, log })
log('listening', { hostPort: srv.hostPort, reused: srv.reused, ok: Boolean(srv.hostPort) })

if (srv.hostPort) {
  const r = await registerWithConsole(cfg, srv.hostPort)
  log('register-agent', { ok: r.ok, status: r.status })
  // 把已知的会话补登记一遍（绑定只能指向登记过的会话）
  for (const sid of cfg.knownSessions || []) {
    const rs = await registerSessionWithConsole({ ...cfg, hostPort: srv.hostPort }, sid)
    log('register-session', { sessionId: sid, ok: rs.ok, status: rs.status })
  }
  const pushWorkspaces = async () => {
    try {
      const workspaces = collectCodexWorkspaces(cfg.codexHome)
      await fetch(`${cfg.consoleUrl}/agents/${encodeURIComponent(cfg.agentId)}/workspaces`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ workspaces, updatedAt: Date.now() }),
        signal: AbortSignal.timeout(4000),
      })
    } catch { /* 上报失败不影响主流程 */ }
  }
  pushWorkspaces().catch(() => {})
  reportCodexUsage(cfg).catch(() => {})
  reportCodexBoundContext(cfg).catch(() => {})
  // 定期重报门牌号：控制面会记 lastSeenAt，办公室按时间挑最新的那个
  setInterval(() => {
    registerWithConsole(cfg, srv.hostPort).catch(() => {})
    pushWorkspaces().catch(() => {})
    reportCodexBoundContext(cfg).catch(() => {})
  }, 60000).unref?.()
  // 定期离线增量上报本机 Codex rollout 用量（每 5 分钟）
  setInterval(() => {
    reportCodexUsage(cfg).catch(() => {})
  }, 5 * 60 * 1000).unref?.()

  // 此守护仅负责办公室兼容唤醒；后台记忆维护由统一维护端管理。
} else {
  log('fatal', { error: '回调端点没起来，唤醒不可用' })
  process.exitCode = 1
}

async function shutdown() {
  try { await srv.close() } catch { /* ignore */ }
  process.exit(0)
}
for (const sig of ['SIGINT', 'SIGTERM']) process.on(sig, shutdown)
