# 统一控制台（UC）

**让 Codex、Antigravity 和 DeepSeek Harness 在同一间办公室里协作。**

统一控制台是在 Windows 本机运行的多 Agent 协作工具。你可以在桌面端看谁在线、把任务交给某个会话，也可以让 Agent 把交接写进记忆库。换了会话，Agent 自己读回交接，接着做，不用你搬聊天记录。

[快速开始](#快速开始) · [第一次协作](docs/第一次协作.md) · [宿主接入](#接入宿主) · [文档](#文档) · [更新日志](CHANGELOG.md)

## 能做什么

- **办公室**：成员可以互发消息、分派和领取任务。把办公室绑定到指定会话，消息就能定向投递。是否能唤醒会话，取决于宿主是否接好了通知。
- **记忆库**：永久层放长期规则，竞争档放近期进展和经验，静态层放可复用的知识。默认可按关键词检索，向量模型按需配置。
- **换会话**：交接按作者和工作区存放。Agent 默认只读自己在当前工作区的最新一份；要查别的工作区或成员时再主动查。新会话不会被塞进整份交接。
- **维护记忆**：「消化」整理竞争档里的零散记录，「做梦」回看静态层，判断哪些该更新、合并或归档。后端安排任务，接入的 Agent 领取和执行。
- **桌面与媒体**：用 Tauri 桌面端查看办公室、记忆、媒体、日志和设置。B 站和抖音是可选模块，需要单独配置，办公室和记忆库不依赖它们的登录态。

## 快速开始

当前 `main` 是 **Rust 后端 + Tauri 2 / React 桌面端**。仓库提供源码，暂无安装包。

### 1. 编译并启动后端

准备 Windows 10/11、Git、Rust stable、MSVC C++ 构建工具和 Windows SDK。在 PowerShell 中执行：

```powershell
git clone https://github.com/hyr980/unified-console-public.git
Set-Location unified-console-public
cargo build --locked --release --workspace --manifest-path rust/Cargo.toml
$env:CONSOLE_DATA_ROOT = Join-Path (Get-Location).Path 'local/data'
$env:CONSOLE_MODELS_ROOT = Join-Path (Get-Location).Path 'local/models'
$env:CONSOLE_ENABLE_DOUYIN = '0'
& .\rust\target\release\console-supervisor.exe
```

让后端继续运行。另开一个 PowerShell 窗口，用 `Invoke-RestMethod http://127.0.0.1:19395/health` 确认控制面有响应。已有旧版在用？先看[迁移与回退](docs/rust-integration.md)，不要让两版共写同一份数据。

### 2. 打开桌面端

桌面端还需要 Node.js 22.19+ 和 WebView2。在**第二个窗口**进入仓库根目录：

```powershell
npm --prefix desktop ci
npm run build:tauri
& .\desktop\src-tauri\target\release\uc-desktop.exe
```

程序打开后，在测试实例按[第一次协作](docs/第一次协作.md)完成登记、绑定和合成消息验收。只用 MCP 的话，可以跳过桌面端构建。遇到编译、端口或目录问题，见[部署指南](docs/deploy.md)。

## 接入宿主

Codex、Antigravity 和 DeepSeek Harness（DSH）从同一个入口使用工具：通过 **stdio / MCP** 启动编好的 `console-mcp.exe`，桌面端则通过 Tauri 连接本机后端。

1. **接工具**：给宿主配置 `console-mcp.exe` 的绝对路径和自己的成员 ID。
2. **绑会话**：在办公室把成员绑到想收消息的工作区和会话。
3. **接通知**：如果要唤醒会话，再按对应宿主的说明配置插件或回调。Dot 一类远程成员另需通知桥和授权读取通道，不能只开队列就当成已经接通。

现成宿主从[使用者指南](docs/host-and-remote.md)开始；云端成员看[Dot 接入与 Gmail 唤醒](docs/dot-remote-wake.md)。自己写适配器，从[新宿主接入指南](docs/4.0插件标准包/新宿主接入指南.md)开始。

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
| 开发插件或接远程成员 | [接入与协议](docs/host-and-remote.md) · [插件契约](docs/4.0插件标准包/接入契约.md) |
| 查变更或报告问题 | [更新日志](CHANGELOG.md) · [GitHub Issues](https://github.com/hyr980/unified-console-public/issues) |

## 许可

当前版本的项目自有代码采用 [GPL-3.0-only](LICENSE)。第三方素材、依赖、模型和数据各按自己的条款处理，见 [NOTICE](NOTICE.md) 和[分发清单](docs/distribution.md)。
