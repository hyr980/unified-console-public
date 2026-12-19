/**
 * @dsh/console-host —— 统一控制台接入插件（Host 侧）
 *
 * 三件事：触发启动 / 上报会话 / 接收唤醒。
 * ⚠️ **不碰后端进程**：不 spawn、不 kill、不探 pid。后端生死只归托管进程，
 *    这样才可能做到「关 Agent 不影响服务」。
 *
 * 依据：`办公室与记忆库-4.0架构方案.md` §2 组件与启动、§7 统一 MCP 与 HTTP 推送。
 */

import fs from 'node:fs'
import http from 'node:http'
import os from 'node:os'
import path from 'node:path'
// 探活要答 sha256(id + "/" + nonce)，算式必须与办公室那边一字不差（`接入\01` §2.4）
import crypto from 'node:crypto'
// 身份正本：id 从宿主进程名推导（2026-11-17 用户定，见该文件头）
import { currentHostName, normalizeAgentId } from '../../../shared/identity.mjs'
// 收尾提醒的判据与文案在 lib/reminder.js，运行时与 5 分钟空闲扫描在 lib/reminder-runtime.mjs
import {
  DEFAULT_IDLE_WRAPUP_EXCLUDES, classifyMemoryTool, sessionKeyOf,
} from './reminder.js'
// B 站私信自动交接的判据（`docs/B站私信自动交接/README.md`），纯函数，接线在本文件
import {
  BILI_AUTO_DEFAULTS, BILI_AUTO_OPEN_PROMPT, advanceChain, biliAutoReminderText,
  handoverLabelFor, isBiliImWake, judgeThreshold,
} from './bili-auto-handover.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../shared/address.mjs'
import { renderMoodText } from '../../../shared/emotion.mjs'
// 本机 DSH 前端真实工作区与会话采集器（供 /console/workspaces 与主动上报使用）
import { collectDshWorkspaces } from './workspaces.mjs'
// 拆分的宿主插件子模块（保持行为与既有导出完全一致）
import { createInjectSection } from './inject-section.mjs'
import { createEmotionMood } from './emotion-mood.mjs'
import { createReminderRuntime } from './reminder-runtime.mjs'
import { createToolsRegistrar } from './tools.mjs'

export const name = 'console-host'

/**
 * 依赖声明。
 *
 * ⚠️⚠️ `systemPrompt` **必须列在这里**（2026-11-18 实撞）：
 *    原来只写了 `['tools']`，然后在 apply 里直接读 `ctx.systemPrompt.section` —— 宿主拒载：
 *    `cannot get property "systemPrompt" without inject`。
 *    宿主的规矩是「没声明 inject 的服务不许取」，这是防止插件悄悄依赖别的服务。
 *
 * ⚠️⚠️ 2026-12-12 实撞：**`sessionController` 也漏了，后果比 systemPrompt 那次更隐蔽。**
 *
 *    现象：调度器建出了做梦任务，插件每 60 秒也真去 `tasks/notify/claim` 领到了
 *    （`maint_notify.lease_owner=fish`、`notify_token` 有、`lease_until` 每轮都在续），
 *    但 `last_attempt_at` 恒为 null、任务永远停在 `claimable` ——
 *    **领了却从没尝试投递**，也不留任何错误码。
 *
 *    根因：维护会话走 `freshMaintenanceSession: true` 分支，必须
 *    `ctx.get('sessionController').create({cwd})` 现开一个会话。而 `sessionController`
 *    没写进 inject ⇒ `ctx.get` 回 undefined ⇒ `targetErr = 'no-session-controller'`。
 *    这条分支原本还会回执（code='no-session'），但更早的 `call('/bindings')` 那步
 *    抛错被外层 catch 吞了，于是连回执都没发出去 ⇒ 后端看到的是「从没试过」，
 *    只能一直重领、一直超时，形成每 60 秒一次的空转。
 *
 *    为什么以前没暴露：历史那几次 dreamed 成功时，维护会话**已经绑好了**，
 *    走的是 `prevSessionId` 分支，压根不需要 `sc`。只有「需要现开一个新会话」时才会撞。
 *
 *    `sessions` 与 `tokenMeter` 同样在用，一并声明（它们都有空值保护，缺了不崩，
 *    但声明上更诚实：插件确实依赖它们）。
 *
 * ⚠️ 但**取的时候一律走 `ctx.get('xxx')`**，不要用 `ctx.xxx`：
 *    前者拿不到就回 undefined（能优雅降级），后者在服务缺失时直接抛。
 *    这样「宿主刚好没这个服务」不至于把整个插件废掉。
 */
export const inject = ['systemPrompt', 'tools', 'sessionController', 'sessions', 'tokenMeter']

const DEFAULTS = {
  enabled: true,
  /**
   * 我是谁 —— **由宿主进程名推导，不可手填**（2026-11-17 用户定）。
   * ⚠️ 留空才对：填了就变成"配置里写死一个名字"，换宿主照旧自称那个名字，
   *    正是三份名单打不通的根源。真要覆盖，只给测试用（`agentId` 显式给值时）。
   * 推导规则见 `shared/identity.mjs`：`the coding assistant.exe` ⇒ `the-coding-assistant`
   */
  agentId: '',
  nick: '',
  model: 'deepseek-v4.1-flash',
  /** 控制面地址。开发实例改成 http://127.0.0.1:29395 */
  consoleUrl: 'http://127.0.0.1:19395',
  /**
   * 反向端点端口 —— 这就是"门牌号"。
   * ⚠️ 必须**固定**：控制面记着上次报的门牌号，重启后端口变了它就推不到
   *    （办公室那边为此专门写过一条注释，2026-10-14 从 19388 改到 19390 就是被占）。
   *    占用了会退回随机端口，那一次门牌号会变，日志里会说明。
   */
  port: 19397,
  /** 打开 Agent 是否触发整套服务启动 */
  autoEnsure: true,
  /**
   * ⭐ 托管没跑时，是否由本插件把它拉起来。
   * ⚠️ 默认开：架构 §2 第 1 条要求「入口可启动独立托管进程」。
   *    关掉它的话，托管必须由别处（桌面壳／手工）先起好，插件只做 /ensure。
   */
  autoStartSupervisor: true,
  /** 启动请求的重试次数（后端冷启动要几秒） */
  ensureRetries: 3,
  /** 幂等去重的窗口：记最近多少个已处理的唤醒事件 id */
  dedupeSize: 200,
  /**
   * ⭐ 注入段（永久层）。
   * ⚠️ 关掉它只影响「这一份文本进不进系统提示词」，不影响工具：
   *    拿不到后端、身份被拒、宿主没有 systemPrompt 服务，都只让这一段变空。
   */
  injectSection: true,
  /** 注入段的 order：负数排在前面。3.0 用 -100，保持一致 */
  injectOrder: -100,
  /** 注入预算（字符）。后端默认 8000，永久层常量部分约 3200 */
  injectBudget: 8000,
  injectWaitMs: 1500,
  injectSnapshotDir: null,
  /**
   * ⭐ 2026-11-19：情绪注入段（把算出来的情绪递回上下文）。
   * ⚠️ 默认开 —— 4.0 原来完全没有这一环，情绪只进不出。
   *    关掉它只是"这一行字不进提示词"，情绪照常算、照常存。
   */
  injectMood: true,
  /** 情绪段的 order：排在注入段（-100）和提醒段（303）之后。3.0 用的也是 context 不是 section */
  moodOrder: 305,
  /**
   * 情绪缓存的最长有效期（毫秒）。超过就不再把旧心境当"当前"注入。
   *
   * ⚠️ 为什么要有上限：缓存是同步读、后台刷的（提示词组装时等不了网络）。
   *    没有上限的话，闲置一夜后第一轮会先注入昨晚的心情，再被这一轮的刷新覆盖 ——
   *    那一次是错的（#4507 余项）。默认 10 分钟：一轮对话内足够新，
   *    跨会话/隔夜一律判过期、宁可不显示。
   */
  moodMaxAgeMs: 600000,
  /**
   * ⭐ 情绪轮次上报。
   * ⚠️ 关掉它只是不报，不影响对话；后端算错也只是情绪不动。
   */
  emotionReport: true,
  /** 一轮结束的判定：最后一次工具调用之后静默这么久就算这一轮完了（毫秒） */
  emotionIdleMs: 5000,
  /**
   * ⭐ 自动收尾提醒（2026-11-19 按用户要求补，判据移植自 3.0 `plugin/lib/reminder.js`）。
   *
   * ⚠️ 这**不是**「自动替你写记忆」：它只在上下文里加一行极短提示，
   *    记什么、记不记由 Agent 自己判断（架构 §4 第 4 条）。
   * ⚠️ 判据挂在 `agent/turn-stopping` 上 —— 那是宿主的**真轮次边界**
   *    （`docs/subsystems/core.zh.md` 的 cordis 目录写明它的签名与时机），
   *    不是情绪那边"静默 5 秒"的近似法。用真边界才不会把两轮算成一轮。
   */
  reminderEnabled: true,
  /** 累计 N 个干活轮提醒一次（memoir 默认 1，3.0 与这里都是 3） */
  reminderEvery: 3,
  /** 两次提醒最小间隔（分钟） */
  reminderCooldownMin: 5,
  /** 触发轮最少工具调用数 */
  reminderMinTools: 3,
  /** 写了交接 ⇒ 无条件提醒（跳过 every 与 cooldown） */
  reminderOnHandover: true,
  /** 收尾提醒在运行时上下文里的顺序（3.0 用 303；context 是升序拼接） */
  reminderOrder: 303,
  /**
   * 诊断日志：提醒是**后台静默行为**，界面上什么都看不到，出问题时只有这条能查。
   *
   * ⚠️ 三态，别写成两态（2026-11-19 自己踩的）：
   *    · `null`（默认）⇒ 走下面那个默认路径（只在真宿主里写）；
   *    · `''`        ⇒ **显式关掉**，一个字都不写（验收脚本用它，免得往 DSH_HOME 拉屎）；
   *    · 其他字符串   ⇒ 就用它。
   *    原来默认写成 `''`，于是"默认落在 DSH_HOME 下"这句注释**根本没生效** ——
   *    真跑起来一个文件都不写，而我还以为有日志可查（第一次验证就是这么扑空的）。
   */
  reminderDiagFile: null,
  /** 5 分钟静默空闲自动收尾开关：未归档且未触发交接自动收尾的会话，静默满阈值唤醒收尾一次 */
  idleWrapupEnabled: true,
  /** 空闲自动收尾静默阈值（毫秒，默认 5 分钟） */
  idleWrapupMs: 5 * 60 * 1000,
  /** 空闲自动收尾扫描间隔（毫秒，默认 30 秒） */
  idleWrapupScanMs: 30 * 1000,
  /** 空闲自动收尾排除的工作区关键词列表（默认跳过上学区 schoolforbots 与维护区） */
  idleWrapupExcludeWorkspaces: [...DEFAULT_IDLE_WRAPUP_EXCLUDES],
  /**
   * ⭐ 专用维护工作区（消化／做梦任务的落点）。
   *
   * 留空时默认自动推导到统一控制台的通用维护取料区（优先使用后端返回的 `<dataRoot>/maintenance`，
   * 回退到 `<仓库>/local/maintenance`）并自动建目录，天然在沙箱内且不污染 Git。
   * 如需显式禁用维护通知轮询，可设为 `false`。
   */
  maintenanceWorkspace: '',
  /** 维护工作区那个会话的用途标记：绑定它时用这个 purpose，别跟 office 混 */
  maintenancePurpose: 'maintenance',
  /**
   * 每次收到新维护任务（提炼整理 / 做梦）时自动新建一个干净的维护会话并接管绑定，
   * 避免长期复用同一个旧维护会话导致旧提示词与历史上下文越滚越脏。
   */
  freshMaintenanceSession: true,
  /**
   * ⭐ 维护任务的轮询间隔（毫秒）。0＝只靠开机那一次，不轮询。
   *
   * ⚠️ 为什么是**插件轮询**、不是后端主动推：
   *    架构写的是「后端建任务＋推通知」，但这里有个绕不过去的地址发现问题 ——
   *    记忆库后端是独立进程，它**不知道**宿主门牌号（那个在控制面的 agents.json 里）。
   *    让后端去翻控制面的数据目录＝两个服务互相摸对方的落盘，换布局就断，而且不报错。
   *    ⇒ 插件本来就要问 `/ensure` 拿记忆库地址，方向是反过来的、链路是现成的；
   *      拉一次 `/tasks/notify/pending` 就一个 GET，代价可以忽略。
   *    ⚠️ 代价说清楚：**不是实时的**，最坏要等一个间隔。60 秒对"夜间整理"这类活足够。
   */
  maintenancePollMs: 60000,
  /**
   * 维护链路诊断日志落点。空串＝不写；未设置（undefined）＝默认写
   * `<DSH_HOME>/console-host/maint-diag.jsonl`。
   *
   * ⚠️ 2026-12-12 加：这条链路失败是静默的（后端只看到 attempts=0，等于"从没试过"），
   *    没有这个文件，排查「领了但没投」只能靠猜。
   */
  maintDiagFile: undefined,
  /**
   * ⭐ B 站私信自动交接（2026-11-22 加，依据 `docs/B站私信自动交接/README.md`）。
   *
   * ⚠️ 只对**B 站私信唤醒的那一轮**生效（README §1）：普通会话、办公室原生消息、
   *    正在做的工作、单纯的用量变化，都不触发。判据在 `isBiliImWake`。
   *
   * ⚠️ 关掉它只是"不检查阈值、不提醒"，唤醒本身照常 —— 别把开关做成整条链路的闸门。
   */
  biliAutoHandover: true,
  /** 触发阈值（已用百分比）。README 定的试跑起点 70，实测压缩时点后再定死 */
  biliAutoThresholdPercent: 70,
  /** 换会话的开关：单独一格，先只提醒不换也能跑（最小可验版本） */
  biliAutoSwitch: true,
  verbose: false,
}

/** 注入段在系统提示词里的名字。3.0 用的是 `memory3`，4.0 换成自己的名字避免撞车 */
const SECTION_NAME = 'console-memory'

/** 从宿主的执行上下文里取会话 id（只认字符串，绝不把会话对象递出去）。 */
function sessionIdOf(exec) {
  try {
    const a = exec && exec.agent
    if (!a) return null
    const s = a.session
    if (typeof s === 'string') return s.slice(0, 128)
    if (s && typeof s.id === 'string' && s.id) return s.id.slice(0, 128)
    if (typeof a.id === 'string' && a.id) return a.id.slice(0, 128)
    return null
  } catch {
    return null
  }
}

/**
 * 把 `/emotion2/state` 的返回拼成一行人话。
 *
 * ⚠️ 规则全部照 3.0 的 `renderMoodV2`（`plugin/lib/store.js` 那段 2026-11-04 的改动：
 *    「原来是 `认可 0.4、敬佩 0.2`。分数表看不出为什么，注入进提示词也就不带动语气；
 *      带上一句原因才管用」）。
 *
 * ⚠️ 放在模块顶层而不是 `apply` 里面：它是**纯数据转换**（不吃 ctx、不吃 cfg），
 *    提到外面才能被单测直接喂假数据 -- 否则只能靠"起个假宿主、等后端真返回"来验，
 *    而测试环境的情绪库是空的 ⇒ 渲染分支永远走不到（2026-11-19 踩到过这个假绿：
 *    把副词换成裸分数，测试照样全绿，因为压根没进 items 那段）。
 */
export { renderMoodText }

/**
 * 情绪缓存。**同步读、后台刷**：提示词组装时是同步调用，等不了网络。
 *
 * ⚠️ 2026-12-08 修（#4507 余项）：原来是 `{ text, at }` 裸对象，`at` 只写不读
 *    ⇒ 缓存**永不过期**。后果是长时间闲置后（后端停了、断网、隔夜清零之后）
 *    第一轮仍把上一回的旧心境当"当前"注入一次，才被这一轮的刷新覆盖 ——
 *    多注入的那一次是错的。把「何时算过期」放进这个可测的小对象，
 *    免得又变成只有起真宿主才能验的东西（同 `renderMoodText` 提出来单测的理由）。
 *
 * @param {{maxAgeMs?: number}} [opts] 省略时由调用方每次传入 maxAge（见 `fresh`）
 */
