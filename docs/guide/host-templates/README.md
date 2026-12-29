# 宿主 MCP 接入模板（通用 · 零 Node 依赖）

现在 `console-mcp.exe` 已内置自动探测/拉起 `console-supervisor.exe` 与生命周期租约，**无需安装 Node.js**，也无需写适配器即可完成 L1 接入。首次测试请使用独立测试目录与测试端口，不要覆盖正在使用的配置。

## 1. 通用任意宿主（Cursor / Claude Code / Cline / OpenCode 等）

凡是支持 stdio MCP 的宿主，只需添加如下一条配置（把 `<UC_BIN_DIR>` 替换为安装目录下的 bin 或 `<REPO_ROOT>/rust/target/release`，并按需改 `CONSOLE_AGENT_ID`）：

```json
{
  "mcpServers": {
    "unified-console": {
      "command": "<UC_BIN_DIR>/console-mcp.exe",
      "args": [],
      "env": {
        "CONSOLE_AGENT_ID": "my-agent",
        "CONSOLE_PORT": "29395",
        "OFFICE_PORT": "27887",
        "MEM3_PORT": "29391",
        "MEDIA_PORT": "29394",
        "GIT_PORT": "29398",
        "CONSOLE_DATA_ROOT": "<TEST_ROOT>/data",
        "CONSOLE_MODELS_ROOT": "<TEST_ROOT>/models"
      }
    }
  }
}
```

> 示例使用隔离端口。接入已有实例时，端口和数据目录须与部署一致。源码及可识别的安装版、便携版默认使用程序根下的 `local/data/` 与 `local/models/`。只有孤立运行时才回退到系统应用数据目录。参见[路径解析](../../design/rust-local-layout.md)。

## 2. 预置宿主模板（Codex / Antigravity / DSH）

| 宿主 | 模板 | 放在哪里 |
| --- | --- | --- |
| Codex | [codex.toml](codex.toml) | 合并到测试配置的 `mcp_servers`，不要重复建同名项。 |
| Antigravity | [antigravity.json](antigravity.json) | 合并到测试宿主的 MCP JSON 中的 `mcpServers`。 |
| DeepSeek Harness | [dsh-mcp.json](dsh-mcp.json) | 作为一条 stdio MCP 服务；不要整份覆盖已有配置。 |

1. 模板隔离端口为控制面 `29395`、办公室 `27887`、记忆库 `29391`、Git `29398` 和媒体 `29394`。B 站与抖音共用 `MEDIA_PORT`，媒体服务默认关闭。改端口时同步修改控制面和两份测试配置。
2. 把模板里的 `<REPO_ROOT>` 换成源码仓库根目录（发行版需把 command 改到实际的 bin/console-mcp.exe），`<TEST_ROOT>` 换成独立测试根；Windows 路径写正斜杠 `C:/...` 即可。
3. 加载后用 `tools/list` 检查工具，用 `console_status` 核对实例 ID 与 `leases`。注意：**仅配 MCP 模板（L1）只提供主动工具调用，不包含会话上报与自动唤醒**；如需在桌面端「绑定」弹窗看到可选会话并支持 `@` 自动唤醒，请继续按[宿主接入说明](../advanced/host-and-remote.md)与[新宿主接入指南](../../design/host-plugin/新宿主接入指南.md)安装对应 `host/` 插件或补齐 L2 / L3。

[DSH hostproof 覆盖文件](dsh-hostproof.yml)仅用于另外验收 DSH 插件时关闭注入、情绪上报和自动维护；它不代替 MCP 模板。

旧 Node.js/WPF 联调记录随[重构前快照](https://github.com/hyr980/unified-console-public/tree/d564d0e819f8a45886b6e51ca90dffe7fe48d6a5)归档，不作为 Rust 版验收结果。
