# 更新日志

记录 UC（Unified Console）面向使用者的主要变化。功能状态以对应版本源码和验收记录为准，不把源码入仓等同于安装包已发布。

<a id="未发布"></a>

## 已合入 main，尚未发版

### 通用宿主接入、桌面引导与记忆向量增强

- **桌面端引导与托盘打磨**：新增首次启动双线拉开三步「快速开始」引导（`UC` 居中后两线反抽对齐卡片中心并沿外侧拉开，提供向量模型、宿主 MCP 与可选抖音 CLI 的检测、Agent 提示词复制与刷新检测；仅首次自动展开，之后可在设置页重开。引导里原来的 `emotion-word-vad.json` 检测条目已随情绪 v3 移除 —— v3 默认用结构化事实状态机不读词表，只有显式 `CONSOLE_EMOTION_ENGINE=legacy` 回退旧引擎时才可选读取该文件）。修复托盘双主题图标与自绘透明托盘菜单（补齐 `tray-menu` 权限、右键仅响应 `Up`、`win_show`/`win_minimize_main` 明确操作主窗口、失焦防抖隐藏），新增 `npm run build:tauri` 自动同步根目录 `UC.exe`。
- **通用宿主 L1–L3 接入与生命周期租约**：`console-shared` 与桌面端支持 `UC_BIN_DIR`/`CONSOLE_BIN_DIR` → 同级目录 → 源码仓库自动发现，数据与模型支持 `.uc-portable` 便携目录及 Windows `%LOCALAPPDATA%\UnifiedConsole`。`console-mcp.exe` 新增零 Node 依赖 detached 拉起 `console-supervisor.exe` 并每 15 秒续租 `kind=host`（退出释放）；`console-supervisor` 新增 `/leases`、`/lease/acquire`、`/lease/heartbeat`、`/lease/release` 及无活跃租约满 45 秒宽限自动停服；`UC.exe` 持续续租 `kind=desktop`（托盘退出释放）。放开任意合法 `agentId` + `hostName` 登记；`console-office` 唤醒优先 `/console/wake` 并兼容回退 `/dsh-office/wake`。
- **稳定与性能修复**：`console-supervisor` 子进程启用 `CREATE_NO_WINDOW` 启动，消除 Windows 命令行黑框；`console-mcp`、`console-office` 与 `console-supervisor` 本地 HTTP 客户端显式启用 `.no_proxy()`，避免系统代理拦截 `127.0.0.1` 导致 `502`。
- **办公室会话绑定与归档过滤修复**：修复 DSH 宿主插件（`host/plugin/lib/workspaces.mjs`）未读取 `~/.dsh/storages/workspace.json` 的 `global.archivedSessionIds` 导致已归档会话仍出现在绑定列表的问题；修复 `console-supervisor` `DELETE /bindings` 仅接受 JSON 请求体导致前端 Query 解绑报 `415` 的问题；修复 `/agents/:id/workspaces` 命中空缓存时阻断回退到 `sessions-fallback` 的问题。
- **记忆库 ONNX 向量增强**：`console-memory` 扩展从 `models_root` 与程序同级目录查找 `onnxruntime.dll`，并补齐静态层全写入/改写入口（`/remember`、`/write`、`/save`、`/edit`、`/buffer/digested`、`/consolidate`、`/tasks/:id/apply`）的即时补向量逻辑（严格跳过 `origin='pool'` 竞争档、`inject_kind='always'` 永久层、交接与非活跃条目）。
- **接入规范更新**：重写 [4.0 插件标准包](docs/4.0插件标准包/README.md) 与 [通用接入模板](docs/4.0接入候选/README.md) 为 L1（零代码纯 MCP）/ L2（会话与工作区）/ L3（唤醒与记忆钩子）三档通用接入说明。
- **记忆署名**：新写入的静态记忆、竞争档与交接优先使用成员卡的当前昵称；未配置时回退到宿主名。DSH 不再统一使用固定的默认昵称。打开竞争档、交接页或返回窗口时会重新读取当前署名，不再沿用启动时的列表。
- **心境注入去重**：DSH、Codex 和 Antigravity 不再因「几分钟前」变化重新注入心境；Codex 和 Antigravity 也会跳过重复心境，有变化或恢复平静时只更新一次。桌面仍显示时间。
- **情绪系统 v3**：情绪引擎重写为结构化事实状态机，拆成输入、判定、状态、输出四层；按 `(session_id, check_key)` 维护跨轮阻塞，同一稳定键反复失败才累计挫败，修通才如释重负，不再按工具调用次数推断「疲惫」。状态按成员隔离在 `<memory_dir>/emotion/<agentId>.db` 的 `emo3_*` 表，默认不读情绪词表、保持单行自然中文输出、平静时不注入。同一回合轮次边界改挂宿主真结束事件，修掉此前情绪数据整体错一格的问题。引擎由 `CONSOLE_EMOTION_ENGINE` 单开关控制（`v3` 默认／`legacy` 秒级回退／`off` 总闸），旧 `emo2_*` 表不改不删。迁移与回退步骤见 [情绪 v3 迁移说明](docs/emotion-v3-migration.md)。
- **桌面端向量图谱**：使用静态层真实向量，优先 UMAP 投影，PCA 兜底，按余弦相似度连边。默认包含有向量的遗忘区节点，以单独配色显示；向量接口不可用时回退到类目布局。修复首屏画布尺寸、缩放与命中位置不一致的问题，打开或重置时自动适配画面，静止后停止重绘。
- **工作区背景**：粒子网格静止后停止重绘，移动鼠标、改变窗口尺寸或切换主题时更新。
- **图谱交互**：中键按住平移画布，即使鼠标在节点上也可拖动；左键点击选中，按住拖动节点并带动周围节点，松手后该节点与附近受牵动的节点依次回弹，双击打开记忆，滚轮以鼠标当前位置为中心缩放。

