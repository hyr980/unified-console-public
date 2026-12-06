// 托管进程的拉起器：把「保证服务在跑」这件事做成一个可调用的动作。
//
// ⚠️ 它解决的具体问题（架构 §2 第 1 条「入口可启动独立托管进程」）：
//   托管是个常驻进程，它自己不会凭空出现。三个入口（Agent 宿主插件、控制台 MCP、
//   桌面壳）都可能第一个醒过来，谁先醒谁负责把它拉起来。
//   但在「托管没起」和「托管已在跑」之间有一条窄缝：
//     · 谁先去 spawn，谁就可能起第二份（端口互斥能挡，但会多一次无谓的失败）
//     · 起托管的人如果自己挂在 Agent 的进程树里，关 Agent 会把服务一起带走
//   ⇒ 所以拉起动作单独成一个文件，三处共用同一套判据，不各写一份。
//
// ⚠️ 三条硬要求（每条都有实测出处）：
//   ① **必须先探再起**：托管已经在跑时不能再 spawn —— 白白多一个进程，
//      而且它启动失败会往日志里写一行吓人的 EADDRINUSE。
//   ② **必须 detached**：托管要活得比拉起它的那个进程久。
//      实测（2026-11-17）：不 detached 时，杀假 Agent 后托管 1 秒内跟着没了；
//      detached 后关 Agent 服务照旧。
//   ③ **stdout 必须重定向到文件**，不能接管道：接了管道就等于把托管的命
//      挂在上游进程身上（上游一死管道断，托管第一次写日志就 EPIPE）。
//
// 用法（import 进来调）：
//   import { ensureSupervisor } from '../shared/ensure.mjs'
//   const r = await ensureSupervisor({ timeoutMs: 30000 })
//   // → { ok, started, instanceId, status }

import { spawn } from 'node:child_process'
import { openSync, closeSync, existsSync, mkdirSync } from 'node:fs'
import { join } from 'node:path'
import { PORTS, HOST, DATA_ROOT, REPO_ROOT } from './env.mjs'

function resolveSupervisorBin() {
  const exe = process.platform === 'win32' ? 'console-supervisor.exe' : 'console-supervisor'
  const rel = join(REPO_ROOT, 'rust', 'target', 'release', exe)
  if (existsSync(rel)) return rel
  const dbg = join(REPO_ROOT, 'rust', 'target', 'debug', exe)
  if (existsSync(dbg)) return dbg
  return rel
}
const SUPERVISOR_LOG = join(DATA_ROOT, 'control', 'logs', 'supervisor.log')

/** 问一次控制面：在跑吗？ */
async function probe(timeoutMs = 1500) {
  try {
    const r = await fetch(`http://${HOST}:${PORTS.control}/health`, {
      signal: AbortSignal.timeout(timeoutMs),
    })
    if (!r.ok) return null
    const b = await r.json()
    return b && b.service === 'console-supervisor' ? b : null
  } catch {
    return null
  }
}

/**
 * 确保托管在跑。已经在跑就直接返回；没在跑就 detached 起一个，并等它真的应答。
 * @param {object} opts
 * @param {number} [opts.timeoutMs] 等它就绪的上限（默认 40 秒，记忆库冷启动要载 400MB 模型）
 * @param {boolean} [opts.force] 不管在不在跑都重新起（调试用；正常别传）
 * @returns {Promise<{ok:boolean, started:boolean, instanceId?:string, status?:object, error?:string}>}
 */
export async function ensureSupervisor({ timeoutMs = 40000, force = false } = {}) {
  if (!force) {
    const alive = await probe()
    if (alive) {
      // 已有一个健康的实例：把状态取全（客户端要的是 allReady，不只是"进程在"）
      const status = await fetchStatus()
      return { ok: true, started: false, instanceId: alive.instanceId, status }
    }
  }

  // ── 起一个 ──
  mkdirSync(join(DATA_ROOT, 'control', 'logs'), { recursive: true })
  let fd
  try {
    fd = openSync(SUPERVISOR_LOG, 'a')
  } catch (e) {
    return { ok: false, started: false, error: `托管日志打不开：${String(e.message || e)}` }
  }

  const bin = resolveSupervisorBin()
  let child
  try {
    child = spawn(bin, [], {
      cwd: REPO_ROOT,
      env: { ...process.env, CONSOLE_DATA_ROOT: DATA_ROOT },
      // ⚠️ detached：托管必须活得比拉起它的进程久（见文件头第②条）
      detached: true,
      // ⚠️ 文件而不是管道：接管道就等于把托管的命挂在上游（见文件头第③条）
      stdio: ['ignore', fd, fd],
      windowsHide: true,
    })
    child.unref()
  } catch (e) {
    return { ok: false, started: false, error: `起不来：${String(e.message || e)}` }
  } finally {
    // ⚠️⚠️ 2026-12-05 修（方案第 1 块「确保父进程关闭日志句柄」）：
    //    `openSync` 开的 fd 已经交给子进程（spawn 会复制/继承到孩子的 stdio），
    //    **父进程这份必须自己关**，否则每拉起一次就泄漏一个句柄。
    //    这条放在 finally 里：spawn 成功、抛错、后面超时返回，三条路径都要关。
    //    ⚠️ 关的是父进程这份，孩子那边持有的不受影响。
    if (fd !== undefined) {
      try { closeSync(fd) } catch { /* 已经关了 */ }
      fd = undefined
    }
  }

  // ── 等它应答 ──
  // ⚠️ 判据是 /health 自报 service 字段，不是"端口能连上" ——
  //    端口上可能是上一轮留下的别的东西。
  const deadline = Date.now() + timeoutMs
  for (;;) {
    await new Promise((r) => setTimeout(r, 400))
    const alive = await probe(1200)
    if (alive) {
      const status = await fetchStatus()
      return { ok: true, started: true, instanceId: alive.instanceId, status, pid: child.pid }
    }
    if (Date.now() > deadline) {
      return {
        ok: false,
        started: true,
        pid: child.pid,
        error: `${timeoutMs}ms 内没应答（看日志 ${SUPERVISOR_LOG}；端口 ${PORTS.control} 可能被别的程序占着）`,
      }
    }
  }
}

/** 取完整状态（/status），拿不到就返回 null */
export async function fetchStatus(timeoutMs = 5000) {
  try {
    const r = await fetch(`http://${HOST}:${PORTS.control}/status`, {
      signal: AbortSignal.timeout(timeoutMs),
    })
    return r.ok ? await r.json() : null
  } catch {
    return null
  }
}

/** 停掉整套后端（托管进程本身留着，客户端重连时能拿到 stopped 状态） */
export async function stopServices() {
  try {
    const r = await fetch(`http://${HOST}:${PORTS.control}/stop`, {
      method: 'POST',
      signal: AbortSignal.timeout(20000),
    })
    return r.ok ? await r.json() : null
  } catch {
    return null
  }
}
