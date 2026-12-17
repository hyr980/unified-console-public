# Antigravity 4.0 插件接入交接

- 日期：2026-11-18
- 测试身份：`antigravity`
- 验证实例：独立联调实例（控制面 `19396`、办公室 `19399`、记忆库 `19398`、数据根 `<REPO_ROOT>\.dev\hostproof\data`）
- 生产环境：`19395 / 8787 / 19391` 与 `<REPO_ROOT>\data` 全程未改动；`antigravity` 私有永久层在 `19398` 与 `19391` 均保持空白（`total: 0, active: 0`）。

## 一、改动与安装路径

1. 仓库内 Antigravity 宿主插件实现：`<REPO_ROOT>\host\antigravity\`
   - `package.json`：零第三方依赖 ESM 包定义
   - `lib/config.mjs`：统一成组配置（三端口 + 数据根 + 身份 + 回调端口 `19392`），状态按 `(consoleUrl, agentId, dataRoot)` 哈希隔离
   - `lib/state.mjs`：原子读写、文件锁及脱敏诊断日志（不打印快照正文与内部凭条）
   - `lib/core.mjs`：服务状态检查（遵守 `stopped` 显式停止状态）、会话登记、首轮常量快照拉取与单飞冻结（超时不阻塞）、按轮情绪累计上报、本地唤醒队列去重与并发锁、HTTP 回调端（`/dsh-office/wake`、`/console/wake`、`/dsh-office/interrupt`、`/console/steer`、`/dsh-office/online`、`/dsh-office/challenge`、`/dsh-office/connect`、`/console/status`、`/console/queue`、`/console/queue/ack`）
   - `mcp-entry.mjs`：启动本机回调端口 `127.0.0.1:19392`（端口复用/回退）并 stdio 透传拉起 `<REPO_ROOT>\control\mcp.mjs`（注入 `CONSOLE_HOST_PORT`）
   - `hooks/hook.mjs`：接入 `SessionStart`、`PreInvocation`、`PostToolUse`、`PostInvocation`、`Stop`
   - `cli.mjs`：主动查询状态、队列与确认辅助 CLI
   - `install.mjs` / `README.md`：向用户插件目录安装/切换 `hostproof` 与 `prod` 配置；Windows 下生成无引号、无空格的 `run-hook.cmd` + `hook-shim.mjs`，规避 Antigravity Go 宿主 `cmd /c` 转义引号导致钩子无法启动的问题
2. 已安装插件目录：`<USER_HOME>\.gemini\config\plugins\unified-console\`
   - `plugin.json`、`config.json`（当前为 `hostproof` 组：`19396/19399/19398` + `19392`）、`mcp_config.json`、`hooks.json`、`hook-shim.mjs`、`run-hook.cmd`、`rules/AGENTS.md`、`skills/unified-console/SKILL.md`、`README.md`
3. 联调验收脚本：`<REPO_ROOT>\tools\test-antigravity-hostproof.mjs`

## 二、宿主能力边界与反向唤醒实测结论

- **Antigravity 2.0（`hub-2.32.2`）未安装 `agy` CLI，且没有对外公开的“向空闲 GUI 会话推入新回合”的文档化接口**；`hooks.json` 仅在会话活跃执行期间同步触发。
- 因此本插件明确声明能力为 **`wakeSupported: false`、`deliveryCapability: "queue-and-poll-only"`**，队列状态机严格为 **`queued` → `hook_emitted`（带租约）→ `session_received` → `acked`**（改绑淘汰为 `superseded_by_rebind`）：
  - **绑定会话处于空闲状态时**：`POST /dsh-office/wake` 将事件按 `eventId` 去重写入本地队列（`stage: "queued"`）后，**诚实返回** HTTP 200 `{ ok: false, accepted: true, queued: true, wakeSupported: false, stage: "queued", deliveryCapability: "queue-and-poll-only", ... }`。`office-bridge` 据此将该次通知记入 `silent`（附队列说明），避免误记为 `wake: true`。待绑定会话下次运行触发 `PreInvocation` 时，钩子仅在实时复核绑定匹配后将事件编号与寻址字段注入 `injectSteps` 并置为 `hook_emitted`，直到后续 `PostToolUse` / `PostInvocation` / 正常 `Stop(NO_TOOL_CALL)` 或 `transcriptPath` 轨迹证实宿主已接住该步骤后才转为 `session_received`。
  - **绑定会话处于活跃轮次（active turn）时**：`PostInvocation`（`force_continue`）或 `Stop`（`continue`）发射通知后同样只先记为 `hook_emitted`（记录 `emittedTranscriptSize`、`emittedInvocationNum`、`emittedInitialNumSteps` 与提示词摘要），等待窗口（默认 `1200ms`）内**只有**当后续钩子通过以下可证实信号确认宿主真正接住延续轮，才推进到 `session_received` 并对回调返回 `{ ok: true, delivered: true, stage: "session_received", deliveryCapability: "queue-and-poll-only", ... }`：
    1. `transcriptPath` 在发射偏移量之后出现含对应 `eventId` 的 `SYSTEM_SDK` / `SYSTEM_MESSAGE` 记录；或
    2. 对 `PostInvocation`：无可用轨迹时，必须**同时**满足 `invocationNum === emittedInvocationNum + 1`，且发射与确认**两侧均提供并相等** `initialNumSteps` 与 `lastUserInput`（任一侧缺失或无轨迹 `Stop -> PreInvocation` 均视为证据不足），或 `Stop` 报告 `continuationActive: true`。
    若宿主丢弃钩子输出且无失败回调、用户在租约内手动发起新轮或同轮证据字段缺失，上述确认条件均不成立，通知自动回退为 `queued` 并在该新轮 `PreInvocation` 立即重新投递；等待超时则回执仍诚实返回 `{ ok: false, accepted: true, queued: true, wakeSupported: false, stage: "queued" | "hook_emitted", ... }`。

## 三、通过项（独立联调实例实测）

1. **插件发现**：通过 Antigravity `LanguageServerService/GetAllPlugins` 校验，`unified-console` 已加载（`disabled: false`，含 `skills`、`rules`、`hasHooks: true`、`mcpServers`）。
2. **统一 MCP 冒烟**：`node tools/smoke-mcp.mjs --hostproof --agent=antigravity` → **6/6 通过**（握手、19 个工具发现、`console_status`、`console_whoami=antigravity`、`memory_list`、`office_tools=29`）。
3. **联调全套实测**：`node tools/test-antigravity-hostproof.mjs` → **32/32 通过**，覆盖：
   - 统一 MCP 握手与双后端实际调用、回调状态与 `/dsh-office/challenge` 探活；
   - Windows `SessionStart` 登记会话与首轮快照冻结落盘（空永久层返回 `snapshotVersion=da39a3ee5e6b, chars=0`，超时模拟不阻塞且续接沿用冻结快照）；
   - 会话 A/B 登记、绑定 A、登记 B 不改绑、带 `expectedVersion` 改绑 B、过期版本冲突 409 拒收、解绑后 MCP 仍可用；
   - 真实 `codex -> antigravity` 经 `19399` 办公室后端跨成员推送到回调端口并入 `sessB` 队列、`PreInvocation` 注入送达、`PostInvocation` 活跃轮 `force_continue` 送达、**`PostInvocation` 与 `Stop` 输出被宿主丢弃且无失败回调+租约内手动发新轮恢复重投、无轨迹+字段缺失+序号递增不误判并恢复重投、`transcriptPath` 轨迹证实确认**、并发 `eventId` 去重、旧版本拒绝 `stale-binding`、改绑后旧会话 A 不收新会话 B 收到；
   - 共享记忆与交接写入署名 `antigravity`（私有永久层保持 `total: 0`）；
   - `PostToolUse` + `Stop` 情绪按轮上报与重复 `Stop` 防重；
   - 显式 `stopped` 状态下自动检查跳过 `/ensure`。
4. **Windows `cmd /c` 钩子实跑**：`install.mjs` 生成的 `run-hook.cmd` 经真实 `cmd.exe /c` 执行通过；`test-antigravity-hostproof.mjs` 已补入 `6e` 回归项（**32/32 通过**）。
5. **真实 GUI 客户端全链路验收（重启 Antigravity 后在对话 `130b9e92-f4dd-494c-8200-360986ac221a` 实测）**：
   - `PreInvocation` 钩子自动在 `19396` 注册代理与真实会话 `130b9e92-f4dd-494c-8200-360986ac221a`，冻结空永久层首轮快照（`snapshotVersion=da39a3ee5e6b, chars=0`），并向模型注入会话上下文；
   - 通过 `unified_console_v4` MCP 的 `console_bind_session` 绑定为 `office`（`version=1`）；
   - 由 `codex` 经 `19399` 办公室向 `antigravity` 发送真实消息 `seq=7`（`msgId=msg-1795007100245-44ow61`），回调端 `127.0.0.1:19392` 入队并被本会话 `PostInvocation` 钩子即时注入（仅含 `eventId` 与寻址字段，不含正文），后续 `PreInvocation` 确认送达（`confirmed=1, recovered=0`），再经 `office_call(tool="read_messages")` 读出完整正文；
   - `language_server.log` 无钩子报错，`antigravity` 私有永久层保持空白。

## 四、未通过 / 边界说明

- **未通过项**：`0` 项。
- **能力边界说明**：
  - 专用维护能力：`maintenanceSupported: false`（Antigravity 非专用维护宿主，维护任务仍归 DSH 维护区）。
  - 反向唤醒能力：`wakeSupported: false`、`deliveryCapability: "queue-and-poll-only"`（空闲会话只能排队待下次活跃钩子或主动查询，活跃轮内可通过 `PostInvocation`/`Stop` 即时递入）。
