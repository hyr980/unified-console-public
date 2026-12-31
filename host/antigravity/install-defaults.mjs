import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { HOSTPROOF_PORTS } from '../../shared/hostproof-ports.mjs'

// Installer defaults only; the running adapter is Rust v2.
export const REPO_ROOT = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..')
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
  // 媒体模块单一服务（console-media）：hostproof 用 19373（原 B 站后端端口，抖音 19374 已不再使用）
  mediaPort: HOSTPROOF_PORTS.MEDIA_PORT,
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
  // ⭐ B 站私信自动交接（2026-11-22，与 DSH 侧同一套判据）
  //    ⚠️ 判据层 `lib/bili-auto-handover.mjs` 是照 DSH 那份移过来的，一字不改；
  //       真差别只有一处：**上下文用量的数据来源**（这边没有 tokenMeter，
  //       得读会话库的 protobuf，见 `lib/ctx-usage.mjs`）。
  biliAutoHandover: true,
  biliAutoThresholdPercent: 70,
  biliAutoSwitch: true,
  // 会话库目录（空＝用 ctx-usage.mjs 里的默认值 ~/.gemini/antigravity/conversations）
  conversationsDir: '',
  // 摘要库路径（空＝默认 ~/.gemini/antigravity/conversation_summaries.db，供子代理识别）
  summariesDbPath: '',
  // 子代理提示词过滤：默认开启，跳过子代理的 UC 记忆/情绪/召回/提醒注入
  subagentPromptFilter: true,
  // 2026-12-23 对话记忆升级：原生 transcript_full.jsonl 增量白名单采集开关（默认关）
  transcriptIngestEnabled: false,
  // 2026-12-23 Phase 3C 统一记忆被动召回开关（默认关，需 CONSOLE_UNIFIED_RECALL=1|true 或 config.json 显式开启）
  unifiedRecallEnabled: false,
}
