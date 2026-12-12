// 统一的环境解析：端口、数据根、各服务的落点。
//
// ⚠️ 为什么单独一个文件：4.0 起要同时存在「生产实例」和「开发实例」，
//    两边端口和数据目录都必须能一起改、且**只有一处正本**。
//    散在各个文件里写 `process.env.X || 8787`，改一次要搜五个地方，必然漏。
//
// 约定：
//   · 所有端口只绑 127.0.0.1（本机回环，不对外）。
//   · 数据根用 CONSOLE_DATA_ROOT 覆盖；不给就用仓库下 data/（已 gitignore）。
//   · 开发实例由 tools/dev.mjs 统一注入 CONSOLE_DATA_ROOT=…/.dev/data 与 OFFICE_PORT/MEM3_PORT。

import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { randomBytes } from 'node:crypto'
import { existsSync, readFileSync, writeFileSync, mkdirSync } from 'node:fs'

const HERE = dirname(fileURLToPath(import.meta.url))
/** 仓库根 —— 所有相对路径都从它算，不写死盘符 */
export const REPO_ROOT = resolve(HERE, '..')

/**
 * 数据根：一切可变数据（库、账本、日志、注册表）都在它下面。
 *
 * ⚠️ 2026-12-12 审查（M3）：开发仓库场景原来回退到 `REPO_ROOT/data`，
 *    而 Rust 后端（`console-shared/src/env.rs`）与桌面端（`lib.rs`）都已统一
 *    用 `local/data`。三处口径不一致时，插件读的库和界面看到的库不是同一个。
 *
 *    现在统一：
 *      1. `CONSOLE_DATA_ROOT` 显式指定，最高优先
 *      2. 发行形态（`.uc-portable` 标记 / 有后端的 bin/ / host/ 或 tools/）⇒ `<根>/local/data`
 *      3. 其余（开发仓库）⇒ `<仓库>/local/data`
 *      4. 只有旧布局真的存在于 `data/` 且没有 `local/data` 时，才回退旧路径（兼容）
 */
function resolveDataRoot() {
  if (process.env.CONSOLE_DATA_ROOT) {
    return resolve(process.env.CONSOLE_DATA_ROOT)
  }
  const supervisor = process.platform === 'win32' ? 'console-supervisor.exe' : 'console-supervisor'
  const looksInstalled =
    existsSync(join(REPO_ROOT, '.uc-portable')) ||
    existsSync(join(REPO_ROOT, 'bin', supervisor)) ||
    existsSync(join(REPO_ROOT, 'host')) ||
    existsSync(join(REPO_ROOT, 'tools', 'install-host-plugin.mjs'))
  const localData = join(REPO_ROOT, 'local', 'data')
  if (looksInstalled || existsSync(localData)) {
    return localData
  }
  // 旧仓库布局兼容：local/data 还没有、但旧 data/ 已经存在（有历史数据，别让用户丢库）
  const legacy = join(REPO_ROOT, 'data')
  if (existsSync(legacy)) return legacy
  return localData
}

export const DATA_ROOT = resolveDataRoot()

/** 控制面（托管进程）本身的目录 */
export const CONTROL_DATA = join(DATA_ROOT, 'control')
/** 两个后端各自的数据目录 —— 宿主侧不碰，由后端独占 */
export const OFFICE_DATA = join(DATA_ROOT, 'office')
export const MEMORY_DATA = join(DATA_ROOT, 'memory')

export const PORTS = {
  /** 控制面：托管进程自己，也是单实例互斥的载体（见 supervisor/index.mjs） */
  control: Number(process.env.CONSOLE_PORT || 19395),
  /** 办公室后端 */
  office: Number(process.env.OFFICE_PORT || 8787),
  /** 记忆库后端 */
  memory: Number(process.env.MEM3_PORT || 19391),
  /** B 站后端（2026-11-20 加；19394 实测空闲） */
  bili: Number(process.env.BILI_PORT || 19394),
  /** 抖音后端（2026-12-04 加；19396 实测空闲） */
  douyin: Number(process.env.DOUYIN_PORT || 19396),
}

export const HOST = '127.0.0.1'

/** 探测某个服务身份用：/health 回的 service 字段必须是它，否则算「打错靶子」 */
export const SERVICE_IDS = {
  office: 'office-bridge',
  memory: 'memory3',
  bili: 'bili',
  douyin: 'douyin',
}

/** 后端代码位置（相对仓库） */
export const BACKEND = {
  office: join(REPO_ROOT, 'backend', 'office', 'server.js'),
  memory: join(REPO_ROOT, 'backend', 'memory', 'service', 'index.mjs'),
  bili: join(REPO_ROOT, 'backend', 'bili', 'server.mjs'),
  douyin: join(REPO_ROOT, 'backend', 'douyin', 'server.mjs'),
}

