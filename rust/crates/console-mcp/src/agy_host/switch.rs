//! Antigravity `agentapi new-conversation` session switch
//! (mirrors `host/antigravity/lib/switch-session.mjs`).

use super::config::AgyConfig;
use super::nudge::{default_daemon_dir, default_ls_exe, list_reachable_hubs, HubInfo};
use chrono::Utc;
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

pub const OPEN_PROMPT: &str = "看交接（自动）";

fn norm_path(p: &str) -> String {
    p.trim()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn decode_file_uri(uri: &str) -> String {
    let s = uri.trim();
    if let Some(rest) = s.strip_prefix("file:///") {
        let decoded = urlencoding::decode(rest)
            .map(|c| c.into_owned())
            .unwrap_or_else(|_| rest.to_string());
        norm_path(&decoded)
    } else {
        norm_path(s)
    }
}

pub fn find_project_for_workspace(workspace: &str, db_file: &Path) -> String {
    if workspace.trim().is_empty() || !db_file.is_file() {
        return String::new();
    }
    let want = norm_path(workspace);
    if want.is_empty() {
        return String::new();
    }
    let Ok(conn) = Connection::open_with_flags(
        db_file,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return String::new();
    };
    let _ = conn.busy_timeout(Duration::from_millis(1500));
    let mut hits: HashMap<String, usize> = HashMap::new();
    if let Ok(mut stmt) =
        conn.prepare("SELECT project_id, workspace_uris FROM conversation_summaries")
    {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<String>>(0).ok().flatten().unwrap_or_default(),
                r.get::<_, Option<String>>(1).ok().flatten().unwrap_or_default(),
            ))
        }) {
            for (pid, uris_raw) in rows.flatten() {
                if pid.trim().is_empty() {
                    continue;
                }
                let Ok(list) = serde_json::from_str::<Vec<String>>(&uris_raw) else {
                    continue;
                };
                if list.iter().any(|u| decode_file_uri(u) == want) {
                    *hits.entry(pid).or_insert(0) += 1;
                }
            }
        }
    }
    hits.into_iter()
        .max_by(|(p1, c1), (p2, c2)| c1.cmp(c2).then_with(|| p2.cmp(p1)))
        .map(|(pid, _)| pid)
        .unwrap_or_default()
}

pub fn open_handover_db(state_dir: &Path) -> Result<Connection, rusqlite::Error> {
    fs::create_dir_all(state_dir).ok();
    let conn = Connection::open(state_dir.join("bili-handover.db"))?;
    conn.busy_timeout(Duration::from_millis(2000))?;
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS handover_chain (workspace TEXT PRIMARY KEY, count INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS handover_switch_claim (session TEXT PRIMARY KEY, until INTEGER NOT NULL);
         CREATE TABLE IF NOT EXISTS handover_round (
             session TEXT PRIMARY KEY, workspace TEXT NOT NULL, turn TEXT NOT NULL,
             event TEXT, handover INTEGER, switched TEXT, registered INTEGER DEFAULT 1
         );",
    )?;
    // Idempotent migration for existing databases lacking `registered`.
    let _ = conn.execute(
        "ALTER TABLE handover_round ADD COLUMN registered INTEGER DEFAULT 1",
        [],
    );
    Ok(conn)
}

pub async fn start_new_conversation(
    cfg: &AgyConfig,
    workspace: &str,
    prompt: &str,
    timeout_ms: u64,
) -> Value {
    let exe = if cfg.ls_exe.as_os_str().is_empty() {
        default_ls_exe()
    } else {
        cfg.ls_exe.clone()
    };
    start_new_conversation_with(cfg, workspace, prompt, &exe, &[], timeout_ms).await
}

pub async fn start_new_conversation_with(
    cfg: &AgyConfig,
    workspace: &str,
    prompt: &str,
    program: &Path,
    prefix_args: &[&str],
    timeout_ms: u64,
) -> Value {
    let project_id = find_project_for_workspace(workspace, &cfg.summaries_db_path);
    if project_id.is_empty() {
        return json!({
            "ok": false,
            "code": "no-project-for-workspace",
            "error": format!("工作区 {} 找不到对应的 project", workspace),
        });
    }
    let daemon_dir = if cfg.daemon_dir.as_os_str().is_empty() {
        default_daemon_dir()
    } else {
        cfg.daemon_dir.clone()
    };
    let hubs = list_reachable_hubs(&daemon_dir).await;
    let Some(hub) = hubs.into_iter().next() else {
        return json!({
            "ok": false,
            "code": "no-live-hub",
            "error": "找不到可连通的 Antigravity hub",
        });
    };
    if !program.is_file() {
        return json!({
            "ok": false,
            "code": "no-ls-exe",
            "error": format!("找不到 language_server.exe：{}", program.display()),
        });
    }
    call_new_conversation(program, prefix_args, &hub, &project_id, prompt, timeout_ms).await
}

