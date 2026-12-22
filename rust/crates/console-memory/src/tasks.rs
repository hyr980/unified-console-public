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
pub const BUILTIN_MAINT_EXTRACT_PROMPT: &str = include_str!("../../../../prompts/maint-extract.md");

/// Ensure the generic maintenance scratch/staging directory exists under `<dataRoot>/maintenance`.
pub fn ensure_maintenance_dir(data_root: &Path) -> PathBuf {
    let dir = data_root.join("maintenance");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// Render the host-agnostic maintenance task prompt for any agent/host.
// Deployment opt-in: absent file keeps loopback development compatibility.
// A present but unreadable/malformed file MUST NOT fall back to compatibility.
pub struct MaintenanceAuth {
    pub agent_id: String,
    pub token: String,
}

pub fn maintenance_auth(data_root: &Path) -> Result<Option<MaintenanceAuth>, ()> {
    let path = data_root.join("maintenance-auth.json");
    let raw = match std::fs::read(&path) {
        Ok(raw) => raw,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            // A dangling symlink is not an absent policy.
            return match std::fs::symlink_metadata(&path) {
                Err(m) if m.kind() == std::io::ErrorKind::NotFound => Ok(None),
                _ => Err(()),
            };
        },
        Err(_) => return Err(()),
    };
    let v: Value = serde_json::from_slice(&raw).map_err(|_| ())?;
    let id = v.get("agentId").and_then(Value::as_str).ok_or(())?;
    let token = v.get("token").and_then(Value::as_str).ok_or(())?;
    if !console_shared::identity::is_valid_agent_id(id) || token.len() < 32
        || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(());
    }
    Ok(Some(MaintenanceAuth { agent_id: id.to_owned(), token: token.to_owned() }))
}

/// Maintenance does not gain a bypass over private memory. Explicit private
/// legacy rows without an agent key use their author as the fallback owner.
pub fn maintenance_scope_visible(scope: &str, agent: &str, author: &str, owner: &str) -> bool {
    if scope == "user-global" { return true; }
    if !agent.is_empty() { return agent == owner; }
    if scope == "agent-private" { return !author.is_empty() && author == owner; }
    true
}

pub fn maintenance_item_visible(db: &Connection, id: i64, owner: &str) -> bool {
    db.query_row(
        "SELECT COALESCE(scope,'user-global'),COALESCE(agent_key,''),COALESCE(author_id,'') FROM items WHERE id=? AND domain='memory' AND status='active'",
        params![id], |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?)),
    ).ok().is_some_and(|(scope,agent,author)| maintenance_scope_visible(&scope,&agent,&author,owner))
}

