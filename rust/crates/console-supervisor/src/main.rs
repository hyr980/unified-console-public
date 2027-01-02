use console_shared::env::{LocalLayout, Ports, HOST};
use console_supervisor::server::{build_router, SupervisorState};
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let layout = LocalLayout::from_env();
    // One-time migration of an existing local installation, without binding a
    // control port or stopping its supervisor. Same code as normal memory launch.
    if std::env::args().nth(1).as_deref() == Some("--prepare-memory-desktop") {
        let registry = layout.control_dir().join("memory-v2-principals.json");
        match console_supervisor::desktop_identity::ensure_desktop_identity(&layout.data_root, &registry) {
            Ok(()) => { println!("memory desktop identity ready"); return; }
            Err(e) => { eprintln!("{e}"); std::process::exit(1); }
        }
    }
    let _ = layout.ensure_dirs();
    let ports = Ports::from_env();
    let addr: SocketAddr = format!("{HOST}:{}", ports.control).parse().unwrap();

    // Single-instance mutex via control port (matches supervisor/index.mjs)
    let listener = match tokio::net::TcpListener::bind(addr).await {
        Ok(l) => l,
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            let client = reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new());
            let url = format!("http://{addr}/health");
            match client
                .get(&url)
                .timeout(std::time::Duration::from_secs(2))
                .send()
                .await
            {
                Ok(r) => {
                    if let Ok(b) = r.json::<serde_json::Value>().await {
                        if b.get("service").and_then(|v| v.as_str()) == Some("console-supervisor") {
                            println!(
                                "[supervisor] 已有实例在运行（{}），本进程退出",
                                b.get("instanceId").and_then(|v| v.as_str()).unwrap_or("?")
                            );
                            std::process::exit(0);
                        }
                    }
                    println!("[supervisor] 端口 {} 被别的程序占用，无法启动", ports.control);
                    std::process::exit(3);
                }
                Err(_) => {
                    println!(
                        "[supervisor] 端口 {} 被占用且无响应（疑似僵死实例），请先结束它",
                        ports.control
                    );
                    std::process::exit(3);
                }
            }
        }
        Err(e) => {
            eprintln!("[supervisor] 监听失败：{e}");
            std::process::exit(1);
        }
    };

    let state = SupervisorState::new(layout, ports, None);
    let boot_state = state.clone();
    tokio::spawn(async move {
        let _ = boot_state.ensure_running().await;
    });

    // ⚠️ 2026-12-06 加（复审发现，阻断 C7）：后台巡检 + 自愈。
    //    原来只有启动时拉一次，崩了不会自己回来（实测 100 秒无恢复）。
    let wd_state = std::sync::Arc::new(state.clone());
    SupervisorState::start_watchdog(wd_state).await;

    let app = build_router(state);
    println!("[supervisor] 控制面已监听 http://{addr}");
    axum::serve(listener, app)
        .await
        .expect("supervisor serve failed");
}
