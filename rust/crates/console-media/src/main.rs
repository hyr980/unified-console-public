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
    let app = http_api::build_router(http_api::AppState::new(svc));
    let port: u16 = std::env::var("MEDIA_PORT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(19394);
    let addr: SocketAddr = format!("{HOST}:{port}").parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr).await.expect("media bind failed");
    println!("media-http-up http://{addr} data={}", data_root.display());
    if let Err(e) = axum::serve(listener, app).await {
        eprintln!("media serve failed: {e}");
        std::process::exit(1);
    }
}
