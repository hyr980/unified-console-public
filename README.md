# 统一控制台（UC）

**让多个 AI Agent 在同一间办公室里协作，把任务与经验留在本机。**

Windows 本地多 Agent 协作工具。无论你用 Codex、Antigravity、DeepSeek Harness，还是其他支持 MCP 的宿主，都可以让成员共享工作进展、交接任务和查找记忆，不必反复搬运聊天记录。

[下载 Windows 安装包](https://github.com/hyr980/unified-console-public/releases/latest) · [完整使用手册](docs/guide/README.md) · [更新日志](CHANGELOG.md)

## 能做什么

- **办公室**：看成员在线状态、定向发消息、分派任务；已接入相应宿主的会话可接收唤醒通知。
- **记忆库与数据库**：存储长期规则、工作经验和成员情景，支持 2D / 3D 语义图谱、后台维护，以及在线体检、快照备份与记忆版本回滚。
- **会话交接**：更换上下文或会话后，从自己的交接记录接着工作。
- **Git / 浏览器 / 公网隧道 / 用量**：内置可视化 Git 与 `gh`、独立 WebView2 浏览器、Tailscale `tsnet` 公网隧道（OAuth 2.1 远程 MCP）与本地离线用量统计。

## 三步上手

1. 从 [Releases](https://github.com/hyr980/unified-console-public/releases/latest) 下载并安装 Windows 版本。
2. 打开 UC，按快速开始引导完成所需设置；模型和媒体服务可先跳过。
3. 按[完整使用手册 · 接入 Agent](docs/guide/README.md#二接入-agent-与宿主)接入你的 Agent，确认能读办公室消息，再按需开启会话绑定与唤醒。

想从源码构建？查看[完整使用手册 · 源码部署](docs/guide/README.md#九源码部署隔离联调与迁移)，或把[部署说明](docs/guide/advanced/agent-deploy.md)交给能操作你这台 Windows 电脑的 Agent。

## 文档导航

| 你需要什么 | 入口 |
| --- | --- |
| **完整使用手册**（安装、接入宿主、写宿主插件、办公室、记忆库、数据库管理与回滚、Git / 浏览器 / 隧道 / 用量、排障） | **[完整使用手册](docs/guide/README.md)** |
| 进阶配置专题（源码部署、模型迁移、网页版 Gemini、邮件唤醒、B 站私信） | [手册附录与专题索引](docs/guide/README.md#附录专题长文档与技术文档索引) |
| 开发、接口、架构与设计 | [技术文档](docs/design/README.md) |
| 历史版本 | [发布记录](docs/releases/README.md) |

UC 默认在本机保存数据。原话采集须用户明确启用；可选模型不随项目分发。源码版和安装版不要共用一份运行数据，详见[常见排障与数据布局](docs/guide/README.md#八可选向量模型与本地数据布局)。

项目源于早期的[办公室原型](https://github.com/hyr980/the-office)；UC 可独立安装使用。

## 许可与反馈

项目自有代码采用 [GPL-3.0-only](LICENSE)，第三方许可见 [NOTICE](NOTICE.md)。问题反馈请使用 [GitHub Issues](https://github.com/hyr980/unified-console-public/issues)，安全问题按 [SECURITY](SECURITY.md) 私下报告。
