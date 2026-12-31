/**
 * Codex 唤醒守护的启动器：把「守护在跑」做成一个可调用的动作。
 *
 * 为什么要单独一个启动器（照抄 `shared/ensure.mjs` 的三条硬要求，每条都有实测出处）：
 *   ① **必须先探再起** —— 守护已在跑时不再 spawn。判据是 `GET /console/status`
 *      答 `service: codex-console-host` 且 `agentId`/`dataRoot` 对得上（不光看端口能连）。
 *   ② **必须 detached** —— 否则它跟着拉起它的那个会话/进程一起没。
 *      实测出处（2026-11-17，同 `ensure.mjs`）：不 detached 时杀假 Agent，服务 1 秒内跟着消失。
 *   ③ **stdout 必须重定向到文件** —— 接管道等于把守护的命挂在上游，上游一死它就 EPIPE。
 *
 * ⚠️ 别拿 `run_in_background` 的会话作业当初次部署：那种进程会随会话结束被收掉，
 *    「本地能叫醒」就成了只在我在线时成立。部署一次用这个文件起。
 *
 * 用法：
 *   import { ensureCodexWakeDaemon } from '<仓库>/host/codex/ensure.mjs'
 *   const r = await ensureCodexWakeDaemon()
 *   // → { ok, started, hostPort, pid?, error? }
 */
import { spawn } from 'node:child_process'
import { mkdirSync, openSync, closeSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { loadConfig } from './lib/codex-config.mjs'

const HERE = dirname(fileURLToPath(import.meta.url))
const ENTRY = join(HERE, 'wake-daemon.mjs')

function logFileFor(cfg) {
  return join(cfg.stateDir, 'wake-daemon.log')
}

/**
 * 问一次：这个守护在跑吗？在跑就把门牌号带回来。
 * @returns {Promise<{alive:boolean, hostPort?:string, state?:object}>}
 */
export async function probeCodexWakeDaemon(cfg = loadConfig(), timeoutMs = 1500) {
  // ① 先试配置里的端口
  const candidates = [`127.0.0.1:${cfg.callbackPort}`]
  // ② 再试它上次记下的实际端口（端口被占时它可能换过）
  try {
    const { readFileSync, existsSync } = await import('node:fs')
    const rt = join(cfg.stateDir, 'wake-runtime.json')
    if (existsSync(rt)) {
      const j = JSON.parse(readFileSync(rt, 'utf8'))
      if (j && j.hostPort && !candidates.includes(j.hostPort)) candidates.push(j.hostPort)
    }
  } catch { /* 没有 runtime 文件：只试配置端口 */ }

  for (const hp of candidates) {
    try {
      const r = await fetch(`http://${hp}/console/status`, { signal: AbortSignal.timeout(timeoutMs) })
      const j = await r.json()
      if (j && j.ok && j.service === 'codex-console-host'
        && j.state && j.state.agentId === cfg.agentId
        && String(j.state.dataRoot || '').toLowerCase() === String(cfg.dataRoot || '').toLowerCase()) {
        return { alive: true, hostPort: j.state.hostPort || hp, state: j.state }
      }
    } catch { /* 这个端口没有：试下一个 */ }
  }
  return { alive: false }
}

/**
 * 确保 Codex 唤醒守护在跑。已在跑就直接返回，没在跑就 detached 起一个并等它应答。
 *
 * @param {{cfg?:object, timeoutMs?:number, force?:boolean}} [opts]
 * @returns {Promise<{ok:boolean, started:boolean, hostPort?:string, pid?:number, error?:string}>}
 */
export async function ensureCodexWakeDaemon({ cfg = loadConfig(), timeoutMs = 15000, force = false } = {}) {
  if (!force) {
    const alive = await probeCodexWakeDaemon(cfg)
    if (alive.alive) return { ok: true, started: false, hostPort: alive.hostPort }
  }

  const logFile = logFileFor(cfg)
  mkdirSync(dirname(logFile), { recursive: true })
  let fd
  try {
    fd = openSync(logFile, 'a')
  } catch (e) {
    return { ok: false, started: false, error: `守护日志打不开：${String(e.message || e)}` }
  }

  let child
  try {
    child = spawn(process.execPath, [ENTRY], {
      cwd: join(HERE, '..', '..'),       // 仓库根：守护里用的相对路径都按仓库根算
      env: { ...process.env },
      detached: true,                    // ② 活得比拉起它的进程久
      stdio: ['ignore', fd, fd],         // ③ 文件，不是管道
      windowsHide: true,
    })
    child.unref()
  } catch (e) {
    return { ok: false, started: false, error: `起不来：${String(e.message || e)}` }
  } finally {
    // ⚠️ 2026-12-05 修（方案第 1 块「确保父进程关闭日志句柄」）：
    //    fd 交给子进程后，父进程这份必须自己关。放 finally：spawn 成功/抛错/超时三条路径都关。
    if (fd !== undefined) {
      try { closeSync(fd) } catch { /* 已经关了 */ }
      fd = undefined
    }
  }

  const deadline = Date.now() + timeoutMs
  for (;;) {
    await new Promise((r) => setTimeout(r, 350))
    const alive = await probeCodexWakeDaemon(cfg, 900)
    if (alive.alive) return { ok: true, started: true, hostPort: alive.hostPort, pid: child.pid }
    if (Date.now() > deadline) {
      return {
        ok: false, started: true, pid: child.pid,
        error: `${timeoutMs}ms 内没应答（看日志 ${logFile}）`,
      }
    }
  }
}
