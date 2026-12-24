# UC 0.2.0 · Windows x64

升级前请备份数据目录，退出旧版 UC，并在保存工作后让宿主重新连接。安装版与日用开发版必须使用各自明确的数据目录，不要让不同版本共写同一套库，也不要覆盖正在使用的开发目录。

## 统一记忆召回与情景索引

- **分层存储与统一召回核心（`console-memory`）**：
  - `mem.db` 新增 `event_anchors`、`event_links`、`episodic_items`、`episodic_vectors` 4 张表，支持轻量事件锚点与个人情景索引，个人情景独立于工作记忆热度、Digest 与 Dream。
  - 新增 `POST /recall/unified`（`touch=false`、工作记忆/情景双桶配额、硬阈值、按会话冷却与幂等确认）、`POST /recall/unified/confirm`、只读 `GET /recall/unified/status`、`GET /events` 与 `GET /episodic`；`/recall`、`/scoped-recall`、`/find` 底层统一接入该核心。
  - `RecallConfig` 接入 4 处动态成员与称呼泛词源，零个人或项目词硬编码；既有维护巡检附带冷门事件锚点休眠（`dormant`）与孤儿链接清理。
  - **静态层被动召回保护**：被动召回命中静态层时仅输出标题与 ID（提示按需调用 `memory_get(id=...)` 读全文），并强制语义分 `>= 0.65` 与表头词法匹配，杜绝长文正文硬塞或低相关度误触。
- **MCP 工具与跨成员可见性（`console-mcp`）**：
  - `memory_search` 与 `memory_get` 新增可选 `domain: "episodic"`、`owner`、`includeOthers` 参数（默认仅查本人，显式传参可查他人 `shared_read` 情景）。
  - 本机受信任桌面端携带内部令牌查询 `GET /episodic` 时，可查看全部成员的共享与私密情景；普通 Agent 调用仍严格执行 `private_only` 隔离。

## 三端被动召回钩子与宿主统一开关

- Codex、DSH、Antigravity 均接入 append-only 被动召回钩子（默认关闭，不改写系统提示词开头前缀），实际注入后通过 `/recall/unified/confirm` 记入冷却环；升级插件时保留已配置的 `unifiedRecallEnabled`。
- 新增 `recall-host-settings.json` 与后端配置接口，支持在桌面端记忆库页直接切换各宿主被动召回开关，未单独覆写时明确显示「跟随宿主」状态。
- **会话 ID 透传与热度记录（自 `0.1.7` 补录）**：
  - `9471ba7`：三端注入文本带上当前会话 ID，提示记忆工具填写 `session` 参数。
  - `f262bc0`：检索与读取时将 `session` 写入 `heat.last_seen_session`。

## 桌面端体验升级与应用内更新

| 模块 | 本版变化 |
| --- | --- |
| **应用内更新检查与安装** | 启动后静默检查 GitHub Releases（6 小时缓存），发现新版本时在左侧栏「设置」旁显示黄色「更新」胶囊与更新弹窗；支持直接下载安装包、向控制面发送停服信号释放文件锁后自动拉起安装器，不触碰 `local/data/`。 |
| **办公室输入框交互与动效** | 移除输入框焦点蓝色矩形框，仅保留闪烁光标；`textarea` 随行数自适应高度（`24px`–`220px`，超出后内部滚动）并增加 IME 组合态保护；发送消息即刻乐观上屏、清空输入框并平滑沉底，失败时自动回滚并恢复草稿。 |
| **记忆库「情景」标签页** | 新增第 4 个 `情景` 标签页，支持浏览情景条目与事件锚点；情景条目支持按成员胶囊筛选与 `全部 / 共享 / 私密` 切换，成员抽屉新增「看情景」快捷跳转。 |
| **维护面板与开关修复** | 修复记忆库被动召回开关在初始请求为 `null` 时卡死不可点的问题，补齐窗口聚焦刷新与操作反馈；修复 `#uc-maint-panel` 底部溢出、任务列表独立滚动、`extract` 汉化为「原话提炼」与统一召回状态摘要。 |

## 迁移与验收

参见 [统一记忆召回与情景索引设计](../design/architecture/07-统一记忆召回与情景索引设计.md)、[后台维护 API](../后台维护任务.md)、[宿主接入](../guide/advanced/host-and-remote.md) 与 [隔离和回退](../guide/advanced/rust-integration.md)。

- 本版实测通过：`console-memory` 与 `console-mcp` 全量单元/集成测试（含 `unified_recall` 8 项与 `recall_host_settings_routes` 路由回归）、`shared/recall-host-settings.test.mjs`、桌面端 TypeScript 与 Vite 生产构建、Tauri `--locked` 校验及 `scripts/bundle/check-bundle.mjs --strict`（0 项失败）。实际用户的宿主重连和正式数据迁移须另行检查。

## 许可

UC 本体 GPL-3.0-only；内置 Git for Windows GPL-2.0、GitHub CLI MIT。第三方许可保存在 `third-party-licenses/`。
