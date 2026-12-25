//! Transactional maintenance-only consolidation of existing static memories.
//! Unlike the legacy consolidate endpoint, it retains the destination identity,
//! visibility, tier, heat, and metadata, with explicit version checks on every row.
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashSet;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ref {
    id: i64,
    version: i64,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    target: Ref,
    sources: Vec<Ref>,
    title: String,
    body: String,
    summary: String,
    reason: String,
    #[serde(default = "default_dry")]
    dry_run: bool,
    #[serde(default)]
    allow_cross_category: bool,
}

fn default_dry() -> bool { true }

#[derive(Debug)]
pub struct MergeError {
    pub code: &'static str,
    pub message: String,
}
impl MergeError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self { code, message: message.into() }
    }
}
impl From<rusqlite::Error> for MergeError {
    fn from(_: rusqlite::Error) -> Self {
        Self::new("store-error", "静态合并数据库操作失败，未提交")
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Boundary {
    scope: String,
    workspace: Option<String>,
    agent: String,
    source_space: Option<String>,
    track: String,
    domain: String,
    // For legacy private rows without agent_key, author_id is the real owner.
    legacy_private_owner: String,
}

struct Row {
    id: i64,
    version: i64,
    title: String,
    body: String,
    summary: String,
    aliases: String,
    keywords: String,
    category: String,
    status: String,
    tier: String,
    inject_kind: String,
    origin: String,
    pinned: i64,
    section: String,
    file_path: String,
    event_kind: String,
    owner: String,
    boundary: Boundary,
}

fn load(db: &Connection, item: &Ref, actor: &str) -> Result<Row, MergeError> {
    let r = db.query_row(
        "SELECT id,version,title,COALESCE(body,''),COALESCE(summary,''),COALESCE(aliases,''),
                COALESCE(keywords,''),category,status,tier,inject_kind,COALESCE(origin,''),
                pinned,COALESCE(section,''),COALESCE(file_path,''),COALESCE(event_kind,''),
                scope,workspace_key,agent_key,source_space,track,domain,COALESCE(author_id,'')
           FROM items WHERE id=?",
        params![item.id],
        |r| {
            let scope: String = r.get(16)?;
            let agent: String = r.get(18)?;
            let owner: String = r.get(22)?;
            let legacy_private_owner = if scope == "agent-private" && agent.is_empty() {
                owner.clone()
            } else { String::new() };
            Ok(Row{
                id:r.get(0)?,version:r.get(1)?,title:r.get(2)?,body:r.get(3)?,
                summary:r.get(4)?,aliases:r.get(5)?,keywords:r.get(6)?,category:r.get(7)?,
                status:r.get(8)?,tier:r.get(9)?,inject_kind:r.get(10)?,origin:r.get(11)?,
                pinned:r.get(12)?,section:r.get(13)?,file_path:r.get(14)?,event_kind:r.get(15)?,
                owner,
                boundary:Boundary{scope,workspace:r.get(17)?,agent,source_space:r.get(19)?,
                    track:r.get(20)?,domain:r.get(21)?,legacy_private_owner}
            })
        }
    ).optional()?.ok_or_else(|| MergeError::new("stale", "条目不存在或不可维护"))?;
    if !matches!(r.boundary.scope.as_str(), "user-global" | "workspace")
        || !r.boundary.agent.is_empty() || r.boundary.track!="agent"
        || r.boundary.source_space.as_deref().map_or(false,|s|!s.is_empty())
        || (r.boundary.scope=="workspace" && r.boundary.workspace.as_deref().map_or(true,|w|w.trim().is_empty()))
        || !crate::tasks::maintenance_scope_visible(&r.boundary.scope, &r.boundary.agent, &r.owner, actor) {
        return Err(MergeError::new("forbidden", "条目不在维护者可见范围"));
    }
    if r.version != item.version || r.status != "active" {
        return Err(MergeError::new("stale", format!("条目 #{} 版本或状态已变，请重审", r.id)));
    }
    if r.version.checked_add(1).is_none() {
        return Err(MergeError::new("invalid-result","条目版本已达整数上限"));
    }
    if r.boundary.domain != "memory" || !matches!(r.tier.as_str(), "hot" | "cold")
        || r.inject_kind != "none" || r.origin == "pool" || !r.event_kind.is_empty()
        || !r.section.is_empty() {
        return Err(MergeError::new("invalid-result", "只能合并普通 active 静态记忆，不得处理竞争档、永久层或特殊分区"));
    }
    let registered:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM categories WHERE name=?)",
        params![r.category],|r|r.get(0))?;
    let root=r.category.split(['\\','/']).next().unwrap_or("").trim();
    if !registered || r.category.trim().is_empty() ||
        matches!(root,"交接"|"竞争档"|"永久"|"永久层"|"永久档"|"固定层"|"固定档"|"系统"|"系统层"|"系统档") ||
        crate::domain::domain_of_category(&r.category)!="memory" {
        return Err(MergeError::new("invalid-result","类目未登记或不属于静态记忆域"));
    }
    Ok(r)
}

