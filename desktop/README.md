# 统一控制台 4.0 · WPF 桌面端 (`desktop/`)

基于 [WPF UI](https://github.com/lepoco/wpfui) 的 Fluent 模板（`net10.0-windows`）构建。界面库通过 NuGet 包引用，三个包都是 4.3.0 版本，许可证副本见 [LICENSE-WPFUI.txt](./LICENSE-WPFUI.txt)。

编译不需要另外准备上游仓库，`dotnet build` 会自动拉包：

```powershell
dotnet build desktop\UnifiedConsole.Desktop.csproj -c Release
```

## 快速运行

```powershell
# 直接打开桌面端：首屏即办公室聊天窗口，并由前端作为父进程拉起后端托管子进程
dotnet run --project desktop\UnifiedConsole.Desktop.csproj

# 仅跑只读 HTTP 接口冒烟（需后端已就绪）
dotnet run --project desktop\UnifiedConsole.Desktop.csproj -- --smoke-api
```

## 页面结构与交互

| 页面 / 模块 | 当前状态 | 说明 |
| --- | --- | --- |
| **办公室 (`OfficePage`)** | 启动默认页 · 已接真实接口 | Discord 三栏骨架：左栏频道与过滤、中间紧凑群聊流（同人合并、长文折叠、Thread 阅读全文、文件收件箱 `# 文件收件箱`、引用回复、带 `time`/`data.task`/`timeout` 的任务派发校验、`🤏 掐豆馅`）、右侧成员名单。点成员卡「详情 ›」进入**成员二级页面**（会话绑定保留 `host` 与 409 版本冲突处理 + 情绪状态与设置 + 跳转永久层）。 |
| **记忆库 (`MemoryPage`)** | 真实检索、永久层、逐条历史与后台任务 | 「共享检索与目录」对接 `/recall`、`/list`、`/get` 和 `/catalog (write:false)`。「永久层」显示实际注入预算，支持查看和恢复所选条目的历史版本。「整理与做梦任务」通过 `/tasks` 展示真实任务状态和提交结果。整份永久层恢复仍待实现。 |
| **终端与日志 (`LogsPage`)** | 已接真实进程与日志接口 | 左侧内嵌命令行窗口实时输出托管子进程 stdout/stderr 并支持直接执行命令；右侧 `/logs` 增量轮询与服务启停/单路重试控制；点窗口右上角关闭会最小化到**系统托盘**保持后端存活，从托盘点「退出（同时关闭后端）」才回收子进程。 |
| **设置 (`SettingsPage`)** | 连接配置真实，收尾提醒 Mock | 支持一键切换开发实例 (`29395/27887/29391`) 与生产实例 (`19395/8787/19391`)、端口与 `X-Office-UI` 口令配置；按 Agent 收尾提醒暂用 Mock。 |
