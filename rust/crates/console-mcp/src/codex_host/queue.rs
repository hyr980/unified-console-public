//! Codex queue CLI & history verification (mirrors `host/codex/lib/codex-queue.mjs`).

use super::config::CodexConfig;
use rusqlite::{params, Connection, OpenFlags};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use tokio::process::Command;
use tokio::time::timeout;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct DeliveredEvent {
    pub found: bool,
    pub at_ms: i64,
    pub turn_id: String,
    pub item_id: String,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct QueueResult {
    pub ok: bool,
    pub queue_id: Option<String>,
    pub code: Option<&'static str>,
    pub error: Option<String>,
    pub mode: Option<&'static str>,
}

/// Search `thread_history_1.sqlite` for a userMessage containing `event_id`.
/// Returns `None` when the DB cannot be opened/queried.
pub fn find_delivered_event(db_path: &Path, thread_id: &str, event_id: &str) -> Option<DeliveredEvent> {
    if !db_path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(1500));
    let escaped = event_id
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    let like = format!("%{escaped}%");
    let mut stmt = conn
        .prepare(
            "SELECT item_id, turn_id, created_at_ms FROM thread_items
             WHERE thread_id = ?1 AND item_type = 'userMessage' AND item_json LIKE ?2 ESCAPE '\\'
             ORDER BY rowid DESC LIMIT 1",
        )
        .ok()?;
    let row = stmt.query_row(params![thread_id, like], |r| {
        Ok(DeliveredEvent {
            found: true,
            item_id: r.get::<_, Option<String>>(0).ok().flatten().unwrap_or_default(),
            turn_id: r.get::<_, Option<String>>(1).ok().flatten().unwrap_or_default(),
            at_ms: r.get::<_, Option<i64>>(2).ok().flatten().unwrap_or(0),
        })
    });
    match row {
        Ok(ev) => Some(ev),
        Err(rusqlite::Error::QueryReturnedNoRows) => Some(DeliveredEvent {
            found: false,
            at_ms: 0,
            turn_id: String::new(),
            item_id: String::new(),
        }),
        Err(_) => None,
    }
}

/// Queue a message using the official `codex queue --thread <id> --message <text>` CLI.
/// Strips legacy `CODEX_CLI_PATH` so the proxy launcher is never re-entered.
pub async fn queue_message(cfg: &CodexConfig, thread_id: &str, text: &str, timeout_ms: u64) -> QueueResult {
    let tid = thread_id.trim();
    if tid.is_empty() {
        return QueueResult {
            ok: false,
            queue_id: None,
            code: Some("no-thread"),
            error: Some("没有目标会话 id".into()),
            mode: None,
        };
    }
    if cfg.codex_exe.as_os_str().is_empty() || !cfg.codex_exe.is_file() {
        return QueueResult {
            ok: false,
            queue_id: None,
            code: Some("no-exe"),
            error: Some(format!(
                "找不到 codex CLI 可执行文件：{}",
                cfg.codex_exe.display()
            )),
            mode: None,
        };
    }

    let mut cmd = Command::new(&cfg.codex_exe);
    cmd.args(["queue", "--thread", tid, "--message", text])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("CODEX_CLI_PATH")
        .kill_on_drop(true);
    if !cfg.codex_home.as_os_str().is_empty() {
        cmd.env("CODEX_HOME", &cfg.codex_home);
        if cfg.codex_home.is_dir() {
            cmd.current_dir(&cfg.codex_home);
        }
    }
    #[cfg(windows)]
    cmd.creation_flags(0x0800_0000);

    let output = match timeout(Duration::from_millis(timeout_ms.max(1000)), cmd.output()).await {
        Ok(Ok(o)) => o,
        Ok(Err(e)) => {
            return QueueResult {
                ok: false,
                queue_id: None,
                code: Some("exec-failed"),
                error: Some(e.to_string().chars().take(800).collect()),
                mode: None,
            };
        }
        Err(_) => {
            return QueueResult {
                ok: false,
                queue_id: None,
                code: Some("exec-failed"),
                error: Some("codex queue timeout".into()),
                mode: None,
            };
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    if !output.status.success() {
        let msg = if !stderr.trim().is_empty() {
            stderr
        } else {
            format!("exit {}", output.status)
        };
        return QueueResult {
            ok: false,
            queue_id: None,
            code: Some("exec-failed"),
            error: Some(msg.chars().take(800).collect()),
            mode: None,
        };
    }

    match parse_queued_output(&stdout) {
        Some((queue_id, matched_tid)) if matched_tid == tid => QueueResult {
            ok: true,
            queue_id: Some(queue_id),
            code: None,
            error: None,
            mode: Some("cli"),
        },
        Some((_, matched_tid)) => QueueResult {
            ok: false,
            queue_id: None,
            code: Some("thread-mismatch"),
            error: Some(format!("排队回执的会话与目标不一致（{matched_tid} !== {tid}）")),
            mode: None,
        },
        None => QueueResult {
            ok: false,
            queue_id: None,
            code: Some("unexpected-output"),
            error: Some(format!(
                "codex queue 的输出认不出来：{}",
                stdout.chars().take(200).collect::<String>()
            )),
            mode: None,
        },
    }
}

pub fn parse_queued_output(stdout: &str) -> Option<(String, String)> {
    // Expected: `Queued message <queueId> for thread <threadId>.`
    let lower = stdout.to_ascii_lowercase();
    let idx = lower.find("queued message ")?;
    let after = &stdout[idx + "queued message ".len()..];
    let mut parts = after.split_whitespace();
    let queue_id = parts.next()?.trim_end_matches('.');
    let kw_for = parts.next()?;
    let kw_thread = parts.next()?;
    if !kw_for.eq_ignore_ascii_case("for") || !kw_thread.eq_ignore_ascii_case("thread") {
        return None;
    }
    let thread_id = parts.next()?.trim_end_matches('.');
    let is_id = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    if is_id(queue_id) && is_id(thread_id) {
        Some((queue_id.to_string(), thread_id.to_string()))
    } else {
        None
    }
}

pub fn build_nudge_message(thread_id: &str, event_id: &str, msg_id: &str, seq: Option<i64>) -> String {
    let ev = if event_id.is_empty() { "-" } else { event_id };
    let mid = if msg_id.is_empty() { "-" } else { msg_id };
    let seq_s = seq.map(|n| n.to_string()).unwrap_or_else(|| "-".into());
    [
        "[Unified Console 4.0 办公室] 有定向到你的消息，请立刻处理：".to_string(),
        "调用 office_call(tool=\"read_messages\") 读取正文。".to_string(),
        format!("eventId={ev}"),
        format!("msgId={mid}"),
        format!("seq={seq_s}"),
        format!("threadId={thread_id}"),
    ]
    .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_codex_queue_receipt() {
        let out = "Queued message q_123-abc for thread 01a2c957-75bd-7b01-b454-4649eb9b48e7.\n";
        assert_eq!(
            parse_queued_output(out),
            Some((
                "q_123-abc".into(),
                "01a2c957-75bd-7b01-b454-4649eb9b48e7".into()
            ))
        );
        assert_eq!(parse_queued_output("something else"), None);
    }
}
