/**
 * Codex 宿主的配置。
 *
 * 与 Antigravity 那份（`host/antigravity/lib/config.mjs`）的差别：
 *   - 这里**没有** scopeHash 隔离：Codex 宿主只有一套生产口径，没有 hostproof/prod 两套要分；
 *   - 多了 `codexExe` / `codexHome` / `historyDb` —— 叫醒靠跑 `codex queue` 并查会话历史核实。
 *
 * 端口：19393（19392 被 Antigravity 占着、19394 空着但其一备用）。
 */
import { execFileSync } from 'node:child_process'
import { existsSync, readFileSync, readdirSync, statSync } from 'node:fs'
import { homedir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { memberRecallEnabled } from '../../../shared/recall-host-settings.mjs'

const LIB_DIR = dirname(fileURLToPath(import.meta.url))
export const HOST_ROOT = resolve(LIB_DIR, '..')
/** 仓库根：host/codex/lib → host/codex → host → 仓库根 */
export const REPO_ROOT = resolve(HOST_ROOT, '..', '..')

/**
 * 数据根默认值：`<仓库>/local/data`。
 * ⚠️ 不写死盘符 —— 发行版会被 clone 到任意路径，用相对仓库位置推导才可移植。
 */
const DEFAULT_DATA_ROOT = join(REPO_ROOT, 'local', 'data')
/**
 * Codex CLI 可执行文件的默认探测位置（按优先级）。
 * 用户自定义安装时用 `CODEX_EXE` 环境变量或 config.json 的 `codexExe` 覆盖。
 */
const CODEX_EXE_CANDIDATES = [
  process.platform === 'win32'
    ? join(process.env.LOCALAPPDATA || join(homedir(), 'AppData', 'Local'), 'OpenAI', 'Codex', 'bin')
    : null,
]

let cachedAutoCodexExe = null

function isProxyLauncher(p) {
  return basename(String(p || '')).toLowerCase().includes('uc-codex-proxy-launcher')
}

function findWindowsStoreCodexExe() {
  if (process.platform !== 'win32') return ''
  try {
    const loc = execFileSync(
      'powershell.exe',
      [
        '-NoProfile',
        '-NonInteractive',
        '-Command',
        '(Get-AppxPackage -Name OpenAI.Codex -ErrorAction SilentlyContinue | Sort-Object Version -Descending | Select-Object -First 1).InstallLocation',
      ],
      { encoding: 'utf8', timeout: 4000, windowsHide: true },
    ).trim()
    if (loc) {
      const exe = join(loc, 'app', 'resources', 'codex.exe')
      if (existsSync(exe)) return exe
    }
  } catch { /* ignore */ }
  return ''
}

function findCodexExeInPath(env = process.env) {
  const raw = String(env.PATH || env.Path || '')
  if (!raw) return ''
  const sep = process.platform === 'win32' ? ';' : ':'
  const names = process.platform === 'win32' ? ['codex.exe', 'codex.cmd'] : ['codex']
  for (const dir of raw.split(sep)) {
    const trimmed = dir.trim().replace(/^"|"$/g, '')
    if (!trimmed) continue
    for (const name of names) {
      const full = join(trimmed, name)
      if (!isProxyLauncher(full) && existsSync(full)) return full
    }
  }
  return ''
}

/**
 * 自动探测真实的官方 `codex` CLI 可执行文件（排除旧代理启动器）：
 *   1) Windows Store 安装包（与正在运行的 Codex Desktop 同版本）；
 *   2) %LOCALAPPDATA%\OpenAI\Codex\bin（含一级哈希子目录，按 mtime 取最新）；
 *   3) PATH 中可找到的 codex(.exe)。
 */
export function findCodexExe(env = process.env) {
  if (cachedAutoCodexExe !== null && existsSync(cachedAutoCodexExe)) return cachedAutoCodexExe

  const storeExe = findWindowsStoreCodexExe()
  if (storeExe) {
    cachedAutoCodexExe = storeExe
    return storeExe
  }

  const hits = []
  for (const dir of CODEX_EXE_CANDIDATES) {
    if (!dir || !existsSync(dir)) continue
    const binName = process.platform === 'win32' ? 'codex.exe' : 'codex'
    const direct = join(dir, binName)
    if (existsSync(direct) && !isProxyLauncher(direct)) {
      hits.push({ path: direct, mtime: statSync(direct, { throwIfNoEntry: false })?.mtimeMs || 0 })
    }
    try {
      for (const name of readdirSync(dir)) {
        const nested = join(dir, name, binName)
        if (existsSync(nested) && !isProxyLauncher(nested)) {
          hits.push({ path: nested, mtime: statSync(nested, { throwIfNoEntry: false })?.mtimeMs || 0 })
        }
      }
    } catch { /* 目录读不到就当没有 */ }
  }
  if (hits.length > 0) {
    hits.sort((a, b) => b.mtime - a.mtime)
    cachedAutoCodexExe = hits[0].path
    return hits[0].path
  }

  const fromPath = findCodexExeInPath(env)
  if (fromPath) {
    cachedAutoCodexExe = fromPath
    return fromPath
  }
  return ''
}

export const DEFAULTS = {
  agentId: 'codex',
  nick: 'Codex',
  model: '',
  consoleHost: '127.0.0.1',
  consolePort: 19395,
  officePort: 8787,
  memoryPort: 19391,
  // ⚠️ 2026-12-05 加（修复方案第 2 块「MCP 入口完整传递全部服务端口」）：
  //    原来这里只有前三个端口，而 control/mcp.mjs 里 biliBase/douyinBase 也读
  //    PORTS.bili / PORTS.douyin ⇒ 在 Codex 里调 bili_call / douyin_call 恒打默认
  //    19394/19396，不是当前这套实例的（开发实例会误打生产）。
  // 媒体模块单一服务（console-media），取代原 bili/douyin 两端口
  mediaPort: 19394,
  dataRoot: DEFAULT_DATA_ROOT,
  callbackHost: '127.0.0.1',
  callbackPort: 19393,
  // 空串 ＝ 运行时按 CODEX_EXE 环境变量 → 本字段 → 自动探测 的顺序解析（见 findCodexExe）
  codexExe: '',
  // 空串 ＝ 用 CODEX_HOME 环境变量或默认 ~/.codex
  codexHome: '',
  // 排队后等多久去会话历史里核实"真的落地了"
  //
  // ⚠️ 这个数必须跟办公室的 `pushTimeoutMs` 配套，而且**必须比它小**：
  //    · 办公室那头 2026-11-18 已从 3000 提到 **8000**（`backend/office/bridge.js`）；
  //    · 我这边原来写 2200 —— 办公室等得起，**是我自己先放弃了**，
  //      回执里那句"没在会话历史里看到它落地"其实是本端点的窗口到了，不是办公室掐断的。
  //      实测 23:10 那条 seq 14 就是这么又记成 silent 的（办公室其实等到并收下了回执）。
  //    · 真实耗时：`codex queue` 约 300ms，桌面端消费到落地约 3～3.5 秒（最慢见过 3.5s）。
  //      ⇒ 给 **6000**：比最慢的实测还留 2.5 秒余量，仍比办公室的 8000 小 2 秒，
  //        保证"本端点先给结论、办公室再判超时"这个顺序不倒。
  //    ⚠️ 若将来改办公室那个数，这里要跟着改；`tools/test-push-timeout.mjs` 压的是办公室那侧，
  //       这一侧的配套关系靠这段注释和 `host/codex/README.md` 的回执表约束。
  verifyWaitMs: 6000,
  queueTimeoutMs: 20000,
  biliAutoHandover: true,
  biliAutoThresholdPercent: 70,
  biliAutoSwitch: true,
  // 子代理提示词过滤：默认开启，跳过子代理的 UC 记忆/情绪/召回/提醒注入
  subagentPromptFilter: true,
  // 2026-12-23 对话记忆升级：原生 rollout.jsonl 增量白名单采集开关（默认关）
  transcriptIngestEnabled: false,
  // Phase 3A 统一记忆召回（被动唤起，默认关；可通过 CONSOLE_UNIFIED_RECALL=1|true 开启）
  unifiedRecallEnabled: false,
}

function readJsonSafe(file) {
  try {
    if (!file || !existsSync(file)) return null
    const raw = readFileSync(file, 'utf8')
    if (!raw.trim()) return null
    return JSON.parse(raw)
  } catch {
    return null
  }
}

function intOr(v, fb) {
  if (v === undefined || v === null || v === '') return fb
  const n = Number(v)
  return Number.isFinite(n) ? n : fb
}

/**
 * ⭐ 从 Codex 自己的 `config.toml` 里读它当前在用的模型名。
 *
 * ⚠️⚠️ 为什么要有这一步（2026-11-20 实撞）：
 *    `config.json` 里 `model` 是空串 ⇒ 一路原样报给控制面
 *    （`wake-endpoint.mjs` 的 `registerWithConsole`：`model: cfg.model || ''`）
 *    ⇒ `console_list_agents` 里 codex 那张卡 `model` 永远是 `""`，看着像"它没有模型"。
 *    而真值就在它自己的 `config.toml`（`model = "gpt-6.2-sol"`）。
 *
 * ⚠️ 为什么不直接把模型名写进 `config.json`：**它会变**（换模型是常事），
 *    写死一份就等于造了第二个正本，两份必然漂。这里每次现读，唯一的正本仍是
 *    Codex 自己的配置文件。
 *
 * ⚠️ 为什么只认 `[顶层]` 的 `model =`：toml 里 `model` 这个键在别处也可能出现
 *    （插件段、`[mcp_servers.x.env]` 里的模型名）。只取第一个 `[section]` 之前的赋值，
 *    那才是全局默认模型。
 *
 * @param {string} codexHome Codex 的数据根（`CODEX_HOME`），`config.toml` 在它下面
 * @returns {string} 读不到就是空串（不抛，调用方照常走"没有模型名"）
 */
function readCodexModelFromToml(codexHome) {
  try {
    const file = join(codexHome, 'config.toml')
    if (!codexHome || !existsSync(file)) return ''
    const raw = readFileSync(file, 'utf8')
    for (const line of raw.split(/\r?\n/)) {
      const t = line.trim()
      if (!t || t.startsWith('#')) continue
      // 碰到第一个 [section] 就停：那之后的 model 属于某个段落，不是全局默认
      if (t.startsWith('[')) break
      const m = /^model\s*=\s*(.+)$/.exec(t)
      if (!m) continue
      // 去掉 toml 的引号（单引号/双引号都认）
      const v = m[1].trim().replace(/^["']|["']$/g, '').trim()
      if (v) return v
    }
  } catch { /* 读不到就当没有：这只是"顺带补一格元数据" */ }
  return ''
}

export function loadConfig(overrides = {}, env = process.env) {
  const fileCfg = readJsonSafe(env.CONSOLE_CODEX_CONFIG || join(HOST_ROOT, 'config.json')) || {}
  const m = { ...DEFAULTS, ...fileCfg, ...overrides }

  const consoleHost = String(env.CONSOLE_HOST ?? m.consoleHost ?? DEFAULTS.consoleHost)
  const consolePort = intOr(env.CONSOLE_PORT, intOr(m.consolePort, DEFAULTS.consolePort))
  const memoryPort = intOr(env.MEM3_PORT, intOr(m.memoryPort, DEFAULTS.memoryPort))
  const dataRoot = String(env.CONSOLE_DATA_ROOT ?? m.dataRoot ?? DEFAULTS.dataRoot)
  // codexHome：环境变量 → config → 默认 ~/.codex（不写死用户目录）
  const codexHome = String(env.CODEX_HOME || m.codexHome || join(homedir(), '.codex'))
  // codexExe：环境变量 → config → 自动探测（跳过旧代理启动器）
  const explicitRaw = String(env.CODEX_EXE || env.CODEX_APP_RUNTIME_CLI_PATH || m.codexExe || '').trim()
  const codexExeExplicit = explicitRaw && !isProxyLauncher(explicitRaw) ? explicitRaw : ''
  const codexExe = codexExeExplicit || findCodexExe(env)

  // ⭐ model 的优先级：config.json 显式写了就用它；否则现读 Codex 自己的 config.toml。
  //    ⚠️ 为什么"显式写了优先"：让 `config.json` 能压过自动探到的值（联调/测试要能锁死）。
  //    空串视为"没写"—— 那正是本机当前的状态。
  const modelFromFile = typeof m.model === 'string' ? m.model.trim() : ''
  const model = modelFromFile || readCodexModelFromToml(codexHome)

  return {
    agentId: String(env.CONSOLE_AGENT_ID ?? m.agentId ?? DEFAULTS.agentId),
    nick: String(m.nick ?? DEFAULTS.nick),
    model,
    consoleHost,
    consolePort,
    consoleUrl: `http://${consoleHost}:${consolePort}`,
    officePort: intOr(env.OFFICE_PORT, intOr(m.officePort, DEFAULTS.officePort)),
    memoryPort,
    memoryUrl: `http://${consoleHost}:${memoryPort}`,
    mediaPort: intOr(env.MEDIA_PORT, intOr(m.mediaPort, DEFAULTS.mediaPort)),
    dataRoot,
    callbackHost: String(env.CONSOLE_CALLBACK_HOST ?? m.callbackHost ?? DEFAULTS.callbackHost),
    callbackPort: intOr(env.CONSOLE_CALLBACK_PORT, intOr(m.callbackPort, DEFAULTS.callbackPort)),
    codexExe,
    codexHome,
    historyDb: String(m.historyDb || join(codexHome, 'thread_history_1.sqlite')),
    // 状态目录：runtime.json 放这里（跟 Antigravity 一样，放插件数据区而不是仓库）
    stateDir: String(env.CONSOLE_CODEX_STATE_DIR || m.stateDir || join(codexHome, 'unified-console-state')),
    // 已知会话（启动时补登记；办公室绑定只能指向登记过的会话）
    knownSessions: Array.isArray(m.knownSessions) ? m.knownSessions.map(String) : [],
    verifyWaitMs: intOr(env.CONSOLE_CODEX_VERIFY_WAIT_MS, intOr(m.verifyWaitMs, DEFAULTS.verifyWaitMs)),
    queueTimeoutMs: intOr(m.queueTimeoutMs, DEFAULTS.queueTimeoutMs),
    biliAutoHandover: m.biliAutoHandover !== false,
    biliAutoThresholdPercent: intOr(m.biliAutoThresholdPercent, DEFAULTS.biliAutoThresholdPercent),
    biliAutoSwitch: m.biliAutoSwitch !== false,
    subagentPromptFilter: env.CONSOLE_SUBAGENT_PROMPT_FILTER !== undefined && env.CONSOLE_SUBAGENT_PROMPT_FILTER !== ''
      ? !/^(0|false|no)$/i.test(String(env.CONSOLE_SUBAGENT_PROMPT_FILTER).trim())
      : m.subagentPromptFilter !== false,
    transcriptIngestEnabled: m.transcriptIngestEnabled === true || env.CONSOLE_CODEX_TRANSCRIPT_INGEST === '1',
    unifiedRecallEnabled: memberRecallEnabled(dataRoot, String(env.CONSOLE_AGENT_ID ?? m.agentId ?? DEFAULTS.agentId),
      env.CONSOLE_UNIFIED_RECALL !== undefined && env.CONSOLE_UNIFIED_RECALL !== ''
        ? /^(1|true)$/i.test(String(env.CONSOLE_UNIFIED_RECALL).trim())
        : m.unifiedRecallEnabled === true),
  }
}
