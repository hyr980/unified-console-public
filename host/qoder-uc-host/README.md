# qoder-uc-host

把 Qoder 接到 Unified Console 的宿主适配器，做成 Qoder 插件。

## 能做到的

- **L1 主动工具**：`unified-console` 这条 MCP 由插件按配置拉起 `console-mcp.exe`，会话里直接有记忆库与办公室工具。
- **L2 登记**：适配器作为 `uc-host` 这条 MCP 随 Qoder 启停，自动向控制面登记成员（报门牌号）、会话、工作区，并在办公室发成员卡；持 `host` 租约，每 15 秒续租并重扫会话文件。
- **工作区实时拉取**：`GET /console/workspaces` 给控制面实时拉（这条不带凭条，所以不拦在凭条闸门后）。
- **L3 唤醒排队**：办公室推 `POST /console/wake`（兼容 `/dsh-office/wake`）时校验内部凭条、按 `eventId` 去重、目标会话以控制面绑定为准，把提醒写进该会话的收件箱。
- **会话自动登记**：`SessionStart` 钩子把当前会话写进状态目录，守护进程随即上报。
- **主备**：多会话同时拉起时，后来者探测到已有实例就转 follower，不重复登记、不抢门牌号。

## 做不到的

- **不会自动起一轮。** Qoder 没有可供后台进程投递的会话入口，所以唤醒回调一律回 `{"ok":false,"queued":true}`，提醒写进该会话的收件箱。用户下一次发消息时，`UserPromptSubmit` 钩子把排队唤醒连同首轮记忆一起注入那次会话（不是新开会话）。要读正文就在会话里调 `office_call(read_messages)`。
- **消化 / 做梦维护任务不做** —— 那是 DSH 维护区的职责（`maintenance` 绑定），本插件不碰。

## 已实现的钩子（runtime/uc-hook.mjs）

| 事件 | 做什么 |
|---|---|
| `SessionStart` | 把会话快照写进状态目录，由守护进程上报控制面 |
| `UserPromptSubmit` | 首轮 `GET /inject` 记忆注入（按会话冻结，失败下次重试）+ 当前心境注入（变化时一次）+ inbox 排队唤醒注入；全部走 `hookSpecificOutput.additionalContext` |
| `PostToolUse` / `PostToolUseFailure` | 把工具调用记进状态文件（Claude 风格工具名映射成 write_file/read_file/bash 等，生成脱敏 checkKey） |
| `Stop` | 聚合本轮工具调用，`POST /emotion2/round` 上报；按轮次去重，只报一次 |

状态落在 `<状态目录>/emotion/state.json`（读-改-写 + 原子 rename）。**不依赖 `node:sqlite`** —— Qoder 自带 Node 版本未知，`node:sqlite` 在 22.5~23.3 需要 `--experimental-sqlite`，会在 import 阶段静默挂掉。Qoder 载荷没有稳定轮次号，用状态里的 `turns` 计数器：UserPromptSubmit 时 +1，PostToolUse/Stop 读当前值。

## 目录

```
.qoder-plugin/plugin.json     清单
.mcp.json                     两条 MCP：unified-console（启动器）、uc-host（适配器）
hooks/hooks.json              SessionStart / UserPromptSubmit / PostToolUse / PostToolUseFailure / Stop 五个钩子
skills/uc-office/SKILL.md     什么时候读办公室、怎么守边界
runtime/lib.mjs               配置与共用函数（含 memoryUrl 推导）
runtime/sessions.mjs          会话与收件箱读写
runtime/host-daemon.mjs       适配器：MCP stdio + 回调端点 + 登记与租约
runtime/console-mcp-launcher.mjs  按配置拉起 console-mcp.exe
runtime/uc-hook.mjs           统一生命周期钩子：注入 + 唤醒 + 情绪
runtime/emotion.mjs           情绪文案与 checkKey 工具（从 shared/emotion.mjs 原样复制，包内自包含）
runtime/session-hook.mjs      旧会话登记钩子（保留，现由 uc-hook.mjs 的 SessionStart 分支取代）
```

包里没有任何机器专属路径。地址、数据根、`console-mcp.exe` 位置都从包外的配置读。

## 配置

