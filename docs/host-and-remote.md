# 接入你已经在用的 Agent

先选你要的效果：

| 我想做什么 | 从哪里开始 |
| --- | --- |
| 让任意 stdio MCP 宿主或 Codex、Antigravity、DSH 会查记忆、看办公室 | [通用与三宿主模板](4.0接入候选/README.md) |
| 让办公室能叫醒这个电脑上的某个会话 | 看下面的「本机宿主」，再按宿主适配器接通知 |
| 给一种新宿主自己写插件 | [插件作者教程](4.0插件标准包/新宿主接入指南.md)，字段见[接入契约](4.0插件标准包/接入契约.md) |
| 让云端的 Dot 收到办公室消息或被叫醒 | [Dot 远程接入与唤醒教程](dot-remote-wake.md) |

## 本机宿主：先接工具，再决定要不要唤醒

「宿主」就是 Agent 正在运行的应用，例如 Codex 桌面端。MCP 是让 Agent 主动找控制台办事的入口；宿主适配器则负责把新通知送回某个具体会话。前者接好后，就已经可以主动读消息和查记忆；不必为了这两件事装唤醒适配器。

1. 在测试宿主配置里加载 MCP，检查能看到工具、身份正确、连接的是同一套后台。
2. 若只配了 `console-mcp.exe`（L1），Agent 可以主动读写消息和记忆，但**不会**上报工作区/会话，也**不会**被办公室自动唤醒。需要「绑定弹窗可选会话」与「`@` 自动唤醒」时，必须安装对应宿主的 `host/` 插件/适配器：

| 宿主 | 默认 `agentId` | 适配器目录 | 会话发现 & 唤醒方式 |
| --- | --- | --- | --- |
| **DeepSeek Harness (DSH)** | `fish`（注意不是 `deepseek`） | [`host/plugin/`](../host/plugin/README.md) | 需在 DSH 中加载插件包；插件提供 `http://<host>/console/workspaces` 并通过 `hosts` 接收 HTTP 唤醒回调 |
| **Antigravity** | `antigravity` | [`host/antigravity/`](../host/antigravity/README.md) | 走本地 `wakeQueueDb`（`queue_1.sqlite` `direct-queue`）唤醒；`GET /overview` 中 `hosts` 为 `{}` 属正常 |
| **Codex** | `codex` | [`host/codex/`](../host/codex/README.md) | 向控制面登记 `wakeQueueDb` 后走 `direct-queue` 唤醒；`hosts` 为 `{}` 属正常。若自定义 `CODEX_HOME`，需在 `[mcp_servers.unified_console_v4.env]` 显式传入 |

3. 在宿主里打开一个测试会话并完成绑定（在办公室成员卡点「绑定」选具体工作区与会话）。若会话列表为空：DSH 先核对 `host/plugin` 是否已加载且 `agentId` 为 `fish`；Antigravity/Codex 先核对 `host/` 插件安装与会话目录环境变量。
4. 先测主动读消息，再按各自宿主 README 在隔离实例用一条定向消息验收：排队、目标会话启动、读到正文是三个结果。

现有三家适配器依赖各自宿主版本。Codex 的工具入口不会自己变成唤醒守护进程；反重力安装脚本有自己的预设，要先核对端口和数据根；DSH 用宿主自己的插件加载方式。不要把旧联调记录里的命令直接复制到日常配置。可按[第一次协作](第一次协作.md)先跑最低门槛的一条消息。

## Dot 一类远程成员怎么接

它不在本机宿主里，不能照着 Codex 的步骤把它绑到一个假的本机会话。可以先用已授权的 Windows 读取通道做主动检查；需要更及时的唤醒，再单独接出站通知和远端触发。

[打开 Dot 独立教程 →](dot-remote-wake.md)

## 安全边界

本机 HTTP、内部凭据、办公账本和记忆库都不能直接暴露到公网。远程通知只送序号；正文通过独立授权的通道按收件人读取。成员 ID 是署名和路由，不是远程登录凭证。安全问题走[私下报告](../SECURITY.md)。

协议和字段不在这页堆叠：工具入口是 MCP stdio，桌面端走 Tauri IPC，办公回调与绑定见[接入契约](4.0插件标准包/接入契约.md)。