fn has(db: &Connection, sql: &str, id: i64) -> Result<bool, MergeError> {
    Ok(db.query_row(sql, params![id], |r| r.get::<_,bool>(0))?)
}

fn check_pending(db: &Connection, row: &Row, now: i64) -> Result<(), MergeError> {
    let pending:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM dream_pending WHERE item_id=?1 AND version_at=?2)",
        params![row.id,row.version],|r|r.get(0))?;
    let revived:bool=db.query_row(
        "SELECT EXISTS(SELECT 1 FROM revive_window WHERE item_id=?1 AND until>?2)",
        params![row.id,now],|r|r.get(0))?;
    if pending || revived {
        return Err(MergeError::new("dependency-conflict",format!("条目 #{} 尚有有效做梦待办或复活窗口",row.id)));
    }
    Ok(())
}

fn table_exists(db: &Connection, name: &str) -> Result<bool, MergeError> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1)",
        [name],
        |r| r.get(0),
    )?)
}

fn check_target_refs(db:&Connection,row:&Row)->Result<(),MergeError> {
    // Retaining a row ID is not enough if its rewritten body may now assert
    // facts the old citations do not support. Defer ambiguous dependencies.
    let checks: &[(&str, &str)] = &[
        ("attachments", "SELECT EXISTS(SELECT 1 FROM attachments WHERE item_id=?1)"),
        ("transcript_refs", "SELECT EXISTS(SELECT 1 FROM transcript_refs WHERE item_id=?1)"),
        ("event_links", "SELECT EXISTS(SELECT 1 FROM event_links WHERE target_kind='item' AND target_id=CAST(?1 AS TEXT))"),
        ("links", "SELECT EXISTS(SELECT 1 FROM links WHERE dst=?1 OR (src=?1 AND kind<>'merged_into'))"),
    ];
    for (tbl, sql) in checks {
        if table_exists(db, tbl)? && has(db, sql, row.id)? {
            return Err(MergeError::new("dependency-conflict",format!("目标 #{} 已有附件或证据关系，请人工复核",row.id)));
        }
    }
    if row.pinned!=0 || !row.file_path.is_empty() {
        return Err(MergeError::new("dependency-conflict",format!("目标 #{} 已置顶或有独立文件，请人工复核",row.id)));
    }
    if table_exists(db, "tool_lessons")? && has(db,"SELECT EXISTS(SELECT 1 FROM tool_lessons WHERE item_id=?1)",row.id)? {
        return Err(MergeError::new("dependency-conflict",format!("目标 #{} 被工具经验引用",row.id)));
    }
    Ok(())
}

