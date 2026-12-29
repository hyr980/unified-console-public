/**
 * Antigravity「叫醒空闲会话」的唯一可用通道。
 *
 * 背景（2026-11-18 实测，不是推演）：
 *   Antigravity 2.0 没有对外的「向空闲 GUI 会话推入新回合」接口，插件的四个钩子只在会话
 *   **正在运行**时被调用 ⇒ 空闲会话的排队通知只能等用户下次自己发消息才被领走。
 *   `README.md` 因此声明 `wakeSupported: false` / `queue-and-poll-only`。
 *
 * 后来从宿主自带的东西里挖到了真通道：
 *   `language_server.exe agentapi send-message <conversationId> <content>`
 *   它会给指定会话投一条用户可见的消息，宿主据此自己起新的一轮 —— 正好补上缺的那一步。
 *
 * 怎么连上去（两个都必须带，缺一个就 401 / Unauthenticated）：
 *   - `ANTIGRAVITY_LS_ADDRESS`：`127.0.0.1:<httpPort>`
 *   - `ANTIGRAVITY_CSRF_TOKEN`：hub 的 csrfToken
 *   这两个都在 `~/.gemini/antigravity/daemon/hub_<httpPort>.json` 里，由宿主自己写。
 *
 * ⚠️ 三个必须守住的点：
 *   1. **只挑活着的 hub**：daemon 目录里留着历史 hub 文件，pid 早就死了；发给死 hub 会
 *      超时或报错。判据是 pid 还活着 —— 不靠文件新旧（换过端口的宿主文件新旧不可靠）。
 *   2. **正文不进 nudge**：接入契约要求回调只携带稳定事件编号与寻址字段，正文一律由
 *      会话自己去 `office_call(read_messages)` 读。这里发的也只是"有你的消息，去读"。
 *   3. **发出去 ≠ 收下了**：`send-message` 回的是"已投递到会话"，不是"会话已经跑起来"。
 *      所以调用方还得看队列 stage 有没有推进（跟 activeTurn 那条等待循环同一个判据），
 *      没推进就照样如实报 `queued`。
 */
import { execFile } from 'node:child_process'
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs'
import net from 'node:net'
import { join } from 'node:path'
import os from 'node:os'

/**
 * 宿主装在哪。默认按当前用户的 LOCALAPPDATA 推导（不写死用户名），
 * 自定义安装时用配置 `lsExe` 或 `CONSOLE_ANTIGRAVITY_LS_EXE` 覆盖。
 */
export const DEFAULT_LS_EXE = process.platform === 'win32'
  ? join(process.env.LOCALAPPDATA || join(os.homedir(), 'AppData', 'Local'),
    'Programs', 'antigravity', 'resources', 'bin', 'language_server.exe')
  : join(os.homedir(), '.local', 'bin', 'language_server')
export const DEFAULT_DAEMON_DIR = join(os.homedir(), '.gemini', 'antigravity', 'daemon')

/**
 * 探查进程是否存活，并区分「同用户进程」与「无权发信号（EPERM，如 Windows PID 被 svchost 复用）」。
 *
 * @param {number} pid
 * @returns {{alive:boolean, sameUser:boolean}}
 */
function probePid(pid) {
  if (!Number.isFinite(pid) || pid <= 0) return { alive: false, sameUser: false }
  try {
    process.kill(pid, 0)
    return { alive: true, sameUser: true }
  } catch (e) {
    // EPERM ＝ 进程存在但属于其他权限上下文（如 Windows PID 复用给了系统服务 svchost）
    if (e && e.code === 'EPERM') return { alive: true, sameUser: false }
    return { alive: false, sameUser: false }
  }
}

/**
 * 快速探查 127.0.0.1:<port> 是否真正在监听，防止 Windows PID 复用导致打到无关进程或死端口。
 *
 * @param {number} port
 * @param {number} [timeoutMs]
 * @returns {Promise<boolean>}
 */
export function isPortListening(port, timeoutMs = 400) {
  if (!Number.isFinite(port) || port <= 0 || port > 65535) return Promise.resolve(false)
  return new Promise((resolve) => {
    let settled = false
    const done = (ok) => {
      if (settled) return
      settled = true
      try { sock.destroy() } catch { /* ignore */ }
      resolve(ok)
    }
    const sock = net.createConnection({ host: '127.0.0.1', port })
    sock.setTimeout(timeoutMs)
    sock.once('connect', () => done(true))
    sock.once('timeout', () => done(false))
    sock.once('error', () => done(false))
  })
}

/**
 * 列出全部 hub 描述文件，并按可信度排序：
 *   1. `alive` 存活优先；
 *   2. `pid === currentPpid`（当前 mcp-entry 的父进程正是 language_server.exe）优先；
 *   3. `sameUser`（同用户进程，排除 Windows PID 复用给系统服务 svchost 导致的 EPERM）优先；
 *   4. `mtimeMs` 更新的优先（Windows PID 会回绕复用，绝不能用 `pid` 大小代表新旧）。
 *
 * @param {string} [daemonDir]
 * @param {{currentPpid?:number, probePidFn?:(pid:number)=>{alive:boolean,sameUser:boolean}}} [opts]
 * @returns {Array<{file:string,pid:number,httpPort:number,httpsPort:number,csrfToken:string,mtimeMs:number,alive:boolean,sameUser:boolean,isParent:boolean}>}
 */
