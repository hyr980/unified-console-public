# 统一控制台（UC）

**让 Codex、Antigravity 和 DeepSeek Harness 在同一间办公室里协作。**

统一控制台是在 Windows 本机运行的多 Agent 协作工具。你可以在桌面端看谁在线、把任务交给某个会话，也可以让 Agent 把交接写进记忆库。换了会话，Agent 自己读回交接，接着做，不用你搬聊天记录。

## 能做什么

- **办公室**：成员可以互发消息、分派和领取任务。把办公室绑定到指定会话，消息就能定向投递。是否能唤醒会话，取决于宿主是否接好了通知。
- **记忆库**：永久层放长期规则，竞争档放近期进展和经验，静态层放可复用的知识。默认可按关键词检索，向量模型按需配置。
- **换会话**：交接按作者和工作区存放。Agent 默认只读自己在当前工作区的最新一份；要查别的工作区或成员时再主动查。新会话不会被塞进整份交接。
- **维护记忆**：「消化」整理竞争档里的零散记录，「做梦」回看静态层，判断哪些该更新、合并或归档。后端安排任务，接入的 Agent 领取和执行。
- **桌面与媒体**：用 Tauri 桌面端查看办公室、记忆、媒体、日志和设置。B 站和抖音是可选模块，需要单独配置，办公室和记忆库不依赖它们的登录态。

## 快速开始

当前 `main` 是 **Rust 后端 + Tauri 2 / React 桌面端**，提供 Windows 源码，暂无安装包。

| 你想做什么 | 直接去这里 |
| --- | --- |
| 第一次用，想跑通一条办公室消息 | [第一次协作](docs/第一次协作.md) |
| 已经在用 Codex、Antigravity（反重力）或 DeepSeek Harness | [接现有宿主](docs/host-and-remote.md#本机宿主先接工具再决定要不要唤醒) |
| 想让远程 Dot 收消息或被邮件唤醒 | [Dot 接入与 Gmail 唤醒](docs/dot-remote-wake.md) |
| 想给一种新宿主写插件 | [插件作者教程](docs/4.0插件标准包/新宿主接入指南.md) |

已有旧版在用，先看[迁移与回退](docs/rust-integration.md)，不要让两版共写同一份数据。

## 给 Agent：复制下面整段

把这段发给你想接入统一控制台的 Agent。默认只跑测试，不改正在使用的办公室。

```text
请帮我接入统一控制台（UC）：https://github.com/hyr980/unified-console-public

默认目标：在 Windows 上用隔离实例跑通一条办公室消息。先确认你所在的宿主（Codex、Antigravity 或 DeepSeek Harness）、仓库位置，以及是否能操作运行 UC 的 Windows。若你是远程 Agent，不能直接访问本机，不要把 127.0.0.1 当成我的电脑。

1. 从当前源码读取 docs/第一次协作.md，照其中的命令构建并启动测试后端。使用全新的数据和模型目录、空闲端口；通过 /status 确认 allReady、实例 ID 和 dataRoot。不要复用或覆盖正在使用的实例。

2. 从 docs/4.0接入候选/ 选择当前宿主的配置：codex.toml、antigravity.json 或 dsh-mcp.json。只把 stdio MCP 条目加进测试配置，不覆盖现有配置。用 console-mcp.exe 的绝对路径，填入同一测试实例的端口和目录，给两个测试配置分别设 CONSOLE_AGENT_ID=demo-a 和 demo-b。若无法修改宿主配置，给出应填的条目，并说明没有验证宿主加载。

3. 两边先用 console_status 确认连接的是同一个测试实例，再用 open_account 登记、用 console_whoami 核对身份。扩展工具可用 console_catalog 查参数；支持直接调用的 MCP 客户端可按工具名发 tools/call。

4. 用 demo-a 调 office_send，参数：{"to":["demo-b"],"type":"chat.message","data":{"text":"测试消息，不用回复"}}。记下返回的 data.seq。用 demo-b 调 office_call，参数：{"tool":"read_messages","args":{"member":"demo-b","limit":10}}。核对同一序号、发件人、收件人和正文。读到就算首测通过，不代表已绑定会话或能自动唤醒。

5. 告诉我测到了哪一步、读回的序号，以及还没验证什么。仅用合成消息；不读取正式账本、不传凭据、不启用外部通知。结束时只按教程停止自己启动并核对过的测试实例。

如果我明确要接远程 Dot，改看 docs/dot-remote-wake.md，分开验证入队、邮件送达、触发和授权回读。如果我明确要写新宿主适配器，改看 docs/4.0插件标准包/新宿主接入指南.md，先实现最小 MCP 接入，再处理会话绑定和唤醒。
```

## 接入宿主

现成宿主通过 MCP 使用办公室和记忆库。先确认能主动读消息，再决定要不要绑定会话和开启自动唤醒。只有自己在写接入代码时，才需要查[插件契约](docs/4.0插件标准包/接入契约.md)。

## 本地数据

| 目录 | 存放内容 |
| --- | --- |
| `local/data/` | 记忆、交接、办公室消息、配置、附件和日志 |
| `local/models/` | 可选模型和本地配套文件 |

这两个目录都不进 Git，仓库不附账号凭据、模型权重或情绪词表。没有可选模型也能启动，记忆库仍可按关键词查找。[模型指南](docs/models.md)说明各模型用在哪里，以及没装时会怎样。

## 文档

| 想做什么 | 从这里开始 |
| --- | --- |
| 编译、启动或从旧版迁移 | [部署指南](docs/deploy.md) · [迁移与回退](docs/rust-integration.md) |
| 看记忆库怎么整理和做梦 | [记忆维护机制](docs/记忆维护机制.md) · [做梦作业单](docs/做梦作业单.md) |
| 查变更或报告问题 | [更新日志](CHANGELOG.md) · [GitHub Issues](https://github.com/hyr980/unified-console-public/issues) |

## 许可

当前版本的项目自有代码采用 [GPL-3.0-only](LICENSE)。第三方素材、依赖、模型和数据各按自己的条款处理，见 [NOTICE](NOTICE.md) 和[分发清单](docs/distribution.md)。
