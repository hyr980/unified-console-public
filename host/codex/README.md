# Codex 宿主接入

## 主动查办公室和记忆库

先按 [Windows 部署指南](../../docs/guide/advanced/deploy.md) 编译 Rust 后端并启动控制面。只需要主动调用 MCP 工具时，使用 [Codex MCP 配置示例](../../docs/guide/host-templates/codex.toml)，把端口和数据根改成目标实例的实际配置。默认数据根是仓库里的 `local/data`。

## 普通新会话的开场

保留情绪与交接换会话钩子；旧自动收尾催记已退役，MCP 原话增量采集交由统一后台维护。在启用了同一套统一 MCP 的 Codex 配置里，把下面的 `SessionStart` 项合并进 `hooks.json` 的 `hooks` 对象（已有同名项就追加，不要覆盖），并把脚本路径换成实际绝对路径：

```json
{
  "hooks": {
    "SessionStart": [
      {
        "matcher": "^(startup|clear|fork)$",
        "hooks": [
          {
            "type": "command",
            "command": "node \"D:/你的项目/host/codex/opening-hook.mjs\"",
            "timeout": 5,
            "additionalContextLimit": 32000
          }
        ]
      }
    ]
  }
}
```

新会话从记忆服务取当前成员的开场；超时就给固定手册入口。恢复旧会话、压缩、普通发消息都不重新取开场；「看交接（自动）」只补接续指令，不塞交接原文。若 Codex 提示需要信任新增钩子，请先审核脚本，再在 Codex 里批准。

### 子代理提示词过滤（2026-12-25 补）

Codex 派出的子代理线程不继承顶层主会话的永久层开场（`opening-hook.mjs`）、情绪/被动召回/B 站提醒（`emotion-hook.mjs`）及自动换会话触发（`handover-hook.mjs`），也不参与情绪上报。判据在 `lib/prompt-scope.mjs`：优先识别 payload 显式字段，再只读查询 `<codexHome>/state_5.sqlite` 的 `threads` 表（`attached_thread_parent_id` 非空、`source` 含 `subagent`、`thread_source` 为 `subagent`/`guardian_review`，**不误伤** `codex exec`），并以 `transcript_path` 首行 `session_meta.payload.source` 兜底刚启动未落库的窗口；缺库/查不到行一律不过滤。默认开启，设 `subagentPromptFilter: false` 或 `CONSOLE_SUBAGENT_PROMPT_FILTER=0` 可关闭。回归：`node --test tools/test-subagent-prompt-filter-hosts.mjs`。

## 让办公室定向唤醒 Codex 桌面聊天

1. 在 Codex 桌面端打开目标聊天，让桌面端初始化自己的队列库。启用唤醒需要办公室与 Codex 在同一台机器，且办公室进程能访问该库。
2. 将 MCP 配置里的 `command` 指向 Node.js 22.19+，`args` 填本目录 `mcp-entry.mjs` 的绝对路径。保留本实例的端口与数据根设置。启动器会拉起编好的 Rust MCP，在发现 Codex 目录下已有 `queue_1.sqlite` 时向控制面登记队列路径。控制面晚启动时，启动器会重试登记。若队列尚未创建，启动器会清除该成员先前登记的队列路径。队列创建后重新加载 MCP 以登记路径。
3. 登记真实聊天 ID 和工作区，在目标房间绑定。用 `office_call({tool:"list_members",args:{roomId}})` 核对本人 `active_session_id`。在隔离实例分别验证定向投递、桌面聊天开始新一轮和按 `msgId` 回读原文。
4. Office v2 通过本机 HTTP 回调交给 Codex 适配器，适配器负责排队或向运行中的会话投递。`queued` 只表示入队。实际送达要核对目标会话的接收证据。

桌面代理可用时，MCP 入口自动在本机 127.0.0.1:19393 接收唤醒并向控制面登记。多个 MCP 会话复用同一监听，持有监听的会话退出后由其他会话接管。设置 CONSOLE_CALLBACK_PORT=0 可关闭自动监听。无需另起 wake-daemon.mjs；记忆维护不由宿主守护负责。

## 忙时同轮插话：app-server 转发器（2026-12-18；桌面代理已接入正式桌面）

Codex 桌面（Windows）把 `codex app-server` 当 **stdio** 子进程拉起，外部无端口可连；
UC 办公室以前只能直写 `queue_1.sqlite`（忙时也只能排队，进不了当前轮）。
本目录新增 `app-server-proxy.mjs`：透明的 stdio 转发器，坐在桌面客户端与真 `codex.exe app-server` 之间：

