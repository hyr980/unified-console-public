//! Background maintenance tasks, dream apply, revive_window, dream_pending, and nightly gate.
//! Strictly aligned with Node.js `lib/protocol/tasks.mjs`, `dream.mjs`, `dream-todo.mjs`, `revive.mjs`:
//!   - `maint_tasks` states: `claimable | in_progress | pending_apply | done | failed | cancelled`
//!   - `maint_tasks` columns: `candidates`, `total`, `dedupe_key`, `lease_owner`, `lease_token`, `error`, `finished_at`
//!   - `maint_notify` columns: `kind`, `last_attempt_at`, `next_attempt_at`, `lease_owner`, `notify_token`, `lease_until`, `paused`
//!   - `revive_window` (singular) with `until`; `dream_pending` with `version_at`
//!   - Dream verdicts: `['revive', 'rewrite', 'merge', 'archive', 'keep']` (`merge` requires `mergeWith`)

use chrono::Utc;
use console_shared::address::address_template;
use rand::Rng;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Compiled-in generic maintenance prompts (Git source of truth, host-agnostic).
pub const BUILTIN_MAINT_DIGEST_PROMPT: &str = include_str!("../../../../prompts/maint-digest.md");
pub const BUILTIN_MAINT_DREAM_PROMPT: &str = include_str!("../../../../prompts/maint-dream.md");

/// Ensure the generic maintenance scratch/staging directory exists under `<dataRoot>/maintenance`.
pub fn ensure_maintenance_dir(data_root: &Path) -> PathBuf {
    let dir = data_root.join("maintenance");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Render the host-agnostic maintenance task prompt for any agent/host.
pub fn render_task_prompt(
    kind: &str,
    task_id: &str,
    total: i64,
    memory_base: &str,
    agent_id: &str,
    data_root: &Path,
) -> Value {
    let is_dream = kind == "dream";
    let (raw, source) = if is_dream {
        (BUILTIN_MAINT_DREAM_PROMPT.trim(), "prompts/maint-dream.md")
    } else {
        (BUILTIN_MAINT_DIGEST_PROMPT.trim(), "prompts/maint-digest.md")
    };
    let maint_dir = ensure_maintenance_dir(data_root);
    let filled = raw
        .replace("{{taskId}}", task_id)
        .replace("{{total}}", &total.to_string())
        .replace("{{memoryBase}}", memory_base)
        .replace("{{agentId}}", agent_id);
    let prompt = address_template(data_root, &filled);
    json!({
        "ok": true,
        "taskId": task_id,
        "kind": kind,
        "source": source,
        "maintenanceDir": maint_dir.to_string_lossy(),
        "prompt": prompt,
    })
}

pub const NIGHTLY_MIN_NEW_ITEMS: i64 = 20;
pub const NIGHTLY_MAX_GAP_DAYS: i64 = 7;
pub const DEFAULT_REVIVE_DAYS: i64 = 7;
pub const REVIVE_WINDOW_MS: i64 = DEFAULT_REVIVE_DAYS * 24 * 3600 * 1000;
pub const MAX_ATTEMPTS: i64 = 3;
pub const PENDING_APPLY_AUTO_DONE_MS: i64 = 6 * 3600 * 1000;
pub const DEFAULT_NOTIFY_LEASE_MS: i64 = 120 * 1000;

fn lease_ms_for_kind(kind: &str) -> i64 {
    match kind {
        "dream" => 30 * 60 * 1000,
        "digest" => 120 * 60 * 1000,
        _ => 15 * 60 * 1000,
    }
}

fn gen_token(prefix: &str) -> String {
    let r: u64 = rand::thread_rng().gen();
    format!("{prefix}-{}-{r:012x}", Utc::now().timestamp_millis())
}

pub fn get_task(db: &Connection, task_id: &str) -> Option<Value> {
    db.query_row(
        "SELECT id, kind, state, candidates, total, dedupe_key, lease_owner, lease_until, attempts, result, error, created_at, updated_at, finished_at
         FROM maint_tasks WHERE id = ?",
        params![task_id],
        |r| {
            let cand_raw: Option<String> = r.get(3)?;
            let res_raw: Option<String> = r.get(9)?;
            Ok(json!({
                "id": r.get::<_, String>(0)?,
                "kind": r.get::<_, String>(1)?,
                "state": r.get::<_, String>(2)?,
                "candidates": cand_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "total": r.get::<_, i64>(4)?,
                "dedupeKey": r.get::<_, Option<String>>(5)?,
                "leaseOwner": r.get::<_, Option<String>>(6)?,
                "claimedBy": r.get::<_, Option<String>>(6)?,
                "leaseUntil": r.get::<_, Option<i64>>(7)?,
                "attempts": r.get::<_, i64>(8)?,
                "maxAttempts": MAX_ATTEMPTS,
                "result": res_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()),
                "error": r.get::<_, Option<String>>(10)?,
                "lastError": r.get::<_, Option<String>>(10)?,
                "createdAt": r.get::<_, i64>(11)?,
                "updatedAt": r.get::<_, i64>(12)?,
                "finishedAt": r.get::<_, Option<i64>>(13)?,
            }))
        },
    )
    .ok()
}

