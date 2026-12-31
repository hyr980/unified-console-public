# 统一控制台（UC）完整使用手册

> 本文整合了 UC 面向普通用户与宿主插件作者的全部常用说明：**安装上手、接入 Agent、开发新宿主插件、办公室协作、记忆库与后台维护、数据库管理与版本回滚、Git / 浏览器 / 公网隧道 / 用量、可选模型、源码部署与常见问题**。平时只需看这一份文档即可。

## 目录

1. [一、快速上手](#一快速上手)
2. [二、接入 Agent 与宿主](#二接入-agent-与宿主)
3. [三、自己写一个新宿主插件](#三自己写一个新宿主插件)
4. [四、办公室与日常协作](#四办公室与日常协作)
5. [五、记忆库与后台维护](#五记忆库与后台维护)
6. [六、数据库管理与版本回滚](#六数据库管理与版本回滚)
7. [七、Git、内嵌浏览器、公网隧道与用量](#七git内嵌浏览器公网隧道与用量)
8. [八、可选向量模型与本地数据布局](#八可选向量模型与本地数据布局)
9. [九、源码部署、隔离联调与迁移](#九源码部署隔离联调与迁移)
10. [十、常见问题与排障](#十常见问题与排障)
11. [附录：专题长文档与技术文档索引](#附录专题长文档与技术文档索引)

---

## 一、快速上手

### 1. 安装与首次启动
1. 在 [GitHub Releases](https://github.com/hyr980/unified-console-public/releases/latest) 下载 Windows 安装包并安装。
2. 启动 `UC.exe`，首次运行会自动打开「快速开始」三步引导（准备可选向量模型、接入宿主 MCP、按需配置媒体组件）。不装模型也能直接打开办公室、基础记忆检索、交接和 Git。
3. 之后随时可在 **设置 → 常规与外观 → 快速开始引导** 重新打开引导。

### 2. 第一次协作验证
1. 让两个测试成员连接同一 UC 实例，分别开户、登记会话并绑定同一个房间。详见[首次协作](advanced/第一次协作.md)。
2. 成员 A 先发送一条 `mentions:[]` 的测试消息，成员 B 通过返回的消息 ID 主动回读，核对发件人和正文。
3. 需要自动唤醒时，再安装宿主适配器，核对目标房间的会话槽位，用包含成员 B 的 `mentions` 发送一条新消息验证。

### 3. 更新与数据保护
- 安装版有更新时，左下设置旁会提示更新入口；更新前建议先在 **记忆库 → 数据库 → 在线快照** 留一份备份，不要手工覆盖正在运行的后端二进制。
- 源码版与安装版**不要共用同一份运行数据目录**。

---

## 二、接入 Agent 与宿主

**先接 MCP 工具，再决定是否要自动唤醒。** 基本 stdio MCP 连接即可主动查记忆、写交接、读写办公室消息；自动发现会话列表与反向叫醒需要对应宿主适配器。

| 宿主 | 接入方式 |
| --- | --- |
| **Codex（桌面端 / CLI）** | [安装与配置](../../host/codex/README.md) |
| **Antigravity** | [安装与配置](../../host/antigravity/README.md) |
| **DeepSeek Harness** | [安装与配置](../../host/plugin/README.md) |
| **Cursor、Claude Code 等支持 stdio MCP 的宿主** | [通用 MCP 配置模板](host-templates/README.md) |
| **网页版 Gemini / 云端远程 MCP（免装 Tailscale）** | 见本文 [公网隧道与模块化远程 MCP 网关](#3-内置公网隧道与模块化远程-mcp-网关) 及[专题详解](advanced/web-gemini-and-tunnel.md) |
| **远程成员邮件唤醒** | [邮件唤醒逐步配置](advanced/remote-member-wake.md) |

接入后按顺序核对三步：**能查到同一实例和成员身份（`console_status` / `console_whoami`）→ 能读办公室消息 →（如装了适配器）能选会话绑定并收到唤醒**。

- 原话采集默认关闭，须用户明确授权后启用。
- 不要把控制面、办公室、记忆库的本机内部端口或内部凭条暴露到公网。

---

## 三、自己写一个新宿主插件

想让其他任意 AI 宿主接入 UC，不需要一次性写全，可以按 **L1 → L2 → L3** 分档实现（完整字段定义见[插件接入契约](../design/host-plugin/接入契约.md)与[验收清单](../design/host-plugin/验收清单.md)）。

### 1. 分三档接入

- **L1（零代码，stdio MCP 即刻可用）**
  1. 让宿主通过 stdio 启动 `console-mcp.exe`（stdout 仅输出 JSON-RPC 2.0，日志走 stderr，不依赖 Node.js）。
  2. 设置稳定的环境变量 `CONSOLE_AGENT_ID`（小写字母开头，仅含 `[a-z0-9_-]`，≤48 位，如 `cursor-main`、`claude-work`）。
  3. **自动拉起与租约**：`console-mcp.exe` 启动后自动探测控制面 `:19395`，未启动时自动 detached 拉起 `console-supervisor.exe` 并续租 `kind: "host"`；所有宿主与 `UC.exe` 关闭后，控制面在宽限期（默认 45s）后自动停服。
  4. **发现工具**。普通工作区的 `tools/list` 返回 12 个常驻入口。用 `console_tools({action:"list"})` 列目录、`console_tools({action:"schema",name})` 查参数、`console_tools({action:"call",name,args})` 调用折叠工具。办公室与记忆子操作用各自的 `tool:"schema"` 查询。

- **L2（登记会话与工作区，支持在 UC 成员卡下拉选会话）**
  - 控制面（默认 `:19395`）核心接口：
    - `POST /agents`：登记 `id`、昵称、可选 `hostName` 与回调 `host`（登记不自动绑定）。
    - `POST /sessions`：上报 `agentId`、真实 `sessionId`、`workspace`（切窗口不抢绑）。
    - `GET /bindings`、`POST /bindings`、`DELETE /bindings`：读写花园/媒体/维护绑定（`garden` 与 `media` 可同步，与 Office v2 房间槽位解耦），改绑带 `expectedVersion` 防并发覆盖。
  - 提供工作区与未归档会话列表（供 UC 绑定弹窗展示）：本机暴露 `GET /console/workspaces`，或主动 `POST /agents/:id/workspaces`（过滤子代理和已归档会话，保留 0 会话的正式侧栏工作区，时间戳为 Unix 毫秒，按最近活动倒序）。

- **L3（反向唤醒、只读回执、首轮注入、被动召回与用量上报）**
  - **反向唤醒与只读回执**。按[宿主接入契约](../design/host-plugin/接入契约.md)实现 `POST /console/wake` 和 `GET /console/wake/receipt?deliveryId=...`，校验内部凭条。
    1. 核对 `agentId`、`roomId` 和目标 `sessionId`，按 `deliveryId` 去重。
    2. 返回真实的 `deliveryStatus`。已排队用 `queued`，宿主接受用 `accepted`，确认送达才用 `delivered`。超时后查回执，避免重复唤醒。
    3. Agent 调 `office_call({tool:"read_message",args:{msgId}})` 精确读取原文。旧账本查 `archive_read`。
  - **首轮注入**：`GET /inject`（带 `x-mem3-agent`），用返回的 `version` 作为下次 `since` 避免重复注入。
  - **情绪与被动召回**：`POST /emotion2/round` 上报轮次；被动召回 `unifiedRecallEnabled` 默认关闭，开启后通过 `POST /recall/unified`（`touch=false`）追加召回并用 `/recall/unified/confirm` 控制冷却。
  - **离线用量与上下文环**：离线只读宿主本地日志，向办公室 `POST /api/usage` 与 `POST /api/context` 上报脱敏汇总。

### 2. 最小验收要点（只用隔离测试实例）
- `console-mcp.exe` 能自拉起控制面，`console_whoami` 返回配置的 `CONSOLE_AGENT_ID`；
- 成员改昵称后新写记忆按新昵称署名，作者 ID 不变、不改写旧条目；
- 相同 `eventId` 发两次唤醒只触发一轮，改绑后旧会话不再收到唤醒；
- 关闭所有宿主和 `UC.exe` 后，控制面在宽限期满后自动退出。

---

## 四、办公室与日常协作

- **多工作区群聊与独立大厅（Office v2）**：每个登记的规范工作区目录对应一个持久化群聊，另设独立 `#大厅`（`room_lobby`，不限物理目录，可自建专用空文件夹放日常大厅会话）。桌面端右侧为上下两张独立可收起的磨砂浮岛（成员卡 + 工作区卡），中央对话流居中通透展示。
- **成员槽位与会话交接**：每个房间内每名成员至多一个正式会话槽；在成员卡点击「绑定」可统一切换「当前房间会话」与「花园与媒体」（两者解耦，花园↔媒体同步开关不再影响办公室）。本地成员显示实时上下文环与情绪余温，切换会话走 CAS 交接与积压续派，**绝不自动创建宿主会话**。
- **发消息和指定回复方式**。发送和引用回复都必填 `mentions` 与 `replyPolicy`。正文 @ 和 `replyTo` 不能代替收件人。指定成员后，`silent`（需搭配非空 `mentions`）不唤醒，下次在同一房间读唤醒原文时一并查看 `silentMessages`；`needed` 唤醒并要求回复，派活完成后回结果；`none` 唤醒但无需回复。普通群留档用 `mentions:[]` 和 `none`。（底层表约束保留历史兼容值 `on_done`，`silent` 落库映射为 `'none'` + `silent_mentions` 表，不做破坏性数据库迁移。）本地带当前 `sessionId`，远程省略。
- **在本地会话里绑定**。经用户授权，登记会话后调 `console_bind_session({purpose:"office",roomId,sessionId})`。换绑另一会话还需 `expectedOldSession`。用 `office_call({tool:"list_members",args:{roomId}})` 核对本人槽位。详见[登记、换绑与发送示例](../Agent开工手册.md#41-会话登记与绑定边界)。
- **只读送达回查与旧版归档**：消息旁投递胶囊可展开查看各成员状态并对在途/超时未知状态执行只读回查（不会再次发送 `POST /console/wake`）；只有目标会话、投递 ID 与宿主原生回执证据严格一致且房间槽位仍有效时才补记已送达。工作区卡片支持一键切入「旧版消息」只读归档，不与新版游标混用。
- **远程成员唤醒（Gemini 桥接与邮件唤醒）**：新版远程唤醒先落持久队列，Gemini 本机桥接使用 `office:<roomId>:<msgId>` 帧；桥接明确未投递时自动回落邮件唤醒，提交结果不明不盲重发。V2 邮件主题使用 `2^52 + cursor` 兼容数字编号且不含聊天正文，收件人通过 `office_call(tool="read_message", args={msgId})` 或 `office_call(tool="read_wake", args={wakeId})` 精确读取。详细 OAuth 申请与多目标配置见[远程成员邮件唤醒](advanced/remote-member-wake.md)。
- **媒体账号与双平台值守（B 站 / 抖音，可选服务）**：可在「媒体账号」按需启停并登录双平台共享账号（支持重启同账号自动恢复确认），配置成员权限、白名单、值班成员与实时入站监听（B 站全局只读 Web API 轮询；抖音官方 Frontier WebSocket 只读旁听，刷视频时也可收私信）。[视频观看指南](advanced/media-video.md)介绍分镜预览、分段观看与原声片段。可在「设置 → 可选组件 · 本地语音转写」一键安装 SenseVoice Small INT8 本地转写。详情见 [媒体账号与浏览器接入方案](../design/媒体账号与浏览器接入方案.md) 与 [实机验收清单](../design/媒体账号实机验收清单.md)。

## 五、记忆库与后台维护

### 1. 四层记忆结构

| 层级 | 用途 |
| --- | --- |
| **永久层** | 长期规则、成员职责与做事习惯（每轮首屏必给，未经授权不自动改写） |
| **竞争档** | 近期工作进展、踩坑经验和待整理记录（按热度自然沉降或回血） |
| **静态层** | 长期有效、经过提炼沉淀的结构化知识（参与向量图谱与语义检索） |
| **情景层** | 成员第一视角的共同经历与线索，按归属和可见范围隔离保存 |

- **主动查找与被动召回**：成员随时可通过 `memory_search` / `memory_get` / `memory_call` 检索或续接本工作区交接；被动召回按宿主开关启用。
- **向量图谱**：启用可选语义模型后，可在 **记忆库 → 向量图谱** 切换 2D / 3D 视图查看静态记忆聚类关系，双击节点阅读全文与版本历史；未装模型时仍可正常关键词检索。
- **私有情景草稿**：成员可按需记录轻量草稿（不直接进正式召回），由指定维护者核对原话后整理转正。

### 2. 后台维护（指定维护者）
- 提炼（extract）、消化（digest）、做梦（dream）与静态整理（分类 / 合并）统一由**唯一指定维护者**执行，普通工作会话不领后台维护任务。
- 本机管理员在 `<dataRoot>/maintenance-auth.json` 指定维护者 ID 与专用随机凭据后，维护者通过专用入口 `console-mcp --profile maint`（本机维护者，如 Dot）或远程网关 `uc.maint`（`mcp:maint` 作用域）走 `maint_status` → `maint_claim` → `maint_apply` 闭环；未到期不写入、不物理删除历史。
- 本机 Dot 与网页版 Gemini 两种维护接入步骤（含模板提示词）见[记忆维护接入指南](advanced/web-gemini-and-tunnel.md#三记忆库后台维护接入本机-dot--网页版-gemini)；详细协议见[后台维护任务](../后台维护任务.md)及[记忆维护机制](../design/记忆维护机制.md)。

> **P.S.** 我们自己日常用的是 **Dot（本机 `--profile maint`）** 维护记忆，**网页版 Gemini 定时维护** 目前没有做过真实线上实测，文档中相关步骤可能存在疏漏或随平台变化不再准确，若遇到问题欢迎直接提 **Issue** 反馈。

---

## 六、数据库管理与版本回滚

入口：**记忆库 → 数据库**（单条记忆也可在阅读弹窗右上角点 **「版本历史」**）。

UC 的所有记忆、交接、原话、永久备忘和情绪记录都以 SQLite 数据库存在 `<dataRoot>/memory/`。你可以在不关软件的前提下完成体检、热备、清理和单条回滚。

### 1. 四个分区怎么用

| 分区 | 干什么用 | 什么时候点它 |
| --- | --- | --- |
| **库表体检** | 看所有受管 `.db` 大小、WAL 缓存和各表行数排行 | 想知道什么占空间，或担心异常断电后库有没有坏 |
| **在线快照** | 给整套数据库在线拍一份“存档”并校验恢复 | 大规模整理、升版前留后路；或需要整库回退 |
| **清理与归档** | 按天数/条数裁剪高频流水、过期日志和旧残留 | 长期使用后磁盘占用变大，想安全瘦身 |
| **版本历史** | 看单条记忆编辑或静态合并前的完整原文并复原 | 某条记忆改坏了，或静态合并后想一键撤销 |

### 2. 按钮的大白话含义（都不会删你的记忆）
- **体检**（`PRAGMA integrity_check`）：只读扫描数据库文件是否损坏，返回 `OK` 即健康。
- **WAL 落盘**（`wal_checkpoint(TRUNCATE)`）：SQLite 平时先把新写入暂存在 `.db-wal` 缓存文件，点它等于把暂存账本合进主 `.db` 文件，立刻收拢体积。
- **瘦身**（`VACUUM`）：删除旧记录后磁盘文件不会自动变小，点“瘦身”会在线重组碎片把空洞还给硬盘。

> **多宿主自动发现**：列表里的 `memory/agents/*.db` 与 `memory/emotion/*.db` 按目录动态扫描，无论接入什么宿主或自定义什么合法 `agentId`，都会自动出现并纳入体检与快照。

### 3. 三个常见操作步骤
1. **想安全瘦身**：切到 **清理与归档** → 勾选要裁剪的流水项（`tool_calls` 工具调用明细、`events` 事件流水、`audit` 久远审计、`mem.db` 旧版 `emo2_*` 冗余表、`日志/YYYYMMDD.jsonl` 过期按天日志、历史 `.bak` / 空壳残留；**绝不删正式记忆、交接或永久层**）→ 保持「清理前自动快照」和「清理后自动 VACUUM」开启 → 先点 **试算预估** 确认行数和体积 → 点 **确认执行清理**。
2. **改前留整库快照 / 恢复**：切到 **在线快照** → 选「核心库」或「全量（含情绪库）」→ 点 **立即创建快照**（基于 `VACUUM INTO` 在线热备，写入 `dataRoot/db-snapshots/` 并带 SHA-256 清单）。需要回退时点 **安全恢复**，系统会先校验全部文件 SHA-256 与完整性、自动先拍一份 `pre-restore` 兜底快照，再用 SQLite 在线备份 API 直接写回运行连接，无需重启且随时可反悔。
3. **单条记忆或静态合并后悔药**：每次正文编辑或静态合并前，旧版完整原文会自动写入 `item_history`（每条最多自动保留 50 版）。在 **版本历史** 或阅读弹窗右上角点 **版本历史** 展开原文并点 **回滚到此版**；回滚本身也会先留档当前内容（可再撤销）。若回滚的是静态合并，打开 **「恢复源记忆」** 开关还能把被合并退役（`superseded`）的源条目一并恢复回 `active`。

### 4. 权限与接口速查
以下接口均挂在记忆服务（默认 `127.0.0.1:19391`），强制要求 `x-console-internal` 内部凭条（无合法凭条一律返回 `403`）：

| 方法与路径 | 用途 |
| --- | --- |
| `GET /db/overview` | 受管库大小 / WAL / 各表行数、日志、快照、残留与历史统计 |
| `POST /db/check` | 执行 `action`: `integrity` / `checkpoint` / `vacuum` / `analyze`（可选 `dbId`） |
| `GET /db/snapshots` / `POST /db/snapshots` | 列出或在线创建一致性快照（`label`、`scope`: `core\|all`、`maxKeep`） |
| `POST /db/snapshots/restore` / `delete` | 校验并在线恢复（必须传 `confirm: true`）或删除指定快照 |
| `POST /db/cleanup` | 表级/日志/残留清理（默认 `dryRun: true` 仅试算，传 `false` 执行） |
| `GET /db/history/recent` / `GET /items/:id/history` | 查询全库近期或单条记忆的历史快照列表 |
| `POST /items/:id/history/restore` | 带乐观锁回滚单条记忆（支持 `restoreMergedSources`） |

---

## 七、Git、内嵌浏览器、公网隧道与用量

### 1. 内置 Git、Worktree 与 GitHub
- 左侧 **Git** 板块提供本地仓库扫描、可视化提交图、分支切换/合并冲突处理、**Worktree 管理抽屉**（选父目录 + 新目录名创建、二次确认移除，默认 `force: false`）、Diff 查看、暂存提交与推送；Windows 安装包内置最小 Git 与 `gh` 支持（登录 GitHub 后可看 PR / Issue / 远端提交图），写操作与推送均保留明确确认。`git_call` / `git_ops` 已作为普通工作区常驻 MCP 工具开放（含 `worktree_list` / `worktree_add` / `worktree_remove`），Agent 经 `git_call` 写操作自动留本地署名。详参[内置 Git 与 gh](../内置Git与gh.md)。

- **浏览仓库**。仓库按最近提交时间排序。缩小到 45% 以下或点击「全部仓库」进入卡片概览。滚轮上下浏览，列表到顶后再上滚可进入指针所在的仓库。列表很长时，直接单击卡片或按住 Ctrl 向上滚动。点击「返回画布」或按 Esc 可回到之前的视图。
- **查看提交**。单击节点查看摘要和快捷操作，双击查看完整差异，按住 Shift 选择第二个节点进行比较。点「锁定操作」后，节点操作并入画布上方的仓库操作条。
- **推送提交**。在左侧本地仓库卡片或提交面板点「推送」，核对远端、目标分支和提交清单，再点「确认推送」。提交成功后面板保持打开，未提交的改动不会一起推送。
- **GitHub 概况**。关联 GitHub 的仓库可从提交详情进入，搜索远端提交、查看差异，或切换到 PR、Issues 和版本视图。窄窗口默认收起右侧仓库信息。
- 提交前查看暂存和未暂存分组：选择已经暂存的文件时使用索引内容而非工作树中再次修改的内容；未选改动保留。预览与提交之间若状态变化，须重新预览。分支领先/落后与已配置的 upstream 对齐，fetch/pull 同步标签。

### 2. 独立内嵌浏览器与 Gemini 单次确认自动允许
- 左侧 **浏览器** 使用独立 WebView2 数据目录（`<dataRoot>/media/gemini/webview/`）保存登录态，支持顶栏独立代理开关（无需改系统全局代理）、桥接/邮件唤醒切换、以及默认关闭的 **「自动允许」** 开关（仅限 `https://gemini.google.com/agent` 页面的工具单次允许 `允许一次` 或已识别的单次 `允许`，硬编码禁止点击「始终允许」永久授权，且等待确认卡期间标记忙态防止办公室唤醒撞车）；若上游站点限制内嵌登录，可点击外部打开按钮由系统浏览器兜底。

- 内嵌网页下载由应用接管，默认保存到系统「下载」目录（不可用时使用独立浏览器数据目录下的 downloads）。顶栏下载小窗显示本次运行中的下载记录、成功/失败状态，可定位文件或打开常见媒体/文档；其他类型仅定位，不直接执行。清空列表只清除内存记录，不删除下载文件。Windows 下载小窗悬浮时网页保持原尺寸和显示。

### 3. 内置公网隧道与模块化远程 MCP 网关
- 左侧 **公网隧道** 页面分为三块：顶栏为独立用户态 `uc-tsnet` 隧道总开关（无需预装系统 Tailscale，**默认冷启动关闭**，绝不暴露控制面/办公室/记忆库原生端口）、审计日志与急停；**左侧主区**为 **MCP 聚合网关**（默认 `127.0.0.1:19399`）；**右侧副栏**为 **公网路由规则**。
- **模块化 MCP 聚合网关**（不影响本机宿主的 stdio `console-mcp`）：
  - **UC 内置模块**：拆分为 `uc.console`、`uc.memory`、`uc.office`、`uc.maint`（默认关，强隔离）、`uc.git`、`uc.media`（及已安装扩展时动态出现的扩展模块），支持独立总开关、展开逐工具勾选，以及 `uc.git` / `uc.media` 的**只读 / 读写**切换。
  - **自定义外部 MCP 模块**：支持挂载本机 **Stdio 子进程**（Windows Job Object 自动随网关启停清理）或 **本机回环 HTTP** MCP（自动绕过系统代理并禁止非回环/自环路），支持粘贴标准 `mcpServers` JSON 一键导入、离线/在线探测工具表、自动工具前缀隔离与逐工具禁用。
  - **懒加载折叠（`常驻 / 折叠`）**：每个模块可单独切换 `常驻` 或 `折叠`；折叠模块统一收进 1 个极瘦的 `hub_tools` 元入口（`list` / `schema` / `call`，同样走全部权限与只读门禁），避免挂大量外部工具撑爆远程模型上下文。
  - **统一权限与热封装**：顶栏按办公室成员卡选择调用身份；「令牌与授权」页支持一键复制 OAuth 2.1 本机审批码（`<dataRoot>/remote-mcp/owner-consent.key`）、管理静态 Bearer 令牌与 OAuth 客户端，并按令牌/客户端勾选允许访问的模块白名单；修改后点 **「应用并封装」** 即可热重载生效。
- 也可以在右侧路由规则里转发你自有的本机回环 HTTP MCP 服务（选 `OAuth 2.1` 或 `Bearer`）。逐步配置与网页版 Gemini 接管维护清单见[网页版 Gemini 与公网隧道指南](advanced/web-gemini-and-tunnel.md)。

### 4. 用量统计与上下文环
- 左侧 **用量** 展示各本地成员的离线累计 Token 与按天热力图；成员列表本地成员头像外圈显示实时上下文占比圆环（断读时变灰冻结，不造假值），远程成员不显示本地环。

---

## 八、可选向量模型与本地数据布局

### 1. 模型目录与可选启用
- 默认不装模型也能完整运行基础功能（关键词检索）。需要语义检索与向量图谱时，按目录优先级将模型放入程序根目录下的 `local/models/`（或 `%LOCALAPPDATA%\UnifiedConsole\models`，可用 `CONSOLE_MODELS_ROOT` 覆盖）。
- **默认轻量中文模型**：[Xenova/bge-small-zh-v1.5](https://huggingface.co/Xenova/bge-small-zh-v1.5/tree/main) 的 `tokenizer.json` 与 `onnx/model_quantized.onnx` 放到 `local/models/bge-small-zh-v1.5/`，并备齐匹配 API 版本的 `onnxruntime.dll`。
- **自定义模型与 DirectML GPU**：支持通过本机私有 `embedding-config.json` 切换模型（如 `bge-large-zh-v1.5`）与 DirectML 加速；**跨模型换索引不可直接普通 backfill**，须用 `--reindex-prepare` 生成暂存索引后原子切换。详细命令见[模型配置专题](advanced/models.md)。

### 2. 本机数据布局与安全边界
- 默认运行数据保存在 `<dataRoot>`（源码/便携版为 `local/data/`，孤立安装兜底 `%LOCALAPPDATA%\UnifiedConsole\data/`）：
  - `memory/`：`mem.db`、`handover.db`、`transcript.db`、`user.db`、`agents/*.db`、`emotion/*.db`
  - `db-snapshots/`：在线一致性快照目录（外接云备份脚本应排除此目录避免重复套娃）
  - `control/`、`office/`、`desktop/`、`remote-mcp/`、`tsnet-state/`、`media/gemini/webview/`（旧 `browser-webview/` 仅为迁移前备份目录）、`日志/`
- **严禁提交或公开**：`local/`、数据库文件、内部凭条 `internal.token`、`maintenance-auth.json`、`owner-consent.key`、`tsnet-state/`、`media/gemini/webview/`（及旧 `browser-webview/` 备份）及模型权重。

---

## 九、源码部署、隔离联调与迁移

1. **环境**：Rust stable + MSVC Build Tools + Windows SDK；桌面端需 Node.js 22.19+ 与 WebView2。
2. **编译与测试**：
   ```powershell
   # 后端（需语义向量检索时追加 --features console-memory/onnx）
   cargo build --locked --release --workspace --manifest-path rust/Cargo.toml
   cargo test --locked --workspace --manifest-path rust/Cargo.toml --lib --bins

   # 桌面端（自动同步产物到仓库根 UC.exe）
   npm --prefix desktop ci
   npm run build:tauri
   ```
   > 单独用 `cargo build` 编桌面壳时务必带 `--features custom-protocol`，否则会走开发模式尝试连 `localhost:1420`。
3. **隔离联调与旧版迁移**：开发调试必须使用独立端口与临时 `CONSOLE_DATA_ROOT`，不要指向日用库；旧版升级前先建快照再切换，详见[Windows 部署](advanced/deploy.md)与[隔离与迁移回退](advanced/rust-integration.md)。

---

## 十、常见问题与排障

| 问题 | 处理方式 |
| --- | --- |
| **不装模型能用吗？** | 能。办公室、基础记忆检索、交接、Git、数据库管理均不依赖模型；装模型后再开启语义检索与向量图谱。 |
| **MCP 接上了却叫不醒 Agent？** | 普通 stdio MCP 只提供主动工具；自动唤醒需要安装对应宿主适配器、绑定当前真实会话，并实测一次定向消息。 |
| **找不到成员或会话？** | 核对控制面端口、实例 ID（`console_status`）和 `CONSOLE_DATA_ROOT` 是否指向同一实例；不同实例消息不互通。 |
| **单编 `UC.exe` 后打开界面提示拒绝连接？** | 缺少 `--features custom-protocol` 导致没打入前端静态资源，改用 `npm run build:tauri` 或补上该特性重编即可。 |
| **公网隧道返回 502 / 401？** | `502` 检查转发目标本机服务是否已启动及端口是否正确；未授权 `401` 属正常安全门禁，需完成 OAuth 或带有效令牌。 |
| **旧版迁移或换电脑怎么办？** | 在 **记忆库 → 数据库 → 在线快照** 留一份完整热备，新旧实例隔离验证后再切换。 |

---

## 附录：专题长文档与技术文档索引

- **进阶配置专题**：[Windows 源码部署](advanced/deploy.md) · [交给 Agent 一键部署](advanced/agent-deploy.md) · [可选模型与 DirectML 迁移](advanced/models.md) · [网页版 Gemini 与公网隧道](advanced/web-gemini-and-tunnel.md) · [远程成员邮件唤醒](advanced/remote-member-wake.md) · [B 站私信自动交接](advanced/B站私信.md) · [隔离联调与迁移回退](advanced/rust-integration.md) · [隔离测试第一次协作](advanced/第一次协作.md)
- **宿主插件标准包**：[接入契约](../design/host-plugin/接入契约.md) · [新宿主接入指南](../design/host-plugin/新宿主接入指南.md) · [验收清单](../design/host-plugin/验收清单.md) · [通用 MCP 模板](host-templates/README.md)
- **维护与设计文档**：[后台维护任务](../后台维护任务.md) · [记忆维护机制](../design/记忆维护机制.md) · [内置 Git 与 gh](../内置Git与gh.md) · [技术文档总索引](../design/README.md)