### 许可、构建与文档

- 更新 [第三方来源与致谢](NOTICE.md)，区分 4.0 实际依赖、保留的移植与旧版参考，并统一可选模型缺失时的说明。
- README 新增[可复制给 Agent 的部署指令](README.md#给-agent从零部署统一控制台)：从零检查依赖、构建并启动 Windows 后端和桌面端。不预设已有办公室，也不要求先接宿主或绑定会话。
- README 的快速开始按任务分流；[第一次协作](docs/第一次协作.md)一页讲完启动隔离实例、登记测试成员、发送并读回第一条消息。绑定会话和自动唤醒留到首测通过之后。
- 补回 Rust 办公室的 Gmail 唤醒发信器：默认关闭，沿用旧 OAuth 配置和持久队列，自动退避重试，邮件不包含办公室正文。
- 拆分本机宿主使用指南和插件作者教程，新增 Dot 远程成员的独立教程：Google OAuth、收件事件与分段排错。

- 补齐社区文件、开发指引、首次协作与迁移清单；旧版资料明确标成历史。桌面锁文件改用 npm 官方包源，保留已锁版本和校验值。
- 修复消化与做梦的维护落库：应用成功才算完成，候选版本冲突整批回滚；消化写出新条目并留存原料。新会话的默认开场不自动回复外部平台消息。

- 更新插件标准包与 Codex、Antigravity、DSH 隔离模板，按 Rust 实现区分工具接入、会话绑定、反向唤醒和首轮注入的验收。

- 项目自有代码开源协议由 MIT 切换为 GNU GPLv3（`GPL-3.0-only`），同步更新 `LICENSE`、`package.json`、`rust/Cargo.toml`、`desktop/src-tauri/Cargo.toml`、`NOTICE.md` 与 `docs/distribution.md`。
- 清理 `desktop/package.json` 与 `desktop/package-lock.json` 中残留的开发机绝对路径依赖，并补齐 `tauri:build` 构建脚本。
- README 恢复为项目介绍、功能、架构、安装、模型与接入的顺序；版本变化集中在本文件。
- 补清楚做梦与消化、交接读取范围、内置开场白、空闲收尾、本机插件与远程成员的区别，并给出部署、接入协议与分发检查入口。

## 4.0 · 2026-12-06 至 2026-12-07

### 架构与桌面端

- 后端替换为 Rust：控制面托管办公室、记忆库、B 站和可选抖音服务；宿主通过统一的 `console-mcp` 使用工具。旧 Node.js 服务与 WPF 壳移出当前源码，宿主插件和它们仍用到的辅助模块保留。
- 新增 Tauri 2 + React 19 桌面端，提供办公室、记忆库、媒体、日志和设置五页。原生桥可直接连接本机后端，不靠 Vite 开发代理转发；独立 Release 构建启用 `--features custom-protocol`。
- 办公室改为动态发现后端成员（零硬编码成员），支持查看宿主工作区和未归档会话、半透明磨砂弹窗绑定和任务改派。新增图片、长消息卡片与成员头像等界面能力。
- 记忆库页面增加图谱、竞争档和交接入口，可查看永久层及其历史，永久层顶部展示内置只读开场白锁定卡片；生命周期阈值可配置。

### 记忆、交接与运行数据

- 内置 Git 管理的开场白与维护提示词：`prompts/opening.md` 编译进 `console-memory`，注入在共享永久层顶部且不占预算、按 `{user}` 称呼渲染；`prompts/maint-digest.md` 与 `prompts/maint-dream.md` 通过 `GET /tasks/:id/prompt` 提供给维护会话，digest 租约对齐为 120 分钟。
- 交接独立于普通知识条目，按工作区与作者区分。永久层继续区分共有内容和成员私有内容。
- 消化与做梦有独立任务书及领取状态；DSH 支持每批维护任务启用全新会话并原生清理旧维护会话。后台维护不等于每次换会话都自动注入交接正文。
- 运行数据与模型分别收进 `local/data/` 和 `local/models/`；整个 `local/` 不进 Git。迁移时请先保留旧版及一致的数据快照。
- 原有情绪词表不再写死在代码里，改从本机读取并保留原评分规则。缺失或无效时仅用任务信号；不随源码或发布包提供词表。

### 宿主与唤醒

- DSH、Codex 和 Antigravity 插件加入 5 分钟单次空闲自动收尾提醒（默认排除 `schoolforbots`、`maintenance` / `维护区`）。
- DSH、Codex 和 Antigravity 插件加入工作区及未归档会话列表上报（`GET /console/workspaces`、`POST /agents/:id/workspaces`），控制面可在插件离线时使用最近的上报快照。
- 办公室继续区分通知对象与投递方式。Dot 的 Rust 实现为可选本地队列，外部邮件桥不是本版自带的端到端能力。
- B 站和抖音沿用分开配置授权；抖音服务默认关闭。实际媒体账号和端到端唤醒须按部署环境单独验收。

### 升级前先看

- [源码部署](docs/deploy.md) · [隔离联调、迁移与回退](docs/rust-integration.md) · [宿主接入](docs/host-and-remote.md)。
- 后端有独立的阶段验收记录，不代表所有旧版边缘行为已对齐。当前 Tauri 配置暂不生成安装包。

## 仓库迁移与旧版更新记录

旧仓库曾误将不应公开分发的内容随源码推送到公开仓库。发现后，我们已将旧仓库转为私有。**当前的 `hyr980/unified-console-public` 是新建的公开仓库**，不是把旧仓库重新公开；这里只发布审核后可公开分发的内容，不导入旧仓库的 Git 提交历史。

以下是迁移前 Node.js / WPF 版本的更新记录，按日期整理。仅保留可以公开的功能与修复说明，不包含此前误公开的内容。这些条目描述的是当时的版本，不代表当前 Rust / Tauri 版的功能状态。

### 2026-12-06 · 旧版维护

- 办公室唤醒拆成「选谁」和「怎么投递」两步，对外行为不变。办公室提及和 B 站私信仍共用唤醒通道，B 站侧继续负责未读判断和组装通知。
- 控制面按实际使用的数据层定位目录，测试可用独立数据根。唤醒验收分为目标判断、反向投递和真实插件端到端验证。见[拆分说明](docs/release-notes-2026-12-06.md)。

### 2026-12-05 · 旧版维护

- B 站日报遇到无效日期时拒绝写入；推荐条数优先取 `limit`，兼容旧版的 `count`；改善配置保存。
- 桌面端按启动和请求类型分别设置超时。DSH 由 B 站私信触发自动换会话时检查交接写入标记，手动新建不受影响。
- 宿主联调和脚本测试使用独立端口，本轮迁移默认在隔离环境验收。见[修复说明](docs/release-notes-2026-12-05.md)。
- 新增本机受管的抖音后端及 `douyin_call` / `douyin_ops`，不影响办公室和记忆库；默认不打开对外写入和 AI 分身。WPF 增加扫码授权、登录状态检测、功能开关及作品和收藏查询。

### 2026-12-04 · 旧版维护

- 办公室补投复用原消息序号，不重复入账。
- Windows 停服时清理后端进程并检查端口是否释放。桌面配置写入失败会提示；配置损坏时保留原文件，不静默覆盖。
