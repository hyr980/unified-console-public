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

## 让办公室定向唤醒 Codex 桌面聊天（官方 `codex queue` CLI）

1. 新安装器（`scripts/bundle/install-host-plugin.mjs --host=codex`）优先探测支持纯 Rust 运行时的 `console-mcp --probe-codex-host` → `uc-codex-host-v2`，直接写入 `command = "<console-mcp>"`、`args = ["--codex-host"]`，**不再依赖 Node 或 `UC_CODEX_NODE`/`UC_CODEX_JOB`**；`hooks.json` 直接调用 `console-mcp --codex-handover-hook` / `--codex-emotion-hook`（支持 `--codex-opening-hook`、`--codex-garden-busy-hook` 与 `--codex-switch-after-stop`）。
2. 若只存在旧版 `uc-codex-host-v1` 二进制，安装器仍保留 `UC_CODEX_NODE`/`UC_CODEX_JOB` 与 `host-job.mjs` 兼容模式；两者都不存在时沿用 `mcp-entry.mjs`。启用回调后自动在本机 `127.0.0.1:19393`（`CONSOLE_CALLBACK_PORT`，设 `0` 关闭）起共享回调并向控制面登记 `host`。同一桌面多个 MCP 会话复用同一监听，持有监听的会话退出后约 5 秒内自动接管。无需安装 `CODEX_CLI_PATH` 代理，也无需另起 `wake-daemon.mjs`。
3. 登记真实聊天 ID 和工作区并在目标房间绑定（`console_bind_session({purpose:"office",roomId,sessionId})` 或 UC 成员卡），用 `office_call({tool:"list_members",args:{roomId}})` 核对本人 `active_session_id`。
4. **唤醒与回执**：Office v2 通过本机 HTTP `POST /console/wake` 交给 Codex 适配器，适配器自动探测本机官方 `codex.exe`（优先 Windows Store `OpenAI.Codex` 安装包，其次 `%LOCALAPPDATA%\OpenAI\Codex\bin` 与 `PATH`，显式覆盖用 `CODEX_EXE`，并强制剥离旧 `CODEX_CLI_PATH`），执行：
   `codex queue --thread <sessionId> --message <wakeText>`
   Codex 桌面端会自动消费队列并在前端实时同步开始新一轮。`queued` 表示已成功入队；实际送达通过只读 `GET /console/wake/receipt?deliveryId=...` 查本地 `thread_history_1.sqlite` 的 `thread_items` 升级为 `delivered`（带 `turnId`/`itemId`），绝不重发。

### 清理旧版桌面代理（如曾安装过）

2026-12-30 起 Codex 唤醒已完全切换为官方 `codex queue` CLI，不再需要侵入式 `CODEX_CLI_PATH` / `uc-codex-proxy-launcher.exe` 代理。若本机之前装过旧代理，运行 `host/codex/desktop-proxy.ps1 -Action Remove`（或 `%LOCALAPPDATA%\UnifiedConsole\CodexProxy\desktop-proxy.ps1 -Action Remove`）即可安全撤销用户级 `CODEX_CLI_PATH` 并删除桌面快捷方式，完全退出重开 Codex 后即恢复纯官方进程。

### 工作区采集

- `lib/workspaces.mjs` 读取 `~/.codex/state_5.sqlite`（`projects` + `project_roots` + 未归档 `threads`）并结合 `~/.codex/.codex-global-state.json` 的 `thread-project-assignments` 与 `local-projects` 旧 `rootPaths`，完整保留 0 会话项目及改根后旧会话归属。

### 验证

| 脚本 | 类型 | 内容 |
|---|---|---|
| `node --test host/codex/desktop-wake.test.mjs` | **模拟** | 无代理直接自动监听并注册一次、第二个 MCP 复用、持有者退出后接管、`/console/status` 报 `cli-queue` |
| `node host/codex/office-v2-wake.test.mjs` | **模拟** | 官方 `codex queue` CLI 鉴权、并发幂等去重、剥离 `CODEX_CLI_PATH`、静音/失败处理、持久化去重与只读 `GET /console/wake/receipt` 历史库升级 |

## B 站私信自动交接

