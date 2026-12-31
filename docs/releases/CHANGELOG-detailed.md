# 更新日志

记录 UC（Unified Console）面向使用者的主要变化。功能状态以对应版本源码和验收记录为准，不把源码入仓等同于安装包已发布。

## 0.6.3 · 2027-01-01

- 控制面、Rust 宿主和远程 MCP：校验请求来源、启动失败处理和后台停止边界；限制终端子进程与输出；保护配置读写与凭据。正常本机宿主仍可使用既有权限。
- 办公室：中断恢复、精确回执与幂等去重；短期单次票据通过请求头建立 SSE，重连重新取票据，旧查询方式兼容且脱敏。邮件配置正确保存并隐藏密钥；支持用户已有的邮件唤醒配置，实验性直连仍不作为稳定方案。
- 记忆库：移除废弃云同步，快照恢复校验、失败回滚及明确错误；保留现行备份与专用维护入口。
- Git 与媒体：内部鉴权，写操作互斥、字面路径、账号和实例一致性检查；保留正常工具能力。
- 桌面端：使用官方 Tauri API、收紧生产来源、主窗口与托盘权限分离；大型办公室、Git、记忆页面及客户端按职责拆分，保留现有交互。补齐第三方许可证。
- 详细说明：[0.6.3](release-notes-0.6.3.md)。

## 0.6.2 · 2026-12-31

- Git：仓库概览优化滚动、缩放和卡片布局，锁定后将节点操作合并到顶部。提交面板和本地仓库卡片提供原地推送预览，确认时后端复核预览状态；未提交改动不随推送。
- GitHub：重新安排仓库详情、远端提交与分支信息，窄窗口收起右侧仓库信息。
- 办公室：@ 成员选择显示头像并保留文字回退，调整消息发送者信息、气泡布局及输入提示；统一鼠标和键盘焦点提示。
- 详细说明：[0.6.2](release-notes-0.6.2.md)。

## 0.6.1 · 2026-12-31

- Codex / Antigravity：纯 Rust v2 宿主入口及原生 Hook、共享回调监听接管、会话与用量采集；Antigravity 并发筛选可达 Hub，避免串行探测超时。保留账号及本机配置边界，旧 Node/v1 归档不随包；安装器缺少 Rust v2 时明确终止。
- Office：Dot 实验性直连认领和单次派送；仅已确认离线或 HTTP 422 且无回执时沿用独立邮件队列，其余不明结果不重复投递。直连后到与 Gmail 先到独立记录，自动直连先到验收仍待完成；保留既有邮箱设置和轮询兜底。
- 前端：远程成员分类识别 codex-dot，办公室卡显示直连状态，邮件设置仍在设置页，移除重复快捷入口；文档与隔离安装模板同步。

- Gemini：修复连续或并行确认卡识别；按明确许可文字匹配已识别的双按钮及多按钮确认卡，不点击永久授权，未知或歧义保持手动处理。
- 修复办公室工具及远程 schema 的必填参数和错误码漂移，整理接入与验收文档。
- 详细说明：[0.6.1](release-notes-0.6.1.md)。

## 0.6.0 · 2026-12-30

- Git：仓库导航、总览/提交图 LOD 过渡、按最近提交排序、当前分支聚焦、节点快捷操作、标签和分支标记避免重叠、停靠详情与 Shift 双选恢复；按仓库增量刷新，保留视口并隔离远端账号数据。
- Git：按真实 upstream 计算分叉、fetch/pull 保留标签同步；部分提交隔离索引并使用已选暂存内容，识别 rename/copy、验证预览快照、拦截冲突及进行中的合并等操作。
- 媒体：分镜图、合成分段观看、播放器原生片段捕获与超时修正；作品作者身份和作品 ID 严格校验、抖音评论 ID 提取、Gemini 桥接待投递不丢任务。
- 办公室：本地会话原子绑定错误透传，确认未登记时允许一次登记后重试，不丢失原 CAS 条件。
- 详细说明：[0.6.0](release-notes-0.6.0.md)。

## 0.5.0 · 2026-12-30

- Office v2、Codex 官方 queue 唤醒、Git Worktree 与 gh、开屏加载、远程 MCP 目录，详见 [0.5.0](release-notes-0.5.0.md)。

## 0.4.0 · 2026-12-28

- Gemini 桥接、双平台媒体值守与原生视频理解，详见 [0.4.0](release-notes-0.4.0.md)。

## 0.3.5 · 2026-12-26

- 浏览器下载回调统一记录下载开始/结束、文件名清洗（保留设备名和多后缀检查）、同名避让、目录规范化校验；内存记录最多 50 项，未知或可执行类型仅资源管理器定位。新增下载生命周期与后缀回归。
- Antigravity 本地唤醒和新会话：进程探查区分 EPERM，优先父进程/同用户/mtime，回环 TCP 实际连通探测，避免 PID 数值排序；保留真实队列回执及收件会话不匹配停止规则。增加 5 组隔离 hub 选择回归。
- 内嵌浏览器下载浮层：Windows 原生 WebView2 子窗口圆角区域按实际菜单坐标与 DPI 扣除局部圆角区域，关闭即恢复；保持原网页尺寸和活跃渲染，其他弹层的既有防遮挡逻辑不变。新增坐标/DPI/无效矩形回归，已在本机网页打开、关闭浮层验收。
- 独立维护 MCP 的 maint_claim 新增 historicalEpisodicTxIds，明确同会话、成员和工作区的已完成提炼原话，最多 60 条、24000 字符；专项仅写私有情景，检查源指纹、既有来源与租约，保持原检查点。旧执行入口不开放历史专项。
- 原话提炼作业单每批明确评估事件、情景和草稿；普通情景写入验证来源成员。新增专项单元与 HTTP 权限回归。详见 [后台维护任务](../后台维护任务.md)。

<a id="0.3.4"></a>

## 0.3.4 · 2026-12-26

- 远程网关：孤立 OAuth access token 拒绝；授权决策和 authorization_code 换 token 时复查启用状态、客户端资格及维护范围；批处理最大 64。自定义 Stdio 过滤 UC 敏感凭据、拒绝覆盖 loader 环境变量、4 MiB 行/消息体上限及有界头部；Windows Job Object 绑定失败终止子进程；HTTP 不跟随重定向。
- 隧道与控制面：探测 30 秒上限、动态内部端口与保留前缀校验、OAuth 客户端配置生命周期串行锁、原子路由持久化、端口及路径校验、UTF-8 安全日志截断；未配置内部或 UI 凭据时拒绝用量写入。
- 记忆库：DB 管理与条目历史的阻塞 SQLite 操作迁入 spawn_blocking，失败传播；流式 SHA-256、恢复前快照 ID、参数化清理估算及失败文件报告，恢复时保留 tier。
- 兼容性：禁用普通 MCP 时同时关闭自定义模块、探测输入最多 256 KiB；修复浏览器导航失败的加载状态、前端 URL/端口校验、短审批码遮罩和计时器清理。安装暂存重新编译隧道并核验源指纹及哈希。
- 详见 [0.3.4 更新说明](release-notes-0.3.4.md)。

<a id="0.3.2"></a>

## 0.3.2 · 2026-12-26

详见 [0.3.2 更新说明](release-notes-0.3.2.md)。

- 模块化远程 MCP 聚合网关：将 `19399` 网关升级为模块与外部 MCP 聚合中心（不影响本机宿主 stdio `console-mcp`），支持 UC 内置模块逐工具勾选、Git/B 站/抖音只读模式、外部 Stdio/回环 HTTP 模块挂载与 JSON 导入/探测、每模块 `常驻/折叠` 懒加载（`hub_tools`）、按成员卡绑定身份、按令牌/客户端分配模块白名单及热重载封装；「公网隧道」页面主次翻转为左网关主区、右路由副栏。
- 网页版 Gemini 真实 OAuth 2.1 联调修复：修复 Chromium `form-action` 拦截多跳 OAuth 回调链的问题，审批码输错保留 `nonce` 可重试，`/oauth/token` 兼容 Basic Auth 与表单 `client_id`，补齐 `CATALOG_MEMORY_BRIEFS` 工具 schema 并加全覆盖单测。
- 数据库管理与记忆版本回滚：新增 `item_history` 表、`db_admin` 体检/在线快照/在线还原/试算清理及记忆阅读弹窗「版本历史」一键回滚，全部 `/db/*` 与 `/items/:id/history*` 路由受内部口令门禁保护。
- 文档与第三方致谢：整合统一使用手册 `docs/guide/README.md`，合并整理本机 Dot 与网页版 Gemini 记忆维护教程，按锁文件与源码重写清理 `NOTICE.md`。

<a id="0.3.1"></a>

## 0.3.1 · 2026-12-26

详见 [0.3.1 更新说明](release-notes-0.3.1.md)。

- 远程 MCP 与 OAuth 2.1 全链路安全加固：本机审批码、维护白名单 fail-closed、子工具白名单、刷新客户端绑定与重放吊销、跨进程 `tokens.json` OS 文件锁与 Windows DACL、严格代理来源绑定（仅向受管标准网关精确回环目标注入证明头，控制端确认失败时拒绝替换或强制隔离隧道）。
- 隧道与桌面生命周期加固：`uc-tsnet` 同 `state-dir` OS 排他锁、原子热重载与串行化、控制令牌环境变量化与空令牌 fail-closed；Windows Job Object 返回值强校验与失败回滚、统一异步退出清理、异步脱敏有界 `stderr` 消费；移除 `script-src 'unsafe-inline'`、Windows 原生 `ICoreWebView2` 前进/后退与原生 `SourceChanged`/`HistoryChanged` 地址栏实时同步（真实区分 `http`/`about`/`non_http`/`unknown` 源状态、不留存旧 HTTP 来源、外部打开仅用已提交 HTTP(S) 网址）、浏览器历史全链路串行锁与防复活代际。
- 静态记忆、宿主与用量收口：解除静态维护硬编码维护者、补齐 `/pending` 过滤与重分类任务锁（保持零改表结构）；Antigravity/Codex 子代理过滤补 `SQLITE_BUSY` 未知态安全不注入与 DSH 完整钩子覆盖；用量与上下文接口补写鉴权、并发锁、7 天严格剪裁、512 上限与真日历日期校验。
- 许可与构建门槛：补齐 `tauri-plugin-single-instance 2.5.5` 随包许可与 `NOTICE.md`，修正 `0.3.0` 发布说明断链，打包脚本强制源码新鲜编译与源码指纹校验。

<a id="0.3.0"></a>

## 0.3.0 · 2026-12-25

详见 [0.3.0 更新说明](release-notes-0.3.0.md)。

- 内嵌浏览器、公网隧道、标准远程 MCP 与维护权限隔离；默认不开放公网，支持按规则授权与单独启停。
- 宿主用量上报、日期热力图和上下文仪表；依真实宿主证据判定本地与远程成员。
- 后端服务状态与单独停止、维护任务停止保护；补齐远程接入和第三方许可说明。

<a id="0.2.1"></a>

## 0.2.1 · 2026-12-25

详见 [0.2.1 更新说明](release-notes-0.2.1.md)。

