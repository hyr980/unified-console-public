# 统一控制台 Rust 后端（`rust/`）

本目录为统一控制台 4.0 的 Rust 后端重构实现，当前分支不再包含旧 Node.js 后端。请为迁移单独保留旧版源码或可运行安装和数据快照。

> 源码不是可直接覆盖旧部署的安装包。先看 [验收范围、Tauri 联调和回退](../docs/guide/advanced/rust-integration.md)。

## 目录与数据布局（对齐 `docs/design/rust-local-layout.md`）

- 首次运行时从项目根自动创建：
  - `local/data/`：控制面状态（`control/`）、办公室账本（`office/`）、记忆库与物理分库的交接库（`memory/mem.db`、`memory/handover.db`、`memory/user.db`、`memory/agents/<id>.db`、`memory/emotion/<id>.db`、`memory/transcript.db`）、Git 登记表与归因（`git/`）、统一媒体目录（`media/`，按平台隔离）。
  - `local/models/`：本地模型权重与分词器目录。
- 所有模块统一从项目根推导 `local/`，不依赖启动时的当前工作目录，也不回退到旧版 `data/` 或 `运行/数据/`。
- 隔离测试可通过 `CONSOLE_DATA_ROOT`、`CONSOLE_MODELS_ROOT` 及各服务端口环境变量覆盖，不触碰真实数据与凭据。

## Workspace Crates

| Crate | 产物 | 职责 |
|---|---|---|
| `console-shared` | lib | `local/` 路径定位、端口常量、身份归一化与校验、原子 JSON 存储、称呼配置、环形日志与探活 |
| `console-office` | `console-office` | Office v2 房间、会话交接、消息、投递回执和 SSE。主库为 `office/office_v2.db`，旧账本走只读归档。见 [v2 路由](crates/console-office/src/v2_http.rs)。 |
| `console-memory` | `console-memory` | 记忆库 HTTP API、`mem.db`/`handover.db` 物理分库（交接 ID >= 1,000,000）、按工作区与作者隔离交接、永久层身份隔离与三版留档、`/inject` 冻结与内容版本指纹、乐观锁 `/edit`、竞争档 `/pool`、两阶段 `/scoped-recall`、独立原话库 `transcript.db`（`/transcript/*`）、统一维护接口 `/maint/*`、后台维护任务/做梦落地/夜间闸门、按 Agent 隔离情绪引擎 |
| `console-media` | `console-media` | B 站和抖音共用的按需服务。负责权限、值班任务、媒体唤醒和受控操作，网页会话由桌面端承载。 |
| `console-git` | `console-git` | 控制面必需服务。负责仓库登记、提交图、分支与工作树、合并、同步、本地归因和 GitHub 操作。 |
| `console-supervisor` | `console-supervisor` | 控制面 HTTP、单实例端口互斥、子进程托管（默认启动 `office`/`memory`/`git`，媒体页按需启动共用服务）、实时探活 `/status`、`/overview`（含 `git`）、SSE `/logs/stream`，以及可选扩展（DLC）扫描与托管（`/extensions`、`/extensions/:id/{start,stop,restart}`、端口递推 `19410..=19430`、孤儿清理与防火墙只读检测） |
| `console-mcp` | `console-mcp` | stdio JSON-RPC 服务。普通工作区常驻 12 项，包括 `office_call`、`memory_call`、`git_ops`、`git_call`、`console_tools`。维护进程、花园和远程网关分别查实际目录。 |

## 编译与测试

```bash
cd rust
cargo build --locked --workspace
cargo test --locked --workspace --lib --bins
```

优先运行使用临时目录、合成身份与本机假端点的测试。真实编码器测试可能读取已配置的模型，参见[贡献指南](../.github/CONTRIBUTING.md)。

> 可选扩展为独立 Cargo 包，物理上不属于 `rust/Cargo.toml` 的 workspace members；删掉扩展目录不影响主仓编译与测试。

## 回退说明

旧版 Node.js 后端需由旧版本单独保留；本仓库仍包含宿主插件。切换之前留好可启动的旧版、原配置和数据快照；如果 Rust 已写入新数据，先备份再按 [回退步骤](../docs/guide/advanced/rust-integration.md#正式切换与回退) 处理，不要用旧工具直接写新版数据目录。
