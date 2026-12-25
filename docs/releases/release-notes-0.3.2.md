# UC 0.3.2 · Windows x64

功能与体验升级版本：新增**模块化远程 MCP 聚合网关（含懒加载折叠与外部 MCP 挂载）**、**记忆库数据库管理与版本回滚**，并完成网页版 Gemini 外网真实 OAuth 2.1 联调与全套文档整理。升级前请先备份数据目录并退出旧版 UC；安装版与开发版应使用独立的数据目录。

## 主要更新

- **模块化远程 MCP 聚合网关与公网隧道界面重构**：
  - 「公网隧道」页面主次重构为左侧主区 **MCP 聚合网关**（`127.0.0.1:19399`）+ 右侧紧凑 **路由规则**，完全不影响本机宿主的 stdio `console-mcp`。
  - **UC 内置模块细分**：拆分为 `uc.console`、`uc.memory`、`uc.office`、`uc.maint`（强隔离默认关）、`uc.git`、`uc.bili`、`uc.douyin`（及动态检测扩展），支持模块总开关、展开逐工具勾选及 Git/B 站/抖音只读/读写模式。
  - **自定义外部 MCP 模块**：支持挂载本机 Stdio 子进程（Windows Job Object 托管随网关干净清理）与本机回环 HTTP（自动绕过系统代理并拦截非回环/自环路），支持粘贴标准 `mcpServers` JSON 一键导入、一键探测工具表、自动前缀防重名与逐工具禁用。
  - **懒加载折叠（`常驻 / 折叠`）**：每个模块支持独立切换 `常驻` 或 `折叠`；折叠模块统一收进 1 个受全部权限/只读门禁保护的 `hub_tools` 元入口（`list` / `schema` / `call`），大幅节省远程模型上下文。
  - **成员卡身份与统一授权**：网关顶栏直接按办公室成员卡选择调用身份；「令牌与授权」页支持一键复制 OAuth 本机审批码、管理静态 Bearer 令牌与 OAuth 客户端，并按令牌/客户端分配可见模块白名单；点 **「应用并封装」** 零中断热重载。
- **网页版 Gemini 真实 OAuth 2.1 联调修复**：
  - 修复同意页 CSP `form-action` 在 Chromium 中拦截 Google 多跳回调重定向链的问题（保留 `default-src 'none'`、`frame-ancestors 'none'` 与 `X-Frame-Options: DENY`），审批码输错不再提前消耗 `nonce`。
  - `/oauth/token` 同时兼容 `Authorization: Basic` 与表单 `client_id`；补全 `memory_list`/`memory_edit`/`pool_search`/`pool_write` 等内置工具完整 schema。
- **记忆库数据库管理、在线快照与单条记忆回滚**：
  - 记忆库新增「数据库」管理面板（总览体检、在线快照、清理与归档、近期修改），支持 `integrity_check` / WAL checkpoint / `VACUUM` / `ANALYZE`、`VACUUM INTO` 在线一致性快照、带 SHA-256 校验与恢复前自动安全快照的在线热恢复、默认试算（`dryRun: true`）的表/日志/旧残留清理。
  - 新增 `item_history` 表与单条记忆阅读弹窗 **「版本历史」**，支持带乐观锁的一键回滚及还原静态合并来源条目；所有 `/db/*` 与 `/items/:id/history*` 路由均受内部口令门禁保护。
- **手册整合与第三方致谢对齐**：
  - 将分散的用户文档整合为单一 [完整使用手册](https://github.com/hyr980/unified-console-public/blob/v0.3.2/docs/guide/README.md)；合并整理本机 Dot（`--profile maint`）与网页版 Gemini 记忆维护接入教程并注明实测边界。
  - 按当前锁文件与代码重写清理 [NOTICE.md](https://github.com/hyr980/unified-console-public/blob/v0.3.2/NOTICE.md)，彻底移除历史旧代号与失效路径。

## 验收与边界

- 已通过 `console-mcp`（42 项单测 + 3 项模块化/懒加载 E2E + 5 项 OAuth/维护隔离 E2E）、`console-memory`（330 项单测 + 5 项数据库/记忆 E2E）、`uc-desktop`（26 项 Rust 单测）、前端生产构建、`check-bundle.mjs --strict` 严格打包核验与 Windows 实机外网网页版 Gemini OAuth 2.1 授权与工具调用实测。
- 日常后台记忆维护主力实测方式为本机维护者（如 Dot 使用 `--profile maint`）；网页版 Gemini 定时维护任务未做长期线上实测，遇到问题欢迎提 Issue。公网暴露与自定义外部 MCP 挂载前请务必核对路由与权限范围。

- [完整使用手册](https://github.com/hyr980/unified-console-public/blob/v0.3.2/docs/guide/README.md)
- [网页版 Gemini、公网隧道与记忆维护指南](https://github.com/hyr980/unified-console-public/blob/v0.3.2/docs/guide/advanced/web-gemini-and-tunnel.md)
- [第三方来源与致谢](https://github.com/hyr980/unified-console-public/blob/v0.3.2/NOTICE.md)

UC 本体采用 GPL-3.0-only；第三方组件各自遵循随附许可。Windows x64 安装包 SHA-256：CC9A0B9BE6DCB500EC4882B61F8CE117167C00B1485F97040A1E43135102944D。