pub fn create_task(db: &Connection, kind: &str, candidates: &Value, dedupe_key: Option<&str>) -> Value {
    let k = kind.trim();
    if k.is_empty() {
        return json!({ "ok": false, "error": "kind 必填" });
    }
    if let Ok(existing_id) = db.query_row::<String, _, _>(
        "SELECT id FROM maint_tasks WHERE kind = ? AND state IN ('claimable', 'in_progress', 'pending_apply') LIMIT 1",
        params![k],
        |r| r.get(0),
    ) {
        return json!({
            "ok": true,
            "deduplicated": true,
            "created": false,
            "id": existing_id,
            "kind": k,
            "task": get_task(db, &existing_id),
        });
    }
    if let Some(dk) = dedupe_key.filter(|s| !s.trim().is_empty()) {
        if let Ok(existing_id) = db.query_row::<String, _, _>(
            "SELECT id FROM maint_tasks WHERE dedupe_key = ? AND state IN ('claimable', 'in_progress', 'pending_apply') LIMIT 1",
            params![dk],
            |r| r.get(0),
        ) {
            return json!({
                "ok": true,
                "deduplicated": true,
                "created": false,
                "id": existing_id,
                "kind": k,
                "task": get_task(db, &existing_id),
            });
        }
    }

    let now = Utc::now().timestamp_millis();
    let id = format!(
        "{k}-{}-{:06x}",
        Utc::now().format("%Y%m%d%H%M%S"),
        rand::thread_rng().gen::<u32>() & 0xffffff
    );
    let cand_str = serde_json::to_string(candidates).unwrap_or_else(|_| "[]".to_string());
    let total = candidates
        .as_array()
        .map(|a| a.len() as i64)
        .or_else(|| candidates.get("ids").and_then(|v| v.as_array()).map(|a| a.len() as i64))
        .unwrap_or(0);

    if let Err(e) = db.execute(
        "INSERT INTO maint_tasks (id, kind, state, candidates, total, dedupe_key, attempts, created_at, updated_at)
         VALUES (?, ?, 'claimable', ?, ?, ?, 0, ?, ?)",
        params![id, k, cand_str, total, dedupe_key, now, now],
    ) {
        return json!({ "ok": false, "error": e.to_string() });
    }
    let _ = db.execute(
        "INSERT INTO maint_notify (task_id, kind, created_at) VALUES (?, ?, ?)",
        params![id, k, now],
    );
    json!({
        "ok": true,
        "deduplicated": false,
        "created": true,
        "id": id,
        "kind": k,
        "state": "claimable",
        "task": get_task(db, &id),
    })
}

pub fn list_tasks(db: &Connection, state: Option<&str>, kind: Option<&str>) -> Value {
    let Ok(mut stmt) = db.prepare(
        "SELECT id FROM maint_tasks ORDER BY created_at DESC LIMIT 100",
    ) else {
        return json!({ "ok": true, "count": 0, "tasks": [] });
    };
    let mut out = Vec::new();
    if let Ok(ids) = stmt.query_map([], |r| r.get::<_, String>(0)) {
        for id in ids.flatten() {
            if let Some(t) = get_task(db, &id) {
                if let Some(st) = state {
                    if t["state"].as_str() != Some(st) {
                        continue;
                    }
                }
                if let Some(kd) = kind {
                    if t["kind"].as_str() != Some(kd) {
                        continue;
                    }
                }
                out.push(t);
            }
        }
    }
    json!({ "ok": true, "count": out.len(), "tasks": out })
}

