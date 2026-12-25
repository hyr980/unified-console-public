# 第三方来源与致谢

这里区分当前 4.0 的依赖、仍保留在源码中的移植，以及旧版的历史致谢。感谢这些项目和作者。版本以仓库锁文件为准；下面是主要依赖和来源，不是完整的安装包物料清单。

## Git 画布设计参考

- [React Flow / xyflow](https://github.com/xyflow/xyflow/tree/main/packages/react)（MIT），参考画布平移、缩放和拖动阈值的交互设计。
- [D3 Zoom](https://github.com/d3/d3/blob/main/docs/d3-zoom.md)，参考以指针为锚点缩放及区分点击与拖动。

- [GitGraph.js](https://github.com/nicoespeon/gitgraph.js)，参考提交图中的分支泳道与合并关系。
- [React Flow 自定义连线教程](https://reactflow.dev/learn/customization/custom-edges)与[图交互设计参考](https://github.com/cheneeheng/agent-skills/blob/main/plugins/ceh-web-frontend/skills/visualize-graph-cytoscape/SKILL.md)，参考连线分层及命中范围。

- [GitHub Desktop](https://github.com/desktop/desktop)：参考提交差异视图的红绿增删标记与双列行号。UC 的差异查看器用自己的 React 组件解析 Git 补丁；GitHub Desktop 是界面参考，不是运行依赖，也不随包分发。

## 当前 4.0：主要依赖

| 组件 | 已锁定版本 | 在统一控制台里做什么 | 上游声明 |
| --- | --- | --- | --- |
| [Tauri](https://v2.tauri.app/) / [tauri-build](https://github.com/tauri-apps/tauri) | 2.13.0 / 2.8.0 | Windows 桌面外壳、原生桥接、内嵌多视口浏览器（启用 `unstable` 特性，复用系统 WebView2）及构建 | Apache-2.0 OR MIT |
| [React / React DOM](https://react.dev/) | 19.3.1 | 桌面界面及渲染 | MIT |
| [Lucide](https://lucide.dev/)（`lucide-react`） | 0.511.0 | 桌面图标 | npm 包声明 ISC；图标来源见[上游许可](https://lucide.dev/license) |
| [Three.js](https://threejs.org/)（`three` / `@types/three`） | 0.187.0 / 0.187.0 | 桌面端「向量图谱」3D WebGL 视图的按需渲染与交互 | [MIT](third-party-licenses/three-0.187.0.txt) |
| [Vite](https://vite.dev/) / [TypeScript](https://www.typescriptlang.org/) | 6.4.6 / 5.8.3 | 界面构建、类型检查 | MIT / Apache-2.0 |
| [Axum](https://github.com/tokio-rs/axum) / [Tokio](https://tokio.rs/) | 0.7.9 / 1.54.1 | 本机后端 HTTP 接口及异步运行 | 均为 MIT |
| [Reqwest](https://github.com/seanmonstar/reqwest) / [rusqlite](https://github.com/rusqlite/rusqlite) | 0.12.28 / 0.32.1 | 后端 HTTP 客户端和 SQLite 数据访问 | MIT OR Apache-2.0 / MIT；SQLite 本身单独核对 |
| [ort](https://github.com/pykeio/ort) / [Tokenizers](https://github.com/huggingface/tokenizers) | 2.0.0-rc.15 / 0.20.4 | 可选 ONNX 向量编码的 Rust 绑定及分词 | MIT OR Apache-2.0 / Apache-2.0 |
| [manifolds-rs](https://github.com/bixverse/manifolds-rs) / [ann-search-rs](https://github.com/bixverse/ann-search-rs) | 0.11.0 / 0.14.0 | 桌面端「向量图谱」的 UMAP 投影与近邻图构建 | 均为 MIT |
| [faer](https://codeberg.org/sarah-quinones/faer) / [ndarray](https://github.com/rust-ndarray/ndarray) | 0.24.4 / 0.17.2 | 上述投影用到的线性代数与数组运算（连同上游 `gemm`、`nano-gemm`、`pulp`、`equator`，均为 MIT） | MIT / MIT OR Apache-2.0 |
| [qrcode](https://github.com/kennytm/qrcode-rust)，kennytm | 0.15.0 | B 站扫码登录时把上游返回的二维码内容编成 SVG 图（后端 `/api/login/qr` 的 `qrDataUrl`）。只开 `svg` 特性，未启用会带入 `image` 库的默认特性。 | [MIT](third-party-licenses/qrcode-0.15.0.txt)（上游为 MIT OR Apache-2.0，按 MIT 用） |
| [tauri-plugin-dialog](https://github.com/tauri-apps/plugins-workspace) | 2.9.0 | Git 板块「选择文件夹」用的系统原生文件夹选择器（`plugin:dialog\|open`，权限只放行 `dialog:allow-open`）。Windows 上关掉默认的 `gtk3` 特性，非 Windows 保留默认。 | [Apache-2.0 OR MIT](third-party-licenses/tauri-plugin-dialog-2.9.0.txt) |
| [tauri-plugin-single-instance](https://github.com/tauri-apps/plugins-workspace) | 2.5.5 | Windows 桌面端单实例守护，防止同时打开多个 UC 桌面窗口并把二次启动唤回既有窗口；版权归属 `Copyright (c) 2017 - Present The Tauri Programme in the Commons Conservancy` | [Apache-2.0 OR MIT](third-party-licenses/tauri-plugin-single-instance-2.5.5.txt) |
| [tauri-plugin-fs](https://github.com/tauri-apps/plugins-workspace) | 2.8.0 | dialog 插件的传递依赖（选择器拿到路径后登记目录范围），本项目自身不直接调用它的命令 | [Apache-2.0 OR MIT](third-party-licenses/tauri-plugin-fs-2.8.0.txt) |
| [tauri-plugin](https://github.com/tauri-apps/tauri) | 2.8.0 | 上面两个插件的构建期依赖（生成命令与权限清单），不随运行期接口暴露 | Apache-2.0 OR MIT |
| [rfd](https://github.com/PolyMeilex/rfd)（Rusty File Dialog），Bartłomiej Maryńczak | 0.18.0 | dialog 插件底层的原生对话框实现；Windows 上走系统 Shell 对话框 | [MIT](third-party-licenses/rfd-0.18.0.txt) |

核对入口：[后端 Cargo.lock](rust/Cargo.lock)、[桌面壳 Cargo.lock](desktop/src-tauri/Cargo.lock)、[桌面界面 package-lock.json](desktop/package-lock.json)、[隧道辅助进程 go.mod](tools/uc-tsnet/go.mod) / [go.sum](tools/uc-tsnet/go.sum)。Windows 上的 [WebView2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution) 是微软独立运行时，不是本项目自有组件或 GPL 授权代码。当前 Tauri 配置未覆盖 `webviewInstallMode`，按 [Tauri Windows 安装器默认模式](https://v2.tauri.app/distribute/windows-installer/#webview2-installation-options) 使用系统 Evergreen Runtime；缺失时下载微软官方引导程序，不固定内置 Chromium/WebView2 运行时包。最终安装包仍需核对构建实际配置；若以后改为内置固定运行时或离线安装器，另按微软的分发说明、适用条款和第三方声明核对。ONNX Runtime 动态库需按 [可选模型指南](docs/guide/advanced/models.md) 自备。分发时按实际产物逐项核对上游许可与声明，见 [分发清单](docs/design/distribution.md)。

> **依赖变更核对（统一记忆召回与情景索引，Phase 1–4）**：该轮改动未向 `rust/Cargo.toml`、`rust/crates/console-memory/Cargo.toml`、`rust/crates/console-mcp/Cargo.toml`、`desktop/package.json` 或 `desktop/src-tauri/Cargo.toml` 新增任何 Cargo 或 npm 第三方依赖；新增模块（`episodic.rs`、`recall_config.rs`、`unified_recall.rs`）均仅复用既有工作区依赖与标准库实现。
>
> **依赖变更核对（UC 0.3.0：内嵌浏览器、公网隧道 / 远程 MCP 网关与用量总览）**：
> - Rust / npm 零新增第三方包：`rust/Cargo.lock`、`desktop/src-tauri/Cargo.lock`、`desktop/package-lock.json` 均无新增依赖（`console-mcp` 复用工作区既有 `axum` 0.7.9 提供可选本机 `/mcp` HTTP 网关，`uc-desktop` 仅启用 Tauri 既有 `unstable` 特性实现多视口子 WebView2，三家宿主离线用量与上下文上报均使用 Node.js 标准库与 `node:sqlite` / `node:zlib` 零依赖实现）。
> - 独立 Go 辅助进程 `tools/uc-tsnet`（产出 `uc-tsnet.exe`）：直接依赖仅 `tailscale.com v1.78.1`（[BSD-3-Clause](third-party-licenses/tailscale-v1.78.1.txt)）；2026-12-25 以 `go version -m` 复核实际 Windows amd64 二进制，确认含 43 个第三方 Go 模块（包含 Tailscale 本身）；根许可核查为 BSD / MIT / Apache-2.0 等宽松许可。逐模块的上游 LICENSE、COPYING、COPYRIGHT、PATENTS、NOTICE（如有）与 Go 1.27.5 运行时声明已汇总到 [Windows amd64 Go 依赖许可清单](third-party-licenses/uc-tsnet-go-dependencies-windows-amd64.txt)。这不是对嵌入资源或最终安装包的完整权利审计，发版须按实际物料复核。

### 内置运行时（安装包随包，不是源码依赖）

**Tailscale 内嵌网页资产（传递物料）**：2026-12-25 已在实际 `uc-tsnet.exe` 中逐字节确认 `github.com/tailscale/web-client-prebuilt` v0.0.0-20240226180453-5db17b287bf1 的 HTML、gzip CSS/JS 和 Inter WOFF2 均被内嵌。网页 JS 保留 React、React DOM、scheduler、use-sync-external-store 及 classnames 的 MIT 版权提示，亦含 Tailscale BSD-3-Clause 声明。Inter 字体名表确认 Version 3.019; git-0a5106e0b，单独适用 [SIL OFL 1.1 正本](third-party-licenses/inter-3.019-OFL.txt)（[对应上游版本](https://github.com/rsms/inter/blob/0a5106e0b/LICENSE.txt)）；不将该字体重新许可为 GPL 或单独销售。根 Go 模块许可不等于网页打包的全部前端物料许可。已循预构建提交 [5db17b2](https://github.com/tailscale/web-client-prebuilt/commit/5db17b287bf192ca9dbe1e4613c41be88b889413) 与上游锁定提交 [82c569a](https://github.com/tailscale/tailscale/commit/82c569a83a8cca619da6a85c8f1b9a5d81b08d92)，使用其父提交 [95f2656 的 package.json](https://github.com/tailscale/tailscale/blob/95f26565dba852dcc5ab8e77dad66d672dbe7e58/client/web/package.json) 与 [yarn.lock](https://github.com/tailscale/tailscale/blob/95f26565dba852dcc5ab8e77dad66d672dbe7e58/client/web/yarn.lock) 做保守依赖闭包（未发现独立构建签名，不宣称每个包均实际进入 bundle）。50 个运行时包及可能产生嵌入代码/样式的 Vite、Tailwind CSS 共 52 个精确 npm 包均通过锁定哈希核对，声明 MIT、ISC 或 0BSD。见 [网页传递物料许可与证据清单](third-party-licenses/tailscale-web-client-prebuilt-20240226-notices.txt)：25 个包附精确包内原始声明，23 个 Radix 包补历史共同 MIT 正本，另外两项 MIT 包补上游后来添加的文本并标识日期；wouter 2.12.1（ISC、署名 Alexey Taktarov）及 client-only 0.0.1（MIT、浏览器入口为空，未发现非空诊断字符串在 JS 中）原包及可追溯版本未附完整原始版权声明，已保存准确版本的许可声明、可确认归属和 SPDX 标准文本参考，不伪造版权年份或将后续改许可套回旧版。未发现禁止再分发的新增许可，但以上缺失原始声明属于披露的验收边界，最终分发需核对并随包保留所有相应声明。

Git 板块**不依赖用户机器预装** Git 与 gh，发行时随包携带（定案 #4720 / #4768③）。两者的版本与 SHA256 固定在一个清单里，打包脚本按清单取官方资产、校验后解进安装包；两者的许可文本在打包时从官方包里复制出来一起分发。

| 组件 | 固定方式 | 在统一控制台里做什么 | 上游许可 |
| --- | --- | --- | --- |
| [Git for Windows](https://gitforwindows.org/) | [scripts/bundle/git-gh-pins.json](scripts/bundle/git-gh-pins.json) 固定 tag / 资产名 / SHA256；`scripts/bundle/bundle-git-gh.ps1` 校验后才使用 | Git 板块的一切本地读写（提交图、提交、合并、推送）都用随包 git，不去找系统 PATH | GPL-2.0；随包附 `third-party-licenses/git-for-windows-<版本>.txt`（取自官方包 `COPYING`） |
| [GitHub CLI](https://cli.github.com/)（`gh`） | 同上 | GitHub 登录、仓库/搜索/PR/Issue、Star、Fork 全部经它，UC 不直连 API、不存令牌 | MIT；随包附 `third-party-licenses/github-cli-<版本>.txt`（取自官方包 `LICENSE`） |
| [Tailscale `tsnet`](https://pkg.go.dev/tailscale.com/tsnet)（`tailscale.com` v1.78.1） | [tools/uc-tsnet/go.mod](tools/uc-tsnet/go.mod) / [go.sum](tools/uc-tsnet/go.sum) 锁定版本，编译为 `uc-tsnet.exe` 随包携带 | 默认关闭的本机隧道守护进程，用于按路由将受控回环服务经 Tailscale Funnel 安全暴露（拦截核心管理端口） | [BSD-3-Clause](third-party-licenses/tailscale-v1.78.1.txt)；另见 [实际链接 Go 模块与运行时许可](third-party-licenses/uc-tsnet-go-dependencies-windows-amd64.txt) |

本文只列来源与许可归属；Git 与 gh 的具体版本号以 `git-gh-pins.json` 的实际内容为准（空值表示尚未固定）。核对工具：`node scripts/bundle/check-bundle.mjs --strict`（逐个复算哈希、检查是否绑定了作者机器路径）。细节见 [内置 Git 与 gh](docs/内置Git与gh.md)。

## 当前源码保留的移植或兼容实现

| 来源 | 当前实现及使用范围 | 上游许可文本 |
| --- | --- | --- |
| [MiniSearch 7.2.0](https://github.com/lucaong/minisearch)，Luca Ongaro | [`multi.rs`](rust/crates/console-memory/src/multi.rs) 在 Rust 中复现 BM25 参数与评分逻辑，当前后端不加载 `minisearch` npm 包。 | [MIT](third-party-licenses/MiniSearch-7.2.0.txt) |
| [ts-fsrs 6.0.0](https://github.com/open-spaced-repetition/ts-fsrs)，Open Spaced Repetition | [`heat.rs`](rust/crates/console-memory/src/heat.rs) 移植用于记忆热度计算的参数和公式，当前后端不加载 `ts-fsrs` npm 包。 | [MIT](third-party-licenses/ts-fsrs-6.0.0.txt) |

## 可选外部工具

- **抖音开放平台 `douyin-open-cli`**：外部命令行工具，由 [抖音开放平台](https://developer.open-douyin.com/forum/synthesize/post/6b11b48ad8bbe09fad62690b) 提供。UC 仅查找并调用用户自行安装的可执行文件，不随源码或安装包分发该工具。放置方法见 [Windows 部署](docs/guide/advanced/deploy.md)。

## 可选模型与数据

- **语义检索**：启用 `onnx` 构建选项并备齐本机分词器、BGE 模型文件和 ONNX Runtime 动态库后才可使用向量编码。未启用或加载失败时使用关键词检索，从结果里区分是否实际使用了向量。底座与转换产物见 [可选模型指南](docs/guide/advanced/models.md)。
- **情绪引擎**：现行 v3 情绪引擎使用结构化事实状态机，不读取 `emotion-word-vad.json`；旧版 v1/v2 情绪引擎已退役移除。项目不提供 [NRC-VAD](https://saifmohammad.com/WebPages/nrc-vad.html) 原始数据或其派生词表，也不把内容编译进程序。
- **历史情绪模型**：[Horizon-Labs 的多语情绪模型](https://huggingface.co/Horizon-Labs/multilingual-emotions-small) 和来源链不完整的 `goemotions-v1` 是旧版记录，不列为当前 Rust 版的安装项，不随项目分发。

本项目不随源码或安装包提供模型权重、分词器或情绪词表。允许安装或本机读取不等于允许再分发；项目自己的许可不替代任何上游条款。

## 历史致谢与设计参考

下列记录保留早期项目的出处。`backend/*.mjs`、旧 WPF 壳和旧模型路径只作历史定位，不是当前 Rust 版的依赖或安装步骤。沿用到当前宿主插件的参考另行标明。

### 旧 WPF 桌面端与 Node.js 依赖

- 旧版桌面壳使用 [WPF UI](https://github.com/lepoco/wpfui) 的 Fluent 模板与 NuGet 包。感谢 Leszek Pomianowski 和 WPF UI Contributors。旧版曾使用 4.2.0，后来升到 4.3.0；4.0 已改用 Tauri 与 React，不需要 NuGet 或 `dotnet build`。
- 旧版 Node 记忆库通过 npm 使用过 `minisearch` 7.2.0、`ts-fsrs` 6.0.0、`onnxruntime-node` 与当时的分词包。当前 Rust 版的保留实现和动态运行时说明见上文。

以下条目记录原有的设计参考。

### dsh-memento

`backend/memory/service/lib/protocol/retrieval.mjs` 与 `visibility.mjs` 参考了其架构。

- 项目：https://github.com/PerryLink/dsh-memento
- 作者：PerryLink
- 许可：Apache-2.0
- 参考两点：检索提供者的三角色 seam（Service Definition / Provider / Consumer）与优雅降级；可见性规则（`agentKey` 为空即共享层，否则按 `scope` 与 `workspaceKey` 过滤）

### dsh-memoir（当前 DSH 插件仍参考）

已退役的宿主自动收尾提醒（原 `host/plugin/lib/reminder.js`）曾参考其口径，保留历史致谢。

- 项目：https://github.com/Qinling-Melon-Farmers/dsh-memoir
- 作者：Qinling-Melon-Farmers
- 许可：Apache-2.0
- 参考三项默认值（`every` / `cooldownMin` / `minTools`）与两条去重规则
- **实现方式不同**：memoir 会插入消息让模型再跑一整回合；本项目只用纯规则判断、加一行提醒，不调模型

### DSH 宿主自带实现

`host/plugin/lib/bili-auto-handover.mjs` 判断上下文占比时，取数顺序参考 DSH 自带的会话实现。

- 出处：`dsh-client-ui-conversation/context-occupancy.ts`
- 规则：`projectedTokens ?? pressureTokens`，两者都没有则不判
- 属于 DSH 宿主内部实现，非独立开源项目

### bilibili-watch 与 B 站眼睛

`backend/bili/lib/api.mjs` 与 `per-agent.mjs` 的两处做法参考了它们。

- https://github.com/VZService/SKILL_bilibili-watch — 字幕全读、画面选看的思路
- Bilibili Eyes 系列 MCP — 日报标题行用 `### BV号` 的格式
- **未复制代码**：本项目自己调 B 站 playurl 接口取 DASH 流、用 ffmpeg 抽帧

### AstrBot 插件生态

[早期能力清单](docs/archive/AstrBot插件移植清单.md)记录了从中筛选的能力范围，用于确定 B 站模块要覆盖什么。

- 插件市场：https://github.com/AstrBotDevs/AstrBot_Plugins_Collection
- 清单中逐个列了作者与仓库地址
- **B 站模块是独立实现**：早期 Node 版未引入 AstrBot 运行时，也未复制插件源码

### 人设卡（Persona）

`backend/memory/service/lib/renderStore.mjs` 的 `personaBlock()` 从 `mem.db` 取 `pinned = 1` 或 `inject_kind = 'always'` 的条目，按 `track` 排序后**全文**渲染为 `## 我是谁` 段。

「人设卡」在 DSH 生态被多个插件使用过，例如 [dsh-soul-md](https://www.npmjs.com/package/dsh-soul-md)、[dsh-persona-cards](https://dshplugin.online/plugins/lyufeng000--dsh-persona-cards)、[dsh-persona-panel](https://dshplugin.online/plugins/mihomooo--dsh-persona-panel)，共同形态是「一张常驻的人物设定，全文注入，优先级最高」。

- 本项目为**独立设计**：数据落在自己的 SQLite（`items` 表），靠 `pinned` / `inject_kind` 两个字段标记，与上述插件无代码关系
- 参考的只有「常驻全文、最高优先级、独立成段」这一通用形态

### 内嵌浏览器、公网隧道与用量总览（设计参考，非运行依赖）

以下条目仅作为界面交互与架构参考；实际使用的 Tauri、Windows WebView2 系统运行时及 Tailscale 依赖另见上文：

- **内嵌多视口浏览器**：参考 [Tauri v2 官方 multiwebview 示例](https://github.com/tauri-apps/tauri/blob/dev/examples/multiwebview/main.rs) 与 [WebViewer2](https://github.com/SomewhatCls/WebViewer2) 的子 WebView 隔离与布局思路；UC 直接复用 Windows 系统 WebView2，独立实现透明初始态、独立 `data_directory` 与 `proxy_url` 切换及原生 HWND 防遮挡逻辑。
- **用量总览与上下文圆环**：各宿主适配器均严格离线只读解析各自原生本地日志（不依赖也不读取任何第三方统计插件数据）；按天热力图矩阵参考常见的年度方格热力图展示形态，上下文圆环参考 Antigravity 客户端用量圆环视觉风格并改为展示已用比例及断读冻结态。

### 统一记忆召回与情景索引（设计参考，非运行依赖）

`docs/design/architecture/07-统一记忆召回与情景索引设计.md` 及其对应 Phase 1–4 实现为独立 Rust 实现，未引入新依赖或复制外部源码，仅在架构设计与算法模型层面参考了以下公开工程与文献：

- **开源工程对照**：
  - **NVIDIA NOOA**：参考主被动共用检索流水线、被动召回 `touch=False` 及分离“命中 / 注入 / 使用”反馈。
  - **OpenClaw Active Memory**：参考显式触发线索与语义相似度分离、以硬门槛允许零召回。
  - **Hindsight**：参考跨层去重（提炼观察与原始事实择优）与仅在新真实用户输入时触发。
  - **Mem0**：参考前置去框架噪声与超时静默退回。
  - **ai-companion**：参考区分「想起 → 相信 → 使用 → 表达」四阶段，后台仅提供回忆线索。
  - **Minecraft AI / ZifaMem（反例对照）**：用作反面参考，避免把多维评分盲目揉为总分或让情绪状态机支配检索。
- **认知科学与计算模型**：
  - **非自主自传体记忆（Berntsen, 2009/2010/2021）与线索过载（Watkins, 1975）**：指导高区分度线索触发与泛化线索稀释。
  - **ACT-R 激活方程（Anderson et al.）**：参考扇出效应（Fan Effect）与硬阈值 $\tau$ 零召回机制。
  - **海马体索引理论（Teyler & Rudy, 2007）与 HippoRAG（NeurIPS 2024）**：参考不复制正文的稀疏事件锚点索引与轻量图扩散。
  - **多源情境模型 CMR（Polyn et al., 2009）与事件边界 EST（Zacks et al.）**：参考滑动情境向量与话题突变重置机制。
  - **情绪一致性记忆（MCM）元分析**：作为不把情绪当作主召回驱动力的依据。

### 学术与算法来源

这张表记录早期研究与算法参考；当前代码移植另列于上文。

| 来源 | 用在哪 | 具体 |
|---|---|---|
| [Generative Agents](https://arxiv.org/abs/2304.03442) — Park et al. 2023 | 记忆热度衰减 | `recency = 0.995^小时` 的指数衰减形式 |
| [IFScale](https://arxiv.org/abs/2507.11538) | 永久层排序 | 长指令列表有前段偏置 ⇒ 按 `prio` 降序排 |
| [Instruction Hierarchy](https://arxiv.org/abs/2404.13208) | 冲突裁决提示 | 模型不天然区分优先级 ⇒ 显式写明「红线 > 做事 > 思考 > 偏好」 |
| Ebbinghaus 遗忘曲线 | 衰减模型备选 | `S(t)=S₀·e^(−λt)`，半衰期按领域取 1~30 天 |
| OCC 情绪模型 — Ortony, Clore, Collins (1988) | 情绪分类 | 组合规则与中文译名 |
| RRF（倒数排名融合） | 混合检索融合 | `score = Σ 1/(k + rank_i)`，k=60 取论文推荐值 |
| MMR（最大边际相关） | 结果去冗余 | `λ·sim(q,d) − (1−λ)·max sim(d, 已选)`，λ=0.7 |
| [BM25](https://en.wikipedia.org/wiki/Okapi_BM25) | 全文检索 | 旧版用 `minisearch`；当前为 Rust 实现 |
| [FSRS](https://github.com/open-spaced-repetition/ts-fsrs) | 间隔重复调度 | 旧版用 `ts-fsrs`；当前为 Rust 实现 |

### B 站 WBI 签名

早期 `backend/bili/lib/api.mjs` 的 `MIXIN_KEY_ENC_TAB` 是 64 项重排表，属于 B 站前端脚本中的固定常量。

- 无官方文档，公开资料见 https://github.com/SocialSisterYi/bilibili-API-collect
- 该表是公开可观察到的协议参数；实现沿用该参数，不等于引用资料项目的源码
- 签名逻辑（取 key、按表重排、截取 32 位、排序拼接、MD5）为本项目重写

## 免责

本项目自有代码按 [GPL-3.0-only](LICENSE)「原样」提供；第三方部分适用各自的条款。

- B 站相关代码依赖其网页接口的现行行为，接口调整后可能失效。使用前请自行确认符合《哔哩哔哩用户协议》与服务条款；频次限制、账号风险由使用者承担。
- 本项目与哔哩哔哩官方、Tailscale Inc. 或任何第三方 AI 平台均无隶属或官方合作关系，未获其授权或认可。
- 公网隧道（Tailscale Funnel）与远程 MCP 网关均默认关闭；启用后的公网暴露范围、账号授权、访问令牌保管及对上游服务条款的遵守由使用者自行负责。
- 内嵌浏览器仅提供本机隔离的 WebView2 浏览视口与可选代理端口配置，不绕过或修改第三方站点认证机制；访问第三方网页服务请遵守对应平台条款。
- 情绪模型输出仅为程序内部状态，不构成心理学或医学判断。
- 记忆库与办公室存储的是使用者自己的数据，请自行备份。
- 若上述来源方认为本项目的使用方式不当，请联系删除或调整。
