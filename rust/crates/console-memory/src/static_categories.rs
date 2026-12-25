//! Privileged, metadata-only maintenance of static shared-memory categories.
//!
//! Register names separately from items: existing legacy unregistered names can
//! be registered in place without rewriting their items. Reclassification then
//! accepts only registered names and never changes text, embedding, or scope.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeSet;

const MAX_BATCH: usize = 100;

#[derive(Debug)]
pub struct CategoryError {
    pub status: u16,
    pub message: Value,
}

fn error(status: u16, code: &str, message: &str) -> CategoryError {
    CategoryError {
        status,
        message: json!({"ok":false,"code":code,"error":message}),
    }
}

fn storage_error(_: rusqlite::Error) -> CategoryError {
    // Backend details may expose unrelated information. Keep the external error
    // generic; the transaction is rolled back, not partially applied.
    error(500, "storage-error", "类目维护事务失败，未提交")
}

fn parse<T: serde::de::DeserializeOwned>(body: Value) -> Result<T, CategoryError> {
    serde_json::from_value(body).map_err(|_| error(400, "invalid-request", "类目维护参数格式无效"))
}

fn dry_default() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct RegisterRequest {
    name: String,
    description: String,
    #[serde(default = "dry_default")]
    dry_run: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReclassifyRequest {
    items: Vec<ReclassifyItem>,
    #[serde(default = "dry_default")]
    dry_run: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ReclassifyItem {
    id: i64,
    expected_version: i64,
    category: String,
}

fn reserved_root(name: &str) -> bool {
    matches!(
        name.split(['\\', '/']).next(),
        Some(
            "交接"
                | "竞争档"
                | "永久"
                | "永久层"
                | "永久档"
                | "固定层"
                | "固定档"
                | "系统"
                | "系统层"
                | "系统档"
        )
    )
}

/// Require a canonical, case-preserving path of category names, not a
/// filesystem path. The existing exporter uses backslashes as hierarchy
/// separators and categories are exact-match filters. Do not normalize
/// callers' input silently or migrate existing irregular legacy names.
fn valid_name(name: &str) -> bool {
    if name.is_empty() || name.chars().count() > 100 || name.trim() != name {
        return false;
    }
    let parts: Vec<&str> = name.split('\\').collect();
    if parts.len() > 4 || reserved_root(name) {
        return false;
    }
    crate::domain::domain_of_category(name) == "memory"
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.trim() == *p
                && *p != "."
                && *p != ".."
                && !p.ends_with('.')
                && !p.chars().any(|c| {
                    c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '|' | '?' | '*')
                        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' | '\u{feff}')
                })
        })
}

fn check_name(name: &str) -> Result<(), CategoryError> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(error(
            400,
            "invalid-category",
            "类目名必须是规范的记忆类目（反斜线分层，最多四层；不得为交接、竞争档、永久或系统保留类目）",
        ))
    }
}

fn emit_event(db: &Connection, now: i64, kind: &str, payload: Value) -> Result<(), CategoryError> {
    db.execute(
        "INSERT INTO events(ts,type,payload) VALUES (?1,?2,?3)",
        params![now, kind, payload.to_string()],
    )
    .map_err(storage_error)?;
    Ok(())
}