pub fn render_task_prompt(
    kind: &str,
    task_id: &str,
    total: i64,
    memory_base: &str,
    agent_id: &str,
    data_root: &Path,
) -> Value {
    let (raw, source) = match kind {
        "dream" => (BUILTIN_MAINT_DREAM_PROMPT.trim(), "prompts/maint-dream.md"),
        "extract" => (BUILTIN_MAINT_EXTRACT_PROMPT.trim(), "prompts/maint-extract.md"),
        _ => (BUILTIN_MAINT_DIGEST_PROMPT.trim(), "prompts/maint-digest.md"),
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
        "extract" => 30 * 60 * 1000,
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

    if !matches!(k, "digest" | "dream") {
        return apply_error("invalid-kind", "只支持 digest 或 dream");
    }
    let Some(raw) = candidates.as_array().or_else(|| candidates.get("ids").and_then(Value::as_array)) else {
        return apply_error("invalid-candidates", "候选应为数组");
    };
    if raw.is_empty() {
        return apply_error("invalid-candidates", "请提供已有条目作为候选");
    }
    let mut snapshot = Vec::new();
    let mut selected = BTreeSet::new();
    for c in raw {
        let Some(cid) = candidate_id(c) else { return apply_error("invalid-candidates", "候选缺数字 id"); };
        if !selected.insert(cid) { return apply_error("invalid-candidates", "候选重复"); }
        let ver = match db.query_row("SELECT version FROM items WHERE id=? AND status='active' AND domain='memory'",params![cid],|r|r.get::<_,i64>(0)) {
            Ok(ver)=>ver, Err(rusqlite::Error::QueryReturnedNoRows)=>return apply_error("invalid-candidates",format!("候选 #{cid} 不存在或不再活跃")),
            Err(e)=>return apply_error("store-error",e),
        };
        if c.get("version").and_then(Value::as_i64).is_some_and(|v|v!=ver) {
            return apply_error("stale",format!("候选 #{cid} 已变化"));
        }
        snapshot.push(json!({"id":cid,"version":ver}));
    }
    let candidates = Value::Array(snapshot);
    let now = Utc::now().timestamp_millis();
    let id = format!(
        "{k}-{}-{:06x}",
        Utc::now().format("%Y%m%d%H%M%S"),
        rand::thread_rng().gen::<u32>() & 0xffffff
    );
    let cand_str = serde_json::to_string(&candidates).unwrap_or_else(|_| "[]".to_string());
    let total = candidates
        .as_array()
        .map(|a| a.len() as i64)
        .or_else(|| candidates.get("ids").and_then(|v| v.as_array()).map(|a| a.len() as i64))
        .unwrap_or(0);

    let create_res: Result<(), rusqlite::Error> = (|| {
        db.execute_batch("BEGIN IMMEDIATE")?;
        db.execute(
            "INSERT INTO maint_tasks (id, kind, state, candidates, total, dedupe_key, attempts, created_at, updated_at)
             VALUES (?, ?, 'claimable', ?, ?, ?, 0, ?, ?)",
            params![id, k, cand_str, total, dedupe_key, now, now],
        )?;
        db.execute(
            "INSERT INTO maint_notify (task_id, kind, created_at) VALUES (?, ?, ?)",
            params![id, k, now],
        )?;
        db.execute_batch("COMMIT")
    })();
    if let Err(e) = create_res {
        let _ = db.execute_batch("ROLLBACK");
        return json!({ "ok": false, "error": e.to_string() });
    }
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

fn apply_error(code: &str, error: impl std::fmt::Display) -> Value {
    json!({"ok":false,"code":code,"error":error.to_string()})
}

fn candidate_id(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.get("id").and_then(Value::as_i64))
}

type PlanError = (&'static str, String);

fn apply_to_db(
    db: &Connection, id: &str, kind: &str, candidates: &Value, result: &Value,
    owner: &str, reviewer: Option<&str>, allow_archive: bool, now: i64,
) -> Result<Value, PlanError> {
    let sql_error = |e: rusqlite::Error| ("store-error", e.to_string());
    let invalid = |s: &str| ("invalid-result", s.to_string());
    let mut allowed = std::collections::BTreeMap::new();
    for c in candidates.as_array().or_else(|| candidates.get("ids").and_then(Value::as_array))
        .ok_or_else(|| invalid("任务没有候选列表"))?
    {
        if let Some(id) = candidate_id(c) {
            allowed.insert(id, c.get("version").and_then(Value::as_i64));
        }
    }
    let mut seen = BTreeSet::new();
    let mut applied = 0;
    let mut revived = 0;
    let mut deferred = 0;
    let mut deferred_cleared = 0;
    let mut written = Vec::new();

    // Require a specific task candidate and compare versions before any effective decision.
    // The transaction rolls back the whole batch if one candidate is stale.
    let load = |item: &Value, seen: &mut BTreeSet<i64>| {
        let iid = candidate_id(item).ok_or_else(|| invalid("缺数字 id"))?;
        let candidate_ver = allowed.get(&iid).ok_or_else(|| invalid("不是本任务的候选"))?;
        if !seen.insert(iid) {
            return Err(invalid("候选重复"));
        }
        let version = item.get("version").and_then(Value::as_i64).or(*candidate_ver)
            .ok_or_else(|| invalid("请带上刚读到的候选 version"))?;
        let row = db.query_row(
            "SELECT status,version,COALESCE(scope,'user-global'),COALESCE(workspace_key,''),COALESCE(agent_key,''),COALESCE(origin,''),source_space FROM items WHERE id=? AND domain='memory'",
            params![iid],
            |r| Ok((r.get::<_,String>(0)?,r.get::<_,i64>(1)?,r.get::<_,String>(2)?,r.get::<_,String>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?,r.get::<_,Option<String>>(6)?)),
        ).map_err(|e| if matches!(e,rusqlite::Error::QueryReturnedNoRows) {
            ("stale",format!("候选 #{iid} 已不存在"))
        } else { sql_error(e) })?;
        if row.1 != version || row.0 != "active" {
            return Err(("stale",format!("候选 #{iid} 已变化，请重读后再判断")));
        }
        if !maintenance_item_visible(db, iid, owner) { return Err(invalid("候选不在维护者可见范围")); }
        Ok((iid,row.1,row.2,row.3,row.4,row.5,row.6))
    };

    match kind {
        "dream" => {
            validate_dream_result(result).map_err(|e| ("invalid-result",e))?;
            let items = result.get("items").or_else(|| result.get("judgments")).and_then(Value::as_array).unwrap();
            if items.is_empty() { return Err(invalid("至少需要一条判定")); }
            // 本轮判为 rewrite/merge 的条目只记待办、不改正文；先撤掉它原来的待办，
            // 下面按本轮结论重新挂，免得上轮遗留的旧结论挡住同一次的重新判定。
            for it in items {
                let iid = candidate_id(it).ok_or_else(|| invalid("缺数字 id"))?;
                let verdict = it["verdict"].as_str().unwrap_or_default();
                if matches!(verdict,"rewrite"|"merge") || (verdict == "archive" && !allow_archive) {
                    db.execute("DELETE FROM dream_pending WHERE item_id=?",params![iid]).map_err(sql_error)?;
                }
            }
            for it in items {
                let (iid,version,scope,workspace,agent,_,_) = load(it,&mut seen)?;
                if it["verdict"].as_str()==Some("merge") {
                    for target in it["mergeWith"].as_array().into_iter().flatten() {
                        let Some(tid)=target.as_i64() else { return Err(invalid("mergeWith 需要候选 id")); };
                        if tid==iid || !maintenance_item_visible(db,tid,owner) { return Err(invalid("合并目标不可见或是自身")); }
                        let dest=db.query_row("SELECT COALESCE(scope,'user-global'),COALESCE(workspace_key,''),COALESCE(agent_key,'') FROM items WHERE id=?",params![tid],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,String>(2)?))).map_err(sql_error)?;
                        if dest!=(scope.clone(),workspace.clone(),agent.clone()) { return Err(invalid("合并目标工作区或范围不同")); }
                    }
                }
                let verdict = it["verdict"].as_str().unwrap_or_default();
                let reason = it["reason"].as_str().unwrap_or_default();
                if matches!(verdict,"rewrite"|"merge") || (verdict == "archive" && !allow_archive) {
                    db.execute(
                        "INSERT INTO dream_pending (item_id,verdict,task_id,version_at,reason,reviewer,created_at,refreshed_at)
                         VALUES (?,?,?,?,?,?,?,?) ON CONFLICT(item_id) DO UPDATE SET verdict=excluded.verdict,task_id=excluded.task_id,version_at=excluded.version_at,reason=excluded.reason,reviewer=excluded.reviewer,refreshed_at=excluded.refreshed_at",
                        params![iid,verdict,id,version,reason,reviewer,now,now],
                    ).map_err(sql_error)?;
                    deferred += 1;
                    continue;
                }
                if verdict == "archive" {
                    db.execute("UPDATE items SET status='archived',verified_at=? WHERE id=?",params![now,iid]).map_err(sql_error)?;
                } else {
                    db.execute("UPDATE items SET verified_at=? WHERE id=?",params![now,iid]).map_err(sql_error)?;
                }
                // 变更审计 dream-review（旧 Node protocol/dream.mjs：actor=`dream:<who>`，不碰 heat/version）
                let fields = if verdict == "archive" { vec!["verified".to_string(), "status".to_string()] } else { vec!["verified".to_string()] };
                let note = format!("[{id}] {verdict}：{}", if reason.is_empty() { "（没写理由）" } else { reason });
                crate::audit::audit_write(
                    db,
                    &format!("dream:{}", reviewer.unwrap_or("")),
                    iid,
                    "dream-review",
                    &fields,
                    Some(&serde_json::json!({"body": null, "summary": null})),
                    Some(&serde_json::json!({"body": null, "summary": null})),
                    Some(version),
                    Some(&note),
                );
                if verdict == "revive" {
                    db.execute(
                        "INSERT INTO revive_window (item_id,until,task_id,verdict,reason,reviewer,created_at,refreshed_at)
                         VALUES (?,?,?,'revive',?,?,?,?) ON CONFLICT(item_id) DO UPDATE SET until=excluded.until,task_id=excluded.task_id,reason=excluded.reason,reviewer=excluded.reviewer,refreshed_at=excluded.refreshed_at",
                        params![iid,now+REVIVE_WINDOW_MS,id,reason,reviewer,now,now],
                    ).map_err(sql_error)?;
                    revived += 1;
                }
                applied += 1;
            }
            // 清账：待办对应的条目被改过（版本变了＝有人动手）、归档/作废了、或已不存在，
            // 就不用再等。旧版 Node 的 `sweepPending` 在这里补回；不这样做，待办会越积越多、
            // 而且永远把已经处理过的条目挡在抽样之外。
            deferred_cleared = sweep_dream_pending(db).map_err(sql_error)?;
        }
        "digest" => {
            let groups = result.get("groups").and_then(Value::as_array)
                .filter(|a| !a.is_empty()).ok_or_else(|| invalid("消化结果需要非空 groups"))?;
            for (n,g) in groups.iter().enumerate() {
                let keep = g["keep"].as_str().unwrap_or_default();
                if !matches!(keep,"rule"|"event"|"garbage") { return Err(invalid("keep 必须是 rule、event 或 garbage")); }
                let sources = g["items"].as_array().filter(|a| !a.is_empty()).ok_or_else(|| invalid("每组需要非空 items"))?;
                let mut rows = Vec::new();
                for item in sources {
                    let row = load(item,&mut seen)?;
                    if row.5 != "pool" { return Err(invalid("消化只能使用竞争档原料")); }
                    rows.push(row);
                }
                let (_,_,scope,workspace,agent,_,source_space) = &rows[0];
                if rows.iter().any(|r| &r.2 != scope || &r.3 != workspace || &r.4 != agent || &r.6 != source_space) {
                    return Err(invalid("每组原料的工作区和可见范围必须相同"));
                }
                if !agent.is_empty() && agent != owner {
                    return Err(invalid("不能处理其他成员的私有原料"));
                }
                if keep != "garbage" {
                    let title = g["title"].as_str().unwrap_or_default().trim();
                    let body = g["body"].as_str().unwrap_or_default().trim();
                    let category = g["category"].as_str().unwrap_or_default().trim();
                    if title.is_empty() || title.chars().count()>120 || body.is_empty() || category.is_empty() ||
                        !db.query_row("SELECT EXISTS(SELECT 1 FROM categories WHERE name=?)",params![category],|r|r.get::<_,bool>(0)).map_err(sql_error)? {
                        return Err(invalid("落库组需提供 1–120 字标题、正文和已存在的类目"));
                    }
                    let fallback = if keep == "rule" && scope != "user-global" && agent.is_empty() { owner } else { agent };
                    let target = g["agentKey"].as_str().unwrap_or(fallback).trim();
                    if (!target.is_empty() && target != owner) || (!agent.is_empty() && target != agent)
                        || (keep == "rule" && scope != "user-global" && target.is_empty()) {
                        return Err(invalid("不能扩大原料可见范围或写入别人的永久层"));
                    }
                    let target_scope = if target.is_empty() {scope.as_str()} else {"agent-private"};
                    let tier = if keep=="rule" {"dynamic"} else {"hot"};
                    let inject = if keep=="rule" {"always"} else {"none"};
                    let rel=format!("digest://{id}/{n}");
                    let head:String=body.chars().take(60).collect();
                    db.execute(
                        "INSERT INTO items(rel,title,category,body,summary_head,indexed_at,mtime,status,source,track,scope,workspace_key,agent_key,domain,tier,inject_kind,origin,author_id,source_space) VALUES (?,?,?,?,?,?,?,'active','digest','agent',?,?,?,'memory',?,?,'digest',?,?)",
                        params![rel,title,category,body,head,now,chrono::Local::now().format("%Y-%m-%d").to_string(),target_scope,workspace,target,tier,inject,if keep=="rule" && target.is_empty() {""} else {owner},source_space],
                    ).map_err(sql_error)?;
                    written.push(db.last_insert_rowid());
                }
                let mark=if keep=="garbage" {"archived"} else {"superseded"};
                for (iid,_,_,_,_,_,_) in rows {
                    db.execute("UPDATE items SET status=? WHERE id=?",params![mark,iid]).map_err(sql_error)?;
                    applied+=1;
                }
            }
        }
        _ => return Err(invalid("当前仅支持 dream 和 digest")),
    }
    Ok(json!({"ok":true,"id":id,"state":"done","applied":applied,"verified":if kind=="dream" {applied} else {0},"revived":revived,"deferred":deferred,"deferredCleared":deferred_cleared,"writtenIds":written}))
}

