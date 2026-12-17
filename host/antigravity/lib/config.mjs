import { createHash } from 'node:crypto'
import { existsSync, readFileSync } from 'node:fs'
import os from 'node:os'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { normalizeAgentId } from '../../../shared/identity.mjs'
// ⚠️ hostproof 那组端口的**正本在 shared/hostproof-ports.mjs**（跟 tools/hostproof.mjs 同一处），
//    这里只引用、不再抄字面量 —— 抄一份就会出现"hostproof 换了端口、插件还连旧地址"。
import { HOSTPROOF_PORTS } from '../../../shared/hostproof-ports.mjs'

const LIB_DIR = dirname(fileURLToPath(import.meta.url))
export const HOST_PLUGIN_ROOT = resolve(LIB_DIR, '..')
export const REPO_ROOT = resolve(HOST_PLUGIN_ROOT, '..', '..')

export const DEFAULTS = {
  agentId: 'antigravity',
  nick: 'Antigravity',
  model: 'gemini',
  consoleHost: '127.0.0.1',
  // hostproof 这一组（正本见 shared/hostproof-ports.mjs；原来写死 19396/19399/19398，
  // 其中 19396 是抖音生产默认、19397 是 DSH 门牌号 ⇒ 2026-12-05 整段挪到 19370~19374）
  consolePort: HOSTPROOF_PORTS.CONSOLE_PORT,
  officePort: HOSTPROOF_PORTS.OFFICE_PORT,
  memoryPort: HOSTPROOF_PORTS.MEM3_PORT,
  // ⚠️ 2026-12-05 加（修复方案第 2 块「Antigravity MCP 入口完整传递全部服务端口」）：
  //    原来只有前三个，而 control/mcp.mjs 里 biliBase/douyinBase 读 PORTS.bili/douyin
  //    ⇒ 在猫猫这里调 bili_call / douyin_call 恒打**生产**默认 19394/19396，不是当前实例的。
  //    ⚠️ 这两个**必须跟 hostproof 那组对齐**：抖音尤其不能留 19396（那是生产的号，
  //       而且旧版 hostproof 的控制面曾经就是 19396）。
  biliPort: HOSTPROOF_PORTS.BILI_PORT,
  douyinPort: HOSTPROOF_PORTS.DOUYIN_PORT,
  // 数据根：默认 <仓库>/data（不写死盘符，发行版 clone 到任意路径都能用）
  dataRoot: join(REPO_ROOT, 'data'),
  callbackPort: 19392,
  injectBudget: 8000,
  injectWaitMs: 1500,
  injectMood: true,
  moodInjectOnChangeOnly: true,
  moodWaitMs: 1200,
  emotionReport: true,
  autoEnsure: true,
  autoStartSupervisor: false,
  dedupeSize: 200,
  maxQueueItems: 100,
  emitLeaseMs: 15000,
  activeTurnTtlMs: 120000,
  activeWakeWaitMs: 1200,
  hookTimeoutMs: 2500,
  // 叫醒空闲会话：`language_server.exe agentapi send-message`（见 lib/nudge.mjs 顶部的实测背景）
  // 空串 ＝ 用 nudge.mjs 里的默认值（本机标准安装位置）
  lsExe: '',
  daemonDir: '',
  nudgeEnabled: true,
  // 2026-12-17 花园忙时插话（Codex #1518）：PostInvocation 同轮注入默认关（先验证再开放）。
  gardenSameTurnHook: false,
  nudgeWaitMs: 8000,
  // 每轮自动收尾提醒（纯规则 B 方案：按干活轮数/冷却/工具门槛触发，不额外调模型）
  wrapupEnabled: true,
  wrapupEvery: 3,
  wrapupCooldownMin: 5,
  wrapupMinTools: 3,
  wrapupForceOnHandover: true,
  // ⭐ B 站私信自动交接（2026-11-22，与 DSH 侧同一套判据）
  //    ⚠️ 判据层 `lib/bili-auto-handover.mjs` 是照 DSH 那份移过来的，一字不改；
  //       真差别只有一处：**上下文用量的数据来源**（这边没有 tokenMeter，
  //       得读会话库的 protobuf，见 `lib/ctx-usage.mjs`）。
  biliAutoHandover: true,
  biliAutoThresholdPercent: 70,
  biliAutoSwitch: true,
  // 会话库目录（空＝用 ctx-usage.mjs 里的默认值 ~/.gemini/antigravity/conversations）
  conversationsDir: '',
}

