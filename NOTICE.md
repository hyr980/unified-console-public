# 第三方来源与致谢

本文档记录 Unified Console（UC）当前版本的主要开源依赖、随包运行时、源码内移植算法及设计/学术参考。具体依赖版本以仓库锁文件为准，下面列出主要组件与出处，不是完整的安装包物料清单。感谢这些开源项目与作者。

## 主要运行与构建依赖

| 组件 | 已锁定版本 | 在 UC 中的用途 | 上游许可 |
| --- | --- | --- | --- |
| [Tauri](https://v2.tauri.app/) / [tauri-build](https://github.com/tauri-apps/tauri) | 2.13.0 / 2.8.0 | Windows 桌面外壳、原生 IPC 桥接、内嵌多视口浏览器（启用 `unstable` 特性，复用系统 WebView2）及构建 | Apache-2.0 OR MIT |
| [@tauri-apps/api](https://github.com/tauri-apps/tauri) | 2.13.0 | 桌面端官方 IPC 与事件 API；替代全局注入接口 | [MIT](third-party-licenses/tauri-apps-api-2.13.0-MIT.txt) OR [Apache-2.0](third-party-licenses/tauri-apps-api-2.13.0-Apache-2.0.txt) |
| [React / React DOM](https://react.dev/) | 19.3.1 | 桌面端界面渲染 | MIT |
| [Lucide](https://lucide.dev/)（`lucide-react`） | 0.511.0 | 桌面端图标 | npm 包声明 ISC；图标来源见[上游许可](https://lucide.dev/license) |
| [Three.js](https://threejs.org/)（`three` / `@types/three`） | 0.187.0 / 0.187.0 | 桌面端「向量图谱」3D WebGL 视图的按需渲染与交互 | [MIT](third-party-licenses/three-0.187.0.txt) |
| [markdown-it](https://github.com/markdown-it/markdown-it) | 15.3.0 | 记忆正文 Markdown 渲染（禁用原始 HTML、图片请求与可执行链接） | [MIT 与传递依赖许可声明](third-party-licenses/markdown-it-15.3.0-dependencies.txt) |
| [Vite](https://vite.dev/) / [TypeScript](https://www.typescriptlang.org/) | 6.4.6 / 5.8.3 | 前端构建与类型检查 | MIT / Apache-2.0 |
| [Axum](https://github.com/tokio-rs/axum) / [Tokio](https://tokio.rs/) | 0.7.9 / 1.54.1 | 本机后端 HTTP 服务、远程 MCP 聚合网关与异步运行时 | 均为 MIT |
| [Reqwest](https://github.com/seanmonstar/reqwest) / [rusqlite](https://github.com/rusqlite/rusqlite) | 0.12.28 / 0.32.1 | 本机 HTTP 客户端、SQLite 数据访问与在线备份（`bundled`、`backup` 特性） | MIT OR Apache-2.0 / MIT；SQLite 本身单独核对 |
| [ort](https://github.com/pykeio/ort) / [Tokenizers](https://github.com/huggingface/tokenizers) | 2.0.0-rc.15 / 0.20.4 | 可选 ONNX 向量编码的 Rust 绑定及分词 | MIT OR Apache-2.0 / Apache-2.0 |
| [manifolds-rs](https://github.com/bixverse/manifolds-rs) / [ann-search-rs](https://github.com/bixverse/ann-search-rs) | 0.11.0 / 0.14.0 | 桌面端「向量图谱」的 UMAP 投影与近邻图构建 | 均为 MIT |
| [faer](https://codeberg.org/sarah-quinones/faer) / [ndarray](https://github.com/rust-ndarray/ndarray) | 0.24.4 / 0.17.2 | 向量投影用到的线性代数与数组运算（含上游 `gemm`、`nano-gemm`、`pulp`、`equator`，均为 MIT） | MIT / MIT OR Apache-2.0 |
| [qrcode](https://github.com/kennytm/qrcode-rust)（kennytm） | 0.15.0 | B 站扫码登录将二维码内容编码为 SVG（仅启用 `svg` 特性） | [MIT](third-party-licenses/qrcode-0.15.0.txt)（上游为 MIT OR Apache-2.0，按 MIT 使用） |
| [tauri-plugin-dialog](https://github.com/tauri-apps/plugins-workspace) | 2.9.0 | Git 板块「选择文件夹」系统原生对话框（仅放行 `dialog:allow-open`） | [Apache-2.0 OR MIT](third-party-licenses/tauri-plugin-dialog-2.9.0.txt) |
| [tauri-plugin-single-instance](https://github.com/tauri-apps/plugins-workspace) | 2.5.5 | 桌面端单实例守护，二次启动唤回既有窗口；版权归属 `Copyright (c) 2017 - Present The Tauri Programme in the Commons Conservancy` | [Apache-2.0 OR MIT](third-party-licenses/tauri-plugin-single-instance-2.5.5.txt) |
| [tauri-plugin-fs](https://github.com/tauri-apps/plugins-workspace) | 2.8.0 | `tauri-plugin-dialog` 的传递依赖，UC 不直接暴露其文件命令 | [Apache-2.0 OR MIT](third-party-licenses/tauri-plugin-fs-2.8.0.txt) |
| [tauri-plugin](https://github.com/tauri-apps/tauri) | 2.8.0 | Tauri 插件构建期依赖 | Apache-2.0 OR MIT |
| [rfd](https://github.com/PolyMeilex/rfd)（Bartłomiej Maryńczak） | 0.18.0 | 原生文件对话框底层实现 | [MIT](third-party-licenses/rfd-0.18.0.txt) |

锁文件核对入口：[后端 Cargo.lock](rust/Cargo.lock)、[桌面壳 Cargo.lock](desktop/src-tauri/Cargo.lock)、[前端 package-lock.json](desktop/package-lock.json)、[隧道辅助进程 go.mod](tools/uc-tsnet/go.mod) / [go.sum](tools/uc-tsnet/go.sum)。

- Windows 上的 [WebView2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/distribution) 是微软独立系统运行时，不是本项目自有组件或 GPL 授权代码。当前 Tauri 配置采用系统 Evergreen Runtime 默认模式，不固定内置 WebView2 运行时包；若后续改用离线固定运行时，须另按微软分发条款核对。
- ONNX Runtime 动态库及语义向量模型需按 [可选模型指南](docs/guide/advanced/models.md) 自备。分发核对流程见 [分发清单](docs/design/distribution.md)。

## 随包内置运行时（安装包携带，非源码依赖）

| 组件 | 固定与核验方式 | 在 UC 中的用途 | 上游许可 |
| --- | --- | --- | --- |
| [Git for Windows](https://gitforwindows.org/) | [scripts/bundle/git-gh-pins.json](scripts/bundle/git-gh-pins.json) 固定版本与 SHA-256；`scripts/bundle/bundle-git-gh.ps1` 校验后解包 | Git 板块全部本地读写（提交图、提交、合并、推送），不依赖系统预装 Git | GPL-2.0；随包附 `third-party-licenses/git-for-windows-<版本>.txt`（取自官方包 `COPYING`） |
| [GitHub CLI](https://cli.github.com/)（`gh`） | 同上 | GitHub 登录、仓库检索、PR/Issue、Star、Fork 等操作 | MIT；随包附 `third-party-licenses/github-cli-<版本>.txt`（取自官方包 `LICENSE`） |
| [Tailscale `tsnet`](https://pkg.go.dev/tailscale.com/tsnet)（`tailscale.com` v1.78.1） | [tools/uc-tsnet/go.mod](tools/uc-tsnet/go.mod) / [go.sum](tools/uc-tsnet/go.sum) 锁定，编译为 `uc-tsnet.exe` | 默认关闭的独立用户态隧道进程，用于按规则将受控回环服务经 Tailscale Funnel 安全暴露（封锁核心内部端口） | [BSD-3-Clause](third-party-licenses/tailscale-v1.78.1.txt)；43 个链接 Go 模块与 Go 运行时声明见 [uc-tsnet-go-dependencies-windows-amd64.txt](third-party-licenses/uc-tsnet-go-dependencies-windows-amd64.txt) |

打包核验命令：`node scripts/bundle/check-bundle.mjs --strict`。细节见 [内置 Git 与 gh](docs/内置Git与gh.md)。

### `uc-tsnet.exe` 内嵌 Tailscale 网页传递物料说明

经逐字节核验，实际编译的 `uc-tsnet.exe` 内嵌了 `github.com/tailscale/web-client-prebuilt`（`v0.0.0-20240226180453-5db17b287bf1`）的 HTML、gzip CSS/JS 与 Inter WOFF2 字体：

- 网页 JS 保留 React、React DOM、scheduler、use-sync-external-store 及 classnames 的 MIT 版权声明，以及 Tailscale 的 BSD-3-Clause 声明。
- Inter 字体（Version 3.019; `git-0a5106e0b`）适用 [SIL OFL 1.1 正本](third-party-licenses/inter-3.019-OFL.txt)（[上游版本](https://github.com/rsms/inter/blob/0a5106e0b/LICENSE.txt)），不以 GPL 重新许可，亦不单独销售。
- 依据预构建提交 [5db17b2](https://github.com/tailscale/web-client-prebuilt/commit/5db17b287bf192ca9dbe1e4613c41be88b889413) 与上游锁定提交 [82c569a](https://github.com/tailscale/tailscale/commit/82c569a83a8cca619da6a85c8f1b9a5d81b08d92) 梳理的 52 个精确 npm 依赖闭包（MIT / ISC / 0BSD）许可与证据清单已归档于 [tailscale-web-client-prebuilt-20240226-notices.txt](third-party-licenses/tailscale-web-client-prebuilt-20240226-notices.txt)（含 `wouter 2.12.1` 与 `client-only 0.0.1` 原包未附完整声明的披露边界）。发版时须随包保留对应声明文件。

## 源码内保留的算法移植

| 来源 | 当前实现位置与范围 | 上游许可 |
| --- | --- | --- |
| [MiniSearch 7.2.0](https://github.com/lucaong/minisearch)（Luca Ongaro） | [`multi.rs`](rust/crates/console-memory/src/multi.rs) 在 Rust 中复现 BM25 参数与评分逻辑，当前后端不加载 `minisearch` npm 包 | [MIT](third-party-licenses/MiniSearch-7.2.0.txt) |
| [ts-fsrs 6.0.0](https://github.com/open-spaced-repetition/ts-fsrs)（Open Spaced Repetition） | [`heat.rs`](rust/crates/console-memory/src/heat.rs) 移植记忆热度衰减计算参数与公式，当前后端不加载 `ts-fsrs` npm 包 | [MIT](third-party-licenses/ts-fsrs-6.0.0.txt) |

## 可选外部工具与模型

- **抖音开放平台 `douyin-open-cli`**：由[抖音开放平台](https://developer.open-douyin.com/forum/synthesize/post/6b11b48ad8bbe09fad62690b)提供的外部命令行工具；UC 仅调用用户本机自行安装的可执行文件，不随源码或安装包分发。详见 [Windows 部署](docs/guide/advanced/deploy.md)。
- **可选语义检索模型**：启用 `onnx` 特性并自备本机分词器、模型文件与 `onnxruntime.dll` 后启用向量编码，否则自动使用关键词检索。配置见 [可选模型指南](docs/guide/advanced/models.md)。
- **情绪引擎**：当前情绪引擎基于结构化事实状态机实现，不内置、不读取也不分发第三方情绪词表或权重模型。

本项目不随源码或安装包提供模型权重、分词器或词表；任何上游素材须遵守各自原始许可条款。

## 设计参考与学术来源（非运行依赖）

下列项目与文献为 UC 的交互形态、架构思路或检索算法参考；除上文明确列出的移植实现外，均未复制其源码或引入其运行时：

### 界面与桌面架构参考
- **Git 提交图与差异视图**：参考 [React Flow / xyflow](https://github.com/xyflow/xyflow/tree/main/packages/react)（MIT，平移/缩放/拖动阈值）、[D3 Zoom](https://github.com/d3/d3/blob/main/docs/d3-zoom.md)（指针锚点缩放）、[GitGraph.js](https://github.com/nicoespeon/gitgraph.js)（分支泳道与合并关系）、[React Flow 自定义连线](https://reactflow.dev/learn/customization/custom-edges)、[图交互参考](https://github.com/cheneeheng/agent-skills/blob/main/plugins/ceh-web-frontend/skills/visualize-graph-cytoscape/SKILL.md) 及 [GitHub Desktop](https://github.com/desktop/desktop)（双列行号与增删标记布局）。
- **内嵌多视口浏览器**：参考 [Tauri v2 multiwebview 示例](https://github.com/tauri-apps/tauri/blob/dev/examples/multiwebview/main.rs) 与 [WebViewer2](https://github.com/SomewhatCls/WebViewer2) 的子 WebView 隔离与布局思路。
- **用量热力图与上下文圆环**：各宿主适配器均离线只读解析各自原生本地日志；年度热力图参考常见方格矩阵形态，上下文圆环参考桌面客户端用量圆环视觉形态并改为展示已用比例及断读冻结态。
- **早期桌面端历史致谢**：项目早期原型曾使用 [WPF UI](https://github.com/lepoco/wpfui)（Leszek Pomianowski 与 WPF UI Contributors），现已全面迁移为 Tauri + React，不再依赖 .NET/NuGet。

### 记忆库与宿主协作参考
- **记忆检索与可见性参考**：参考 [dsh-memento](https://github.com/PerryLink/dsh-memento)（PerryLink，Apache-2.0，检索提供者分层与可见性隔离思路）及 [dsh-memoir](https://github.com/Qinling-Melon-Farmers/dsh-memoir)（Qinling-Melon-Farmers，Apache-2.0，早期节流参数与去重思路）。
- **常驻人设形态**：参考 DSH 生态中 [dsh-soul-md](https://www.npmjs.com/package/dsh-soul-md)、[dsh-persona-cards](https://dshplugin.online/plugins/lyufeng000--dsh-persona-cards)、[dsh-persona-panel](https://dshplugin.online/plugins/mihomooo--dsh-persona-panel)「高优先级常驻人物设定」的通用概念，数据存储与注入逻辑为独立 SQLite 实现。
- **DSH 宿主上下文读取**：[`host/plugin/lib/bili-auto-handover.mjs`](host/plugin/lib/bili-auto-handover.mjs) 读取上下文占比时的字段优先级（`projectedTokens ?? pressureTokens`）参考 DSH 宿主内部会话实现。
- **B 站模块参考**：参考 [SKILL_bilibili-watch](https://github.com/VZService/SKILL_bilibili-watch)（字幕与抽帧结合思路）、Bilibili Eyes（日报标题格式）及 [AstrBot 插件市场](https://github.com/AstrBotDevs/AstrBot_Plugins_Collection)（功能范围调研，见[早期能力清单](docs/archive/AstrBot插件移植清单.md)）；WBI 签名重排表为公开可观察的网页协议常量（公开资料见 [bilibili-API-collect](https://github.com/SocialSisterYi/bilibili-API-collect)），签名与接口调用为 Rust 独立实现。
- **统一记忆召回与情景索引**（见[架构设计](docs/design/architecture/07-统一记忆召回与情景索引设计.md)）：
  - 工程对照：NVIDIA NOOA（主被动共用流水线与 `touch=False`）、OpenClaw Active Memory（触发线索与语义分离及零召回硬门槛）、Hindsight（跨层去重与真用户输入触发）、Mem0（前置去噪与超时静默退回）、ai-companion（四阶段回忆线索边界），并以 Minecraft AI / ZifaMem 作为避免过度揉分的反面对照。
  - 认知科学与模型参考：非自主自传体记忆（Berntsen）与线索过载（Watkins）、ACT-R 激活与扇出效应（Anderson et al.）、海马体索引理论（Teyler & Rudy）与 HippoRAG（NeurIPS 2024）、多源情境模型 CMR（Polyn et al.）与事件边界 EST（Zacks et al.），以及情绪一致性记忆（MCM）元分析。

### 学术与算法公式来源

| 来源 | 应用场景 | 说明 |
| --- | --- | --- |
| [Generative Agents](https://arxiv.org/abs/2304.03442)（Park et al., 2023） | 记忆热度衰减 | `recency = 0.995^小时` 指数衰减形式 |
| [IFScale](https://arxiv.org/abs/2507.11538) | 永久层排序 | 长指令存在前段偏置，按 `prio` 降序排列 |
| [Instruction Hierarchy](https://arxiv.org/abs/2404.13208) | 冲突裁决提示 | 显式声明「红线 > 做事 > 思考 > 偏好」层级 |
| Ebbinghaus 遗忘曲线 | 衰减模型备选 | `S(t) = S₀ · e^(-λt)` |
| OCC 情绪模型（Ortony, Clore, Collins, 1988） | 情绪分类体系 | 情绪组合规则与中文译名 |
| RRF（倒数排名融合） | 混合检索融合 | `score = Σ 1 / (k + rank_i)`，`k = 60` |
| MMR（最大边际相关） | 检索结果去冗余 | `λ · sim(q, d) - (1 - λ) · max sim(d, 已选)`，`λ = 0.7` |
| [BM25](https://en.wikipedia.org/wiki/Okapi_BM25) / [FSRS](https://github.com/open-spaced-repetition/ts-fsrs) | 全文检索 / 间隔调度 | 均为 Rust 独立实现（见上文移植表） |

## 免责声明

本项目自有代码按 [GPL-3.0-only](LICENSE)「原样」提供；第三方组件与素材适用各自原始许可条款。

- B 站、抖音等第三方平台接口依赖其现行网页或开放平台行为，接口变更可能导致失效；账号安全、频次合规及平台服务条款由使用者自行负责。
- 本项目与哔哩哔哩、抖音、Tailscale Inc.、Google 或任何第三方 AI 平台均无隶属或官方合作关系。
- 公网隧道（Tailscale Funnel）与远程 MCP 聚合网关默认关闭；启用后的公网暴露范围、所挂载的外部自定义 MCP 服务与命令、OAuth/Bearer 凭据保管及安全边界由使用者自行审核与负责。
- 内嵌浏览器仅提供本机隔离的 WebView2 视口与可选代理配置，不绕过或修改第三方站点认证机制。
- 情绪引擎输出仅为程序内部状态，不构成心理学或医学判断。
- 记忆库与办公室数据保存在使用者本机，请定期备份。
- 若上述任何来源方认为本项目引用或署名方式不当，请联系删除或调整。
