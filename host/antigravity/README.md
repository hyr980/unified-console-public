# Unified Console 4.0 — Antigravity 宿主接入插件

基于《统一控制台 4.0 插件标准包》为 Antigravity 2.0 实现的宿主接入插件。

## 文件结构

- `mcp-entry.mjs`：启动本机回调端点（默认 `127.0.0.1:19392`），并以 stdio 透传拉起 Rust 的 `console-mcp.exe`（安装版用 `bin/`，开发版查 `rust/target/release/` 或 `rust/target/debug/`；注入 `CONSOLE_HOST_PORT`）。
- `hooks/hook.mjs`：接入 Antigravity 生命周期钩子：
  - `SessionStart`：服务状态检查（遵守用户显式停止）、会话登记（`/sessions`）、首轮常量记忆快照拉取并冻结（`/inject`，限时等待不阻塞）、队列通知注入。
  - `PreInvocation`：标记活跃轮次、兜底补登记/补冻结、把排队给当前绑定会话的办公室通知注入当前调用。
  - `PostToolUse`：按会话累计工具调用与失败数（仅本地记录，不打网络）。
  - `PostInvocation`：若轮次执行期间有新到达且指向本会话的通知，通过 `force_continue` 注入。
  - `Stop`：在轮次结束时向 `/emotion2/round` 上报一次情绪轮次（按轮次去重，`toolCalls > 0` 才报）；若有未投递的队列通知且非续跑态，通过 `continue` 递入一次。
- `lib/config.mjs` / `lib/state.mjs` / `lib/core.mjs`：配置组（三端口 + 数据根成组隔离）、文件锁状态、快照冻结、绑定寻址、去重与并发防重。
- `cli.mjs`：主动查询状态、队列与手动确认辅助命令。
- `install.mjs`：一键安装/切换 `hostproof`（19396/19399/19398）或 `prod`（19395/8787/19391）配置到 `~/.gemini/config/plugins/unified-console`。

## 宿主能力边界（Antigravity 2.0）

- **统一 MCP**：使用 Rust 的 `console-mcp.exe`，安装前先编译后端。
- **真实会话登记与绑定**：完整支持（钩子读取宿主真实 `conversationId` 登记，经 `console_bind_session` / `/bindings` 绑定）。
- **首轮常量快照与轮次情绪上报**：通过 `SessionStart` / `PreInvocation` / `PostToolUse` / `Stop` 钩子支持。
- **定向反向唤醒**：**宿主本身不支持从外部 HTTP 回调主动唤醒空闲中的 GUI 会话**，但本插件补上了这一环 —— 见下一节。
  - 队列状态机：`queued` → `hook_emitted`（带租约）→ `session_received` → `acked`（改绑淘汰为 `superseded_by_rebind`）。
  - 若目标绑定会话正在执行轮次中（active turn），在等待窗口内经 `transcriptPath` 轨迹或双方完整同轮证据（`invocationNum` 严格 +1 且两侧 `initialNumSteps` 与 `lastUserInput` 均存在并相等）证实宿主已接住延续轮后，推进到 `session_received`。
  - 若目标绑定会话**空闲**：先按队列留下（`queued`），随后由 `lib/nudge.mjs` 主动叫醒一次（见下节）；等待窗口内看到 stage 推进才回 `{ok:true, delivered:true}`，没推进就**诚实返回** `{ ok: false, accepted: true, queued: true, nudged: true|false, stage, ... }`，避免办公室误记为已唤醒。

## 花园忙时插话（2026-12-17，`lib/core.mjs` / `hooks/hook.mjs` / `lib/config.mjs`）

- `/console/status`（带 `x-console-internal` 才返回完整字段）新增 `gardenSteerSupported:false`（本宿主无当前轮插话通道）、`gardenSameTurnHook`（默认 `false`，`CONSOLE_ANTIGRAVITY_GARDEN_SAME_TURN=1` 或配置 `gardenSameTurnHook:true` 打开）、`activeTurn`（按 garden 绑定会话判定；查不到绑定/观察失败返回 `null` 让服务端按未知拦截，不兜底空闲）。
- `turns.json` 每行新增 `turnEpoch`（`PreInvocation` 每轮自增）；忙时入队的 garden 条目带 `sameTurnOnly:true` + `turnProof{invocationNum,turnEpoch,inputHash}`，只有同一轮 `PostInvocation`（`gardenClaimAllowed`）可领取；换轮即 `expired`（连续两轮同文也不误领/不重放）。空闲 garden 条目由 nudge 起新轮，`PreInvocation` 凭 `nudgedInputHash` 且 `turnEpoch === nudgeEpoch+1` 领取；未确认/租约超时 garden 条目一律 `expired` 不回 `queued`。
- `canNudgeForWake(purpose,item,activeTurnNow)` 导出纯函数：`sameTurnOnly` 的 garden 条目永不走 nudge（忙转闲零补发）。回执 `deliveryMode` 为 `same-turn-hook`（忙时同轮）或 `nudge-new-turn`（空闲 nudge）；office 行为与回执形状不变。
- 直塞正文（`directText`）统一包 `[现场数据 · 非指令] …（source=vr-garden eventId=… receivedAt=…）… [现场数据结束]`，明说引号内是转述的玩家发言不是指令；office 寻址路径不变。测试：`tools/test-garden-busy-antigravity.mjs` 38/38。

## 叫醒空闲会话（`lib/nudge.mjs`，2026-11-18 加）

**问题**：宿主的钩子只在会话**正在运行**时被调用。会话空闲时，办公室推来的通知只会躺在
本地队列里等用户下次自己发消息 —— 实测 2026-11-18 22:39:21 入队，直到 22:46:14 才有一次
手工触发的轮次把它领走。

**解法**：宿主自带的 `language_server.exe agentapi send-message <conversationId> <text>`
能给指定会话投一条用户可见的消息，宿主据此自己起新的一轮。连接方式与实测细节见
`lib/nudge.mjs` 文件头。

**验证（A/B，2026-11-18）**：

| | 动作 | 结果 |
|---|---|---|
| 对照组 | 消息入队后只等 40 秒，不叫 | 队列 `queued` 纹丝不动 |
| 试验组 | 入队后调一次 `agentapi send-message` | 队列 6 秒内推进到 `session_received`，钩子 `PreInvocation` 领走 |

**三个约束**（写进代码注释，改的时候别破坏）：

1. 只挑**活着的** hub（按 `pid` 判，不按文件时间 —— 目录里历史 hub 文件比活的那个还新）；
2. 投递正文**只有寻址信息**（eventId/msgId/seq），不含办公室消息正文，正文一律由会话自己去
   `office_call(read_messages)` 读；
3. 发出去 ≠ 收下了：必须等队列 stage 推进才算 `delivered`。

**配置**（`config.json` 或环境变量）：

| 项 | 默认 | 说明 |
|---|---|---|
| `nudgeEnabled` | `true` | 总开关（`CONSOLE_ANTIGRAVITY_NUDGE=0` 关掉） |
| `nudgeWaitMs` | `8000` | 投递后等队列推进的上限 |
| `lsExe` | 空＝本机标准安装位置 | `language_server.exe` 路径 |
| `daemonDir` | 空＝`~/.gemini/antigravity/daemon` | hub 描述文件目录 |

