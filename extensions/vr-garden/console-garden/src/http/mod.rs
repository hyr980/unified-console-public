//! HTTP 层：请求校验、转交业务、回包。
//!
//! 按职责分成同包内的子模块，避免单文件膨胀：
//! - [`state`] 共享状态、实例运行态、错误回包、路由表
//! - [`scene`] 花园连接、现场事件、指令长轮询
//! - [`tools`] 「读」「写」两个工具
//! - [`assets`] 资源上传与读取
//! - [`status`] 健康检查、四个开关、`/v1/status`
//! - [`debug`] 本机模拟调试接口（无 Unity 也能测全链路）
//!
//! 校验只做「格式对不对」，业务判断一律交给：
//! 听觉在 [`crate::routing`]，刹车在 [`crate::brake`]，
//! 发言排队在 [`crate::speech`]，动作在 [`crate::motion`]，
//! 子进程在 [`crate::models`]，落盘在 [`crate::store`]，
//! 唤醒在 [`crate::wake_bridge`]。
//!
//! # ⚠️ 这里**没有** `hosts` 子模块
//!
//! 原 `_fixa/pc-console/src/http/hosts.rs` 已整个删除。它实现的是
//! 「宿主动长轮询领事件 + ACK 推进游标」那一套，配套的还有
//! `tests/host_replay.rs` 与 `HostStream` / `replay_events` / `replay_cursor`。
//! UC 4.0 的绑定在控制面（`bindings.json`），投递改成 `purpose="garden"`
//! 主动推（[`crate::wake_bridge`]），这套机制没有消费方了。
//!
//! 判据（照任务书）：**凡是「让外部宿主来长轮询领事件」的那套机制都拆掉**。
//! 所以 `/v1/hosts/*` 四条端点全删，而 `/v1/scene/commands`（Unity 来拉指令）
//! 保留——Unity 确实需要拉，且蓝图 §三.5 点名保留它做联调。

pub mod asr;
pub mod assets;
pub mod call;
pub mod debug;
pub mod admin;
pub mod motion_delivery;
pub mod read_query;
pub mod scene;
pub mod state;
pub mod steps;
pub mod status;
pub mod tools;

pub use state::{
    fail, router, serve, test_state, test_state_with, test_state_with_retarget, uuid_like, AppState,
    SceneRuntime, SharedAdapter,
};