fn check_retire(db: &Connection, row: &Row, target: &Row) -> Result<(), MergeError> {
    // Keep the original rows, but do not make active lookup paths for a unique
    // external reference disappear. Do not guess how to transfer these links.
    let deps: &[(&str, &str)] = &[
        ("attachments", "SELECT EXISTS(SELECT 1 FROM attachments WHERE item_id=?1)"),
        ("links", "SELECT EXISTS(SELECT 1 FROM links WHERE src=?1 OR dst=?1)"),
        ("transcript_refs", "SELECT EXISTS(SELECT 1 FROM transcript_refs WHERE item_id=?1)"),
        ("event_links", "SELECT EXISTS(SELECT 1 FROM event_links WHERE target_kind='item' AND target_id=CAST(?1 AS TEXT))"),
        // Explicit references from other active text are ambiguous; even a
        // prefix collision is conservatively deferred instead of auto-retired.
        ("items", "SELECT EXISTS(SELECT 1 FROM items WHERE id<>?1 AND status='active' AND
             (instr(COALESCE(body,''),'#'||CAST(?1 AS TEXT))>0 OR
              instr(COALESCE(title,''),'#'||CAST(?1 AS TEXT))>0))"),
    ];
    for (tbl, sql) in deps {
        if table_exists(db, tbl)? && has(db, sql, row.id)? {
            return Err(MergeError::new("dependency-conflict",format!("来源 #{} 有附件或引用，保留待人工复核",row.id)));
        }
    }
    // Tool lesson table is initialized lazily in some installations.
    if table_exists(db, "tool_lessons")? && has(db,"SELECT EXISTS(SELECT 1 FROM tool_lessons WHERE item_id=?1)",row.id)? {
        return Err(MergeError::new("dependency-conflict",format!("来源 #{} 被工具经验引用",row.id)));
    }
    if row.pinned != 0 || (!row.file_path.is_empty() && row.file_path != target.file_path) {
        return Err(MergeError::new("dependency-conflict",format!("来源 #{} 有独立置顶或文件，不能自动合并",row.id)));
    }
    Ok(())
}

fn add_json_strings(dst: &mut Vec<String>, raw: &str) -> Result<(), MergeError> {
    if raw.trim().is_empty() { return Ok(()); }
    let list:Vec<String>=serde_json::from_str(raw).map_err(|_|
        MergeError::new("dependency-conflict","条目别名或关键词结构不明确，请人工复核"))?;
    for s in list { if !dst.contains(&s) { dst.push(s); } }
    Ok(())
}

// Audit is part of the transaction: unlike the legacy best-effort helper, a
// failed audit or provenance link rolls back *all* writes for this merge.
fn write_audit(db: &Connection, now: i64, actor: &str, row: &Row, target: i64,
               after_body: &str, after_summary: &str, fields: &[&str], note: &str)
    -> Result<(),MergeError> {
    let hash=|s:&str| -> String { crate::sha256::sha256_hex(s).chars().take(16).collect() };
    let cut=|s:&str,n:usize| -> String { s.chars().take(n).collect() };
    let action=if row.id==target {"static-merge"} else {"static-merge-source"};
    db.execute(
        "INSERT INTO audit(ts,actor,item_id,action,fields,before_hash,after_hash,before_len,after_len,
                           summary_before,summary_after,version,note)
         VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        params![now,actor,row.id,action,json!(fields).to_string(),hash(&row.body),hash(after_body),
            row.body.chars().count() as i64,after_body.chars().count() as i64,
            cut(&row.summary,200),cut(after_summary,200),row.version+1,cut(note,300)])?;
    Ok(())
}

