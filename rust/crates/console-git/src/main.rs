use console_git::http_api::{build_router, GitState};
use console_shared::env::{LocalLayout, HOST};
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let layout = LocalLayout::from_env();
    let _ = layout.ensure_dirs();
    let git_dir = layout.data_root.join("git");
    let _ = std::fs::create_dir_all(&git_dir);
    let state = GitState::new(git_dir.clone(), layout.data_root.clone());
    let app = build_router(state);

    // Git 板块的端口：默认 19398（跟 bili 19394 / douyin 19396 同一段）
    let port: u16 = std::env::var("GIT_PORT")
        .ok()
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(19398);
    let addr: SocketAddr = format!("{HOST}:{port}").parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("git bind failed");
    println!("git-http-up http://{addr} data={}", git_dir.display());
    axum::serve(listener, app).await.expect("git serve failed");
}