- **私有情景草稿（`04ae82a`）**：新增 `episodic_draft` MCP 工具与 `POST /episodic/draft`，成员可随缘记录第一视角私有情景草稿（`private_only` / `draft`），不生成向量、不参与正式召回；Extract 维护领取时作为线索一并带出，由指定维护者核对原话后转正或归档。
- **可配置向量模型与 DirectML GPU 加速（`8b6420f`）**：解除 `bge-small-zh-v1.5` 目录名硬编码，支持可配置嵌入模型目录与文件名、`ort` DirectML GPU 执行后端（加载失败自动回退 CPU），并新增跨模型原子索引迁移工具（按长度排序防 DirectML shape 抖动、范数校验与断点续传）。
- **静态记忆安全维护与类目管理（`7fce221`）**：新增指定维护者专用静态管理接口（正式类目登记、批量重分类每批最多 100 条、同范围原子合并目标 + 最多 20 条来源）；默认预览、`dryRun:false` 显式提交，带版本锁与事务回滚；单纯重分类不重算向量，合并仅在目标指纹变化时锁外补算；严格模式停用旧 `/consolidate`（返回 410）。
- **被动召回与宿主触发优化（`5f4bb64`、`4c52013`、`301db4a`）**：新增进展类查询的近期活动竞争档通道；修正宿主侧 `agent/pre-step` 被动召回触发点；子 Agent 会话自动跳过 UC 开场与提示词注入，避免污染独立子任务。
- **安全加固与文档重构（`565b57f`、`2960f8e`）**：应用内更新器新增纯 std 流式 SHA-256 校验、扩展名白名单与收紧 `localStorage` 覆写；加固 `embedding_migration` 路径逃逸防护、`busy_timeout`、`recall_config` 阈值范围夹紧与 `episodic_draft` 乐观锁 `409 Conflict`；全面精简 `README.md` 与 `docs/guide/` 用户指南，归档历史发布记录与设计文档。

<a id="0.2.0"></a>

## 0.2.0 · 2026-12-24

详见 [0.2.0 更新说明](release-notes-0.2.0.md)。

- **统一记忆召回核心（Phase 1–4）**：
  - `console-memory` 的 `mem.db` 新增 `event_anchors`、`event_links`、`episodic_items`、`episodic_vectors` 4 张表；`RecallConfig` 接入 4 处动态成员/称呼泛词源（零个人硬编码）；`maint_apply`（Extract）支持可选 `events`、`episodics` 与 `write` 项的 `eventId`；既有 `scheduler.rs` 巡检附带冷门事件锚点休眠（`dormant`）与孤儿 `event_links` 清理。
  - 新增 `POST /recall/unified`（`touch=false`、双桶配额、硬阈值、冷却与幂等确认）、`POST /recall/unified/confirm`、只读 `GET /recall/unified/status`、`GET /events` 与 `GET /episodic`；静态层被动召回仅注入标题与 ID（`需全文请调 memory_get(id=...)`）并强制语义门槛 `>= 0.65`，避免长文误塞。
  - `/recall`、`/scoped-recall`、`/find` 底层统一接入 `unified_recall` 核心；`console-mcp` 的 `memory_search` / `memory_get` 新增可选 `domain: "episodic"`、`owner`、`includeOthers`；受信任本机桌面端可通过内部令牌查看全部成员的共享与私密情景。
- **三端被动召回钩子与统一宿主开关**：
  - Codex、DSH、Antigravity 接入 append-only 被动召回钩子（默认关闭，不改写系统提示词开头前缀），升级时保留用户已开启的 `unifiedRecallEnabled`。
  - 新增 `recall-host-settings.json` 统一配置与 HTTP 路由，支持从桌面端直接切换各宿主被动召回开关并显示「跟随宿主」回退状态。
- **会话 ID 透传与热度记录（自 `0.1.7` 补录）**：
  - `9471ba7`：三端注入文本带上当前会话 ID，提示记忆工具填写 `session` 参数。
  - `f262bc0`：检索与读取时将 `session` 写入 `heat.last_seen_session`。
- **桌面端体验与应用内更新**：
  - **办公室输入框优化**：去掉焦点矩形蓝框（仅保留闪烁光标）、随输入行数自适应高度（`24px`–`220px`）、IME 组合态保护、发送后即刻乐观上屏并清空输入框且平滑沉底，补齐入场/发送微动效。
  - **记忆库页与维护面板修复**：新增第 4 个 `情景` 标签页（支持按成员过滤、全部/共享/私密筛选与成员抽屉「看情景」快捷跳转）；修复被动召回开关初始化为 `null` 时卡死不可点的问题；修复 `#uc-maint-panel` 底部溢出、任务列表独立滚动、`extract` 显示为「原话提炼」及统一召回状态摘要。
  - **应用内更新检查与安装**：启动后静默检查 GitHub Releases，有新版本时在侧栏「设置」旁显示黄色「更新」胶囊与更新弹窗，支持一键下载安装包、优雅停服释放文件锁后自动拉起安装器（不触碰 `local/data/`）。

<a id="0.1.7"></a>

## 0.1.7 · 2026-12-23

详见 [0.1.7 更新说明](release-notes-0.1.7.md)。

- 新增 **Dot 统一后台记忆维护接入**：本版将此前由各宿主执行的自动原话提炼、竞争档消化和静态层做梦统一集成到 Dot 的定时巡检流程。三宿主在授权后独立采集原话；旧自动收尾与维护通知退役，保留办公室、情绪、工作区快照、普通读写及换会话交接。通用部署可指定维护者。
- 新维护流程保留任务租约、版本冲突检查、来源审计及去重，不直接物理删除原话或记忆。严格维护模式使用专用维护者凭据，不允许普通宿主代领；候选摘要按工作区与可见性隔离。
- Codex 安装器迁移旧钩子登记，DSH 旧维护轮询配置兼容迁移为独立工作区快照，Antigravity 生命周期钩子保留真实业务职责。
- 新增独立原话层（`transcript.db`）和三宿主增量采集：首次建基线不回填历史，过滤非正式消息，去重、保存游标及会话状态。
- 新增 `transcript_search`、`transcript_context`：按范围检索原话、精确定位上下文；提炼写入竞争档并关联 `sourceRefs` 原话出处、校验角色与版本，重复补挂来源、纠正留痕。
- 原话提炼门控新增 12 条 / 3 个会话 / 6 小时机制；原有热度衰减、竞争档消化和静态层做梦门槛保留。Dot 统一巡检，无到期任务则不执行，任务状态和失败回执可查。
- 同步更新安装说明、宿主接入契约与系统拓扑，补充原话采集授权、统一维护方式及迁移边界。

- 办公室与记忆库 MCP 新增高频快捷动作：`office_call` 支持 `send` / `reply` / `read`，`memory_call` 支持 `resume` / `remember` / `recall`，减少日常读写与续接交接的调用轮次。
- 记忆库 `scoped-recall` 改为两段式查询：先按活跃状态、工作区规范键（兼容中文路径、斜杠与大小写）及可见性/本人身份初筛，再按命中 ID 分片取正文，杜绝全库正文扫描；数据库查询与行解码异常显式返回错误，不再吞为空结果。
- `memory_call(tool="resume", args={includeBody: true})` 增加严格的 `id` 与 `version` 存在性及类型校验，防止旧摘要与新正文错拼；补齐办公室与记忆库快捷工具隔离集成测试。
- 2026-12-21 / 12-22 代码审查修复：
  - `console-office` / `console-mcp` / `console-memory` / `console-shared`：`office_call` 统一顶层可选 `to`/`text`；`console_catalog` 统一工具目录判定口径；`bridge.rs` 与 `data.rs` 改 `BufReader` 逐行流式查找并修复 `find_message` 快速跳过条件（`is_some() &&`）；提取共用 `console_shared::env::canonical_workspace_key` 消除 `server.rs` 与 `http_api.rs` 重复实现（折叠 `.`/`..`/连续斜杠，Windows/UNC 小写化，根盘符保留 `d:/`）；`tests/office_shortcuts.rs` 加 `env_lock()` 串行保护。

<a id="0.1.6"></a>

## 0.1.6 · 2026-12-19

详见 [0.1.6 更新说明](release-notes-0.1.6.md)。

- 修复办公室在成员列表加载后未更新默认任务接收人的问题。没有可选接收人时，任务派发按钮会禁用并提示原因。

<a id="0.1.5"></a>

## 0.1.5 · 2026-12-19

- Windows 默认安装包包含控制面、MCP、办公室、记忆库、Git 和 B 站六个后端。抖音保留源码，默认包不含抖音后端。详见 [0.1.5 更新说明](release-notes-0.1.5.md)。
- 办公室管理操作增加权限校验，附件交付失败时保留任务供重试。修复并发登记与绑定覆盖、过期日志游标和已归档会话误唤醒问题。
- 交接按本人和工作区完整路径查询。加强记忆读写隔离，删除遇到事务提交失败时尝试回滚并恢复附件，分别报告恢复结果。情绪引擎保留 v3 和关闭模式。
- Git 页面修复重复添加、仓库查询结果乱序及发布附件误恢复。桌面端收紧文件读取和命令调用范围。

- 修复 Codex 桌面代理仍在运行却因登记丢失导致办公室唤醒返回 `no-proxy` 的问题。代理每 2 秒检查一次，恢复缺失登记时保留其他实例已有的登记。详见 [Codex 宿主说明](../../host/codex/README.md)。

<a id="0.1.4"></a>

## 0.1.4 · 2026-12-18

本版新增 Codex 原生同轮插话代理，并改进宿主插件接入和稳定性。

### 三宿主接入与 Codex 原生插话

- Codex 透明 stdio 转发器 `app-server-proxy.mjs` + Windows 启动器 + 桌面代理一键安装/卸载；忙时同轮 `turn/steer`、空闲走队列、状态不明如实拒绝。
- 办公室唤醒统一走宿主插件判定，不再直写 Codex 队列；三入口均上报忙态字段。
- DSH 宿主插件拆为注入段 / 情绪 / 收尾提醒 / 工具四个子模块（行为不变）；历史文档归档到 `docs/archive/`。

### 修复与稳定性

- 2026-12-18 加餐审查 #1551：DSH 插件宿主身份凭据推导顺序修正；Codex 代理状态表有界、原子写失败清理临时文件；Codex 代理自检临时目录清理与超时诊断；三处配置落盘统一为唯一临时名 + 失败清理。

<a id="unreleased-2026-12-18"></a>

## 开发中（main）· 2026-12-18

### 2026-12-18 历史文档归档 + 宿主插件纯结构拆分（gemini 工作区改动，fish 验证后提交）

来源：gemini 按老大安排完成的两件清理/重构，fish 复核、修正并跑回归后提交。

- **`docs/` 历史文档归档（实际归档 19 份；5 份仍有引用留在原位）**：gemini 原工单称「24 份无引用、零断链」，复核发现其中 5 份仍被活跃文档或代码引用，不能动：
  - `docs/design/Git板块设计说明.md`（`console-git/src/git.rs`、`lib.rs`、`console-mcp/src/tools.rs` 三处 Rust 注释引用）
  - `docs/archive/emotion-v3-migration.md`（`CHANGELOG.md:350` 的 Markdown 链接）
  - `docs/design/rust-local-layout.md`（**`console-shared/src/env.rs::walk_up_for_root` 用它当仓库根存在性判据** `cur.join("docs").join("rust-local-layout.md").exists()`，移走会让源码 checkout 的 `try_find_repo_root` 退回 `package.json + rust/Cargo.toml` 那半句；另有 `rust/README.md` 与多份注释引用）
  - `docs/archive/rust-review/验收说明.md`（`docs/guide/advanced/rust-integration.md:15` 的链接）
  - `docs/archive/便携验收包.md`（`docs/内置Git与gh.md:100` 的链接）
  - 处理：这 5 份已 `git checkout HEAD --` 恢复原位（内容与 HEAD 逐字节一致）；其余 19 份用 `git mv` 进 `docs/archive/`（其中 3 份 Rust 复审文档进了 `docs/archive/rust-review/`，`验收说明.md` 留在原 `docs/rust-review/`）。
  - 归档后又发现一个工单没提的问题：文档变深一层后，归档文件里原有的相对链接（`deploy.md`、`rust-integration.md`、`../NOTICE.md`、`../shared/ensure.mjs` 等）指向了错误位置。已逐个改写为 `../xxx` / `../../xxx`（`一屏看全与日志流.md`、`前端联调交接.md`、`情绪按-agent-隔离.md`、`接口示例-第一批.md`、`本轮后端改动.md`、`架构与验收说明.md`、`永久层版本与预算.md` 共 7 份），并补进 `docs/archive/README.md` 的「归档时改过链接的文档」「没有归档的 5 份」两节。
  - 复核结果：全仓 Markdown 相对链接检查，除了 `rust/crates/console-memory/src/resident.rs` 里那条不是 Markdown 的 `\d{1,2}` 误报外，0 断链；归档目录内 0 断链无误报；`docs/archive/` 下 19 份历史文档 + 1 份 README，外部引用扫描对剩余归档文件名零命中。
