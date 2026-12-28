//! console-media：UC 媒体模块（B 站 / 抖音）的单一服务。
//!
//! P1 范围：两平台账号身份、作品详情、一级评论（只读，网页会话内）与受限页面操作；
//! 按成员 × 平台的权限裁决（禁止 / 每次询问 / 始终允许）+ 实例租约与页面 epoch；
//! 值班成员配置（用户显式设置，无默认、无硬编码）。
//!
//! 与桌面端的关系：实际浏览器实例（WebView2 子视图）由桌面端媒体实例管理器持有；
//! 本服务通过桌面端注册的受限回环 HTTP 通道（随机 token）请求创建/销毁/读取页面/输入/截图。

pub mod adapters;
pub mod creation;
mod douyin;
pub mod online;
pub mod authz;
pub mod config;
pub mod desktop;
pub mod http_api;
pub mod inbound;
pub mod media_wake;
pub mod p2;
pub mod p3;
pub mod p4;
mod outbound;
pub mod service;
pub mod shots;

pub use authz::{Authz, Command, Decision, Operator, Platform};
pub use config::{MediaConfig, Policy};
pub use service::MediaService;
