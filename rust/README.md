# 统一控制台 Rust 后端（`rust/`）

本目录为统一控制台 4.0 的 Rust 后端重构实现，当前分支不再包含旧 Node.js 后端。请为迁移单独保留旧版源码或可运行安装和数据快照。

> 源码不是可直接覆盖旧部署的安装包。先看 [验收范围、Tauri 联调和回退](../docs/guide/advanced/rust-integration.md)。

## 目录与数据布局（对齐 `docs/design/rust-local-layout.md`）

- 首次运行时从项目根自动创建：
  - `local/data/`：控制面状态（`control/`）、办公室账本（`office/`）、记忆库与物理分库的交接库（`memory/mem.db`、`memory/handover.db`、`memory/user.db`、`memory/agents/<id>.db`、`memory/emotion/<id>.db`、`memory/transcript.db`）、Git 登记表与归因（`git/`）、B 站（`bili/`）、抖音（`douyin/`）。
  - `local/models/`：本地模型权重与分词器目录。
- 所有模块统一从项目根推导 `local/`，不依赖启动时的当前工作目录，也不回退到旧版 `data/` 或 `运行/数据/`。
- 隔离测试可通过 `CONSOLE_DATA_ROOT`、`CONSOLE_MODELS_ROOT` 及各服务端口环境变量覆盖，不触碰真实数据与凭据。

## Workspace Crates

| Crate | 产物 | 职责 |
|---|---|---|
| `console-shared` | lib | `local/` 路径定位、端口常量、身份归一化与校验、原子 JSON 存储、称呼配置、环形日志与探活 |
| `console-office` | `console-office` | 办公室 HTTP API、CORS 收紧、内部凭条/SSE 门禁、信封与任务状态机、拆分后的唤醒判据层（`plan_wake`）与统一 HTTP 投递层（`deliver_to_target` 经 `console_shared::wake::deliver_wake` 调宿主插件 `POST /console/wake`，不再直写 Codex 队列 SQLite） |
| `console-memory` | `console-memory` | 记忆库 HTTP API、`mem.db`/`handover.db` 物理分库（交接 ID >= 1,000,000）、按工作区与作者隔离交接、永久层身份隔离与三版留档、`/inject` 冻结与内容版本指纹、乐观锁 `/edit`、竞争档 `/pool`、两阶段 `/scoped-recall`、独立原话库 `transcript.db`（`/transcript/*`）、统一维护接口 `/maint/*`、后台维护任务/做梦落地/夜间闸门、按 Agent 隔离情绪引擎 |
| `console-bili` | `console-bili` | B 站 HTTP API、开关统一拦截（严格后台校验）、按 Agent 隔离 `seen/profile/digest`、推荐参数 `limit` 优先 `count`、图片代理白名单、私信署名与经办公室共用唤醒通道通知 |
| `console-douyin` | `console-douyin` | 可选抖音后端（默认关闭、隔离）、`x-console-internal` 保护 `/api/config`、开关拦截、AI 分身前缀白名单与串行授权完成 |
| `console-git` | `console-git` | Git 板块后端（默认启用、`CONSOLE_ENABLE_GIT=0` 可关闭），提供本地多仓登记/扫描/克隆、全量提交图 DAG、分支/合并/同步/搁置/丢弃/回滚、本地归因与经 `gh` CLI 的 GitHub 视图（Windows 子进程带 `CREATE_NO_WINDOW`，参数 `--` 与 `data_root` 护栏，14 个 GitHub 路由走 `spawn_blocking` 且在线探测支持代理感知，含真仓写操作与远端解析单测） |
| `console-supervisor` | `console-supervisor` | 控制面 HTTP、单实例端口互斥、子进程托管（默认启动 `office`/`memory`/`git`，B 站和抖音在媒体账号页独立启停）、实时探活 `/status`、`/overview`（含 `git`）、SSE `/logs/stream`，以及可选扩展（DLC）扫描与托管（`/extensions`、`/extensions/:id/{start,stop,restart}`、端口递推 `19410..=19430`、孤儿清理与防火墙只读检测） |
| `console-mcp` | `console-mcp` | 统一 MCP stdio JSON-RPC 2.0 服务端，按工作区分档的瘦目录机制（普通工作区 `ORDINARY_RESIDENT` 10 项）、`office_call`/`memory_call` 快捷入口、原话与维护扩展工具（`transcript_*`/`maint_*`）与 15 秒租约保活 |

## 编译与测试

```bash
cd rust
cargo build --workspace
cargo test --workspace
```

所有集成测试均使用临时目录（`tempfile::TempDir`）、随机回环端口（`127.0.0.1:0`）、合成数据与假端点，不读真实记忆/凭据/模型，不发真实通知。

> 可选扩展为独立 Cargo 包，物理上不属于 `rust/Cargo.toml` 的 workspace members；删掉扩展目录不影响主仓编译与测试。

## 回退说明

旧版 Node.js 后端需由旧版本单独保留；本仓库仍包含宿主插件。切换之前留好可启动的旧版、原配置和数据快照；如果 Rust 已写入新数据，先备份再按 [回退步骤](../docs/guide/advanced/rust-integration.md#正式切换与回退) 处理，不要用旧工具直接写新版数据目录。