- **`host/plugin/lib/index.js` 纯结构拆分（零行为变更）**：gemini 将原文件 3,302 行降到 2,313 行（`-1042/+53`），拆为 4 个工厂模块并保持 `index.js` 导出的公开形状不变：
  - `inject-section.mjs`（`createInjectSection`，230 行）：永久层记忆注入段、冻结/落盘快照、单飞去重、`system-prompt/assemble` 兜底；
  - `emotion-mood.mjs`（`createEmotionMood`，354 行）：情绪注入段 `console-mood` + 情绪轮次上报；
  - `reminder-runtime.mjs`（`createReminderRuntime`，387 行）：自动收尾提醒运行时 + 5 分钟空闲自动收尾扫描（已于 0.1.7 移除）；
  - `tools.mjs`（`createToolsRegistrar`，150 行）：宿主侧注册的 `console_status` / `console_ensure` / `console_bind_current`。
  - `handleWake`、`switchSession`/`doSwitchSession`、`maintDiag`、`withDeadline` 留在 `index.js`；`tools/test-wake-purpose.mjs` 未改直接通过。
  - 验证：5 个文件 `node --check` 全过；`node host/plugin/lib/mood-store.test.mjs` 10/10、`node tools/test-host-identity-proof.mjs` 15/15、`node tools/test-wake-purpose.mjs` 78/78；`import('./host/plugin/lib/index.js')` 实测导出仍是 `apply,createMoodStore,inject,name,renderMoodText,resolveHostIdentity,sessionIdOf` 七个；`index.js` 里对旧导入名（`REMINDER_DEFAULTS`/`settleRound`/`renderMoodInjection`/`OPENING_FALLBACK` 等）的残留引用为零。
  - **未验证**：没有重启 DSH 宿主（新插件文件要宿主重载/重启后才被真正加载）；拆分只做了语法与上述三套测试 + 导出形状检查，未在真实宿主里跑完整对话轮。

### 2026-12-18 加餐代码审查 #1551 修复（UC-P-H1 / UC-M1 / UC-M2 / UC-P-M1 / UC-P-L1；UC-L1~L3 评估）

来源：gemini（猫猫）12-18 第二轮本地代码审查（审查基线 `main 714d355`，办公室 #1551）。逐项复核后全部成立并已修：

- **UC-P-H1 默认配置下宿主身份凭据恒失效（已修）**：`host/plugin/lib/index.js` 原实现先按 `derivedId === normalizeAgentId(cfg.agentId)` 算 `cfg.hostName`（此时默认 `agentId: ''`），之后才补 `cfg.agentId = derivedId` ⇒ 默认启动时比对恒假，宿主凭据永远为空。抽出纯函数 `resolveHostIdentity(requestedAgentId, hostName)`：先补 `agentId`（留空用推导值）再比对，口径不变（显式 `agentId` 与宿主不一致时照用但不报假宿主名；推导不出宿主名时不猜默认值）；`snapshot()` 增加 `hostName`、`hasHostProof` 两格可查。新增 `tools/test-host-identity-proof.mjs` **15/15**：纯函数口径 8 条 + `apply()` 实跑（改 `process.execPath` 模拟宿主 exe、假 ctx、本地假控制面）验证 `/agents`、`/sessions` 都带非空 `hostName`、`/console/status` 报 `hasHostProof:true`。
- **UC-M1 Codex 代理状态表无界 + 临时文件残留（已修）**：`host/codex/app-server-proxy.mjs`
  - `serverRequestIds` 增加容量上限（默认 512，FIFO 淘汰；测试可经 `opts.maxServerRequestIds` 注入），客户端回响应（`clientPending` 同路径的非 method 消息）即 `delete` 回收；
  - `clientPending` 每条带 `at` 时间戳，新增 `sweepClientPending(now)` 并有 `pendingSweepTimer` 定时清理（间隔取 `max(1000, min(60000, ttl/2))`，`unref`）；TTL 默认 10 分钟（`opts.clientPendingTtlMs` 可注入）；子进程 `spawn` / `exit` 与转发器 `close()` 时整表清空并清定时器；
  - `writeJsonAtomic` 临时名加进程内自增序号，写入/改名失败时 `unlinkSync(tmp)` 尽力清残留再把原错误抛出（改为具名导出便于测试）。
  - 新增 `tools/test-proxy-state-bounds.mjs`（与 UC-M2 共用）**22/22**：上限 FIFO、响应回收、TTL 定时器实清、关闭清空、`writeJsonAtomic` 正反路径。
- **UC-M2 插件投递状态表容量限制**
  - `deliveredModes` 有界：新增导出纯函数 `rememberDeliveredModeBounded(map, key, mode, max)`，默认上限 2048（`cfg.deliveredModesMax` 可注入），超限 FIFO 淘汰最旧；重复 key 先删再插不占新名额；
- **UC-P-M1 `desktop-proxy.ps1` 自检临时目录泄漏 + 超时吞退出码（已修）**：`host/codex/desktop-proxy.ps1`
  - `$check` 目录路径提前到自检前定义；`$file` 与 `$check` 的清理都搬进 `try/finally`：`finally` 里先确保 launcher 进程退出（未退则关 stdin 等 3s 再 `Kill`），再按原校验（父目录是 `$base` 且叶子名匹配 `^check-[a-f0-9-]{36}$`）`Remove-Item -Recurse -Force` 整个临时 `CODEX_HOME`（成功或任何失败路径都会清；兜底再包一层 try/catch 写 warning）；
  - 轮询 10 秒仍无状态文件时先 `Test-Path -LiteralPath $file` 检查，缺失则 `$proc.Refresh()` 并抛出含 launcher 状态的诊断：已退出带 **exit code**（`launcher exited, exit code N`），仍运行带 pid（`launcher pid N still running`），不再抛裸 FileNotFound；
  - 成功路径原来在 `try` 体里打印 PASS 后退出与收尾，现在把「关 stdin → 等退出 → 核状态文件未残留」也放进 `try`（失败仍会被 finally 清进程与目录），原有 PASS 文案与退出码语义不变。
  - 验证：文件保持 UTF-8 带 BOM（首 3 字节 `EF BB BF`），用 Windows PowerShell 5.1 的 `[Management.Automation.Language.Parser]::ParseInput` 解析通过；用 PS 5.1 抽出真脚本的 `try/finally` 原块实跑两种失败：① launcher 以 exit 7 立即退出 → 报错含 `exit code 7` 且 `check-<guid>` 已删；② 状态文件存在但 `childPid` 非法（CLI mismatch/进程查不到）→ 抛错、子进程已结束、`check-<guid>` 已删。
- **UC-L2 多宿主重复脚本（本轮不动，留待后续）**：`workspaces.mjs`、`switch-session.mjs`、`bili-auto*` 在三宿主下是**各自宿主专用**实现（读不同数据库/协议不同），非复制粘贴：Antigravity 读 `~/.gemini/antigravity/conversation_summaries.db` + 私有 `core.mjs` 队列；Codex 读 `<CODEX_HOME>/state_5.sqlite` + app-server JSON-RPC；DSH 读 `~/.dsh/sessions/...zstd`。审查单说「本轮不强制大重构」，本轮不动。
- **未验证/未动**：未重启任何服务、未改 DSH profile 配置（只改源码与测试）；PowerShell 自检没有在真实 Codex 桌面安装上跑（不碰正式桌面代理），行为用 PS 5.1 抽真块模拟两种失败路径验证；`desktop-proxy.ps1` 的 Install 成功路径未实跑（需要真实 Store 包与写用户环境变量）。

### Codex 原生插话

- 三宿主均上报忙态。查询 Antigravity 完整状态时需要带本机内部凭据。
- 本日 Codex 转发器、桌面代理安装器与双入口统一走插件判定的完整变更见下方《Codex 本机原生 turn/steer 转发器 + 桌面代理一键接入 + UC 双入口统一走插件判定》与 [host/codex/README.md](../../host/codex/README.md)。

### 2026-12-17 每日审查 #1526 修复（M2 / L1 / L3 / L4；M1 已实测不改写；L2 维持现状）

来源：小猫猫 12-17 每日代码审查（审查基线 `main 7c579f8`，办公室 #1526；当时 HEAD 为 `a454c7d`，逐项复核后仍成立）。

- 修订 MCP 常驻工具目录的说明。

<a id="unreleased-2026-12-16"></a>

## 开发中（main）· 2026-12-16

### MCP 工具按需加载

- **console-mcp 三端统一真懒加载**（`rust/crates/console-mcp/src/{tools,server}.rs`）：
  - `tools/list` 只保留极简常驻完整 schema 表——普通工作区 10 个（`console_status` / `console_whoami` / `console_register_session` / `console_bind_session` / `memory_search` / `memory_get` / `memory_write` / `memory_call` / `office_call` / `console_tools`）。
  - 低频工具（`bili_call`/`bili_ops`/`douyin_call`/`douyin_ops`/`git_call`/`git_ops`/`office_tools`/`now`/`tool_schema`/`console_catalog`）全部移出 `tools/list`，统一经新入口 `console_tools({action:"list"|"schema"|"call", name?, args?})` 查询与调用；`tools/call` 旧工具名直调与 `tool_schema` 别名保持兼容。

<a id="unreleased-2026-12-17"></a>

## 开发中（main）· 2026-12-17

### UC 0.1.3 审查修复（M1 / M2 / L1 / L2）
- **M1 远程成员唤醒：删光目标后旧顶层 `to` 不再复活**：前端 `dotWakeTargets.ts`（新增纯逻辑）+ `client.ts` 读取 `raw.targets` 字段存在即多目标模式（`[]` 时不以顶层 `to` 复活 dot，旧配置无该字段时保留迁移）；写时删光目标 `to` 写空串。Rust `console-office::dot_wake::load_targets` 加 `has_targets_field` 判据。新增 2 条 Rust 测试 + 23 条 TS 断言。
- **M2 `write_dot_wake_config` 原子写**：`desktop/src-tauri/src/lib.rs` 改为同目录唯一临时文件 → `sync_all` → rename（Windows 上目标为已存在普通文件才先改名 `.old-<pid>` 备份，失败回滚；错误信息不含配置内容）。4 条单测（含并发读者 0 次读到半截 JSON）。
- **L1 远程成员 targets 行内校验**：`SettingsPage.tsx` 对只填一半的行（缺成员 ID / 缺收件邮箱）与归一化后重复 ID 行内红字报错并禁用保存；全空占位行可忽略。
- **L2 `console-memory /remember` 编码优化**：`handover` 域不再做语义判重向量编码与近邻扫描；更新旧条目后的向量重算改为「锁内 prepare（读文本+指纹）→ drop 锁 → 锁外 encode → 短锁 store（指纹仍一致才写）」后台补齐（`backfill.rs` 新增 `prepare_embed_static_item`/`encode_prepared_for_embed`/`store_prepared_embed`）。2 条单测。

### Codex 本机原生 turn/steer 转发器 + 桌面代理一键接入 + UC 双入口统一走插件判定（2026-12-18）

