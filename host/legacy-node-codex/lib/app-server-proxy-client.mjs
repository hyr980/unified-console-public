/**
 * 与 Codex App Server 转发器（`host/codex/app-server-proxy.mjs`）通信的本机客户端。
 *
 * 转发器每次启动都会在 stateDir 写 `app-server-proxy.json`（port + 随机 token，仅运行账号可读）。
 * 这里**每次现读**该文件：转发器重启（token / 端口变化）后立刻能跟上，不做缓存。
 * 所有请求都带 `x-uc-proxy-token`，只打 127.0.0.1；失败一律返回结构化结果，不抛。
 */
import { existsSync, readFileSync } from 'node:fs'
import { join } from 'node:path'

export const PROXY_SERVICE = 'uc-codex-app-server-proxy'

/** 转发器运行状态文件路径（cfg 可显式传 proxyRuntimeFile 覆盖，测试用）。 */
export function proxyRuntimeFile(cfg = {}) {
  if (cfg.proxyRuntimeFile) return String(cfg.proxyRuntimeFile)
  const stateDir = cfg.stateDir || (cfg.codexHome ? join(cfg.codexHome, 'unified-console-state') : '')
  return stateDir ? join(stateDir, 'app-server-proxy.json') : ''
}

/** 读运行状态文件；不存在/格式不对/不是本服务 → null。 */
export function readProxyRuntime(cfg = {}) {
  try {
    const file = proxyRuntimeFile(cfg)
    if (!file || !existsSync(file)) return null
    const raw = readFileSync(file, 'utf8')
    if (!raw.trim()) return null
    const j = JSON.parse(raw)
    if (!j || j.service !== PROXY_SERVICE) return null
    const port = Number(j.port)
    if (!Number.isInteger(port) || port <= 0 || port > 65535) return null
    const token = typeof j.token === 'string' ? j.token : ''
    if (!token) return null
    // 只允许本机回环，不跟随文件里的其他 host（防被改写成外连）
    const host = /^(127\.0\.0\.1|localhost)$/i.test(String(j.host || '')) ? String(j.host) : '127.0.0.1'
    return {
      url: `http://${host}:${port}`,
      token,
      pid: j.pid,
      childPid: j.childPid,
      startedAt: j.startedAt || '',
      realExe: j.realExe || '',
    }
  } catch {
    return null
  }
}

/**
 * 问转发器要「会话活跃 turn」状态。
 * @returns {Promise<{available:boolean, code:string, activeTurns:Record<string,{turnId:string|null,state:string}>, error?:string}>}
 */
export async function proxyStatus(cfg = {}, { timeoutMs = 800 } = {}) {
  const rt = readProxyRuntime(cfg)
  if (!rt) return { available: false, code: 'no-proxy', activeTurns: {} }
  try {
    const r = await fetch(`${rt.url}/status`, {
      headers: { 'x-uc-proxy-token': rt.token },
      signal: AbortSignal.timeout(timeoutMs),
    })
    const j = await r.json().catch(() => null)
    if (!r.ok || !j || j.ok !== true) {
      return { available: false, code: `proxy-http-${r.status}`, activeTurns: {}, error: String(j?.error || `HTTP ${r.status}`) }
    }
    if (j.alive !== true) return { available: false, code: 'proxy-not-alive', activeTurns: {} }
    const activeTurns = j.activeTurns && typeof j.activeTurns === 'object' ? j.activeTurns : {}
    return { available: true, code: 'ok', activeTurns, runtime: rt }
  } catch (e) {
    const timeout = e?.name === 'TimeoutError' || e?.name === 'AbortError'
    return { available: false, code: timeout ? 'proxy-status-timeout' : 'proxy-unreachable', activeTurns: {}, error: String(e?.message || e) }
  }
}

/**
 * 让转发器向当前活跃轮注入原生 `turn/steer`。
 * 返回 `{ok:true, turnId, ...}` 仅当 app-server 明确回了成功响应；
 * 其余一律 `{ok:false, code, error}`（调用方不得据此写队列）。
 */
export async function proxySteer(cfg = {}, { threadId, expectedTurnId, text, clientUserMessageId, timeoutMs } = {}) {
  const rt = readProxyRuntime(cfg)
  if (!rt) return { ok: false, code: 'no-proxy', error: '没有运行中的 app-server 转发器' }
  const wait = Number(timeoutMs ?? cfg.steerTimeoutMs) > 0 ? Number(timeoutMs ?? cfg.steerTimeoutMs) : 4000
  try {
    const body = { threadId, expectedTurnId, text }
    if (clientUserMessageId) body.clientUserMessageId = clientUserMessageId
    const r = await fetch(`${rt.url}/steer`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'x-uc-proxy-token': rt.token },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(wait),
    })
    const j = await r.json().catch(() => null)
    if (r.ok && j && j.ok === true) {
      return {
        ok: true,
        accepted: j.accepted !== false,
        deliveryMode: 'steer',
        threadId: j.threadId || threadId,
        turnId: j.turnId || '',
        expectedTurnId: j.expectedTurnId || expectedTurnId,
      }
    }
    return {
      ok: false,
      code: (j && j.code) || `steer-http-${r.status}`,
      error: String((j && (j.error || j.code)) || `HTTP ${r.status}`),
      httpStatus: r.status,
      activeTurnId: (j && typeof j.activeTurnId === 'string' && j.activeTurnId) || undefined,
    }
  } catch (e) {
    const timeout = e?.name === 'TimeoutError' || e?.name === 'AbortError'
    return { ok: false, code: timeout ? 'steer-timeout' : 'steer-request-failed', error: String(e?.message || e) }
  }
}
