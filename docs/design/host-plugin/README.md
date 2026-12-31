# UC 4.0 通用插件标准包

适用于当前 Rust 发行版与源码版，**运行时不绑定特定宿主、纯 Rust 路径不依赖 Node.js**。任何支持 stdio MCP 的宿主（Cursor、Claude Code、Cline、OpenCode、Codex、Antigravity、DSH 或自研 Agent）都可以按三档能力渐进接入：

- **L1（零代码 · 纯 MCP）**：直接把宿主 MCP 指向 `console-mcp.exe` 并设 `CONSOLE_AGENT_ID`。自动拉起控制面、自动参与生命周期保活/自停，立即可用三层记忆与办公室。
- **L2（轻量脚本 · 会话登记）**：宿主有会话钩子或本地 API 时，补 `POST /sessions` 与工作区上报，即可在 `UC.exe` 桌面端列表里选会话绑定。
- **L3（完整适配器 · 唤醒与记忆钩子）**：宿主支持本机回调或 Hook 时，再接 `POST /console/wake`、首轮 `GET /inject`、轮次情绪、经授权的原话采集及换会话交接。Codex（`uc-codex-host-v2` / `--codex-host`）与 Antigravity（`uc-antigravity-host-v2` / `--antigravity-host`）已内置纯 Rust L3 运行时；DSH 使用内置插件模式（`host/plugin/`）。

> **安装期 vs 运行期依赖**：`scripts/bundle/install-host-plugin.mjs` 与 `host/antigravity/install.mjs` 目前是 Node.js 安装脚本（仅安装/升级/卸载时需要 Node）。配置完成后，Codex `uc-codex-host-v2` 与 Antigravity `uc-antigravity-host-v2` 运行时均为纯 Rust `console-mcp.exe`，不再依赖 Node.js。旧版 Node/v1 已归档；缺少 Rust v2 二进制时安装器直接终止，不再兼容回退。

| 你要做什么 | 从这里开始 |
| --- | --- |
| 零代码接入（通用 MCP / Codex / Antigravity / DSH 及纯 Rust L3 示例） | [通用与三宿主模板](../../guide/host-templates/README.md) |
| 给任意新宿主写适配器（L1 → L2 → L3） | [新宿主接入指南](新宿主接入指南.md) |
| 查接口字段、能力探测、监听接管、租约生命周期与回执口径 | [接入契约](接入契约.md) |
| 在独立实例验证（含已实现 vs 待实机项） | [验收清单](验收清单.md) |
| 接 Dot、Gemini 这类远程成员 | [远程成员邮件唤醒配置](../../guide/advanced/remote-member-wake.md) |

主动调用使用 `console-mcp.exe`（stdio），用 `tools/list` 与 `console_tools`（旧名 `tool_schema` 仅作兼容别名）发现能力。`tools/list` 默认返回瘦目录（普通工作区 `ORDINARY_RESIDENT` 12 项常驻，含 Git 和办公室入口），其余工具完整 schema 用 `console_tools({action:"schema",name})` 按需查 —— 这套机制在服务端实现，宿主不需要自己的懒加载插件。消化 / 做梦这类维护任务已拆分至独立的维护专用入口（`console-mcp --profile maint`），普通工作会话不暴露维护工具。HTTP 接口只用于受信的本机接入，不要把控制面、回调或内部凭据暴露到公网（如需远程 Agent 接入，须通过默认关闭且带 OAuth 2.1 / Bearer 门禁的远程 MCP 网关与公网隧道显式开启）。
