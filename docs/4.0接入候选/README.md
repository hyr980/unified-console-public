# Rust 宿主接入模板

这三份配置只接统一 MCP，不会安装宿主适配器、绑定会话或打开唤醒。首次接入用独立实例，不覆盖正在用的配置。

| 宿主 | 模板 | 放在哪里 |
| --- | --- | --- |
| Codex | [codex.toml](codex.toml) | 合并到测试配置的 `mcp_servers`，不要重复建同名项。 |
| Antigravity | [antigravity.json](antigravity.json) | 合并到测试宿主的 MCP JSON 中的 `mcpServers`。 |
| DeepSeek Harness | [dsh-mcp.json](dsh-mcp.json) | 作为一条 stdio MCP 服务；不要整份覆盖已有配置。 |

1. 按[部署指南](../deploy.md)编译，在空闲端口和全新测试目录启动 [隔离实例](../rust-integration.md#本地构建与隔离)。模板端口：控制面 `29395`、办公室 `27887`、记忆库 `29391`、B 站 `29394`、抖音 `29396`（关闭）。如改端口，控制面和模板一起改。
2. 把模板里的 `<REPO_ROOT>` 换成当前源码的绝对路径，`<TEST_ROOT>` 换成独立测试根；与测试控制面使用相同的 `data/` 和 `models/`。Windows 路径可以写成 `C:/projects/...`，JSON 里不用转义反斜杠。
3. 加载后用 `tools/list` 检查工具，用 `console_status` 核对实例 ID。按[新宿主指南](../4.0插件标准包/新宿主接入指南.md)登记测试成员，再用 `console_whoami` 核对身份；绑定临时会话后按[验收清单](../4.0插件标准包/验收清单.md)逐项检查。

[DSH hostproof 覆盖文件](dsh-hostproof.yml)仅用于另外验收 DSH 插件时关闭注入、情绪上报和自动维护；它不代替 MCP 模板。Codex 和 Antigravity 要测反向唤醒时另接各自的宿主适配器，不使用生产会话、真实消息或账号凭据。

旧 Node.js/WPF 联调记录随[重构前快照](https://github.com/hyr980/unified-console-public/tree/d564d0e819f8a45886b6e51ca90dffe7fe48d6a5)归档，不作为 Rust 版验收结果。
