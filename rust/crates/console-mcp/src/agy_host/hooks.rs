//! Antigravity lifecycle hook CLI handler (`console-mcp --antigravity-hook`)
//! supporting SessionStart, PreInvocation, PostToolUse, PostInvocation, and Stop.

use super::config::AgyConfig;
use super::prompt_scope::should_skip_subagent_prompt;
use super::usage::report_antigravity_context;
use super::wake::claim_queued_for_session;
use crate::codex_host::crypto::sha16_parts;
use crate::codex_host::hooks::build_tool_check_event;
use chrono::Utc;
use console_shared::store::write_json_atomic;
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::time::Duration;

const OPENING_FALLBACK: &str = "统一控制台完整开场暂不可用。先用 console_status 和 console_whoami 核对实例与身份；不通就先停写、别改绑。办公室读写走 Office v2（read_message/list_messages/send 需带 roomId 与本机会话 sessionId），Git 写操作走 git_call；详细示例见统一控制台仓库 docs/Agent开工手册.md。";

fn read_stdin_json() -> Option<Value> {
    let mut raw = String::new();
    std::io::stdin().read_to_string(&mut raw).ok()?;
    serde_json::from_str(&raw).ok()
}

fn render_session_hint(session_id: &str) -> String {
    let sid = session_id.trim();
    if sid.is_empty() {
        return String::new();
    }
    format!(
        "[Unified Console] 当前会话 ID={sid}；调 memory_search / memory_get 时把 session 填成这个 ID，调 office_call(send|reply) 时把 sessionId 填成这个 ID。"
    )
}

fn hash_ws_key(ws: &str) -> String {
    let norm = ws.trim().replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
    if norm.is_empty() {
        String::new()
    } else {
        format!("ws:{}", sha16_parts(&["ws", &norm]))
    }
}

fn load_turns(cfg: &AgyConfig) -> Value {
    fs::read_to_string(cfg.turns_file())
        .ok()
        .and_then(|r| serde_json::from_str::<Value>(&r).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({"sessions": {}}))
}

fn save_turns(cfg: &AgyConfig, doc: &Value) {
    let _ = write_json_atomic(&cfg.turns_file(), doc);
}

fn get_event_name(payload: &Value) -> &str {
    payload
        .get("hookEventName")
        .or_else(|| payload.get("hook_event_name"))
        .or_else(|| payload.get("event"))
        .and_then(Value::as_str)
        .unwrap_or("")
}

