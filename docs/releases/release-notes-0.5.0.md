# UC 0.5.0 · Windows x64

里程碑版本：上线 **Office v2 多房间控制面**、旧版 v1 办公室 MCP 清零与成员槽位自绑、**Codex 官方 `codex queue` CLI 唤醒切轨**、**Git Worktree 全栈与 `gh` 非交互推拉**，以及桌面端开屏首屏进度条、浮岛交互打磨与远程 MCP 网关配置自动归一化。

## 主要更新

- **Office v2 多房间协作与 MCP 单轨收口**：
  - 按工作区目录组织多房间、成员会话槽位、定向 `@` 唤醒与交接，支持大厅保留 ID 识别与旧版账本只读归档（`archive_read`）。
  - `office_call` 收口为纯 Office v2 唯一入口，彻底移除旧版 `office_send` / `office_send_image` / `office_members` / `office_tools` 及双轨残留。
  - 本地 `console_bind_session(purpose:"office")` 直接路由至 Office v2 原子入房与 CAS 换绑（只动本人槽位、保留静音态、替换已有会话须显式传 `expectedOldSession`、远程禁绑）。
  - 补齐 7 个折叠扩展记忆工具（`memory_list` / `memory_edit` / `memory_budget` / `pool_search` / `pool_write` / `feel` / `console_switch_session`）与控制台目录工具完整 `inputSchema`。
- **Codex 官方 `codex queue` CLI 唤醒**：
  - 彻底切换至官方 `codex queue --thread <sessionId> --message <text>` CLI，移除旧 `app-server-proxy` 门禁与桌面代理依赖，自动探测官方最新 `codex.exe` 并剥离旧 `CODEX_CLI_PATH`。
  - 补充异步 CLI 同 `deliveryId` 并发去重，保留持久化去重与只读历史回查。
  - 修复 `scripts/bundle/install-host-plugin.mjs` 中 `MEDIA_PORT` 缺失导致写入 `"undefined"` 的问题，`Codex-UC-Install.cmd` / `Codex-UC-Remove.cmd` 同步更新为纯 MCP + 钩子安装/卸载（仍支持 `--native-steer --uninstall` 清理旧版桌面代理）。
- **Git Worktree 全栈与 `gh` 凭据助手**：
  - 新增已登记仓库的 Worktree 列表、创建与移除能力（保留未提交改动保护与本地操作署名）。
  - `console-git` 改用 `gh` 凭据助手执行非交互 GitHub HTTPS 推拉操作。
- **桌面端交互、远程 MCP 网关与开屏进度**：
  - 统一本地成员绑定双标签弹窗并补全三端（Antigravity / DSH / Codex）零会话工作区发现；跨页保留当前选中房间。
  - 开屏双光束进度条纳入核心服务启动（72%）+ 首屏数据加载（全局成员/头像/称呼/上下文 14% + 办公室目录与当前房间消息 14%），并修复办公室顶部胶囊在开屏动画未结束时提前显现的问题。
  - 桌面端远程 MCP 离线目录、默认配置与加载/保存流程同步收口为新版工具，自动剔除历史 `uc.bili` / `uc.douyin` 及旧 `office_*` 残留。
- **远程唤醒、Web Gemini 桥与精简开场**：
  - V2 邮件唤醒编号独立于旧账本序号，元数据补充 `roomId` / `fromSession` / `replyPolicy`（不含聊天正文），真实读取/回复自动收敛在途回执。
  - 内嵌 Web Gemini 工具栏提供单一默认关闭的「自动允许」开关，仅处理可识别的单次许可卡并忽略已决历史卡。
  - 精简内置开场规则为直接干活优先（不占动态记忆预算），全仓文档与宿主接入指南同步更新。

## 打包校验与边界

- **构建与校验通过**：本版 6 个 Rust 后端（`console-memory` 启用 `onnx`）、`uc-tsnet.exe`（`-trimpath` 源码指纹校验）、`check-bundle.mjs --strict`（0 失败 / 0 提示）、NSIS 打包及 `scripts/bundle/installed-host.test.mjs`（Codex / Antigravity 随包 `console-mcp.exe` 独立启动冒烟）均通过。
- **升级提示**：如从 ≤0.4.0 升级且此前安装过 Codex 旧版桌面代理，请先运行 `host\codex\desktop-proxy.ps1 -Action Remove`（或 `tools\install-host-plugin.cmd --host=codex --native-steer --uninstall`）撤除旧 `CODEX_CLI_PATH` 后重启 Codex。
- **使用说明**：详见 [完整使用手册](https://github.com/hyr980/unified-console-public/blob/v0.5.0/docs/guide/README.md) 及安装包内 `README.txt`。第三方来源和许可见 [NOTICE.md](https://github.com/hyr980/unified-console-public/blob/v0.5.0/NOTICE.md)。UC 本体采用 GPL-3.0-only，第三方组件各自遵循随附许可。

Windows x64 安装包 SHA-256：F9CA9C5635CC8D531DD49BF3D2F75935C1F5BD8BFC26D066556789436CA482A2。