- **新增 `host/codex/app-server-proxy.mjs`**：透明 stdio 转发器，坐在桌面客户端与真 `codex.exe app-server` 之间。客户端请求/响应/通知原样透传；仅吞掉自己注入的 `turn/steer` 响应。只监听 `127.0.0.1` 临时端口，控制口每个请求须带 `x-uc-proxy-token`（启动时随机生成，写入 `stateDir/app-server-proxy.json`，退出清理）。`GET /status` 给各会话的活跃轮 `{turnId,state}`（`starting` 表示已发 `turn/start` 尚未拿到 `turn.id`）；`POST /steer {threadId,expectedTurnId,text,clientUserMessageId}` 校验后注入原生 `turn/steer`：错轮 `409 turn-mismatch`、无活跃轮/已结束 `409 no-active-turn`、状态转换中 `409 active-turn-unknown`、app-server 拒绝 `409 steer-rejected`、超时 `504 steer-timeout`。**不写队列、不跨轮、不重放**。
- **新增 `host/codex/lib/app-server-proxy-client.mjs`**：插件侧每次现读运行状态文件，`proxyStatus`/`proxySteer` 结构化返回；服务名/端口/token 不对即视为不可用。
- **`host/codex/lib/wake-endpoint.mjs`**：
  - `/console/status` 查询转发器，返回 `officeSteerSupported` 和 `appServerProxy` 等诊断字段。
  - `/console/wake`（办公室）：先问忙闲。**忙** → 校验 `threadId`+`expectedTurnId` → `turn/steer`；成功 `ok:true, stage:"steered", deliveryMode:"steer", turnId, expectedTurnId`；失败/错轮/未知一律 `ok:false`，**绝不回落写队列**。**空闲** → 保留原队列唤醒；回执统一带 `deliveryMode:"idle-queue-start", delivered:true`。**状态不明/无转发器** → `ok:false no-proxy/proxy-status-timeout`，不猜空闲不写队列。**并发同 eventId** → 第二个 `ok:false inflight`；已确认事件重推 → `ok:true duplicate:true` 沿原 `deliveryMode`。
  - 诊断端点 `/console/steer-direct` 默认关闭（需 `cfg.enableSteerDirect === true`）。
- **`rust/crates/console-shared/src/wake.rs`**：`deliver_wake` 不再因 `wakeQueueDb` 直写 `queued_items`，办公室统一 POST 宿主插件判定；插件非 ok/不可达 ⇒ 如实 `Silent`，不回落直写。`queue_direct_to_codex` 暂留但不再被调用。
- **`rust/crates/console-office/src/wake.rs`**：日志按回执 `deliveryMode` 记 `push-plugin-steer` / `push-plugin-idle-queue` / `push-plugin-http`；去掉已不可达的 DirectQueue 日志分支。
- **测试（均离线/隔离，不碰正式服务）**：
  - `tools/test-codex-app-server-proxy.mjs` 44/44（模拟 app-server）：透明转发、拆包/UTF-8、server→client 请求、token 401、忙闲生命周期、错轮/错 thread/空文本/缺字段、已结束 409、拒绝、超时、starting、子进程崩溃、启动失败不残留、客户端模块。
  - `tools/test-wake-purpose.mjs` 78/78（含假 app-server + 真 HTTP 插件端点）：无转发器/有转发器空闲/忙时 office steer/错轮/并发 inflight/重复/结束时序/空闲后重推。
  - `tools/test-codex-steer-isolated-real.mjs` 12/12（**隔离真机** 真 `codex.exe app-server`，临时 `CODEX_HOME`、无登录、只读 config）：initialize/thread/轮内 steer 成功（turnId 同轮）/结束后 409/错轮 409/退出清理。
  - `cargo test -p console-shared -p console-office`：全过（含新回归 `codex_with_wake_queue_db_still_goes_through_plugin_and_never_double_writes`、更新后的 `office_e2e`）。
  - **接入顺序**：先用 `Codex-UC-Install.cmd`（或 `install-host-plugin.mjs --host=codex --native-steer`）给桌面装好转发器并重启 Codex，再切到本版 UC 构建；否则新代码的 `/console/wake` 会如实回 `ok:false no-proxy`。回退用 `Codex-UC-Remove.cmd` 或桌面「Codex 无代理启动」快捷方式。
- **Windows 可执行启动器（#1537，补 #1534 缺口）**：桌面是直接 CreateProcess/spawn `CODEX_CLI_PATH` 指向的文件，不能是 `.cmd` ⇒ 新增 `host/codex/bin/uc-codex-proxy-launcher.exe`（C# 源码 `host/codex/bin/launcher-src/UcCodexProxyLauncher.cs`，系统自带 `csc.exe` 可重编，无需 SDK）。行为：跳过 `-c/--config` 等带值选项后首个位置参数是 `app-server` → 用 node 跑 `app-server-proxy.mjs --real <UC_CODEX_REAL_EXE> --state-dir <dir> -- <原始参数>`；其余子命令（`--version/--help/queue/exec…`）原样短路直连真 codex.exe。stdio 显式重定向+字节级泵送（实测 .NET `Process.Start` 未重定向时在 PowerShell 下不继承父 stdout，会无输出）。环境变量：`UC_CODEX_REAL_EXE`（必需）、`UC_CODEX_NODE`/`UC_CODEX_PROXY_NODE`/`UC_CODEX_PROXY_STATE_DIR`（可选；显式指定指错就报错，不静默回退）。stderr 诊断用纯 ASCII 英文（避免 OEM 代码页乱码）。`.gitignore` 加 `!host/codex/bin/` 例外让启动器与源码可进版本库。测试 `tools/test-codex-proxy-launcher.mjs` **31/31**（桌面同款 Node spawn 直启 `.exe`）：非 app-server 子命令短路（--version/--help/queue --help/未知子命令/-c 在前）、缺/错 `UC_CODEX_REAL_EXE` 与 `UC_CODEX_NODE` 报错、`-c 'model_verbosity="high"'` 引号保真、真 codex 经启动器→转发器→隔离 `CODEX_HOME` 完成 initialize/thread/turn/轮内原生 steer 成功（同轮 turnId）/结束后空闲、含空格与中文路径（启动器/真 codex/转发器/stateDir 全带空格中文）仍工作、拆成两半写入含中文 emoji 的 JSON-RPC 行完整往返、关 stdin 后启动器随 node 退出且真 app-server 子进程无孤儿。默认路径解析（不设 `UC_CODEX_PROXY_NODE`/`UC_CODEX_PROXY_STATE_DIR`，走仓库相对位置与 `CODEX_HOME/unified-console-state`）另用手测确认通过。
- **桌面代理安装器与一键脚本（`host/codex/desktop-proxy.ps1`、`scripts/bundle/{install-host-plugin.mjs,Codex-UC-Install.cmd,Codex-UC-Remove.cmd}`、`desktop/src-tauri/tauri.conf.json`）**：
  - `install-host-plugin.mjs --host=codex` 新增 `--native-steer`（仅 Windows 当前用户 Codex Desktop，拒绝临时 `--codex-home`）：安装/撤销时调用 `desktop-proxy.ps1 -Action Install|Remove`，把 `host/codex/bin`、`app-server-proxy.mjs` 按「launcher 源码+proxy+node 路径」哈希版本化复制到 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\<id>\`，用系统 `csc.exe /define:UC_DESKTOP` 编译启动器并写 `node.txt`；设置用户级 `CODEX_CLI_PATH` 指向该启动器（已有别的覆盖则报错保留原值，不覆盖）。失败时脚本如实非零退出，MCP 与钩子已处理结果保留。
  - `Codex-UC-Install.cmd` / `Codex-UC-Remove.cmd` 是安装包 `tools/` 下的一键入口；`tauri.conf.json` 把 `install-host-plugin.mjs/.cmd` 与两个一键脚本映射进安装包 `tools/`。安装说明见 `host/安装包接入说明.md` 与 `scripts/bundle/install-host-plugin.md`。
  - `desktop-proxy.ps1 -Action Remove` 只撤 UC 自己管的 `CODEX_CLI_PATH` 并删桌面「Codex 无代理启动.lnk」；`-Action Bypass`（快捷方式目标）仅在 Codex 完全退出后以清空环境变量方式直接拉起 `ChatGPT.exe` 一次，不改配置。安装流程自带隔离 check（临时 `CODEX_HOME` 起 `app-server`、核对子进程是安装目录的 `codex.exe`、`/status`+`initialize` 往返、退出清理）。`UC_DESKTOP` 模式启动器从同目录读 `app-server-proxy.mjs` 与 `node.txt`，自动定位 Store 包内的真 `codex.exe`（先找运行中的 `ChatGPT.exe` 所属包，再取 `%LOCALAPPDATA%\OpenAI\Codex\bin` 最新），同目录缺 proxy/node 时退回直连。
  - **MCP 入口自动回调**（`host/codex/mcp-entry.mjs`、`host/codex/lib/desktop-wake.mjs`）：启动器拉起 Rust MCP 后异步 `attachDesktopWake`——仅当 `proxyStatus` 显示转发器可用才在 `127.0.0.1:19393`（`CONSOLE_CALLBACK_PORT`，0 关闭）起一个共享回调监听并向控制面登记 `host`；多个 MCP 会话中只有持有监听者服务、退出后由其余会话 5 秒级接管；注册成功 60 秒续报。不再依赖人工起的 `wake-daemon.mjs`，也不开其空闲收尾扫描。单测 `node --test host/codex/desktop-wake.test.mjs`（注册一次、接管、退出后回调关闭）。
  - **实测（正式桌面）**：2026-12-18 02:05 重启宿主后 `CODEX_CLI_PATH` 指向 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\1E5964CF…\uc-codex-proxy-launcher.exe`，`codex.exe` 的父进程为 `app-server-proxy.mjs`；`/console/status` 返回 `appServerProxy:{available:true,state:"active"|"idle",activeTurnId}`、`deliveryCapability:"steer-or-idle-queue"`；UC 重编并切新构建后三入口（DSH/Antigravity/Codex）均上报忙态字段。同轮 steer 的真实对话验收仍待实测，保留此边界。

<a id="0.1.2"></a>

## 0.1.2 · 2026-12-15

在 0.1.1 基础上补了一批功能与修复：远程成员邮件唤醒从一个 Dot 扩成多目标，修了 0.1.1 里几处会被用户直接撞上的问题，并补齐了记忆库维护闭环。完整面向使用者的说明见 [docs/releases/release-notes-0.1.2.md](release-notes-0.1.2.md)。

### 远程成员邮件唤醒：多目标

- `targets` 多目标（Dot / Gemini 等），主题前缀区分、按 `(target, seq)` 去重、1 秒热读配置；桌面端标题统一为「远程成员邮件唤醒」。
- 办公室称呼字段读写成 `term`（此前总显示「用户」且存不进去）；保存设置不冲掉 `targets`。配置说明见 [docs/guide/advanced/remote-member-wake.md](../guide/advanced/remote-member-wake.md)。

### 修复与稳定性

- 记忆库维护闭环补齐：向量判重、`/write` 路径、`/edit` 语义、活动流水/有效小时/审计恢复、做梦待办收口、宿主插件字段名兼容。
- 一批内部安全加固与桌面端稳定性修补（本机接口鉴权与输入校验、保存设置保留未知字段、探活缓存与数据根判断沿用 0.1.1）。

<a id="unreleased-2026-12-15"></a>

## 开发中（main）· 2026-12-15

### 安全与稳定性：2026-12-14 代码审查 7 项修复

- **M1 扩展控制接口要求内部凭条**（`rust/crates/console-supervisor/src/server.rs`）：`POST /extensions/:id/{start,stop,restart}` 与 `/media/service` 共用 `require_internal_token`（`x-console-internal`，缺/错 403）。
- **M2 `entry` 路径禁止逃逸**（`rust/crates/console-supervisor/src/extensions.rs`）：`resolve_entry_exe` 拒绝绝对路径、`..`、盘符前缀；命中候选后再用 `normalize_abs_path` 校验落在扩展目录内。合法子目录相对路径仍可用。