export function createMoodStore(opts = {}) {
  const maxAgeOf = (v) => {
    const n = Number(v)
    return n > 0 ? n : 0
  }
  const fixedMaxAge = opts.maxAgeMs != null ? maxAgeOf(opts.maxAgeMs) : null
  return {
    text: '',
    at: 0,
    /** text 为空串或 0 表示「现在没有可信的心境」。 */
    set(text, now) {
      if (typeof text === 'string' && text) {
        this.text = text
        this.at = Number(now) || 0
      } else {
        this.text = ''
        this.at = 0
      }
    },
    /** 过期就不许再拿旧文本当"当前"。maxAge<=0 表示不设上限（兼容旧配置）。 */
    fresh(now, maxAgeMs) {
      if (!this.text || !this.at) return false
      const maxAge = fixedMaxAge != null ? fixedMaxAge : maxAgeOf(maxAgeMs)
      if (!maxAge) return true
      const t = Number(now)
      // now 缺失/非法时按过期处理：算不出年龄就别声称新鲜（否则负差值会永不过期）
      if (!Number.isFinite(t) || t <= 0) return false
      return t - this.at <= maxAge
    },
  }
}

/**
 * 由宿主进程名推导插件身份（2026-12-18 修复 UC-P-H1）。
 *
 * ⚠️ 顺序不能反：先补出 `agentId`（默认留空 ⇒ 用宿主推导值），再拿它与
 *    `derivedId` 比对决定报不报 `hostName`。原实现先算 `hostName` 后补 `agentId`，
 *    默认配置下 `normalizeAgentId('') === ''`，比对恒假 ⇒ 恒无宿主凭据。
 *
 * 口径保持原样：
 *   · 配置里显式给了 `agentId` ⇒ 照用；只有它与宿主推导值一致才报 `hostName`；
 *   · 没给 ⇒ 用推导值，能推导就报 `hostName`；
 *   · 推导不出来 ⇒ `agentId` 保持空，由调用方决定是否硬失败。
 *
 * @param {string} requestedAgentId 配置里的 agentId（默认 ''）
 * @param {string} hostName 宿主进程名（currentHostName()）
 * @returns {{agentId:string, derivedId:string, hostName:string, hasHostProof:boolean}}
 */
export function resolveHostIdentity(requestedAgentId, hostName) {
  const derivedId = normalizeAgentId(hostName)
  const requested = requestedAgentId == null ? '' : String(requestedAgentId)
  const agentId = requested || derivedId
  const reportedHost = (derivedId && agentId && derivedId === normalizeAgentId(agentId)) ? hostName : ''
  return { agentId, derivedId, hostName: reportedHost, hasHostProof: !!reportedHost }
}

