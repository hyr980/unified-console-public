# 统一控制台（UC）

**让任意支持 MCP 的 AI 宿主（Cursor、Claude Code、Codex、Antigravity、DeepSeek Harness 等）在同一间办公室里协作。**

统一控制台是在 Windows 本机运行的多 Agent 协作工具。你可以在桌面端看谁在线、把任务交给某个会话，也可以让 Agent 把交接写进记忆库。换了会话，Agent 自己读回交接，接着做，不用你搬聊天记录。

[更新日志](CHANGELOG.md)

**项目起点：** [办公室（the-office）](https://github.com/hyr980/the-office) 是统一控制台最早的原型，最初用来让多个 Agent 在同一个地方报到、领任务和交付。原型已停止维护，仅作历史参考；安装统一控制台不需要另外安装它。

## 能做什么

- **办公室**：成员可以互发消息、分派和领取任务。把办公室绑定到指定会话，消息就能定向投递。是否能唤醒会话，取决于宿主是否接好了通知。
- **记忆库**：永久层放长期规则，竞争档放近期进展和经验，静态层放可复用的知识。默认可按关键词检索；启用向量模型后，写入静态层会自动补算向量（竞争档与永久层不入向量池）。
- **换会话**：交接按作者和工作区存放。Agent 默认只读自己在当前工作区的最新一份；要查别的工作区或成员时再主动查。新会话不会被塞进整份交接。
- **维护记忆**：「消化」整理竞争档里的零散记录，「做梦」回看静态层，判断哪些该更新、合并或归档。后端安排任务，接入的 Agent 领取和执行。
- **桌面与媒体**：用 Tauri 桌面端查看办公室、记忆、Git、媒体、日志和设置。启动时只加载办公室、记忆库和 Git；B 站和抖音默认关闭，可在「媒体账号」分别开启。已有抖音 CLI 可放在当前数据目录的 `douyin/bin/`，无需重装，见 [Windows 部署](docs/deploy.md)。
- **可选扩展（DLC）**：控制面自动扫描 `<UC 根目录>/extensions/*/extension.json`，目前支持可选的 [VR 花园（《共在之境》）](docs/VR花园扩展说明.md)扩展（提供真实比例 2D 沙盘、局域网 VR 接入、共享画板、斗地主与音色配置）。未安装时界面、服务状态与 MCP 工具表均零痕迹；安装后默认不自启动，删掉整个扩展目录即彻底卸载。

## 快速开始

Windows 桌面端用 [Tauri 2](https://v2.tauri.app/) 做应用外壳，用 [React](https://react.dev/) 写界面；办公室和记忆库等服务由本机 Rust 后端运行。首次打开 `UC.exe` 会展开三步「快速开始」引导（协助准备可选向量模型、宿主 MCP 接入与可选抖音 CLI，之后可在设置页重开）。源码版可自行构建。0.1.1 Windows 安装包仍在验收，未公开发布；开发版也可直接查阅[安装版使用说明](scripts/bundle/README-安装包.txt)、[随包宿主接入说明](host/安装包接入说明.md)与[发版说明](docs/release-notes-0.1.1.md)，都与安装包共用源码。

| 你想做什么 | 直接去这里 |
| --- | --- |
| 第一次用，想跑通一条办公室消息 | [第一次协作](docs/第一次协作.md) |
| 想看安装包怎么用、插件怎么接 | [安装版使用说明](scripts/bundle/README-安装包.txt) · [随包宿主接入说明](host/安装包接入说明.md) |
| 已经在用任意 stdio MCP 宿主（L1 零代码即连） | [通用与三宿主模板](docs/4.0接入候选/README.md) · [宿主接入](docs/host-and-remote.md) |
| 想让远程成员（Dot、Gemini）收办公室消息或被邮件唤醒 | [远程成员邮件唤醒配置](docs/remote-member-wake.md) |
| 想给一种新宿主写插件 | [插件作者教程](docs/4.0插件标准包/新宿主接入指南.md) |

已有旧版在用，先看[迁移与回退](docs/rust-integration.md)，不要让两版共写同一份数据。

## 给 Agent：从零部署统一控制台

第一次安装？把下面整段复制给能操作你这台 Windows 电脑的 Agent。

```text
请在我的 Windows 电脑上从零部署并启动统一控制台（UC）：
https://github.com/hyr980/unified-console-public

我刚看到 README，没有现成的 UC 实例。请直接执行部署，不要只回一份命令清单。先确认你能操作目标 Windows；如果你只在云端运行，别装到云端，也别把云端的 127.0.0.1 当成我的电脑。

1. 检查 Git、Rust stable、MSVC C++ 构建工具、Windows SDK；桌面端还需要 Node.js 22.19+ 和 WebView2。已有的工具不重复安装，缺的从官方渠道补齐；需要管理员权限或手动确认时，告诉我具体卡在哪一步。

2. 把仓库克隆到新的、可写的本地目录。进入仓库根目录，按 docs/deploy.md 从当前源码构建后端（如需启用语义向量检索，追加 `--features console-memory/onnx`）：
   cargo build --locked --release --workspace --manifest-path rust/Cargo.toml

3. 在仓库下用 local/data 和 local/models 保存数据，别用临时目录。把 CONSOLE_DATA_ROOT、CONSOLE_MODELS_ROOT 设为这两个目录的绝对路径。确认端口空闲；发现已有实例或端口被占用时不要停旧进程、改旧配置或共用数据，给新实例换端口。保持两个可选媒体服务关闭，设置 OFFICE_DOT_WAKE_ENABLED=0，从 rust/target/release/ 启动 console-supervisor.exe（或直接用 L1 console-mcp.exe 自动拉起）。用本机 /health 和 /status 验证 allReady、实例 ID 和 dataRoot，确认通的是刚启动的这一套。

4. 构建并打开桌面端。保持与后端一致的 CONSOLE_PORT，再从仓库根目录依次执行：
   npm --prefix desktop ci
   npm run build:tauri
   打开仓库根目录生成的 UC.exe，确认办公室和记忆库页面能加载。若没有图形桌面，先交付已验证的后端，把桌面端标为未验证。

5. 部署结束后保留服务运行，告诉我安装目录、桌面程序路径、控制面地址、已验证的结果，以及下次怎么启动。首次安装不要求配置模型、加入办公室、绑定会话、改宿主 MCP 或连接任何外部账号；这些等我提出再做。
```

## 接入宿主

现成宿主通过 MCP 使用办公室和记忆库。先确认能主动读消息，再决定要不要绑定会话和开启自动唤醒。只有自己在写接入代码时，才需要查[插件契约](docs/4.0插件标准包/接入契约.md)。

### 已内置的三款宿主插件（`host/`）

仓库 `host/` 下已内置三款完整宿主适配器，均建议直接链接或指向仓库源码路径，方便随仓库更新：

| 宿主 | 插件目录 | 怎么装 / 怎么挂 | 主要功能 |
| --- | --- | --- | --- |
| **DeepSeek Harness (DSH)** | [`host/plugin/`](host/plugin/README.md) | 将 DSH profile 下的 `node_modules/@dsh/console-host` 软链（Windows 可用 `mklink /J`）指向本目录并在 DSH 启用插件 | 自动 `POST /ensure`、反向端口 `19397` 唤醒、永久层与心境注入、空闲收尾提醒、过滤 `archivedSessionIds` 上报工作区与活跃会话 |
| **Antigravity** | [`host/antigravity/`](host/antigravity/README.md) | 运行 `node host/antigravity/install.mjs --profile prod`（联调可用 `--profile hostproof`）安装到 `~/.gemini/config/plugins/unified-console/`，按需核对生成 `config.json` 中的 `dataRoot` | `hook-shim.mjs` 直连仓库钩子：`SessionStart` 永久层注入、`PreInvocation` 队列与心境注入、轮次情绪结算、空闲收尾提醒、自动换会话与工作区上报 |
| **Codex（CLI / 桌面端）** | [`host/codex/`](host/codex/README.md) | 在 `<CODEX_HOME>/config.toml` 将 `[mcp_servers.unified_console_v4]` 的 `command` 设为 `node`、`args` 指向 `host/codex/mcp-entry.mjs`（若自定义了 `CODEX_HOME` 需在 `.env` 中显式传入 `CODEX_HOME` 与 `CONSOLE_DATA_ROOT`）；按需在 `<CODEX_HOME>/hooks.json` 的 `UserPromptSubmit` / `PostToolUse` / `Stop` 挂载 `emotion-hook.mjs` 与 `wrapup-hook.mjs` | 启动自动报到并登记 `queue_1.sqlite` 走 `direct-queue` 唤醒、采集未归档工作区与会话、每轮情绪注入与结算、收尾与交接提醒 |

其他任意支持 stdio MCP 的宿主（如 Cursor、Claude Code 等）可直接参照 [通用与三宿主模板](docs/4.0接入候选/README.md) 拉起 `console-mcp.exe`（L1 零代码即连）。

## 本地数据

| 目录 | 存放内容 |
| --- | --- |
| `local/data/` | 记忆、交接、办公室消息、配置、附件和日志 |
| `local/models/` | 可选模型和本地配套文件 |
| `local/webview/`（安装版） | 界面缓存与本地设置 |
| `extensions/<id>/`（可选） | 可选扩展包本体、独立数据 `data/`、专用工作区 `workspace/` 与可选模型 `models/`（模型权重不进 Git） |

默认情况下，源码版的 local/ 在仓库根目录，安装版的 local/ 在安装目录；两者不要共用数据。local/ 不进 Git，仓库不附账号凭据、模型权重或情绪词表。没有可选模型也能启动，记忆库仍可按关键词查找。[模型指南](docs/models.md)说明各模型用在哪里，以及没装时会怎样。

## 文档

| 想做什么 | 从这里开始 |
| --- | --- |
| 编译、启动或从旧版迁移 | [部署指南](docs/deploy.md) · [迁移与回退](docs/rust-integration.md) |
| 已接入的 Agent 怎么查记忆、用办公室 | [Agent 开工手册](docs/Agent开工手册.md) |
| 看记忆库怎么整理和做梦 | [记忆维护机制](docs/记忆维护机制.md) · [做梦作业单](docs/做梦作业单.md) |
| 看系统现行架构与模块设计 | [设计文档总索引](docs/设计文档/00-索引.md) |
| 看可选扩展与 VR 花园前后端说明 | [VR 花园扩展说明](docs/VR花园扩展说明.md) · [扩展包 README](extensions/vr-garden/README.md) |
| 报告问题 | [GitHub Issues](https://github.com/hyr980/unified-console-public/issues) |

## 许可

当前版本的项目自有代码采用 [GPL-3.0-only](LICENSE)。第三方素材、依赖、模型和数据各按自己的条款处理，见 [NOTICE](NOTICE.md) 和[分发清单](docs/distribution.md)。

![统一控制台团队合照](docs/assets/uc-team.png)
