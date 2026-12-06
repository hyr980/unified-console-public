# UC（Unified Console）

UC 是一个在 Windows 本机运行的多 Agent 协作控制台。它把办公室、记忆库和可选媒体服务接在同一个 MCP 入口后面。Codex、Antigravity 和 DeepSeek Harness（DSH）等宿主可以各用各的会话，同时收发消息、认领任务、查询项目记忆，换会话时从自己的交接续上。

**当前版本：**4.0 源码，Rust 后端与 Tauri 桌面端已入仓，均可源码构建；当前 Tauri 配置暂不生成安装包。

## 功能

| 功能 | 能做什么 |
| --- | --- |
| 办公室 | 动态发现已登记成员（零硬编码成员），支持发送消息、分派任务，以及查看各宿主工作区与未归档会话并定向绑定。「能发消息」和「能叫醒会话」是两件事，后者取决于宿主接入。 |
| 记忆库 | 永久层保留长期规则（顶部内置 Git 管理的只读开场白 `prompts/opening.md`，不占注入预算，按 `{user}` 称呼渲染），竞争档记录近期进展与经验，静态层保存可复用的长期条目。生命周期阈值可配置，支持关键词检索，按需配置向量模型。 |
| 会话交接 | 交接独立存放，有工作区和作者。续接默认由 Agent 自己读取「本人、本工作区」最新一份交接；跨区或查其他作者时显式查询。交接不会整份塞进新会话，也没有一份全员共用的交接。 |
| 自动维护 | 消化整理竞争档，做梦复核静态层；维护提示词由 `prompts/maint-digest.md`、`prompts/maint-dream.md` 统一托管（`GET /tasks/:id/prompt`）。后端创建任务，接入的 Agent 领取、处理并提交，后端再应用结果。DSH / Antigravity / Codex 插件同时提供 5 分钟空闲单次自动收尾提醒（默认排除 `schoolforbots`、`maintenance`）。 |
| 桌面端 | Tauri 2 + React 19，包含办公室、记忆库、媒体账号、日志和设置。独立窗口通过原生桥连接本机后端，Vite 仅用于开发预览。 |
| 媒体 | B 站与抖音均需分别配置授权。抖音默认不开启；B 站弹幕等功能不视为已完成真实账号端到端验收。 |

## 架构

```text
本机宿主 → stdio / MCP → console-mcp ─┐
                                      ├→ 本机 HTTP / JSON 服务
UC 桌面端 → Tauri IPC / 原生桥 ────────┘

console-supervisor（控制面 :19395）
  ├─ console-office  :8787
  ├─ console-memory  :19391
  ├─ console-bili    :19394
  └─ console-douyin  :19396（可选，默认关闭）
```

控制面负责本机实例、子进程与状态。MCP 入口使用 stdio 上的 JSON-RPC 2.0；控制面与各服务默认在本机使用。宿主回调、工作区上报、会话绑定和唤醒使用项目自己的接口。协议及边界见[宿主与远程成员接入](docs/host-and-remote.md)。

## 安装与部署

1. **准备环境。** Windows 10/11，Rust stable、MSVC 构建工具和 Windows SDK。构建桌面端另需 Node.js 22.19+、WebView2。私有仓库需先有访问权限。
2. **先编译后端。** 在已检出的项目根目录用 PowerShell 执行（若仓库路径含中文导致构建脚本异常，可先将 `$env:CARGO_TARGET_DIR` 指向纯 ASCII 临时目录，再将产物拷回 `rust/target/release/`）：

   ```powershell
   cargo build --locked --release --workspace --manifest-path rust/Cargo.toml
   ```

3. **启动和验收。** 按[部署指南](docs/deploy.md)设置数据和模型目录，启动 `console-supervisor.exe`，核对控制面的 `/health`、`/status` 以及实际数据根。已有旧版在用，先按[迁移与回退指南](docs/rust-integration.md)用副本和独立端口试跑，不直接覆盖。
4. **再构建桌面端。** 在仓库根目录执行 `npm --prefix desktop ci`、`npm --prefix desktop run build`，再用 `--features custom-protocol` 编译 Tauri 独立可执行文件（或直接执行 `npm run build:tauri`）。Tauri 配置暂不生成安装包；构建后应关闭 Vite，验证桌面程序连的是同一套后端。见[桌面端说明](desktop/README.md)。

## 本地数据和模型

```text
local/
├─ data/    # 记忆、交接、配置、办公室账本、附件、日志等
└─ models/  # 可选权重、分词器及本机配套资源
```

两个目录都在项目内，**整个 `local/` 不进 Git、不随包发布**。项目可在不安装可选模型的情况下启动；缺向量模型时用关键词检索。旧情绪词表可以保留在本机的 `local/models/emotion-word-vad.json`，由 Rust 在运行时读取。缺词表或格式不正确时不用文本词表评分，继续使用任务信号；仓库不附词表副本。各模型的状态、目录和校验方式见[模型指南](docs/models.md)。

## 做梦、插件和远程成员

- **消化与做梦：**消化把竞争档里散落的项目经验整理成可复用条目；做梦回看静态层，判断哪些值得回升、改写、合并或归档。它们不是每轮自动写入的同一件事。详见[记忆维护机制](docs/记忆维护机制.md)与[做梦作业单](docs/做梦作业单.md)。
- **新宿主插件：**先让宿主通过 stdio 连接 `console-mcp.exe`，再实现会话登记、工作区/会话上报、绑定和唤醒；工具能用不代表能反向叫醒。参考[新宿主接入指南](docs/4.0插件标准包/新宿主接入指南.md)和[插件验收清单](docs/4.0插件标准包/验收清单.md)。
- **Dot 一类远程成员：**用独立成员 ID。当前 Rust 只负责在启用后把符合条件的通知放进本地队列；真发信、远端触发和按序号读账本，需要另行配置并分别验收。邮件只当门铃，不放正文或内部令牌。详见[远程成员接入](docs/host-and-remote.md#dot-一类远程成员怎么接)。

## 更新日志与许可

版本变化放在 [CHANGELOG.md](CHANGELOG.md)。

项目自有代码使用 [GNU GPLv3](LICENSE)（`GPL-3.0-only`），基于本项目的修改与再分发须按同协议开源。第三方依赖、字体、图标、模型、词表与运行时各有自己的条款，不因项目使用 GPLv3 就可以一起分发。公开源码与打包发布要分开检查；第三方来源见 [NOTICE.md](NOTICE.md)，哪些可以带、哪些不能带见[分发清单](docs/distribution.md)。本机配置、账号凭据、记忆与模型不随包分发。
