# 历史文档归档（Archive）

本目录存放已完成使命的阶段交接单、迁移记录、早期设计初稿、旧版复审报告与历史发版说明，**仅供回溯历史脉络，不再作为现行开发或部署规范**。

现行文档请直接查阅上级 `docs/` 目录：

- 系统总览与架构：[`docs/设计文档/00-索引.md`](../设计文档/00-索引.md)
- 部署与联调：[`docs/deploy.md`](../deploy.md)、[`docs/rust-integration.md`](../rust-integration.md)
- Agent 开工与宿主接入：[`docs/Agent开工手册.md`](../Agent开工手册.md)、[`docs/host-and-remote.md`](../host-and-remote.md)
- VR 花园扩展：[`docs/VR花园扩展说明.md`](../VR花园扩展说明.md)

## 归档时改过链接的文档

本目录比原来的 `docs/` 深了一层，下列文档里的相对链接已按新位置改写（目标文件本身没动）：

- `一屏看全与日志流.md`、`情绪按-agent-隔离.md`、`接口示例-第一批.md`、`本轮后端改动.md`、`架构与验收说明.md`、`永久层版本与预算.md`、`前端联调交接.md`：正文链接按新深度改为 `../deploy.md`、`../rust-integration.md`、`../../NOTICE.md` 等。

## 没有归档的 5 份（仍有活跃引用，留在 `docs/` 原位）

- `docs/Git板块设计说明.md`（3 处 Rust 注释引用）
- `docs/emotion-v3-migration.md`（CHANGELOG 链接引用）
- `docs/rust-local-layout.md`（`console-shared/src/env.rs::walk_up_for_root` 用它做仓库根判据 + rust/README 等引用）
- `docs/rust-review/验收说明.md`（`docs/rust-integration.md` 链接引用）
- `docs/便携验收包.md`（`docs/内置Git与gh.md` 链接引用）