fn get_session_id(payload: &Value) -> &str {
    payload
        .get("conversationId")
        .or_else(|| payload.get("conversation_id"))
        .or_else(|| payload.get("sessionId"))
        .or_else(|| payload.get("session_id"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
}

fn get_workspace(payload: &Value) -> String {
    if let Some(arr) = payload.get("workspacePaths").and_then(Value::as_array) {
        if let Some(first) = arr.first().and_then(Value::as_str) {
            return first.to_string();
        }
    }
    payload
        .get("cwd")
        .or_else(|| payload.get("workspace"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string()
}

pub async fn run_hook() {
    let mut output = json!({});
    if let Some(payload) = read_stdin_json() {
        let cfg = AgyConfig::load();
        let event = get_event_name(&payload);
        let session_id = get_session_id(&payload);
        if !event.is_empty() && !session_id.is_empty() && !should_skip_subagent_prompt(&payload, &cfg)
        {
            output = handle_event(&cfg, event, session_id, &payload).await;
        }
    }
    println!("{output}");
}

async fn handle_event(cfg: &AgyConfig, event: &str, session_id: &str, payload: &Value) -> Value {
    let ws = get_workspace(payload);
    match event {
        "SessionStart" => {
            let mut text = OPENING_FALLBACK.to_string();
            if let Ok(client) = reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_millis(cfg.inject_wait_ms.max(500)))
                .build()
            {
                if let Ok(resp) = client
                    .get(format!("{}/inject", cfg.memory_url))
                    .header("x-mem3-agent", &cfg.agent_id)
                    .send()
                    .await
                {
                    if resp.status().is_success() {
                        if let Ok(j) = resp.json::<Value>().await {
                            if j.get("ok").and_then(Value::as_bool) == Some(true)
                                && j.get("agentId").and_then(Value::as_str) == Some(&cfg.agent_id)
                            {
                                if let Some(t) = j.get("text").and_then(Value::as_str) {
                                    if !t.trim().is_empty() {
                                        text = t.to_string();
                                    }
                                }
                            }
                        }
                    }
                }
            }
            let hint = render_session_hint(session_id);
            let full = if text.contains(&hint) {
                text
            } else {
                format!("{text}\n\n{hint}")
            };
            // Mark session registered in turns.json
            let mut turns = load_turns(cfg);
            if let Some(sessions) = turns.get_mut("sessions").and_then(Value::as_object_mut) {
                let entry = sessions
                    .entry(session_id.to_string())
                    .or_insert_with(|| json!({}));
                entry["registeredAt"] = json!(Utc::now().to_rfc3339());
            }
            save_turns(cfg, &turns);
            json!({
                "hookSpecificOutput": {
                    "hookEventName": "SessionStart",
                    "additionalContext": full,
                }
            })
        }
        "PreInvocation" => {
            let mut parts: Vec<String> = Vec::new();
            let now_ms = Utc::now().timestamp_millis();
            // Mark session active so concurrent wakes do not fire duplicate idle nudges.
            let mut turns = load_turns(cfg);
            if let Some(sessions) = turns.get_mut("sessions").and_then(Value::as_object_mut) {
                let entry = sessions
                    .entry(session_id.to_string())
                    .or_insert_with(|| json!({}));
                entry["activeTurn"] = json!(true);
                entry["activeUpdatedAt"] = json!(now_ms);
            }
            save_turns(cfg, &turns);

            let claimed = claim_queued_for_session(cfg, session_id).await;
            let mut saw_bili_im = false;
            if !claimed.is_empty() {
                let mut lines = vec![format!(
                    "[Unified Console 4.0 办公室通知] 收到 {} 条定向到当前绑定会话的提醒（仅含事件编号与寻址字段，正式正文请通过统一 MCP 读取）：",
                    claimed.len()
                )];
                for it in &claimed {
                    let ev = it.get("eventId").and_then(Value::as_str).unwrap_or("-");
                    let mid = it.get("msgId").and_then(Value::as_str).unwrap_or("-");
                    let rid = it.get("roomId").and_then(Value::as_str).unwrap_or("-");
                    if ev.contains("sys-im-") || mid.contains("sys-im-") {
                        saw_bili_im = true;
                    }
                    lines.push(format!("- eventId={ev} roomId={rid} msgId={mid} sessionId={session_id}"));
                }
                parts.push(lines.join("\n"));
            }
            if cfg.bili_auto_handover && saw_bili_im {
                if let Some((used, window)) =
                    super::usage::read_context_usage(&cfg.conversations_dir, session_id)
                {
                    if window > 0 {
                        let pct = (used as f64 / window as f64) * 100.0;
                        let threshold = if cfg.bili_auto_threshold_percent > 0.0 {
                            cfg.bili_auto_threshold_percent
                        } else {
                            70.0
                        };
                        if pct >= threshold {
                            if let Ok(hconn) = super::switch::open_handover_db(&cfg.state_dir) {
                                let _ = hconn.execute(
                                    "INSERT OR REPLACE INTO handover_round (session, workspace, turn, event, handover, switched, registered) VALUES (?1, ?2, ?3, ?4, NULL, NULL, 1)",
                                    rusqlite::params![session_id, ws, format!("t-{now_ms}"), "system:sys-im"],
                                );
                            }
                            let base = "【自动交接｜不是老大发的】上下文快满了：先把这条 B 站私信处理完并回复。本轮结束时用 memory_write(domain=\"handover\", workspace=\"<绝对路径>\") 写精炼交接";
                            if cfg.bili_auto_switch {
                                parts.push(format!("{base}；写完交接后结束本轮，由换会话流程续接。"));
                            } else {
                                parts.push(format!("{base}。（本轮**不换会话**，写完交接继续用当前会话。）"));
                            }
                        }
                    }
                }
            }
            if cfg.inject_mood {
                if let Ok(client) = reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_millis(cfg.mood_wait_ms.max(400)))
                    .build()
                {
                    if let Ok(resp) = client
                        .get(format!("{}/emotion2/state?view=items&maxItems=2", cfg.memory_url))
                        .header("x-mem3-agent", &cfg.agent_id)
                        .send()
                        .await
                    {
                        if resp.status().is_success() {
                            if let Ok(data) = resp.json::<Value>().await {
                                if let Some(rendered) = data
                                    .get("episodeView")
                                    .and_then(|v| v.get("rendered"))
                                    .and_then(Value::as_str)
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                {
                                    parts.push(rendered.to_string());
                                }
                            }
                        }
                    }
                }
            }
            let prompt_text = payload
                .get("lastUserInput")
                .or_else(|| payload.get("prompt"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if cfg.unified_recall_enabled
                && !prompt_text.is_empty()
                && prompt_text != "看交接（自动）"
            {
                if let Ok(client) = reqwest::Client::builder()
                    .no_proxy()
                    .timeout(Duration::from_millis(1500))
                    .build()
                {
                    let recall_req = json!({
                        "mode": "passive",
                        "touch": false,
                        "agentId": cfg.agent_id,
                        "sessionId": session_id,
                        "workspaceKey": ws,
                        "text": prompt_text,
                    });
                    if let Ok(resp) = client
                        .post(format!("{}/recall/unified", cfg.memory_url))
                        .header("x-mem3-agent", &cfg.agent_id)
                        .json(&recall_req)
                        .send()
                        .await
                    {
                        if resp.status().is_success() {
                            if let Ok(data) = resp.json::<Value>().await {
                                if data.get("ok").and_then(Value::as_bool) == Some(true) {
                                    if let Some(blk) = data
                                        .get("formattedInjection")
                                        .and_then(Value::as_str)
                                        .map(str::trim)
                                        .filter(|s| !s.is_empty())
                                    {
                                        let mut keys = Vec::new();
                                        if let Some(items) = data.get("items").and_then(Value::as_array) {
                                            for it in items {
                                                if let Some(k) = it.get("key").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                                                    keys.push(k.to_string());
                                                }
                                            }
                                        }
                                        parts.push(blk.to_string());
                                        let confirm = json!({
                                            "sessionId": session_id,
                                            "itemKeys": keys,
                                        });
                                        let _ = client
                                            .post(format!("{}/recall/unified/confirm", cfg.memory_url))
                                            .header("x-mem3-agent", &cfg.agent_id)
                                            .timeout(Duration::from_millis(800))
                                            .json(&confirm)
                                            .send()
                                            .await;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            if parts.is_empty() {
                json!({})
            } else {
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PreInvocation",
                        "additionalContext": parts.join("\n\n"),
                    }
                })
            }
        }
        "PostToolUse" => {
            if cfg.emotion_report {
                let tool = payload
                    .get("toolName")
                    .or_else(|| payload.get("tool_name"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let tool_input = payload.get("toolInput").or_else(|| payload.get("tool_input"));
                let tool_resp = payload.get("toolResponse").or_else(|| payload.get("tool_response"));
                let is_err = tool_resp
                    .and_then(|r| r.get("isError"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if !is_err
                    && tool.ends_with("memory_write")
                    && tool_input
                        .and_then(|i| i.get("domain"))
                        .and_then(Value::as_str)
                        == Some("handover")
                {
                    if let Some(id) = tool_resp
                        .and_then(|r| r.get("structuredContent"))
                        .and_then(|s| s.get("id"))
                        .and_then(Value::as_i64)
                    {
                        if let Ok(hconn) = super::switch::open_handover_db(&cfg.state_dir) {
                            let _ = hconn.execute(
                                "UPDATE handover_round SET handover = ?1 WHERE session = ?2 AND event IS NOT NULL",
                                rusqlite::params![id, session_id],
                            );
                        }
                    }
                }
                let (ck, cl) = build_tool_check_event(tool, tool_input, &ws);
                let mut turns = load_turns(cfg);
                if let Some(sessions) = turns.get_mut("sessions").and_then(Value::as_object_mut) {
                    let entry = sessions
                        .entry(session_id.to_string())
                        .or_insert_with(|| json!({"acc": {"steps": 0, "toolCalls": 0, "toolFails": 0, "events": []}}));
                    let acc = entry.get_mut("acc").and_then(Value::as_object_mut);
                    if let Some(a) = acc {
                        let tc = a.get("toolCalls").and_then(Value::as_i64).unwrap_or(0) + 1;
                        let tf = a.get("toolFails").and_then(Value::as_i64).unwrap_or(0) + i64::from(is_err);
                        a.insert("steps".into(), json!(tc));
                        a.insert("toolCalls".into(), json!(tc));
                        a.insert("toolFails".into(), json!(tf));
                        if let Some(evs) = a.get_mut("events").and_then(Value::as_array_mut) {
                            if evs.len() < 32 {
                                evs.push(json!({"tool": tool, "checkKey": ck, "checkLabel": cl, "ok": !is_err}));
                            }
                        }
                    }
                }
                save_turns(cfg, &turns);
            }
            json!({})
        }
        "Stop" => {
            let mut report_payload: Option<Value> = None;
            let mut turns = load_turns(cfg);
            if let Some(sessions) = turns.get_mut("sessions").and_then(Value::as_object_mut) {
                if let Some(entry) = sessions.get_mut(session_id) {
                    entry["activeTurn"] = json!(false);
                    entry["activeUpdatedAt"] = json!(Utc::now().timestamp_millis());
                    if cfg.emotion_report {
                        if let Some(acc) = entry.get("acc").and_then(Value::as_object) {
                            let tc = acc.get("toolCalls").and_then(Value::as_i64).unwrap_or(0);
                            if tc > 0 {
                                let tf = acc.get("toolFails").and_then(Value::as_i64).unwrap_or(0);
                                let evs = acc.get("events").cloned().unwrap_or_else(|| json!([]));
                                report_payload = Some(json!({
                                    "roundId": format!("agy-{}", Utc::now().timestamp_millis()),
                                    "sessionId": session_id,
                                    "workspaceKey": hash_ws_key(&ws),
                                    "steps": tc,
                                    "toolCalls": tc,
                                    "toolFails": tf,
                                    "wallAt": Utc::now().timestamp_millis(),
                                    "toolEvents": evs,
                                }));
                            }
                        }
                    }
                    entry["acc"] = json!({"steps": 0, "toolCalls": 0, "toolFails": 0, "events": []});
                }
            }
            save_turns(cfg, &turns);
            if cfg.emotion_report {
                if let Some(body) = report_payload {
                    if let Ok(client) = reqwest::Client::builder()
                        .no_proxy()
                        .timeout(Duration::from_millis(1200))
                        .build()
                    {
                        let _ = client
                            .post(format!("{}/emotion2/round", cfg.memory_url))
                            .header("x-mem3-agent", &cfg.agent_id)
                            .json(&body)
                            .send()
                            .await;
                    }
                }
            }
            let _ = report_antigravity_context(cfg, session_id).await;
            if cfg.bili_auto_switch {
                let _ = super::switch::maybe_switch_after_stop(cfg, session_id, &ws).await;
            }
            json!({})
        }
        _ => json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn pre_invocation_honors_unified_recall_switch_and_active_turn() {
        let recall_hits = Arc::new(AtomicUsize::new(0));
        let confirm_hits = Arc::new(AtomicUsize::new(0));
        let rh = recall_hits.clone();
        let ch = confirm_hits.clone();
        let app = Router::new()
            .route(
                "/recall/unified",
                post(move || {
                    let rh = rh.clone();
                    async move {
                        rh.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({
                            "ok": true,
                            "formattedInjection": "[召回] 历史结论 X",
                            "items": [{"key": "mem:1"}]
                        }))
                    }
                }),
            )
            .route(
                "/recall/unified/confirm",
                post(move || {
                    let ch = ch.clone();
                    async move {
                        ch.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"ok": true}))
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = AgyConfig::load();
        cfg.state_dir = tmp.path().to_path_buf();
        cfg.memory_url = format!("http://{addr}");
        cfg.inject_mood = false;
        cfg.bili_auto_handover = false;

        // Off -> zero recall hits
        cfg.unified_recall_enabled = false;
        let _ = handle_event(&cfg, "PreInvocation", "sess-r", &json!({"lastUserInput": "查一下"})).await;
        assert_eq!(recall_hits.load(Ordering::SeqCst), 0);
        assert!(super::super::nudge::is_session_busy(&cfg, "sess-r"));

        // On -> calls /recall/unified + /confirm and injects block
        cfg.unified_recall_enabled = true;
        let out = handle_event(&cfg, "PreInvocation", "sess-r", &json!({"lastUserInput": "查一下"})).await;
        assert_eq!(recall_hits.load(Ordering::SeqCst), 1);
        assert_eq!(confirm_hits.load(Ordering::SeqCst), 1);
        assert!(out["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap()
            .contains("[召回] 历史结论 X"));

        // Stop clears activeTurn
        let _ = handle_event(&cfg, "Stop", "sess-r", &json!({})).await;
        assert!(!super::super::nudge::is_session_busy(&cfg, "sess-r"));

        srv.abort();
    }
}