```
桌面客户端 ──stdio(JSON-RPC 行)──▶ app-server-proxy.mjs ──stdio──▶ 真 codex.exe app-server
                                      ▲
                         127.0.0.1 临时端口 + 随机 token（x-uc-proxy-token）
                         GET /status   看哪些 thread 有活跃轮（turnId/state）
                         POST /steer   {threadId, expectedTurnId, text, clientUserMessageId}
```

### 接入方式（受支持的启动覆盖，需重启桌面才生效）

桌面端解析 codex 可执行文件时支持 `CODEX_CLI_PATH` 环境变量覆盖（`source:"override"`，见解包后的
`.vite__build__app-server-host.js` 中 `es()`/`h()`）。桌面是用 **CreateProcess/spawn 直接执行这个文件**的，
不能是 `.cmd`（Node spawn `.cmd` 报 EINVAL）⇒ 本目录提供真正的 PE 启动器：

- `host/codex/bin/uc-codex-proxy-launcher.exe`（C# 源码在 `host/codex/bin/launcher-src/UcCodexProxyLauncher.cs`，
  可用系统自带 `C:\Windows\Microsoft.NET\Framework64\v4.0.30319\csc.exe /nologo /codepage:65001 /optimize+ /target:exe /out:uc-codex-proxy-launcher.exe launcher-src\UcCodexProxyLauncher.cs` 重编，无需 SDK/安装）。
- 行为：第一非选项位置参数（跳过 `-c/--config` 等带值选项后）是 `app-server` → 用 node 跑
  `app-server-proxy.mjs --real <UC_CODEX_REAL_EXE> --state-dir <dir> -- <原始参数>`，stdio 做字节级原样泵送；
  其他子命令（`--version`/`--help`/`queue`/`exec` …）→ **原样短路**直连真 codex.exe（输出/退出码一致）。
- 环境变量（只读进程环境，不写任何配置）：
  - `UC_CODEX_REAL_EXE`（必需）真正的 codex.exe 绝对路径
  - `UC_CODEX_NODE`（可选）node.exe 绝对路径；缺省按 PATH / `D:\node22LTS\node.exe` 找；**显式指定但不存在 → 报错不静默回退**
  - `UC_CODEX_PROXY_NODE`（可选）`app-server-proxy.mjs` 绝对路径；缺省按 exe 同目录 / 仓库相对位置找
  - `UC_CODEX_PROXY_STATE_DIR`（可选）默认 `CODEX_HOME/unified-console-state`
- **接入步骤（正式桌面用安装器一键完成，不再手工设环境变量）**：
  1. 安装包 `tools/Codex-UC-Install.cmd`（等价 `tools/install-host-plugin.cmd --host=codex --native-steer`，或仓库内 `node scripts/bundle/install-host-plugin.mjs --host=codex --native-steer`）。仅支持当前 Windows 用户的 Codex Desktop，拒绝临时 `--codex-home`。
  2. 它先装 UC 的 MCP 与钩子，再调 `host/codex/desktop-proxy.ps1 -Action Install`：按 launcher 源码 + `app-server-proxy.mjs` + node 路径的哈希把启动器、转发器、`node.txt` 版本化复制到 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\<id>\`，用系统自带 `csc.exe /define:UC_DESKTOP` 编出 `uc-codex-proxy-launcher.exe`（`UC_DESKTOP` 模式自带同目录 `app-server-proxy.mjs` 与 `node.txt`，无需 `UC_CODEX_REAL_EXE`/`UC_CODEX_PROXY_NODE`；真 exe 自动定位：先找运行中的 `ChatGPT.exe` 所属 `WindowsApps\OpenAI.Codex_*\app\resources\codex.exe`，找不到再取 `%LOCALAPPDATA%\OpenAI\Codex\bin\*\codex.exe` 最新者；同目录缺 proxy/node 时退回直连真 exe），并在新临时 `CODEX_HOME` 里起一次 `app-server` 做 `/status`+`initialize` 冒烟，通过后写用户级 `CODEX_CLI_PATH` 指向该启动器；已有其他 `CODEX_CLI_PATH` 覆盖时保留原值并报错，不硬盖。同时在桌面建「Codex 无代理启动.lnk」。
  3. **从托盘完全退出 Codex，再用原图标启动**。启动后 `codex.exe` 的父进程应是 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\<id>\uc-codex-proxy-launcher.exe`，`/console/status` 的 `appServerProxy.available` 应为 `true`。升级 UC 代理后重新运行安装入口即可。
  4. 仓库里手工接法仍可用：`CODEX_CLI_PATH=<启动器 exe 绝对路径>`、`UC_CODEX_REAL_EXE=<真 codex.exe 绝对路径>`（两者必须不同文件）——这是开发版启动器的默认路径解析方式。
