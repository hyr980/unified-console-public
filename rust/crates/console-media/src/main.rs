//! console-media 二进制入口。默认端口 19394（复用原 B 站端口段）；测试用 MEDIA_PORT 指定隔离端口。

use console_media::{http_api, MediaService};
use console_shared::env::{LocalLayout, HOST};
use std::net::SocketAddr;
use std::sync::Arc;

#[tokio::main]
async fn main() {
    let layout = LocalLayout::from_env();
    let _ = layout.ensure_dirs();
    let data_root = std::env::var("MEDIA_DATA_DIR")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| layout.data_root.clone());
    let _ = std::fs::create_dir_all(&data_root);
    let svc = Arc::new(MediaService::new(data_root.clone()));
    let state = http_api::AppState::new(svc);
    // 入站后台轮询（#2075）：默认不启动——只有显式设置 MEDIA_INBOUND_POLL_MS(≥200) 且入站模式已开启才创建；
    // 收到 Ctrl+C / 进程退出时通过 shutdown 信号退出循环（循环每轮也检查该信号）。
    let (shutdown_tx, shutdown_rx) = tokio::sync::watch::channel(false);
    let poller_handle = http_api::spawn_inbound_poller(state.clone(), shutdown_rx);
    let app = http_api::build_router(state);
    let port: u16 = std::env::var("MEDIA_PORT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(19394);
    let addr: SocketAddr = format!("{HOST}:{port}").parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr).await.expect("media bind failed");
    println!("media-http-up http://{addr} data={}", data_root.display());
    let serve = axum::serve(listener, app).with_graceful_shutdown(async move {
        let _ = tokio::signal::ctrl_c().await;
        let _ = shutdown_tx.send(true);
    });
    if let Err(e) = serve.await {
        eprintln!("media serve failed: {e}");
        std::process::exit(1);
    }
    if let Some(h) = poller_handle {
        // 退出前等轮询器收尾（最多 2 秒），避免拖着进程。
        let _ = tokio::time::timeout(std::time::Duration::from_secs(2), h).await;
    }
}