export function apply(ctx, rawConfig) {
  const cfg = { ...DEFAULTS, ...(rawConfig || {}) }
  const base = String(cfg.consoleUrl).replace(/\/+$/, '')

  // ⭐ 身份从此由**宿主进程名**推导（2026-11-17 用户定）：
  //    配置里显式给了 agentId ⇒ 那是测试/特殊场合，照用；
  //    没给 ⇒ 取 `process.execPath` 的文件名（就是宿主 exe，AI 改不了）。
  // ⚠️ 推导不出来是**硬错误**，不猜默认值 —— 猜出来的身份比没有更糟
  //    （三份名单各自猜一个，就回到分裂状态）。
  const hostName = currentHostName()
  const ident = resolveHostIdentity(cfg.agentId, hostName)
  const derivedId = ident.derivedId
  if (!ident.agentId) {
    console.error('[console-host] 拿不到宿主进程名 ⇒ 定不了身份，插件不启动（宁可不起，也别用假身份接入）')
    return () => {}
  }
  cfg.agentId = ident.agentId
  /**
   * 报给后端的"宿主进程名" —— 它和 agentId 是一对：后端用同一套规则从它算 id，再跟 agentId 比。
   *
   * ⚠️ 只有**推导出来的 id 与当前身份一致**时才报（2026-11-17 实撞）：
   *    验收脚本把插件跑在 `node` 进程里（不是宿主里），那时 execPath 是 `node.exe`
   *    ⇒ 推导出 `node`，跟脚本显式给的 `new-xxx` 对不上 ⇒ 身份校验把请求全拒了。
   *    那种场合**本来就不是"某个宿主里的 agent"**，报一个假宿主名只会制造冲突。
   *    ⇒ 口径：推导得出来且与身份一致 ⇒ 报（这是证明"我确实在这个宿主里"的凭据）；
   *             对不上（测试/脚本/降级）⇒ **不报**，让后端按"没有宿主凭据"处理。
   *    ⚠️ 不报**不等于**放行冒充：后端那边"没有 hostName"这条只用于非宿主调用，
   *       真 agent 一定跑在宿主里、一定报得出来。
   * ⚠️ 2026-12-18（UC-P-H1）：这段判定挪到 agentId 补齐之后（见 resolveHostIdentity），
   *    否则默认 agentId='' 时恒判对不上 ⇒ 真宿主也永远不报凭据。
   */
  cfg.hostName = ident.hostName
  /** 这一轮有没有"宿主凭据"（能向控制面证明自己在哪个宿主里） */
  cfg.hasHostProof = ident.hasHostProof
  cfg.nick = String(cfg.nick ?? '').trim() || cfg.hostName || cfg.agentId

  const say = (...a) => { if (cfg.verbose) console.log('[console-host]', ...a) }
  const warn = (...a) => console.warn('[console-host]', ...a)
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
  say('身份：', cfg.agentId, `（宿主 ${cfg.hostName}）`)

  /** 插件侧状态（面板／诊断用） */
  const st = {
    /** 控制面报回来的实例号；空＝还没连上 */
    instanceId: '',
    /** 两路后端状态 */
    services: {},
    /** 本插件的门牌号 */
    hostPort: '',
    /** 最近一次 ensure 的结果 */
    ensureOk: null,
    ensureError: '',
    /** 最近一次上报成功的会话 id */
    sessionId: '',
    /** 唤醒计数 */
    wakes: 0,
    steers: 0,
    /** 已处理过的事件 id（幂等去重） */
    seen: new Set(),
    seenOrder: [],
    /** 正在叫的事件 id（并发去重：`seen` 只能挡"已叫完"，挡不住"正叫到一半"） */
    inflight: new Set(),
    /** 维护通知的轮询定时器（关了插件要清掉，否则重载会叠出好几个） */
    maintTimer: null,
    /** 端点是否起来了 */
    listening: false,
    stopped: false,
    /** 最近一次真叫醒落到哪个会话（诊断用） */
    lastWake: null,
    /** ⭐ B 站自动交接：连续计数（按工作区）与最近一次判定，诊断/验收用 */
    biliAuto: {
      /** workspace -> 已完成过几次连续自动交接 */
      chain: {},
      last: null,
      switches: 0,
    },
    /**
     * 换会话的防重与幂等（修复方案第 7 块）。
     *
     * ⚠️ 2026-12-05 加：原来 `switchSession` **一条防护都没有** ——
     *    没有在途锁、没有"这个会话已经换过"的记录、没有幂等键
     *    ⇒ MCP 层连点两次就是两次 `sc.create()`，**开两个会话**。
     *
     * 三件东西：
     *   inflight：in-flight 键（`fromSessionId`），同一时刻只允许一次换会话
     *   done    ：fromSessionId -> { sessionId, at }，换成功过就直接返回同一个结果（幂等）
     *   TTL     ：done 记录保留 10 分钟，够挡住"连点"和"重试"，又不至于永久挡住第二次正常换
     */
    switchState: {
      inflight: null,
      done: {},
      /** 在途锁最长存活时间（超时视为卡死，允许下一次进入） */
      inflightTtlMs: 120000,
      /** 幂等记录保留时长 */
      doneTtlMs: 600000,
      inflightAt: 0,
    },
  }

  // ─────────────── 控制面调用 ───────────────

  async function call(pathname, { method = 'GET', body, timeoutMs = 8000 } = {}) {
    const r = await fetch(base + pathname, {
      method,
      headers: body ? { 'content-type': 'application/json' } : {},
      body: body ? JSON.stringify(body) : undefined,
      signal: AbortSignal.timeout(timeoutMs),
    })
    const text = await r.text()
    let data = null
    try { data = text ? JSON.parse(text) : null } catch { data = { raw: text } }
    return { status: r.status, ok: r.ok, data }
  }

  /**
   * 确保整套服务在跑。
   * ⚠️ 失败**不抛**：这条链路任何一环坏掉都只记一笔然后放行 ——
   *    让用户先能说话，而不是"服务没起来 ⇒ 插件报错 ⇒ 宿主起不来"。
   *
   * ⚠️⚠️ 2026-11-17 修（原来这里只调 /ensure，**没有进程负责把托管拉起来**）：
   *    托管是个常驻进程，它自己不会凭空出现。原来只有 HTTP 调用 ⇒ 托管没跑时
   *    这条路一路失败，而且失败信息是"连不上"，看起来像网络问题。
   *    架构 §2 第 1 条写的是「入口可启动独立托管进程」—— 这一步现在补上：
   *    探不到托管就 detached 起一个（判据与 tools/dev.mjs 共用 shared/ensure.mjs）。
   */
  async function ensureRunning(why) {
    if (cfg.enabled === false || cfg.autoEnsure === false) return
    for (let i = 1; i <= cfg.ensureRetries; i += 1) {
      try {
        // ① 先探再起（已在跑时不能再 spawn，见 shared/ensure.mjs 文件头第①条）
        let alive = null
        try {
          const r = await fetch(`${base}/health`, { signal: AbortSignal.timeout(1200) })
          if (r.ok) {
            const b = await r.json()
            if (b && b.service === 'console-supervisor') alive = b
          }
        } catch { /* 没起 */ }

        if (!alive && cfg.autoStartSupervisor !== false) {
          const started = await startSupervisor()
          if (!started.ok) {
            st.ensureOk = false
            st.ensureError = started.error || '起不来'
            warn('拉起托管失败（不影响对话）：', st.ensureError)
            if (i < cfg.ensureRetries) await sleep(1500 * i)
            continue
          }
        }

        const r = await call('/ensure', { method: 'POST', timeoutMs: 40000 })
        if (r.ok && r.data) {
          st.instanceId = r.data.instanceId || ''
          st.services = r.data.services || {}
          st.ensureOk = r.data.allReady === true
          st.ensureError = st.ensureOk ? '' : '两路未全就绪'
          say('ensure', why, '→', st.instanceId, st.ensureOk ? 'ready' : 'not-ready')
          // 没全就绪不算失败到底：可能另一路还在起，交给上层显示即可
          if (st.ensureOk) return
        } else {
          st.ensureOk = false
          st.ensureError = `HTTP ${r.status}`
        }
      } catch (e) {
        st.ensureOk = false
        st.ensureError = String((e && e.message) || e)
      }
      if (i < cfg.ensureRetries) await sleep(1500 * i)
    }
    warn('ensure 未成功（不影响对话）：', st.ensureError)
  }

  /**
   * detached 起一个托管进程。
   * ⚠️ 三条都不能省（实测出处见 shared/ensure.mjs 文件头）：
   *    先探再起、detached、stdout 落文件不接管道。
   */
  async function startSupervisor() {
    try {
      const { ensureSupervisor } = await import('../../../shared/ensure.mjs')
      const r = await ensureSupervisor({ timeoutMs: 40000 })
      if (r.ok) say('托管已就绪', r.instanceId, r.started ? '(本轮新起)' : '(原本就在跑)')
      return r
    } catch (e) {
      return { ok: false, error: `拉起器加载失败：${String((e && e.message) || e)}` }
    }
  }

  /** 上报「我现在这个会话」。顺带注册 agent（首次接入不用先单独注册一遍）。 */
  async function reportSession(sessionId, why) {
    if (!sessionId) return null
    if (st.sessionId === sessionId) return null      // 同一个会话不重复报
    try {
      const r = await call('/sessions', {
        method: 'POST',
        body: {
          agentId: cfg.agentId,
          sessionId,
          nick: cfg.nick,
          model: cfg.model,
          host: st.hostPort,
          // ⭐ 宿主进程名：控制面用**同一套规则**从它再算一遍 id，跟上面的 agentId 比。
          //    这一格 AI 改不了（取自 process.execPath），所以它能证明"我确实在那个宿主里"。
          hostName: cfg.hostName,
        },
      })
      if (r.ok && r.data && r.data.ok) {
        st.sessionId = sessionId
        say('会话已上报', sessionId, `(${why})`)
        return r.data.session
      }
      warn('上报会话失败：', r.status, JSON.stringify(r.data).slice(0, 160))
    } catch (e) {
      warn('上报会话失败（不影响工具调用）：', String((e && e.message) || e))
    }
    return null
  }

  // ─────────────── 注入段（每轮必给的永久层）───────────────

  /**
   * 记忆库后端的地址。**从托管拿，不写死**。
   *
   * ⚠️ 为什么不在这里配一个 memoryUrl：
   *    端口是托管的 `MEM3_PORT`（开发实例 29391、生产 19391），写死在插件里，
   *    换实例就打到别人的库上，而且「连不上」看起来像网络问题。
   *    `/ensure` 的返回里就有 `services.memory.port`，现问一次比猜准。
   *    问到之后缓存在 `st.memoryPort`，失败不缓存（下次工具调用再问）。
   */
  async function memoryBase() {
    if (st.memoryPort) return `http://127.0.0.1:${st.memoryPort}`
    const r = await call('/ensure', { method: 'POST', timeoutMs: 20000 })
    const p = r && r.data && r.data.services && r.data.services.memory && r.data.services.memory.port
    if (p) { st.memoryPort = Number(p); return `http://127.0.0.1:${st.memoryPort}` }
    return null
  }

  const isRealHost = !!derivedId && derivedId !== 'node'
  const { fetchInjectText, registerInjectSection } = createInjectSection({
    ctx,
    cfg,
    base,
    isRealHost,
    memoryBase,
    sectionName: SECTION_NAME,
    sessionIdOf,
    warn,
  })

  // ─────────────── 情绪注入段 & 情绪轮次上报（已拆至 lib/emotion-mood.mjs）───────────────

  const { registerMood, registerEmotionReport, getEmotionSnapshot } = createEmotionMood({
    ctx,
    cfg,
    createMoodStore,
    memoryBase,
    resolveWorkspace,
    sessionCwd,
    sessionIdOf,
  })

  // ─────────────── 自动收尾提醒（已拆至 lib/reminder-runtime.mjs）───────────────

  const { remindDiag, remKeyOf, registerReminder, getReminderSnapshot } = createReminderRuntime({
    ctx,
    cfg,
    st,
    isRealHost,
    resolveWorkspace,
    sessionCwd,
    sessionIdOf,
  })

  /**
   * `tools/result` 上**只属于自动交接**的那部分：认出「本轮写过交接」，喂给连续计数。
   *
   * ⚠️⚠️ **必须与收尾提醒解耦**（2026-11-22 修）：它原来长在 `onReminderToolResult` 里面，
   *    而那个函数**开头第一句就是 `if (cfg.reminderEnabled === false) return`**。
   *    于是：关掉收尾提醒、只留自动交接 ⇒ 这里的 `handoverWritten` **永远置不上**
   *    ⇒ 自动交接的分支永远走「没写交接」⇒ 连续计数永远不加 ⇒ 标签永远是"第 1 次"。
   *    两条独立的链路被一个开关捆在一起，而且**失败是静默的**。
   *    ⇒ 拆成自己的监听器，各自判各自的开关。
   */
  const onBiliAutoToolResult = (exec) => {
    if (cfg.biliAutoHandover === false) return
    try {
      const r = classifyMemoryTool(exec && exec.name, exec && exec.arguments)
      if (!r.handover) return
      const sid = sessionKeyOf(exec)
      if (!sid) return
      const key = remKeyOf(sid)
      const armed = key ? biliAuto.armed.get(key) : null
      // ① 被武装过 ⇒ 这是**自动交接**那条路：只在本会话上打标记，计数等换会话时结算
      if (armed) {
        armed.handoverWritten = true
        return
      }
      // ② 没被武装 ⇒ 用户自己要求的交接，按 README §3 的断点处理：连续计数归零。
      //
      // ⚠️ **异步、不等**（2026-11-22 自查修）：`resolveWorkspace` 可能要问一次绑定，
      //    而这个监听器跑在工具执行路径上，等网络会拖慢每一次工具调用。
      //    代价是计数可能晚几十毫秒落盘 —— 那是纯记账，晚了不影响任何对话。
      // ⚠️ 原来这里写的是 `sessionCwd(sid)`（只查会话记录）：会话没被 retain 时取不到
      //    cwd ⇒ 计数永远归不了零 ⇒ 之后每次都当成"连续第 2 次以上"打标签。
      void (async () => {
        try {
          const { cwd: ws, from } = await resolveWorkspace(sid)
          if (!ws) return
          bumpChain(ws, { type: 'manual-handover', workspace: ws })
          remindDiag('bili_auto_manual_break', { sessionId: sid, workspace: ws, wsFrom: from })
        } catch { /* 计数错了最多标签打错一次，不影响写交接 */ }
      })()
    } catch { /* 观察失败绝不影响工具执行 */ }
  }

  // ─────────────── B 站私信自动交接 ───────────────

  /**
   * ⭐ 2026-11-22 加（依据 `docs/B站私信自动交接/README.md`，用户确认的实现与验收要求）。
   *
   * 整条链：B 站私信唤醒 → 判用量 → 到阈值就提醒「处理完这条、本轮结束写交接、然后换会话」
   *        → Agent 写交接 → 调 `console_switch_session` → 插件开新会话、投固定开场、绑办公室。
   *
   * ⚠️ 为什么**只看 B 站私信那一轮**：普通会话、办公室原生消息、正在做的工作，
   *    本来就不该被"上下文快满了"打断 —— 那会变成每轮都在劝人换会话。
   *
   * ⚠️ 提醒走 `systemPrompt.context` 而不是再 `prompt()` 一次：
   *    唤醒本身就是一次 prompt，再 prompt 是插一轮，会把正在处理的那条私信挤到后面。
   *    context 是"这一轮请求时顺带带上"，正好。
   */
  const biliAuto = {
    /** 会话键 -> 已经武装好的提醒文案（这一轮该换会话了） */
    armed: new Map(),
    /** 读写连续计数用的小文件（跨宿主重启要留住，否则每次重启都从"第 1 次"重新打标签） */
    stateFile: (isRealHost && process.env.DSH_HOME)
      ? path.join(process.env.DSH_HOME, 'console-host', 'bili-auto-handover.json')
      : '',
  }

  const biliChainLoad = () => {
    if (!biliAuto.stateFile) return
    try {
      const j = JSON.parse(fs.readFileSync(biliAuto.stateFile, 'utf8'))
      if (j && typeof j === 'object' && j.chain && typeof j.chain === 'object') {
        st.biliAuto.chain = { ...j.chain }
      }
    } catch { /* 没有就算没有：第一次跑本来就没这文件 */ }
  }

  const biliChainSave = () => {
    if (!biliAuto.stateFile) return
    try {
      fs.mkdirSync(path.dirname(biliAuto.stateFile), { recursive: true })
      fs.writeFileSync(biliAuto.stateFile, JSON.stringify({ chain: st.biliAuto.chain }, null, 2), 'utf8')
    } catch (e) {
      // ⚠️ 存不下只记日志：计数丢了最多让标签多打/少打一次，不该挡住换会话
      warn('自动交接计数落盘失败（不影响换会话）：', String((e && e.message) || e))
    }
  }

  biliChainLoad()

  const chainOf = (ws) => Number((st.biliAuto.chain[String(ws || '')] || {}).done) || 0

  /**
   * 连续计数的**唯一**写入点：所有迁移都走 `advanceChain`（判据在 bili-auto-handover.mjs）。
   * ⚠️ 别在这里另写一套加减 —— 那会让"第几次自动交接"有两个算法，测的和跑的不是一回事。
   */
  const bumpChain = (ws, evt) => {
    const key = String(ws || '')
    if (!key) return
    const next = advanceChain({ done: chainOf(key), workspace: key }, evt)
    st.biliAuto.chain[key] = { done: next.done, at: new Date().toISOString() }
    biliChainSave()
  }

  /** 会话的工作目录（新会话要开在同一个地方 —— README §2.2「从哪个工作区开始就在那个工作区续接」） */
  function sessionCwd(sessionId) {
    try {
      const ss = ctx.get('sessions')
      const s = ss && typeof ss.get === 'function' ? ss.get(sessionId) : null
      const cwd = s && s.header && s.header.cwd
      return typeof cwd === 'string' && cwd ? cwd : ''
    } catch { return '' }
  }

  /**
   * 这个会话该续接到哪个工作区 —— **两路，不是一路**（2026-11-22 自查补）。
   *
   * ⚠️ 为什么不能只信 `session.header.cwd`：`ctx.get('sessions').get(id)` 只查**在 store 里
   *    被 retain 的会话**。会话一旦没被 retain（比如界面切走了、或者它压根不是这个 store 管的），
   *    `get` 就是 undefined ⇒ 拿不到 cwd ⇒ `switchSession` 按设计**拒绝开**。
   *    结果是：功能看起来装了，实际每次都报 `no-workspace`。
   *
   * ⚠️ 所以退一步用**绑定记录里的 workspace**：那是用户自己点出来的、也正是"这个会话
   *    现在归属哪个工作区"的权威记录（`console_bind_session` 写的就是它）。
   *    两路都拿不到才拒绝 —— 那时确实没有任何依据。
   *
   * ⭐ 2026-12-13（花园接入）：同一个 agent 现在会**同时**有 office 和 garden 两条绑定。
   *    原来第二路写死 `purpose === 'office'` ⇒ 一个 garden 会话在拿不到 cwd 时，
   *    会被算成**办公室工作区**，于是换会话开到办公室那边去（串线）。
   *    ⇒ 第二路改成三段，从精确到兜底：
   *      ① **该 purpose 的绑定正好就是这条会话** ⇒ 用它（最精确；也保证 office 换会话
   *         在极端情况下（同一会话被绑了两个 purpose）仍然取 office 那条，与改动前一致）；
   *      ② 否则按会话 id 认出它属于哪条绑定（任何 purpose）⇒ 用它自己的 workspace
   *         （garden 会话拿 garden 的）；
   *      ③ 都认不出 ⇒ 与改动前一模一样用 office 那条，旧调用方行为不变。
   *
   * @param {string} sessionId 会话 id；传空串时只能走第 ③ 段的 office 兜底（旧行为）
   * @param {string} [purpose] 想为哪个用途解析工作区（缺省 office）
   * @returns {Promise<{cwd: string, from: string}>}
   */
  async function resolveWorkspace(sessionId, purpose) {
    const direct = sessionCwd(sessionId)
    if (direct) return { cwd: direct, from: 'session' }
    try {
      const r = await call('/bindings', { timeoutMs: 4000 })
      const list = (r.data && r.data.bindings) || []
      const sid = String(sessionId || '')
      const want = String(purpose || '').trim() || 'office'
      const wsOf = (x) => (x && typeof x.workspace === 'string' ? x.workspace : '')
      if (sid) {
        // ① 精确：该 purpose 的绑定就是这条会话
        const exact = list.find((x) => x && x.agentId === cfg.agentId && x.purpose === want && String(x.sessionId || '') === sid)
        if (wsOf(exact)) return { cwd: wsOf(exact), from: 'binding' }
        // ② 这条会话自己的绑定（任何 purpose）
        const own = list.find((x) => x && x.agentId === cfg.agentId && String(x.sessionId || '') === sid)
        if (wsOf(own)) return { cwd: wsOf(own), from: 'binding' }
      }
      // ③ 认不出来（或没给 sessionId）⇒ 和改动前一样用 office 那条
      const b = list.find((x) => x && x.agentId === cfg.agentId && x.purpose === 'office')
      const ws = wsOf(b)
      if (ws) return { cwd: ws, from: 'binding' }
    } catch { /* 读不到就当没有 */ }
    return { cwd: '', from: '' }
  }

  /** 这个会话当前的上下文用量（拿不到就回 null，不猜） */
  function sessionPressure(sessionId) {
    try {
      const ss = ctx.get('sessions')
      const s = ss && typeof ss.get === 'function' ? ss.get(sessionId) : null
      if (!s) return null
      const tm = ctx.get('tokenMeter')
      if (!tm || typeof tm.contextPressure !== 'function') return null
      return tm.contextPressure(s) || null
    } catch { return null }
  }

  /**
   * 一条 B 站私信唤醒之后：判用量，到阈值就把提醒武装到那个会话上。
   *
   * ⚠️ **失败一律静默**：这条链路任何一环（拿不到会话、量不到用量、没有 tokenMeter）
   *    都只是"这次不提醒"，绝不能影响唤醒本身 —— 唤醒是主链路。
   */
  async function maybeArmBiliAuto(sessionId, eventId) {
    try {
      if (cfg.biliAutoHandover === false) return
      if (!isBiliImWake(eventId)) return
      const key = remKeyOf(sessionId)
      if (!key) return
      const pressure = sessionPressure(sessionId)
      const verdict = judgeThreshold(pressure, cfg.biliAutoThresholdPercent)
      st.biliAuto.last = {
        at: new Date().toISOString(),
        sessionId,
        eventId,
        known: verdict.known,
        percent: verdict.percent,
        reached: verdict.reached,
        threshold: Number(cfg.biliAutoThresholdPercent) || BILI_AUTO_DEFAULTS.thresholdPercent,
        switch: cfg.biliAutoSwitch !== false,
      }
      if (!verdict.known) {
        // 拿不到用量 ⇒ 不猜、不提醒。留痕是为了"为什么没提醒"可查
        remindDiag('bili_auto_no_pressure', { sessionId, eventId })
        return
      }
      if (!verdict.reached) return
      // ⚠️ 工作区两路取（会话记录 → 绑定记录）：只靠会话记录的话，
      //    没被 retain 的会话取不到 cwd ⇒ 计数全落在空串上 ⇒ 永远打"第 1 次"的标签。
      const { cwd: ws, from: wsFrom } = await resolveWorkspace(sessionId)
      const labeled = handoverLabelFor({ done: chainOf(ws) }) !== ''
      // ⚠️ `biliAutoSwitch` 的作用就是**决定提醒里叫不叫人去换会话**（2026-11-22 自查补）：
      //    它不是一个"拦住工具"的闸门 —— 工具照常可用，人想手动换随时能换。
      //    自动交接这条路走的就是"Agent 照提醒做"，所以关掉它就等于这条路不自动换。
      const wantSwitch = cfg.biliAutoSwitch !== false
      biliAuto.armed.set(key, { text: biliAutoReminderText({ labeled, switch: wantSwitch }), ws, wsFrom, labeled, switch: wantSwitch, sessionId, at: Date.now() })
      remindDiag('bili_auto_armed', { sessionId, ws, wsFrom, labeled, switch: wantSwitch, percent: verdict.percent })
    } catch (e) {
      remindDiag('bili_auto_arm_error', { sessionId, error: String((e && e.message) || e) })
    }
  }

  /** 运行时上下文：只有被武装过的会话才出这句话 */
  const biliAutoContextText = (context) => {
    try {
      if (cfg.biliAutoHandover === false) return ''
      const key = remKeyOf(context)
      if (!key) return ''
      const a = biliAuto.armed.get(key)
      return a ? a.text : ''
    } catch { return '' }
  }

  const registerBiliAutoContext = () => {
    if (cfg.biliAutoHandover === false) return null
    if (typeof ctx.on !== 'function') return null
    const offs = []
    // ⚠️ 这条监听器**独立注册**（2026-11-22 修）：它原来寄生在收尾提醒那个监听器里，
    //    而那个一开篇就判 `reminderEnabled`。关掉收尾提醒就顺带把它废了，且静默。
    const offResult = ctx.on('tools/result', onBiliAutoToolResult)
    if (typeof offResult === 'function') offs.push(offResult)
    const sp = ctx.get('systemPrompt')
    if (sp && typeof sp.context === 'function') {
      const off = sp.context({
        name: 'console-bili-auto',
        // 排在收尾提醒（303）之后：两条一起出现时，"该换会话了"读起来是最后一句
        order: 304,
        text: biliAutoContextText,
        interpolate: false,
      })
      if (typeof off === 'function') offs.push(off)
    }
    return () => {
      for (const off of offs) { try { off() } catch { /* 已释放 */ } }
    }
  }

  /**
   * 换会话的**幂等键**：`purpose` + `fromSessionId`。
   *
   * ⭐ 2026-12-13 加（花园接入）：同一个 agent 现在能同时有 office 与 garden 两条绑定，
   *    而这两个 Map（`st.switchState.done` / `st.switchState.inflight`）原来只用
   *    `fromSessionId` 当键。于是：
   *      · office 刚换成功 ⇒ garden 用同一个 from 来换 ⇒ 直接命中"已换过"的缓存，
   *        回一个 **office 的 sessionId** 说"这个会话已经换过了"——花园那边就等于串线了；
   *      · 反过来 garden 在途时，office 的请求会被 `switch-in-progress` 挡掉。
   *    ⇒ 键里带上 purpose。**office 不加前缀**（键与改动前逐字节相同），
   *      这样老调用方的去重口径、甚至进程内已经存在的缓存键都还能对上。
   *
   * @param {string} purpose 缺省 office
   * @param {string} fromSessionId
   */
  const switchKey = (purpose, fromSessionId) => {
    const base = String(fromSessionId || '') || '(no-from)'
    const p = String(purpose || '').trim() || 'office'
    return p === 'office' ? base : `${p}:${base}`
  }

  /**
   * 换会话：开一个新的、投固定开场。**不绑办公室**。
   *
   * ⚠️ 这是 README §2 的第 2、3 步（第 1 步写交接是 Agent 自己做的，插件不管）。
   *
   * ⚠️⚠️ **绑办公室是第 5 步，由新会话自己做**（2026-11-22 用户定，README §2 第 5 步
   *    「新会话看完交接后，把办公室绑定到自己」）。
   *
   *    原来我在这里直接把办公室绑到新会话，看着更"全自动"，但那等于**办公室指向一个
   *    还没接手过的空壳**：新会话起来后要读竞档、读交接，万一读不通、或者它压根没起来，
   *    办公消息就一条条投进那个空壳，而旧会话又已经收不到了。
   *    ⇒ 顺序必须是：新会话先读完、确认能接手，才把办公室绑过来。
   *    插件能做的只是"把新会话叫起来 + 告诉它该接手了"，剩下的交给它自己。
   *
   * ⚠️ 两步任一步失败都要**说清是哪一步**（README §4 最后一条）：
   *    开会话失败 / 投开场失败，两种要能分辨，否则只能看到一句"失败了"。
   *
   * @returns {Promise<{ok: boolean, sessionId?: string, workspace?: string, steps?: object, error?: string}>}
   */
  async function switchSession({ fromSessionId, workspace, purpose }) {
    const sc = ctx.get('sessionController')
    if (!sc || typeof sc.create !== 'function') {
      return { ok: false, error: 'no-session-controller：宿主没提供 sessionController.create，开不了新会话' }
    }

    // ⚠️⚠️ 2026-12-13 修（猫猫复审抓到的 2 行洞）：purpose 必须在这里**归一化一次**
    //    并显式传下去。
    //
    //    原来 `doSwitchSession({ sc, fromSessionId, workspace })` 漏传了它 ⇒
    //    `doSwitchSession` 里的 purpose 恒为 `undefined`，后果不止花园那边：
    //      · `purpose === 'office'` 恒为 false ⇒ **office 换会话也不再累加
    //        `st.biliAuto.switches`**（老功能被这行洞带坏）
    //      · `next` 话术拼出"这一条是 undefined 用途的换会话"
    //      · 回执里多塞一个 `purpose: undefined`（对宿主/JSON 都是脏值）
    //      · garden 的幂等键（`switchKey`）退化成 office 的键 ⇒ 两条绑定共用幂等位
    //    归一化口径与三宿主一致：空/未传 ⇒ 'office'（旧调用方行为与改动前完全一致）。
    const wantPurpose = String(purpose || '').trim() || 'office'

    // ── 防重 / 幂等（修复方案第 7 块「按一次换会话请求做幂等，重复调用返回同一结果」）──
    // ⚠️ 原来这里一条防护都没有：MCP 层连点两次 = 两次 sc.create() = **开两个会话**。
    const ss = st.switchState
    // ⭐ 2026-12-13：幂等键带上 purpose（见 `switchKey` 的注释）。
    //    office 的键与改动前**逐字节相同**（`switchKey` 对 office 不加前缀），
    //    所以老调用方的去重口径一点没变。
    const fromKey = switchKey(wantPurpose, fromSessionId)
    const now = Date.now()

    // ① 已经换成功过 ⇒ 直接回同一个结果（幂等）
    const done = ss.done[fromKey]
    if (done && (now - done.at) < ss.doneTtlMs) {
      return {
        ok: true,
        duplicate: true,
        sessionId: done.sessionId,
        workspace: done.workspace,
        steps: { created: true, prompted: true, reported: true, deduped: true },
        next: `这个会话已经换过了（${done.sessionId}），没有重复开新的。`,
      }
    }
    if (done) delete ss.done[fromKey]   // 过期了顺手清掉

    // ── 自动换会话：要求本会话在当前工作区**先把交接写成功** ──
    //
    // ⚠️ 2026-12-05 加（dot #1204/#1205 转达的 hajimi 决定）：
    //    「仅自动换会话要求同一工作区的交接先写成功；没写好就留在当前会话，不自动开新。
    //      手动点「新建会话」完全照旧，不检查交接。」
    //
    // 怎么分"自动"和"手动"：看这个会话**有没有被自动交接武装过**（`biliAuto.armed`）。
    //    · 有 armed ⇒ 这是 B站私信触发的自动链 ⇒ 必须已写交接
    //    · 没有 armed ⇒ 用户/Agent 主动要换（手动新建）⇒ 不拦
    //   ⚠️ 自动链本身也是"让 Agent 自己调这个工具"（见 bili-auto-handover.mjs 的提醒文本），
    //      所以没有程序化的"自动调用"入口可挂 —— armed 状态是唯一可靠的区分点。
    //
    // ⚠️ 判据是**本 agent 在当前工作区**写过交接（dot #1205：没有"共享交接"，
    //    每份交接归写它的 Agent 和当时的工作区）。
    //
    // 怎么找 armed：`fromSessionId` 可能没传（调用方可以省略）。
    //   ① 有 fromSessionId ⇒ 按它的会话 key 查（最准）
    //   ② 没传 ⇒ 在工作区里找 armed（armed 记录里存了 ws，且只含本插件这一家的会话）
    //   ⚠️ armed 表是**本进程内存**、只存本 agent 的会话 ⇒ 天然不会跨 agent 串。
    const armedOf = (sid) => (sid ? biliAuto.armed.get(remKeyOf(sid) || '') || null : null)
    let armedNow = armedOf(String(fromSessionId || ''))
    if (!armedNow) {
      // 没给 fromSessionId：先算工作区，再在工作区里找一个 armed
      let wsHint = String(workspace || '')
      if (!wsHint) {
        try { wsHint = (await resolveWorkspace('')).cwd || '' } catch { /* 拿不到就空 */ }
      }
      if (wsHint) {
        const norm = (p) => String(p || '').replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase()
        const want = norm(wsHint)
        for (const a of biliAuto.armed.values()) {
          if (norm(a && a.ws) === want) { armedNow = a; break }
        }
      }
    }
    if (armedNow && !armedNow.handoverWritten) {
      return {
        ok: false,
        code: 'handover-required',
        error: '自动交接要求先把当前工作区的交接写成功，再换会话。'
          + '交接没写好就留在当前会话，不自动开新的。（手动新建会话不受这条限制。）',
      }
    }

    // ② 有在途的 ⇒ 挡住并发（连点/重试）
    if (ss.inflight) {
      if ((now - ss.inflightAt) < ss.inflightTtlMs) {
        return {
          ok: false,
          code: 'switch-in-progress',
          error: `正在创建接续会话（${ss.inflight}），请等它完成，不要重复点`,
        }
      }
      // 在途锁活太久 ⇒ 视为卡死，放行本次（⚠️ 别让一次异常把换会话永久锁死）
      ss.inflight = null
    }
    ss.inflight = fromKey
    ss.inflightAt = now

    try {
      return await doSwitchSession({ sc, fromSessionId, workspace, purpose: wantPurpose })
    } finally {
      // ⚠️ 只清自己那一把锁（并发被挡的那次不会走到这里）
      if (ss.inflight === fromKey) { ss.inflight = null; ss.inflightAt = 0 }
    }
  }

  /**
   * 真正的换会话动作（不含防重）。
   * 拆出来是为了让 `switchSession` 的锁/幂等逻辑能包住它而不被 return 语句绕开。
   */
  async function doSwitchSession({ sc, fromSessionId, workspace, purpose }) {
    const ss = st.switchState
    // ⚠️ 2026-12-13：这里**再归一化一次**，不是重复劳动 —— 本函数也可能被别处直接调用，
    //    不能指望每个调用方都记得归一化。口径与 `switchSession` 入口一致。
    //    （猫猫复审的原话：两个入口统一归一化，别只堵一处。）
    const wantPurpose = String(purpose || '').trim() || 'office'
    // ⚠️ 必须与 `switchSession` 用**同一个** `switchKey`（purpose + from），
    //    否则写进去的幂等键和查的键各算各的，等于没做幂等。
    const fromKey = switchKey(wantPurpose, fromSessionId)
    // ⚠️ `resolveWorkspace` 的第二参是**用途**：garden 换会话拿不到 session cwd 时，
    //    必须去认它自己那条 garden 绑定的工作区，不能落到办公室那条（否则花园会话
    //    会被开到办公室目录里）。缺省 office ⇒ 老调用方取到的工作区与改动前一致。
    const resolved = String(workspace || '') ? { cwd: String(workspace), from: 'arg' } : await resolveWorkspace(fromSessionId, wantPurpose)
    const cwd = resolved.cwd
    if (!cwd) {
      // ⚠️ 文案保持与改动前**一字不差**（向后兼容：调用方/测试可能按这句匹配）。
      //    它现在对 garden 也成立 —— `resolveWorkspace` 认的是"这条会话自己的绑定"，
      //    只是措辞里还留着"办公室"（历史包袱，不改，免得动到既有判据）。
      return { ok: false, error: 'no-workspace：会话记录和办公室绑定里都没有工作区。请在调用时显式给 workspace，否则新会话不知道该开在哪' }
    }
    const steps = { created: false, prompted: false }

    // ① 开新会话
    let sessionId = ''
    try {
      const made = await sc.create({ cwd })
      // ⚠️ 两种形态都见过：契约说回 `SessionId` 字符串，维护任务那段写的是读 `.sessionId/.session/.id`。
      //    照宽读一遍，免得契约一变就整条断。
      sessionId = typeof made === 'string' ? made : (made && (made.sessionId || made.id || (made.session && made.session.id))) || ''
      if (!sessionId) throw new Error('create-returned-no-session')
      steps.created = true
    } catch (e) {
      return { ok: false, workspace: cwd, steps, error: `step1-create: ${String((e && e.message) || e)}` }
    }

    // ② 投固定开场（README §2.3：正文一字不改）
    try {
      if (typeof sc.prompt !== 'function') throw new Error('no-prompt')
      await sc.prompt({
        requestId: `console-bili-open-${sessionId}-${Date.now()}`,
        sessionId,
        mode: 'queue',
        content: [{ type: 'text', text: BILI_AUTO_OPEN_PROMPT }],
        clientTimeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      }, AbortSignal.timeout(15000))
      steps.prompted = true
    } catch (e) {
      steps.promptError = String((e && e.message) || e)
    }

    // ③ 只**上报**新会话（登记，让控制面认识它）；**不绑 office** —— 那一步归新会话自己。
    //    ⚠️ 上报失败不拦：新会话自己绑的时候也会顺手报一次（`console_bind_session` 走同一条路）。
    //
    //    ⭐⭐ 这一句就是「garden 换会话不会动 office 绑定」的依据之一（2026-12-13 复核）：
    //       整个换会话链路里**没有任何一次写绑定**（`/bindings` 只被 GET 读）。
    //       `reportSession` 打的是 `POST /sessions`（登记会话），不是 `/bindings`（写绑定）。
    //       ⇒ 无论 purpose 是 office 还是 garden，这里都不可能覆盖/清掉任何一条绑定。
    try {
      await reportSession(sessionId, 'auto-switch')
      steps.reported = true
    } catch (e) {
      steps.reportError = String((e && e.message) || e)
    }

    // ⚠️ 2026-12-13（猫猫审查）：这个计数是 **B 站自动交接链** 的计数，只跟办公室有关。
    //    garden 换一次会话把办公室的连续计数也 +1，会让下一次自动交接的标签打成"第 2 次"，
    //    而实际办公室只换过一次。⇒ 只对 office 累加（与 Antigravity/Codex 两侧口径一致）。
    if (wantPurpose === 'office') st.biliAuto.switches += 1
    const ok = steps.created && steps.prompted
    // ⚠️ 2026-12-05：只在"真换成了"（会话开了、开场也投了）才记幂等 ——
    //    半成品（开了但开场没投）不记，否则重试会被当成"已完成"直接回同一个结果，
    //    那个没开场的空会话就永远补不上开场了。
    if (ok) {
      st.switchState.done[fromKey] = { sessionId, workspace: cwd, at: Date.now() }
      const ttl = st.switchState.doneTtlMs
      // 顺手清过期的，别让这张表无限长
      for (const [k, v] of Object.entries(st.switchState.done)) {
        if (Date.now() - v.at >= ttl) delete st.switchState.done[k]
      }
    }
    return {
      ok, sessionId, workspace: cwd, workspaceFrom: resolved.from, steps,
      // ⚠️ 只在非 office 时多回一格 `purpose` —— office 的回执字段保持与改动前一致
      //    （MCP 那层按字段名解析，能不增就不增）。
      ...(wantPurpose === 'office' ? {} : { purpose: wantPurpose }),
      // ⚠️ 这句是给调用方（Agent）看的下一步，不是给人看的报错。
      //    ⚠️ 2026-12-13（猫猫审查）：必须像 Antigravity/Codex 那样按 purpose 分流 ——
      //    花园换会话若还说"办公室还没绑过去"，会把花园会话引去绑 office（串线），
      //    而它该绑的是 garden。office 那句一字不改。
      next: ok
        ? (wantPurpose === 'office'
          ? `新会话 ${sessionId} 已开在 ${cwd}，开场已投。办公室还没绑过去——那是新会话读完交接后自己做的（README §2 第 5 步）。`
          // 花园这条**不提任何绑定**：本链路不写绑定，绑定归新会话自己按 purpose 决定。
          : `新会话 ${sessionId} 已开在 ${cwd}，开场已投。这一条是 ${wantPurpose} 用途的换会话，办公室绑定没有被动过；新会话的 ${wantPurpose} 绑定由它自己（按 ${wantPurpose} 用途）去绑。`)
        : undefined,
      ...(ok ? {} : { error: `部分步骤失败：${JSON.stringify(steps)}` }),
    }
  }

  // ─────────────── 维护任务：拉待通知、投进专用工作区 ───────────────

  /**
   * 问记忆库有没有「等着投的维护任务通知」，有就投进专用维护工作区。
   *
   * 为什么要它：任务表能建、能领、能交，但**没人主动叫**那个工作区 ⇒
   * 任务躺在库里等人工去领。用户定的分工是「后端建任务＋推通知，插件把通知
   * 投到写死路径的专用工作区」—— 这就是插件那一半。
   *
   * ⚠️ 三条判据：
   *  ① **投递成功才回执**（`POST /tasks/notify/<id>` 带 `ok:true`）——
   *     不回执的话后端会一直以为没投到，同一件事反复推。
   *  ② **失败也回执**（`ok:false` + error）：让后端记一次 attempts 和原因，
   *     而不是永远停在"从没试过"；重试用的是后端的 pending 列表，不是这里自己记。
   *  ③ **会话怎么来**：先查绑定（`purpose='maintenance'`）；没有绑定才用
   *     `sessionController.create({ cwd: maintenanceWorkspace })` 现开一个。
   *     ⚠️ 不开新的优先：每次现开会在界面上堆一串会话，而绑定是用户自己点出来的、
   *     他知道该投哪儿。
   *
   * ⚠️ 这一整段任何失败都只记日志 —— 维护任务是后台活，不能因为它把对话搞挂。
   *
   * ⚠️⚠️ **单飞**（2026-11-18 GPT 评审第 3、4 条指出的真问题）：
   *    这个函数有三个入口，彼此**完全不知道对方的存在**：
   *      ① 开机时拉一次（下面 boot 里）
   *      ② `maintenancePollMs` 定时器每轮一次
   *      ③ HTTP 端点 `/console/maintenance`、`/dsh-maintenance/notify`（控制面/后端推过来时）
   *    三个撞在一起时：**同一批 pending 会被拉两遍、投两遍**。
   *    表现是"维护工作区里同一件事出现两条"，而且投递数翻倍。
   *    上游（后端 pending 列表）不是原子领取，所以只能在插件这一侧先挡住。
   *    ⇒ 在途时共用同一个 Promise，后来者直接拿结果，不再发第二次。
   *
   * ⚠️ 这只是插件侧止血。真正的治理（稳定 requestId + 领取租约 + 回执带凭据）
   *    必须放在后端 —— 见交接里第 3、4 条。
   */
  let maintInflight = null
  let unboundMaintenanceSession = null
  /**
   * 当前这一轮维护投递的取消令牌（`{ cancelled, owner }`）。
   * ⚠️ 2026-12-13（M2）：`cancelled` 由 80 秒硬超时置位，循环每条投递前检查。
   *    这是"超时之后别再往会话里塞东西"的唯一开关 —— 光靠 Promise.race 只结束外层，
   *    底层循环是停不下来的。
   */
  let maintRound = null

  /**
   * 维护链路的诊断落盘。
   *
   * ⚠️ 2026-12-12 加：这条链路失败是**静默**的 —— 后端看到的是
   *    `attempts=0 / last_attempt_at=null`（等于"从没试过"），
   *    而宿主的控制台输出用户看不到。没有这个文件，排查只能靠猜。
   *
   *    写 `<DSH_HOME>/console-host/maint-diag.jsonl`，与 reminder-diag.jsonl 同一个目录。
   *    写失败绝不影响主流程。
   */
  const maintDiagFile = (() => {
    if (cfg.maintDiagFile !== undefined) {
      return cfg.maintDiagFile ? String(cfg.maintDiagFile) : null
    }
    const home = process.env.DSH_HOME
    return home ? path.join(home, 'console-host', 'maint-diag.jsonl') : null
  })()

  /**
   * 诊断目录**只建一次**。
   * ⚠️ 2026-12-13（UC 0.1.1 审查 L2）：原来每条记录都 `fs.mkdirSync(..., {recursive:true})`，
   *    而这条链路默认每 60 秒跑一轮、每轮写 3~5 条 ⇒ 一小时几百次同步建目录调用，
   *    全在插件主线程上。目录不会自己消失，建一次就够。
   *    建失败不抛（盘满/权限问题不该让维护链路陪葬），`maintDiag` 里写文件那步也会兜。
   */
  let maintDiagDirReady = false
  function ensureMaintDiagDir() {
    if (maintDiagDirReady || !maintDiagFile) return
    try {
      fs.mkdirSync(path.dirname(maintDiagFile), { recursive: true })
      maintDiagDirReady = true
    } catch {
      /* 建不出来就算了 —— 下次写文件时还会再试一次，且失败不影响投递 */
    }
  }

  /** 诊断文件体积上限：超过就轮转成 `.old`（只留一代，够排查用）。 */
  const MAINT_DIAG_MAX_BYTES = 2 * 1024 * 1024

  /**
   * ⚠️ 2026-12-13（L2）：体积轮转。
   *    这条文件原来只增不减，长期挂机会一直涨（每轮至少一条 `claimed` 带 300 字符 bodyHead）。
   *    检查时机放在 run_maintenance 里"即将写一条"之前，代价是一次 `statSync`，
   *    比"每轮多写一条"便宜。轮转策略是最朴素的"改名顶掉上一代"：
   *      `maint-diag.jsonl` → `maint-diag.jsonl.old`（旧的 .old 直接被覆盖）
   *    ⇒ 最多占 2 份 = 约 4MB，且永远保留**最近**那一段，这是排查最需要的部分。
   */
  function rotateMaintDiagIfNeeded() {
    if (!maintDiagFile) return
    try {
      const st = fs.statSync(maintDiagFile)
      if (st.size < MAINT_DIAG_MAX_BYTES) return
      const old = `${maintDiagFile}.old`
      try { fs.rmSync(old, { force: true }) } catch { /* 删不掉就尝试直接覆盖写 */ }
      fs.renameSync(maintDiagFile, old)
    } catch {
      /* 文件还不存在 / 改名失败：都不影响主流程，下一轮再试 */
    }
  }

  /**
   * 空轮询降频的状态记忆。
   *
   * ⚠️ 2026-12-13（L2）：正常空轮询（`count === 0` + HTTP 200）原来是**每轮必写一条**，
   *    一小时 60 条、一天 1440 条，而内容几乎完全一样（status 200 / count 0 / 同 URL）。
   *    真正需要留痕的是**状态变化**：从"领到东西"变回"领不到"、
   *    或 HTTP 状态码变了 —— 那才是"链路是不是断了"的证据。
   *    ⇒ 空轮询只在首次、以及从非空转空时写一条；持续空就静默。
   */
  let maintDiagLastEmpty = null   // null=还没写过；true=上次是空轮询

  function maintDiag(tag, extra) {
    if (!maintDiagFile) return
    try {
      // ① 空轮询降频：只有"第一次空"和"从有到无"这两种值得记。
      //    ⚠️ 判断放在这里而不是调用点，是为了让所有 `claimed` 记录口径一致 ——
      //       分散到调用点就会出现"这个分支降频了、那个没降"。
      if (tag === 'claimed') {
        const isEmpty = Number(extra && extra.count) === 0 && Number(extra && extra.status) === 200
        if (isEmpty && maintDiagLastEmpty === true) return    // 持续空：静默
        maintDiagLastEmpty = isEmpty
      } else if (tag === 'deliver-start' || tag === 'receipt-result') {
        // 有活干就说明不空了，下一轮从非空转空时该留一条
        if (tag === 'deliver-start') maintDiagLastEmpty = false
      }

      ensureMaintDiagDir()
      rotateMaintDiagIfNeeded()
      fs.appendFileSync(
        maintDiagFile,
        JSON.stringify({ at: new Date().toISOString(), tag, ...(extra || {}) }) + '\n',
        'utf8',
      )
    } catch {
      /* 诊断写失败不影响投递 */
    }
  }
  /**
   * 维护轮询的"上一轮还没结束"保护。
   *
   * ⚠️⚠️ 2026-12-12 实撞（这是任务卡死的第二个原因，比 inject 那个更隐蔽）：
   *
   *    原来只有 `if (maintInflight) return maintInflight` —— 一旦某一轮
   *    **永不 settle**（宿主的 `sc.create` / `sc.prompt` 不理会传入的 AbortSignal），
   *    这个 `maintInflight` 就永远非空：
   *       · 之后每 60 秒的定时器调用都只是把同一个挂起的 Promise 返回出去
   *       · ⇒ **再也不会发起新的 /tasks/notify/claim**
   *       · 现象：`lease_until` 停在某一刻不再续、`last_attempt_at` 恒 null、
   *         任务永远 `claimable` —— 看起来像"插件死了"，实际是它卡在一个永不返回的 Promise 上。
   *
   *    修法：给上一轮加一个硬性"最长存活时间"。超过就丢弃它、允许开新一轮
   *    （旧那轮即使后来真返回了，`.finally` 里比对身份、不会误清掉新一轮的引用）。
   */
  const MAINT_INFLIGHT_MAX_MS = 90_000
  let maintInflightAt = 0

  /**
   * 带**可清理定时器**的超时包装。
   *
   * ⚠️⚠️ 2026-12-13 加（UC 0.1.1 审查 M2）：原来三处都是裸 `new Promise((_, reject) =>
   *    setTimeout(...).unref?.())` —— `unref()` 只保证"这个定时器不挡进程退出"，
   *    **它不会因为 work 先返回而消失**。于是每次正常投递都会留下一个还活着的定时器，
   *    60 秒一轮、每轮几条通知，这些定时器会一直累积到各自到期才释放。
   *
   *    这条比"内存涨一点"更严重的后果是：`setTimeout` 回调里如果拿着旧的闭包
   *    （比如旧的 `unboundMaintenanceSession` 引用），到点触发时改的是早就过期的状态。
   *
   *    修法：`finally` 里无条件 `clearTimeout` —— 无论 work 成功、失败还是超时，
   *    定时器都在这一刻被收掉。三处（guard / sc.create / sc.prompt）统一走这一个函数。
   *
   * @param {Promise} work 真正的工作
   * @param {number} ms 超时毫秒
   * @param {string} reason 超时时的错误消息
   * @param {Function} [onTimeout] 超时瞬间的钩子（用来置取消标志）
   */
  async function withDeadline(work, ms, reason, onTimeout) {
    let timer = null
    try {
      return await Promise.race([
        work,
        new Promise((_, reject) => {
          timer = setTimeout(() => {
            try { if (typeof onTimeout === 'function') onTimeout() } catch { /* 钩子失败不影响超时本身 */ }
            reject(new Error(reason))
          }, ms)
          // 仍然 unref：不挡进程退出（但这**不是**清理手段，清理在 finally）
          if (typeof timer.unref === 'function') timer.unref()
        }),
      ])
    } finally {
      if (timer) clearTimeout(timer)
    }
  }

  function pullMaintenanceNotices() {
    const now = Date.now()
    if (maintInflight) {
      // 上一轮还在合理时间内 ⇒ 复用它，别并发起第二轮（后端是原子领取，并发没意义）
      if (now - maintInflightAt < MAINT_INFLIGHT_MAX_MS) return maintInflight
      // 超过上限还没结束 ⇒ 认为它卡死了，丢弃引用、开新一轮
      warn('维护轮询上一轮超过', MAINT_INFLIGHT_MAX_MS, 'ms 未结束，丢弃并重开')
      // ⚠️ 2026-12-13（M2）：丢弃引用时要**同时叫停那一轮**，否则它会在后台
      //    继续跑 `for (const n of pending)` 循环 —— 与新一轮并发投递，
      //    两边一起改 `unboundMaintenanceSession`，往同一个维护会话交错塞消息。
      if (maintRound && maintRound.owner === maintInflight) maintRound.cancelled = true
      maintInflight = null
    }
    maintInflightAt = now

    // ⚠️⚠️ 2026-12-13 加（UC 0.1.1 审查 M2 的核心）：**取消令牌**。
    //
    //    原来 `Promise.race([work, guard])` 在 80 秒超时后只结束外层、清空
    //    `maintInflight`，而 `work`（`doPullMaintenanceNotices`）**仍在后台继续跑**
    //    `for (const n of pending)`。单轮 limit 是 20 条、每条 sc.prompt 最长 20 秒 +
    //    回执 6 秒 ⇒ 最坏一轮能跑几分钟。而下一轮 60 秒轮询照常启动
    //    ⇒ 两轮并发，共享修改 `unboundMaintenanceSession`、向同一个维护会话交错投递。
    //    现象是"同一件事投两遍""会话里两条不相干的提示词交叉"。
    //
    //    修法：这一轮带一个 `cancelled` 标志，超时时置位；底层循环**每条投递前检查**
    //    并提前中止。已经发出去的回执照常发（不回执会让后端无限重试）。
    const round = { cancelled: false, owner: null }
    maintRound = round

    const work = doPullMaintenanceNotices(round)
    let mine = null
    mine = withDeadline(work, 80_000, 'maintenance-round-timeout', () => { round.cancelled = true })
      .catch((e) => {
        warn('维护轮询异常：', String((e && e.message) || e))
        return { ok: false, reason: String((e && e.message) || e) }
      })
      .finally(() => {
        // ⚠️ 只清自己这一轮的引用：若已被新的轮次接手，别把它的引用清掉。
        if (maintInflight === mine) maintInflight = null
        if (maintRound === round) maintRound = null
      })
    round.owner = mine
    maintInflight = mine
    return maintInflight
  }

  async function doPullMaintenanceNotices(round = null) {
    // ⚠️ 2026-12-13（M2）：这一轮的取消令牌。`round` 为 null 时（老调用方/测试直接调）
    //    造一个永不取消的哑令牌，行为与改动前一致。
    const rnd = round || { cancelled: false }
    const isCancelled = () => rnd.cancelled === true
    if (cfg.maintenanceWorkspace === false) return { ok: false, reason: 'disabled' }
    const defaultMaintDir = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')), '../../../local/maintenance')
    const maintWorkspace = (typeof cfg.maintenanceWorkspace === 'string' && cfg.maintenanceWorkspace.trim())
      ? cfg.maintenanceWorkspace.trim()
      : defaultMaintDir
    try { fs.mkdirSync(maintWorkspace, { recursive: true }) } catch { /* 建目录失败后面照常报错 */ }
    try {
      const mb = await memoryBase()
      if (!mb) { maintDiag('no-memory-backend'); return { ok: false, reason: 'no-memory-backend' } }

      // ⚠️ **领取**（POST /tasks/notify/claim），不是"看一眼"（2026-11-18 GPT 评审第 3 条）：
      //    看一眼不占位 ⇒ 三个入口同时看，各自都以为"还没人投过" ⇒ 同一批投三遍。
      //    领取是原子的：后端给每条打上 notify_token + 到期，回执必须原样带回。
      const r = await fetch(`${mb}/tasks/notify/claim`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        // ⚠️ 2026-12-13（M2）：单轮领取上限 20 → 5。
        //    20 条 × 每条最坏 26 秒（prompt 20s + 回执 6s）远超整轮 80 秒上限，
        //    必然出现"超时了但循环还在跑"。5 条 × 26s = 130s 仍可能超，
        //    但配合下面的取消令牌，超时后能立刻停手（剩下一轮再领）。
        //    要放大得先改整轮上限，两个数字是一对。
        body: JSON.stringify({ owner: cfg.agentId, limit: 5 }),
        signal: AbortSignal.timeout(8000),
      })
      let j = null
      try {
        j = await r.json()
      } catch (e) {
        maintDiag('claim-json-failed', { status: r.status, err: String(e?.message || e) })
        return { ok: false, reason: 'claim-json-failed' }
      }
      // ⚠️⚠️ 2026-12-12 实撞（这是整条链路卡死的**真正根因**）：
      //
      //    后端 `claim_notifications` 返回的是 `{ ok, count, items: [...] }`，
      //    而这里原来读的是 `j.claimed` —— 那个字段**根本不存在**，永远是 undefined，
      //    于是 `pending` 恒为空数组，函数直接 `return { delivered: 0 }` 收工。
      //
      //    后果是个很难看出来的死锁：
      //      · 后端那边**已经把通知租给它了**（lease_owner / notify_token / lease_until 都写了）
      //      · 插件却以为"没领到"，什么都不投、也不发回执
      //      · 租约因此一直占着，下一轮 claim 因为 `lease_until > now` 被拒
      //      · ⇒ 每 60 秒循环一次：后端续租、插件报 count=0、任务永远 claimable
      //
      //    排查时最迷惑的地方：诊断里 `count=0` 与库里 token 每轮都在变**同时成立** ——
      //    看起来像"两个调用者"，实际是同一个调用：后端给了、插件没认。
      //
      //    兼容写法：两个字段都认（`items` 是当前正本，`claimed` 留给历史后端）。
      const pending = (j && (j.items || j.claimed)) || []
      maintDiag('claimed', {
        status: r.status,
        count: pending.length,
        // ⚠️ 2026-12-12：把实际请求的 URL 和原始响应体也记下来 ——
        //    "插件报 count=0 但手动 curl 能领到"这种矛盾，只能靠这两项分辨：
        //    是打错了地址，还是后端真的判它领不到。
        url: `${mb}/tasks/notify/claim`,
        bodyHead: JSON.stringify(j).slice(0, 300),
      })
      if (!pending.length) return { ok: true, delivered: 0 }

      // 只有成功读取绑定列表并确认无目标时，才能首次创建维护会话。
      let target = null
      let sc
      let created = false
      let targetErr = ''
      try {
        const reply = await call('/bindings', { timeoutMs: 4000 })
        maintDiag('bindings', { ok: reply.ok, status: reply.status, hasArray: Array.isArray(reply.data?.bindings) })
        if (!reply.ok || !Array.isArray(reply.data?.bindings)) {
          throw new Error(`bindings-unavailable: HTTP ${reply.status}`)
        }
        const binding = reply.data.bindings.find(
          (entry) => entry?.agentId === cfg.agentId && entry.purpose === cfg.maintenancePurpose,
        )
        const prevSessionId = binding?.sessionId || null
        const wantFresh = cfg.freshMaintenanceSession !== false
        sc = ctx.get('sessionController')
        maintDiag('session-controller', {
          hasSc: !!sc,
          hasCreate: !!(sc && typeof sc.create === 'function'),
          hasPrompt: !!(sc && typeof sc.prompt === 'function'),
          prevSessionId,
          wantFresh,
        })
        if (!wantFresh && prevSessionId) {
          target = prevSessionId
          unboundMaintenanceSession = null
        } else if (!sc || typeof sc.create !== 'function' || typeof sc.prompt !== 'function') {
          if (prevSessionId && sc && typeof sc.prompt === 'function') {
            target = prevSessionId
          } else {
            targetErr = 'no-session-controller'
          }
        } else {
          if (!unboundMaintenanceSession) {
            // ⚠️ 2026-12-12：`sc.create` 同样加硬超时。它会拉起一个真会话，
            //    宿主忙或磁盘慢时可能很久不返回；没有超时就会把整轮投递吊死，
            //    连带所有回执都发不出去（现象与 prompt 挂住完全一样）。
            const made = await withDeadline(
              sc.create({ cwd: maintWorkspace }),
              30000,
              'create-session-timeout-30s',
            )
            const id = made?.sessionId || made?.session?.id || made?.id
            if (typeof id !== 'string' || !id) throw new Error('create-returned-no-session')
            unboundMaintenanceSession = id
            created = true
          }
          // Keep the same session available if registration or binding has to be retried.
          const sessionId = unboundMaintenanceSession
          await reportSession(sessionId, 'maintenance')
          const result = await call('/bindings', {
            method: 'POST',
            body: {
              agentId: cfg.agentId,
              purpose: cfg.maintenancePurpose,
              sessionId,
              host: st.hostPort,
              hostName: cfg.hostName,
              expectedVersion: binding?.version ?? 0,
            },
            timeoutMs: 6000,
          })
          if (!result.ok || result.data?.ok !== true || result.data.binding?.sessionId !== sessionId) {
            throw new Error(`maintenance-bind-failed: ${result.data?.code || result.status}`)
          }
          target = sessionId
          unboundMaintenanceSession = null
          // 新维护会话成功接管绑定后，直接清理 DSH 原生会话目录下的旧维护会话文件夹
          // （~/.dsh/sessions/<workspace>/<prevSessionId>），不依赖任何外挂删除插件。
          if (prevSessionId && prevSessionId !== sessionId && /^session-[0-9a-zA-Z_-]{8,}$/.test(prevSessionId)) {
            const sessionsRoot = process.env.DSH_SESSIONS_DIR
              || path.join(os.homedir(), '.dsh', 'sessions')
            try {
              if (fs.existsSync(sessionsRoot)) {
                let removed = 0
                for (const ent of fs.readdirSync(sessionsRoot, { withFileTypes: true })) {
                  if (!ent.isDirectory()) continue
                  const targetDir = path.join(sessionsRoot, ent.name, prevSessionId)
                  if (fs.existsSync(targetDir)) {
                    fs.rmSync(targetDir, { recursive: true, force: true })
                    removed += 1
                  }
                }
                if (removed > 0) {
                  say(`已清理旧维护会话目录（${removed} 处）：`, prevSessionId)
                }
              }
            } catch (e) {
              warn('清理旧维护会话目录失败（不影响新任务投递）：', prevSessionId, String(e?.message || e))
            }
          }
        }
      } catch (e) {
        targetErr = String(e?.message || e)
      }

      const renderMaintPrompt = async (n) => {
        // 优先从后端通用接口拉取同一套 Git 正本渲染结果（保证所有宿主口径完全一致）
        // 字段名与后端 claim_notifications 的返回对齐：camelCase 的 taskId / notifyToken。
        // 兼容旧写法 snake_case（历史后端）。2026-12-14 实撞：只读 n.task_id 导致
        // 任务书里 {{taskId}} 渲染成空串（/tasks//claim），且回执 notifyToken 传 null。
        const taskId = n.taskId || n.task_id || ''
        try {
          if (!taskId) throw new Error('notify-missing-taskId')
          const pr = await fetch(`${mb}/tasks/${encodeURIComponent(taskId)}/prompt`, {
            headers: { 'x-mem3-agent': cfg.agentId },
            signal: AbortSignal.timeout(4000),
          })
          if (pr.ok) {
            const pj = await pr.json()
            if (pj?.ok && typeof pj.prompt === 'string' && pj.prompt.trim()) {
              return pj.prompt.trim()
            }
          }
        } catch { /* 旧后端或超时时无缝回退本地 Git 正本 */ }
        const isDream = String(n.kind || '') === 'dream'
        const fileName = isDream ? 'maint-dream.md' : 'maint-digest.md'
        let tpl = ''
        try {
          tpl = fs.readFileSync(new URL(`../../../prompts/${fileName}`, import.meta.url), 'utf8').trim()
        } catch {
          tpl = isDream
            ? '【维护任务 · 静态层做梦回看（dream）｜完全自主闭环】任务 ID：{{taskId}}（{{total}} 条候选），后端：{{memoryBase}}，身份头：x-mem3-agent: {{agentId}}。全程自主完成，不问{user}、不等审核：POST /tasks/{{taskId}}/claim → 逐条 GET /get?id=<id>&noheat=1 → 逐条判定（revive/keep/rewrite/merge/archive）→ POST /tasks/{{taskId}}/submit（token 与 result 平级）→ POST /tasks/{{taskId}}/apply，成功即完成、不再调 complete；rewrite/merge 只进 /dream/pending 待办清单，本任务不改正文。'
            : '【维护任务 · 竞争档提炼整理（digest）｜完全自主闭环】任务 ID：{{taskId}}（{{total}} 条候选），后端：{{memoryBase}}，身份头：x-mem3-agent: {{agentId}}。全程自主完成，不问{user}、不等审核：POST /tasks/{{taskId}}/claim → 逐条 GET /get?id=<id>&noheat=1 → 自主判断归属（进特定 Agent 永久层 / 共享永久层 / 静态层热区 / 归档）→ POST /tasks/{{taskId}}/submit（token 与 result 平级）→ POST /tasks/{{taskId}}/apply，成功即完成、不再调 complete。'
        }
        const filled = tpl
          .replaceAll('{{taskId}}', String(taskId))
          .replaceAll('{{total}}', String(n.total ?? 0))
          .replaceAll('{{memoryBase}}', String(mb || ''))
          .replaceAll('{{agentId}}', String(cfg.agentId || ''))
        return addressTemplate(filled)
      }

      let delivered = 0
      let deliveryError = targetErr
      maintDiag('deliver-start', { pending: pending.length, target, targetErr })
      for (const n of pending) {
        // ⚠️⚠️ 2026-12-13（M2）：每条投递**之前**先看这一轮是否已被叫停。
        //
        //    80 秒硬超时只结束外层 Promise，底层这个循环是停不下来的 ——
        //    不停就会与下一轮并发，两边一起改 `unboundMaintenanceSession`、
        //    往同一个维护会话交错塞提示词。
        //    ⇒ 超时后立刻停手：剩下的通知**不回执**（不回执 = 没投，后端会重领），
        //      让下一轮干净地接过去。这比"投一半又并发一轮"明确得多。
        //    ⚠️ 已经发出去的那几条回执照常发（在循环体后半段，不在这里）。
        if (isCancelled()) {
          maintDiag('deliver-cancelled', { remaining: pending.length - delivered, target })
          break
        }
        // ⚠️ 2026-12-12 实撞：`renderMaintPrompt` 若抛异常，循环会整个中断，
        //    后面所有通知的回执都发不出去 ⇒ 后端看到 attempts=0（等于"从没试过"），
        //    于是无限重试。这里兜住，渲染失败也要走完回执那一步。
        let line = ''
        try {
          line = await renderMaintPrompt(n)
        } catch (e) {
          deliveryError ||= 'render-prompt-failed'
          maintDiag('render-failed', { id: n.id, err: String(e?.message || e) })
          warn('维护任务提示词渲染失败：', n.id, String(e?.message || e))
        }
        maintDiag('rendered', { id: n.id, len: line.length })
        let ok = false
        let err = targetErr      // 拿不到会话时，每条都算"这次没投"，**但必须回执**
        let code = targetErr ? 'no-session' : null
        if (!line && !targetErr) {
          // 渲染不出来就别试图投递，直接按失败回执。
          err = 'render-prompt-failed'
          code = 'prompt-failed'
        } else if (!targetErr) {
          try {
            if (sc && typeof sc.prompt === 'function') {
              // ⚠️⚠️ 2026-12-12 实撞：`sc.prompt` 收了一个 AbortSignal.timeout(15000)，
              //    但**宿主的实现不一定理会它**。一旦它永不 settle，这一轮
              //    `doPullMaintenanceNotices` 就永远不返回 ⇒ 回执永远发不出去 ⇒
              //    任务永远停在 claimable，而 `last_attempt_at` 恒为 null
              //    （后端看到的是"从没试过"，只能无限重领，每 60 秒空转一次）。
              //    ⇒ 外面再套一层硬超时：到点就当失败处理，保证回执照发。
              await withDeadline(
                sc.prompt({
                  // ⚠️ **稳定 ID**：一条通知永远同一个 requestId（2026-11-18 GPT 评审第 3 条）。
                  //    原来拼了 `Date.now()` ⇒ 同一条通知每次重投都换 ID ⇒
                  //    宿主即便支持去重也认不出来，结果就是重复投递。
                  //    ID 里只放通知自身的 id：它才是"这件事的唯一身份"，
                  //    重试是同一件事的又一次尝试，不是新的一件事。
                  requestId: `console-maint-${n.id}`,
                  sessionId: target,
                  mode: 'queue',
                  content: [{ type: 'text', text: line }],
                  clientTimeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
                }, AbortSignal.timeout(15000)),
                20000,
                'prompt-timeout-20s',
              )
              ok = true
            } else {
              err = 'no-session-controller.prompt'
              code = 'no-session-controller'
            }
          } catch (e) {
            err = String((e && e.message) || e)
            // ⚠️ 结构化原因（GPT 评审第 4 条）：光有字符串，事后只能靠眼睛认。
            //    'timeout' / 'aborted' 是临时故障，值得退避重试；
            //    'no-session*' 是配置问题，人修好才可能好。
            code = /timeout|aborted|ETIMEDOUT/i.test(err) ? 'timeout' : 'prompt-failed'
          }
        }
        // ⚠️⚠️ 回执**无论如何都要发**（2026-11-18 实撞）：
        //    原来"拿不到会话就提前 return"，于是这几十条通知**一条回执都没发** ⇒
        //    后端看到的是 attempts=0、last_error=null，等于"从没试过"。
        //    后果：它会一直重试、永远学不到"这个宿主投不了"，而排查时也看不出问题在哪。
        //    ⇒ 失败也要记 attempts 和原因，让后端能判断"是不是该停手了"。
        // ⚠️ 并且要**带回 notify_token**：后端靠它认"这一笔是我领的"，
        //    对不上就说明被别人接手了（409），不能覆盖别人。
        const notifyToken = n.notifyToken || n.notify_token || null
        maintDiag('receipt-sending', { id: n.id, ok, code, err })
        try {
          const receipt = await fetch(`${mb}/tasks/notify/${n.id}`, {
            method: 'POST',
            headers: { 'content-type': 'application/json' },
            body: JSON.stringify({ ok, error: err || null, errorCode: code, notifyToken }),
            signal: AbortSignal.timeout(6000),
          })
          const result = await receipt.json()
          maintDiag('receipt-result', { id: n.id, status: receipt.status, result })
          if (!receipt.ok || result?.ok !== true) {
            throw new Error(result?.code || `HTTP ${receipt.status}`)
          }
          if (ok) delivered += 1
        } catch (e) {
          deliveryError ||= 'notification-receipt-failed'
          warn('维护通知回执失败：', n.id, String(e?.message || e))
        }
        if (!ok) deliveryError ||= code || 'notification-delivery-failed'
      }
      if (delivered) say(`维护通知已投递 ${delivered} 条`, created ? '(新开的维护会话)' : `(${target})`)
      else if (targetErr) warn('维护通知投不出去：', targetErr)
      return { ok: !deliveryError, delivered, target, created, reason: deliveryError || undefined }
    } catch (e) {
      warn('拉维护通知失败（不影响对话）：', String((e && e.message) || e))
      return { ok: false, reason: String((e && e.message) || e) }
    }
  }

  // ─────────────── 反向端点（门牌号）───────────────

  /**
   * 唤醒该送到哪个会话 —— **问控制面要最新绑定**，不用"最后上报的那个"。
   *
   * ⚠️ 为什么不能用自己的 `st.sessionId`（2026-11-17 gpt 验收第 3 条）：
   *    那个值是**最后一次工具调用的会话**，跟"办公事件该投给谁"是两个概念。
   *    实测：绑定是 `bound-office`，最后上报的是 `last-used-other-session`，
   *    结果叫醒了后者 —— 用户改绑之后消息仍然敲到旧窗口，而且看不出是错的。
   *    架构 §7 写的是「办公消息仍先落账，随后按**最新有效的办公绑定**唤醒」，
   *    ⇒ 正本是控制面的 `bindings.json`，所以每次都现问，不缓存。
   *
   * @returns {Promise<{sessionId:string, version:number}|null>}
   */
  async function resolveTarget(purpose) {
    const want = String(purpose || 'office')
    try {
      const r = await call('/bindings', { timeoutMs: 4000 })
      const list = (r.data && r.data.bindings) || []
      const b = list.find((x) => x && x.agentId === cfg.agentId && x.purpose === want)
      if (b && b.sessionId) return { sessionId: String(b.sessionId), version: Number(b.version) || 0 }
    } catch (e) {
      warn('问控制面要绑定失败（不影响对话）：', String((e && e.message) || e))
    }
    return null
  }

  /**
   * 叫醒一个会话。
   *
   * 寻址顺序（照架构 §7）：
   *   ① 控制面的**当前绑定** —— 唯一正本；
   *   ② 没绑定时 **不叫**（回 ok:false ＋ 说清原因），**不回落到"最后上报的会话"**：
   *      那种回落在改绑后就是敲错窗口，而且看着像成功。
   *
   * ⚠️ 第二个参数 `signal` **必须传**：契约里它是位置参数 `prompt(request, signal)`，
   *    不传宿主内部 `signal.throwIfAborted()` 会抛错 ⇒ 叫醒整个失败。
   */
  async function wake(why, opts = {}) {
    const sc = ctx.get('sessionController')
    if (!sc || typeof sc.prompt !== 'function') {
      warn('拿不到 sessionController，叫不醒')
      return { ok: false, reason: 'no-session-controller', deliveryMode: '' }
    }
    // ⚠️ 2026-12-13：`opts.purpose` 现在真的会带值（office / garden / maintenance），
    //    同一个 agent 会同时存在多条绑定 ⇒ 必须按 purpose 各找各的，绝不能串线。
    //    不传时仍回落 office（`resolveTarget` 里那层兜底没动），旧调用方行为不变。
    const target = await resolveTarget(opts.purpose)
    if (!target) {
      warn('没有有效绑定 ⇒ 没人可叫；事件在账本里，等绑定后自己来读')
      return { ok: false, reason: 'no-binding', deliveryMode: '' }
    }
    // 推来的请求带了"它以为的"目标/版本 ⇒ **对一下**：对不上说明中途改过绑，
    // 这次照样投**当前**绑定（旧目标保持安静），并在日志里留一行差异。
    if (opts.expectSessionId && opts.expectSessionId !== target.sessionId) {
      warn(`请求指向 ${opts.expectSessionId}，当前绑定已是 ${target.sessionId}（改绑途中，按最新绑定投递）`)
    }
    // ⭐ 2026-12-17 联调优化（硬要求）：花园唤醒（purpose='garden'）**必须插话进当前轮，禁止排队**：
    //    DSH 的 sessionController.prompt 支持 mode:'steer'（agent.steer → inbox.next-step，下一次
    //    pre-step 就被当前轮认领；空闲时同样立即开始新一轮）。office / maintenance 保持
    //    mode:'queue' 原样不动（办公室通路保持原样）。
    //    若宿主/控制器不认 steer（抛错或明确拒绝），回执写清 deliveryMode 与原因，由服务侧如实报阻塞。
    const mode = opts.purpose === 'garden' ? 'steer' : 'queue'
    try {
      const r = await sc.prompt({
        requestId: `console-wake-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`,
        sessionId: target.sessionId,
        mode,
        content: [{ type: 'text', text: String(why) }],
        clientTimeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      }, AbortSignal.timeout(15000))
      // 2026-12-17 花园忙时插话（Codex #1518）：回执不能仅凭请求参数判成功——控制器明确拒收（accepted===false）
      // 时如实回 ok:false（服务侧按未投递记，不冒充已插话）。
      if (r && r.accepted === false) {
        return { ok: false, sessionId: target.sessionId, version: target.version, deliveryMode: mode, accepted: false, reason: `wake-rejected: 控制器拒收 mode=${mode}` }
      }
      st.wakes += 1
      st.lastWake = { sessionId: target.sessionId, version: target.version, at: new Date().toISOString(), mode }
      return { ok: true, sessionId: target.sessionId, version: target.version, deliveryMode: mode, accepted: r?.accepted !== false }
    } catch (e) {
      warn('叫醒失败：', String((e && e.message) || e))
      return { ok: false, reason: `wake-error: ${String((e && e.message) || e)}`, deliveryMode: mode, errorCode: e?.code || null }
    }
  }

  async function steer(text) {
    const sc = ctx.get('sessionController')
    if (!sc || typeof sc.prompt !== 'function') return { ok: false, reason: 'no-session-controller' }
    const target = await resolveTarget('office')
    if (!target) return { ok: false, reason: 'no-binding' }
    try {
      await sc.prompt({
        requestId: `console-steer-${Date.now()}-${Math.random().toString(36).slice(2, 10)}`,
        sessionId: target.sessionId,
        mode: 'steer',
        content: [{ type: 'text', text: String(text) }],
        clientTimeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
      }, AbortSignal.timeout(15000))
      st.steers += 1
      return { ok: true, sessionId: target.sessionId }
    } catch (e) {
      return { ok: false, reason: String((e && e.message) || e) }
    }
  }

  function rememberEvent(id) {
    if (!id) return true                 // 没带 id 的不去重（宁可多叫一次也别漏）
    if (st.seen.has(id)) return false
    st.seen.add(id)
    st.seenOrder.push(id)
    while (st.seenOrder.length > cfg.dedupeSize) {
      const old = st.seenOrder.shift()
      st.seen.delete(old)
    }
    return true
  }

  /**
   * 处理一次唤醒（两个端点前缀共用这一段）。
   *
   * ⚠️⚠️ 去重必须同时满足两条，缺一条就是 gpt 抓到的那个坑：
   *
   *  ① **先叫、后记**（第一轮第 4 条）：原来先 `rememberEvent(id)` 再 `wake()`，
   *     叫醒失败时 id 已经进了集合 ⇒ 对方重试直接回 `{ok:true, duplicate:true}`，
   *     看着像成功、实际一次没叫。失败必须能被重试。
   *
   *  ② **在途也要挡住**（第二轮第 3 条）：只做 ① 的话，同一个 eventId 并发来两次，
   *     两次都能通过 `seen` 检查（都还没记），然后各自 `await wake()`
   *     ⇒ **叫醒两次**。gpt 实测：`prompt` 里加 150ms 延迟，两次 `prompt`、两个成功回执。
   *     只靠"检查 seen"挡不住并发，因为检查和写入之间隔着 await。
   *     ⇒ 用一个**在途集合**：进门先占位，占到了才叫；叫完按结果决定转进 `seen` 还是释放。
   *       占位是**同步**的（没 await），所以并发第二个必然看到它。
   *
   * ⚠️ 失败时**释放**占位而不是留着：这一轮失败的通知要能被对方重试（第 ①条）。
   */
  async function handleWake(body, opts = {}) {
    // ⭐ 2026-12-13：purpose 从**请求体**读（调用方显式给），缺省回落 office。
    //    统一规则（三个宿主一致）：`String(body.purpose || '').trim() || 'office'`。
    //    ⚠️ 不传 purpose 的老调用方 ⇒ 恒为 'office' ⇒ 查的绑定、投的话术与改动前**完全一致**。
    //    ⚠️ `opts.purpose` 仍然作为**兜底**保留（`/dsh-office/online` 这类内部调用会带它），
    //       但优先信请求体：body 才是外部调用方真实意图的载体。
    const purpose = String(body.purpose || '').trim() || String(opts.purpose || '').trim() || 'office'
    const eventId = body.eventId ? String(body.eventId) : ''
    // ⚠️ 去重键按 purpose 分开（2026-12-13）：同一个 agent 现在可能同时收 office 与 garden
    //    两条投递，两边的 eventId 来自不同生产方、**不保证不撞**。若共用一个键，
    //    后到的那条会被当成"重复"直接丢掉，回执还是 ok:true —— 典型串线且看不出错。
    //    office 保持裸 eventId 不变（`/console/steer` 等旧路径记的也是它，不能改口径）。
    const dedupeKey = purpose === 'office' ? eventId : (eventId ? `${purpose}:${eventId}` : '')
    // ① 已经叫醒过 ⇒ 直接回重复（这次不再叫）。**这一档才能回 ok:true**
    if (dedupeKey && st.seen.has(dedupeKey)) return { ok: true, duplicate: true }
    // ② 正在叫（另一个请求已经占位）⇒ **不能回 ok:true**（2026-11-17 gpt 第三轮第 2 条）
    //
    //    ⚠️⚠️ 原来这里回的是 `{ok:true, duplicate:true, inflight:true}`，
    //    办公室把它记成 `delivered[].wake=true` + 防重表里记"这个目标叫过"。
    //    而它**根本不知道**在途那一次成没成 —— 实测：第一个 `prompt` 等 250ms 后抛错，
    //    第二个回执却是"成功" ⇒ 办公室以为叫过了，宿主恢复后重发被
    //    「这个目标已经叫醒过」挡掉，**这条唤醒彻底丢掉**。
    //
    //    ⇒ 在途的正确答复是 **ok:false**（"这次没有替你叫，去重试"）：
    //      办公室会记成 `silent`（该叫、这次没叫成），重发时照样会再推一次。
    //      如果第一个最后成功了，它自己会把事件记进 `seen`，后来的重复会被第 ① 档挡住 ——
    //      两个请求的结论因此**都对**。
    if (dedupeKey && st.inflight.has(dedupeKey)) {
      return { ok: false, reason: 'inflight', inflight: true }
    }
    // ③ 占位（同步，中间没有 await ⇒ 并发第二个一定看得见）
    if (dedupeKey) st.inflight.add(dedupeKey)
    try {
      // ⚠️ 2026-11-19 用户报的：「有事情需要你看一眼」跟他说的话混在一起，分不清是谁发的。
      //    这句是**办公室的唤醒话术**，不是用户的话 ⇒ 前面必须带来源标识。
      //    `body.text`／`body.why` 是调用方明确写的正文，照原样用（那是它自己的意思）；
      //    只有落到这句兜底话术时才加抬头。
      //
      // ⭐⭐ 2026-12-13 花园直塞：`purpose="garden"` 且 `body.text` 非空时，
      //    投进会话的正文**直接用 body.text 原文**，一个字的模板都不套。
      //    为什么：花园简报是 VR 花园模块自己写好的正文（"今天这株该浇水了"这类），
      //    它跟办公室事件是两回事 —— 套上 `【办公室自动提醒｜不是{user}发的】` 的寻址话术
      //    会把它变成"让你去 office_call 读消息"，花园会话照着做就读错地方了。
      //    反过来，只要不是 garden、或 body.text 为空，就**整条走原来的逻辑**（含兜底话术）。
      const gardenDirect = purpose === 'garden' && String(body.text || '').trim() !== ''
      const why = gardenDirect
        ? String(body.text)
        : String(body.text || body.why || (
          body.reason === 'called-online'
            ? addressTemplate('【办公室自动提醒｜不是{user}发的】{user}在办公室叫你上线，进来自己上线')
            : addressTemplate('【办公室自动提醒｜不是{user}发的】有事情需要你看一眼')
        ))
      const r = await wake(why, {
        purpose,
        expectSessionId: body.sessionId ? String(body.sessionId) : '',
        expectVersion: body.bindingVersion != null ? Number(body.bindingVersion) : undefined,
      })
      if (r.ok) rememberEvent(dedupeKey)     // 只有真叫醒了才转进 seen
      // ⭐ B 站私信自动交接：只在**这条唤醒真是 B 站私信**时才判用量（README §1）。
      //    ⚠️ 放在 `wake` 成功之后：没叫醒就没有"这一轮"，提醒也无处武装。
      //    ⚠️ **要 await**（2026-11-22 自查）：它内部可能要问一次绑定（会话记录里没 cwd 时），
      //       不 await 的话武装动作会晚于唤醒回执 ⇒ 紧接着那次请求的上下文里还没有这句话，
      //       等于“提醒晚了一轮”。代价最多一次 /bindings（4s 超时），而且只在缺 cwd 时才发。
      //    失败静默（函数内部自己兜），绝不影响唤醒结论。
      //    ⚠️ 2026-12-13：只在 office 唤醒上判（B 站私信只会走办公室那条绑定）。
      //       garden 唤醒跟私信无关，别往花园会话身上挂办公室的自动交接提醒。
      if (purpose === 'office' && r.ok && r.sessionId) await maybeArmBiliAuto(r.sessionId, eventId)
      return r
    } finally {
      // 成功：已经进 seen（再留着 inflight 没意义）；失败：释放，让重试能进来
      if (dedupeKey) st.inflight.delete(dedupeKey)
    }
  }

  async function readBody(req, limit = 64 * 1024) {
    let n = 0
    const chunks = []
    for await (const c of req) {
      n += c.length
      if (n > limit) throw new Error('body too large')
      chunks.push(c)
    }
    return chunks.length ? JSON.parse(Buffer.concat(chunks).toString('utf8')) : {}
  }

  function jsonRes(res, code, obj) {
    const b = Buffer.from(JSON.stringify(obj), 'utf8')
    res.writeHead(code, { 'content-type': 'application/json; charset=utf-8', 'content-length': b.length })
    res.end(b)
  }

  const server = http.createServer(async (req, res) => {
    const url = new URL(req.url || '/', 'http://127.0.0.1')
    if (req.method === 'GET' && url.pathname === '/console/status') {
      return jsonRes(res, 200, { ok: true, state: snapshot() })
    }
    if (req.method === 'GET' && url.pathname === '/console/workspaces') {
      try {
        const workspaces = collectDshWorkspaces()
        return jsonRes(res, 200, { ok: true, agentId: cfg.agentId, updatedAt: Date.now(), workspaces })
      } catch (e) {
        return jsonRes(res, 500, { ok: false, error: String(e?.message || e), workspaces: [] })
      }
    }
    if (req.method !== 'POST') return jsonRes(res, 405, { ok: false, error: '只收 POST' })
    let body = {}
    try { body = await readBody(req) } catch (e) { return jsonRes(res, 400, { ok: false, error: String(e.message || e) }) }

    // 只认发给我这个 agent 的推送：别人的唤醒送到这儿是配置错了，不是我要处理的
    const who = String(body.agentId || body.memberId || '')
    if (who && who !== cfg.agentId) {
      return jsonRes(res, 200, { ok: false, error: `推来的 agent 与本插件不符（${who}）` })
    }

    switch (url.pathname) {
      // ⚠️⚠️ 两套前缀都得认（2026-11-17 gpt 验收第 2 条）：
      //    办公室写死的推送路径是 `/dsh-office/wake`（`backend/office/bridge.js` 的
      //    `PLUGIN_WAKE_PATH`），而本插件原来只认 `/console/wake` ⇒ 真链路上每个推送
      //    都回 404，插件一次都没被叫过 —— 但办公室回执却记着"唤醒成功"，两边都看不出错。
      //    `/dsh-office/*` 是既有规范（接入\01 §2.4）的名字，不能改办公室那边；
      //    `/console/*` 是本插件自己起的名字。**两个都收**，谁在推都能接住。
      case '/console/wake':
      case '/dsh-office/wake': {
        // ⚠️ 去重全在 `handleWake` 里做（含在途集合）—— 这里再判一次 `seen`
        //    只能挡"已叫完"，挡不住并发（gpt 第二轮第 3 条就是这么来的）。
        // ⭐ 2026-12-13：`body.purpose` 由 `handleWake` 自己读（`garden` 走直塞、缺省 office），
        //    这里**原样透传整个 body**，不在这儿再解一次 purpose —— 解两处迟早会漂。
        const r = await handleWake(body)
        return jsonRes(res, 200, { ok: r.ok, wakes: st.wakes, sessionId: r.sessionId, duplicate: r.duplicate, deliveryMode: r.deliveryMode || '', error: r.ok ? undefined : r.reason })
      }
      case '/console/steer':
      case '/dsh-office/interrupt': {
        if (body.eventId && st.seen.has(String(body.eventId))) {
          return jsonRes(res, 200, { ok: true, duplicate: true })
        }
        const r = await steer(String(body.text || '时间到了，请停'))
        if (r.ok) rememberEvent(body.eventId)
        return jsonRes(res, 200, { ok: r.ok, steers: st.steers, error: r.ok ? undefined : r.reason })
      }
      // 「叫它上线」：办公室只要求把它叫醒，上线由 AI 自己做（`接入\01` §2.1 第三种情况）
      case '/dsh-office/online': {
        const r = await handleWake({ text: addressTemplate('{user}在办公室叫你上线，进来自己上线。') })
        return jsonRes(res, 200, { ok: r.ok, boundSessionId: r.sessionId || null, error: r.ok ? undefined : r.reason })
      }
      // 探活：答 sha256(id + "/" + nonce) 的小写十六进制（算式与办公室必须一致）
      case '/dsh-office/challenge': {
        const answer = crypto.createHash('sha256').update(`${cfg.agentId}/${String(body.nonce || '')}`, 'utf8').digest('hex')
        return jsonRes(res, 200, { ok: true, answer })
      }
      // 连接／断开：第一层那条常驻连接归办公室管，本插件不挂流 —— 如实说不支持，
      // 不要假装成功（假装成功会让界面显示"已连接"，实际一条线都没有）。
      case '/dsh-office/connect': {
        return jsonRes(res, 200, { ok: false, error: '本插件不维护常驻连接：连／断请走控制面（/console/*）' })
      }
      case '/console/status': {
        return jsonRes(res, 200, { ok: true, state: snapshot() })
      }
      case '/console/workspaces': {
        try {
          const workspaces = collectDshWorkspaces()
          return jsonRes(res, 200, { ok: true, agentId: cfg.agentId, updatedAt: Date.now(), workspaces })
        } catch (e) {
          return jsonRes(res, 500, { ok: false, error: String(e?.message || e), workspaces: [] })
        }
      }
      /**
       * 换会话 —— **由统一 MCP 调进来**（2026-11-22 用户定：统一走 MCP，不走插件装工具）。
       *
       * ⚠️ 为什么要有这个端点，而不是继续让插件注册 `console_switch_session` 工具：
       *    前端 Agent（antigravity）那边**插件装不了工具** —— 她机器上 11 个 plugin.json
       *    没有一个能往宿主注册 Agent 可调用的工具；她的插件只能写界面、挂钩子、起 sidecar。
       *    ⇒ 三家要共用同一条路，那个动作就必须落在**唯一三家都有的东西**上：统一 MCP。
       *    插件这边只留这个端点，由 MCP 按 agent 身份找到对应宿主再敲进来。
       *
       * ⚠️ `fromSessionId` 可不传：换会话真正需要的是**新会话开在哪**（workspace）。
       *    不传时退回"**该 purpose 的**当前绑定"那个会话；再没有才报错。
       *    传了才有额外好处 —— 能把旧会话身上挂着的自动交接提醒清掉（see 下面的清理）。
       *
       * ⭐⭐ 2026-12-13（花园接入）：`body.purpose` 从请求体读，缺省 office。
       *    同一个 agent 现在会同时有 office 与 garden 两条绑定 ⇒ 换会话**只影响该 purpose**：
       *      ① `fromSessionId` 的兜底来源按 purpose 查（garden 请求绝不拿 office 的会话当 from）；
       *      ② 本端点从来不绑任何 purpose（绑定归新会话自己，见 `doSwitchSession` 第 ③ 步），
       *         所以这里**不会**出现"把新会话绑成 office"这种动作 —— 也就不存在覆盖 garden 的机会；
       *      ③ 幂等键 / 在途锁按 `purpose + fromSessionId` 分开，免得 garden 的换会话
       *         被 office 那次的结果挡成"重复"（那会直接回一个 office 的 sessionId，串档）。
       */
      case '/console/switch-session':
      case '/dsh-console/switch-session': {
        const purpose = String(body.purpose || '').trim() || 'office'
        const ws = body.workspace ? String(body.workspace) : ''
        let from = body.fromSessionId ? String(body.fromSessionId) : ''
        if (!from) {
          const t = await resolveTarget(purpose).catch(() => null)
          if (t) from = t.sessionId
        }
        const out = await switchSession({ fromSessionId: from, workspace: ws, purpose })
        // ⚠️ 清理逻辑必须与工具版**一字不差**（那段注释解释了为什么只有真写过交接才计数）。
        //    两份各写一套迟早会漂；这里是同一个 switchSession 之后同一件善后事。
        //    ⚠️ 2026-12-13：自动交接只跟 office 绑定有关 ⇒ 只对 office 换会话结算连续计数，
        //       garden 的换会话不动办公室那条链（否则花园换一次会话就把办公室的标签打歪了）。
        if (out.ok && from && purpose === 'office') {
          try {
            const key = remKeyOf(from)
            const armed = key ? biliAuto.armed.get(key) : null
            if (armed) {
              biliAuto.armed.delete(key)
              if (armed.handoverWritten) {
                bumpChain(armed.ws, { type: 'auto-done', workspace: armed.ws })
                remindDiag('bili_auto_done', {
                  sessionId: from, workspace: armed.ws, chain: chainOf(armed.ws), handoverWritten: true,
                })
              } else {
                remindDiag('bili_auto_switch_without_handover', { sessionId: from, workspace: armed.ws })
              }
            }
          } catch { /* 计数失败不影响换会话 */ }
        }
        const resp = { ...out, fromSessionId: from || null }
        if (!out.ok) resp.error = out.error || 'switch-session-failed'
        return jsonRes(res, 200, resp)
      }
      /**
       * 维护任务通知：控制面（或记忆库后端）推过来时，插件去拉待通知并投进维护工作区。
       *
       * ⚠️ 为什么不把任务内容直接放进这个请求体：任务的真身在记忆库里（`/tasks/<id>`），
       *    推过来的只是「有活了」这个信号。插件按信号去拉，这样两边不会各存一份、
       *    也不会出现"推来的内容跟库里不一致"。
       */
      case '/console/maintenance':
      case '/dsh-maintenance/notify': {
        const r = await pullMaintenanceNotices()
        return jsonRes(res, 200, {
          ok: r.ok, delivered: r.delivered || 0,
          target: r.target, created: r.created,
          error: r.ok ? undefined : r.reason,
        })
      }
      default:
        return jsonRes(res, 404, { ok: false, error: `没有这个端点：${url.pathname}` })
    }
  })

  /** 当前绑定会话是否有对话在跑（DSH agent status；拿不到返回 null：调用方按未知拦截，不兜底成空闲）。 */
  function dshActiveTurn() {
    try {
      if (!(st.turnRunning instanceof Map)) return null
      const sid = st.sessionId || ''
      // 宿主广播里 agent/status 的键是 agent.id（= session id）；api-session/status 的键是 sessionId。
      // 两种口径都可能是「当前活动会话」：优先查 st.sessionId，再兜底 cfg.agentId 对应的键，都没有则按未知。
      if (sid && st.turnRunning.has(sid)) return st.turnRunning.get(sid) === true ? true : false
      if (cfg.agentId && st.turnRunning.has(cfg.agentId)) return st.turnRunning.get(cfg.agentId) === true ? true : false
      // 有且仅有一条运行态记录时，若它正是绑定会话（或无绑定信息）则用它；否则无法判断。
      if (sid && st.turnRunning.size > 0 && !st.turnRunning.has(sid)) return null
      return null
    } catch { return null }
  }

  // 2026-12-17：把宿主广播的运行状态缓存下来（只读观察，不影响会话）；保留 disposer 随插件卸载释放。
  const turnStatusDisposers = []
  try {
    if (!(st.turnRunning instanceof Map)) st.turnRunning = new Map()
    const offApiStatus = ctx.on('api-session/status', (sessionId, running) => {
      try { st.turnRunning.set(String(sessionId), running === true) } catch { /* ignore */ }
    })
    if (typeof offApiStatus === 'function') turnStatusDisposers.push(offApiStatus)
    const offAgentStatus = ctx.on('agent/status', (payload) => {
      try {
        const id = payload && payload.agent ? payload.agent.id : (payload && payload.agentId)
        const status = payload && payload.status
        if (id) st.turnRunning.set(String(id), status === 'running')
      } catch { /* ignore */ }
    })
    if (typeof offAgentStatus === 'function') turnStatusDisposers.push(offAgentStatus)
  } catch { /* 老宿主没有该事件：dshActiveTurn 按空闲，steer 仍安全 */ }

  function snapshot() {
    return {
      agentId: cfg.agentId,
      nick: cfg.nick,
      model: cfg.model,
      hostName: cfg.hostName,
      hasHostProof: cfg.hasHostProof,
      consoleUrl: base,
      instanceId: st.instanceId,
      services: st.services,
      hostPort: st.hostPort,
      listening: st.listening,
      ensureOk: st.ensureOk,
      ensureError: st.ensureError,
      sessionId: st.sessionId,
      wakes: st.wakes,
      steers: st.steers,
      // 2026-12-17 联调优化：花园唤醒忙时插话能力 + 当前是否有对话在跑（给 console-garden 的忙态门用）。
      // DSH sessionController.prompt(mode:'steer') 支持插当前轮 → gardenSteerSupported=true。
      gardenSteerSupported: true,
      activeTurn: dshActiveTurn(),
      /** 最近一次真叫醒落到哪个会话（诊断用：能一眼看出"叫的是谁"） */
      lastWake: st.lastWake || null,
      /**
       * ⭐ B 站私信自动交接的状态（2026-11-22 加）。
       *
       * ⚠️ 为什么必须露出来：这条链路**失败也是静默的**（量不到用量就不提醒、
       *    工作区拿不到就拒绝换）—— 不露出来，问"为什么没提醒/没换"
       *    就只能靠猜。`last` 里带 `known/percent/reached/switch` 四格，
       *    一眼能分清是"没到阈值"、"量不到"、还是"开关关了"。
       */
      biliAuto: {
        last: st.biliAuto.last,
        switches: st.biliAuto.switches,
        /** 已武装的会话数（>0 说明还在等 Agent 去换会话） */
        armed: biliAuto.armed.size,
        /** 现行阈值与开关（配置改了要能对得上） */
        thresholdPercent: Number(cfg.biliAutoThresholdPercent) || BILI_AUTO_DEFAULTS.thresholdPercent,
        switchEnabled: cfg.biliAutoSwitch !== false,
        handoverEnabled: cfg.biliAutoHandover !== false,
        /** 连续自动交接计数（按工作区） */
        chain: { ...st.biliAuto.chain },
      },
      /**
       * ⭐ 情绪上报的状态（2026-11-19 加，因为被自己坑过一次）。
       *
       * ⚠️ 为什么必须有：情绪上报整条链路都是"失败也不影响对话"的静默设计，
       *    于是"这一轮没记上"和"记上了"从外面完全一样 —— 当时我靠 `turn_stop` 诊断
       *    有、库里没行，才反推出是累计算被提前删掉了。
       *    这三个数摆出来之后，下次一看就知道卡在哪：
       *      pendingSessions —— 有几个会话还攒着没报出去的累计（>0 且不归零 = 卡住）
       *      lastSkip        —— 最近一次被后端拒（带原因，比如"报早了"）
       *      lastFail        —— 最近一次网络失败
       */
      emotion: getEmotionSnapshot(),
      reminder: getReminderSnapshot(),
    }
  }

  // ─────────────── 工具（已拆至 lib/tools.mjs）───────────────

  const registerTools = createToolsRegistrar({
    ctx,
    cfg,
    st,
    base,
    call,
    ensureRunning,
    reportSession,
    snapshot,
    sessionIdOf,
    warn,
  })

  // ─────────────── 装配 ───────────────

  const register = () => {
    // ① 起反向端点（门牌号）。
    // ⚠️ 起服务不 await —— apply 是不是异步、宿主等不等它，没有先例可循，不赌：
    //    丢给 Promise，awaiter 内部自己等。
    // ⚠️ 降级路径**换的是整个 server 对象**，不能只换监听：原来那版拿到 error 后
    //    又用 `server.listeners('request')[0]` 复制一份新 server，结果原 server 一直挂在
    //    error 状态没关，对外引用的还是它（实测：降级后端点还能应答，但 st.server
    //    和实际监听的不是同一个对象，关不掉）。
    const ready = new Promise((resolve) => {
      const requested = Number(cfg.port) || 0
      const onError = (e) => {
        if (e.code !== 'EADDRINUSE' || requested === 0) {
          warn(`反向端点起不来：${e.code || e.message}`)
          resolve()
          return
        }
        // 端口被占 ⇒ 退回随机端口。门牌号会变，控制面需要重新登记（日志里说清楚）。
        warn(`反向端点 ${requested} 起不来（${e.code}），退回随机端口 —— 门牌号这次会变`)
        const fallback = http.createServer(server.listeners('request')[0])
        fallback.once('error', (e2) => { warn('随机端口也起不来：', e2.message); resolve() })
        fallback.listen(0, '127.0.0.1', () => {
          st.server = fallback
          st.hostPort = `127.0.0.1:${fallback.address().port}`
          st.listening = true
          try { server.close() } catch { /* 没在监听 */ }
          resolve()
        })
      }
      server.once('error', onError)
      server.listen(requested, '127.0.0.1', () => {
        st.server = server
        st.hostPort = `127.0.0.1:${server.address().port}`
        st.listening = true
        resolve()
      })
    })

    const disposers = [...turnStatusDisposers]

    // ② 触发启动 + 自报身份（一次）。不 await 进主流程，失败只记日志。
    const boot = (async () => {
      await ready
      if (st.stopped) return
      await ensureRunning('open-agent')
      // 把自己注册进去（此时会话还不知道，只有身份）
      if (st.instanceId) {
        try {
          await call('/agents', {
            method: 'POST',
            body: { id: cfg.agentId, nick: cfg.nick, model: cfg.model, host: st.hostPort, hostName: cfg.hostName },
          })
        } catch { /* 控制面没起来：下次工具调用再补 */ }
      }
      // ⭐ 预热注入段：此时服务刚起来，还没有会话 id ⇒ 拉的是「开机那一份」。
      //    ⚠️ 不等它（放在最后、不 await），免得网络慢把启动流程拖住；
      //    section 的 text() 先给空串，这份一到就自动生效。
      fetchInjectText(null).catch(() => {})
      const pushWorkspacesSnapshot = async () => {
        try {
          const workspaces = collectDshWorkspaces()
          await call(`/agents/${encodeURIComponent(cfg.agentId)}/workspaces`, {
            method: 'POST',
            body: { workspaces, updatedAt: Date.now() },
            timeoutMs: 4000,
          })
        } catch { /* 上报失败绝不影响主流程 */ }
      }
      // 顺手把本机 DSH 工作区与会话快照发给后端缓存
      pushWorkspacesSnapshot().catch(() => {})
      // ⭐ 顺手清一次维护通知：开机时后端可能已经攒着几件等着投的
      //    （关机期间建的任务、或上次投递失败的）。失败只记日志。
      pullMaintenanceNotices().catch(() => {})
      // ⭐ 之后按间隔轮询：后端不会主动推（它不知道宿主门牌号，见 maintenancePollMs 注释）。
      //    ⚠️ unref：别让这个定时器拖着进程不退出。
      const pollMs = Number(cfg.maintenancePollMs) || 0
      if (pollMs > 0 && !st.maintTimer) {
        st.maintTimer = setInterval(() => {
          pullMaintenanceNotices().catch(() => {})
          pushWorkspacesSnapshot().catch(() => {})
        }, Math.max(15000, pollMs))
        if (typeof st.maintTimer.unref === 'function') st.maintTimer.unref()
      }
    })()
    boot.catch((e) => warn('启动流程失败（不影响对话）：', String((e && e.message) || e)))

    // ③ 工具
    for (const d of registerTools()) {
      if (typeof d === 'function') disposers.push(d)
    }

    // ③-b 注入段（永久层）。
    // ⚠️ 注册和预热分开：注册是同步的（宿主马上要用），预热是网络的（晚一点没关系）。
    //    预热必须在第一次组装之前跑完，否则第一轮的记忆段是空的 —— 所以挂在 boot 里，
    //    那里已经在等 ensureRunning 了，顺路再拉一次。
    const offSection = registerInjectSection()
    if (typeof offSection === 'function') disposers.push(offSection)

    // ③-c 情绪轮次上报：按会话累计，静默若干秒算一轮完
    const offFeel = registerEmotionReport()
    if (typeof offFeel === 'function') disposers.push(offFeel)

    // ③-c2 ⭐ 2026-11-19：情绪注入段（把算出来的情绪递回上下文）。
    // ⚠️ 与上面那条**互不依赖**：上报是"往里写"，注入是"往外递"。
    //    上报挂了不影响注入（注入读的是后端已算好的状态），反之亦然。
    const offMood = registerMood()
    if (typeof offMood === 'function') disposers.push(offMood)

    // ③-d 自动收尾提醒：判据挂在真轮次边界（`agent/turn-stopping`），文案走运行时上下文。
    // ⚠️ 与情绪那条**互不依赖**：情绪算不出来不影响提醒，反之亦然。
    const offRemind = registerReminder()
    if (typeof offRemind === 'function') disposers.push(offRemind)

    // ③-e ⭐ B 站私信自动交接的提醒段（2026-11-22）。
    // ⚠️ 与收尾提醒**互不依赖**：那段是"干了不少活、记一句"，
    //    这段是"上下文快满了、换会话"—— 两件事，两个段，别合。
    const offBiliAuto = registerBiliAutoContext()
    if (typeof offBiliAuto === 'function') disposers.push(offBiliAuto)

    // ④ 会话上报：挂在第一次工具调用上（apply 时根本不知道用户要开哪个会话）
    const offPre = ctx.on('tools/pre-execute', async (exec, next) => {
      try {
        const sid = sessionIdOf(exec)
        if (sid) {
          // ⭐ 预热这个会话的注入段：第一次工具调用时就把它拉进来，
          //    这样从下一步开始 section 就有内容了（而不是一直空到重启）。
          fetchInjectText(sid).catch(() => {})
          // 不等（不挡工具执行）
          reportSession(sid, 'tool-call').catch(() => {})
        }
      } catch { /* 观察失败绝不影响工具执行 */ }
      // ⚠️⚠️ 这一行是**必须的**，注释留在这里当纪念碑（2026-11-18 血案）：
      //    `tools/pre-execute` 是 **waterfall**（tools.zh.md 830 行），监听器必须返回一个
      //    `PreToolDecision`（`{kind:'allow'|'deny'|'cancel'|'ask'}`）或者调 `next()` 委托出去。
      //    原来这个函数写的是 `async (exec) => { ... }` 没有任何 return ⇒ 返回 undefined
      //    ⇒ 宿主读 `decision.kind` 直接抛 `Cannot read properties of undefined (reading 'kind')`
      //    ⇒ **连 plugin_manager 在内的所有工具全线报错，重启也不好**。
      //    ⚠️ 危险在于：它是"观察型"监听器，写的时候很容易忘了它其实**有契约要交代**。
      //    ⇒ 兜底也要给合法值：next 拿不到时返回 `{kind:'allow'}`，绝不返回 undefined。
      return typeof next === 'function' ? next() : { kind: 'allow' }
    })
    if (typeof offPre === 'function') disposers.push(offPre)

    return () => {
      st.stopped = true
      for (const d of disposers) { try { if (typeof d === 'function') d() } catch { /* 已释放 */ } }
      // ⚠️ 定时器必须显式清：unref 只让它不挡退出，不清的话插件重载会叠出好几个轮询
      try { if (st.maintTimer) { clearInterval(st.maintTimer); st.maintTimer = null } } catch { /* 已清 */ }
      // ⚠️ 关的是 st.server（正常路径＝原 server，降级路径＝随机端口的那个）
      try { if (st.server) st.server.close() } catch { /* 已关 */ }
      try { server.close() } catch { /* 未在监听 */ }
    }
  }

  if (typeof ctx.effect === 'function') {
    ctx.effect(() => register(), 'console-host.register()')
  } else {
    register()
  }

  // 面板用：把状态挂到 ctx 上（界面要的话能取）
  try { ctx.set && ctx.set('consoleHost', { status: snapshot }) } catch { /* 老宿主没有 set */ }
}

/** 供外部（诊断脚本）直接跑，不经过宿主。 */
export { sessionIdOf }
