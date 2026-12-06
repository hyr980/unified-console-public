// 受管 douyin-open-cli.exe 执行器（零第三方依赖）
//
// 关键约束（均经实测与官方文档核实）：
//   1. 受管优先：优先用 DOUYIN_CLI_BIN → <DOUYIN_DATA_DIR>/bin/douyin-open-cli.exe → %LOCALAPPDATA%\douyin-open-cli\bin\douyin-open-cli.exe。
//   2. 配置隔离：固定传 DOUYIN_OPEN_CLI_CONFIG_DIR=<DOUYIN_DATA_DIR>/config；
//      凭据默认走 Windows 注册表 + DPAPI（不落明文文件），除非显式设置了 DOUYIN_OPEN_CLI_AUTH_DIR。
//   3. 直连网络：默认清掉 HTTP_PROXY/HTTPS_PROXY/ALL_PROXY（实测走本机代理会连不上 open.douyin.com）。
//   4. 复杂 JSON：统一写无 BOM UTF-8 临时文件并用 `--data @<file>` 传入，执行完即删。
//   5. 串行锁：auth login --complete 按官方文档要求禁止并发轮询，这里提供进程内互斥锁。

import { execFile } from 'node:child_process'
import { existsSync, mkdirSync, writeFileSync, unlinkSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { randomBytes } from 'node:crypto'

let cachedVersion = null
let cachedBinPath = null
let lastQrPath = null
let lastQrExpiresAt = null
let completeInFlight = null

export function resolveCliBinary(dataDir) {
  const candidates = []
  if (process.env.DOUYIN_CLI_BIN) candidates.push(resolve(process.env.DOUYIN_CLI_BIN))
  if (dataDir) candidates.push(join(dataDir, 'bin', 'douyin-open-cli.exe'))
  if (process.env.LOCALAPPDATA) {
    candidates.push(join(process.env.LOCALAPPDATA, 'douyin-open-cli', 'bin', 'douyin-open-cli.exe'))
  }
  for (const p of candidates) {
    if (p && existsSync(p)) return p
  }
  return null
}

export function buildCliEnv(dataDir) {
  const env = { ...process.env }
  if (process.env.DOUYIN_CLI_KEEP_PROXY !== '1') {
    for (const k of ['HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'http_proxy', 'https_proxy', 'all_proxy']) {
      delete env[k]
    }
  }
  if (dataDir) {
    const cfgDir = join(dataDir, 'config')
    mkdirSync(cfgDir, { recursive: true })
    env.DOUYIN_OPEN_CLI_CONFIG_DIR = cfgDir
  }
  return env
}

/** 后台异步预热 CLI 版本（不阻塞 /health 800ms 探测） */
export async function refreshCliVersion(dataDir) {
  const bin = resolveCliBinary(dataDir)
  if (!bin) {
    cachedBinPath = null
    cachedVersion = null
    return null
  }
  const res = await execRaw(bin, ['--version'], buildCliEnv(dataDir), 30000)
  const m = String(res.stdout || '').match(/(\d+\.\d+\.\d+[^\s]*)/)
  cachedBinPath = bin
  cachedVersion = m ? m[1] : null
  return cachedVersion
}

/** 轻量探测 CLI 状态（零阻塞，专供 /health 秒回） */
export function probeCliInfo(dataDir) {
  const bin = resolveCliBinary(dataDir)
  if (!bin) {
    cachedBinPath = null
    cachedVersion = null
    return { installed: false, path: null, version: null }
  }
  if (cachedBinPath !== bin) {
    cachedBinPath = bin
    cachedVersion = null
    refreshCliVersion(dataDir).catch(() => {})
  }
  return { installed: true, path: bin, version: cachedVersion }
}

function execRaw(bin, args, env, timeoutMs = 45000) {
  return new Promise((resolvePromise) => {
    execFile(
      bin,
      args,
      {
        env,
        timeout: timeoutMs,
        maxBuffer: 20 * 1024 * 1024,
        windowsHide: true,
      },
      (err, stdout, stderr) => {
        const code = err && typeof err.code === 'number' ? err.code : (err ? 1 : 0)
        resolvePromise({
          code,
          killed: Boolean(err && err.killed),
          signal: err ? err.signal || null : null,
          errorMessage: err ? String(err.message || err) : null,
          stdout: String(stdout || ''),
          stderr: String(stderr || ''),
        })
      },
    )
  })
}

/**
 * 执行 douyin-open-cli 命令并解析 JSON 输出。
 *
 * @param {string} dataDir
 * @param {string[]} args 子命令与参数（不含可执行文件路径）
 * @param {{ data?: object|string, timeoutMs?: number }} [opts]
 */
export async function runCli(dataDir, args, opts = {}) {
  const bin = resolveCliBinary(dataDir)
  if (!bin) {
    return {
      ok: false,
      code: 'cli-missing',
      error: `未找到 douyin-open-cli.exe（请放到 ${join(dataDir, 'bin', 'douyin-open-cli.exe')} 或设置 DOUYIN_CLI_BIN）`,
    }
  }

  const finalArgs = [...args]
  let tmpFile = null
  if (opts.data !== undefined && opts.data !== null) {
    const tmpDir = join(dataDir, 'tmp')
    mkdirSync(tmpDir, { recursive: true })
    tmpFile = join(tmpDir, `req-${Date.now()}-${randomBytes(4).toString('hex')}.json`)
    const payload = typeof opts.data === 'string' ? opts.data : JSON.stringify(opts.data)
    // 无 BOM UTF-8
    writeFileSync(tmpFile, payload, 'utf8')
    finalArgs.push('--data', `@${tmpFile}`)
  }

  try {
    const started = Date.now()
    const raw = await execRaw(bin, finalArgs, buildCliEnv(dataDir), opts.timeoutMs || 60000)
    const tookMs = Date.now() - started

    let parsed = null
    const trimmed = raw.stdout.trim()
    if (trimmed) {
      try {
        parsed = JSON.parse(trimmed)
      } catch {
        // 某些命令（如 --version / --help）不是 JSON，原样保留文本
      }
    }

    if (parsed && typeof parsed === 'object') {
      // 记录最近一次扫码二维码路径，供 /api/qr 给桌面端渲染
      const qr = parsed?.data?.qr_image_path
      if (typeof qr === 'string' && qr.toLowerCase().endsWith('.png') && existsSync(qr)) {
        lastQrPath = qr
        lastQrExpiresAt = parsed?.data?.expires_at || null
      }
      return {
        ...parsed,
        _cli: {
          exitCode: raw.code,
          tookMs,
          stderr: raw.stderr.trim() || undefined,
        },
      }
    }

    if (raw.code === 0) {
      return {
        ok: true,
        text: trimmed,
        _cli: { exitCode: 0, tookMs, stderr: raw.stderr.trim() || undefined },
      }
    }

    return {
      ok: false,
      code: raw.killed ? 'cli-timeout' : 'cli-failed',
      error: raw.stderr.trim() || raw.errorMessage || `CLI 退出码 ${raw.code}`,
      stdout: trimmed || undefined,
      _cli: { exitCode: raw.code, tookMs },
    }
  } finally {
    if (tmpFile) {
      try { unlinkSync(tmpFile) } catch { /* 清理失败不影响业务返回 */ }
    }
  }
}

/** 串行执行 auth login --complete，避免多 Agent 并发轮询 */
export async function runAuthCompleteSerial(dataDir, opts = {}) {
  if (completeInFlight) {
    return { ok: false, code: 'busy', error: '已有 auth login --complete 正在轮询，请稍后重试' }
  }
  completeInFlight = runCli(dataDir, ['auth', 'login', '--complete'], opts)
  try {
    return await completeInFlight
  } finally {
    completeInFlight = null
  }
}

export function getLastQr() {
  if (!lastQrPath || !existsSync(lastQrPath)) return null
  return { path: lastQrPath, expiresAt: lastQrExpiresAt }
}

/** 将简单参数对象按声明表转为 CLI flag 数组 */
export function appendFlags(args, body, spec) {
  for (const [key, flag] of Object.entries(spec)) {
    const val = body?.[key]
    if (val === undefined || val === null || val === '') continue
    if (typeof val === 'boolean') {
      if (val) args.push(flag)
    } else {
      args.push(flag, String(val))
    }
  }
}