async fn call_new_conversation(
    program: &Path,
    prefix_args: &[&str],
    hub: &HubInfo,
    project_id: &str,
    prompt: &str,
    timeout_ms: u64,
) -> Value {
    let mut cmd = Command::new(program);
    cmd.args(prefix_args)
        .args(["agentapi", "new-conversation", prompt])
        .env("ANTIGRAVITY_LS_ADDRESS", format!("127.0.0.1:{}", hub.http_port))
        .env("ANTIGRAVITY_CSRF_TOKEN", &hub.csrf_token)
        .env("ANTIGRAVITY_PROJECT_ID", project_id)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let out = match timeout(Duration::from_millis(timeout_ms.max(800)), cmd.output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return json!({"ok": false, "code": "exec-failed", "error": e.to_string()});
        }
        Err(_) => {
            return json!({"ok": false, "code": "exec-timeout", "error": "new-conversation timeout"});
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        let msg = if !stderr.trim().is_empty() {
            stderr
        } else {
            format!("exit {}", out.status)
        };
        return json!({"ok": false, "code": "exec-failed", "error": msg.chars().take(400).collect::<String>()});
    }
    let Ok(doc) = serde_json::from_str::<Value>(&stdout) else {
        return json!({"ok": false, "code": "unexpected-output", "error": stdout.chars().take(200).collect::<String>()});
    };
    if let Some(err) = doc.get("error").filter(|v| !v.is_null()) {
        return json!({"ok": false, "code": "api-error", "error": err.to_string()});
    }
    let Some(new_id) = doc
        .get("response")
        .and_then(|r| r.get("newConversation"))
        .and_then(|c| c.get("conversationId"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return json!({"ok": false, "code": "missing-conversation-id", "error": "未返回新 conversationId"});
    };
    json!({"ok": true, "sessionId": new_id, "projectId": project_id})
}

pub async fn maybe_switch_after_stop(cfg: &AgyConfig, session_id: &str, workspace: &str) -> Value {
    if !cfg.bili_auto_switch {return json!({"ok":true,"skipped":true,"reason":"disabled"});}
    let Ok(conn)=open_handover_db(&cfg.state_dir) else{return json!({"ok":false,"code":"handover-db-unavailable"})};
    let round=conn.query_row("SELECT workspace,turn,event,handover,switched FROM handover_round WHERE session=?1",
        [session_id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?))).ok();
    let Some((ws,trigger,Some(_),Some(id),None))=round else{return json!({"ok":false,"code":"handover-required"})};
    if norm_path(&ws)!=norm_path(workspace){return json!({"ok":false,"code":"workspace-mismatch"})}
    let Ok(client)=reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(3)).build() else{return json!({"ok":false,"code":"binding-unavailable"})};
    let bound=match client.get(format!("{}/bindings",cfg.console_url)).send().await {
        Ok(r) if r.status().is_success()=>r.json::<Value>().await.ok(),_=>None
    };
    let binding=bound.as_ref().and_then(|v|v["bindings"].as_array()).and_then(|a|a.iter().find(|b|
        b["agentId"]==cfg.agent_id&&b["purpose"]=="office"&&b["sessionId"]==session_id&&
        b["workspace"].as_str().is_some_and(|v|norm_path(v)==norm_path(workspace))));
    if binding.is_none(){return json!({"ok":false,"code":"stale-office-binding"})}
    let native=match crate::codex_host::native_handover::NativeHandover::begin("antigravity",&cfg.agent_id,
        "office",workspace,session_id,&trigger,&id,true).await {
        Ok(v)=>v,Err(_)=>return json!({"ok":false,"code":"native-handover-unavailable","error":"R2 binding or handover not verified; old session kept"})
    };
    let exe=if cfg.ls_exe.as_os_str().is_empty(){default_ls_exe()}else{cfg.ls_exe.clone()};
    let res=start_new_conversation_with(cfg,workspace,&native.prompt,&exe,&[],15_000).await;
    let new_sid=match res.get("sessionId").and_then(Value::as_str).filter(|s|res["ok"]==true&&!s.is_empty()){
        Some(s)=>s.to_string(),None=>{native.fail("Antigravity native conversation not confirmed").await;return json!({"ok":false,"code":"native-create-unconfirmed"})}
    };
    if new_sid==session_id || !new_sid.bytes().all(|b|b.is_ascii_alphanumeric()||b==b'-'||b==b'_') {
        native.fail("Antigravity returned invalid new session identity").await;
        return json!({"ok":false,"code":"native-session-invalid"});
    }
    if native.dispatch(&new_sid).await.is_err(){
        native.fail("Antigravity native dispatch unconfirmed").await;
        return json!({"ok":false,"code":"native-dispatch-unconfirmed","sessionId":new_sid});
    }
    let brain=std::env::var_os("CONSOLE_ANTIGRAVITY_BRAIN_ROOT").map(std::path::PathBuf::from)
        .unwrap_or_else(||crate::codex_host::config::home_dir().join(".gemini/antigravity/brain"));
    let transcript=brain.join(&new_sid).join(".system_generated/logs/transcript_full.jsonl");
    let deadline=tokio::time::Instant::now()+Duration::from_secs(45);
    while tokio::time::Instant::now()<deadline && !exact_native_receipt(&transcript,&native.prompt) {
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    if !exact_native_receipt(&transcript,&native.prompt) || !register_session(cfg,&new_sid,workspace).await {
        native.fail("Antigravity exact new-session receipt or registration unavailable").await;
        return json!({"ok":false,"code":"native-receipt-unconfirmed","sessionId":new_sid});
    }
    if native.confirm(&new_sid).await.is_err(){
        native.fail("Antigravity native confirmation unavailable").await;
        return json!({"ok":false,"code":"native-confirm-unverified","sessionId":new_sid});
    }
    // Native transition, not local cache, establishes authoritative success.
    let _=conn.execute("UPDATE handover_round SET switched=?1,registered=1 WHERE session=?2 AND handover=?3 AND switched IS NULL",
        params![new_sid,session_id,id]);
    json!({"ok":true,"sessionId":new_sid,"transitionId":native.transition_id})
}

