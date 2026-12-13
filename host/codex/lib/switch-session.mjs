import { execFile, spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { resolve, isAbsolute } from 'node:path'
import { setTimeout as delay } from 'node:timers/promises'
import { findDeliveredEvent, historyDbPath } from './codex-queue.mjs'
import { loadConfig } from './codex-config.mjs'
import { claimSwitch, handoverRound, markSwitched, releaseSwitch } from './bili-auto.mjs'
import { registerSessionWithConsole } from './wake-endpoint.mjs'

const openingPrompt = '看交接（自动）'

function openDesktopThread(sessionId) {
  if (process.platform !== 'win32') return
  if (!/^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(sessionId)) return
  execFile('powershell.exe', ['-NoProfile', '-NonInteractive', '-Command',
    `Start-Process 'codex://threads/${sessionId}' -ErrorAction Stop`],
  { windowsHide: true, timeout: 5000 }, (error) => {
    if (error) process.stderr.write(`Codex 桌面未能打开接续会话 ${sessionId}: ${error.message}\n`)
  })
}

// A short-lived stdio server owns the opening turn and exits when it finishes.
export async function startHandoverThread(cfg, cwd, register, onOpeningFinished) {
  const env = { ...process.env, CODEX_HOME: cfg.codexHome }
  delete env.CODEX_THREAD_ID
  delete env.CODEX_SESSION_ID
  delete env.CODEX_TOOL_CALL_ID
  const child = spawn(cfg.codexExe, ['app-server', '--listen', 'stdio://'], {
    cwd,
    env,
    stdio: ['pipe', 'pipe', 'ignore'],
    windowsHide: true,
  })
  const lines = createInterface({ input: child.stdout })
  const pending = new Map()
  let requestId = 0
  let thread
  let openingFinished = false
  let openingAccepted = false
  const deadline = setTimeout(() => child.kill(), 10 * 60_000)
  deadline.unref()
  const close = (error) => {
    clearTimeout(deadline)
    for (const waiter of pending.values()) waiter.reject(error)
    pending.clear()
  }
  child.on('error', close)
  child.stdin.on('error', close)
  const exited = new Promise((done) => child.once('exit', () => {
    close(new Error('Codex App Server 已退出'))
    done()
  }))
  const openAfterExit = () => {
    if (openingFinished && openingAccepted && onOpeningFinished) {
      openingAccepted = false
      void exited.then(() => onOpeningFinished(thread.id))
    }
  }
  lines.on('line', (line) => {
    let message
    try { message = JSON.parse(line) } catch { return }
    const waiter = pending.get(message.id)
    if (waiter) {
      pending.delete(message.id)
      if (message.error) waiter.reject(new Error(message.error.message))
      else waiter.resolve(message.result)
    }
    if (thread && message.method === 'turn/completed' && message.params?.threadId === thread.id) {
      openingFinished = true
      openAfterExit()
      child.stdin.end()
    }
  })

  function request(method, params) {
    return new Promise((fulfill, reject) => {
      const id = ++requestId
      const timer = setTimeout(() => {
        pending.delete(id)
        reject(new Error(method + ' 超时'))
      }, 7000)
      pending.set(id, {
        resolve: (result) => { clearTimeout(timer); fulfill(result) },
        reject: (error) => { clearTimeout(timer); reject(error) },
      })
      child.stdin.write(JSON.stringify({ id, method, params }) + '\n')
    })
  }

  try {
    await request('initialize', { clientInfo: { name: 'unified-console-codex', version: '1' } })
    child.stdin.write('{"method":"initialized"}\n')
    const started = await request('thread/start', { cwd, serviceName: 'unified-console-codex' })
    thread = started?.thread
    if (!thread?.id) throw new Error('App Server 未返回新会话 ID')
    const result = await register(thread.id)
    if (!result.ok) throw new Error('新会话登记失败：' + (result.error || result.status))
    const opened = await request('turn/start', {
      threadId: thread.id,
      input: [{ type: 'text', text: openingPrompt }],
    })
    if (!opened?.turn?.id) throw new Error('App Server 未确认开场回合')
    const expires = Date.now() + 45_000
    do {
      const item = findDeliveredEvent(historyDbPath(cfg), thread.id, openingPrompt)
      if (item?.found && item.turnId === opened.turn.id) {
        openingAccepted = true
        openAfterExit()
        return { sessionId: thread.id, turnId: opened.turn.id }
      }
      await delay(100)
    } while (Date.now() < expires)
    throw new Error('新会话已创建，但未确认开场入库：' + thread.id)
  } catch (error) {
    child.kill()
    throw error
  }
}

/**
 * 换会话（Codex 宿主）。
 *
 * ⭐ 2026-12-13（花园接入）：多了 `purpose`。
 *    同一个 agent 现在会同时有 office 与 garden 两条绑定，而本函数**只认调用方传进来的
 *    那一条 `binding`**（它不自己去查 `/bindings`）⇒ purpose 的作用是：
 *      ① 让调用方（`switch-after-stop.mjs`）按 purpose 挑绑定；
 *      ② 判断"旧会话校验"和回执话术用的是哪条口径（office 的文案一字不改）。
 *
 * ⚠️⚠️ **本函数全程不写绑定**（这是"garden 换会话不影响 office 绑定"的关键）：
 *    它只做三件事 —— 开新线程、`registerSessionWithConsole`（`POST /sessions` 登记会话）、
 *    标记交接轮次已换（本地 sqlite `handover_round`）。**没有任何一次 `/bindings` 写入**，
 *    所以无论 purpose 是 office 还是 garden，都不可能覆盖或清掉另一条绑定。
 */
export async function switchCodexSession({ workspace, fromSessionId, binding, purpose = 'office' }) {
  // ⚠️ 归一化与三个宿主的 wake 口径一致：空/未传 ⇒ office（旧调用方行为不变）
  const want = String(purpose || '').trim() || 'office'
  const cfg = loadConfig()
  const session = binding?.sessionId
  if (!session || (fromSessionId && fromSessionId !== session) ||
      (process.env.CODEX_THREAD_ID && process.env.CODEX_THREAD_ID !== session)) {
    // ⚠️ office 的错误码/文案保持与改动前一字不差（调用方可能按 code 分支）；
    //    其他 purpose 才把用途写出来，免得 garden 的失败被读成"办公室绑定过期"。
    return want === 'office'
      ? { ok: false, code: 'stale-office-binding', error: '当前会话必须持有 Codex 办公室绑定' }
      : { ok: false, code: `stale-${want}-binding`, error: `当前会话必须持有 Codex 的 ${want} 绑定` }
  }
  const round = handoverRound(cfg, session)
  const cwd = workspace || binding.workspace
  const key = typeof cwd === 'string' && isAbsolute(cwd) && (process.platform === 'win32' ? resolve(cwd).toLowerCase() : resolve(cwd))
  if (!round?.handover || !key || key !== round.workspace) {
    return { ok: false, code: 'handover-required', error: '请先成功写入当前工作区的交接' }
  }
  if (round.switched) return { ok: true, duplicate: true, sessionId: round.switched, workspace: cwd }
  const claim = claimSwitch(cfg, session)
  if (!claim) return { ok: false, code: 'switch-in-progress', error: '正在创建接续会话' }
  try {
    const current = handoverRound(cfg, session)
    if (current?.switched) return { ok: true, duplicate: true, sessionId: current.switched, workspace: cwd }
    if (current?.turn !== round.turn || current.handover !== round.handover) {
      return { ok: false, code: 'handover-changed', error: '交接记录已变更，请核对后重试' }
    }
    const opened = await startHandoverThread(cfg, cwd,
      (id) => registerSessionWithConsole(cfg, id, cwd), openDesktopThread)
    markSwitched(cfg, round, opened.sessionId)
    return {
      ok: true, ...opened, workspace: cwd,
      // ⚠️ 只在非 office 时多回一格 `purpose`：office 的回执字段保持与改动前完全一致。
      ...(want === 'office' ? {} : { purpose: want }),
      // ⚠️ office 的这句与改动前一致（它是给 Agent 看的下一步，措辞被复用过）；
      //    garden 不能说"去绑办公室"，那会把花园会话引到错的绑定上。
      next: want === 'office'
        ? '新会话读完交接后自行绑定办公室。'
        : `新会话读完交接后自行绑定 ${want}（这一条不影响办公室绑定）。`,
    }
  } catch (error) {
    return { ok: false, code: 'codex-switch-failed', error: error.message }
  } finally {
    releaseSwitch(cfg, session, claim)
  }
}
