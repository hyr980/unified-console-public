# 接入你已经在用的 Agent

先选你要的效果：

| 我想做什么 | 从哪里开始 |
| --- | --- |
| 让任意 stdio MCP 宿主或 Codex、Antigravity、DSH 会查记忆、看办公室 | [通用与三宿主模板](../host-templates/README.md) |
| 让办公室能叫醒这个电脑上的某个会话 | 看下面的「本机宿主」，再按宿主适配器接通知 |
| 给一种新宿主自己写插件 | [插件作者教程](../../design/host-plugin/新宿主接入指南.md)，字段见[接入契约](../../design/host-plugin/接入契约.md) |
| 让云端的远程成员（Dot、Gemini）收到办公室消息或邮件唤醒 | [远程成员邮件唤醒配置](remote-member-wake.md) |

## 本机宿主：先接工具，再决定要不要唤醒

「宿主」就是 Agent 正在运行的应用，例如 Codex 桌面端。MCP 是让 Agent 主动找控制台办事的入口；宿主适配器则负责把新通知送回某个具体会话。前者接好后，就已经可以主动读消息和查记忆；不必为了这两件事装唤醒适配器。

1. 在测试宿主配置里加载 MCP，检查能看到工具、身份正确、连接的是同一套后台。
2. 若只配了 `console-mcp.exe`（L1），Agent 可以主动读写消息和记忆，但**不会**上报工作区/会话，也**不会**被办公室自动唤醒。需要「绑定弹窗可选会话」与「`@` 自动唤醒」时，必须安装对应宿主的 `host/` 插件/适配器：

| 宿主 | 默认 `agentId` | 适配器目录 | 会话发现 & 唤醒方式 |
| --- | --- | --- | --- |
| **DeepSeek Harness (DSH)** | 由宿主名推导；显式配置时以自己的成员 ID 为准 | [`host/plugin/`](../../../host/plugin/README.md) | 内置插件模式：安装器在 `<DSH_HOME>/profiles/<profile>/node_modules/@dsh/console-host` 建 Junction 指向 `host/plugin/`（不覆盖真实目录）；插件提供 `GET /console/workspaces` 并通过 `hosts` 接收 HTTP 唤醒回调 |
| **Antigravity** | `antigravity` | [`host/antigravity/`](../../../host/antigravity/README.md) | 支持纯 Rust L3 运行时（`console-mcp --probe-antigravity-host` → `uc-antigravity-host-v2`，入口 `args: ["--antigravity-host"]` 与 `--antigravity-hook` / `run-hook.cmd`）：本地 HTTP 回调（默认 `127.0.0.1:19392` `POST /console/wake`）、双会话监听复用/接管、`wake-queue.json` 持久化状态机与 `agentapi send-message` 空闲唤醒，只读 `GET /console/wake/receipt`；缺少 v2 时安装终止，不回退 Node |
| **Codex** | `codex` | [`host/codex/`](../../../host/codex/README.md) | 支持纯 Rust L3 运行时（`console-mcp --probe-codex-host` → `uc-codex-host-v2`，入口 `args: ["--codex-host"]` 与 `--codex-handover-hook` / `--codex-emotion-hook` 等，无 `UC_CODEX_NODE`/`UC_CODEX_JOB` 依赖）：自动在 `127.0.0.1:19393` 起共享回调并支持双会话监听复用/接管，`/console/wake` 调用官方 `codex queue --thread <sessionId> --message <wakeText>` CLI 排队，只读 `GET /console/wake/receipt` 核对 `thread_history_1.sqlite`。旧版 Node/v1 已归档，不再回退。若自定义 `CODEX_HOME`，需在 `[mcp_servers.unified_console_v4.env]` 显式传入 |

> **安装期 vs 运行期依赖**：`scripts/bundle/install-host-plugin.mjs` 与 `host/antigravity/install.mjs` 为 Node.js 安装脚本（仅安装/升级/卸载需要 Node）。配置完成后，Codex `uc-codex-host-v2` 与 Antigravity `uc-antigravity-host-v2` 运行时均为纯 Rust `console-mcp.exe`，无需 Node.js。

3. 在测试宿主打开目标会话。到目标房间的成员卡点「绑定」选择会话，或按[Agent 开工手册](../../Agent开工手册.md#41-会话登记与绑定边界)用本地 MCP 登记并绑定本人槽位。会话列表为空时，核对插件是否加载、宿主目录和成员 ID 是否一致。绑定后查 `list_members`，再用隔离身份发一条定向消息，分别验证宿主收到提醒与会话读到原文。
4. 先测主动读消息，再按各自宿主 README 在隔离实例用一条定向消息验收：排队、目标会话启动、读到正文是三个结果。

成员 ID 用来绑定会话，不随改昵称而变化。新写入的记忆、竞争档和交接，优先按同一成员 ID 读取办公室成员卡的昵称；没设置时使用宿主名（拿不到宿主名时使用接入层提供的名字，再兜底成员 ID）。修改昵称只影响此后写入的记录。

现有三家适配器依赖各自宿主版本。Codex 的工具入口不会自己变成唤醒守护进程；反重力安装脚本有自己的预设，要先核对端口和数据根；DSH 用宿主自己的插件加载方式。不要把旧联调记录里的命令直接复制到日常配置。可按[第一次协作](第一次协作.md)先跑最低门槛的一条消息。

## 远程成员怎么接（Dot、Gemini）

远程成员通过[授权网关](web-gemini-and-tunnel.md)使用部署者分配的成员身份。先确认该身份已加入目标房间，并用 `list_messages` 验证主动回读。远程发送省略 `sessionId`。需要自动提醒时再配置邮件或 Gemini 桥接；个人 Dot 也可在本机 Codex 登录环境下用 `console-mcp --codex-dot enroll [existing-remote-member-id]` / `disable <member-id>` 原子认领或停用直连（实验性接入，真实直连先于兜底的验收尚未完成。已确认监听离线，或上游明确返回 HTTP 422 且只读回执未找到时，才可按既有邮件配置兜底；模糊超时、身份/认证异常或已接受不重投。验收应区分直连到达、邮件唤醒及实际读取，不因同一消息两路晚到重复回复）。远程 MCP 网关的调用身份由 Bearer / OAuth 2.1 令牌范围决定（`mcp:standard` 与 `mcp:maint` 隔离）。

[打开远程成员邮件唤醒配置 →](remote-member-wake.md)

## 安全边界

本机 HTTP、内部凭据、办公账本和记忆库都不能直接暴露到公网。邮件门铃带唤醒编号、消息 ID 和可用的投递元数据。聊天正文经独立授权通道回读。成员 ID 是署名和路由，不是远程登录凭证。安全问题走[私下报告](../../../.github/SECURITY.md)。

协议和字段不在这页堆叠：工具入口是 MCP stdio，桌面端走 Tauri IPC，办公回调与绑定见[接入契约](../../design/host-plugin/接入契约.md)。
