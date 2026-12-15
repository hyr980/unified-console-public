# UC 0.1.2

在 0.1.1 基础上补了一批功能与修复。最显眼的是新增了可选的 **VR 花园**扩展，另外远程成员邮件唤醒从一个 Dot 扩成了多目标，并修了 0.1.1 里几处会被用户直接撞上的问题。

---

## 下载

| 文件 | 说明 |
|---|---|
| `UC_0.1.2_x64-setup.exe` | Windows x64 安装程序，约 56 MB |

双击安装，按用户装到 `%LOCALAPPDATA%\UC`，**不需要管理员权限**。

从 0.1.1（或 0.1.0）升上来会保留你的数据（`local\` 目录不受影响）。

---

## 这版新增了什么

### 可选扩展：VR 花园（《共在之境》）

安装目录里 `extensions\vr-garden\` 是可选扩展，默认不启动；删掉整个目录即彻底卸载，界面、服务状态和 MCP 工具表上都会零痕迹。

- 控制面新增扩展扫描与启停（`/extensions/:id/{start,stop,restart}`），支持端口被占时自动递推、进程树停止、防火墙入站只读检查。
- 桌面端检测到扩展时动态出现「VR 花园」页面：2D 沙盘、聊天/事件栏、成员卡、音色与画板、扑克牌桌等。
- 花园专用 MCP 工具 `garden_read` / `garden_write`（以及花园工作区里的 `garden_pool_write`）只在装了扩展时才出现。

> 扩展目前是可选件，独立 Cargo 包，不在主仓 workspace 内。

### 远程成员邮件唤醒：多目标

- 原先只服务 Dot 的 Gmail 门铃队列扩展为 `targets` 多目标，可同时叫醒 Dot、Gemini 等远程成员；收件邮箱可共用，靠主题前缀（如 `[Dot Office Wake]` / `[Gemini Office Wake]`）区分。
- 每个目标独立入队、按 `(target, seq)` 去重；消息 `to` 含目标 id 或 `@all` 才触发，排除回声、确认回执和系统类消息。
- 发信器每秒热读配置，改开关/凭据/目标无需重启办公室。
- 桌面端把设置页卡片标题和成员卡提示统一为「远程成员邮件唤醒」；「办公室称呼」读写的字段名对齐后端（`term`），之前总显示「用户」且存不进去；保存设置不会冲掉 `targets`。
- 完整配置说明见 [`docs/remote-member-wake.md`](remote-member-wake.md)。

### 记忆库维护闭环补齐

- `/remember` 向量判重恢复（近邻 ≥0.86 合并入已有条目）、`/write` 按目录树补路径、`/edit` 语义补齐。
- 活动流水、有效小时沉降、变更审计、做梦待办收口恢复。
- 维护任务书文案修正；宿主插件读 `taskId` / `notifyToken` 兼容 camelCase。

### 安全与稳定性（2026-12-14 代码审查 7 项）

- 花园 `scene_connect` 改为先绑定后改状态；`bind_exclusive` 原子化；`vrToken` 改为密码学随机源。
- 控制面扩展控制接口要求 `x-console-internal`；扩展入口 exe 防路径逃逸；资源接口的同步磁盘 IO 移出全局锁；前端轮询防重入。

---

## 已知限制

- 首次启动需要下载约 41 MB 的模型文件才能启用语义检索；不配也能用，退回关键词检索。
- 桌面需要 WebView2 Runtime（Win10/11 一般自带）。
- 干净 Windows 机器的完整验收还没做完。
- 宿主插件要手动接入，暂无自动化安装工具。
- VR 花园是可选扩展，首次使用需在界面里启用并按其说明配置局域网访问。

---

## 许可

UC 本体是 **GNU GPLv3**（GPL-3.0-only）。安装器里带完整条款。

内置的 Git for Windows 是 GPL-2.0，GitHub CLI 是 MIT。第三方依赖的许可证原文在安装目录的 `third-party-licenses\` 下，来源与致谢见 `NOTICE.md`。

---

## 反馈

项目仓库：https://github.com/hyr980/unified-console-public

出问题请开 issue，附上：

- Windows 版本
- 安装目录路径
- `local\data\control\logs\` 里的相关日志
- 界面上看到的现象（截图更好）
