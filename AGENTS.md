# 统一控制台：仓库工作指南

如果任务只涉及代码或文档，读 [README](README.md) 和 [贡献指南](.github/CONTRIBUTING.md) 即可，不需要启动常用实例、绑定办公室、读现有个人记忆或发任何消息。

- 后端在 `rust/`，桌面端在 `desktop/`，宿主适配器在 `host/`，可选扩展（DLC）在 `extensions/`（独立 Cargo 包，不并入 `rust/Cargo.toml`）。对照实际路由、`tools/list` 和当前测试后再改文档。
- 联调只用 [隔离实例](docs/guide/advanced/rust-integration.md#本地构建与隔离)、合成账号和测试数据，不使用生产会话或登录态。
- 只有部署者明确要求接入本机办公室时，才按[宿主接入](docs/guide/advanced/host-and-remote.md)配置。外部平台发送、唤醒真实会话、改写永久层和切换运行版本，不是阅读仓库的默认动作。
- 不提交 `local/`、真实配置、数据库、凭据或模型。历史材料不作当前操作手册。
