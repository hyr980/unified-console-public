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
3. 加载后用 `tools/list` 检查工具，用 `console_status` 核对实例 ID 与 `leases`。注意：**仅配 MCP 模板（L1）只提供主动工具调用，不包含会话上报与自动唤醒**；如需在桌面端「绑定」弹窗看到可选会话并支持 `@` 自动唤醒，请使用下面的纯 Rust L3 隔离示例，或按[宿主接入说明](../advanced/host-and-remote.md)与[新宿主接入指南](../../design/host-plugin/新宿主接入指南.md)安装对应 `host/` 插件。

## 3. 纯 Rust L3 隔离配置与 Hook 示例（零运行期 Node 依赖）

确认目标 `console-mcp.exe` 已支持对应能力探测（调用时请关闭 stdin 并设超时）：

- Codex：`console-mcp.exe --probe-codex-host` → 输出 `uc-codex-host-v2`
- Antigravity：`console-mcp.exe --probe-antigravity-host` → 输出 `uc-antigravity-host-v2`

> **隔离关键点**：宿主独立启动 Hook 子进程时，**不会继承** `mcp_servers` / `mcpServers` 里的 `env`。因此不能在 `hooks.json` 里裸调 `console-mcp.exe --codex-*-hook` 或把 `CONSOLE_ANTIGRAVITY_CONFIG` 指向缺失文件。下面两个示例都通过**独立 `config.json` + 同目录 `.cmd` 启动脚本**显式锁定所有端口、UC 数据根与宿主私有路径（不回落日用 `~/.codex` / `~/.gemini/antigravity` / `19395`）。

### 3.1 Codex（`config.toml` + `codex-plugin/config.json` + `run-codex-hook.cmd` + `hooks.json`）

`codex-plugin/config.json`（完整隔离配置；`historyDb` / `queueDb` / `stateDir` 均指向 `<TEST_ROOT>/codex-home`）：

```json
{
  "agentId": "codex",
  "nick": "Codex",
  "model": "gpt-test",
  "consoleHost": "127.0.0.1",
  "consolePort": 29395,
  "officePort": 27887,
  "memoryPort": 29391,
  "mediaPort": 29394,
  "callbackHost": "127.0.0.1",
  "callbackPort": 29393,
  "dataRoot": "<TEST_ROOT>/data",
  "codexHome": "<TEST_ROOT>/codex-home",
  "historyDb": "<TEST_ROOT>/codex-home/thread_history_1.sqlite",
  "queueDb": "<TEST_ROOT>/codex-home/queue_1.sqlite",
  "stateDir": "<TEST_ROOT>/codex-home/unified-console-state",
  "biliAutoHandover": true,
  "biliAutoThresholdPercent": 70,
  "biliAutoSwitch": true,
  "subagentPromptFilter": true,
  "transcriptIngestEnabled": false,
  "unifiedRecallEnabled": false
}
```

`codex-plugin/run-codex-hook.cmd`（显式注入配置路径，保证无继承 MCP env 时也只访问隔离实例；与 CWD 无关）：

```bat
@echo off
set "CONSOLE_CODEX_CONFIG=%~dp0config.json"
"<UC_BIN_DIR>\console-mcp.exe" %1
```

`config.toml`（与 `run-codex-hook.cmd` 指向同一份 `config.json`）：

```toml
[mcp_servers.unified_console_v4]
command = "<UC_BIN_DIR>/console-mcp.exe"
args = ["--codex-host"]
env_vars = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]
enabled = true

[mcp_servers.unified_console_v4.env]
CONSOLE_AGENT_ID = "codex"
CONSOLE_CODEX_CONFIG = "<TEST_ROOT>/codex-plugin/config.json"
CONSOLE_PORT = "29395"
OFFICE_PORT = "27887"
MEM3_PORT = "29391"
MEDIA_PORT = "29394"
GIT_PORT = "29398"
CONSOLE_CALLBACK_PORT = "29393"
CONSOLE_DATA_ROOT = "<TEST_ROOT>/data"
CONSOLE_MODELS_ROOT = "<TEST_ROOT>/models"
CODEX_HOME = "<TEST_ROOT>/codex-home"
```

`hooks.json`（与安装器生成的 `hooks` 数组结构一致；`--codex-opening-hook`、`--codex-garden-busy-hook`、`--codex-switch-after-stop` 为按需入口）：

```json
{
  "hooks": {
    "Stop": [
      {
        "hooks": [
          { "type": "command", "command": "\"<TEST_ROOT>/codex-plugin/run-codex-hook.cmd\" --codex-handover-hook", "timeout": 10 },
          { "type": "command", "command": "\"<TEST_ROOT>/codex-plugin/run-codex-hook.cmd\" --codex-emotion-hook", "timeout": 10 }
        ]
      }
    ],
    "PostToolUse": [
      {
        "hooks": [
          { "type": "command", "command": "\"<TEST_ROOT>/codex-plugin/run-codex-hook.cmd\" --codex-handover-hook", "timeout": 10 },
          { "type": "command", "command": "\"<TEST_ROOT>/codex-plugin/run-codex-hook.cmd\" --codex-emotion-hook", "timeout": 10 }
        ]
      }
    ],
    "UserPromptSubmit": [
      {
        "hooks": [
          { "type": "command", "command": "\"<TEST_ROOT>/codex-plugin/run-codex-hook.cmd\" --codex-emotion-hook", "timeout": 10 }
        ]
      }
    ]
  }
}
```

