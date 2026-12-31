# Codex 宿主适配器（Rust v2）

当前唯一运行时为 console-mcp，使用 --codex-host，回调默认 127.0.0.1:19393。安装器先验证 --probe-codex-host 返回 uc-codex-host-v2；没有新版二进制即终止，不启动旧 Node 或 v1 混合宿主。

- 安装/升级：运行安装目录 tools/Codex-UC-Install.cmd，或 scripts/bundle/install-host-plugin.mjs --host=codex。安装器仍用 Node，仅作为配置工具；运行态不依赖 Node。
- 配置：[通用 L1 MCP 模板](../../docs/guide/host-templates/codex.toml)及[完整 L3 隔离配置示例](../../docs/guide/host-templates/README.md)。保留现有代理变量名白名单、用户自定义钩子、CODEX_HOME 和授权配置；新宿主 Hook 使用 console-mcp 的 --codex-handover-hook、--codex-emotion-hook 等参数。重启 Codex 后生效。
- Office 唤醒：通过官方 codex queue CLI 排队，实际送达需只读 receipt 匹配；不得将排队视为送达。
- Dot 直连实验仍未通过独立自动直连先到的端到端验收（观察到直连消息晚于邮件兜底到达，不能据此判定自动直连已稳定）。若监听离线，或明确收到 HTTP 422 且只读回执不存在，使用既有邮件队列（不改其配置）；回执不明、认证/身份异常不重投，不把邮件接受当成实际会话送达。保留轮询。正式直连宜使用 OpenAI [MCP Events](https://developers.openai.com/plugins/build/mcp-events) 的授权订阅与签名通知，不依赖未公开的聊天接口。
- 旧桌面代理清理：desktop-proxy.ps1 -Action Remove 只撤销已确认归属本项目的旧覆盖和快捷方式；不再支持安装。
- 实现：rust/crates/console-mcp/src/codex_host。旧 Node 源码已归档到同级 legacy-node-codex，不进入当前安装包，不自动回退。