/// Apply exactly once and atomically, including the terminal state.
pub fn apply_task(db: &Connection, task_id: &str, reviewer: Option<&str>, allow_archive: bool, correction: Option<&Value>, token: Option<&str>) -> Value {
    let tx = match db.unchecked_transaction() {
        Ok(tx)=>tx, Err(e)=>return apply_error("store-error",e),
    };
    let row = tx.query_row(
        "SELECT kind,state,candidates,result,lease_owner,lease_token FROM maint_tasks WHERE id=?",
        params![task_id],
        |r| Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?,r.get::<_,Option<String>>(2)?,r.get::<_,Option<String>>(3)?,r.get::<_,Option<String>>(4)?,r.get::<_,Option<String>>(5)?)),
    );
    let (kind,state,cands,saved,owner,lease) = match row {
        Ok(row)=>row,
        Err(rusqlite::Error::QueryReturnedNoRows)=>return apply_error("not-found","任务不存在"),
        Err(e)=>return apply_error("store-error",e),
    };
    if state!="pending_apply" {return apply_error("bad-state",format!("任务当前状态为 {state}，不能应用"));}
    if correction.is_some() && (token.is_none() || lease.as_deref()!=token) {
        return apply_error("stale-claim","覆盖结果需要本任务的提交凭据");
    }
    let cands=cands.as_deref().and_then(|s|serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null);
    let saved=saved.as_deref().and_then(|s|serde_json::from_str::<Value>(s).ok()).unwrap_or(Value::Null);
    let result=correction.unwrap_or(&saved);
    let now=Utc::now().timestamp_millis();
    let response=match apply_to_db(&tx,task_id,&kind,&cands,result,owner.as_deref().unwrap_or(""),reviewer,allow_archive,now) {
        Ok(x)=>x, Err((code,msg))=>return apply_error(code,msg),
    };
    if let Err(e)=tx.execute("UPDATE maint_tasks SET state='done',result=?,finished_at=?,updated_at=? WHERE id=?",params![result.to_string(),now,now,task_id]) {
        return apply_error("store-error",e);
    }
    match tx.commit() {Ok(())=>response, Err(e)=>apply_error("store-error",e)}
}