### 3.2 Antigravity（`agy-plugin/config.json` + `run-hook.cmd` + `mcp_config.json` + `hooks.json`）

`agy-plugin/config.json`（完整隔离配置；`conversationsDir` / `summariesDbPath` / `daemonDir` 均指向 `<TEST_ROOT>/agy-home`）：

```json
{
  "agentId": "antigravity",
  "nick": "Antigravity",
  "model": "gemini",
  "consoleHost": "127.0.0.1",
  "consolePort": 29395,
  "officePort": 27887,
  "memoryPort": 29391,
  "mediaPort": 29394,
  "callbackPort": 29392,
  "dataRoot": "<TEST_ROOT>/data",
  "conversationsDir": "<TEST_ROOT>/agy-home/conversations",
  "summariesDbPath": "<TEST_ROOT>/agy-home/conversation_summaries.db",
  "daemonDir": "<TEST_ROOT>/agy-home/daemon",
  "nudgeEnabled": false,
  "nudgeWaitMs": 8000,
  "gardenSameTurnHook": false,
  "subagentPromptFilter": true,
  "transcriptIngestEnabled": false,
  "unifiedRecallEnabled": false,
  "biliAutoHandover": true,
  "biliAutoThresholdPercent": 70,
  "biliAutoSwitch": true,
  "injectWaitMs": 1500,
  "moodWaitMs": 1200,
  "injectMood": true,
  "emotionReport": true,
  "maxQueueItems": 100,
  "dedupeSize": 200,
  "emitLeaseMs": 15000
}
```

> `CONSOLE_ANTIGRAVITY_DATA`（保存 `wake-queue.json`、`turns.json`、`runtime.json` 的 `plugin_data` 目录）**不从 `config.json` 读取**，必须在 `mcp_config.json` 的 `env` 与 `run-hook.cmd` 中都显式传入，否则会回落到 `~/.gemini/antigravity/plugin_data/unified-console`。

`agy-plugin/mcp_config.json`：

```json
{
  "mcpServers": {
    "unified_console_v4": {
      "command": "<UC_BIN_DIR>/console-mcp.exe",
      "args": ["--antigravity-host"],
      "env": {
        "CONSOLE_AGENT_ID": "antigravity",
        "CONSOLE_PORT": "29395",
        "OFFICE_PORT": "27887",
        "MEM3_PORT": "29391",
        "MEDIA_PORT": "29394",
        "GIT_PORT": "29398",
        "CONSOLE_CALLBACK_PORT": "29392",
        "CONSOLE_DATA_ROOT": "<TEST_ROOT>/data",
        "CONSOLE_MODELS_ROOT": "<TEST_ROOT>/models",
        "CONSOLE_ANTIGRAVITY_CONFIG": "<TEST_ROOT>/agy-plugin/config.json",
        "CONSOLE_ANTIGRAVITY_DATA": "<TEST_ROOT>/agy-plugin/plugin_data"
      }
    }
  }
}
```

`agy-plugin/hooks.json`（工作目录为插件目录 `agy-plugin/`；Windows 下用无引号相对路径 `run-hook.cmd`，避免 `cmd /c` 对内嵌引号转义失败）：

```json
{
  "unified-console-lifecycle": {
    "SessionStart": [{ "type": "command", "command": "run-hook.cmd", "timeout": 10 }],
    "PreInvocation": [{ "type": "command", "command": "run-hook.cmd", "timeout": 10 }],
    "PostToolUse": [{ "matcher": "*", "hooks": [{ "type": "command", "command": "run-hook.cmd", "timeout": 5 }] }],
    "PostInvocation": [{ "type": "command", "command": "run-hook.cmd", "timeout": 10 }],
    "Stop": [{ "type": "command", "command": "run-hook.cmd", "timeout": 10 }]
  }
}
```

`agy-plugin/run-hook.cmd`（与 `hooks.json`、`config.json` 同目录）：

```bat
@echo off
set "CONSOLE_ANTIGRAVITY_CONFIG=%~dp0config.json"
set "CONSOLE_ANTIGRAVITY_DATA=%~dp0plugin_data"
"<UC_BIN_DIR>\console-mcp.exe" --antigravity-hook
```

> 旧版 Node/v1 入口已归档，不随安装包分发。目标二进制不支持 Rust v2 探测时直接停止安装，不回退。

[DSH hostproof 覆盖文件](dsh-hostproof.yml)仅用于另外验收 DSH 插件时关闭注入、情绪上报和自动维护；它不代替 MCP 模板。

旧 Node.js/WPF 联调记录随[重构前快照](https://github.com/hyr980/unified-console-public/tree/d564d0e819f8a45886b6e51ca90dffe7fe48d6a5)归档，不作为 Rust 版验收结果。
