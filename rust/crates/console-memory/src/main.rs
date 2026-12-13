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
    //    ⚠️ 2026-12-13 改（审查报告 H1）：原来这里还传了 `state.last_nightly_ms`
    //       那个共享内存变量，现在**不再有这个东西**了。「上次做梦时间」的正本
    //       改成 `maint_tasks` 里最近一条 dream 任务的 `created_at`
    //       （`tasks::last_dream_at_ms`）。调度的和 HTTP `/nightly` 问的是同一个来源，
    //       重启不会归零，也不会出现「界面上说该跑了、调度器却按旧时间算」。
    tokio::spawn(console_memory::scheduler::run_scheduler(
        state.main_db.clone(),
        layout.data_root.clone(),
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
