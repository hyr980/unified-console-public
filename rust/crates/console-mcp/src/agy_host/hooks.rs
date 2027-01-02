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

fn system_step(text: impl Into<String>) -> Value {
    json!({
        "systemMessage": {
            "systemMessage": text.into(),
        }
    })
}

fn format_claimed_wakes(claimed: &[Value], session_id: &str) -> (String, bool) {
    let mut direct_blocks: Vec<String> = Vec::new();
    let mut addressed_lines: Vec<String> = Vec::new();
    let mut saw_bili_im = false;

    for it in claimed {
        let ev = it.get("eventId").and_then(Value::as_str).unwrap_or("-");
        let mid = it.get("msgId").and_then(Value::as_str).unwrap_or("-");
        let rid = it.get("roomId").and_then(Value::as_str).unwrap_or("-");
        let purpose = it.get("purpose").and_then(Value::as_str).unwrap_or("office");
        if ev.contains("sys-im-") || mid.contains("sys-im-") {
            saw_bili_im = true;
        }
        if matches!(purpose, "garden" | "media") {
            if let Some(txt) = it
                .get("text")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                direct_blocks.push(txt.to_string());
                continue;
            }
        }
        addressed_lines.push(format!(
            "- eventId={ev} roomId={rid} msgId={mid} sessionId={session_id}。请用 office_call(tool=\"read_message\", args={{\"msgId\":\"{mid}\"}}) 精确读取正文；回复时保留 roomId 与 replyTo。"
        ));
    }

    let mut sections: Vec<String> = Vec::new();
    if !addressed_lines.is_empty() {
        let mut lines = vec![format!(
            "[Unified Console 4.0 办公室通知] 收到 {} 条定向到当前绑定会话的提醒（仅含事件编号与寻址字段，正式正文请通过统一 MCP 读取）：",
            addressed_lines.len()
        )];
        lines.extend(addressed_lines);
        sections.push(lines.join("\n"));
    }
    sections.extend(direct_blocks);
    (sections.join("\n\n"), saw_bili_im)
}

fn maybe_bili_auto_reminder(
    cfg: &AgyConfig,
    session_id: &str,
    ws: &str,
    now_ms: i64,
    saw_bili_im: bool,
) -> Option<String> {
    if !cfg.bili_auto_handover || !saw_bili_im {
        return None;
    }
    let (used, window) = super::usage::read_context_usage(&cfg.conversations_dir, session_id)?;
    if window == 0 {
        return None;
    }
    let pct = (used as f64 / window as f64) * 100.0;
    let threshold = if cfg.bili_auto_threshold_percent > 0.0 {
        cfg.bili_auto_threshold_percent
    } else {
        70.0
    };
    if pct < threshold {
        return None;
    }
    if let Ok(hconn) = super::switch::open_handover_db(&cfg.state_dir) {
        let _ = hconn.execute(
            "INSERT OR REPLACE INTO handover_round (session, workspace, turn, event, handover, switched, registered) VALUES (?1, ?2, ?3, ?4, NULL, NULL, 1)",
            rusqlite::params![session_id, ws, format!("t-{now_ms}"), "system:sys-im"],
        );
    }
    let base = "【自动交接｜不是老大发的】上下文快满了：先把这条 B 站私信处理完并回复。本轮结束时用 memory_write(domain=\"handover\", workspace=\"<绝对路径>\") 写精炼交接";
    if cfg.bili_auto_switch {
        Some(format!("{base}；写完交接后结束本轮，由换会话流程续接。"))
    } else {
        Some(format!("{base}。（本轮**不换会话**，写完交接继续用当前会话。）"))
    }
}

fn get_invocation_num(payload: &Value) -> u64 {
    payload
        .get("invocationNum")
        .or_else(|| payload.get("invocation_num"))
        .and_then(Value::as_u64)
        .unwrap_or(0)
}

