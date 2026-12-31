use console_office::bridge::{CallOpts, OfficeBridge};
use console_office::data::OfficeDataLayer;
use console_office::http_api::build_router_with_recovery;
use console_office::timeout;
use console_office::wake::DEFAULT_PUSH_TIMEOUT_MS;
use console_shared::env::{LocalLayout, Ports, HOST};
use serde_json::json;
use std::net::SocketAddr;

#[tokio::main]
async fn main() {
    let layout = LocalLayout::from_env();
    let _ = layout.ensure_dirs();
    let ports = Ports::from_env();
    let office_dir = layout.office_dir();
    let internal_token = std::env::var("OFFICE_INTERNAL_TOKEN").unwrap_or_default();
    let ui_token = std::env::var("OFFICE_UI_TOKEN").unwrap_or_default();
    let push_timeout_ms = std::env::var("OFFICE_PUSH_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(DEFAULT_PUSH_TIMEOUT_MS);

    let dl = OfficeDataLayer::new(office_dir.clone(), layout.data_root.clone());
    let bridge = OfficeBridge::new(dl.clone(), internal_token.clone(), ui_token, push_timeout_ms);

    // ─────────────── 时限巡检 ───────────────
    // ⚠️⚠️ 2026-12-06 加（复审阻断 B9）：Rust 版原来整块没有时限能力 ——
    //    派出去的任务到点不收尾、派发者收不到「时限超过」、日志里也没有 timeout 事件，
    //    界面「待处理」永远是空的，而且**不报错**。这类静默失效最难发现。
    //
    // 收尾时要给派发者发一条真消息，所以巡检手里得有一份能发消息的 bridge。
    // 用**内部口令**走 `invoke_tool`，与正常派发同一条链路 —— 不另开旁路，
    // 免得以后两边校验规则漂开。
    {
        let sweep_dl = dl.clone();
        let sweep_bridge = bridge.clone();
        let sweep_token = internal_token.clone();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(std::time::Duration::from_secs(
                timeout::SWEEP_INTERVAL_SECS,
            ));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let due = timeout::check_timeouts(&sweep_dl, chrono::Local::now());
                if due.is_empty() {
                    continue;
                }
                for d in due {
                    let notices = timeout::handle_timeout(&sweep_dl, &d);
                    for n in notices {
                        let to = n.get("to").and_then(|v| v.as_str()).unwrap_or("");
                        let text = n.get("text").and_then(|v| v.as_str()).unwrap_or("");
                        if to.is_empty() || text.is_empty() {
                            continue;
                        }
                        // ⚠️ `send_message` 的参数名是 `envelope`（不是 message）；
                        //    信封必填六格（`envelope.rs:14`）：id/source/specversion/type/to/data，
                        //    **正文放在 data.text 里**，不是顶层 text（照真实账本）。
                        //    source 必须等于调用者；系统代发用 `system`
                        //    （`invoke_tool` 对 `member_id == "system"` 放行 source 校验）。
                        let env = json!({
                            "id": format!("timeout-{}-{}", d.sub_id, chrono::Local::now().timestamp()),
                            "specversion": "1.0",
                            "type": "chat.message",
                            "source": "system",
                            "to": [to],
                            "data": {
                                "text": text,
                                "task": n.get("taskId").cloned().unwrap_or(json!(null)),
                                "subId": n.get("subId").cloned().unwrap_or(json!(null)),
                            },
                        });
                        let opts = CallOpts {
                            internal_token: Some(sweep_token.clone()),
                            ui_token: None,
                        };
                        // 发不出去只记日志、不重试：这条是提醒，不是账本。
                        // 重试会把"派发者不在"拖成无限循环，反而占着巡检。
                        let r = sweep_bridge
                            .invoke_tool("system", "send_message", &json!({ "envelope": env }), &opts)
                            .await;
                        if let Err(e) = r {
                            let _ = sweep_dl.log_event(json!({
                                "type": "state",
                                "taskId": d.task_id,
                                "subId": d.sub_id,
                                "who": to,
                                "why": format!("超时通知未能送达：{e:?}"),
                                "extra": { "event": "timeout-notify-failed" }
                            }));
                        }
                    }
                }
            }
        });
    }

    let addr: SocketAddr = format!("{HOST}:{}", ports.office).parse().unwrap();
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .expect("office bind failed");
    let _dot_wake_worker = bridge.dot_wake.start_worker();
    let app = build_router_with_recovery(bridge, ports.office);
    println!(
        "office-bridge listening on http://{addr} data={} dirs={}",
        office_dir.display(),
        dl.dirs_root.display()
    );
    axum::serve(listener, app).await.expect("office serve failed");
}