/// POST /maint/category-register. The dedicated maintenance identity is
/// authenticated before this function is entered. A repeated registration
/// is a no-op (the original description and seq remain untouched).
pub fn register(
    db: &mut Connection,
    body: Value,
    actor: &str,
    now: i64,
) -> Result<Value, CategoryError> {
    if actor.trim().is_empty() || !console_shared::identity::is_valid_agent_id(actor.trim()) {
        return Err(error(403, "maintenance-auth-required", "维护接口未获授权"));
    }
    let req: RegisterRequest = parse(body)?;
    check_name(&req.name)?;
    if req.description.trim().is_empty()
        || req.description.chars().count() > 300
        || req.description.chars().any(char::is_control)
    {
        return Err(error(
            400,
            "invalid-description",
            "请提供 1–300 字的类目说明",
        ));
    }
    let tx = db
        .transaction_with_behavior(if req.dry_run {
            TransactionBehavior::Deferred
        } else {
            TransactionBehavior::Immediate
        })
        .map_err(storage_error)?;
    let existing: Option<i64> = tx
        .query_row(
            "SELECT seq FROM categories WHERE name=?1",
            [&req.name],
            |r| r.get(0),
        )
        .optional()
        .map_err(storage_error)?;
    let seq = match existing {
        Some(seq) => seq,
        None => tx
            .query_row("SELECT COALESCE(MAX(seq),0)+1 FROM categories", [], |r| {
                r.get(0)
            })
            .map_err(storage_error)?,
    };
    if existing.is_none() && !req.dry_run {
        tx.execute(
            "INSERT INTO categories(seq,name,description,created_at) VALUES (?1,?2,?3,?4)",
            params![seq, req.name, req.description.trim(), now],
        )
        .map_err(storage_error)?;
        emit_event(
            &tx,
            now,
            "category",
            json!({"name":req.name,"seq":seq,"who":actor,"why":"maintenance-register"}),
        )?;
    }
    tx.commit().map_err(storage_error)?;
    Ok(json!({
        "ok":true,"dryRun":req.dry_run,"name":req.name,"seq":seq,
        "alreadyRegistered":existing.is_some(),"wouldCreate":existing.is_none(),
        "created":existing.is_none() && !req.dry_run
    }))
}