export function listHubs(daemonDir = DEFAULT_DAEMON_DIR, opts = {}) {
  const dir = daemonDir || DEFAULT_DAEMON_DIR
  if (!existsSync(dir)) return []
  const currentPpid = Number.isFinite(opts.currentPpid) ? opts.currentPpid : process.ppid
  const probe = typeof opts.probePidFn === 'function' ? opts.probePidFn : probePid
  const out = []
  for (const name of readdirSync(dir)) {
    if (!/^hub_\d+\.json$/.test(name)) continue
    try {
      const fullPath = join(dir, name)
      const j = JSON.parse(readFileSync(fullPath, 'utf8'))
      const pid = Number(j.pid)
      let mtimeMs = 0
      try { mtimeMs = Number(statSync(fullPath).mtimeMs) || 0 } catch { /* ignore */ }
      const { alive, sameUser } = probe(pid)
      out.push({
        file: name,
        pid,
        httpPort: Number(j.httpPort),
        httpsPort: Number(j.httpsPort),
        csrfToken: String(j.csrfToken || ''),
        mtimeMs,
        alive,
        sameUser,
        isParent: alive && pid === currentPpid,
      })
    } catch {
      // 坏文件跳过：宿主写到一半就退出过，不值得为此让整条唤醒链失败
    }
  }
  out.sort((a, b) => (
    (Number(b.alive) - Number(a.alive))
    || (Number(b.isParent) - Number(a.isParent))
    || (Number(b.sameUser) - Number(a.sameUser))
    || (b.mtimeMs - a.mtimeMs)
    || (b.pid - a.pid)
  ))
  return out
}

/** 挑一个同步可见的存活 hub（兼容旧同步调用；异步场景优先用 `pickReachableHub`） */
export function pickLiveHub(daemonDir = DEFAULT_DAEMON_DIR, opts = {}) {
  return listHubs(daemonDir, opts).find((h) => h.alive && h.httpPort > 0 && h.csrfToken) || null
}

/**
 * 列出所有「进程存活且本地 httpPort 真正在监听」的候选 hub（按可信度排序）。
 *
 * @param {string} [daemonDir]
 * @param {{portTimeoutMs?:number, currentPpid?:number, probePidFn?:Function, checkPortFn?:(port:number)=>Promise<boolean>}} [opts]
 */
export async function listReachableHubs(daemonDir = DEFAULT_DAEMON_DIR, opts = {}) {
  const candidates = listHubs(daemonDir, opts).filter((h) => h.alive && h.httpPort > 0 && h.csrfToken)
  if (!candidates.length) return []
  const checkPort = typeof opts.checkPortFn === 'function'
    ? opts.checkPortFn
    : (port) => isPortListening(port, opts.portTimeoutMs || 400)
  const checks = await Promise.all(candidates.map(async (h) => ({ hub: h, listening: await checkPort(h.httpPort) })))
  return checks.filter((c) => c.listening).map((c) => c.hub)
}

/** 挑一个最可信且端口真正在监听的 hub */
export async function pickReachableHub(daemonDir = DEFAULT_DAEMON_DIR, opts = {}) {
  const list = await listReachableHubs(daemonDir, opts)
  return list[0] || null
}

function sendViaHub(exe, hub, sid, text, timeoutMs) {
  const env = {
    ...process.env,
    ANTIGRAVITY_LS_ADDRESS: `127.0.0.1:${hub.httpPort}`,
    ANTIGRAVITY_CSRF_TOKEN: hub.csrfToken,
  }

  // ⚠️ 用 execFile 而不是拼命令行：正文里可能有空格/中文/引号，拼 shell 会被解析坏
  return new Promise((resolve) => {
    execFile(exe, ['agentapi', 'send-message', sid, String(text || '')], {
      env,
      timeout: timeoutMs,
      windowsHide: true,
      maxBuffer: 1024 * 1024,
    }, (err, stdout, stderr) => {
      const out = String(stdout || '')
      const errOut = String(stderr || '')
      if (err) {
        resolve({
          ok: false,
          hub,
          code: 'exec-failed',
          stdout: out.slice(0, 800),
          error: (errOut || err.message || String(err)).slice(0, 800),
        })
        return
      }
      // 成功时 agentapi 回一段 JSON：{ "response": { "sendMessage": { "recipientId": ..., "content": ... } } }
      // ⚠️ 光看退出码不够：它也可能回 `{"error": "..."}` 而退出码仍是 0 ⇒ 两个都看。
      let echoed = null
      try { echoed = JSON.parse(out) } catch { echoed = null }
      if (echoed && echoed.error) {
        resolve({ ok: false, hub, code: 'api-error', stdout: out.slice(0, 800), error: String(echoed.error).slice(0, 400) })
        return
      }
      const recipient = echoed?.response?.sendMessage?.recipientId
      if (recipient && String(recipient) !== sid) {
        resolve({
          ok: false, hub, code: 'recipient-mismatch',
          stdout: out.slice(0, 800),
          error: `宿主回执的收件会话与目标不一致（${recipient} !== ${sid}）`,
        })
        return
      }
      resolve({ ok: true, hub, stdout: out.slice(0, 800) })
    })
  })
}