### 办公室邮件唤醒：支持多目标（Dot / Gemini 共用发件 Gmail，主题分类隔离）

- **配置**（`rust/crates/console-office/src/dot_wake.rs`、`dot_wake/gmail.rs`、`wake.rs`）：`office/dot-wake-config.json` 新增可选 `targets` 数组：
  ```json
  {
    "enabled": true,
    "oauth": { "clientId": "...", "clientSecret": "...", "refreshToken": "..." },
    "from": "sender@example.test",
    "targets": [
      { "id": "dot",    "to": "inbox@example.test", "subjectPrefix": "[Dot Office Wake]" },
      { "id": "gemini", "to": "inbox@example.test", "subjectPrefix": "[Gemini Office Wake]" }
    ]
  }
  ```
  不写 `targets` 时与旧版等价（单目标 `dot`，`to` 取顶层 `to`，前缀 `[Dot Office Wake]`）。发件 OAuth 凭据/`from`/`proxy` 顶层共用，可被单个目标覆盖 `from`。
- **分类与去重**：`classify_dot_wake_for(msg, target_id)` 按目标匹配 `to` 含 `target.id` 或 `"@all"`，`source == target.id` 防回声，确认类 / `bili` / `memory` / `maint` 照旧排除。队列 `office/dot-wake-queue.json` 条目新增 `target` 字段，按 **`(target, seq)`** 去重；旧条目无 `target` 视为 `dot`。`wake.rs` 的 `deliver_to_target` 不再只对 `dot` 入队，统一交给 `dot_wake.enqueue` 按配置分类。
- **发信格式（纯序号、不含聊天正文）**：
  - `gemini`：Subject `[Gemini Office Wake] #<seq>`；Body `Office wake signal #<seq>. Read details from unified console office.`
  - `dot`：Subject `[Dot Office Wake] #<seq>`；Body `Dot office wake signal #<seq>. Read details from unified console office.`（历史措辞保留）
  - 正文均是单行 `text/plain; charset=utf-8`，只有序号；收件侧按主题前缀区分类别即可互不串台。
- **状态回显**：`/api/state` 的 `dotWake` 原有 `enabled/configured/pendingCount/sentCount/lastError` 不变，新增 `targets: [{ id, configured, subjectPrefix }]`。
- **桌面端保存设置不冲掉 `targets`**（`desktop/src-tauri/src/lib.rs` `write_dot_wake_config`）：设置页只提交旧 6 字段，写入前读取现有文件、保留 payload 里没有的字段（`targets` 等）。
- 实测：`fish → gemini`（seq 1419）只入队 `gemini` 一条并 `sent`；`fish → dot`（seq 1420）只入队 `dot` 一条并 `sent`。
- 相关文档：[docs/guide/advanced/remote-member-wake.md](../guide/advanced/remote-member-wake.md)（远程成员邮件唤醒配置、多目标示例与主题分类）、[05-宿主插件与远程接入](../design/architecture/05-宿主插件与远程接入.md)。

### 桌面端：办公室称呼字段修正

- **`fetchOfficeAddress` / `saveOfficeAddress` 读写字段对齐后端**（`desktop/src/api/client.ts`）：办公室 `address` 工具的请求与返回都用 `term`，原前端读 `address`、传 `{ address }` —— 结果设置页「办公室称呼」永远读不到 `address.json`（一直显示默认「用户」），修改也存不进去。现改为读 `data.term`、传 `{ term }`。

<a id="unreleased-2026-12-14"></a>

## 开发中（main）· 2026-12-13 ~ 2026-12-14

### 记忆库：补齐迁移漏项与维护闭环

- **`/remember` 向量判重恢复**：同域近邻余弦 ≥ 0.86 时不再新建，改为把正文追加并回已有条目（`version+1`、写审计与活动流水，回执 `mode:"merged"`）；≥ 0.72 提示近邻；`dryRun` 只预览、`force` 跳过判重。交接域一律不合并；类目跟随同域近邻（交接要求同工作区），否则落本域兜底。`/save` 带 `rel` 已存在则更新（`expectedVersion` 对不上 409）。
- **`POST /write` 按目录树路径填表补回**：`static/memory`、`static/handover`（落 `handover.db`）、`dynamic/persona`（新建后 `pinned=1, inject_kind='always'`）、`dynamic/compete`、`dynamic/builtin/agent|user`（永久档 memos，topic 白名单）。此前 `/write` 被错误指向 `/remember`，不认 `path`。
- **`/edit` 语义补齐**：`replace` 改为全局替换，`append` 规范化空行；支持 `aliases/origin/domain/verified/track/scope/pinned/section/injectKind`；`status` 值域校验；无任何改动回 400；回执 `changed` 改为改动数组。
- **活动流水与「有效小时」恢复**：`/recall`、`/find`、`/get`（无 `noheat`）、`/remember`、`/edit`、`/pool`、`/export`、`/remove`、消化等入口重新往 `events` 写活动流水（此前只剩 `/multi` 等在写，`events` 停在 12-06）。`active_hour_marks()` 重新增长，沉降衰减与消化触发恢复正常。
- **变更审计 `audit` 恢复**：新建/编辑/状态变更/消化/合并/做梦复核重新写 `audit`（正文只存 sha256 前 16 位与长度）；此前只有 `/remove` 在写。
- **做梦待办 `dream_pending` 收口**：`rewrite`/`merge`/`archive` 记入后，版本未变的待办不再被抽进做梦候选；`/edit` 改完立即清失效待办，调度 tick 与下次 `apply` 也清并返回 `deferredCleared`。
- **维护任务书文案**：`prompts/maint-dream.md` 及维护文档补「待办清单怎么产生、怎么收口」；修复任务书 `{{taskId}}` 为空（宿主插件读错字段名，`taskId` / `notifyToken` 改为 camelCase 兼容）。
- 相关文档：[记忆维护机制](../design/记忆维护机制.md)、[04-后端与数据设计 5.8](../design/architecture/04-后端与数据设计.md)。

### 可选扩展托管

- 控制面扫描扩展清单，通过 `/extensions` 列出可选扩展并提供启动、停止和重启接口。

<a id="0.1.1"></a>

## 0.1.1 · 2026-12-12

修 0.1.0 里几个会影响实际使用的问题。**记忆库的自动维护（做梦 / 提炼）在 0.1.0 里完全没跑**，这版把它接通了。

### 记忆库自动维护恢复

- **自动调度补回来了**：每小时检查一次「该不该跑」，条件满足就自动建维护任务。判据沿用原来那套——攒够 20 条新条目，或距上次超过 7 天。0.1.0 的后端只有判断接口，没有建任务的那一环，所以任务一直是停的（实测最后一次是 12-03，之后 9 天零任务）。
- **维护会话自动创建**：任务建好后由宿主插件自动领走，在维护工作区新建一个会话把活干完，全程不需要人介入。
- **顺带修掉三处会让它卡住的缺陷**：插件依赖声明漏了 `sessionController`（拿不到就没法建维护会话）；轮询一旦卡在一轮不返回就再也不发起新的；领取接口的返回字段名对不上，导致「后端已经把任务租出去了、插件却以为没领到」，任务永远停在可领取状态。

### 其它

- **发版接口收紧**：发布 GitHub Release 现在要求本机内部凭条，凭条缺失时直接拒绝。这是对外不可逆动作，不能沿用「单机跑没凭条就放行」的策略。
- **桌面端探活加缓存**：此前每个前端请求都会先探一次控制面，Git 画布和办公室同时刷新时本机请求量翻倍。现在 2 秒内复用上一次结果。
- **数据根判断修正**：首次启动时目录还没建出来的情况下，同一个数据目录可能被误判成两个（Windows 大小写与斜杠差异），报「后台不属于当前数据目录」。现在回退分支做路径规范化比较。

<a id="0.1.0"></a>

## 0.1.0 · 2026-12-12

首个 Windows 安装包。此前只提供过免安装的便携目录，这是第一次出 NSIS 安装器。

### 安装与数据

- **有安装包了**：`UC_0.1.0_x64-setup.exe`，按用户安装（不需要管理员），装到 `%LOCALAPPDATA%\UC`，开始菜单有快捷方式。
- **数据跟着安装目录走**：记忆、办公室、Git 记录、模型、界面缓存全部在 `<安装目录>\local\` 下（`data` / `models` / `webview`）。此前安装形态会回落到 `%LOCALAPPDATA%\UnifiedConsole`，装到 D 盘、数据却留在 C 盘。现在备份、搬迁、卸载都只处理一个目录。
- **卸载保留数据**：卸载程序不删 `local\`（那是你的数据）。要彻底清干净手动删。
- **后端随包**：七个服务程序、内置 Git（MinGit 2.56.1）、GitHub CLI 都在安装目录里，干净机器不需要另装。

### 宿主插件

- **插件源码随包**：`host\` 下有三套（DSH / Codex / Antigravity），`shared\` 是共用模块。
- **不自动接入**：UC 不会把它们装进任何宿主，也不会改动宿主的配置。要用哪套、怎么接，看 `host\安装包接入说明.md`。
- **不能拷走用**：插件用相对路径引用同级的 `shared/`，三套深度还不同（`../../` 与 `../../../`），单独拷出去会报找不到模块。只能原地接进去或建软链指回来。

### 界面与默认值

- **默认称呼改为「用户」**：此前写死成「老大」，安装包发给别人会显示作者的叫法。设置页可改。
- **界面存储隔离**：安装版的 WebView2 数据放在安装目录的 `local\webview\`，不再和同机其它 UC 共用一份。此前共用会导致「快速开始」向导被误判成已看过而不再弹出。

### 分发内容

- **不含模型与词表**：向量模型（bge-small-zh-v1.5）、ONNX 运行时、情绪词表都不随包分发，由用户在「快速开始」第一步自行下载。包内 `local\models` 是空目录。
- **许可**：本体 GPL-3.0-only，安装器带完整条款；第三方许可在 `NOTICE.md` 与 `third-party-licenses\`。

### 已知限制

- 首次启动需要下载约 41 MB 的模型文件才能启用语义检索；不配也能用，退回关键词检索。
- 桌面需要 WebView2 Runtime（Win10/11 一般自带）。
- 干净 Windows 机器未做完整验收。
- 宿主插件要手动接入，暂无自动化安装工具。

<a id="未发布"></a>

## 已合入 main，尚未发版

### 复审修复（2026-12-11）

- **Git 写接口加本机凭条**：`console-git` 的写请求（登记仓库、clone、init、commit、discard、rollback、push、GitHub 账号操作等）统一要求 `x-console-internal` 凭条，缺失或对不上返回 `401 need-internal`。此前只有发布接口校验，同机其他账号的进程可以先 `/api/repos/add` 登记任意目录，再 `/api/discard`、`/api/rollback` 改坏工作区。桌面端与 MCP 自动带凭条，读接口不受影响；没有凭条文件的单机独立运行保持放行。
- **克隆只收远端地址**：`file://`、UNC（`\\主机\共享`）、本地盘符路径一律拒绝并说明原因（本地目录改用「添加已有仓库」）。UNC 会让 Windows 先把 SMB/NTLM 认证发给对方主机。
- **慢操作不再拖住探活**：clone / fetch / pull / push / merge / discard / rollback 等改为在后台线程池执行，长任务期间 `/health` 不会被挤超时、被控制面误判 `stale` 重启。
- **媒体扫码不再永久锁死**：B 站与抖音去掉界面上已经没有的独立 `login` 开关闸门，历史配置里关过它的人也能重新扫码；仍受「功能总开关 + 服务就绪」控制，字段保留兼容旧配置。
- **Qoder 宿主先启动也能唤醒**：内部凭条改为按需读取（控制面后启动或凭条刷新后自动恢复，不必重启宿主），凭条比较改为定长比较；开号名片失败会跟着心跳重试。
- **桌面端启动与关窗更稳**：并发触发「确保服务在跑」不再起两个控制面（串行锁），等待探活改用异步睡眠；关窗口时只给音频采集线程置退出标志，不再同步等待（声卡驱动卡住时窗口照样能关）。
- **GitHub 登录引导轮询收敛**：轮询只跟随登录状态变化，不再因为每次拿到新状态对象就重建定时器。

