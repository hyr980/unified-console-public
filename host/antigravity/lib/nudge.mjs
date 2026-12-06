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
import { existsSync, readFileSync, readdirSync } from 'node:fs'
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
 * @param {number} pid
 * @returns {boolean} 进程还在不在。`process.kill(pid, 0)` 不发信号、只探存在。
 */
function pidAlive(pid) {
  if (!Number.isFinite(pid) || pid <= 0) return false
  try {
    process.kill(pid, 0)
    return true
  } catch (e) {
    // EPERM ＝ 进程在、只是没权限发信号 ⇒ 也算活着
    return Boolean(e && e.code === 'EPERM')
  }
}

/**
 * 列出全部 hub 描述文件，并标出活着的那几个。
 *
 * ⚠️ 按 `pid` 判活，不按 `LastWriteTime`：实测（2026-11-18）目录里 6 个文件只有 1 个 pid 活着，
 *    而文件时间最新那个恰好是死的（宿主重启过、旧文件没清）。
 *
 * @param {string} daemonDir
 * @returns {Array<{file:string,pid:number,httpPort:number,httpsPort:number,csrfToken:string,alive:boolean}>}
 */
export function listHubs(daemonDir = DEFAULT_DAEMON_DIR) {
  if (!existsSync(daemonDir)) return []
  const out = []
  for (const name of readdirSync(daemonDir)) {
    if (!/^hub_\d+\.json$/.test(name)) continue
    try {
      const j = JSON.parse(readFileSync(join(daemonDir, name), 'utf8'))
      const pid = Number(j.pid)
      out.push({
        file: name,
        pid,
        httpPort: Number(j.httpPort),
        httpsPort: Number(j.httpsPort),
        csrfToken: String(j.csrfToken || ''),
        alive: pidAlive(pid),
      })
    } catch {
      // 坏文件跳过：宿主写到一半就退出过，不值得为此让整条唤醒链失败
    }
  }
  // 活得排前面，同活的情况下按 pid 大（＝更晚起的那个）优先
  out.sort((a, b) => (Number(b.alive) - Number(a.alive)) || (b.pid - a.pid))
  return out
}

/** 挑一个能用的 hub：活着的、端口与 csrf 都齐的 */
export function pickLiveHub(daemonDir = DEFAULT_DAEMON_DIR) {
  return listHubs(daemonDir).find((h) => h.alive && h.httpPort > 0 && h.csrfToken) || null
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
export function nudgeSession(cfg, sessionId, text, { timeoutMs = 15000 } = {}) {
  const sid = typeof sessionId === 'string' ? sessionId.trim() : ''
  if (!sid) return Promise.resolve({ ok: false, code: 'no-session', error: '没有目标会话 id' })

  const hub = pickLiveHub(cfg.daemonDir || DEFAULT_DAEMON_DIR)
  if (!hub) {
    return Promise.resolve({
      ok: false,
      code: 'no-live-hub',
      error: '找不到活着的 Antigravity hub（语言服务器没在跑？）',
    })
  }

  const exe = cfg.lsExe || DEFAULT_LS_EXE
  if (!existsSync(exe)) {
    return Promise.resolve({ ok: false, hub, code: 'no-ls-exe', error: `找不到 language_server.exe：${exe}` })
  }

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
      // ⚠️ 光看退出码不够：它也可能回 `{"error": "..."}` 而退出码仍是 0（实测过一次 rpc 错误是退出码 1，
      //    但别指望它一直这样）⇒ 两个都看。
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