/** 4.0 的生产与开发实例共享这份本地模型资产。 */
export const MEMORY_MODELS_ROOT = process.env.MEM3_MODELS_ROOT
  || join(REPO_ROOT, 'backend', 'memory', 'models')
export const MEMORY_MODEL = process.env.MEM3_MODEL
  || join(MEMORY_MODELS_ROOT, 'bge-small-zh-v1.5')

export function baseUrl(service) {
  return `http://${HOST}:${PORTS[service]}`
}

// ─────────────── 内部凭条（控制面 → 后端的"我是经控制面来的"） ───────────────
//
// ⚠️ 它解决的具体问题（2026-11-17 用户定：「现在新的都是 agent 来连统一控制台的 mcp
//    服务器，那不管怎么样都要能连上，不能说不让连」）：
//    办公室原来有一道门 —— **成员必须先挂 SSE 连接（`/api/alive`）才能调工具**。
//    3.0 时代接入端只有办公室插件一种，它确实挂流，所以这道门看着成立。
//    4.0 改成 agent 一律经**统一 MCP**（stdio 进程）进来，而 stdio 进程**从不挂 SSE**
//    ⇒ 新架构下每个 agent 调第一个工具就被拒，架构 §7「Agent 通过控制台 MCP 调用业务工具」
//    整条是死路（实测：`office_members` 直接回「没连着就不能调工具」）。
//    ⚠️ 而且这道门**拦不住真正想绕的人**：本机任何进程都能 POST `/api/alive` 挂一条连接
//    ⇒ 它挡的不是"外人"，只是"没用插件的老实人"。
//
// ⇒ 改法：控制面启动时生成一次性凭条，**只给两个内部进程**（MCP、后端）：
//    · 控制面写 `control/internal.token`（MCP 读它）；
//    · 后端经环境变量拿（不读文件）；
//    · 带对凭条的调用 = **经控制面进来的**，不受"挂流"那道门约束；
//      身份仍由 `CONSOLE_AGENT_ID` 决定，**不接受工具参数里自己报 id**。
//    ⚠️ 老路（办公室插件挂 SSE）**原样保留** —— 两种接入并存，谁也别挡谁。
//
// ⚠️ 诚实说清边界：这张凭条不是对抗本机其他进程的凭据（同用户下它们读得到文件），
//    它的作用是**把"经控制面"和"裸打后端"分开**，并让那道门不再误伤新架构。
export const INTERNAL_TOKEN_FILE = join(CONTROL_DATA, 'internal.token')

/** 读控制面签发的内部凭条；没有就返回空串（不抛 —— 服务该起还得起） */
export function readInternalToken() {
  try {
    return readFileSync(INTERNAL_TOKEN_FILE, 'utf8').trim()
  } catch {
    return ''
  }
}

/**
 * 签一条新凭条并落盘（**只有控制面调这个**）。
 *
 * ⚠️⚠️ **已有凭条就沿用它，不覆盖**（2026-11-17 实撞）：
 *    验收里会同时起多个托管实例（端口冲突、插件拉起托管各起一个），它们**共用同一个数据根**
 *    ⇒ 每起一个就把 `internal.token` 重写一遍，而**正在服务**的那个后端手里还是旧凭条
 *    ⇒ MCP 读到新文件、后端认旧的 ⇒ 每个调用都被拒，而且看起来像"凭条没生效"。
 *    ⇒ 文件里已经有一份可用的凭条，就返回它（谁先来谁定），后来者跟着用。
 * @returns {string} 当前有效的凭条（32 字节 hex）；写不下去时返回空串
 */
export function mintInternalToken() {
  // ① 已经有一份 ⇒ 沿用（多实例共用数据根时这是唯一安全的做法）
  const existing = readInternalToken()
  if (existing) return existing

  const token = randomBytes(32).toString('hex')
  try {
    mkdirSync(CONTROL_DATA, { recursive: true })
    // `wx`：文件已存在就失败，不覆盖 —— 两个实例同时启动时只有一个写成功，
    // 另一个读到对方那份（下面这次读就是给它兜的）。
    writeFileSync(INTERNAL_TOKEN_FILE, token + '\n', { encoding: 'utf8', mode: 0o600, flag: 'wx' })
    return token
  } catch (e) {
    if (e && e.code === 'EEXIST') return readInternalToken()   // 对面刚好抢先写了
    // 写不下去不能把托管带崩：退回"只有环境变量那一份"，MCP 那边会读不到而报错，
    // 那种报错比"整座服务起不来"好定位。
    process.stderr.write(`[env] 内部凭条写不进 ${INTERNAL_TOKEN_FILE}：${String((e && e.message) || e)}\n`)
    return ''
  }
}