### GitHub 账号入口与 Git 界面

- **GitHub 账号移到左下角**：未登录时点「登录 GitHub」打开设备码引导；已登录时显示账号和头像，点开可访问 GitHub 主页或退出。本地仓库不需要登录。修复原账号弹窗反复打开时可能触发的渲染错误。
- **GitHub 账号状态修复**：Git 服务就绪后立即重新读取登录状态；按 Esc 关闭登录弹窗时保留退场动画，退出时账号浮卡不再先清空头像和名字。旧版 gh 不识别用户参数时，自动换成兼容方式重试一次。
- **办公室头像**：自己的消息优先显示 GitHub 头像，图片加载失败时回退本地头像；退出后恢复用本地头像，可重新从聊天里更换。办公室称呼不随 GitHub 账号名变化。
- **Git 面板更紧凑**：未提交改动和提交对比的红绿差异在文件卡片内展开，简化同步、冲突和 GitHub 提示。丢弃改动和推送仍需确认，创建本地提交不会自动推送。

### 通用宿主接入、桌面引导与记忆向量增强

- **桌面端引导与托盘打磨**：新增首次启动双线拉开三步「快速开始」引导（`UC` 居中后两线反抽对齐卡片中心并沿外侧拉开，提供向量模型、宿主 MCP 与可选抖音 CLI 的检测、Agent 提示词复制与刷新检测；仅首次自动展开，之后可在设置页重开。引导里原来的 `emotion-word-vad.json` 检测条目已随情绪 v3 移除 —— v3 默认用结构化事实状态机不读词表，只有显式 `CONSOLE_EMOTION_ENGINE=legacy` 回退旧引擎时才可选读取该文件）。修复快速开始弹窗从关闭切到打开时的渲染错误。修复托盘双主题图标与自绘透明托盘菜单（补齐 `tray-menu` 权限、右键仅响应 `Up`、`win_show`/`win_minimize_main` 明确操作主窗口、失焦防抖隐藏），新增 `npm run build:tauri` 自动同步根目录 `UC.exe`。
- **通用宿主 L1–L3 接入与生命周期租约**：`console-shared` 与桌面端支持 `UC_BIN_DIR`/`CONSOLE_BIN_DIR` → 同级目录 → 源码仓库自动发现，数据与模型支持 `.uc-portable` 便携目录及 Windows `%LOCALAPPDATA%\UnifiedConsole`。`console-mcp.exe` 新增零 Node 依赖 detached 拉起 `console-supervisor.exe` 并每 15 秒续租 `kind=host`（退出释放）；`console-supervisor` 新增 `/leases`、`/lease/acquire`、`/lease/heartbeat`、`/lease/release` 及无活跃租约满 45 秒宽限自动停服；`UC.exe` 持续续租 `kind=desktop`（托盘退出释放）。放开任意合法 `agentId` + `hostName` 登记；`console-office` 唤醒优先 `/console/wake` 并兼容回退 `/dsh-office/wake`。
- **稳定与性能修复**：`console-supervisor` 子进程启用 `CREATE_NO_WINDOW` 启动，消除 Windows 命令行黑框；`console-mcp`、`console-office` 与 `console-supervisor` 本地 HTTP 客户端显式启用 `.no_proxy()`，避免系统代理拦截 `127.0.0.1` 导致 `502`。
- **办公室会话绑定与归档过滤修复**：修复 DSH 宿主插件（`host/plugin/lib/workspaces.mjs`）未读取 `~/.dsh/storages/workspace.json` 的 `global.archivedSessionIds` 导致已归档会话仍出现在绑定列表的问题；修复 `console-supervisor` `DELETE /bindings` 仅接受 JSON 请求体导致前端 Query 解绑报 `415` 的问题；修复 `/agents/:id/workspaces` 命中空缓存时阻断回退到 `sessions-fallback` 的问题。
- **记忆库 ONNX 向量增强**：`console-memory` 扩展从 `models_root` 与程序同级目录查找 `onnxruntime.dll`，并补齐静态层全写入/改写入口（`/remember`、`/write`、`/save`、`/edit`、`/buffer/digested`、`/consolidate`、`/tasks/:id/apply`）的即时补向量逻辑（严格跳过 `origin='pool'` 竞争档、`inject_kind='always'` 永久层、交接与非活跃条目）。
- **接入规范更新**：重写 [4.0 插件标准包](../design/host-plugin/README.md) 与 [通用接入模板](../guide/host-templates/README.md) 为 L1（零代码纯 MCP）/ L2（会话与工作区）/ L3（唤醒与记忆钩子）三档通用接入说明。
- **成员侧栏**：办公室与记忆库的永久层共用成员列表，统一头像、在线状态、选中与悬浮样式。
- **记忆署名**：新写入的静态记忆、竞争档与交接优先使用成员卡的当前昵称；未配置时回退到宿主名。DSH 不再统一使用固定的默认昵称。打开竞争档、交接页或返回窗口时会重新读取当前署名，不再沿用启动时的列表。
- **心境注入去重**：DSH、Codex 和 Antigravity 不再因「几分钟前」变化重新注入心境；Codex 和 Antigravity 也会跳过重复心境，有变化或恢复平静时只更新一次。桌面仍显示时间。
- **情绪系统 v3**：情绪引擎重写为结构化事实状态机，拆成输入、判定、状态、输出四层；按 `(session_id, check_key)` 维护跨轮阻塞，同一稳定键反复失败才累计挫败，修通才如释重负，不再按工具调用次数推断「疲惫」。状态按成员隔离在 `<memory_dir>/emotion/<agentId>.db` 的 `emo3_*` 表，默认不读情绪词表、保持单行自然中文输出、平静时不注入。同一回合轮次边界改挂宿主真结束事件，修掉此前情绪数据整体错一格的问题。引擎由 `CONSOLE_EMOTION_ENGINE` 单开关控制（`v3` 默认／`legacy` 秒级回退／`off` 总闸），旧 `emo2_*` 表不改不删。迁移与回退步骤见 [情绪 v3 迁移说明](../archive/emotion-v3-migration.md)。
- **桌面端向量图谱**：使用静态层真实向量，优先 UMAP 投影，PCA 兜底，按余弦相似度连边。默认包含有向量的遗忘区节点，以单独配色显示；向量接口不可用时回退到类目布局。修复首屏画布尺寸、缩放与命中位置不一致的问题，打开或重置时自动适配画面，静止后停止重绘。
- **工作区背景**：鼠标悬停不动时保留圆点的流光，只局部重绘；移出窗口后淡出并停帧。调整窗口尺寸或切换主题时重画背景。
- **图谱交互**：中键按住平移画布，即使鼠标在节点上也可拖动；左键点击选中，拖动和松手回弹时，节点经过哪里就挤开哪里的近邻，离开后近邻自行回位；直连节点仍会轻微牵动。快拖松手会带一点惯性，双击打开记忆，滚轮以鼠标当前位置为中心缩放。
- **桌面端 3D 向量图谱**：同一向量图谱页新增显式 `2D / 3D` 切换，保留既有 2D 行为并共用节点集、遗忘区筛选、搜索、详情抽屉与选中节点 ID，各模式独立记忆视角。后端 `GET /vector-graph?dim=3` 基于同一批原始向量独立、确定性计算 3D UMAP/PCA 坐标（不复用 2D 坐标拼随机 z、不返回原始向量、不改既有余弦相似度与过滤规则），并按投影维度与数据库指纹隔离缓存。前端按需懒加载 Three.js/WebGL 批量点云渲染，适配 UC 深浅双主题、闲置完全停帧；默认仅悬浮或选中时点亮近邻连线，支持悬浮标题、单击锁定并打开详情、双击飞向节点并设为旋转中心、搜索定位，以及左键拖空白旋转、中键任意位置平移、滚轮光标锚点缩放、节点沿屏幕平面拖拽（含快速扫过与回弹路径局部避让、阻尼回位），并妥善处理空图、窗口 resize 与 WebGL 不可用时一键切回 2D。
- **桌面端界面打磨**：补齐 5 个「引用了但从未定义」的样式（`modal-spring`、`spin-icon`、`bubble-card`、`glass-card-hover` 与 `--text-tertiary`）——此前弹窗没有入场动画、加载圈不转、卡片没有悬停反馈、永久层来源行文字色失效；删除 `global.css` 里重复定义的 `@keyframes ucSpin`。消除内容硬切：办公室右侧浮岛四个模式、记忆库竞争档与交接视图、设置页 OAuth 折叠区都改为轻量入场或弹簧过渡；日志流不再给每行都播入场动画（高频追加时整列表重播）。全局补 `:focus-visible` 可见态（此前 `outline: none` 之后没有替代品，按钮与输入框聚焦时毫无反馈），媒体账号弹窗与日志终端标题栏补 Esc 关闭、`role="dialog"`、`aria-expanded` 与焦点还原，过小的命中区用伪元素扩到 40px。三个页面 15 处硬编码半透明白改为语义 token（浅色主题下原本白底叠白不可见），18 个图标统一为 14/1.8，等宽数字加 `tabular-nums` 不再左右抖动。办公室对话区按定稿改为固定 760px。
- **3D 图谱背景与 B 站扫码**：3D 画布改为透明底并预乘 alpha，不再盖掉工作区的圆点网格与鼠标四色流光（此前切到 3D 背景整个消失）。B 站扫码登录弹窗此前只显示占位图标、扫不了码——后端 `/api/login/qr` 现在把上游返回的二维码内容编成 SVG 并以 `qrDataUrl` 返回（与抖音那条路一致），只开 `svg` 特性、不引入 `image` 库。
- **图谱页布局**：运行里程浮岛从左下移到左上，与顶部切换岛同一水平线；底部控制岛按整个窗口居中。

### 桌面端交互与数据一致性修复

