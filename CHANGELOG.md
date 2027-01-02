# 更新日志

以下是面向使用者的主要变化。[下载已发布版本](https://github.com/hyr980/unified-console-public/releases/latest) · [详细历史日志](docs/releases/CHANGELOG-detailed.md) · [历代发布说明](docs/releases/README.md)

## Unreleased

- **R2 记忆库与服务**：新增 `console-memory-v2` 与 `console-memory-v2-service`（默认端口 `19411`），采用字符串展示 ID、独立本机桌面凭据与专用维护 profile（`--maint` 同事务提交提炼成果）；修复迁移原话工作区别名匹配（`transcript_search`）、自然降温 `long_term_cold` 不误判整库 ONNX 索引失效，以及 `memory_search` 接入 DirectML ONNX 1024 语义检索与 `limit`（1–20）范围对齐。
- **桌面端记忆页与图谱**：接入 R2 全库图谱缓存与三栏数据库浏览/编辑/版本恢复；2D/3D 图谱改为统一比例线性投影、保留原始轮廓与惯性动效；修复阅读弹窗与永久层双头栏套娃、顶部工作区筛选状态提示、短期记忆筛选卡合一、数据库页输入即滤、交接弹窗可读工作区名、维护弹窗扩宽及 3D 图谱提示文案。
- **宿主适配器与 MCP**：对齐 Antigravity 宿主 Hook 严格 `injectSteps` protojson 协议、`PreInvocation` 按 `invocationNum == 0` 防抖及在途唤醒承接；补齐 `memory_search` / `memory_get` / `memory_write` 完整 Schema 与回归测试。

## 0.6.3 · 2027-01-01

- **控制面与宿主**：收紧陌生网页请求来源校验，保留正常本机 Agent 唤醒及控制；强化服务启动失败与维护中停止保护。
- **办公室**：完善中断投递恢复、精确回执核验与去重；不重复唤醒结果不明的消息。
- **记忆库**：移除废弃 GitHub 云同步实现；快照恢复先校验并在失败时尝试回滚至恢复前安全快照，明确报告回滚失败。现有备份流程不受此项改变。
- **桌面端**：邮件唤醒配置脱敏读回并可靠保存，保留未修改的凭据；防止错误实例写入与部分保存误报，终端执行增加超时及输出上限。
- **Git 与媒体**：内部鉴权与常用写操作互斥、字面文件路径、媒体与外部资源处理边界等稳定性修复。

- **稳定性与安全**：统一关键后端锁错误处理，限制日志大小与保留份数，办公室实时流改用短时单次请求头票据，旧查询方式仍兼容并在服务入口脱敏。
- **桌面端**：关闭全局 Tauri API，改用受控官方接口；主窗口和托盘插件权限分离，保留动态本地端口配置。
- **代码维护**：按职责拆分客户端、办公室、Git 与记忆库大型前端模块，保留公开导出、界面及交互；安装包清单稳定排序。

[完整使用手册](docs/guide/README.md) · [详细发布说明](docs/releases/release-notes-0.6.3.md)

## 0.6.2 · 2026-12-31

- **Git** 在本地仓库列表和提交面板直接预览、确认推送。重排 GitHub 仓库详情，合并锁定操作条，优化卡片概览的滚动和缩放。
- **办公室** 在 @ 列表显示成员头像，调整发送者信息对齐与输入框提示位置。
- **桌面端** 区分鼠标点击与键盘焦点提示，统一 Git 卡片样式与动效。

[完整使用手册](docs/guide/README.md) · [详细发布说明](docs/releases/release-notes-0.6.2.md)

## 0.6.1 · 2026-12-31

- **Gemini 确认卡**：修复多张并行、连续授权时的卡片去重与 draftApproval 类型识别；按明确且唯一的允许文案选择单次许可，不依赖固定按钮数量，禁止永久授权、未知或歧义卡片。

- **宿主适配器**：Codex 与 Antigravity 运行时迁入统一 Rust v2 入口；旧 Node 宿主归档，不再安装或回退。DSH 内置插件不受影响；配置安装脚本仍需 Node。
- **办公室**：增加 Dot 实验性直连身份认领、只读回执核对及有限邮件兜底；远程成员卡显示直连标识，移除重复邮件配置快捷入口。直连先到的端到端验收仍待完成，不宣称稳定可用。
- **接入手册**：更新通用 L1/L2/L3 模板、安装升级和隔离验收流程。

- **接口契约**：修正办公室 mentions / replyPolicy、远程 schema 错误码与接入文档漂移，统一宿主接入说明。

[完整使用手册](docs/guide/README.md) · [详细发布说明](docs/releases/release-notes-0.6.1.md)

## 0.6.0 · 2026-12-30

- **Git 工作台重构**：本地与远端仓库按最近提交时间降序排列；新增仓库总览和滚轮、点击聚焦动画，保留可缩放真实提交 DAG。仓库导航可收拢，窄窗使用抽屉；节点单击快捷操作、双击查看 Diff、Shift 双选比较。
- **Git 提交与同步安全**：区分暂存和未暂存改动，部分提交使用已选暂存内容和独立索引，保留未选改动；处理重命名/复制，检测陈旧预览与冲突/进行中的操作。按配置的 upstream 计算领先落后，拉取与获取同步标签。
- **办公室**：本地绑定已核实未登记的会话时可登记后重试一次，保留原会话 CAS 换绑条件。

- **B 站与抖音视频**。新增 `video_storyboard`，可按全片或指定时间段生成带时间戳的分镜图。`video_watch` 默认将多帧拼为一张图，传 `composite: false` 可逐帧返回。修复 `video_seek` 跳转脚本的语法错误，并按录制时长延长 `video_clip` 的等待时间。
- **媒体值守**。作品页仅在确认作者为当前账号后采集评论，补齐抖音 `commentInfo` 中的评论 ID 读取。网页版 Gemini 唤醒进入桥接队列后保留任务分派，成员仍可查询待办。

[完整使用手册](docs/guide/README.md) · [详细发布说明](docs/releases/release-notes-0.6.0.md)

## 0.5.0 · 2026-12-30

- **办公室 v2 与 MCP 单轨收口**：按工作区目录组织房间、成员会话槽、定向 `@` 唤醒与交接，旧账本归档只读（`archive_read`）；办公室统一走 `office_call`，彻底移除旧版 `office_send` / `office_send_image` / `office_members` / `office_tools`。本地 `console_bind_session(purpose:"office")` 直接原子绑定或换绑房间槽位（换绑需显式 `expectedOldSession`）。补齐 7 个折叠扩展记忆工具与控制台目录工具的完整 `inputSchema`。
- **Codex 官方 `codex queue` CLI 唤醒**：Codex 唤醒彻底切换为官方 `codex queue --thread <sessionId> --message <text>` CLI，移除旧版 `app-server-proxy` 门禁与桌面代理依赖，支持异步同 `deliveryId` 并发去重并保留持久去重与只读历史回查；安装器脚本同步去除代理安装并修正 `MEDIA_PORT` 注入。
- **Git Worktree 与 `gh` 非交互推送**：支持已登记仓库的 Worktree 列表、创建与移除（保留未提交改动保护与本地署名归属）；`console-git` 改用 `gh` 凭据助手执行非交互 GitHub HTTPS 推拉操作。
- **桌面端交互与开屏进度打磨**：统一本地成员绑定弹窗并支持三端零会话工作区发现；跨页保留当前选中房间；开屏两条光束将核心服务启动（72%）与首屏数据加载（28%）纳入真实进度并修复办公室顶部胶囊提前显现的问题；桌面端远程 MCP 离线目录与配置自动清洗历史 `uc.bili` / `uc.douyin` 及旧 `office_*` 残留。
- **远程唤醒与 Web Gemini 确认卡**：V2 通知编号独立于旧账本序号，邮件元数据补充 `roomId` / `fromSession` / `replyPolicy`（不含聊天正文），真实读取/回复自动收敛在途回执；内嵌 Web Gemini 工具栏提供单一默认关闭的「自动允许」开关，仅处理可识别的单次许可卡并忽略已决历史卡。
- **精简内置开场与文档对齐**：压缩内置开场规则为直接干活优先（不占 8000 字动态记忆预算），全仓文档与宿主接入说明对齐 Office v2、新版 MCP 与统一媒体模块。

[完整使用手册](docs/guide/README.md) · [详细发布说明](docs/releases/release-notes-0.5.0.md)

## 0.4.0 · 2026-12-28

- **Web Gemini 桥接与媒体值守唤醒**：Web Gemini 专用 MCP 增加原生附件续接（图片 / 短音视频）与 Office / 媒体值守桥接唤醒（支持 `office:` 与 `media:` 事件前缀），内置浏览器可切换邮件与桥接；修复 `media_wake` 中 `data_root` 路径多跳一层 `.parent()` 导致桥接模式未命中的问题。图片与片段仅内存短时投递，无离线补投，其他成员/宿主路由不变。
- **双平台媒体入站、P2 值守与实机适配**：
  - **B 站**：`inbound.js` 新增全局只读 `get_sessions` / `msgfeed/reply` 8 秒轮询（停在首页也可发现新私信与回复），新增 `parseJsonBigIds()` 无损保留 19 位 int64 消息 ID；`outbound.js` 兼容倒序 `_MessageList_`（`column-reverse` / `BigInt` 比较首尾 `data-msg-key`）。
  - **抖音**：新增零风控官方 Frontier WebSocket 只读旁听器（`douyin_ws_tap.js`，刷视频/停首页可收，内置轻量 `BigInt` Protobuf 解码与原生 `DecompressionStream('gzip')` 解压，16 KB 正文上限、不新建连接不发包不改帧）；`inbound.js` 补充 `RENDER_DATA` 数字 `selfUid` 提取并在 `selfUid` 未知时跳过 WS 记录避免误判方向；`outbound.js` / `inbound.js` 放行真实网页版 `aweType=700` 普通文本私信、支持 `BigInt(serverId)` 选取最新消息，并支持 `dm_read` 优先直读 WS 旁听缓冲。
  - **通用修复**：`inbound.rs` 新增 `de_ts_ms` / `de_opt_ts_ms` 兼容 WebView2 回传的整值浮点数时间戳；`config.rs` 持久化 `confirmedAccount`，重启后同账号自动恢复确认态（换号仍需重新确认）；短链导航白名单补充 `v.douyin.com`、`b23.tv`。
- **视频理解与可选本地语音转写**：分段观看迁入后端 MCP `media_call(op="video_watch")`，新增内存焚毁式原生音视频片段捕获 `media_call(op="video_clip")`；新增独立可选本地 ASR 组件（SenseVoice Small INT8 + `sherpa-onnx`），在桌面端「设置」提供环境检测、一键安装与卸载。
- **桌面端媒体工作台重构**：重构媒体账号、监听与值守面板（新增 `MediaWorkspace`、`MediaBrowser`、`MediaOwners`、`MediaStudio`、`UcGlassSelect`），清理已废弃的 `ImagePassthroughPanel` 与后端 `image_passthrough` 模块。

## 0.3.5 · 2026-12-26

- 新增内嵌网页下载记录：安全文件名与去重、下载状态反馈、打开下载目录/定位文件；仅常见媒体与文档可直接打开，清空记录不删除文件。
- Antigravity 唤醒与新会话选择：核验实际可达 hub，优先父进程、同用户进程和近期描述文件，减少 PID 复用或旧端口造成的唤醒失败。
- 内嵌浏览器：修复打开下载记录浮层时整个网页透明的问题，Windows 上保持网页原尺寸与显示，仅为悬浮菜单保留局部遮挡区域。
- 记忆维护：每批提炼独立审查个人情景、事件及草稿；新增严格授权的历史情景专项复核，保留原话检查点和普通记忆，防止重复或跨成员补录。详见 [后台维护任务](docs/后台维护任务.md)。

<a id="0.3.4"></a>

## 0.3.4 · 2026-12-26

- 安全加固远程 MCP：OAuth 客户端移除或权限变更后拒绝陈旧授权；授权确认与换取令牌复查网关及权限；JSON-RPC 批处理最多 64 项。外部 Stdio 过滤网关敏感环境变量、限制消息体并校验子进程托管；回环 HTTP 禁止重定向。
- 强化隧道与本机服务：探测限时、校验端口和路径，串行保存路由与 OAuth 配置；用量写入无有效凭据时拒绝，宿主优先读取控制面凭据。
- 数据库管理和历史恢复的阻塞操作移出异步执行线程，快照校验改流式读取，失败返回可恢复信息；修复界面加载与探测状态收尾。

[详细发布说明](docs/releases/release-notes-0.3.4.md)

<a id="0.3.2"></a>

## 0.3.2 · 2026-12-26

- **模块化远程 MCP 聚合网关与懒加载折叠**：将「公网隧道」页面主次重构为左侧主区 **MCP 聚合网关** + 右侧紧凑 **路由规则**；内置能力拆分为 `uc.console`、`uc.memory`、`uc.office`、`uc.maint`、`uc.git`、`uc.bili`、`uc.douyin`按模块与逐工具勾选，支持 `uc.git`/`uc.bili`/`uc.douyin` 只读/读写切换；支持挂载自定义外部 Stdio 子进程（Windows Job Object 托管）与本机回环 HTTP（自动绕过系统代理）MCP、粘贴标准 `mcpServers` JSON 一键导入与一键探测工具；支持每模块 `常驻 / 折叠` 懒加载（折叠模块统一收进受全部门禁保护的 `hub_tools` 元入口）；顶栏支持按办公室成员卡选择调用身份，「令牌与授权」页支持一键复制本机审批码及按令牌/OAuth 客户端分配模块白名单；点「应用并封装」零中断热重载。
- **网页版 Gemini 真实 OAuth 2.1 联调修复**：移除 OAuth 同意页中拦截多跳回调重定向链的 `form-action`（保留 `default-src 'none'`、`frame-ancestors 'none'` 与 `X-Frame-Options: DENY`），审批码输错不再提前消耗 `nonce`；`/oauth/token` 兼容 `Authorization: Basic` 与表单 `client_id`；补齐 `memory_list`/`memory_edit`/`pool_search`/`pool_write` 等内置工具完整 schema；外网实测网页版 Gemini 授权、成员身份与工具调用全链路通过。
- **记忆库数据库管理、在线快照与单条版本回滚**：记忆库新增「数据库」面板（原生玻璃组件与无废话极简交互），支持多库动态发现与体检（`integrity_check` / WAL checkpoint / `VACUUM` / `ANALYZE`）、`VACUUM INTO` 在线一致性快照与带 SHA-256 校验和恢复前热备的在线还原、默认试算（`dryRun: true`）的表/日志/旧残留清理，以及 `item_history` 单条记忆版本历史与一键回滚（支持还原静态合并来源）。
- **手册整合与第三方致谢清理**：将分散的用户指南整合为单一 [完整使用手册](docs/guide/README.md)；更新网页版 Gemini 与本机 Dot 维护接入教程并补充实测边界说明；全面清理 `NOTICE.md` 中的历史旧称呼与失效路径，逐项对齐当前锁文件与代码。

[完整使用手册](docs/guide/README.md) · [详细发布说明](docs/releases/release-notes-0.3.2.md)

<a id="0.3.1"></a>

## 0.3.1 · 2026-12-26

- **远程 MCP 与 OAuth 2.1 安全加固**：OAuth 同意页新增本机审批码校验（`<dataRoot>/remote-mcp/owner-consent.key`）与点击劫持防护，维护客户端白名单默认 fail-closed；`memory_call`/`office_call` 启用严格子工具白名单；`refresh_token` 强制校验 `client_id`、启用重放检测（自动吊销该客户端全部令牌）并在刷新时复验白名单；`tokens.json` 跨进程操作统一加 OS 排他文件锁与 Windows DACL 权限收紧，内存令牌与注册速率均有界。
- **公网隧道来源绑定与生命周期加固**：`X-UC-Proxy-Secret` 运行期共享密钥严格仅注入 UC 监管的标准 MCP 网关精确回环目标（默认 fail-closed、响应与重定向头强制剥离、控制端未确认清空时拒绝替换或强制隔离隧道）；`uc-tsnet` 新增同 `state-dir` 非阻塞 OS 排他锁防止孤儿/多实例竞争，热重载采用原子替换并串行化，控制令牌改环境变量传参且空令牌 fail-closed，封锁全部内部服务与自身控制端口；桌面端校验 Windows Job Object 绑定结果并实现异步有界脱敏 `stderr` 消费与完整退出清理。
- **内嵌浏览器、桌面安全与用量边界修复**：移除主壳 `script-src 'unsafe-inline'`；Windows 浏览器前进/后退改用原生 `ICoreWebView2::GoBack()`/`GoForward()`，并从原生 `SourceChanged`/`HistoryChanged` 与页面加载事件实时同步外层地址栏真实 URL 及前进/后退可用态（保护编辑态、过滤旧实例事件，真实导航到 `about:blank`/非 HTTP/未知源时清除旧 HTTP 来源且不写入历史，外部打开仅用已提交 HTTP(S) 网址）；修复托盘恢复隐藏、异步遮挡、代理切换脏状态与历史并发清空复活；`/api/usage` 与 `/api/context` 补写鉴权、写锁、7 天严格剪裁、512 上限与真日历日期校验，修复时区与热力图/上下文环跨会话串用；宿主子代理检测新增 `SQLITE_BUSY` 安全未知态保护与完整钩子覆盖。
- **静态记忆维护、许可与打包门槛**：解除静态分类/合并硬编码 `"dot"` 身份限制并补齐 `/pending` 与重分类活动任务保护（保持零改表结构）；补齐 `tauri-plugin-single-instance 2.5.5` 随包许可与 `NOTICE.md` 声明；修正 `0.3.0` 发布说明断链；安装打包卡口升级为强制源码编译与源码指纹/产物哈希新鲜度核验。

[接入指南](docs/guide/advanced/web-gemini-and-tunnel.md) · [详细发布说明](docs/releases/release-notes-0.3.1.md)

<a id="0.3.0"></a>

## 0.3.0 · 2026-12-25

- 新增独立 WebView2 内嵌浏览器，支持按需配置代理及独立登录状态。
- 新增内置 Tailscale tsnet 通用公网隧道，允许按规则转发自定义本地 MCP；公网暴露默认关闭，带急停及鉴权。UC 标准远程 MCP 与维护网关已补齐启停、探活、OAuth 长短路径兼容、每客户端维护 scope 与专用身份校验，并通过隔离端到端测试；实际外部宿主首次接入需按指南验证。
- 新增本地宿主原生日志离线用量统计、累计 Token、日期热力图和上下文仪表；第三方宿主可依接入契约上报。修复在线远程成员被误判为本地的问题。
- 后端状态菜单加入独立公网隧道状态与启停联动；运行中的独立服务新增单独停止按钮，保留重启和单独启动。全部拉起不会自动开放公网，活动记忆维护受停止保护。
- 补充网页版 Gemini 接入和更换指定维护者教程、第三方许可清单；内嵌网页的精确依赖版本及现有许可已归档，保留来源和缺失原文的说明；安装包版本一致性及随包许可已核对；实际外部宿主首次接入仍需按指南验证。

[接入指南](docs/guide/advanced/web-gemini-and-tunnel.md) · [详细发布说明](docs/releases/release-notes-0.3.0.md)

<a id="0.2.1"></a>
## 0.2.1 · 2026-12-25

- 支持成员私有情景草稿，由原话提炼维护整理，草稿不参与正式召回，不自动共享。
- 向量模型可配置，支持 DirectML GPU 加速和安全的跨模型原子索引迁移；默认仍兼容量化小模型与 CPU。
- 升级静态记忆维护链路：指定维护者可正式登记类目、批量调整分类与同范围原子合并，默认预览并带版本锁与事务保护。
- 被动召回新增进展类查询的近期活动通道，修正宿主触发时机，并在子 Agent 会话中自动跳过 UC 提示词注入。
- 加固应用内更新器（安装包流式 SHA-256 校验与扩展名白名单）及记忆迁移边界防护。
- 重新整理文档，区分用户指南、技术设计、发布历史和旧资料。

[完整发布说明](docs/releases/release-notes-0.2.1.md)

<a id="0.2.0"></a>
## 0.2.0 · 2026-12-24

- 主动与被动记忆召回采用统一核心，引入个人情景与事件关联。
- 桌面端新增情景页、成员筛选和被动召回开关。
- 改进办公室输入、发送、维护列表和应用内更新体验。

[完整发布说明](docs/releases/release-notes-0.2.0.md)

<a id="0.1.7"></a>
## 0.1.7 · 2026-12-23

- 原话采集与整理分离，后台提炼、消化、做梦集中由指定维护者（如 Dot）执行。
- 支持原话检索、来源追踪、去重、纠正与任务一致性校验。
- 保留正常办公室、会话交接与宿主工作能力；新安装默认不采集原话。

[完整发布说明](docs/releases/release-notes-0.1.7.md)

## 0.1.x 历史版本

| 版本 | 主要变化 |
| --- | --- |
| <a id="0.1.6"></a>[0.1.6](docs/releases/release-notes-0.1.6.md) | 修复任务派发默认接收人。 |
| <a id="0.1.5"></a>[0.1.5](docs/releases/release-notes-0.1.5.md) | 加强办公室、记忆、交接及 Git 稳定性。 |
| <a id="0.1.4"></a>[0.1.4](docs/releases/release-notes-0.1.4.md) | Codex 会话唤醒与宿主接入改进。 |
| [0.1.3](docs/releases/release-notes-0.1.3.md) | 版本修复与接入改进，见发布说明。 |
| <a id="0.1.2"></a>[0.1.2](docs/releases/release-notes-0.1.2.md) | 多远程成员通知、记忆维护闭环及修复。 |
| <a id="0.1.1"></a>[0.1.1](docs/releases/release-notes-0.1.1.md) | 早期安装版改进，见发布说明。 |
| <a id="0.1.0"></a>[0.1.0](docs/releases/release-notes-0.1.0.md) | 首个公开安装预览版。 |

更早的迁移、逐日开发记录及所有技术细节见[详细历史日志](docs/releases/CHANGELOG-detailed.md)。
<a id="unreleased-2026-12-18"></a>
<a id="unreleased-2026-12-16"></a>
<a id="unreleased-2026-12-17"></a>
<a id="unreleased-2026-12-15"></a>
<a id="unreleased-2026-12-14"></a>
<a id="未发布"></a>
