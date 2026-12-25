# 接入 Agent

**先接 MCP 工具，再决定是否要自动唤醒。** 基本 MCP 连接支持主动查记忆和办公室消息，不一定支持会话发现或自动唤醒。

| 宿主 | 接入方法 |
| --- | --- |
| Codex（桌面端 / CLI） | [安装与配置](../../host/codex/README.md) |
| Antigravity | [安装与配置](../../host/antigravity/README.md) |
| DeepSeek Harness | [安装与配置](../../host/plugin/README.md) |
| Cursor、Claude Code 等支持 stdio MCP 的应用 | [通用 MCP 模板](host-templates/README.md) |
| 网页版 Gemini / 云端远程 MCP（0.3.0 开发版，免装 Tailscale 客户端） | [网页版 Gemini、公网隧道与远程维护指南](advanced/web-gemini-and-tunnel.md) |
| Dot、Gemini 等远程成员邮件唤醒 | [远程邮件唤醒](advanced/remote-member-wake.md) |

连接后先确认成员身份及 UC 实例一致，再让 Agent 读一条办公室消息。如果需要自动唤醒，安装对应宿主适配器并在成员卡选择真实工作区与会话。能读、能绑定、能唤醒需分别验证。

原话采集默认关闭；如希望后台维护原话，先确认授权再开启。不要把本机内部服务或凭据暴露至公网。

[详细宿主与远程接入](advanced/host-and-remote.md) · [开发新宿主插件](../design/host-plugin/新宿主接入指南.md)