- **记忆库交接摘要不显示**：交接条目原本有摘要但列表不返回，页面上每条的摘要块永远是空的；现在正常显示。
- **记忆库数据显示不实**：竞争档热度原先一律显示 50%、时间一律显示「最近」、附件永远为空、图谱弹窗热度写死 50% —— 这些都是前端读了后端不存在的字段，现已改为读取真实字段。仪表盘不再停在启动那一刻的快照，改为跟随刷新更新。
- **显示不全**：竞争档原先只显示前 200 条（库里有 447 条，247 条看不到）、缓冲只取前 16 组；现已放开为后端有多少显示多少。
- **沉降红线可调**：设置里调整红线阈值原先对列表完全无效（后端写死 30%），红线以下一条都列不出来；现在按实时热度计算并跟随设置的阈值。
- **永久层条目串台**：共有桶与成员桶的条目编号各自从头算，同号时会把 A 桶的正文显示到 B 桶条目上；现在按「桶 + 编号」区分。
- **「触发消化 / 做梦」必定失败**：点击后原本提交空候选被后端拒绝；现在自动选取待处理的条目提交。
- **运行里程可收起**：浮岛收起后不再每次打开页面都弹出来挡图谱，收起状态会记住；按钮补齐展开状态提示与更大的点击区域。
- **改派不再盲转**：点「改派」原本直接把任务转给成员列表里的下一个人，没有任何选择余地；现在先弹成员选择器，「收口」也加了二次确认。
- **读历史不再被拽回底部**：上翻查看旧消息时，任何一条新消息都会把视图强制拉回底部；现在停在原位并在输入框上方显示「N 条新消息」，点一下才跳到底。「显示更多」加载更早消息后，正在读的那条不再被顶出屏幕。
- **自己发的消息一定看得到**：上翻读历史时发消息，视图会跟着落到底部，不会把自己刚发的那条当成未读而停在上面。
- **切回办公室自动落到最新**：切到别的页面再切回来，聊天流不再停在最上面需要手动往下划。
- **启动加载更平滑**：打开软件时聊天流不再「硬切」进来 —— 消息还在加载时会等数据到了再淡入。成员头像也不再先显示默认头像再硬切成自定义头像，改为默认头像打底、自定义头像淡入盖上去。
- **发送失败不丢字**：消息发送失败时，原本已清空的输入内容和图片会直接消失；现在自动放回输入框可改后重发，发送中按钮显示进度并防止重复发送。
- **复制不再谎报成功**：复制按钮在剪贴板不可用时原本仍提示「已复制」；现在失败会如实告知。
- **弹窗可用键盘操作**：记忆库与办公室的弹窗补齐 Esc 关闭（原先绑定弹窗按 Esc 没有任何反应）、对话框语义与焦点归位；两个弹窗叠开时按 Esc 只关最上面那个。关闭绑定弹窗后不再残留上一次的搜索词和列表。
- **键盘可达**：竞争档与交接的条目卡片原本只能用鼠标点开，现在可用键盘；气泡上的引用与复制按钮原先在键盘聚焦时看不见，现在聚焦即显示。
- **数值输入**：提炼整理条数输入框原先一清空就自动跳回 100，无法删掉重打；现在可自由编辑，越界或留空时禁用保存并提示范围。
- **恢复历史版本**：恢复失败后原先确认弹窗留在原地，反复点击会不断向记忆库发起写入并堆出多余的归档版本；现在失败即关闭并说明当前正文未被改动。

### 设置与媒体页的数据真实性修复

- **设置保存不再谎报成功**：原先点保存后一律提示「设置已保存」，实际写盘结果全部被忽略；现在逐项核对，失败会列出没存上的项目并保留你的修改。
- **切主题不再丢改动**：原先在设置页改了端口、邮箱等还没保存时切一下主题，这些修改会被静默还原；现在未保存的修改不会丢。
- **媒体开关连点不再互相覆盖**：B 站与抖音的开关是整包提交的，原先快速连点两个开关时第一个改动会被第二个覆盖回旧值；现在按顺序提交。
- **媒体开关保存失败会回滚**：原先失败只提示「未落盘」，界面仍停在已打开的状态，可能长期与后端不一致；现在失败即恢复原值。
- **去掉三个假装生效的按钮**：B 站「退出 / 登录」原先只翻转界面状态、不调用任何后端却提示「已退出 B 站账号」；抖音「隔离启用」同样只改本地状态却提示「已启用」；「刷新状态」原先不请求后端、直接提示「登录态正常」。现在登录走扫码，刷新会真实查询后端，后端没有的能力不再假装有。

### 日志页与右键菜单修复

- **清屏后日志错乱**：清屏后新日志的编号从头重算，可能与后端日志撞号，导致行展开和去重错乱；现在编号独立递增。

### 桌面端全页打磨、安全加固与 Git 板块前后端对齐（待本地编译验收）

- **桌面端交互、动效与无障碍打磨**：覆盖 20 余个前端组件与页面，补齐弹窗与下拉菜单弹簧/淡入过渡（`.backdrop-in` / `.modal-pop` / `.uc-menu-pop` / `.enter-swap`）、`TrayMenuSurface` 与 `ContextMenu` 的键盘方向键及 `Home`/`End` 导航、各页搜索框一键清除与 `Esc` 层级关闭、浅色主题剩余硬编码透明白改语义 token、Git 画布拖拽光标与节点微交互、异步竞态序号保护（`loadSeqRef` / `detailSeqRef` / `diffSeqRef` / `previewSeqRef` / `searchSeqRef`），以及 `PageErrorBoundary`「重试渲染」恢复按钮。
- **Tauri 壳层与 Windows 子进程加固**：`open_models_dir` / `open_external_path` / `open_external_url` 从 `cmd /C start ""` 改为直接调用 `explorer.exe`，并拦截 URL 中的空白与控制字符，消除 `&` 截断与命令注入风险；主窗口关闭且未开启「最小化到托盘」时联动关闭隐藏的 `tray-menu` 窗口，防止退出后残留僵尸进程；`console-git`（`git` / `gh`）与 `console-memory`（`cloudsync`）在 Windows 下统一追加 `CREATE_NO_WINDOW`，消除子进程闪黑框。
- **Git 后端参数与路径边界加固**：`console-git` 的 `clone_repo` 与 `fetch` 拦截 `-` 开头参数及控制字符并补齐 `--` 参数分隔符；`POST /api/repos/clone` 增加 `path_within` 校验，禁止克隆目标落入 `data_root` 或 `git_dir` 内部。
- **Git 板块前后端契约对齐**：`console-supervisor` 的 `GET /overview` 补齐 `git` 服务并发探活与 `backends.git`；前端 `fetchControlLogs` 新增 `'git'` 服务归类（不再误归入 `control`），日志页支持按 `git` 过滤；`vite.config.ts` 补齐 `/proxy/git` 开发代理；`client.ts` 的 `GitErrorCode` 补齐 `not-found` / `not-a-repo` / `forbidden-path` / `git-unavailable`。

### Git 画布视觉系统、写操作补齐、红绿 Diff 与记忆页修复