/// POST /maint/static-reclassify. Version CAS protects the complete batch;
/// preview uses a consistent read snapshot. Reclassification does not
/// re-embed: the embedding index text excludes category (backfill.rs).
pub fn reclassify(
    db: &mut Connection,
    body: Value,
    actor: &str,
    now: i64,
) -> Result<Value, CategoryError> {
    if actor.trim().is_empty() || !console_shared::identity::is_valid_agent_id(actor.trim()) {
        return Err(error(403, "maintenance-auth-required", "维护接口未获授权"));
    }
    let req: ReclassifyRequest = parse(body)?;
    if req.items.is_empty() || req.items.len() > MAX_BATCH {
        return Err(error(400, "invalid-batch", "每批必须包含 1–100 条"));
    }
    let mut ids = BTreeSet::new();
    for item in &req.items {
        check_name(&item.category)?;
        if item.id <= 0 || item.expected_version <= 0 || !ids.insert(item.id) {
            return Err(error(
                400,
                "invalid-batch",
                "ID / expectedVersion 无效或重复",
            ));
        }
    }
    let tx = db
        .transaction_with_behavior(if req.dry_run {
            TransactionBehavior::Deferred
        } else {
            TransactionBehavior::Immediate
        })
        .map_err(storage_error)?;
    let running: bool = tx
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM maint_tasks WHERE state IN ('in_progress','pending_apply'))",
            [],
            |r| r.get(0),
        )
        .map_err(storage_error)?;
    if running {
        return Err(error(
            409,
            "dependency-conflict",
            "另一个维护任务正在执行，请结束后重试",
        ));
    }
    let mut changes = Vec::with_capacity(req.items.len());
    // No reads of body or summary: source rights are tested in SQL and an
    // inaccessible row cannot reveal its version/category or title.
    for item in &req.items {
        let row: Option<(String, i64)> = tx
            .query_row(
                "SELECT category,version FROM items
                 WHERE id=?1 AND status='active' AND domain='memory'
                   AND tier IN ('hot','cold') AND COALESCE(origin,'')!='pool'
                   AND COALESCE(pinned,0)=0 AND COALESCE(inject_kind,'none')='none'
                   AND track='agent' AND COALESCE(agent_key,'')=''
                   AND COALESCE(source_space,'')=''
                   AND (scope='user-global' OR
                       (scope='workspace' AND TRIM(COALESCE(workspace_key,''))!=''))",
                [item.id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()
            .map_err(storage_error)?;
        let Some((old, version)) = row else {
            return Err(error(
                403,
                "not-eligible",
                "条目不存在或不属于可维护的共享静态层",
            ));
        };
        // Do not migrate historical handover or reserved competition labels
        // through this endpoint, even if a legacy row carries memory domain.
        if crate::domain::domain_of_category(&old) != "memory" || reserved_root(&old) {
            return Err(error(403, "not-eligible", "条目不属于可维护的共享静态层"));
        }
        if version != item.expected_version {
            return Err(error(
                409,
                "version-conflict",
                "条目版本已改变，请重新读取并复核",
            ));
        }
        let registered: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM categories WHERE name=?1)",
                [&item.category],
                |r| r.get(0),
            )
            .map_err(storage_error)?;
        if !registered {
            return Err(error(400, "unknown-category", "目标类目未正式登记"));
        }
        if old != item.category {
            let pending: bool = tx
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM dream_pending WHERE item_id=?1 AND version_at=?2)",
                    params![item.id, version],
                    |r| r.get(0),
                )
                .map_err(storage_error)?;
            if pending {
                return Err(error(
                    409,
                    "active-dream-pending",
                    "条目有仍有效的做梦待办，请先处置",
                ));
            }
        }
        changes.push((item, old, version));
    }
    let mut results = Vec::with_capacity(changes.len());
    let mut changed = 0;
    let mut pending_cleared = 0;
    for (item, old, version) in changes {
        let differs = old != item.category;
        let next = if differs {
            version
                .checked_add(1)
                .ok_or_else(|| error(409, "version-conflict", "版本无法递增"))?
        } else {
            version
        };
        if differs {
            changed += 1;
            if !req.dry_run {
                let touched = tx
                    .execute(
                        "UPDATE items SET category=?1,version=?2 WHERE id=?3 AND version=?4",
                        params![item.category, next, item.id, version],
                    )
                    .map_err(storage_error)?;
                if touched != 1 {
                    return Err(error(
                        409,
                        "version-conflict",
                        "条目版本已改变，请重新读取并复核",
                    ));
                }
                // Body/summary are deliberately not read. Audit records precise
                // old/new categories and no content hashes are needed.
                let note = json!({"from":old,"to":item.category}).to_string();
                tx.execute(
                    "INSERT INTO audit(ts,actor,item_id,action,fields,version,note) VALUES (?1,?2,?3,'reclassify','[\"category\"]',?4,?5)",
                    params![now, actor, item.id, next, note],
                )
                .map_err(storage_error)?;
                pending_cleared += tx
                    .execute(
                        "DELETE FROM dream_pending WHERE item_id=?1 AND version_at!=?2",
                        params![item.id, next],
                    )
                    .map_err(storage_error)?;
                emit_event(
                    &tx,
                    now,
                    "edit",
                    json!({"id":item.id,"changed":["category"],"from":old,"to":item.category,"who":actor,"version":next}),
                )?;
            }
        }
        results.push(
            json!({"id":item.id,"from":old,"to":item.category,"expectedVersion":version,
            "resultVersion":next,"changed":differs}),
        );
    }
    tx.commit().map_err(storage_error)?;
    Ok(json!({"ok":true,"dryRun":req.dry_run,"wouldChange":changed,
        "changed":if req.dry_run {0} else {changed},"pendingCleared":pending_cleared,"items":results}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_names_are_canonical_and_not_reserved() {
        for s in [
            "项目",
            "外部工具\\Blender\\拓扑UV",
            "Windows 脚本",
            "记忆系统\\规程",
        ] {
            assert!(valid_name(s), "{s}");
        }
        for s in [
            "",
            " 项目",
            "项目\\",
            "项目\\\\重复",
            "项目/重复",
            "交接",
            "交接\\foo",
            "竞争档",
            "竞争档\\foo",
            "永久",
            "永久层\\foo",
            "固定层",
            "系统",
            "系统档\\foo",
            "../foo",
            "项目\\..",
            "D:\\foo",
            "项目\\ 其他",
            "项目\\其他.",
            "a\\b\\c\\d\\e",
            "项\n目",
        ] {
            assert!(!valid_name(s), "{s}");
        }
    }
}
