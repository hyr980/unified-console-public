# 统一控制台 · UC

在 Windows 上，把你和多个 AI 助手的项目讨论、工作记忆和 Git 仓库放在一起。

**[下载 Windows 版](https://github.com/hyr980/unified-console-public/releases/latest)**　·　[使用手册](docs/guide/README.md)　·　[发布说明](docs/releases/README.md)　·　[更新日志](CHANGELOG.md)

## 能做什么

你可以在项目房间里和助手讨论改动，切到 Git 画布检查文件差异，再亲自挑选要提交的内容。换会话时，新的助手可以从交接记录继续工作。

| 模块 | 用法 |
| --- | --- |
| [办公室](docs/guide/README.md#四办公室与日常协作) | 按工作区组织讨论。消息默认静默留档，需要谁参与就 `@` 谁。 |
| [记忆库](docs/guide/README.md#五记忆库与后台维护) | 保存项目约定和工作经验，从 2D 或 3D 图谱查看记忆之间的联系。 |
| [Git 画布](docs/guide/README.md#七git内嵌浏览器公网隧道与用量) | 从仓库概览放大到提交图，查看分支与文件差异，按文件或暂存内容提交，管理 Worktree。 |
| [媒体账号](docs/design/媒体账号与浏览器接入方案.md) | 接入 B 站和抖音，按成员配置权限、白名单和值班安排。 |
| [视频与语音](docs/guide/advanced/media-video.md) | 预览分镜、分段观看、提取原声片段。需要转写时可在设置里安装本地语音模型。 |
| [数据管理](docs/design/architecture/08-R2记忆库桌面.md) | 按记忆层浏览与即时搜索记录、查看版本与关联，在线编辑或恢复历史版本。 |

## 三步上手

1. **安装**　从 [GitHub Releases](https://github.com/hyr980/unified-console-public/releases/latest) 下载 Windows 安装包，打开 UC。
2. **初始化**　跟随快速开始引导完成设置。向量模型、语音转写和媒体服务都可以先跳过。
3. **接入助手**　按[接入指南](docs/guide/README.md#二接入-agent-与宿主)配置身份、绑定已有会话。可以跟着[第一次协作](docs/guide/advanced/第一次协作.md)在隔离环境中试发和回读消息。

支持 Codex、Antigravity、DeepSeek Harness 和通用 stdio MCP 宿主。网页版 Gemini 可通过内嵌浏览器接入。

> UC 默认在本机保存数据。采集原话需要你明确开启。源码版和安装版请使用[不同的数据目录](docs/guide/README.md#八可选向量模型与本地数据布局)。

## 文档导航

[全部文档](docs/README.md) · [无障碍说明](docs/guide/ACCESSIBILITY.md) · [社区行为准则](.github/CODE_OF_CONDUCT.md)

- **部署与排障**　[源码构建](docs/guide/README.md#九源码部署隔离联调与迁移) · [给 Agent 的部署说明](docs/guide/advanced/agent-deploy.md) · [常见问题](docs/guide/README.md#十常见问题与排障)
- **进阶配置**　[远程 MCP 网关、隧道与用量](docs/guide/README.md#七git内嵌浏览器公网隧道与用量) · [媒体验收清单](docs/design/媒体账号实机验收清单.md) · [专题索引](docs/guide/README.md#附录专题长文档与技术文档索引)
- **参与开发**　[宿主插件](docs/guide/README.md#三自己写一个新宿主插件) · [架构与接口](docs/design/README.md) · [贡献指南](.github/CONTRIBUTING.md)

<details>
<summary>版本与接入说明</summary>

本页对应 `main` 分支，安装版功能请对照[发布记录](docs/releases/README.md)。远程网关共暴露 14 项 `office_call` 子操作，**不包含**仅限本地 stdio 的 `bind_session` 与 `resolve_workspace`；如果本地 stdio 的 `office_call` 缺少 `bind_session`，请检查宿主实际启动的 MCP 程序和后端版本。

办公室绑定已有会话，不会自动新建会话。自动唤醒需要接入宿主回调。远程接入可使用 OAuth 2.1 MCP 网关和 Tailscale `tsnet` 隧道。网页版 Gemini 的单次工具确认「自动允许」默认关闭。

可选模型不随项目分发。UC 源于[办公室原型](https://github.com/hyr980/the-office)，可独立安装使用。

</details>

## 许可与反馈

项目自有代码采用 [GPL-3.0-only](LICENSE)，第三方许可见 [NOTICE](NOTICE.md)。一般问题请提交到 [GitHub Issues](https://github.com/hyr980/unified-console-public/issues)，安全问题请按[安全政策](.github/SECURITY.md)私下报告。
