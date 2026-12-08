# Codex 宿主接入

## 主动查办公室和记忆库

先按 [Windows 部署指南](../../docs/deploy.md) 编译 Rust 后端并启动控制面。只需要主动调用 MCP 工具时，使用 [Codex MCP 配置示例](../../docs/4.0接入候选/codex.toml)，把端口和数据根改成目标实例的实际配置。默认数据根是仓库里的 `local/data`。

## 普通新会话的开场

保留现有的情绪和收尾钩子。在启用了同一套统一 MCP 的 Codex 配置里，把下面的 `SessionStart` 项合并进 `hooks.json` 的 `hooks` 对象（已有同名项就追加，不要覆盖），并把脚本路径换成实际绝对路径：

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

## 让办公室定向唤醒 Codex 桌面聊天

1. 在 Codex 桌面端打开目标聊天，让桌面端初始化自己的队列库。启用唤醒需要办公室与 Codex 在同一台机器，且办公室进程能访问该库。
2. 将 MCP 配置里的 `command` 指向 Node.js 22.19+，`args` 填本目录 `mcp-entry.mjs` 的绝对路径。保留本实例的端口与数据根设置。启动器会拉起编好的 Rust MCP，在发现 Codex 目录下已有 `queue_1.sqlite` 时向控制面登记队列路径。控制面晚启动时，启动器会重试登记。若队列尚未创建，启动器会清除该成员先前登记的队列路径。队列创建后重新加载 MCP 以登记路径。
3. 用 `console_whoami` 核对已登记的 `wakeQueueDb`，再把真实聊天 ID 和工作区绑定到办公室。先在隔离实例验证定向消息入队、目标桌面聊天开始新一轮、聊天读取到消息正文。
4. 办公室通过 SQLite 写入队列，Codex 桌面端负责消费。办公室的 `direct-queue` 回执表示入队成功。以目标聊天实际收到提示为送达验收依据。

默认接入使用桌面队列。仓库保留的 `wake-daemon.mjs`、`ensure.mjs` 和 `19393` HTTP 回调属于旧接法，其中还包含空闲收尾逻辑，现有部署切换前应单独验证该行为。

## B 站私信自动交接

Codex 沿用已登记的提示提交、工具结束和收尾钩子。提示提交钩子识别办公室送来的 B 站私信事件，从 Codex 会话 transcript 的最新用量记录判断是否达到阈值。读取不到用量时继续处理私信。默认阈值为 70%，可在本目录的 config.json 用 biliAutoThresholdPercent 调整。biliAutoHandover 控制提醒，biliAutoSwitch 控制提醒是否要求换会话。

旧会话回复私信后写交接，完成竞争档收尾并结束本轮。Stop 钩子只对本轮已成功写交接的自动触发执行续接。用户明确要求手动换会话时，写完交接及竞争档后在本轮最后一行加上「【Codex 换会话】」。Stop 钩子用独立工作进程执行换会话，并在状态目录的 switch-after-stop.jsonl 记录结果。该进程通过本机 App Server 在同一工作区创建新会话，登记后投递「看交接（自动）」，并确认开场进入会话历史。新会话读开场说明、竞争档和自己的交接后，再自行绑定办公室。Windows 下，开场回合结束且独立 App Server 退出后，通过 Codex 桌面链接打开接续会话，使桌面端加载已绑定的会话并消费队列。正常唤醒继续使用桌面队列。

已运行中的旧版 MCP 需要重新加载才会提供新版 memory_call 路由。实机验收包括压缩前提醒、实际私信回复、新会话接管和后续办公消息送达。