pub fn claim_task(db: &Connection, task_id: &str, owner: &str, ttl_ms: Option<i64>) -> Value {
    let Ok((kind, attempts)) = db.query_row::<(String, i64), _, _>(
        "SELECT kind, attempts FROM maint_tasks WHERE id = ?",
        params![task_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ) else {
        return json!({ "ok": false, "code": "not-found", "error": format!("任务不存在：{task_id}") });
    };
    if attempts >= MAX_ATTEMPTS {
        return json!({ "ok": false, "code": "max-attempts", "error": "任务已达最大重试次数" });
    }
    let now = Utc::now().timestamp_millis();
    let lease_until = now + ttl_ms.unwrap_or_else(|| lease_ms_for_kind(&kind));
    let token = gen_token("claim");
    let changed = db
        .execute(
            "UPDATE maint_tasks
             SET state='in_progress', lease_token=?, lease_owner=?, lease_until=?, attempts=attempts+1, updated_at=?
             WHERE id=? AND (state='claimable' OR (state='in_progress' AND lease_until < ?)) AND attempts < ?",
            params![token, owner, lease_until, now, task_id, now, MAX_ATTEMPTS],
        )
        .unwrap_or(0);
    if changed == 0 {
        return json!({ "ok": false, "code": "not-claimable", "error": "任务已被别人领走或不可领" });
    }
    json!({
        "ok": true,
        "id": task_id,
        "token": token,
        "claimToken": token,
        "leaseOwner": owner,
        "claimedBy": owner,
        "leaseUntil": lease_until,
    })
}

pub fn renew_lease(db: &Connection, task_id: &str, token: &str, ttl_ms: Option<i64>) -> Value {
    let Ok((kind, state, cur_token)) = db.query_row::<(String, String, Option<String>), _, _>(
        "SELECT kind, state, lease_token FROM maint_tasks WHERE id = ?",
        params![task_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ) else {
        return json!({ "ok": false, "code": "not-found", "error": format!("任务不存在：{task_id}") });
    };
    if cur_token.as_deref() != Some(token) {
        return json!({ "ok": false, "code": "stale-claim", "error": "领取凭据不对：这件已经被重派，续不了" });
    }
    if state != "in_progress" {
        return json!({ "ok": false, "code": "lease-expired", "error": format!("这件现在是 {state}，续不了（超时被放回可领的要重新 claim）") });
    }
    let now = Utc::now().timestamp_millis();
    let lease_until = now + ttl_ms.unwrap_or_else(|| lease_ms_for_kind(&kind));
    let changed = db
        .execute(
            "UPDATE maint_tasks SET lease_until=?, updated_at=? WHERE id=? AND state='in_progress' AND lease_token=?",
            params![lease_until, now, task_id, token],
        )
        .unwrap_or(0);
    if changed == 0 {
        return json!({ "ok": false, "code": "stale-claim", "error": "续租时状态已经变了" });
    }
    json!({ "ok": true, "id": task_id, "leaseUntil": lease_until })
}

/// Validates dream result matching Node.js `lib/protocol/dream.mjs`:
///   VERDICTS = ['revive', 'rewrite', 'merge', 'archive', 'keep']
///   `merge` requires non-empty `mergeWith` array.
pub fn validate_dream_result(result: &Value) -> Result<(), String> {
    let Some(items) = result
        .get("items")
        .or_else(|| result.get("judgments"))
        .and_then(|v| v.as_array())
    else {
        return Err("做梦结果缺 items/judgments 数组".into());
    };
    let mut seen = BTreeSet::new();
    for it in items {
        let Some(id) = it.get("id").and_then(|v| v.as_i64()) else {
            return Err("每条判定必须带数字 id".into());
        };
        if !seen.insert(id) {
            return Err(format!("同一条 id={id} 不能判两次"));
        }
        let verdict = it.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
        if !matches!(verdict, "revive" | "rewrite" | "merge" | "archive" | "keep") {
            return Err(format!(
                "不合法的判定词：{verdict}（只允许 revive / rewrite / merge / archive / keep）"
            ));
        }
        if verdict == "merge" {
            let ok_mw = it
                .get("mergeWith")
                .and_then(|v| v.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            if !ok_mw {
                return Err(format!("id={id} 判为 merge 但缺少非空 mergeWith 数组"));
            }
        }
    }
    Ok(())
}

pub fn submit_task(db: &Connection, task_id: &str, token: &str, result: &Value) -> Value {
    let Ok((kind, state, cur_token, lease_until)) = db.query_row::<(String, String, Option<String>, Option<i64>), _, _>(
        "SELECT kind, state, lease_token, lease_until FROM maint_tasks WHERE id = ?",
        params![task_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    ) else {
        return json!({ "ok": false, "code": "not-found", "error": format!("任务不存在：{task_id}") });
    };
    let now = Utc::now().timestamp_millis();
    if cur_token.as_deref() != Some(token) {
        return json!({ "ok": false, "code": "stale-claim", "error": "领取凭据不匹配（任务可能已被别人领走）" });
    }
    if state == "claimable" {
        return json!({ "ok": false, "code": "lease-expired", "error": "任务租约已过期并被放回可领，请重新 claim 后提交" });
    }
    if state != "in_progress" {
        return json!({ "ok": false, "code": "stale-claim", "error": format!("这件现在是 {state}，交不了结果") });
    }
    if let Some(lu) = lease_until {
        if now > lu {
            return json!({ "ok": false, "code": "lease-expired", "error": "任务租约已过期" });
        }
    }
    if kind == "dream" {
        if let Err(e) = validate_dream_result(result) {
            return json!({ "ok": false, "code": "invalid-result", "error": e });
        }
    }
    let res_str = serde_json::to_string(result).unwrap_or_else(|_| "{}".to_string());
    let _ = db.execute(
        "UPDATE maint_tasks SET state='pending_apply', result=?, updated_at=? WHERE id=? AND lease_token=?",
        params![res_str, now, task_id, token],
    );
    json!({ "ok": true, "id": task_id, "state": "pending_apply" })
}

/// Apply a submitted dream task matching `lib/protocol/dream.mjs`:
///   - `keep` / `revive`: updates ONLY `verified_at` (never version/body/tier/heat!)
///   - `revive`: inserts/updates `revive_window(item_id, until, task_id, verdict, reason, reviewer, created_at, refreshed_at)`
///   - `rewrite` / `merge` (and `archive` when `!allow_archive`): records in `dream_pending(item_id, verdict, task_id, version_at, ...)`
///   - `archive` when `allow_archive == true`: sets `status='archived', verified_at=now`
///   - Transitions task to `'done'` (matching Node.js `STATES`) and sets `finished_at`.
pub fn apply_task(db: &Connection, task_id: &str, reviewer: Option<&str>, allow_archive: bool) -> Value {
    let Ok((kind, state, result_raw)) = db.query_row::<(String, String, Option<String>), _, _>(
        "SELECT kind, state, result FROM maint_tasks WHERE id = ?",
        params![task_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    ) else {
        return json!({ "ok": false, "code": "not-found", "error": format!("任务不存在：{task_id}") });
    };
    if state != "pending_apply" {
        return json!({ "ok": false, "code": "bad-state", "error": format!("任务状态为 {state}，不是 pending_apply") });
    }
    let now = Utc::now().timestamp_millis();
    let mut applied = 0usize;
    let mut verified = 0usize;
    let mut revived = 0usize;
    let mut deferred = 0usize;

    if kind == "dream" {
        if let Some(res_val) = result_raw.and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
            if let Some(items) = res_val
                .get("items")
                .or_else(|| res_val.get("judgments"))
                .and_then(|v| v.as_array())
            {
                for it in items {
                    let Some(item_id) = it.get("id").and_then(|v| v.as_i64()) else {
                        continue;
                    };
                    let verdict = it.get("verdict").and_then(|v| v.as_str()).unwrap_or("");
                    let reason = it.get("reason").and_then(|v| v.as_str()).unwrap_or("");
                    let row: Option<(String, i64)> = db
                        .query_row(
                            "SELECT status, version FROM items WHERE id = ?",
                            params![item_id],
                            |r| Ok((r.get(0)?, r.get(1)?)),
                        )
                        .ok();
                    let Some((item_status, item_ver)) = row else {
                        continue;
                    };
                    if item_status == "archived" {
                        deferred += 1;
                        continue;
                    }
                    if verdict == "rewrite" || verdict == "merge" || (verdict == "archive" && !allow_archive) {
                        let _ = db.execute(
                            "INSERT INTO dream_pending (item_id, verdict, task_id, version_at, reason, reviewer, created_at, refreshed_at)
                             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
                             ON CONFLICT(item_id) DO UPDATE SET
                               verdict=excluded.verdict, task_id=excluded.task_id, version_at=excluded.version_at,
                               reason=excluded.reason, reviewer=excluded.reviewer, refreshed_at=excluded.refreshed_at",
                            params![item_id, verdict, task_id, item_ver, reason, reviewer, now, now],
                        );
                        deferred += 1;
                        continue;
                    }
                    if verdict == "archive" {
                        let _ = db.execute(
                            "UPDATE items SET status = 'archived', verified_at = ? WHERE id = ?",
                            params![now, item_id],
                        );
                    } else {
                        let _ = db.execute(
                            "UPDATE items SET verified_at = ? WHERE id = ?",
                            params![now, item_id],
                        );
                    }
                    verified += 1;
                    applied += 1;
                    if verdict == "revive" {
                        let until = now + REVIVE_WINDOW_MS;
                        let _ = db.execute(
                            "INSERT INTO revive_window (item_id, until, task_id, verdict, reason, reviewer, created_at, refreshed_at)
                             VALUES (?, ?, ?, 'revive', ?, ?, ?, ?)
                             ON CONFLICT(item_id) DO UPDATE SET
                               until=excluded.until, task_id=COALESCE(excluded.task_id, revive_window.task_id),
                               verdict=excluded.verdict,
                               reason=CASE WHEN excluded.reason <> '' THEN excluded.reason ELSE revive_window.reason END,
                               reviewer=COALESCE(excluded.reviewer, revive_window.reviewer),
                               refreshed_at=excluded.refreshed_at",
                            params![item_id, until, task_id, reason, reviewer, now, now],
                        );
                        revived += 1;
                    }
                }
            }
        }
    }

    let _ = db.execute(
        "UPDATE maint_tasks SET state='done', finished_at=?, updated_at=? WHERE id=?",
        params![now, now, task_id],
    );
    json!({
        "ok": true,
        "id": task_id,
        "state": "done",
        "applied": applied,
        "verified": verified,
        "revived": revived,
        "deferred": deferred,
    })
}

pub fn complete_task(db: &Connection, task_id: &str, notify_agents: &[String], kind: &str) -> Value {
    let now = Utc::now().timestamp_millis();
    let changed = db
        .execute(
            "UPDATE maint_tasks SET state='done', finished_at=?, updated_at=? WHERE id=? AND state IN ('pending_apply','in_progress')",
            params![now, now, task_id],
        )
        .unwrap_or(0);
    if changed == 0 {
        return json!({ "ok": false, "code": "bad-state", "error": "任务当前状态不能 complete" });
    }
    let mut notice_errors: Vec<String> = Vec::new();
    for a in notify_agents {
        let aid = a.trim();
        if !aid.is_empty() {
            // ⚠️⚠️ 2026-12-06 修（复审发现，阻断 A3）：
            //    ① 原来少了 `text` 这一列（旧库里它是 NOT NULL）⇒ INSERT 必然失败；
            //    ② 错误被 `let _ =` 吞掉 ⇒ 接口照回 ok:true，通知一条没发出去也看不出来。
            //    ⇒ 补 `text`（给一句真正可读的正文），并且**不再静默吞错**：
            //      失败时把原因放进返回值的 `noticeErrors`，调用方（/complete）能看见。
            let text = format!(
                "维护任务 {task_id} 已完成（kind={kind}），请去看一眼永久层"
            );
            if let Err(e) = db.execute(
                "INSERT INTO agent_notices (agent_id, from_agent, kind, task_id, text, created_at) \
                 VALUES (?, ?, ?, ?, ?, ?)",
                params![aid, "system", kind, task_id, text, now],
            ) {
                notice_errors.push(format!("{aid}: {e}"));
            }
        }
    }
    if notice_errors.is_empty() {
        json!({ "ok": true, "id": task_id, "state": "done" })
    } else {
        json!({
            "ok": true,
            "id": task_id,
            "state": "done",
            // 任务本身做完了，所以 ok 仍是 true；但通知没发出去必须让人看见
            "noticeErrors": notice_errors,
        })
    }
}

pub fn fail_task(db: &Connection, task_id: &str, token: &str, error: &str, requeue: bool) -> Value {
    let Ok((cur_token, attempts)) = db.query_row::<(Option<String>, i64), _, _>(
        "SELECT lease_token, attempts FROM maint_tasks WHERE id = ?",
        params![task_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    ) else {
        return json!({ "ok": false, "code": "not-found", "error": format!("任务不存在：{task_id}") });
    };
    if cur_token.as_deref() != Some(token) {
        return json!({ "ok": false, "code": "stale-claim", "error": "领取凭据不对，这次报失败不算你的" });
    }
    let now = Utc::now().timestamp_millis();
    let next_state = if requeue && attempts < MAX_ATTEMPTS {
        "claimable"
    } else {
        "failed"
    };
    let _ = db.execute(
        "UPDATE maint_tasks SET state=?, error=?, lease_token=NULL, lease_owner=NULL, lease_until=NULL, updated_at=? WHERE id=?",
        params![next_state, error, now, task_id],
    );
    json!({ "ok": true, "id": task_id, "state": next_state })
}

/// Cancel a task AND settle its pending notifications.
pub fn cancel_task(db: &Connection, task_id: &str, reason: &str) -> Value {
    let now = Utc::now().timestamp_millis();
    let changed = db
        .execute(
            "UPDATE maint_tasks SET state='cancelled', error=?, lease_token=NULL, lease_until=NULL, updated_at=? WHERE id=? AND state NOT IN ('done','cancelled')",
            params![reason, now, task_id],
        )
        .unwrap_or(0);
    let settled_notifies = db
        .execute(
            "UPDATE maint_notify SET delivered_at=?, lease_owner=NULL, notify_token=NULL, lease_until=NULL, next_attempt_at=NULL, last_error=? WHERE task_id=? AND delivered_at IS NULL",
            params![now, reason, task_id],
        )
        .unwrap_or(0);
    json!({
        "ok": changed > 0,
        "id": task_id,
        "cancelled": changed > 0,
        "settledNotifies": settled_notifies,
    })
}

/// Expire stale leases (preserving `lease_token` for `lease-expired` distinction),
/// auto-complete stale `pending_apply` (>6h) to `done`, and reopen `maint_notify`
/// only when `delivered_at < t.updated_at` (prevents infinite reopen loop!).
pub fn expire_leases(db: &Connection) -> Value {
    let now = Utc::now().timestamp_millis();
    let expired = db
        .execute(
            "UPDATE maint_tasks SET state='claimable', lease_owner=NULL, lease_until=NULL, updated_at=?
             WHERE state='in_progress' AND lease_until IS NOT NULL AND lease_until < ? AND attempts < ?",
            params![now, now, MAX_ATTEMPTS],
        )
        .unwrap_or(0);
    let failed = db
        .execute(
            "UPDATE maint_tasks SET state='failed', lease_owner=NULL, lease_until=NULL, error='lease expired & max attempts reached', updated_at=?
             WHERE state='in_progress' AND lease_until IS NOT NULL AND lease_until < ? AND attempts >= ?",
            params![now, now, MAX_ATTEMPTS],
        )
        .unwrap_or(0);
    let auto_done = db
        .execute(
            "UPDATE maint_tasks SET state='done', finished_at=?, updated_at=?
             WHERE state='pending_apply' AND updated_at < ?",
            params![now, now, now - PENDING_APPLY_AUTO_DONE_MS],
        )
        .unwrap_or(0);
    let reopened = db
        .execute(
            "UPDATE maint_notify
             SET delivered_at=NULL, next_attempt_at=NULL, lease_owner=NULL, notify_token=NULL, lease_until=NULL
             WHERE delivered_at IS NOT NULL AND paused=0
               AND EXISTS (
                 SELECT 1 FROM maint_tasks t
                 WHERE t.id = maint_notify.task_id AND t.state='claimable'
                   AND maint_notify.delivered_at < t.updated_at
               )",
            [],
        )
        .unwrap_or(0);
    json!({
        "ok": true,
        "expired": expired,
        "failed": failed,
        "autoDone": auto_done,
        "reopened": reopened,
    })
}

pub fn pending_notifications(db: &Connection, limit: usize) -> Value {
    let now = Utc::now().timestamp_millis();
    let lim = limit.clamp(1, 100) as i64;
    let Ok(mut stmt) = db.prepare(
        "SELECT n.id, n.task_id, n.kind, n.attempts, n.notify_token, n.lease_owner, n.lease_until, t.total, t.state
         FROM maint_notify n
         JOIN maint_tasks t ON t.id = n.task_id
         WHERE n.delivered_at IS NULL AND n.paused = 0
           AND (n.next_attempt_at IS NULL OR n.next_attempt_at <= ?)
           AND (n.lease_until IS NULL OR n.lease_until < ?)
           AND (t.state = 'claimable' OR (t.state = 'in_progress' AND t.lease_until < ?))
         ORDER BY n.id ASC LIMIT ?",
    ) else {
        return json!({ "ok": true, "items": [] });
    };
    let items: Vec<Value> = stmt
        .query_map(params![now, now, now, lim], |r| {
            Ok(json!({
                "id": r.get::<_, i64>(0)?,
                "taskId": r.get::<_, String>(1)?,
                "kind": r.get::<_, String>(2)?,
                "attempts": r.get::<_, i64>(3)?,
                "notifyToken": r.get::<_, Option<String>>(4)?,
                "leaseOwner": r.get::<_, Option<String>>(5)?,
                "leaseUntil": r.get::<_, Option<i64>>(6)?,
                "total": r.get::<_, i64>(7)?,
                "state": r.get::<_, String>(8)?,
            }))
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default();
    json!({ "ok": true, "count": items.len(), "items": items })
}

pub fn claim_notifications(db: &Connection, owner: &str, limit: usize) -> Value {
    let now = Utc::now().timestamp_millis();
    let until = now + DEFAULT_NOTIFY_LEASE_MS;
    let pending = pending_notifications(db, limit);
    let mut claimed = Vec::new();
    if let Some(arr) = pending.get("items").and_then(|v| v.as_array()) {
        for it in arr {
            let Some(nid) = it.get("id").and_then(|v| v.as_i64()) else {
                continue;
            };
            let ntok = gen_token("ntf");
            let changed = db
                .execute(
                    "UPDATE maint_notify SET lease_owner=?, notify_token=?, lease_until=?
                     WHERE id=? AND delivered_at IS NULL AND paused=0 AND (lease_until IS NULL OR lease_until < ?)",
                    params![owner, ntok, until, nid, now],
                )
                .unwrap_or(0);
            if changed > 0 {
                let mut rec = it.clone();
                rec["notifyToken"] = json!(ntok);
                rec["leaseOwner"] = json!(owner);
                rec["leaseUntil"] = json!(until);
                claimed.push(rec);
            }
        }
    }
    json!({ "ok": true, "count": claimed.len(), "items": claimed })
}

pub fn mark_notified(
    db: &Connection,
    notify_id: i64,
    ok: bool,
    notify_token: Option<&str>,
    error: Option<&str>,
) -> Value {
    let cur_token: Option<String> = match db.query_row(
        "SELECT notify_token FROM maint_notify WHERE id = ?",
        params![notify_id],
        |r| r.get(0),
    ) {
        Ok(t) => t,
        Err(_) => return json!({ "ok": false, "code": "not-found", "error": "通知不存在" }),
    };
    if let (Some(got), Some(want)) = (notify_token, cur_token.as_deref()) {
        if got != want {
            return json!({ "ok": false, "code": "stale-notify-claim", "error": "notifyToken 不匹配" });
        }
    }
    let now = Utc::now().timestamp_millis();
    if ok {
        let _ = db.execute(
            "UPDATE maint_notify SET delivered_at=?, attempts=attempts+1, last_attempt_at=?, next_attempt_at=NULL, lease_owner=NULL, notify_token=NULL, lease_until=NULL, last_error=NULL WHERE id=?",
            params![now, now, notify_id],
        );
    } else {
        let next_at = now + 60_000;
        let _ = db.execute(
            "UPDATE maint_notify SET attempts=attempts+1, last_attempt_at=?, next_attempt_at=?, lease_owner=NULL, notify_token=NULL, lease_until=NULL, last_error=? WHERE id=?",
            params![now, next_at, error.unwrap_or("delivery-failed"), notify_id],
        );
    }
    json!({ "ok": true, "id": notify_id, "delivered": ok })
}

pub fn pause_notification(db: &Connection, notify_id: i64, paused: bool) -> Value {
    let p = if paused { 1 } else { 0 };
    let changed = db
        .execute(
            "UPDATE maint_notify SET paused=?, lease_owner=NULL, notify_token=NULL, lease_until=NULL WHERE id=?",
            params![p, notify_id],
        )
        .unwrap_or(0);
    json!({ "ok": changed > 0, "id": notify_id, "paused": paused })
}

/// Strictly READ-ONLY listing of `dream_pending` (reads `version_at` & `created_at` matching Node.js).
pub fn list_dream_pending(db: &Connection) -> Value {
    let Ok(mut stmt) = db.prepare(
        "SELECT d.item_id, d.version_at, d.verdict, d.task_id, d.reason, d.reviewer, d.created_at, d.refreshed_at,
                COALESCE(i.title,''), COALESCE(i.category,''), COALESCE(i.status,''), COALESCE(i.version, 0)
         FROM dream_pending d
         LEFT JOIN items i ON i.id = d.item_id
         ORDER BY COALESCE(d.refreshed_at, d.created_at) DESC",
    ) else {
        return json!({ "ok": true, "count": 0, "items": [] });
    };
    let items: Vec<Value> = stmt
        .query_map([], |r| {
            let marked_ver: i64 = r.get(1)?;
            let cur_ver: i64 = r.get(11)?;
            Ok(json!({
                "itemId": r.get::<_, i64>(0)?,
                "versionAt": marked_ver,
                "itemVersion": marked_ver,
                "currentVersion": cur_ver,
                "stale": cur_ver > 0 && cur_ver != marked_ver,
                "verdict": r.get::<_, String>(2)?,
                "taskId": r.get::<_, Option<String>>(3)?,
                "reason": r.get::<_, Option<String>>(4)?,
                "reviewer": r.get::<_, Option<String>>(5)?,
                "createdAt": r.get::<_, i64>(6)?,
                "refreshedAt": r.get::<_, Option<i64>>(7)?,
                "title": r.get::<_, String>(8)?,
                "category": r.get::<_, String>(9)?,
                "itemStatus": r.get::<_, String>(10)?,
            }))
        })
        .map(|rows| rows.flatten().collect())
        .unwrap_or_default();
    json!({ "ok": true, "count": items.len(), "items": items })
}

/// Nightly gate: counts ONLY genuine new knowledge (`version = 1 AND COALESCE(origin,'') != 'pool'`),
/// enforces `minNewItems = 20` and `maxGapDays = 7`.
pub fn check_nightly_gate(db: &Connection, last_nightly_ms: i64) -> Value {
    let now = Utc::now().timestamp_millis();
    let new_items: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM items
             WHERE status='active' AND COALESCE(domain,'memory')='memory'
               AND version = 1 AND COALESCE(origin,'') != 'pool'
               AND indexed_at > ?",
            params![last_nightly_ms],
            |r| r.get(0),
        )
        .unwrap_or(0);
    let gap_days = if last_nightly_ms > 0 {
        (now - last_nightly_ms) / 86_400_000
    } else {
        0
    };
    let run = new_items >= NIGHTLY_MIN_NEW_ITEMS || (last_nightly_ms > 0 && gap_days >= NIGHTLY_MAX_GAP_DAYS);
    json!({
        "run": run,
        "newItems": new_items,
        "minNewItems": NIGHTLY_MIN_NEW_ITEMS,
        "gapDays": gap_days,
        "maxGapDays": NIGHTLY_MAX_GAP_DAYS,
    })
}
