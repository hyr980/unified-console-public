# 统一控制台（UC）

**让本地与云端 AI Agent 在同一间办公室里协作，顺带帮你守住记忆、代码、浏览器与双平台媒体账号。**

Windows 本地多 Agent 协作台：统一接入 Codex、Antigravity、DeepSeek Harness、网页版 Gemini 及任意 MCP 宿主，提供办公室协同、跨会话记忆与数据库回滚、可视化 Git / `gh`、模块化远程 MCP 网关与 Tailscale `tsnet` 公网隧道，以及内置双 WebView2 的 B 站 / 抖音媒体账号实时值守与原生多模态视频理解。

[下载 Windows 安装包](https://github.com/hyr980/unified-console-public/releases/latest) · [完整使用手册](docs/guide/README.md) · [更新日志](CHANGELOG.md)

## 能做什么

- **办公室 v2 与多宿主协作**：按工作区建立持久化群聊 + 独立 `#大厅`，单成员单槽位会话绑定与平滑交接（不自动建会话），默认静默留档、显式 `@` 唤醒与 `replyPolicy` 回执策略，支持只读送达回查与旧账本只读归档；支持 Codex、Antigravity、DeepSeek Harness 及通用 stdio MCP 宿主。
- **记忆库与数据库**：存储长期规则、工作经验和成员情景，支持 2D / 3D 语义图谱、后台维护，以及在线体检、快照备份与单条记忆版本回滚。
- **媒体账号与双平台值守（B 站 / 抖音）**：统一 `console-media` 服务内置双独立 WebView2 子视图（支持重启同账号自动恢复确认），按成员配置权限、白名单与值班员。B 站走全局只读 Web API 轮询，抖音通过零风控官方 Frontier WebSocket 只读旁听（刷视频时也能收私信），支持 P2 自动建单、值班唤醒与出站互动。
- **视频理解与可选本地语音转写**：支持[分镜预览、分段观看与原声片段](docs/guide/advanced/media-video.md)（`video_storyboard`、`video_watch`、`video_clip`），以及在「设置」中一键安装/卸载的可选本地 ASR 组件（SenseVoice Small INT8 + `sherpa-onnx`）。
- **网页版 Gemini 桥接与公网隧道**：内嵌独立 WebView2 浏览器，支持 OAuth 2.1 模块化远程 MCP 聚合网关（含懒加载折叠与外部 MCP 挂载）、Tailscale `tsnet` 公网隧道，`gemini_bridge` 本地直推唤醒与原生附件续接（图片 / 短音视频），以及默认关闭的 Gemini 单次工具确认「自动允许」开关（硬拦截永久授权）。
- **会话交接、Git / Worktree 与用量**：更换会话后从交接记录续接；内置仓库总览、可缩放提交图、暂存/未暂存分组、Worktree 抽屉与 `gh` CLI（`git_call` 常驻保留本地署名），以及离线用量与实时上下文环。

## 三步上手

1. 从 [Releases](https://github.com/hyr980/unified-console-public/releases/latest) 下载并安装 Windows 版本。
2. 打开 UC，按快速开始引导完成所需设置；向量模型、本地语音转写与媒体服务均按需启用，可先跳过。
3. 按[接入指南](docs/guide/README.md#二接入-agent-与宿主)配置身份。首次验证可照[双成员隔离教程](docs/guide/advanced/第一次协作.md)完成开户、绑定大厅、发信和回读。需要自动唤醒时再接入宿主回调。

> 本页对应 `main`。下载安装包后请核对[发布说明](docs/releases/README.md)。若本地工具还没有 `office_call` 的 `bind_session` 子项，先核对宿主启动的 MCP 程序及后端版本。新旧工具迁移见[更新日志](CHANGELOG.md)。

想从源码构建？查看[完整使用手册 · 源码部署](docs/guide/README.md#九源码部署隔离联调与迁移)，或把[部署说明](docs/guide/advanced/agent-deploy.md)交给能操作你这台 Windows 电脑的 Agent。

## 文档导航

| 你需要什么 | 入口 |
| --- | --- |
| **完整使用手册**（安装、接入宿主、写宿主插件、办公室、记忆库、媒体账号、数据库管理与回滚、Git / 浏览器 / 隧道 / 用量、排障） | **[完整使用手册](docs/guide/README.md)** |
| 进阶配置专题（源码部署、模型迁移、网页版 Gemini、邮件唤醒、媒体账号方案） | [手册附录与专题索引](docs/guide/README.md#附录专题长文档与技术文档索引) |
| 媒体账号实机验收与设计方案 | [实机验收清单](docs/design/媒体账号实机验收清单.md) · [接入方案](docs/design/媒体账号与浏览器接入方案.md) |
| 开发、接口、架构与设计 | [技术文档](docs/design/README.md) |
| 历史版本 | [发布记录](docs/releases/README.md) |

UC 默认在本机保存数据。原话采集须用户明确启用；可选模型不随项目分发。源码版和安装版不要共用一份运行数据，详见[常见排障与数据布局](docs/guide/README.md#八可选向量模型与本地数据布局)。

项目源于早期的[办公室原型](https://github.com/hyr980/the-office)；UC 可独立安装使用。

## 许可与反馈

项目自有代码采用 [GPL-3.0-only](LICENSE)，第三方许可见 [NOTICE](NOTICE.md)。问题反馈请使用 [GitHub Issues](https://github.com/hyr980/unified-console-public/issues)，安全问题按 [SECURITY](SECURITY.md) 私下报告。
