# UC 0.3.0 · Windows x64

升级前请备份数据目录，退出旧版 UC；安装版与开发版应使用独立的数据目录。

## 主要更新

- **内嵌浏览器**：独立 WebView2 浏览器，支持按需代理和独立登录状态。
- **公网隧道**：内置 Tailscale tsnet，支持自定义本地 MCP 转发、独立启停、规则鉴权与急停；默认不开放公网。
- **远程 MCP 与维护权限**：普通使用与维护专用 MCP 分离；标准远程网关支持启停、健康探测、OAuth 路径兼容及逐客户端维护权限。普通客户端不能调用维护工具。
- **用量总览**：从受支持宿主的原生日志或上报数据汇总 Token、日期热力图和上下文用量；修复在线远程成员误判为本地成员的问题。
- **后端控制**：新增公网隧道状态及联动控制，运行中的独立模块可单独停止；全部拉起不自动公开隧道，维护任务运行时受停止保护。
- **文档与许可**：补齐网页版 Gemini 接入、指定维护者配置、第三方来源与随包许可声明。

## 验收与边界

已完成隔离端到端测试、构建和安装包许可核对。首次接入实际外部宿主及全新 Windows 安装/卸载仍需要按实际环境验证。公网暴露前务必核对路由与授权。

- [远程 MCP 接入指南](https://github.com/hyr980/unified-console-public/blob/v0.3.0/docs/guide/advanced/web-gemini-and-tunnel.md)
- [记忆库指南](https://github.com/hyr980/unified-console-public/blob/v0.3.0/docs/guide/memory.md)
- [第三方来源与致谢](https://github.com/hyr980/unified-console-public/blob/v0.3.0/NOTICE.md)

UC 本体采用 GPL-3.0-only；第三方组件各自遵循随附许可。Windows x64 安装包 SHA-256：D4A4A293B32493754D0EFE12FEE2C81329B6C1372B93338A37448C03A5555580。
