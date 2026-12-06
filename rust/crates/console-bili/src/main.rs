use console_bili::http_api::{build_router, BiliState};
use console_shared::env::{LocalLayout, Ports, HOST};
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let layout = LocalLayout::from_env();
    let _ = layout.ensure_dirs();
    let ports = Ports::from_env();
    let bili_dir = layout.bili_dir();
    let office_base = format!("http://{HOST}:{}", ports.office);
    let state = BiliState::new(bili_dir.clone(), layout.data_root.clone(), office_base);
    let app = build_router(state);

    let addr: SocketAddr = format!("{HOST}:{}", ports.bili).parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("bili bind failed");
    println!(
        "bili-http-up http://{addr} data={}",
        bili_dir.display()
    );
    axum::serve(listener, app).await.expect("bili serve failed");
}
