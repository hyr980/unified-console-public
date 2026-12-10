//! UC Git 板块。
//!
//! 见 `docs/Git板块设计说明.md`。
//!
//! 分层：
//!   · `git`          —— 只读调用层（log / status / show）
//!   · `ops`          —— 写操作（commit / branch / merge / fetch / pull / push）+ 远端状态
//!   · `gh`           —— GitHub 侧（登录状态 / 仓库 / 搜索 / PR / Issue / Star / Fork），全经 gh CLI
//!   · `attribution`  —— 本地归因记录（谁提交、谁推送；append-only JSONL）
//!   · `validate`     —— 写操作前的参数校验（SHA / 分支名 / 路径逃逸）
//!   · `repos`        —— 仓库发现与登记
//!   · `http_api`     —— axum 路由

pub mod attribution;
pub mod gh;
pub mod git;
pub mod http_api;
pub mod ops;
pub mod repos;
pub mod validate;