- **Git 画布正交视觉系统、连线统一与自适应图例侧栏**：新增 `desktop/src/components/gitVisualSystem.ts` 及深浅双主题语义 token，区分已同步、仅本地、远端独有、冲突、未提交虚化与已搁置灰化 6 类节点及分支状态标签；统一实线（已提交）与虚线（未提交/预览/虚拟分支）几何轨迹，新增分支的首个未提交节点与虚拟分支节点均对齐分叉点正下方，消除首提交跳位；新增可折叠自适应图例侧栏（状态持久化至 `localStorage['uc-git-legend-open']`，按容器高度 `calc(100% - 108px)` 自适应，吸顶标题配合主题色 6px 滚动条，滚轮独立滚动不截断、不误触画布缩放）。
- **多仓库总览**：仓库块左对齐、默认从上往下排，新建或添加的仓库接在末尾；仓内提交仍从左往右，仍可手动拖动整个仓库。画布最小缩放从 35% 降到 10%，最大仍为 220%。
- **全量提交图与 4 个本地写接口**：`console-git` 的 `GET /api/graph` 与前端 `fetchGitGraph` 默认 `limit=0` 返回完整提交历史（移除 200 条截断，前端超时放宽至 60 秒）；`GET /api/status` 新增 `stashes` 与 `stashCount`；后端新增 `POST /api/discard`（按文件丢弃改动，支持已修改、仅暂存新文件与未跟踪文件三类路径并在冲突态拦截）、`POST /api/stash/push`、`POST /api/stash/pop`（临时搁置与原位灰化节点恢复，前端加 `stashBusyRef` 互斥防连点 `.git/index.lock` 竞态）与 `POST /api/rollback`（显式区分保留历史的「生成新提交 `revert`」与重写分支指针的「恢复当时提交 `reset`」，弹窗补齐异常 `finally` 状态恢复）；并在 `console-git/src/ops.rs` 补充 3 个真实临时仓库集成单测。
- **[GitHub Desktop](https://github.com/desktop/desktop) 风格红绿 Diff、子菜单视觉打磨与全站微动效**：新增 `desktop/src/components/GitDiffViewer.tsx`（旧/新双列行号、增删块着色、词级/字符级行内红绿高亮与 `GitDiffStatBadge` 变更条，多文件文件头采用 4 格 `table-row` 对齐），接入提交详情抽屉、未提交改动抽屉与提交对比弹窗；统一 Git 画布右键菜单、弹窗头部/卡片、远端搜索/仓库详情/设备码登录视觉体系（`.git-menu` / `.git-modal-header` / `.git-panel-card` / `.git-remote-card` / `.git-kv-list` / `.git-device-code`）；补齐 Git 顶栏、操作面板、Diff 展开、未提交节点呼吸脉冲、冲突与未提交虚线流动、非已提交节点按压缩放、远端 GitHub 状态切换，以及 3D 图谱空态/错误卡与记忆库空交接微动效（均遵循设置页「界面动效」开关）。
- **GitHub 远端全量提交图、红绿 Diff 与读取稳定性修复**：`console-git` 全部 15 个 GitHub HTTP 路由统一改为 `tokio::task::spawn_blocking`（`run_gh_blocking`），防止阻塞 Tokio 工作线程拖慢 `/health`；在线探测升级为代理感知的 `gh::probe_online`（2s 直连 TCP → 环境代理 TCP → 6s `gh api zen`）；`gh::repo_graph` 默认 `limit=0` 分页拉取全量远端历史（单次上限 20 页 / 2000 笔提交，分页读取全量分支并回溯非默认分支历史直至接轨），移除原先 60 笔硬截断；新增 `GET /api/github/repo/commit`（`gh::repo_commit`）返回单笔提交的增删统计与逐文件 patch，前端 `GitHubRepoView` 接入分支标签、弯曲合并连线与底部可全屏展开的红绿差异面板（`GitDiffViewer` 新增 `embedded` 嵌入式无重框模式与 `maxHeight="none"` 统一流畅滚动，修复 Flex 压缩截断行问题）；同时修复空仓 HTTP 409 报错、多分支头遇离线/限流短路、`gh::search_repos` 补 `--`、`gh::classify` 覆盖 Windows/代理断连与空 `stderr` 回退 `stdout` 及 `gh::normalize_remote_url` 兼容尾部 `/`。
- **本地仓库读取性能与 Windows 路径兼容修复**：`console-git` 本地只读命令 `git::git()` 不再同步拉起 `gh auth token` 子进程，`ops::run_with_timeout()` 仅在网络子命令（`fetch` / `pull` / `push` / `clone` / `ls-remote`）注入 `MEM3_TOKEN`；`git::log_graph()` 优雅兼容刚初始化、尚无任何提交（unborn `HEAD`）的本地空仓；`http_api.rs` 新增 `normalize_path_key()` 统一 Windows `/` 与 `\` 及大小写差异匹配（`resolve_registered` / `api_repos_add`），并将 `api_repos` / `api_graph` / `api_status` / `api_show` 迁入 `spawn_blocking`；前端 `GitPage` 不再静默吞掉本地仓库加载错误。
- **全站卡片、弹窗、抽屉与菜单补齐退场动效**：新增 `desktop/src/hooks/usePresence.ts`（`usePresence` 延迟卸载并保留退场数据、`useExitClose` 播完退场再回调 `onClose`，均尊重 `.animations-off` 开关即时卸载）与 `global.css` 退场关键帧（`ucBackdropOut` / `ucModalOut` / `ucMenuOut` / `ucDockedSlideOut` 及退场期间 `pointer-events: none`），覆盖 Git 全部弹窗/抽屉/图例/浮层、全局右键菜单、`QuickStartModal`，以及 `OfficePage` / `MemoryPage` / `MediaPage` / `SettingsPage` 全部业务弹窗。
- **Git 交互细节打磨**：画布节点/分支/工作区右键菜单互斥；未锁定仓库点击节点直接切换焦点；虚拟分支节点支持点击交互；提交详情支持一键复制完整 SHA 与单文件自动展开 Diff；未提交改动抽屉默认 0 勾选并提供显式全选/清空、丢弃二次确认及 `Ctrl+Enter` 快捷提交。
- **记忆库「运行里程」卡片排版修复**：收紧收起态内边距与零间距消除底部多余留白，展开态加宽至 308px 并采用 `repeat(3, minmax(0, 1fr))`、`tabular-nums` 与省略号悬停提示，消除三列数字溢出与换行。
- **日志行可用键盘展开**：带详情的日志行原先只能用鼠标点开，且拖选文字时会误触展开；现在可用键盘操作，拖选不再误触。
- **终端命令不再并发**：原先连按回车会同时执行多条命令、输出交错在一起；现在按顺序执行并显示「运行中」。
- **数字输入框右键菜单失效**：在数字类型的输入框上点右键，原先会抛异常导致菜单完全出不来；现在正常可用。
- **右键复制不再谎报成功**：剪贴板不可用时原先仍提示「已复制」，剪切失败也提示成功；现在如实告知。

### 图谱修复

- **3D 图谱显示陈旧数据**：3D 视图原先靠「节点数量 + 首尾两个编号」判断数据有没有变，中间节点改了标题、状态或类目时会继续用旧缓存，导致同一页里 3D 和 2D 显示的内容对不上；现在按全部节点的内容判断，缓存会正确失效。
- **3D 加载失败可以重试**：3D 引擎加载失败后，原先本会话内再切到 3D 仍报同一个错，只能整页刷新；现在错误提示里多了「重试加载 3D」。
- **3D 悬停提示不再抖动**：悬停提示原先每帧重绘，相机一动就在相邻节点之间跳；现在只在内容变化或明显移动时才更新。
- **3D 单击不再自动弹详情**：3D 视图原先单击 240 毫秒后就弹出详情，而 2D 是双击才打开，两种模式行为不一致、也没法只选中不打开；现在统一为双击打开。
- **键盘可操作**：竞争档与交接的条目卡片原先只能用鼠标点开，现在可用键盘操作，拖选文字时不会误触。记忆库与办公室的弹窗现在打开时焦点会进入弹窗、关闭后回到原来的按钮。
- **端口填写有校验**：原先端口只要是数字就算合法，0、超出范围、或两个端口填成同一个值都能存进去；现在会标红提示并阻止保存。
- **设置页开关可被读屏识别**：主题、关闭提醒、调试模式等开关原先没有开关语义，读屏读不出状态；现在补齐。
- **「全部停止」需要确认**：原先单击就停掉全部托管服务，没有确认也没有撤销；现在要点两次。
- **右键菜单可用键盘**：右键菜单原先打开后焦点不进入、也没有菜单语义；现在焦点自动落在第一项，可用 Esc 关闭。

### 媒体服务开关与启动进度

- **B 站后端和抖音 CLI 默认关闭**：在「媒体账号」页分别启停，不动另一项，也不修改已保存的媒体账号与功能设置。开关控制本次控制面运行，不会在控制面重启时自动打开。抖音缺少 CLI 时会明确提示如何补齐。快速开始、媒体开关和后端统一查找路径，已有数据目录里的抖音 CLI 不用重装；教程也会显示文件应该放在哪里。修复通过抖音后端检查 CLI 版本时传错命令的问题。
- **开屏进度跟随真实启动**：UC 可自行启动本机控制面，只等办公室、记忆库和 Git 就绪；B 站和抖音不参与开屏。核心服务启动失败时提示未就绪项并允许进入工作区，不伪造满格。

### 深浅色切换与界面动效

- **背景音频响应（Windows，默认关闭）**：设置里可以让底部点阵显示微光频谱、让鼠标周围的光晕随声音变化，两种效果可单独开关。可同时跟随 Windows 已启用的多个输出设备（例如耳机和音箱），不再局限于默认输出；接入或拔掉设备后自动更新。在本机计算，不使用麦克风，不录音保存。窗口隐藏或最小化且 WebView 报告不可见时暂停采集，恢复可见后按原设置继续；关闭「界面动效」或退出 UC 会停止采集。补上音频启动重试、频谱事件丢失时的读取补偿，提高底部微光频谱对较弱声音的可见度。

- **切换主题不再硬切**：原先切深浅色时所有颜色瞬间跳变；现在背景、文字、边框、图标一起平滑渐变，图谱画布同步淡出换色再淡入，不会出现界面在渐变而图谱已经换完色的错位。
- **新增「界面动效」开关**（设置页）：这是软件自己的开关，不跟随系统偏好。关掉后主题切换与各类过渡变为瞬时完成，点了立即生效不必保存。默认开启。
- **切换主题时图谱文字不再融进背景**：图谱标签原先跟着画布一起半透明，中间帧文字和背景会糊在一起；现在过渡期间先隐藏标签，淡入完成后再显示。
- **切换图谱不再卡顿**：切换「显示遗忘区」原先会整套重建 3D 渲染器；现在只更新可见性，渲染器不重建。判断数据是否变化的依据也改成内容指纹 —— 后端数据变了前端一定跟着刷新，同时避免了每帧重算。
- **复制在更多环境下可用**：剪贴板写入失败时原先只报错；现在会自动降级到备用写法，两种都失败才提示。

### 许可、构建与文档

- 更新 [第三方来源与致谢](../../NOTICE.md)，区分 4.0 实际依赖、保留的移植与旧版参考，并统一可选模型缺失时的说明。
- README 新增[可复制给 Agent 的部署指令](../guide/advanced/agent-deploy.md)：从零检查依赖、构建并启动 Windows 后端和桌面端。不预设已有办公室，也不要求先接宿主或绑定会话。
- README 的快速开始按任务分流；[第一次协作](../guide/advanced/第一次协作.md)一页讲完启动隔离实例、登记测试成员、发送并读回第一条消息。绑定会话和自动唤醒留到首测通过之后。
- 补回 Rust 办公室的 Gmail 唤醒发信器：默认关闭，沿用旧 OAuth 配置和持久队列，自动退避重试，邮件不包含办公室正文。
- 拆分本机宿主使用指南和插件作者教程，新增 Dot 远程成员的独立教程：Google OAuth、收件事件与分段排错。

- 补齐社区文件、开发指引、首次协作与迁移清单；旧版资料明确标成历史。桌面锁文件改用 npm 官方包源，保留已锁版本和校验值。
- 修复消化与做梦的维护落库：应用成功才算完成，候选版本冲突整批回滚；消化写出新条目并留存原料。新会话的默认开场不自动回复外部平台消息。

- 更新插件标准包与 Codex、Antigravity、DSH 隔离模板，按 Rust 实现区分工具接入、会话绑定、反向唤醒和首轮注入的验收。

- 项目自有代码开源协议由 MIT 切换为 GNU GPLv3（`GPL-3.0-only`），同步更新 `LICENSE`、`package.json`、`rust/Cargo.toml`、`desktop/src-tauri/Cargo.toml`、`NOTICE.md` 与 `docs/design/distribution.md`。
- 清理 `desktop/package.json` 与 `desktop/package-lock.json` 中残留的开发机绝对路径依赖，并补齐 `tauri:build` 构建脚本。
- README 恢复为项目介绍、功能、架构、安装、模型与接入的顺序；版本变化集中在本文件。
- 补清楚做梦与消化、交接读取范围、内置开场白、空闲收尾、本机插件与远程成员的区别，并给出部署、接入协议与分发检查入口。

### 关闭行为、图谱边数与界面细节

- **「关闭窗口最小化到托盘」开关真正生效**：设置页这个开关原先只是界面上的摆设 —— 关掉它再点关闭，窗口照样只是隐藏到托盘，重启后开关还会自己跳回开启。现在关掉后点关闭会真的关掉窗口（托盘图标仍在，点一下能叫回来），设置也会记住。
- **B 站开关现在真的能存上了**：设置页的 B 站开关原先显示的「私信看守 / 字幕与视频读取 / 对外回复与评论」跟后端配置对不上，点哪个都存不进去（界面会提示「未落盘」）。现在改成后端实际控制的六项 —— 总开关、读私信、看视频、搜索视频、刷首页推荐、扫码登录，每项下面有一行说明；原先那个「对外回复与评论」后端还没有对应能力，先从界面上拿掉了。
- **更改数据根目录需要确认**：数据根目录一改，记忆库、办公室和控制面的数据位置整个换掉，界面会重新加载全部数据；原先改一个字符就直接生效。现在保存时会先弹出确认框，列出原路径和新路径，按 Esc 或点「取消」都不会改动。
- **3D 图谱连线不再糊成一片**：3D 视图原先把全部连线都画出来，节点多的时候透视下互相遮挡成一团；现在平时只画权重较高的那部分，选中或悬浮某个节点时它连的线仍然全部显示。
- **界面圆角统一**：菜单、导航、卡片、二维码等处的圆角原先有 9、11、13、14、16 像素五种写法，现在统一到设计规范里既有的几档，整体观感更一致（单处变化不超过 2 像素）。
- **托盘菜单点外面会自动收起**：右键托盘图标弹出的菜单，点菜单以外的区域或切到别的窗口时会自动关闭，不必再按一次 Esc。

### 工具目录按需取用

- **工具列表不再一次塞全**：记忆库、办公室、B 站、抖音等工具原先每一轮都把完整参数说明发给助手；现在常用的和「查工具用的工具」照常带完整参数，其余只给一句话和参数名，要用时再按名字查单个工具的完整说明。这套在服务端实现，三家宿主拿到的体积一致，不依赖任何宿主自己的折叠插件。以后新增工具不再抬高每轮的开销。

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

- [源码部署](../guide/advanced/deploy.md) · [隔离联调、迁移与回退](../guide/advanced/rust-integration.md) · [宿主接入](../guide/advanced/host-and-remote.md)。
- 后端有独立的阶段验收记录，不代表所有旧版边缘行为已对齐。当前 Tauri 配置暂不生成安装包。

## 仓库迁移与旧版更新记录

旧仓库曾误将不应公开分发的内容随源码推送到公开仓库。发现后，我们已将旧仓库转为私有。**当前的 `hyr980/unified-console-public` 是新建的公开仓库**，不是把旧仓库重新公开；这里只发布审核后可公开分发的内容，不导入旧仓库的 Git 提交历史。

以下是迁移前 Node.js / WPF 版本的更新记录，按日期整理。仅保留可以公开的功能与修复说明，不包含此前误公开的内容。这些条目描述的是当时的版本，不代表当前 Rust / Tauri 版的功能状态。

### 2026-12-06 · 旧版维护

- 办公室唤醒拆成「选谁」和「怎么投递」两步，对外行为不变。办公室提及和 B 站私信仍共用唤醒通道，B 站侧继续负责未读判断和组装通知。
- 控制面按实际使用的数据层定位目录，测试可用独立数据根。唤醒验收分为目标判断、反向投递和真实插件端到端验证。见[拆分说明](release-notes-2026-12-06.md)。

### 2026-12-05 · 旧版维护

- B 站日报遇到无效日期时拒绝写入；推荐条数优先取 `limit`，兼容旧版的 `count`；改善配置保存。
- 桌面端按启动和请求类型分别设置超时。DSH 由 B 站私信触发自动换会话时检查交接写入标记，手动新建不受影响。
- 宿主联调和脚本测试使用独立端口，本轮迁移默认在隔离环境验收。见[修复说明](release-notes-2026-12-05.md)。
- 新增本机受管的抖音后端及 `douyin_call` / `douyin_ops`，不影响办公室和记忆库；默认不打开对外写入和 AI 分身。WPF 增加扫码授权、登录状态检测、功能开关及作品和收藏查询。

### 2026-12-04 · 旧版维护

- 办公室补投复用原消息序号，不重复入账。
- Windows 停服时清理后端进程并检查端口是否释放。桌面配置写入失败会提示；配置损坏时保留原文件，不静默覆盖。
