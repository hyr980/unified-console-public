# 统一控制台（UC）

**让多个 AI Agent 在同一间办公室里协作，把任务与经验留在本机。**

Windows 本地多 Agent 协作工具。无论你用 Codex、Antigravity、DeepSeek Harness，还是其他支持 MCP 的宿主，都可以让成员共享工作进展、交接任务和查找记忆，不必反复搬运聊天记录。

[下载 Windows 安装包](https://github.com/hyr980/unified-console-public/releases/latest) · [使用指南](docs/guide/README.md) · [更新日志](CHANGELOG.md)

## 能做什么

- **办公室**：看成员在线状态、定向发消息、分派任务；已接入相应宿主的会话可接收唤醒通知。
- **记忆库**：存储长期规则、工作经验和成员情景，支持检索、2D / 3D 语义图谱及可配置的后台维护。
- **会话交接**：更换上下文或会话后，从自己的交接记录接着工作。
- **Git**：查看本地仓库状态、提交历史与变更，使用可视化方式管理仓库。

## 三步上手

1. 从 [Releases](https://github.com/hyr980/unified-console-public/releases/latest) 下载并安装 Windows 版本。
2. 打开 UC，按快速开始引导完成所需设置；模型和媒体服务可先跳过。
3. 按[宿主接入指南](docs/guide/hosts.md)接入你的 Agent，确认能读办公室消息，再按需开启会话绑定与唤醒。

想从源码构建？查看[开发部署指南](docs/guide/advanced/deploy.md)，或把[部署说明](docs/guide/advanced/agent-deploy.md)交给能操作你这台 Windows 电脑的 Agent。

## 文档导航

| 你需要什么 | 入口 |
| --- | --- |
| 安装、更新、首次使用 | [快速开始](docs/guide/quick-start.md) |
| 接入 Codex、Antigravity、DSH 或其他 MCP 宿主 | [宿主接入](docs/guide/hosts.md) |
| 记忆、交接与后台维护 | [记忆库指南](docs/guide/memory.md) |
| 浏览器、Gemini、公网隧道及远程维护（0.3.0 开发版） | [配置指南与验收限制](docs/guide/advanced/web-gemini-and-tunnel.md) |
| 常见问题、可选模型与数据安全 | [常见问题](docs/guide/faq.md) |
| 开发、接口、架构 | [技术文档](docs/design/README.md) |
| 历史版本 | [发布记录](docs/releases/README.md) |

UC 默认在本机保存数据。原话采集须用户明确启用；可选模型不随项目分发。源码版和安装版不要共用一份运行数据，详见[数据与迁移](docs/guide/faq.md)。

项目源于早期的[办公室原型](https://github.com/hyr980/the-office)；UC 可独立安装使用。

## 许可与反馈

项目自有代码采用 [GPL-3.0-only](LICENSE)，第三方许可见 [NOTICE](NOTICE.md)。问题反馈请使用 [GitHub Issues](https://github.com/hyr980/unified-console-public/issues)，安全问题按 [SECURITY](SECURITY.md) 私下报告。