pub fn complete_task(db: &Connection, task_id: &str, notify_agents: &[String], kind: &str) -> Value {
    if let Some(task) = get_task(db, task_id) {
        if matches!(task["kind"].as_str(), Some("dream" | "digest")) {
            if task["state"] != "done" {
                return apply_error("bad-state", "此任务必须先实际应用结果");
            }
            if !notify_agents.is_empty() {
                return apply_error("unsupported-notify", "维护任务应用完成不自动发送通知");
            }
            return json!({"ok":true,"id":task_id,"state":"done","alreadyApplied":true});
        }
    }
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
/// fail abandoned `pending_apply` (>6h) without claiming it was applied, and reopen `maint_notify`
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
    let apply_expired = db
        .execute(
            "UPDATE maint_tasks SET state='failed', error='apply timed out', finished_at=?, updated_at=?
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
        "autoDone": 0,
        "applyExpired": apply_expired,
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
    if let Some(want) = cur_token.as_deref().filter(|s| !s.is_empty()) {
        if notify_token != Some(want) {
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

/// 清掉已失效的做梦待办：条目不存在、已不是 active（归档/作废）、或版本变了（有人改过）。
/// 返回清掉的条数。对应旧版 Node 的 `sweepPending`。
/// `apply` 的每一次做梦落库会调它；调度 tick 也每轮调一次，所以改完正文不会等下一次做梦才消。
pub fn sweep_dream_pending(db: &Connection) -> rusqlite::Result<usize> {
    db.execute(
        "DELETE FROM dream_pending WHERE NOT EXISTS (
             SELECT 1 FROM items i
             WHERE i.id = dream_pending.item_id
               AND i.status = 'active'
               AND COALESCE(i.version,1) = dream_pending.version_at
         )",
        [],
    )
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

/// 上一次「**真的建出**做梦任务」的时间（毫秒），从没建过就返回 0。
///
/// ⚠️⚠️ 2026-12-13 新增（审查报告 H1：`last_nightly_ms` 只存在内存里）。
///
///    **为什么正本是 `maint_tasks` 而不是一张 `meta` 表**（这个选择要看得懂）：
///
///    ① 这个库的 `db.rs::SCHEMA` 里**根本不存在 `meta` 表**（全仓 grep 零命中）。
///      想走 `meta` 就得新建表 + 补迁移逻辑，而这份 schema 是逐字对齐旧 Node 库的
///       正本，多一张表等于把两边结构搞分叉。判据：能不加表就不加。
///
///    ② 「上次做梦时间」的真实定义就是「上一次真的建出做梦任务是什么时候」。
///       `maint_tasks.created_at` 正是那个事件发生时的真实时间戳 ⇒ **它就是事实源本身**。
///       用 `meta` 存一份副本，等于给同一件事维护两个正本：建单成功但写 meta 失败、
///       或者 meta 被手工改，两边就开始各算各的，而没有任何东西会报错。
///
///    ③ 配合 `scheduler.rs` 把推进条件收紧到「真的建出单」（`dream_task.is_some()`）之后，
///       「建单」与「时间戳前进」变成同一个原子事件 ⇒ 从任务表恢复天然不会漂移。
///
///    **已知取舍（写出来免后人踩）**：如果有人给 `maint_tasks` 加保留期清理、
///    把旧的 dream 任务删了，这里会退化成「没做过梦」⇒ 7 天保底闸门失效。
///    目前全仓没有任何 `DELETE FROM maint_tasks`，所以这条只是预案。真要加清理，
///    必须顺手把最后一条 dream 任务的时间另存下来（那时才轮到 `meta` 表）。
///
///    取 `MAX(created_at)` 包含失败/取消状态的 dream 任务 —— 这是故意的：
///    「试过了、没成」也算这个 7 天周期走过一轮，否则失败任务会让闸门每小时都重开。
pub fn last_dream_at_ms(db: &Connection) -> i64 {
    db.query_row(
        "SELECT COALESCE(MAX(created_at), 0) FROM maint_tasks WHERE kind = 'dream'",
        [],
        |r| r.get::<_, i64>(0),
    )
    .unwrap_or(0)
}

/// Nightly gate: counts ONLY genuine new knowledge (`version = 1 AND COALESCE(origin,'') != 'pool'`),
/// enforces `minNewItems = 20` and `maxGapDays = 7`.
/// 做梦闸门：料攒够 `NIGHTLY_MIN_NEW_ITEMS` 条，或距上次超过 `NIGHTLY_MAX_GAP_DAYS` 天。
///
/// ⚠️ 2026-12-12：新增 `now_ms` 参数（原来内部直接调 `Utc::now()`）。
///
///    原因有两个：
///    ① **可测**：闸门判断原本锁死在真实时钟上，测试没法构造「距上次 100 天」
///       这类场景 —— 传进去的时间被忽略，结果永远按今天算。
///    ② **口径一致**：调度器（`scheduler.rs`）和 HTTP `/nightly` 必须用同一个
///       时间基准判断同一件事，否则会出现「界面说该跑了、调度器说没到」。
///
///    调用方传真实时钟即可；测试传构造值。
pub fn check_nightly_gate(db: &Connection, last_nightly_ms: i64, now_ms: i64) -> Value {
    let now = now_ms;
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
    } else if new_items > 0 {
        let oldest: Option<i64> = db
            .query_row(
                "SELECT MIN(indexed_at) FROM items
                 WHERE status='active' AND COALESCE(domain,'memory')='memory'
                   AND version = 1 AND COALESCE(origin,'') != 'pool'
                   AND indexed_at > 0",
                [],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        oldest.map(|ts| ((now - ts) / 86_400_000).max(0)).unwrap_or(0)
    } else {
        0
    };
    let run = new_items >= NIGHTLY_MIN_NEW_ITEMS
        || (last_nightly_ms > 0 && gap_days >= NIGHTLY_MAX_GAP_DAYS)
        || (last_nightly_ms == 0 && new_items > 0 && gap_days >= NIGHTLY_MAX_GAP_DAYS);
    json!({
        "run": run,
        "newItems": new_items,
        "minNewItems": NIGHTLY_MIN_NEW_ITEMS,
        "gapDays": gap_days,
        "maxGapDays": NIGHTLY_MAX_GAP_DAYS,
    })
}


#[test]
fn maintenance_applies_once_and_rejects_stale_batches() {
    let db=rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(crate::db::SCHEMA).unwrap();
    db.execute_batch("INSERT INTO categories(seq,name,created_at) VALUES(1,'Demo',0);
        INSERT INTO items(id,rel,title,category,indexed_at,origin) VALUES
        (1,'test://one','first','Demo',0,'pool'),
        (2,'test://two','second','Demo',0,'pool'),
        (3,'test://three','other','Demo',0,'pool');").unwrap();

    let t=create_task(&db,"digest",&json!([1,2]),None);
    let id=t["id"].as_str().unwrap();
    let lease=claim_task(&db,id,"demo",None);
    let token=lease["token"].as_str().unwrap();
    let result=json!({"groups":[
        {"keep":"event","items":[{"id":1,"version":1}],"title":"Summary","body":"Synthesized note","category":"Demo"},
        {"keep":"garbage","items":[{"id":2,"version":1}]}
    ]});
    assert_eq!(submit_task(&db,id,token,&result)["ok"],true);
    assert_eq!(complete_task(&db,id,&[],"maintenance")["ok"],false);
    db.execute("UPDATE items SET version=2 WHERE id=2",[]).unwrap();
    assert_eq!(apply_task(&db,id,Some("demo"),false,None,None)["code"],"stale");
    assert_eq!(db.query_row("SELECT COUNT(*) FROM items WHERE origin='digest'",[],|r|r.get::<_,i64>(0)).unwrap(),0);
    assert_eq!(db.query_row("SELECT status FROM items WHERE id=1",[],|r|r.get::<_,String>(0)).unwrap(),"active");
    let mut corrected=result.clone();
    corrected["groups"][1]["items"][0]["version"]=json!(2);
    assert_eq!(apply_task(&db,id,None,false,Some(&corrected),None)["code"],"stale-claim");
    let mut foreign=corrected.clone();
    foreign["groups"][1]["items"][0]=json!({"id":3,"version":1});
    assert_eq!(apply_task(&db,id,None,false,Some(&foreign),Some(token))["code"],"invalid-result");
    let applied=apply_task(&db,id,Some("demo"),false,Some(&corrected),Some(token));
    assert_eq!(applied["ok"],true);
    assert_eq!(applied["applied"],2);
    let dest=applied["writtenIds"][0].as_i64().unwrap();
    assert_eq!(db.query_row("SELECT body FROM items WHERE id=?",params![dest],|r|r.get::<_,String>(0)).unwrap(),"Synthesized note");
    assert_eq!(db.query_row("SELECT status FROM items WHERE id=1",[],|r|r.get::<_,String>(0)).unwrap(),"superseded");
    assert_eq!(db.query_row("SELECT status FROM items WHERE id=2",[],|r|r.get::<_,String>(0)).unwrap(),"archived");
    assert_eq!(complete_task(&db,id,&[],"maintenance")["alreadyApplied"],true);
    assert_eq!(apply_task(&db,id,None,false,None,None)["code"],"bad-state");

    let t=create_task(&db,"dream",&json!([dest]),None);
    let id=t["id"].as_str().unwrap();
    let lease=claim_task(&db,id,"demo",None);
    let token=lease["token"].as_str().unwrap();
    let initial=json!({"items":[{"id":dest,"verdict":"revive","version":1}]});
    assert_eq!(submit_task(&db,id,token,&initial)["ok"],true);
    db.execute("UPDATE items SET version=2 WHERE id=?",params![dest]).unwrap();
    assert_eq!(apply_task(&db,id,None,false,None,None)["code"],"stale");
    assert_eq!(db.query_row("SELECT COUNT(*) FROM revive_window",[],|r| r.get::<_,i64>(0)).unwrap(),0);
    let corrected=json!({"items":[{"id":dest,"verdict":"revive","version":2}]});
    assert_eq!(apply_task(&db,id,None,false,Some(&corrected),Some(token))["revived"],1);
    assert_eq!(complete_task(&db,id,&[],"maintenance")["ok"],true);
}

#[test]
fn abandoned_submission_is_failed_not_applied() {
    let db=rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(crate::db::SCHEMA).unwrap();
    db.execute("INSERT INTO maint_tasks(id,kind,state,attempts,created_at,updated_at) VALUES('test','digest','pending_apply',1,0,0)",[]).unwrap();
    assert_eq!(expire_leases(&db)["applyExpired"],1);
    assert_eq!(get_task(&db,"test").unwrap()["state"],"failed");
}

#[test]
fn dream_apply_clears_stale_pending_and_keeps_fresh_ones() {
    let db=rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(crate::db::SCHEMA).unwrap();
    db.execute_batch("INSERT INTO categories(seq,name,created_at) VALUES(1,'Demo',0);
        INSERT INTO items(id,rel,title,category,indexed_at,origin,version,status,domain) VALUES
        (1,'t://fixed','fixed','Demo',0,'manual',1,'active','memory'),
        (2,'t://dirty','dirty','Demo',0,'manual',1,'active','memory'),
        (3,'t://left','left','Demo',0,'manual',1,'active','memory');").unwrap();
    // 两条旧待办：1 已被改过（v1 -> v2），2 没动过；3 是本次新判的 rewrite
    db.execute_batch("INSERT INTO dream_pending(item_id,verdict,task_id,version_at,reason,reviewer,created_at,refreshed_at) VALUES
        (1,'rewrite','t-old',1,'旧','t',1,1),(2,'rewrite','t-old',1,'旧','t',1,1);").unwrap();
    db.execute("UPDATE items SET version=2 WHERE id=1",[]).unwrap();

    let t=create_task(&db,"dream",&json!([3]),None);
    let id=t["id"].as_str().unwrap();
    let lease=claim_task(&db,id,"tester",None);
    let token=lease["token"].as_str().unwrap();
    let result=json!({"items":[{"id":3,"version":1,"verdict":"rewrite","reason":"口径要改"}]});
    assert_eq!(submit_task(&db,id,token,&result)["ok"],true);
    let applied=apply_task(&db,id,Some("tester"),false,None,None);
    assert_eq!(applied["ok"],true);
    assert_eq!(applied["deferred"],1);
    // 1 版本变了该清掉；2 版本没变该留着；3 刚判的 rewrite 该挂上
    assert_eq!(applied["deferredCleared"],1);
    let left: Vec<i64> = db.prepare("SELECT item_id FROM dream_pending ORDER BY item_id").unwrap()
        .query_map([],|r| r.get(0)).unwrap().map(|r| r.unwrap()).collect();
    assert_eq!(left, vec![2,3]);
}