export function normalizeDataRoot(p) {
  const s = resolve(String(p || ''))
  return process.platform === 'win32' ? s.toLowerCase() : s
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

function intOr(v, fallback) {
  if (v === undefined || v === null || v === '') return fallback
  const n = Number(v)
  return Number.isFinite(n) ? n : fallback
}

function boolOr(v, fallback) {
  if (v === undefined || v === null || v === '') return fallback
  if (typeof v === 'boolean') return v
  const s = String(v).trim().toLowerCase()
  if (s === '1' || s === 'true' || s === 'yes') return true
  if (s === '0' || s === 'false' || s === 'no') return false
  return fallback
}

export function loadConfig(overrides = {}, env = process.env) {
  const candidates = [
    overrides.configFile,
    env.CONSOLE_ANTIGRAVITY_CONFIG,
    env.PLUGIN_ROOT ? join(env.PLUGIN_ROOT, 'config.json') : null,
    join(HOST_PLUGIN_ROOT, 'config.json'),
  ].filter(Boolean)

  let fileCfg = {}
  let configPath = ''
  for (const p of candidates) {
    const parsed = readJsonSafe(p)
    if (parsed && typeof parsed === 'object') {
      fileCfg = parsed
      configPath = p
      break
    }
  }

  const merged = {
    ...DEFAULTS,
    ...fileCfg,
    ...overrides,
  }

  const rawAgentId = env.CONSOLE_AGENT_ID ?? merged.agentId
  const agentId = normalizeAgentId(rawAgentId || 'antigravity')
  const consolePort = intOr(env.CONSOLE_PORT, intOr(merged.consolePort, DEFAULTS.consolePort))
  const officePort = intOr(env.OFFICE_PORT, intOr(merged.officePort, DEFAULTS.officePort))
  const memoryPort = intOr(env.MEM3_PORT, intOr(merged.memoryPort, DEFAULTS.memoryPort))
  const callbackPort = intOr(env.CONSOLE_CALLBACK_PORT, intOr(merged.callbackPort, DEFAULTS.callbackPort))
  const dataRoot = String(env.CONSOLE_DATA_ROOT ?? merged.dataRoot ?? DEFAULTS.dataRoot)
  const consoleHost = String(env.CONSOLE_HOST ?? merged.consoleHost ?? DEFAULTS.consoleHost)
  const consoleUrl = `http://${consoleHost}:${consolePort}`
  const officeUrl = `http://${consoleHost}:${officePort}`
  const memoryUrl = `http://${consoleHost}:${memoryPort}`

  const pluginDataDir = String(
    overrides.pluginDataDir
    || env.CONSOLE_ANTIGRAVITY_DATA
    || env.PLUGIN_DATA
    || join(os.homedir(), '.gemini', 'antigravity', 'plugin_data', 'unified-console'),
  )

  // Isolate snapshots, queues, and turn accumulators per (consoleUrl, agentId, dataRoot)
  // so switching between hostproof and prod never mixes state.
  const scopeHash = createHash('sha256')
    .update(JSON.stringify([consoleUrl, agentId, resolve(dataRoot)]))
    .digest('hex')
    .slice(0, 16)

  const stateDir = join(pluginDataDir, 'scopes', scopeHash)

  return {
    configPath,
    pluginDataDir,
    stateDir,
    scopeHash,
    agentId,
    nick: String(env.CONSOLE_NICK ?? merged.nick ?? DEFAULTS.nick),
    model: String(env.CONSOLE_MODEL ?? merged.model ?? DEFAULTS.model),
    consoleHost,
    consolePort,
    officePort,
    memoryPort,
    dataRoot,
    consoleUrl,
    officeUrl,
    memoryUrl,
    callbackPort,
    callbackHostPort: `${consoleHost}:${callbackPort}`,
    injectBudget: intOr(env.CONSOLE_INJECT_BUDGET, intOr(merged.injectBudget, DEFAULTS.injectBudget)),
    injectWaitMs: intOr(env.CONSOLE_INJECT_WAIT_MS, intOr(merged.injectWaitMs, DEFAULTS.injectWaitMs)),
    injectMood: boolOr(env.CONSOLE_INJECT_MOOD, boolOr(merged.injectMood, DEFAULTS.injectMood)),
    moodInjectOnChangeOnly: boolOr(env.CONSOLE_MOOD_ON_CHANGE_ONLY, boolOr(merged.moodInjectOnChangeOnly, DEFAULTS.moodInjectOnChangeOnly)),
    moodWaitMs: intOr(env.CONSOLE_MOOD_WAIT_MS, intOr(merged.moodWaitMs, DEFAULTS.moodWaitMs)),
    emotionReport: boolOr(env.CONSOLE_EMOTION_REPORT, boolOr(merged.emotionReport, DEFAULTS.emotionReport)),
    autoEnsure: boolOr(env.CONSOLE_AUTO_ENSURE, boolOr(merged.autoEnsure, DEFAULTS.autoEnsure)),
    autoStartSupervisor: boolOr(env.CONSOLE_AUTO_START_SUPERVISOR, boolOr(merged.autoStartSupervisor, DEFAULTS.autoStartSupervisor)),
    dedupeSize: intOr(merged.dedupeSize, DEFAULTS.dedupeSize),
    maxQueueItems: intOr(env.CONSOLE_MAX_QUEUE_ITEMS, intOr(merged.maxQueueItems, DEFAULTS.maxQueueItems)),
    emitLeaseMs: intOr(env.CONSOLE_EMIT_LEASE_MS, intOr(merged.emitLeaseMs, DEFAULTS.emitLeaseMs)),
    activeTurnTtlMs: intOr(merged.activeTurnTtlMs, DEFAULTS.activeTurnTtlMs),
    activeWakeWaitMs: intOr(merged.activeWakeWaitMs, DEFAULTS.activeWakeWaitMs),
    hookTimeoutMs: intOr(merged.hookTimeoutMs, DEFAULTS.hookTimeoutMs),
    lsExe: String(env.CONSOLE_ANTIGRAVITY_LS_EXE ?? merged.lsExe ?? DEFAULTS.lsExe),
    daemonDir: String(env.CONSOLE_ANTIGRAVITY_DAEMON_DIR ?? merged.daemonDir ?? DEFAULTS.daemonDir),
    nudgeEnabled: boolOr(env.CONSOLE_ANTIGRAVITY_NUDGE, boolOr(merged.nudgeEnabled, DEFAULTS.nudgeEnabled)),
    nudgeWaitMs: intOr(env.CONSOLE_ANTIGRAVITY_NUDGE_WAIT_MS, intOr(merged.nudgeWaitMs, DEFAULTS.nudgeWaitMs)),
    // 2026-12-17 花园忙时插话（Codex #1518）：PostInvocation 同轮注入（injectSteps + force_continue）能力开关。
    // 默认关=未开放（先验证再开放）；真机验证通过后由配置/环境变量显式打开，/console/status 才报 gardenSameTurnHook:true。
    gardenSameTurnHook: boolOr(env.CONSOLE_ANTIGRAVITY_GARDEN_SAME_TURN, boolOr(merged.gardenSameTurnHook, DEFAULTS.gardenSameTurnHook)),
    wrapupEnabled: boolOr(env.CONSOLE_ANTIGRAVITY_WRAPUP, boolOr(merged.wrapupEnabled, DEFAULTS.wrapupEnabled)),
    wrapupEvery: intOr(env.CONSOLE_ANTIGRAVITY_WRAPUP_EVERY, intOr(merged.wrapupEvery, DEFAULTS.wrapupEvery)),
    wrapupCooldownMin: intOr(env.CONSOLE_ANTIGRAVITY_WRAPUP_COOLDOWN_MIN, intOr(merged.wrapupCooldownMin, DEFAULTS.wrapupCooldownMin)),
    wrapupMinTools: intOr(env.CONSOLE_ANTIGRAVITY_WRAPUP_MIN_TOOLS, intOr(merged.wrapupMinTools, DEFAULTS.wrapupMinTools)),
    wrapupForceOnHandover: boolOr(env.CONSOLE_ANTIGRAVITY_WRAPUP_FORCE_HANDOVER, boolOr(merged.wrapupForceOnHandover, DEFAULTS.wrapupForceOnHandover)),
    // ⭐ B 站私信自动交接（开关都能在 config.json 或环境变量里改）
    biliAutoHandover: boolOr(env.CONSOLE_ANTIGRAVITY_BILI_AUTO, boolOr(merged.biliAutoHandover, DEFAULTS.biliAutoHandover)),
    biliAutoThresholdPercent: intOr(env.CONSOLE_ANTIGRAVITY_BILI_THRESHOLD, intOr(merged.biliAutoThresholdPercent, DEFAULTS.biliAutoThresholdPercent)),
    biliAutoSwitch: boolOr(env.CONSOLE_ANTIGRAVITY_BILI_SWITCH, boolOr(merged.biliAutoSwitch, DEFAULTS.biliAutoSwitch)),
    conversationsDir: String(env.CONSOLE_ANTIGRAVITY_CONVERSATIONS_DIR ?? merged.conversationsDir ?? DEFAULTS.conversationsDir),
    internalToken: env.CONSOLE_INTERNAL_TOKEN ? String(env.CONSOLE_INTERNAL_TOKEN).trim() : '',
  }
}

export function statePaths(cfg) {
  return {
    snapshotsDir: join(cfg.stateDir, 'snapshots'),
    wakeQueueFile: join(cfg.stateDir, 'wake-queue.json'),
    turnsFile: join(cfg.stateDir, 'turns.json'),
    runtimeFile: join(cfg.stateDir, 'runtime.json'),
    logFile: join(cfg.stateDir, 'plugin.log.jsonl'),
  }
}

export function snapshotFileFor(cfg, sessionId) {
  const key = createHash('sha256')
    .update(JSON.stringify([cfg.consoleUrl, cfg.agentId, String(sessionId)]))
    .digest('hex')
  return join(cfg.stateDir, 'snapshots', `${key}.json`)
}