/**
 * 清凭条的**环境变量那一份**（文件留着）。
 *
 * ⚠️⚠️ **不要删那个文件**（2026-11-17 实撞，连栽两次）：
 *    验收套件里会起**好几个**托管实例 —— `smoke-supervisor` 会停整套、
 *    `smoke-plugin-start` 另起一个（自己的端口、**同一个数据根**）、
 *    `smoke-agent-detach` 再起一个……它们按"文件里已有就沿用"共用同一份凭条。
 *    只要**任何一个**实例退出时把它删了，剩下那个**正在服务**的托管的后端手里还是
 *    那份凭条，而 MCP 读到的是空 ⇒ 每个调用都被拒。
 *    症状特别迷惑：单独跑通过、跟着套件跑就红。
 *    ⇒ 结论：文件**不删**。控制面重启时若文件还在就沿用（那份仍然有效）；
 *      真要作废它，是人的决定（手工删），不该由某个测试进程顺手决定。
 */
export function clearInternalToken() {
  // 有意留空：见上面那段。保留这个导出是为了让调用处读起来完整（"退出时收尾"）。
}

/** 给后端进程用的环境变量（子进程继承 + 覆盖） */
export function backendEnv(service) {
  if (service === 'office') {
    return {
      OFFICE_DATA_DIR: OFFICE_DATA,
      OFFICE_PORT: String(PORTS.office),
      // ⚠️ 凭条经**环境变量**给后端，不让后端也去读那个文件：
      //    少一条"文件读不到/读到旧的"的失败路径。
      OFFICE_INTERNAL_TOKEN: process.env.CONSOLE_INTERNAL_TOKEN || '',
      // 出站推送等插件回话等多久（`bridge.js` 的 `pushTimeoutMs`）。
      // ⚠️ 只有**设了**才透传：不设就让 bridge 用它自己的默认 3000，
      //    别在这里塞个空串把"没设"变成"设了个空值"。
      ...(process.env.OFFICE_PUSH_TIMEOUT_MS ? { OFFICE_PUSH_TIMEOUT_MS: process.env.OFFICE_PUSH_TIMEOUT_MS } : {}),
    }
  }
  if (service === 'memory') {
    return {
      MEM3_DATA_DIR: MEMORY_DATA,
      MEM3_DB: join(MEMORY_DATA, 'mem.db'),
      MEM3_PORT: String(PORTS.memory),
      MEM3_HOST: HOST,
      // 这份实例不推 GitHub：云同步挂起来会后台打网络，开发/验收阶段是干扰
      MEM3_CLOUDSYNC_H: '0',
      MEM3_MODEL: MEMORY_MODEL,
      // ⭐ 情绪三个模型（见上面 MEMORY_MODELS_ROOT 那段注释：不指就是"静默不算"）
      MEM3_EMO_WORDVAD: join(MEMORY_MODELS_ROOT, 'emotion-word-vad.json'),
      MEM3_EMO_MODEL: join(MEMORY_MODELS_ROOT, 'goemotions-v1'),
      MEM3_TEXTEMO_MODEL: join(MEMORY_MODELS_ROOT, 'emomult-v1'),
    }
  }
  if (service === 'bili') {
    return {
      BILI_PORT: String(PORTS.bili),
      // B 站后端自己拼 `<CONSOLE_DATA_ROOT>/bili`；这里显式给一份，
      // 免得它拿到一个空的数据根（独立起时才是那样）。
      BILI_DATA_DIR: join(DATA_ROOT, 'bili'),
      CONSOLE_DATA_ROOT: DATA_ROOT,
    }
  }
  if (service === 'douyin') {
    return {
      DOUYIN_PORT: String(PORTS.douyin),
      DOUYIN_DATA_DIR: join(DATA_ROOT, 'douyin'),
      CONSOLE_DATA_ROOT: DATA_ROOT,
      ...(process.env.DOUYIN_CLI_BIN ? { DOUYIN_CLI_BIN: process.env.DOUYIN_CLI_BIN } : {}),
      ...(process.env.DOUYIN_OPEN_CLI_AUTH_DIR ? { DOUYIN_OPEN_CLI_AUTH_DIR: process.env.DOUYIN_OPEN_CLI_AUTH_DIR } : {}),
    }
  }
  throw new Error(`未知服务：${service}`)
}