fn exact_native_receipt(path:&Path,prompt:&str)->bool {
    let Ok(bytes)=crate::memory_v2_host::read_native_snapshot(path) else{return false};
    let Ok(text)=std::str::from_utf8(&bytes) else{return false};
    // A native conversation ID alone proves only creation. Match a unique
    // fully written USER_EXPLICIT original request, not a model/sys quotation.
    let wrapped=format!("<USER_REQUEST>\n{prompt}\n</USER_REQUEST>");
    let mut hits=0;
    for l in text.split_inclusive('\n').filter(|l|l.ends_with('\n')){
        let Ok(v)=serde_json::from_str::<Value>(l.trim_end()) else{continue};
        if v["type"]!="USER_INPUT"||v["source"]!="USER_EXPLICIT"||v["step_index"].as_i64().is_none(){continue;}
        let Some(body)=v["content"].as_str() else{continue};
        if body==prompt || body==wrapped || body.strip_prefix(&wrapped).is_some_and(|tail|
            tail.trim().starts_with("<ADDITIONAL_METADATA>")&&tail.trim().ends_with("</ADDITIONAL_METADATA>")){hits+=1;}
    }
    hits==1
}

async fn register_session(cfg: &AgyConfig, session_id: &str, workspace: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
    else {
        return false;
    };
    match client
        .post(format!("{}/sessions", cfg.console_url))
        .json(&json!({
            "agentId": cfg.agent_id,
            "sessionId": session_id,
            "workspace": workspace,
            "nick": cfg.nick,
            "model": cfg.model,
        }))
        .send()
        .await
    {
      Ok(r) if r.status().is_success()=>r.json::<Value>().await.is_ok_and(|v|v["ok"]==true&&v["session"]["sessionId"].as_str().map_or(true,|id|id==session_id)),
      _=>false,
    }
}

#[cfg(test)]
pub async fn maybe_switch_after_stop_with(
    cfg: &AgyConfig,
    session_id: &str,
    workspace: &str,
    program: &Path,
    prefix_args: &[&str],
) -> Value {
    maybe_switch_after_stop_with_timeout(cfg, session_id, workspace, program, prefix_args, 15_000).await
}