/**
 * 给某个会话投一条"有人找你"的消息，让宿主自己起新的一轮。
 *
 * @param {object} cfg  宿主配置（要 `lsExe` / `daemonDir`，见 config.mjs）
 * @param {string} sessionId 目标会话（＝控制面 office 绑定的那个）
 * @param {string} text 投递正文。**调用方负责保证里面不含办公室消息正文**，只放寻址提示。
 * @param {{timeoutMs?:number}} [opts]
 * @returns {Promise<{ok:boolean, hub?:object, stdout?:string, code?:string, error?:string}>}
 */
export async function nudgeSession(cfg, sessionId, text, { timeoutMs = 15000 } = {}) {
  const sid = typeof sessionId === 'string' ? sessionId.trim() : ''
  if (!sid) return { ok: false, code: 'no-session', error: '没有目标会话 id' }

  const daemonDir = cfg.daemonDir || DEFAULT_DAEMON_DIR
  const hubs = await listReachableHubs(daemonDir)
  if (!hubs.length) {
    return {
      ok: false,
      code: 'no-live-hub',
      error: '找不到可连通的 Antigravity hub（语言服务器没在跑或历史 hub 端口未监听）',
    }
  }

  const exe = cfg.lsExe || DEFAULT_LS_EXE
  if (!existsSync(exe)) {
    return { ok: false, hub: hubs[0], code: 'no-ls-exe', error: `找不到 language_server.exe：${exe}` }
  }

  let lastResult = null
  for (const hub of hubs) {
    const res = await sendViaHub(exe, hub, sid, text, timeoutMs)
    if (res.ok) return res
    lastResult = res
    // 只有投递执行/连接级错误才继续尝试下一个可达 hub；会话不一致属于明确业务拒绝，不盲目重发
    if (res.code === 'recipient-mismatch') return res
  }
  return lastResult
}

/**
 * 通过 Antigravity 官方本地 Connect HTTP+JSON 接口（`ConversationService/GetConversation`）
 * 查询指定会话的实时 `runState`（`RUN_STATE_IDLE` / `RUN_STATE_RUNNING` / `RUN_STATE_CANCELLING`）。
 *
 * 仅在 Office v2 多会话直通唤醒路径中辅助判断忙闲与会话是否存在；
 * 查询失败或无可达 hub 时绝不抛错，由调用方平滑降级到本地 `turns.json` 状态。
 */
export async function queryConversationRunState(cfg, sessionId, { timeoutMs = 1200 } = {}) {
  const sid = typeof sessionId === 'string' ? sessionId.trim() : ''
  if (!sid) return { ok: false, code: 'no-session', running: false, idle: false, notFound: false }

  const daemonDir = cfg.daemonDir || DEFAULT_DAEMON_DIR
  const hubs = await listReachableHubs(daemonDir)
  if (!hubs.length) {
    return { ok: false, code: 'no-live-hub', running: false, idle: false, notFound: false }
  }

  let sawNotFound = false
  for (const hub of hubs) {
    if (!hub || !hub.httpPort || !hub.csrfToken) continue
    try {
      const res = await fetch(`http://127.0.0.1:${hub.httpPort}/product.v1.ConversationService/GetConversation`, {
        method: 'POST',
        headers: {
          'Content-Type': 'application/json',
          'Connect-Protocol-Version': '1',
          'x-antigravity-csrf-token': hub.csrfToken,
        },
        body: JSON.stringify({ conversationId: sid }),
        signal: AbortSignal.timeout(timeoutMs),
      })
      if (res.status === 404) {
        sawNotFound = true
        continue
      }
      const data = await res.json().catch(() => null)
      if (!res.ok) {
        if (data && /not[_ -]?found/i.test(String(data.code || data.message || ''))) {
          sawNotFound = true
        }
        continue
      }
      const runState = String(data?.state?.runState || '')
      return {
        ok: true,
        hub,
        runState,
        running: runState === 'RUN_STATE_RUNNING' || runState === 'RUN_STATE_CANCELLING',
        idle: runState === 'RUN_STATE_IDLE',
        notFound: false,
        projectId: data?.metadata?.projectId ? String(data.metadata.projectId) : '',
      }
    } catch {
      // Try next reachable hub
    }
  }
  if (sawNotFound) {
    return { ok: false, code: 'not-found', running: false, idle: false, notFound: true }
  }
  return { ok: false, code: 'unreachable', running: false, idle: false, notFound: false }
}
