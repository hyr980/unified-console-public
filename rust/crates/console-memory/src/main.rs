use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use console_shared::env::{LocalLayout, Ports, HOST};
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let layout = LocalLayout::from_env();
    let _ = layout.ensure_dirs();
    let ports = Ports::from_env();
    let mem_dir = layout.memory_dir();
    let paths = MemoryPaths::new(mem_dir.clone(), layout.data_root.clone());
    let state = MemoryState::open(paths).expect("failed to open memory databases");
    // ⭐ 2026-12-09 接上里程心跳：uptime.rs 定义了 run_heartbeat 但全库零调用，
    //    导致 /uptime 的 lastBeatAt 永久冻结（实测停在 12-06，里程不再涨）。
    //    必须在 build_router 之前 clone 出 db —— build_router 会把 state 移走。
    tokio::spawn(console_memory::uptime::run_heartbeat(state.main_db.clone()));

    // ⭐ 2026-12-12 接上维护调度（提炼 / 做梦）。旧版 Node 有 setInterval 每小时
    //    问一次「该不该建任务」，Rust 重构时这一块没迁过来 ⇒ 实测 9 天零任务，
    //    而 /nightly 闸门明明回 run:true。详见 scheduler.rs 头注。
    //
    //    ⚠️ 共用 build_router 里那个 last_nightly_ms：
    //       界面问 /nightly 看到的状态，必须就是调度器实际判断用的那个数，
    //       否则会出现「界面说该跑了，调度器却还在用旧时间」。
    tokio::spawn(console_memory::scheduler::run_scheduler(
        state.main_db.clone(),
        layout.data_root.clone(),
        state.last_nightly_ms.clone(),
    ));

    let app = build_router(state);

    let addr: SocketAddr = format!("{HOST}:{}", ports.memory).parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("memory bind failed");
    println!(
        "memory3 listening on http://{addr} data={}",
        mem_dir.display()
    );
    axum::serve(listener, app).await.expect("memory serve failed");
}