#[cfg(test)]
pub async fn maybe_switch_after_stop_with_timeout(
    cfg: &AgyConfig,
    session_id: &str,
    workspace: &str,
    program: &Path,
    prefix_args: &[&str],
    timeout_ms: u64,
) -> Value {
    if !cfg.bili_auto_switch {
        return json!({"ok": true, "skipped": true, "reason": "disabled"});
    }
    let Ok(conn) = open_handover_db(&cfg.state_dir) else {
        return json!({"ok": false, "code": "handover-db-unavailable"});
    };
    let now = Utc::now().timestamp_millis();
    let until = now + 90_000;

    // Step 1: Atomically inspect round state and acquire switch claim in ONE IMMEDIATE transaction.
    let mut conn = conn;
    let action: Result<(String, Option<String>, String, Option<String>), Value> = (|| {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| json!({"ok": false, "code": "handover-db-busy"}))?;
        let round = tx
            .query_row(
                "SELECT workspace, event, handover, switched, COALESCE(registered, 1)
                 FROM handover_round WHERE session = ?1",
                params![session_id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, Option<String>>(1)?,
                        r.get::<_, Option<String>>(2)?,
                        r.get::<_, Option<String>>(3)?,
                        r.get::<_, i64>(4)?,
                    ))
                },
            )
            .ok();
        let Some((r_ws, r_event, Some(r_handover), r_switched, r_registered)) = round else {
            return Err(json!({"ok": true, "skipped": true, "reason": "no-handover"}));
        };
        if let Some(ref existing) = r_switched {
            if !existing.starts_with("unknown:") && !existing.starts_with("creating:") && r_registered != 0 {
                return Err(json!({"ok": true, "skipped": true, "reason": "already-switched", "sessionId": existing}));
            }
        }
        let claimed = tx
            .execute(
                "INSERT INTO handover_switch_claim VALUES (?1, ?2)
                 ON CONFLICT(session) DO UPDATE SET until = excluded.until WHERE until < ?3",
                params![session_id, until, now],
            )
            .map_err(|_| json!({"ok": false, "code": "handover-db-write-failed"}))?;
        if claimed == 0 {
            return Err(json!({"ok": false, "code": "switch-in-progress"}));
        }
        if let Some(ref existing) = r_switched {
            if existing.starts_with("unknown:") || existing.starts_with("creating:") {
                return Err(json!({"ok": false, "code": "switch-outcome-unknown"}));
            }
        }
        // Write-ahead intent BEFORE calling agentapi: if we crash, time out, or fail the
        // post-create UPDATE, even an expired claim must never blindly create a duplicate.
        if r_switched.is_none() {
            let creating = format!("creating:{now}");
            let updated = tx
                .execute(
                    "UPDATE handover_round SET switched = ?1, registered = 0
                     WHERE session = ?2 AND handover = ?3 AND switched IS NULL",
                    params![creating, session_id, r_handover],
                )
                .map_err(|_| json!({"ok": false, "code": "handover-db-write-failed"}))?;
            if updated != 1 {
                return Err(json!({"ok": false, "code": "switch-state-conflict"}));
            }
        }
        tx.commit()
            .map_err(|_| json!({"ok": false, "code": "handover-db-write-failed"}))?;
        Ok((r_ws, r_event, r_handover, r_switched))
    })();

    let (r_ws, r_event, r_handover, existing_unregistered) = match action {
        Ok(v) => v,
        Err(reply) => return reply,
    };
    let ws = if workspace.trim().is_empty() {
        r_ws.as_str()
    } else {
        workspace
    };

    // Helper: persist `registered = 1` (if ok) and release our own claim in ONE checked transaction.
    let finalize_registration = |conn: &mut Connection, new_sid: &str, reg_ok: bool| -> Result<(), &'static str> {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| "handover-db-busy")?;
        let owns_claim = tx
            .query_row(
                "SELECT 1 FROM handover_switch_claim WHERE session = ?1 AND until = ?2",
                params![session_id, until],
                |_| Ok(()),
            )
            .is_ok();
        if !owns_claim {
            return Err("switch-claim-lost");
        }
        if reg_ok {
            let updated = tx
                .execute(
                    "UPDATE handover_round SET registered = 1 WHERE session = ?1 AND switched = ?2",
                    params![session_id, new_sid],
                )
                .map_err(|_| "handover-db-write-failed")?;
            if updated != 1 {
                return Err("switch-state-conflict");
            }
        }
        tx.execute(
            "DELETE FROM handover_switch_claim WHERE session = ?1 AND until = ?2",
            params![session_id, until],
        )
        .map_err(|_| "handover-db-write-failed")?;
        tx.commit().map_err(|_| "handover-db-write-failed")
    };

    // Step 2: Recovery path — conversation was already persisted earlier, ONLY retry `/sessions` registration.
    if let Some(new_sid) = existing_unregistered {
        let reg_ok = register_session(cfg, &new_sid, ws).await;
        if let Err(err_code) = finalize_registration(&mut conn, &new_sid, reg_ok) {
            return json!({"ok": false, "code": err_code, "sessionId": new_sid, "created": true});
        }
        return if reg_ok {
            json!({"ok": true, "sessionId": new_sid, "recoveredRegistration": true})
        } else {
            json!({"ok": false, "code": "session-register-failed", "sessionId": new_sid, "created": true})
        };
    }

    // Step 3: Create the new conversation.
    let res = start_new_conversation_with(cfg, ws, OPEN_PROMPT, program, prefix_args, timeout_ms).await;
    let ok = res.get("ok").and_then(Value::as_bool) == Some(true);
    let code = res.get("code").and_then(Value::as_str).unwrap_or("");

    if ok {
        let Some(new_sid) = res.get("sessionId").and_then(Value::as_str) else {
            return json!({"ok": false, "code": "missing-conversation-id"});
        };
        // Persist-first: durably record `switched = new_sid, registered = 0` BEFORE any network call!
        let persist_res: Result<(), &'static str> = (|| {
            let tx = conn
                .transaction_with_behavior(TransactionBehavior::Immediate)
                .map_err(|_| "handover-db-busy")?;
            let owns_claim = tx
                .query_row(
                    "SELECT 1 FROM handover_switch_claim WHERE session = ?1 AND until = ?2",
                    params![session_id, until],
                    |_| Ok(()),
                )
                .is_ok();
            if !owns_claim {
                return Err("switch-claim-lost");
            }
            let updated = tx
                .execute(
                    "UPDATE handover_round SET switched = ?1, registered = 0
                     WHERE session = ?2 AND handover = ?3 AND switched LIKE 'creating:%'",
                    params![new_sid, session_id, r_handover],
                )
                .map_err(|_| "handover-db-write-failed")?;
            if updated != 1 {
                return Err("switch-state-conflict");
            }
            if r_event.is_some() {
                tx.execute(
                    "INSERT INTO handover_chain VALUES (?1, 1)
                     ON CONFLICT(workspace) DO UPDATE SET count = count + 1",
                    params![r_ws],
                )
                .map_err(|_| "handover-db-write-failed")?;
            }
            tx.commit().map_err(|_| "handover-db-write-failed")
        })();
        if let Err(err_code) = persist_res {
            // Keep claim intact on DB write failure so a concurrent retry cannot blindly recreate.
            return json!({
                "ok": false,
                "code": err_code,
                "sessionId": new_sid,
                "created": true,
            });
        }

        // Now safely register remotely; a crash/failure here leaves `registered = 0` for idempotent retry.
        let reg_ok = register_session(cfg, new_sid, ws).await;
        if let Err(err_code) = finalize_registration(&mut conn, new_sid, reg_ok) {
            return json!({
                "ok": false,
                "code": err_code,
                "sessionId": new_sid,
                "created": true,
            });
        }
        return if reg_ok {
            res
        } else {
            json!({
                "ok": false,
                "code": "session-register-failed",
                "sessionId": new_sid,
                "created": true,
            })
        };
    }

    let is_definitely_not_created = matches!(
        code,
        "no-project-for-workspace" | "no-live-hub" | "no-ls-exe" | "spawn-failed" | "api-error"
    );
    // Only reset write-ahead intent when we can PROVE no conversation was created.
    // Once the CLI process may have started, any timeout, non-zero exit, malformed output,
    // or missing conversationId stays `unknown:<ts>` to forbid blind duplicate creation.
    let release_res: Result<(), &'static str> = (|| {
        let tx = conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| "handover-db-busy")?;
        if is_definitely_not_created {
            tx.execute(
                "UPDATE handover_round SET switched = NULL, registered = 1
                 WHERE session = ?1 AND handover = ?2 AND switched LIKE 'creating:%'",
                params![session_id, r_handover],
            )
            .map_err(|_| "handover-db-write-failed")?;
        } else {
            let marker = format!("unknown:{now}");
            let updated = tx
                .execute(
                    "UPDATE handover_round SET switched = ?1, registered = 0
                     WHERE session = ?2 AND handover = ?3 AND switched LIKE 'creating:%'",
                    params![marker, session_id, r_handover],
                )
                .map_err(|_| "handover-db-write-failed")?;
            if updated != 1 {
                return Err("switch-state-conflict");
            }
        }
        tx.execute(
            "DELETE FROM handover_switch_claim WHERE session = ?1 AND until = ?2",
            params![session_id, until],
        )
        .map_err(|_| "handover-db-write-failed")?;
        tx.commit().map_err(|_| "handover-db-write-failed")
    })();
    if let Err(err_code) = release_res {
        return json!({"ok": false, "code": err_code});
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{routing::post, Router};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn agy_switch_session_fake_cli_success_failure_and_dedupe() {
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("my-ws");
        fs::create_dir_all(&ws).unwrap();
        let ws_uri = format!("file:///{}", ws.to_string_lossy().replace('\\', "/"));

        let db_path = tmp.path().join("conversation_summaries.db");
        let sconn = Connection::open(&db_path).unwrap();
        sconn
            .execute_batch(
                "CREATE TABLE conversation_summaries (conversation_id TEXT, project_id TEXT, workspace_uris TEXT);",
            )
            .unwrap();
        sconn
            .execute(
                "INSERT INTO conversation_summaries VALUES ('c1', 'proj-123', ?1)",
                params![json!([ws_uri]).to_string()],
            )
            .unwrap();
        drop(sconn);

        let hub_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_port = hub_listener.local_addr().unwrap().port();
        let daemon_dir = tmp.path().join("daemon");
        fs::create_dir_all(&daemon_dir).unwrap();
        fs::write(
            daemon_dir.join(format!("hub_{hub_port}.json")),
            json!({"pid": std::process::id(), "httpPort": hub_port, "csrfToken": "csrf-ok"}).to_string(),
        )
        .unwrap();

        let reg_hits = Arc::new(AtomicUsize::new(0));
        let rh = reg_hits.clone();
        let app = Router::new().route(
            "/sessions",
            post(move |axum::Json(b): axum::Json<Value>| {
                let rh = rh.clone();
                async move {
                    assert_eq!(b["sessionId"], "conv-new-1");
                    rh.fetch_add(1, Ordering::SeqCst);
                    axum::Json(json!({"ok": true}))
                }
            }),
        );
        let ctrl = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctrl_addr = ctrl.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(ctrl, app).await.unwrap() });

        let count_file = tmp.path().join("spawn.txt");
        let fake_cli = tmp.path().join("fake-ls.js");
        fs::write(
            &fake_cli,
            format!(
                r#"const fs = require('node:fs');
fs.appendFileSync({cf}, '1\n');
if (process.env.ANTIGRAVITY_PROJECT_ID !== 'proj-123') {{ console.log(JSON.stringify({{error:'bad-proj'}})); process.exit(0); }}
if (process.argv[4] === 'FAIL') {{ console.log(JSON.stringify({{error:'boom'}})); process.exit(0); }}
console.log(JSON.stringify({{response:{{newConversation:{{conversationId:'conv-new-1'}}}}}}));"#,
                cf = json!(count_file.to_string_lossy())
            ),
        )
        .unwrap();
        let node_exe = std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths).find_map(|d| {
                    let p = d.join(if cfg!(windows) { "node.exe" } else { "node" });
                    p.is_file().then_some(p)
                })
            })
            .unwrap();
        let script_arg = fake_cli.to_string_lossy().into_owned();

        let mut cfg = AgyConfig::load();
        cfg.agent_id = "antigravity".into();
        cfg.state_dir = tmp.path().join("state");
        cfg.summaries_db_path = db_path;
        cfg.daemon_dir = daemon_dir;
        cfg.console_url = format!("http://{ctrl_addr}");
        cfg.bili_auto_switch = true;

        // Failure 1: unknown workspace -> no-project-for-workspace
        let f1 = start_new_conversation_with(&cfg, "Z:\\nonexistent", OPEN_PROMPT, &node_exe, &[script_arg.as_str()], 5000).await;
        assert_eq!(f1["code"], "no-project-for-workspace");

        // Failure 2: CLI returns API error -> api-error
        let f2 = start_new_conversation_with(&cfg, &ws.to_string_lossy(), "FAIL", &node_exe, &[script_arg.as_str()], 5000).await;
        assert_eq!(f2["code"], "api-error");

        // Success via maybe_switch_after_stop_with
        let hconn = open_handover_db(&cfg.state_dir).unwrap();
        hconn
            .execute(
                "INSERT INTO handover_round (session, workspace, turn, event, handover, switched, registered)
                 VALUES ('sess-a', ?1, 't1', 'system:sys-im-1', 'HO-202701011200-077', NULL, 1)",
                params![ws.to_string_lossy()],
            )
            .unwrap();
        drop(hconn);
        let ok = maybe_switch_after_stop_with(&cfg, "sess-a", &ws.to_string_lossy(), &node_exe, &[script_arg.as_str()]).await;
        assert_eq!(ok["ok"], true, "{ok}");
        assert_eq!(ok["sessionId"], "conv-new-1");
        assert_eq!(reg_hits.load(Ordering::SeqCst), 1);

        // Repeat call -> skipped, no duplicate creation
        let dup = maybe_switch_after_stop_with(&cfg, "sess-a", &ws.to_string_lossy(), &node_exe, &[script_arg.as_str()]).await;
        assert_eq!(dup["skipped"], true);
        assert_eq!(reg_hits.load(Ordering::SeqCst), 1);
        // Spawned twice total: once for FAIL, once for success (NOT a third time for dup)
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 2);

        drop(hub_listener);
        srv.abort();
    }

    #[tokio::test]
    async fn agy_switch_session_handles_concurrency_register_recovery_and_timeout_guard() {
        use axum::{http::StatusCode, routing::post, Router};
        use std::sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc,
        };
        let tmp = tempfile::tempdir().unwrap();
        let ws = tmp.path().join("ws-rec");
        fs::create_dir_all(&ws).unwrap();
        let ws_uri = format!("file:///{}", ws.to_string_lossy().replace('\\', "/"));
        let db_path = tmp.path().join("conversation_summaries.db");
        let sconn = Connection::open(&db_path).unwrap();
        sconn
            .execute_batch("CREATE TABLE conversation_summaries (conversation_id TEXT, project_id TEXT, workspace_uris TEXT);")
            .unwrap();
        sconn
            .execute(
                "INSERT INTO conversation_summaries VALUES ('c1', 'proj-rec', ?1)",
                params![json!([ws_uri]).to_string()],
            )
            .unwrap();
        drop(sconn);

        let hub_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let hub_port = hub_listener.local_addr().unwrap().port();
        let daemon_dir = tmp.path().join("daemon");
        fs::create_dir_all(&daemon_dir).unwrap();
        fs::write(
            daemon_dir.join(format!("hub_{hub_port}.json")),
            json!({"pid": std::process::id(), "httpPort": hub_port, "csrfToken": "csrf-r"}).to_string(),
        )
        .unwrap();

        let allow_reg = Arc::new(AtomicBool::new(false));
        let reg_hits = Arc::new(AtomicUsize::new(0));
        let ar = allow_reg.clone();
        let rh = reg_hits.clone();
        let app = Router::new().route(
            "/sessions",
            post(move || {
                let ar = ar.clone();
                let rh = rh.clone();
                async move {
                    rh.fetch_add(1, Ordering::SeqCst);
                    if ar.load(Ordering::SeqCst) {
                        (StatusCode::OK, axum::Json(json!({"ok": true})))
                    } else {
                        (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({"ok": false})))
                    }
                }
            }),
        );
        let ctrl = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let ctrl_addr = ctrl.local_addr().unwrap();
        let srv = tokio::spawn(async move { axum::serve(ctrl, app).await.unwrap() });

        let count_file = tmp.path().join("spawn-rec.txt");
        let slow_flag = tmp.path().join("slow.flag");
        let fake_cli = tmp.path().join("fake-ls-rec.js");
        fs::write(
            &fake_cli,
            format!(
                r#"const fs = require('node:fs');
fs.appendFileSync({cf}, '1\n');
if (fs.existsSync({sf})) {{ setTimeout(() => process.exit(0), 5000); }}
else {{ setTimeout(() => console.log(JSON.stringify({{response:{{newConversation:{{conversationId:'conv-rec-1'}}}}}})), 150); }}"#,
                cf = json!(count_file.to_string_lossy()),
                sf = json!(slow_flag.to_string_lossy())
            ),
        )
        .unwrap();
        let node_exe = std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths).find_map(|d| {
                    let p = d.join(if cfg!(windows) { "node.exe" } else { "node" });
                    p.is_file().then_some(p)
                })
            })
            .unwrap();
        let script_arg = fake_cli.to_string_lossy().into_owned();

        let mut cfg = AgyConfig::load();
        cfg.agent_id = "antigravity".into();
        cfg.state_dir = tmp.path().join("state");
        cfg.summaries_db_path = db_path;
        cfg.daemon_dir = daemon_dir;
        cfg.console_url = format!("http://{ctrl_addr}");
        cfg.bili_auto_switch = true;

        // 1. Concurrent switch + initial /sessions failure -> spawns ONCE, preserves conv-rec-1, returns failure
        let hconn = open_handover_db(&cfg.state_dir).unwrap();
        hconn
            .execute(
                "INSERT INTO handover_round (session, workspace, turn, event, handover, switched, registered)
                 VALUES ('sess-c', ?1, 't1', 'system:sys-im-c', 'HO-202701011200-088', NULL, 1)",
                params![ws.to_string_lossy()],
            )
            .unwrap();
        drop(hconn);
        let ws_s = ws.to_string_lossy().into_owned();
        let prefix_args = [script_arg.as_str()];
        let (r1, r2) = tokio::join!(
            maybe_switch_after_stop_with(&cfg, "sess-c", &ws_s, &node_exe, &prefix_args),
            maybe_switch_after_stop_with(&cfg, "sess-c", &ws_s, &node_exe, &prefix_args)
        );
        let codes = vec![r1["code"].as_str().unwrap_or(""), r2["code"].as_str().unwrap_or("")];
        assert!(codes.contains(&"session-register-failed"), "got: {r1} / {r2}");
        assert!(codes.contains(&"switch-in-progress"), "got: {r1} / {r2}");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 1);

        // 2. Retry after /sessions recovers -> ONLY retries registration, NO second CLI spawn
        allow_reg.store(true, Ordering::SeqCst);
        let r3 = maybe_switch_after_stop_with(&cfg, "sess-c", &ws_s, &node_exe, &[script_arg.as_str()]).await;
        assert_eq!(r3["ok"], true, "{r3}");
        assert_eq!(r3["recoveredRegistration"], true);
        assert_eq!(r3["sessionId"], "conv-rec-1");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 1);

        // 3. Ambiguous timeout -> persists unknown marker, retry refuses to recreate
        fs::write(&slow_flag, "1").unwrap();
        let hconn = open_handover_db(&cfg.state_dir).unwrap();
        hconn
            .execute(
                "INSERT INTO handover_round (session, workspace, turn, event, handover, switched, registered)
                 VALUES ('sess-to', ?1, 't2', 'system:sys-im-t', 'HO-202701011200-089', NULL, 1)",
                params![ws.to_string_lossy()],
            )
            .unwrap();
        drop(hconn);
        let rt1 = maybe_switch_after_stop_with_timeout(&cfg, "sess-to", &ws_s, &node_exe, &[script_arg.as_str()], 800).await;
        assert_eq!(rt1["code"], "exec-timeout", "{rt1}");
        let rt2 = maybe_switch_after_stop_with_timeout(&cfg, "sess-to", &ws_s, &node_exe, &[script_arg.as_str()], 800).await;
        assert_eq!(rt2["code"], "switch-outcome-unknown", "{rt2}");
        // Only 2 total spawns across entire test (1 for sess-c, 1 for sess-to)
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), 2);

        // 4. DB write failure ONLY on post-create UPDATE (not write-ahead intent) ->
        //    even after the 90s claim expires and trigger is removed, retry MUST NOT recreate!
        let hconn = open_handover_db(&cfg.state_dir).unwrap();
        hconn
            .execute_batch(
                "CREATE TRIGGER fail_switch_post_create BEFORE UPDATE ON handover_round
                 WHEN NEW.session = 'sess-dbfail' AND NEW.switched NOT LIKE 'creating:%'
                 BEGIN SELECT RAISE(ABORT, 'simulated-db-error'); END;",
            )
            .unwrap();
        hconn
            .execute(
                "INSERT INTO handover_round (session, workspace, turn, event, handover, switched, registered)
                 VALUES ('sess-dbfail', ?1, 't3', 'system:sys-im-d', 'HO-202701011200-090', NULL, 1)",
                params![ws.to_string_lossy()],
            )
            .unwrap();
        drop(hconn);
        fs::remove_file(&slow_flag).unwrap();
        let db_fail = maybe_switch_after_stop_with(&cfg, "sess-dbfail", &ws_s, &node_exe, &prefix_args).await;
        assert_eq!(db_fail["ok"], false, "{db_fail}");
        assert_eq!(db_fail["code"], "handover-db-write-failed", "{db_fail}");
        let spawns_after_fail = fs::read_to_string(&count_file).unwrap().lines().count();
        assert_eq!(spawns_after_fail, 3);

        // Expire the 90s claim AND drop the trigger, then retry -> MUST refuse to recreate!
        let hconn = open_handover_db(&cfg.state_dir).unwrap();
        hconn.execute_batch("DROP TRIGGER fail_switch_post_create;").unwrap();
        hconn
            .execute(
                "UPDATE handover_switch_claim SET until = 0 WHERE session = 'sess-dbfail'",
                [],
            )
            .unwrap();
        drop(hconn);
        let after_expire = maybe_switch_after_stop_with(&cfg, "sess-dbfail", &ws_s, &node_exe, &prefix_args).await;
        assert_eq!(after_expire["ok"], false, "{after_expire}");
        assert_eq!(after_expire["code"], "switch-outcome-unknown", "{after_expire}");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), spawns_after_fail);

        // 5. Persisted new ID interrupted before registration with expired claim -> ONLY retries /sessions!
        let hconn = open_handover_db(&cfg.state_dir).unwrap();
        hconn
            .execute(
                "INSERT INTO handover_round (session, workspace, turn, event, handover, switched, registered)
                 VALUES ('sess-crash', ?1, 't4', 'system:sys-im-x', 'HO-202701011200-091', 'conv-crash-1', 0)",
                params![ws.to_string_lossy()],
            )
            .unwrap();
        hconn
            .execute(
                "INSERT INTO handover_switch_claim VALUES ('sess-crash', 0)",
                [],
            )
            .unwrap();
        drop(hconn);
        let crash_rec = maybe_switch_after_stop_with(&cfg, "sess-crash", &ws_s, &node_exe, &prefix_args).await;
        assert_eq!(crash_rec["ok"], true, "{crash_rec}");
        assert_eq!(crash_rec["recoveredRegistration"], true);
        assert_eq!(crash_rec["sessionId"], "conv-crash-1");
        assert_eq!(fs::read_to_string(&count_file).unwrap().lines().count(), spawns_after_fail);

        // 6. Process exited 0 without conversationId -> treated as unknown, retry MUST NOT recreate
        let no_id_cli = tmp.path().join("fake-ls-noid.js");
        fs::write(&no_id_cli, "console.log(JSON.stringify({}));").unwrap();
        let no_id_arg = [no_id_cli.to_string_lossy().into_owned()];
        let no_id_ref = [no_id_arg[0].as_str()];
        let hconn = open_handover_db(&cfg.state_dir).unwrap();
        hconn
            .execute(
                "INSERT INTO handover_round (session, workspace, turn, event, handover, switched, registered)
                 VALUES ('sess-noid', ?1, 't5', 'system:sys-im-n', 'HO-202701011200-092', NULL, 1)",
                params![ws.to_string_lossy()],
            )
            .unwrap();
        drop(hconn);
        let n1 = maybe_switch_after_stop_with(&cfg, "sess-noid", &ws_s, &node_exe, &no_id_ref).await;
        assert_eq!(n1["code"], "missing-conversation-id", "{n1}");
        let n2 = maybe_switch_after_stop_with(&cfg, "sess-noid", &ws_s, &node_exe, &no_id_ref).await;
        assert_eq!(n2["code"], "switch-outcome-unknown", "{n2}");

        // 7. Process exited non-zero after start -> treated as unknown, retry MUST NOT recreate
        let err_cli = tmp.path().join("fake-ls-exit1.js");
        fs::write(&err_cli, "process.exit(1);").unwrap();
        let err_arg = [err_cli.to_string_lossy().into_owned()];
        let err_ref = [err_arg[0].as_str()];
        let hconn = open_handover_db(&cfg.state_dir).unwrap();
        hconn
            .execute(
                "INSERT INTO handover_round (session, workspace, turn, event, handover, switched, registered)
                 VALUES ('sess-exit1', ?1, 't6', 'system:sys-im-e', 'HO-202701011200-093', NULL, 1)",
                params![ws.to_string_lossy()],
            )
            .unwrap();
        drop(hconn);
        let e1 = maybe_switch_after_stop_with(&cfg, "sess-exit1", &ws_s, &node_exe, &err_ref).await;
        assert_eq!(e1["code"], "exec-failed", "{e1}");
        let e2 = maybe_switch_after_stop_with(&cfg, "sess-exit1", &ws_s, &node_exe, &err_ref).await;
        assert_eq!(e2["code"], "switch-outcome-unknown", "{e2}");

        drop(hub_listener);
        srv.abort();
    }
}

#[cfg(test)]
#[path = "native_handover_test.rs"]
mod native_handover_tests;