/// Run dry preview or commit with one SQLite IMMEDIATE transaction. Caller uses
/// the dedicated maintenance auth and refreshes only the retained target vector.
pub fn execute(db: &mut Connection, actor: &str, request: &Value, now:i64) -> Result<Value, MergeError> {
    if actor.trim().is_empty() || !console_shared::identity::is_valid_agent_id(actor.trim()) {
        return Err(MergeError::new("forbidden","静态整理仅由指定维护者执行"));
    }
    let req:Request=serde_json::from_value(request.clone()).map_err(|_|
        MergeError::new("invalid-result","需要 target{id,version}、sources[{id,version}]、title、body、summary、reason"))?;
    if req.sources.is_empty() || req.sources.len()>20 || req.target.id<=0 || req.target.version<=0 ||
        req.title.trim().is_empty() || req.title.chars().count()>120 ||
        req.body.trim().is_empty() || req.body.chars().count()>100_000 ||
        req.summary.trim().is_empty() || req.summary.chars().count()>2_000 ||
        req.reason.trim().is_empty() || req.reason.chars().count()>1_000 {
        return Err(MergeError::new("invalid-result","来源需 1–20 条非重复条目，并提供有效版本、标题、完整合并正文、摘要和理由"));
    }
    let mut seen=HashSet::from([req.target.id]);
    if req.sources.iter().any(|s| s.id<=0 || s.version<=0 || !seen.insert(s.id)) {
        return Err(MergeError::new("invalid-result","来源不能重复、不能包含目标，且必须指定正整数版本"));
    }
    let tx=db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let running:bool=tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM maint_tasks WHERE state IN ('in_progress','pending_apply'))",[],|r|r.get(0))?;
    if running {return Err(MergeError::new("dependency-conflict","另一个维护任务正在执行，请结束后重试"));}
    let target=load(&tx,&req.target,actor)?;
    check_pending(&tx,&target,now)?;
    check_target_refs(&tx,&target)?;
    let mut aliases=Vec::new();
    let mut keywords=Vec::new();
    add_json_strings(&mut aliases,&target.aliases)?;
    add_json_strings(&mut keywords,&target.keywords)?;
    if req.title!=target.title && !aliases.contains(&target.title) { aliases.push(target.title.clone()); }
    let mut sources=Vec::with_capacity(req.sources.len());
    for s in &req.sources {
        let row=load(&tx,s,actor)?;
        if row.boundary!=target.boundary || (row.tier=="hot" && target.tier=="cold") ||
            (row.category!=target.category && !req.allow_cross_category) {
            return Err(MergeError::new("scope-conflict","来源与目标的作用域、工作区、来源空间、轨道、域、层级或类目不一致"));
        }
        check_pending(&tx,&row,now)?;
        check_retire(&tx,&row,&target)?;
        add_json_strings(&mut aliases,&row.aliases)?;
        add_json_strings(&mut keywords,&row.keywords)?;
        if row.title!=req.title && !aliases.contains(&row.title) { aliases.push(row.title.clone()); }
        sources.push(row);
    }
    let truncate_meta = |v: Vec<String>| -> Vec<String> {
        let mut out = Vec::with_capacity(v.len().min(64));
        for s in v {
            let trimmed: String = s.trim().chars().take(200).collect();
            if !trimmed.is_empty() && !out.contains(&trimmed) {
                out.push(trimmed);
                if out.len() >= 64 {
                    break;
                }
            }
        }
        out
    };
    let aliases = truncate_meta(aliases);
    let keywords = truncate_meta(keywords);
    let aliases_json=json!(aliases).to_string();
    let keywords_json=json!(keywords).to_string();
    let new_text=crate::backfill::build_item_index_text(&req.title,&req.body,&req.summary,&aliases_json);
    let new_hash=crate::sha256::hash_index_text(&new_text);
    let current_hash:Option<String>=tx.query_row("SELECT text_hash FROM vectors WHERE item_id=?",
        params![target.id],|r|r.get::<_,Option<String>>(0)).optional()?.flatten();
    let refresh=current_hash.as_deref()!=Some(new_hash.as_str());
    let vector_refresh=if refresh {"target-only"} else {"unchanged"};
    let changed_sources:Vec<_>=sources.iter().map(|r|json!({"id":r.id,"version":r.version+1})).collect();
    if req.dry_run {
        return Ok(json!({"ok":true,"dryRun":true,"target":{"id":target.id,"version":target.version},"sources":changed_sources,
            "wouldReduceActive":sources.len(),"vectorRefresh":vector_refresh}));
    }
    let note_ids=sources.iter().map(|r|format!("#{}v{}",r.id,r.version)).collect::<Vec<_>>().join(",");
    let related_sources_json = json!(
        sources.iter().map(|r| json!({ "id": r.id, "version": r.version, "title": r.title })).collect::<Vec<_>>()
    ).to_string();
    crate::item_history::record_snapshot(
        &tx,
        &crate::item_history::HistorySnapshot {
            item_id: target.id,
            version: target.version,
            action: "static-merge",
            actor,
            reason: &format!("合并来源 {note_ids} 前留存；{}", req.reason),
            title: &target.title,
            summary: &target.summary,
            body: &target.body,
            category: &target.category,
            status: &target.status,
            aliases: &target.aliases,
            keywords: &target.keywords,
            tier: &target.tier,
            related_ids_json: &related_sources_json,
            archived_at: now,
        },
    )?;
    let head:String=req.body.chars().take(60).collect();
    let n=tx.execute(
        "UPDATE items SET title=?,body=?,summary=?,summary_head=?,aliases=?,keywords=?,version=version+1
         WHERE id=? AND version=? AND status='active'",
        params![req.title,req.body,req.summary,head,aliases_json,keywords_json,target.id,target.version])?;
    if n!=1 {return Err(MergeError::new("stale","目标已变化，未提交"));}
    // If the retained row's index is stale, remove only that vector before
    // commit. An asynchronous encoder failure must never leave a false match.
    if refresh { tx.execute("DELETE FROM vectors WHERE item_id=?",params![target.id])?; }
    write_audit(&tx,now,actor,&target,target.id,&req.body,&req.summary,
        &["title","body","summary","summary_head","aliases","keywords","version"],
        &format!("原版本 v{}（{}）；来源 {note_ids}；{}",target.version,target.title,req.reason))?;
    let related_target_json = json!([{ "id": target.id, "version": target.version, "title": target.title }]).to_string();
    for s in &sources {
        crate::item_history::record_snapshot(
            &tx,
            &crate::item_history::HistorySnapshot {
                item_id: s.id,
                version: s.version,
                action: "static-merge-source",
                actor,
                reason: &format!("并入 #{}v{} 前留存；{}", target.id, target.version + 1, req.reason),
                title: &s.title,
                summary: &s.summary,
                body: &s.body,
                category: &s.category,
                status: &s.status,
                aliases: &s.aliases,
                keywords: &s.keywords,
                tier: &s.tier,
                related_ids_json: &related_target_json,
                archived_at: now,
            },
        )?;
        let n=tx.execute("UPDATE items SET status='superseded',version=version+1 WHERE id=? AND version=? AND status='active'",
            params![s.id,s.version])?;
        if n!=1 {return Err(MergeError::new("stale","来源已变化，未提交"));}
        // Existing recall time-line uses src=newer item, dst=retired item.
        tx.execute("INSERT INTO links(src,dst,kind,created_at) VALUES (?,?,'merged_into',?)",
                   params![target.id,s.id,now])?;
        write_audit(&tx,now,actor,s,target.id,&s.body,&s.summary,&["status","version"],
                    &format!("已并入 #{}v{}；{}",target.id,target.version+1,req.reason))?;
    }
    // Only stale pending records for this merge are affected, never unrelated
    // maintenance work. Live pending rows were explicitly rejected above.
    tx.execute("DELETE FROM dream_pending WHERE item_id=?",params![target.id])?;
    for s in &sources { tx.execute("DELETE FROM dream_pending WHERE item_id=?",params![s.id])?; }
    tx.execute("INSERT INTO events(ts,type,payload) VALUES (?,'static-merge',?)",
        params![now,json!({"target":target.id,"sources":sources.iter().map(|r|r.id).collect::<Vec<_>>(),"actor":actor}).to_string()])?;
    tx.commit()?;
    Ok(json!({"ok":true,"dryRun":false,"target":{"id":target.id,"version":target.version+1},
        "sources":changed_sources,"reducedActive":sources.len(),"vectorRefresh":vector_refresh}))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup()->Connection {
        let db=Connection::open_in_memory().unwrap();
        db.execute_batch(crate::db::SCHEMA).unwrap();
        crate::transcript::ensure_transcript_refs_table(&db).unwrap();
        db.execute_batch("
           INSERT INTO categories(seq,name) VALUES (1,'Demo');
           INSERT INTO items(id,rel,title,category,body,summary,aliases,keywords,indexed_at,scope,workspace_key,
                             source_space,track,tier,inject_kind,pinned)
           VALUES(101,'t','old target','Demo','target original','target summary','[\"a\"]','[\"keyA\"]',1,
                  'workspace','d:/same','','agent','hot','none',0),
                 (102,'s','old source','Demo','source original','source summary','[\"b\"]','[\"keyB\"]',1,
                  'workspace','d:/same','','agent','hot','none',0);
           INSERT INTO heat(item_id,stability,heat_pct) VALUES (101,3,77),(102,4,45);
           INSERT INTO vectors(item_id,dim,vec,text_hash) VALUES (101,1,X'00000000','a'),(102,1,X'00000000','b');
        ").unwrap();
        db
    }
    fn request()->Value {
        json!({"target":{"id":101,"version":1},"sources":[{"id":102,"version":1}],
            "title":"retained","body":"target original; source original","summary":"complete","reason":"verified duplicate",
            "dryRun":false})
    }
    fn states(db:&Connection)->Vec<(i64,String,i64,String)> {
        let mut st=db.prepare("SELECT id,status,version,body FROM items ORDER BY id").unwrap();
        st.query_map([],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap().map(Result::unwrap).collect()
    }
    #[test]
    fn static_merge_preview_and_commit_preserve_identity_and_metadata() {
        let mut db=setup();
        let before=states(&db);
        let mut preview=request();
        preview.as_object_mut().unwrap().remove("dryRun");
        assert_eq!(execute(&mut db,"dot",&preview,100).unwrap()["dryRun"],true);
        assert_eq!(states(&db),before);
        assert_eq!(execute(&mut db,"dot",&request(),100).unwrap()["reducedActive"],1);
        assert_eq!(states(&db),vec![
            (101,"active".into(),2,"target original; source original".into()),
            (102,"superseded".into(),2,"source original".into())]);
        let target:(String,String,String,String,String,i64,i64,i64,String,String)=db.query_row(
            "SELECT scope,workspace_key,source_space,track,tier,pinned,importance,indexed_at,aliases,keywords FROM items WHERE id=101",[],
            |r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?))).unwrap();
        assert_eq!((&target.0,&target.1,&target.2,&target.3,&target.4),
            (&"workspace".to_string(),&"d:/same".to_string(),&"".to_string(),&"agent".to_string(),&"hot".to_string()));
        assert_eq!((target.5,target.6,target.7),(0,3,1));
        assert_eq!(serde_json::from_str::<Value>(&target.8).unwrap(),json!(["a","old target","b","old source"]));
        assert_eq!(serde_json::from_str::<Value>(&target.9).unwrap(),json!(["keyA","keyB"]));
        assert_eq!(db.query_row("SELECT heat_pct FROM heat WHERE item_id=101",[],|r|r.get::<_,f64>(0)).unwrap(),77.0);
        assert_eq!(db.query_row("SELECT count(*) FROM vectors WHERE item_id=102",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        assert_eq!(db.query_row("SELECT count(*) FROM vectors WHERE item_id=101",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        assert_eq!(db.query_row("SELECT count(*) FROM links WHERE src=101 AND dst=102 AND kind='merged_into'",[],|r|r.get::<_,i64>(0)).unwrap(),1);
        assert_eq!(db.query_row("SELECT count(*) FROM audit WHERE actor='dot' AND version=2",[],|r|r.get::<_,i64>(0)).unwrap(),2);
        assert_eq!(execute(&mut db,"dot",&request(),101).unwrap_err().code,"stale");
    }
    #[test]
    fn static_merge_rejects_stale_cross_scope_and_protected_sources() {
        let cases=[
            ("UPDATE items SET version=2 WHERE id=102","stale"),
            ("UPDATE items SET scope='user-global' WHERE id=102","scope-conflict"),
            ("UPDATE items SET workspace_key='d:/other' WHERE id=102","scope-conflict"),
            ("UPDATE items SET source_space='different' WHERE id=102","forbidden"),
            ("UPDATE items SET track='user' WHERE id=102","forbidden"),
            ("UPDATE items SET agent_key='fish' WHERE id=102","forbidden"),
            ("UPDATE items SET inject_kind='always' WHERE id=102","invalid-result"),
            ("UPDATE items SET origin='pool' WHERE id=102","invalid-result"),
            ("UPDATE items SET status='superseded' WHERE id=102","stale"),
            ("UPDATE items SET pinned=1 WHERE id=102","dependency-conflict"),
            ("UPDATE items SET pinned=1 WHERE id=101","dependency-conflict"),
            ("UPDATE items SET file_path='d:/unique-target' WHERE id=101","dependency-conflict"),
            ("UPDATE items SET category='unregistered' WHERE id=102","invalid-result"),
            ("UPDATE items SET tier='cold' WHERE id=101","scope-conflict"),
            ("UPDATE items SET file_path='d:/unique' WHERE id=102","dependency-conflict"),
            ("INSERT INTO attachments(item_id,filename) VALUES(102,'test')","dependency-conflict"),
            ("INSERT INTO links(src,dst,kind) VALUES(102,101,'corrects')","dependency-conflict"),
            ("INSERT INTO dream_pending(item_id,version_at,verdict,created_at,refreshed_at) VALUES(101,1,'rewrite',1,1)","dependency-conflict"),
            ("INSERT INTO revive_window(item_id,until,created_at,refreshed_at) VALUES(101,1000,1,1)","dependency-conflict"),
        ];
        for (sql,code) in cases {
            let mut db=setup();
            db.execute_batch(sql).unwrap();
            let before=states(&db);
            assert_eq!(execute(&mut db,"dot",&request(),100).unwrap_err().code,code,"{sql}");
            assert_eq!(states(&db),before,"{sql}");
            assert_eq!(db.query_row("SELECT count(*) FROM audit",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        }
    }
    #[test]
    fn static_merge_rolls_back_when_audit_or_links_fail() {
        for trigger in [
            "CREATE TRIGGER deny_audit BEFORE INSERT ON audit WHEN NEW.item_id=102 BEGIN SELECT RAISE(ABORT,'test'); END;",
            "CREATE TRIGGER deny_links BEFORE INSERT ON links BEGIN SELECT RAISE(ABORT,'test'); END;",
            "CREATE TRIGGER deny_events BEFORE INSERT ON events BEGIN SELECT RAISE(ABORT,'test'); END;"
        ] {
            let mut db=setup();
            db.execute_batch(trigger).unwrap();
            let before=states(&db);
            assert_eq!(execute(&mut db,"dot",&request(),100).unwrap_err().code,"store-error");
            assert_eq!(states(&db),before);
            assert_eq!(db.query_row("SELECT count(*) FROM audit",[],|r|r.get::<_,i64>(0)).unwrap(),0);
            assert_eq!(db.query_row("SELECT count(*) FROM links",[],|r|r.get::<_,i64>(0)).unwrap(),0);
        }
    }
}