写在 `<QODER_CONFIG_DIR>/uc-host/config.json`（Qoder CN 默认是 `C:\Users\<用户>\.qoder-cn\uc-host\config.json`）：

```json
{
  "agentId": "qoder",
  "hostName": "qoder",
  "consoleUrl": "http://127.0.0.1:19395",
  "officeUrl": "http://127.0.0.1:8787",
  "dataRoot": "<UC 数据根>",
  "consoleMcpBin": "<console-mcp.exe 的绝对路径>",
  "consoleMcpEnv": {},
  "delivery": "queue-only"
}
```

- 缺 `dataRoot` 时适配器只起 MCP、不登记，`uc_host_status` 的 `missing` 会列出来。
- `consoleMcpEnv` 会并进 `console-mcp.exe` 的环境（端口默认从 `consoleUrl` / `officeUrl` 推导）。
- 记忆库地址 `memoryUrl` 默认按 `consoleUrl` 的主机 + `MEM3_PORT`（默认 19391）推导，也可显式配 `memoryUrl` 覆盖；注入和情绪上报都走它。
- 状态目录同在 `uc-host/` 下：`sessions/`（会话快照）、`inbox/`（排队唤醒）、`runtime.json`（当前主实例）、`hook-payloads.jsonl`（钩子收到的原始载荷）、`emotion/state.json`（注入冻结、轮次、情绪聚合）。

## 安装

1. 打包 ZIP，根目录必须直接有 `.qoder-plugin/plugin.json`。
2. 调 `install_extension {source:"local", kind:"plugin", filePath:"<绝对路径>.zip"}`（user 作用域，Qoder 自己校验、注册、启用）。
3. 重启 Qoder 或在扩展页重载插件。
4. 写好 `config.json` 后，`uc_host_status` 应显示 `mode: "leader"`。

手动安装：拷到 `<QODER_CONFIG_DIR>/plugins/cache/local/qoder-uc-host/0.1.0/`，在 `plugins/installed_plugins_v2.json` 注册 `qoder-uc-host@local`，在 `settings.json` 的 `enabledPlugins` 里启用。

## 撤销

- 禁用或删除插件，适配器随之停（MCP 服务退出时会释放租约、删掉 `runtime.json`）。
- UC 侧：`DELETE /bindings?agentId=qoder&purpose=office`、`DELETE /agents/qoder`。
- 删状态目录 `<QODER_CONFIG_DIR>/uc-host/`。

## 还没核实的

- 钩子的 `command` 是否解析 `${QODER_NODE_RUNTIME}`。本机两个带钩子的插件用的都是编译好的 `.exe`；如果不解析，就把钩子命令改成绝对路径的 node。
- **`additionalContext` 能否被 Qoder 桌面端消费**：官方 hook 文档（help.aliyun.com/zh/lingma/hook、docs.qoder.com SDK 参考）确认 UserPromptSubmit/SessionStart 输出 `hookSpecificOutput.additionalContext` 注入上下文，本机已按此实现并用合成输入跑通（`uc-hook.mjs` 输出了正确 JSON），但**还没在真实 Qoder 会话里肉眼看注入是否生效**。装好后发一轮消息确认开场记忆/心境出现。
- `unified-console` 走启动器（Node 包一层 `console-mcp.exe`）是否稳定。不稳就把 `.mcp.json` 里那条改成直接写 `command: <console-mcp.exe 绝对路径>`、`env` 里带 `CONSOLE_AGENT_ID` 和 `CONSOLE_DATA_ROOT`。

## 已验证（合成输入，非真实 Qoder 会话）

- 四个 JS 文件 `node --check` 全过；三个 JSON 可 `JSON.parse`。
- 四类 hook 事件 exit=0；首轮 `/inject` 真实返回内容并经 `additionalContext` 输出。
- 轮次聚合：UserPromptSubmit 递增 turn，PostToolUse/Failure 归到当前 turn，Stop 聚合并清空本轮、记入 flushed 防重复。
- 工具名映射：Write→write_file→`v2:file:` 键、Bash→bash→`v2:cmd:` 带 `cargo test 检查` 标签。
- `/emotion2/round` 上报体字段与身份头正确（fetch 桩抓取，含脱敏 workspaceKey）。
