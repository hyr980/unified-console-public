use console_douyin::http_api::{build_router, DouyinState};
use console_shared::env::{LocalLayout, Ports, HOST};
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let layout = LocalLayout::from_env();
    let _ = layout.ensure_dirs();
    let ports = Ports::from_env();
    let douyin_dir = layout.douyin_dir();
    let state = DouyinState::new(douyin_dir.clone(), layout.data_root.clone());
    let app = build_router(state);

    let addr: SocketAddr = format!("{HOST}:{}", ports.douyin).parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("douyin bind failed");
    println!(
        "[douyin] listening on http://{addr} (data={})",
        douyin_dir.display()
    );
    axum::serve(listener, app).await.expect("douyin serve failed");
}
