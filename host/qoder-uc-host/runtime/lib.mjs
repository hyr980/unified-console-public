// 插件共用的配置与工具函数。包内不含任何机器专属路径：地址、数据根、console-mcp 位置都从包外的配置读。
import { existsSync, readFileSync } from 'node:fs'
import { homedir } from 'node:os'
import { join } from 'node:path'

export function configDir() {
  return process.env.QODER_CONFIG_DIR || process.env.QODERCN_CONFIG_DIR || join(homedir(), '.qoder-cn')
}

export function stateDir() {
  return process.env.UC_HOST_STATE_DIR || join(configDir(), 'uc-host')
}

export function loadConfig() {
  const dir = stateDir()
  const file = process.env.UC_HOST_CONFIG || join(dir, 'config.json')
  let fromFile = {}
  if (existsSync(file)) {
    try {
      fromFile = JSON.parse(readFileSync(file, 'utf8'))
    } catch (e) {
      throw new Error(`配置文件解析失败：${file}（${e?.message || e}）`)
    }
  }
  return {
    agentId: process.env.UC_AGENT_ID || fromFile.agentId || 'qoder',
    hostName: process.env.UC_HOST_NAME || fromFile.hostName || 'qoder',
    consoleUrl: (process.env.UC_CONSOLE_URL || fromFile.consoleUrl || 'http://127.0.0.1:19395').replace(/\/+$/, ''),
    officeUrl: (process.env.UC_OFFICE_URL || fromFile.officeUrl || 'http://127.0.0.1:8787').replace(/\/+$/, ''),
    // 记忆库地址：显式配置优先；否则按 consoleUrl 的主机 + MEM3_PORT/默认 19391 推导。
    memoryUrl: (() => {
      const explicit = process.env.UC_MEMORY_URL || fromFile.memoryUrl
      if (explicit) return String(explicit).replace(/\/+$/, '')
      let host = '127.0.0.1'
      try { host = new URL(process.env.UC_CONSOLE_URL || fromFile.consoleUrl || 'http://127.0.0.1:19395').hostname } catch { /* 用默认 */ }
      const port = process.env.MEM3_PORT || fromFile.memoryPort || '19391'
      return `http://${host}:${port}`
    })(),
    dataRoot: process.env.UC_DATA_ROOT || fromFile.dataRoot || '',
    consoleMcpBin: process.env.UC_CONSOLE_MCP_BIN || fromFile.consoleMcpBin || '',
    consoleMcpEnv: fromFile.consoleMcpEnv || {},
    delivery: process.env.UC_DELIVERY || fromFile.delivery || 'queue-only',
    queueOnlyReason:
      process.env.UC_QUEUE_ONLY_REASON
      || fromFile.queueOnlyReason
      || '本宿主没有可供后台进程投递的会话入口：提醒已排队，等会话自己来读',
    leaseTtlMs: Number(fromFile.leaseTtlMs || 60000),
    configFile: file,
    stateDir: dir,
    sessionsDir: join(dir, 'sessions'),
    inboxDir: join(dir, 'inbox'),
    runtimeFile: join(dir, 'runtime.json'),
    hookLog: join(dir, 'hook-payloads.jsonl'),
  }
}

export function missingConfig(cfg) {
  const missing = []
  if (!cfg.dataRoot) missing.push('dataRoot')
  if (!cfg.consoleMcpBin) missing.push('consoleMcpBin')
  return missing
}

export function log(ev, fields) {
  process.stderr.write(`[uc-host] ${ev}${fields ? ' ' + JSON.stringify(fields) : ''}\n`)
}

export async function req(url, { method = 'GET', body, headers = {}, timeoutMs = 5000 } = {}) {
  try {
    const r = await fetch(url, {
      method,
      headers: { 'content-type': 'application/json', ...headers },
      body: body === undefined ? undefined : JSON.stringify(body),
      signal: AbortSignal.timeout(timeoutMs),
    })
    const data = await r.json().catch(() => null)
    return { ok: r.ok, status: r.status, data }
  } catch (e) {
    return { ok: false, status: 0, data: null, error: String(e?.message || e) }
  }
}

export function readInternalToken(dataRoot) {
  if (!dataRoot) return ''
  try {
    return readFileSync(join(dataRoot, 'control', 'internal.token'), 'utf8').trim()
  } catch {
    return ''
  }
}

export function jsonRes(res, code, obj) {
  const b = Buffer.from(JSON.stringify(obj), 'utf8')
  res.writeHead(code, { 'content-type': 'application/json; charset=utf-8', 'content-length': b.length })
  res.end(b)
}

export async function readBody(rq, limit = 64 * 1024) {
  const chunks = []
  let n = 0
  for await (const c of rq) {
    n += c.length
    if (n > limit) throw new Error('body too large')
    chunks.push(c)
  }
  return chunks.length ? JSON.parse(Buffer.concat(chunks).toString('utf8')) : {}
}