async fn fetch_mood_text(cfg: &AgyConfig) -> Option<String> {
    if !cfg.inject_mood {
        return None;
    }
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(cfg.mood_wait_ms.max(400)))
        .build()
        .ok()?;
    let resp = client
        .get(format!("{}/emotion2/state?view=items&maxItems=2", cfg.memory_url))
        .header("x-mem3-agent", &cfg.agent_id)
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let data = resp.json::<Value>().await.ok()?;
    data.get("episodeView")
        .and_then(|v| v.get("rendered"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

async fn handle_event(cfg: &AgyConfig, event: &str, session_id: &str, payload: &Value) -> Value {
    let ws = get_workspace(payload);
    match event {
        "SessionStart" => {
            let mut text = OPENING_FALLBACK.to_string();
            let mut resident_loaded = false;
            if let Ok(resident) = crate::memory_v2_host::with_host_workspace_hint(
                Some(&ws),
                crate::memory_v2_host::opening_resident(),
            )
            .await
            {
                if !resident.trim().is_empty() {
                    text = resident;
                    resident_loaded = true;
                }
            }
            let hint = render_session_hint(session_id);
            let full = if hint.is_empty() || text.contains(&hint) {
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
                entry["openingInjected"] = json!(resident_loaded);
            }
            save_turns(cfg, &turns);

            let mut steps = vec![system_step(full)];
            let claimed = claim_queued_for_session(cfg, session_id).await;
            if !claimed.is_empty() {
                let (wake_text, _) = format_claimed_wakes(&claimed, session_id);
                if !wake_text.is_empty() {
                    steps.push(system_step(wake_text));
                }
            }
            json!({ "injectSteps": steps })
        }
        "PreInvocation" => {
            let mut steps: Vec<Value> = Vec::new();
            let now_ms = Utc::now().timestamp_millis();
            let invocation_num = get_invocation_num(payload);
            // Mark session active so concurrent wakes do not fire duplicate idle nudges.
            let mut turns = load_turns(cfg);
            let already_opened = turns
                .get("sessions")
                .and_then(|s| s.get(session_id))
                .and_then(|e| e.get("openingInjected"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(sessions) = turns.get_mut("sessions").and_then(Value::as_object_mut) {
                let entry = sessions
                    .entry(session_id.to_string())
                    .or_insert_with(|| json!({}));
                entry["activeTurn"] = json!(true);
                entry["activeUpdatedAt"] = json!(now_ms);
                entry["invocationNum"] = json!(invocation_num);
            }
            save_turns(cfg, &turns);

            if !already_opened && invocation_num == 0 {
                if let Ok(resident) = crate::memory_v2_host::with_host_workspace_hint(
                    Some(&ws),
                    crate::memory_v2_host::opening_resident(),
                )
                .await
                {
                    if !resident.trim().is_empty() {
                        let hint = render_session_hint(session_id);
                        let full = if hint.is_empty() || resident.contains(&hint) {
                            resident
                        } else {
                            format!("{resident}\n\n{hint}")
                        };
                        steps.push(system_step(full));
                        let mut turns = load_turns(cfg);
                        if let Some(sessions) =
                            turns.get_mut("sessions").and_then(Value::as_object_mut)
                        {
                            let entry = sessions
                                .entry(session_id.to_string())
                                .or_insert_with(|| json!({}));
                            entry["openingInjected"] = json!(true);
                        }
                        save_turns(cfg, &turns);
                    }
                }
            }

            let claimed = claim_queued_for_session(cfg, session_id).await;
            let mut saw_bili_im = false;
            if !claimed.is_empty() {
                let (wake_text, has_bili) = format_claimed_wakes(&claimed, session_id);
                saw_bili_im = has_bili;
                if !wake_text.is_empty() {
                    steps.push(system_step(wake_text));
                }
            }
            if let Some(reminder) =
                maybe_bili_auto_reminder(cfg, session_id, &ws, now_ms, saw_bili_im)
            {
                steps.push(system_step(reminder));
            }

            // Antigravity fires PreInvocation before every model call in a turn
            // (invocationNum = 0, 1, 2...). Only inject mood and passive recall once per turn.
            if invocation_num == 0 {
                let prompt_text = payload
                    .get("lastUserInput")
                    .or_else(|| payload.get("prompt"))
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim();
                let run_recall = cfg.unified_recall_enabled
                    && !prompt_text.is_empty()
                    && prompt_text != "看交接（自动）";
                let (mood_opt, recall_opt) = tokio::join!(fetch_mood_text(cfg), async {
                    if !run_recall {
                        return None;
                    }
                    let outcome = crate::memory_v2_host::with_host_workspace_hint(
                        Some(&ws),
                        crate::memory_v2_host::passive_recall(
                            prompt_text,
                            session_id,
                            "antigravity",
                            None,
                            false,
                        ),
                    )
                    .await;
                    // AGY PreInvocation has no turnId, so /v2/recall-api/record cannot be called.
                    // Legacy /recall/unified/confirm is not sent and is not treated as equivalent.
                    if outcome.ok && !outcome.formatted.is_empty() {
                        Some(outcome.formatted)
                    } else {
                        None
                    }
                });
                if let Some(mood) = mood_opt {
                    steps.push(system_step(mood));
                }
                if let Some(recall) = recall_opt {
                    steps.push(system_step(recall));
                }
            }

            if steps.is_empty() {
                json!({})
            } else {
                json!({ "injectSteps": steps })
            }
        }
        "PostInvocation" => {
            let now_ms = Utc::now().timestamp_millis();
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
            if !claimed.is_empty() {
                let (wake_text, saw_bili_im) = format_claimed_wakes(&claimed, session_id);
                let mut steps: Vec<Value> = Vec::new();
                if !wake_text.is_empty() {
                    steps.push(system_step(wake_text));
                }
                if let Some(reminder) =
                    maybe_bili_auto_reminder(cfg, session_id, &ws, now_ms, saw_bili_im)
                {
                    steps.push(system_step(reminder));
                }
                if !steps.is_empty() {
                    return json!({
                        "injectSteps": steps,
                        "terminationBehavior": "force_continue",
                    });
                }
            }
            json!({})
        }
        "PostToolUse" => {
            let tool = payload
                .get("toolCall")
                .and_then(|c| c.get("name"))
                .or_else(|| payload.get("toolName"))
                .or_else(|| payload.get("tool_name"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let tool_input = payload
                .get("toolCall")
                .and_then(|c| c.get("args"))
                .or_else(|| payload.get("toolInput"))
                .or_else(|| payload.get("tool_input"));
            let tool_resp = payload.get("toolResponse").or_else(|| payload.get("tool_response"));
            let is_err = payload
                .get("error")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty())
                || tool_resp
                    .and_then(|r| r.get("isError"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            if !is_err
                && tool_resp
                    .and_then(|r| r.get("structuredContent"))
                    .and_then(|r| r.get("ok"))
                    .and_then(Value::as_bool)
                    == Some(true)
                && tool.ends_with("memory_write")
                && tool_input
                    .and_then(|i| i.get("domain"))
                    .and_then(Value::as_str)
                    == Some("handover")
            {
                if let Some(id) = tool_resp
                    .and_then(|r| r.get("structuredContent"))
                    .and_then(|s| s.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| s.starts_with("HO-") && crate::memory_v2_host::is_display_id(s))
                    .map(str::to_string)
                {
                    if let Ok(hconn) = super::switch::open_handover_db(&cfg.state_dir) {
                        let _ = hconn.execute(
                            "UPDATE handover_round SET handover = ?1 WHERE session = ?2 AND event IS NOT NULL",
                            rusqlite::params![id, session_id],
                        );
                    }
                }
            }
            if cfg.emotion_report {
                let (ck, cl) = build_tool_check_event(tool, tool_input, &ws);
                let mut turns = load_turns(cfg);
                if let Some(sessions) = turns.get_mut("sessions").and_then(Value::as_object_mut) {
                    let entry = sessions
                        .entry(session_id.to_string())
                        .or_insert_with(|| json!({"acc": {"steps": 0, "toolCalls": 0, "toolFails": 0, "events": []}}));
                    let acc = entry.get_mut("acc").and_then(Value::as_object_mut);
                    if let Some(a) = acc {
                        let tc = a.get("toolCalls").and_then(Value::as_i64).unwrap_or(0) + 1;
                        let tf = a.get("toolFails").and_then(Value::as_i64).unwrap_or(0)
                            + i64::from(is_err);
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
            let now_ms = Utc::now().timestamp_millis();
            let reason = payload
                .get("terminationReason")
                .and_then(Value::as_str)
                .unwrap_or("");
            let continuation_active = payload
                .get("continuationActive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut report_payload: Option<Value> = None;
            let mut turns = load_turns(cfg);
            if let Some(sessions) = turns.get_mut("sessions").and_then(Value::as_object_mut) {
                if let Some(entry) = sessions.get_mut(session_id) {
                    entry["activeTurn"] = json!(false);
                    entry["activeUpdatedAt"] = json!(now_ms);
                    if cfg.emotion_report {
                        if let Some(acc) = entry.get("acc").and_then(Value::as_object) {
                            let tc = acc.get("toolCalls").and_then(Value::as_i64).unwrap_or(0);
                            if tc > 0 {
                                let tf =
                                    acc.get("toolFails").and_then(Value::as_i64).unwrap_or(0);
                                let evs =
                                    acc.get("events").cloned().unwrap_or_else(|| json!([]));
                                report_payload = Some(json!({
                                    "roundId": format!("agy-{}", now_ms),
                                    "sessionId": session_id,
                                    "workspaceKey": hash_ws_key(&ws),
                                    "steps": tc,
                                    "toolCalls": tc,
                                    "toolFails": tf,
                                    "wallAt": now_ms,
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
            if !continuation_active && reason == "NO_TOOL_CALL" {
                let claimed = claim_queued_for_session(cfg, session_id).await;
                if !claimed.is_empty() {
                    let (mut wake_text, saw_bili_im) = format_claimed_wakes(&claimed, session_id);
                    if let Some(reminder) =
                        maybe_bili_auto_reminder(cfg, session_id, &ws, now_ms, saw_bili_im)
                    {
                        if !wake_text.is_empty() {
                            wake_text.push_str("\n\n");
                        }
                        wake_text.push_str(&reminder);
                    }
                    if !wake_text.is_empty() {
                        let mut turns = load_turns(cfg);
                        if let Some(sessions) =
                            turns.get_mut("sessions").and_then(Value::as_object_mut)
                        {
                            let entry = sessions
                                .entry(session_id.to_string())
                                .or_insert_with(|| json!({}));
                            entry["activeTurn"] = json!(true);
                            entry["activeUpdatedAt"] = json!(Utc::now().timestamp_millis());
                        }
                        save_turns(cfg, &turns);
                        return json!({
                            "decision": "continue",
                            "reason": wake_text,
                        });
                    }
                }
            }
            json!({})
        }
        _ => json!({}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::{get, post}, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    #[tokio::test]
    async fn session_start_and_pre_invocation_use_antigravity_inject_steps_and_debounce() {
        let recall_hits = Arc::new(AtomicUsize::new(0));
        let confirm_hits = Arc::new(AtomicUsize::new(0));
        let resident_hits = Arc::new(AtomicUsize::new(0));
        let rh = recall_hits.clone();
        let ch = confirm_hits.clone();
        let resh = resident_hits.clone();
        let app = Router::new()
            .route(
                "/v2/recall-api/resident",
                get(move || {
                    let resh = resh.clone();
                    async move {
                        resh.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({
                            "ok": true,
                            "systemOpening": "系统开场测试",
                            "sharedText": "[身份] 老大",
                            "personalText": "[身份] 猫猫"
                        }))
                    }
                }),
            )
            .route(
                "/v2/recall-api/full",
                post(move || {
                    let rh = rh.clone();
                    async move {
                        rh.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({
                            "ok": true,
                            "formatted": "[召回] 历史结论 X",
                            "items": [{"key": "ST-202701011629-002", "versionId": "VR-202701011629-003"}]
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
        let data_root = tmp.path().join("data");
        let ctrl_dir = data_root.join("control");
        fs::create_dir_all(&ctrl_dir).unwrap();
        let tok_file = ctrl_dir.join("agy.token");
        fs::write(&tok_file, "test-token").unwrap();
        fs::write(
            ctrl_dir.join("memory-v2-local-host-credentials.json"),
            serde_json::to_string(&json!({
                "schemaVersion": 1,
                "hosts": {
                    "antigravity": {
                        "UC_MEMORY_V2_MEMBER": "antigravity",
                        "UC_MEMORY_V2_WORKSPACE": tmp.path().to_string_lossy(),
                        "UC_MEMORY_V2_BASE_URL": format!("http://{addr}"),
                        "UC_MEMORY_V2_TOKEN_FILE": tok_file.to_string_lossy()
                    }
                }
            }))
            .unwrap(),
        )
        .unwrap();

        let mut cfg = AgyConfig::load();
        cfg.state_dir = tmp.path().to_path_buf();
        cfg.data_root = data_root.clone();
        cfg.memory_url = format!("http://{addr}");
        cfg.inject_mood = false;
        cfg.bili_auto_handover = false;

        crate::memory_v2_host::with_request_identity("antigravity", false, false, &data_root, async {
            // 1. SessionStart emits Antigravity protojson `injectSteps` (never `hookSpecificOutput`).
            let start_out = handle_event(&cfg, "SessionStart", "sess-r", &json!({})).await;
            assert!(start_out.get("hookSpecificOutput").is_none());
            let start_msg = start_out["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap();
            assert!(start_msg.contains("[身份] 猫猫"));
            assert!(start_msg.contains("[Unified Console] 当前会话 ID=sess-r"));
            assert_eq!(resident_hits.load(Ordering::SeqCst), 1);

            // 2. PreInvocation with recall off -> zero recall hits, session marked busy, no re-opening.
            cfg.unified_recall_enabled = false;
            let off_out = handle_event(
                &cfg,
                "PreInvocation",
                "sess-r",
                &json!({"invocationNum": 0, "lastUserInput": "查一下"}),
            )
            .await;
            assert_eq!(off_out, json!({}));
            assert_eq!(recall_hits.load(Ordering::SeqCst), 0);
            assert_eq!(resident_hits.load(Ordering::SeqCst), 1);
            assert!(super::super::nudge::is_session_busy(&cfg, "sess-r"));

            // 3. PreInvocation with recall on & invocationNum=0 -> injects once via `injectSteps`.
            cfg.unified_recall_enabled = true;
            let out = handle_event(
                &cfg,
                "PreInvocation",
                "sess-r",
                &json!({"invocationNum": 0, "lastUserInput": "查一下"}),
            )
            .await;
            assert!(out.get("hookSpecificOutput").is_none());
            assert_eq!(recall_hits.load(Ordering::SeqCst), 1);
            assert_eq!(confirm_hits.load(Ordering::SeqCst), 0);
            assert!(out["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap()
                .contains("[召回] 历史结论 X"));

            // 4. PreInvocation with invocationNum=1 (mid-turn tool follow-up) -> debounced!
            let mid_out = handle_event(
                &cfg,
                "PreInvocation",
                "sess-r",
                &json!({"invocationNum": 1, "lastUserInput": "查一下"}),
            )
            .await;
            assert_eq!(mid_out, json!({}));
            assert_eq!(recall_hits.load(Ordering::SeqCst), 1);

            // 5. Existing session that missed SessionStart gets opening once on PreInvocation(0).
            let fallback_out = handle_event(
                &cfg,
                "PreInvocation",
                "sess-existing",
                &json!({"invocationNum": 0, "lastUserInput": "你好"}),
            )
            .await;
            let steps = fallback_out["injectSteps"].as_array().unwrap();
            assert_eq!(steps.len(), 2);
            assert!(steps[0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap()
                .contains("[身份] 猫猫"));
            assert!(steps[1]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap()
                .contains("[召回] 历史结论 X"));
            assert_eq!(resident_hits.load(Ordering::SeqCst), 2);

            // Second turn on sess-existing does NOT re-inject opening.
            let second_turn = handle_event(
                &cfg,
                "PreInvocation",
                "sess-existing",
                &json!({"invocationNum": 0, "lastUserInput": "继续"}),
            )
            .await;
            assert_eq!(second_turn["injectSteps"].as_array().unwrap().len(), 1);
            assert_eq!(resident_hits.load(Ordering::SeqCst), 2);

            // 6. Stop clears activeTurn.
            let _ = handle_event(&cfg, "Stop", "sess-r", &json!({})).await;
            assert!(!super::super::nudge::is_session_busy(&cfg, "sess-r"));

            // 7. PostInvocation claims queued wake and requests force_continue.
            let qpath = cfg.wake_queue_file();
            fs::write(
                &qpath,
                serde_json::to_string(&json!({
                    "items": [{
                        "id": "w1",
                        "eventId": "ev1",
                        "roomId": "room_1",
                        "msgId": "msg_1",
                        "sessionId": "sess-r",
                        "purpose": "office",
                        "stage": "queued"
                    }],
                    "seen": []
                }))
                .unwrap(),
            )
            .unwrap();
            let post_out = handle_event(&cfg, "PostInvocation", "sess-r", &json!({})).await;
            assert_eq!(post_out["terminationBehavior"], "force_continue");
            assert!(post_out["injectSteps"][0]["systemMessage"]["systemMessage"]
                .as_str()
                .unwrap()
                .contains("msg_1"));

            // 8. Stop(NO_TOOL_CALL, continuationActive=false) claims queued wake and returns continue.
            fs::write(
                &qpath,
                serde_json::to_string(&json!({
                    "items": [{
                        "id": "w2",
                        "eventId": "ev2",
                        "roomId": "room_1",
                        "msgId": "msg_2",
                        "sessionId": "sess-r",
                        "purpose": "office",
                        "stage": "queued"
                    }],
                    "seen": []
                }))
                .unwrap(),
            )
            .unwrap();
            let stop_out = handle_event(
                &cfg,
                "Stop",
                "sess-r",
                &json!({"terminationReason": "NO_TOOL_CALL", "continuationActive": false}),
            )
            .await;
            assert_eq!(stop_out["decision"], "continue");
            assert!(stop_out["reason"].as_str().unwrap().contains("msg_2"));
            assert!(super::super::nudge::is_session_busy(&cfg, "sess-r"));
        })
        .await;

        srv.abort();
    }
}