Codex 使用提示提交、工具结束和 Stop 交接换会话钩子。新安装使用 `handover-hook.mjs`；旧 `wrapup-hook.mjs` 仅为兼容转发，不再催记或访问旧收尾状态库。提示提交钩子识别办公室送来的 B 站私信事件，从 Codex 会话 transcript 的最新用量记录判断是否达到阈值。读取不到用量时继续处理私信。默认阈值为 70%，可在本目录的 config.json 用 biliAutoThresholdPercent 调整。biliAutoHandover 控制提醒，biliAutoSwitch 控制提醒是否要求换会话。

旧会话回复私信后写交接并结束本轮。Stop 钩子只对本轮已成功写交接的自动触发执行续接。用户明确要求手动换会话时，写完交接后在本轮最后一行加上「【Codex 换会话】」。Stop 钩子用独立工作进程执行换会话，并在状态目录的 switch-after-stop.jsonl 记录结果。该进程通过本机 App Server 在同一工作区创建新会话，登记后投递「看交接（自动）」，并确认开场进入会话历史。新会话读开场说明、竞争档和自己的交接后，再自行绑定办公室。Windows 下，开场回合结束且独立 App Server 退出后，通过 Codex 桌面链接打开接续会话，使桌面端加载已绑定的会话并消费队列。正常唤醒继续使用桌面队列。

已运行中的旧版 MCP 需要重新加载才会提供新版 memory_call 路由。实机验收包括压缩前提醒、实际私信回复、新会话接管和后续办公消息送达。

## 离线用量与上下文上报

- `lib/usage-reporter.mjs` 离线增量扫描 `$CODEX_HOME/sessions/` 与 `$CODEX_HOME/archived_sessions/` 的原生 rollout `.jsonl`（按 `mtime/size` 缓存于 `codex-usage-cache.json`，按 `session_meta.id` 跨续文件去重取 max 并按天算增量，含子代理 rollout），由 `mcp-entry.mjs` 启动时与每 5 分钟周期上报至办公室 `POST /api/usage`（2026-12-29 起；旧 `wake-daemon.mjs` 兼容保留但不再随 Codex 启动）。
- `emotion-hook.mjs` 在 `Stop` 钩子复用 `lib/bili-auto.mjs` 的 `readContextUsage` 向 `POST /api/context` 上报当前会话上下文占用（失败静默，不阻断回合）。回归：`node tools/test-host-usage-reporters.mjs`。

## 个人 Dot 直连（实验）

在与宿主插件相同的 UC 数据根、端口配置和 Codex 登录环境下，从仓库根目录运行。首次登记会访问当前账号的个人 Dot 资料并加入 UC 大厅。每个账号单独登记。

- 新成员运行 `console-mcp --codex-dot enroll`（旧脚本兼容入口：`node host/codex/dot.mjs enroll`）。
- 复用已有远程卡时显式指定成员 ID，例如 `console-mcp --codex-dot enroll dot`。先确认这张卡属于当前个人 Dot。
- 在远程 MCP 网关选择返回的成员 ID 并通过该 Dot 的 `console_whoami` 核对。网关的调用身份依赖网关配置。多个成员应使用各自的授权入口。
- 在目标房间加入这张远程卡。Codex 插件的本地回调监听器需要在线。直连按当前登录身份重新获取个人房间，收到服务端回执后标记 accepted，办公室读原文后才确认已读。
- 直连期间该卡的办公室 V2 唤醒优先使用插件，离线或结果不明时不会自动补发邮件。运行 `console-mcp --codex-dot disable <成员ID>` 停用直连并保留成员身份，后续唤醒恢复原有远程路由。

插件使用本机 Codex CLI 的登录查询和个人 Dot 消息服务，兼容性取决于客户端版本。隔离测试命令为 `node --test host/codex/dot.test.mjs`。


### Codex stdio 网络环境

纯 Rust 宿主通过 Codex 的 env_vars 白名单继承用户已有的 HTTP_PROXY、HTTPS_PROXY、ALL_PROXY 和 NO_PROXY，不写入代理值或凭据。Codex 默认不把这些环境变量传给 stdio MCP；若依赖代理联网，缺失白名单会使远程通知预检超时。安装器在自管段缺少 env_vars 时自动补齐，已有自定义名单保留；自行管理的 MCP 段可按需加入这些变量名。UC 本地回调仍使用无代理的环回连接。

直连投递返回的状态保持 accepted / offline / unknown，新增可记录的有限诊断类别（预检阶段、HTTP 状态码、回执查询未找到、传输失败）。不记录响应正文、令牌、身份标识或消息内容；unknown 不进行自动再提交，不能理解为未送达或送达。办公室仅持久化白名单内的诊断字段。
