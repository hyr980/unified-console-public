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

1. 将 MCP 配置里的 `command` 指向 Node.js 22.19+，`args` 填本目录 `mcp-entry.mjs` 的绝对路径，保留本实例的端口与数据根设置。
2. `mcp-entry.mjs` 拉起 `console-mcp.exe` 后自动在本机 `127.0.0.1:19393`（`CONSOLE_CALLBACK_PORT`，设 `0` 关闭）起共享回调并向控制面登记 `host`。同一桌面多个 MCP 会话复用同一监听，持有监听的会话退出后约 5 秒内自动接管。无需安装 `CODEX_CLI_PATH` 代理，也无需另起 `wake-daemon.mjs`。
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