- **回退**：
  - 一键：`Codex-UC-Remove.cmd`（= `--host=codex --native-steer --uninstall`）→ 撤销 UC 管理的 `CODEX_CLI_PATH`、删桌面「Codex 无代理启动」快捷方式，并卸 MCP/钩子；然后完全退出重开 Codex。
  - 只撤代理：Windows PowerShell 运行 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\desktop-proxy.ps1 -Action Remove`。
  - 临时不带代理启动一次：双击桌面「Codex 无代理启动」快捷方式（`desktop-proxy.ps1 -Action Bypass`，只在 Codex 完全退出后可用，清空本进程环境变量直连 `ChatGPT.exe`，不改用户配置）。
  - 版本化目录留在 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\` 不删，避免影响仍在运行的进程。

### 桌面回调自动监听（`mcp-entry.mjs` + `lib/desktop-wake.mjs`）

转发器可用时，MCP 入口（`mcp-entry.mjs`）拉起 Rust MCP 后异步调用 `attachDesktopWake(cfg)`：先 `proxyStatus` 确认 `available`，再在 `127.0.0.1:19393`（`CONSOLE_CALLBACK_PORT`，设 `0` 关闭）起共享唤醒监听，向控制面登记 `host`。同一桌面多个 MCP 会话只有一个持有监听，持有者退出后其余会话约 5 秒内接管；注册成功后 60 秒续报。旧 `wake-daemon.mjs` 只保留兼容回调，不负责记忆维护。单测：`node --test host/codex/desktop-wake.test.mjs`（一次注册、会话退出后转移所有权、退出后端口关闭）。

### 插件侧（`wake-endpoint.mjs`）行为

### 代理进程还在，唤醒却返回 `no-proxy`

共用同一个状态目录的代理由最先登记且仍存活的实例持有控制口。后启动的短时实例不覆盖登记，结束时只清理 PID 与令牌都属于自己的文件。

代理启动时及每 2 秒检查一次 `stateDir/app-server-proxy.json`。子进程和监听都正常时，若登记缺失，代理通过同目录临时文件和硬链接竞争登记。对于有效格式的旧登记，只有系统明确报告原 PID 不存在才可接管，接管前再次核对 PID 和令牌。超时、权限不足、其他服务或格式异常的登记不会被抢占。

遇到 `no-proxy` 或 `proxy-unreachable`，等待一个周期再查 `/console/status` 的 `state.appServerProxy.available`。若仍不可用，核对桌面加载的代理版本、进程与端口、状态目录写权限和硬链接支持。登记含令牌，排查时避免复制文件内容。恢复登记不会自动重放失败的请求，需另查对应事件的投递回执。

### 状态与投递

`/console/status` 每次现读 `stateDir/app-server-proxy.json` 并问转发器：

转发器可用时，`deliveryCapability` 为 `steer-or-idle-queue`，不可用时为 `queue-only`。

`POST /console/wake`先问忙闲再决定，**不按 purpose 区别对待**：

- **忙**：校验 `threadId` 在活跃 + `expectedTurnId` 等于活跃轮 → 原生 `turn/steer`；
  成功回 `ok:true, stage:"steered", deliveryMode:"steer", turnId, expectedTurnId`；
  错轮 / 活跃轮 id 未知 / app-server 拒绝 / 超时 → `ok:false`（`turn-mismatch` / `active-turn-unknown` / `steer-rejected` / `steer-timeout` …），**绝不回落写队列**。
- **空闲**：保留原空闲队列唤醒；回执统一带 `deliveryMode:"idle-queue-start", delivered:true`。
- **状态不明**（无转发器/超时）：`ok:false`（`no-proxy` / `proxy-status-timeout` …），不猜空闲、不写队列。
- **去重**：同一 `eventId`在途时并发第二个回 `ok:false inflight`（不会两个都报成功）；
  已成功送达过的重推回 `ok:true, duplicate:true` 并沿原 `deliveryMode`（`steer` 或 `idle-queue-start`）。

`console-shared::wake::deliver_wake` 不再因 `wakeQueueDb` 直写 `queued_items`（见其文件头注释）：
办公室唤醒通过插件 HTTP 接口判定投递方式。

### Office v2 回执回查与工作区采集

- **只读回执回查**：`GET /console/wake/receipt?deliveryId=...`（受 `internal.token` 保护），对 `queued`/`accepted`/`unknown` 实时查本地历史库 `thread_items` 升级为 `delivered`（带 `turnId`/`itemId`），绝不重发唤醒。
- **工作区采集**：`lib/workspaces.mjs` 读取 `~/.codex/state_5.sqlite`（`projects` + `project_roots` + 未归档 `threads`）并结合 `~/.codex/.codex-global-state.json` 的 `thread-project-assignments` 与 `local-projects` 旧 `rootPaths`，完整保留 0 会话项目及改根后旧会话归属。

### 验证

| 脚本 | 类型 | 内容 |
|---|---|---|
| `node tools/test-codex-app-server-proxy.mjs` | **模拟** | 透明转发、凭据闸门、忙闲生命周期、错轮/拒绝/超时/异常、登记丢失恢复、保留其他实例登记、客户端模块 |
| `node tools/test-wake-purpose.mjs` | **模拟** | 插件三入口（含假 app-server + 真 HTTP）；78 项 |
| `node tools/test-codex-steer-isolated-real.mjs` | **隔离真机** | 真 `codex.exe app-server`（临时 `CODEX_HOME`，只读 config）经转发器：initialize/thread/轮内 steer/结束后拒绝 |
| `node tools/test-codex-proxy-launcher.mjs` | **隔离真机 + 启动器** | 桌面同款 Node spawn 直启 `.exe`：非 app-server 子命令短路、`-c` 参数拼接、含空格/中文路径、拆包/UTF-8 stdio、缺环境变量报错、关 stdin 后无孤儿。31 项 |
| `node --test host/codex/desktop-wake.test.mjs` | **模拟** | 回调自动注册一次、第二个 MCP 不重复注册、持有者退出后接管、全部退出后端口关闭 |
| 正式桌面（2026-12-18 02:05 实测） | **已接入** | `CODEX_CLI_PATH` 指向 `CodexProxy\<id>\uc-codex-proxy-launcher.exe`，`codex.exe` 父进程是 `app-server-proxy.mjs`；`/console/status` 报 `appServerProxy:{available:true,state:"active"|"idle"}`、`deliveryCapability:"steer-or-idle-queue"`。**真实对话中的同轮 steer 采纳效果仍待实测** |

> 部署时先接通桌面转发器，再切换服务构建。代理不可用时无法投递，回退需同时恢复对应服务构建。

## B 站私信自动交接

Codex 使用提示提交、工具结束和 Stop 交接换会话钩子。新安装使用 `handover-hook.mjs`；旧 `wrapup-hook.mjs` 仅为兼容转发，不再催记或访问旧收尾状态库。提示提交钩子识别办公室送来的 B 站私信事件，从 Codex 会话 transcript 的最新用量记录判断是否达到阈值。读取不到用量时继续处理私信。默认阈值为 70%，可在本目录的 config.json 用 biliAutoThresholdPercent 调整。biliAutoHandover 控制提醒，biliAutoSwitch 控制提醒是否要求换会话。

旧会话回复私信后写交接并结束本轮。Stop 钩子只对本轮已成功写交接的自动触发执行续接。用户明确要求手动换会话时，写完交接后在本轮最后一行加上「【Codex 换会话】」。Stop 钩子用独立工作进程执行换会话，并在状态目录的 switch-after-stop.jsonl 记录结果。该进程通过本机 App Server 在同一工作区创建新会话，登记后投递「看交接（自动）」，并确认开场进入会话历史。新会话读开场说明、竞争档和自己的交接后，再自行绑定办公室。Windows 下，开场回合结束且独立 App Server 退出后，通过 Codex 桌面链接打开接续会话，使桌面端加载已绑定的会话并消费队列。正常唤醒继续使用桌面队列。

已运行中的旧版 MCP 需要重新加载才会提供新版 memory_call 路由。实机验收包括压缩前提醒、实际私信回复、新会话接管和后续办公消息送达。

## 离线用量与上下文上报

- `lib/usage-reporter.mjs` 离线增量扫描 `$CODEX_HOME/sessions/` 与 `$CODEX_HOME/archived_sessions/` 的原生 rollout `.jsonl`（按 `mtime/size` 缓存于 `codex-usage-cache.json`，按 `session_meta.id` 跨续文件去重取 max 并按天算增量，含子代理 rollout），由 `mcp-entry.mjs` 启动时与每 5 分钟周期上报至办公室 `POST /api/usage`（2026-12-29 起；旧 `wake-daemon.mjs` 兼容保留但不再随 Codex 启动）。
- `emotion-hook.mjs` 在 `Stop` 钩子复用 `lib/bili-auto.mjs` 的 `readContextUsage` 向 `POST /api/context` 上报当前会话上下文占用（失败静默，不阻断回合）。回归：`node tools/test-host-usage-reporters.mjs`。
