# UC 0.1.3

在 0.1.2 基础上补齐桌面端多远程成员可视化配置、修复办公室引用回复收件人、加固多目标邮件唤醒队列与宿主维护回执。

---

## 下载

| 文件 | 说明 |
|---|---|
| `UC_0.1.3_x64-setup.exe` | Windows x64 安装程序，约 57 MB |

双击安装，按用户装到 `%LOCALAPPDATA%\UC`，**不需要管理员权限**。

从 0.1.2（或更早版本）升上来会保留你的数据（`local\` 目录不受影响）。

---

## 这版改了什么

### 桌面端体验与多远程成员配置

- **设置页支持多目标远程唤醒**：在「远程成员邮件唤醒」卡片中支持直接增删远程成员 `targets`（编辑成员 `id`、收件邮箱 `to`、可选主题前缀 `subjectPrefix`），并暴露可选 `Proxy` 输入框。
- **OAuth 凭据与旧版兼容**：兼容读取并同步更新 `oauth` 嵌套字段；旧版仅含顶层 `to` 的配置打开时自动映射为 `dot` 目标，保存时保留文件中其它自定义扩展字段。
- **办公室引用回复定向收件人**：在办公室消息列表点击「引用回复」某位成员的消息时，自动将该消息发件人设为当前收件人，不再默认沿用 `@全体`（`@all`）群发。

### 邮件唤醒与宿主稳定性修复

- **防止唤醒队列队头阻塞**：`console-office` 在遇到未配置目标或凭据无效的队头条目时同样进入指数退避，不再饿死队列中其余健康的远程成员（如 `dot` / `gemini`）。
- **邮件主题前缀清洗**：`subjectPrefix` 自动剥离 `\r`/`\n` 等控制字符并限长 80 字符，避免邮件头格式异常。
- **宿主插件维护回执修复**：修复 `host/plugin/lib/index.js` 中 `notifyToken` 局部变量作用域错误导致的 `ReferenceError`，恢复维护通知回执上报。
- **性能与并发加固**：
  - `console-memory` 的 `/remember` 将向量编码移出 `main_db` / `handover_db` 锁外并通过 `spawn_blocking` 执行，缩短持锁窗口；
  - `console-garden` 异步上传资源 `put_asset` 改用唯一随机 `.part` 临时文件后再原子改名，消除同 ID 并发上传竞态。

---

## 已知限制

- 首次启动需要下载约 41 MB 的模型文件才能启用语义检索；不配也能用，退回关键词检索。
- 桌面需要 WebView2 Runtime（Win10/11 一般自带）。
- 宿主插件需按 `host/安装包接入说明.md` 接入对应 AI 宿主。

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
