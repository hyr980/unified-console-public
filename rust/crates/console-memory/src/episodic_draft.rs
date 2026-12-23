//! Private, unindexed episodic drafts. Only Extract can promote them.
use crate::pool;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::BTreeSet;

const MAX_DRAFTS: i64 = 6;
const MAX_REFS: usize = 12;
const MAX_WAIT_MS: i64 = 6 * 60 * 60 * 1000;

fn fields(v: &Value) -> Result<(String, String, Vec<String>), String> {
    let title = v["title"].as_str().unwrap_or("").trim();
    let body = v["body"].as_str().unwrap_or("").trim();
    if title.is_empty()
        || title.chars().count() > 120
        || body.is_empty()
        || body.chars().count() > 4000
    {
        return Err("title 需 1~120 字，body 需 1~4000 字".into());
    }
    let mut cues = Vec::new();
    if let Some(raw) = v.get("cues") {
        let a = raw.as_array().ok_or("cues 必须是数组")?;
        if a.len() > 4 {
            return Err("最多四个线索".into());
        }
        for c in a {
            let s = c.as_str().ok_or("线索必须是字符串")?.trim();
            if s.is_empty() || s.chars().count() > 80 {
                return Err("线索需 1~80 字".into());
            }
            cues.push(s.to_string());
        }
    }
    Ok((title.into(), body.into(), cues))
}

fn refs(v: Option<&Value>) -> Result<Vec<i64>, String> {
    let Some(v) = v else {
        return Ok(vec![]);
    };
    let a = v.as_array().ok_or("sourceTxRefs 必须是数组")?;
    if a.len() > MAX_REFS {
        return Err("最多 12 个原话引用".into());
    }
    let mut out = Vec::new();
    for x in a {
        let id = x
            .as_i64()
            .filter(|i| *i > 0)
            .ok_or("原话引用必须是正整数")?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(out)
}

fn source(tdb: &Connection, id: i64, owner: &str, ws: &str) -> Option<Value> {
    let (agent, workspace, role, body, ts, session): (String, String, String, String, i64, String) =
        tdb.query_row(
            "SELECT m.agent_id,m.workspace_key,m.role,m.body,m.ts_ms,m.session_key
          FROM transcript_messages m LEFT JOIN transcript_sessions s ON s.session_key=m.session_key
          WHERE m.id=? AND m.status='active' AND COALESCE(s.status,'active')!='deleted'",
            params![id],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                ))
            },
        )
        .ok()?;
    if agent != owner || pool::norm_workspace(&workspace) != ws {
        return None;
    }
    Some(
        json!({"txId":id,"role":role,"body":body.chars().take(1000).collect::<String>(),
        "bodyTruncated":body.chars().count()>1000,"tsMs":ts,"sessionKey":session,"agentId":agent,"workspace":ws}),
    )
}

/// Only the authenticated member can write; callers cannot provide visibility, status or owner.
pub fn write(
    db: &Connection,
    tdb: &Connection,
    owner: &str,
    b: &Value,
    now: i64,
) -> Result<Value, String> {
    if b.get("ownerAgentId").is_some()
        || b.get("visibility").is_some()
        || b.get("status").is_some()
        || b.get("eventId").is_some()
        || b.get("agentId").is_some()
    {
        return Err("草稿归属固定为调用成员，权限、状态和事件不可指定".into());
    }
    let ws = pool::norm_workspace(b["workspace"].as_str().unwrap_or(""));
    if ws.is_empty() || ws == "未分组工作区" || ws == pool::WS_ANY {
        return Err("草稿需要明确工作区".into());
    }
    let (title, body, cues) = fields(b)?;
    let ids = refs(b.get("sourceTxRefs"))?;
    if ids.iter().any(|id| source(tdb, *id, owner, &ws).is_none()) {
        return Err("来源必须为同成员、同工作区、有效原话".into());
    }
    let cues = json!(cues).to_string();
    let ids = json!(ids).to_string();
    if let Some(id) = b.get("draftId") {
        let id = id.as_i64().ok_or("draftId 必须是数字")?;
        let ver = b["expectedVersion"]
            .as_i64()
            .ok_or("修改草稿需 expectedVersion")?;
        let n = db
            .execute(
                "UPDATE episodic_items SET title=?,body=?,cues_json=?,source_tx_refs_json=?,
           version=version+1,draft_review_after=0,updated_at=? WHERE id=? AND owner_agent_id=? AND workspace_key=?
           AND status='draft' AND visibility='private_only' AND version=?",
                params![title, body, cues, ids, now, id, owner, ws, ver],
            )
            .map_err(|e| e.to_string())?;
        if n != 1 {
            return Err("草稿不存在、不可修改或版本已变化".into());
        }
        return Ok(json!({"ok":true,"draftId":id,"version":ver+1,"status":"draft"}));
    }
    // An identical pending draft is a retry, not another memory.
    if let Ok((id,ver)) = db.query_row("SELECT id,version FROM episodic_items
      WHERE owner_agent_id=? AND workspace_key=? AND status='draft' AND title=? AND body=? AND cues_json=? AND source_tx_refs_json=?",
      params![owner,ws,title,body,cues,ids], |r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))) {
        return Ok(json!({"ok":true,"draftId":id,"version":ver,"status":"draft","deduplicated":true}));
    }
    db.execute(
        "INSERT INTO episodic_items(owner_agent_id,visibility,workspace_key,title,body,cues_json,
      source_tx_refs_json,emotion_source,status,created_at,updated_at,version)
      VALUES (?,'private_only',?,?,?,?,?,'none','draft',?,?,1)",
        params![owner, ws, title, body, cues, ids, now, now],
    )
    .map_err(|e| e.to_string())?;
    Ok(json!({"ok":true,"draftId":db.last_insert_rowid(),"version":1,"status":"draft"}))
}

pub fn gate(db: &Connection, now: i64) -> (i64, bool) {
    let (n,old): (i64, Option<i64>) = db.query_row(
      "SELECT COUNT(*),MIN(CASE WHEN draft_review_after<=? THEN updated_at END) FROM episodic_items WHERE status='draft' AND visibility='private_only'",
      params![now], |r|Ok((r.get(0)?,r.get(1)?))).unwrap_or((0,None));
    (n, old.is_some_and(|t| now.saturating_sub(t) >= MAX_WAIT_MS))
}

/// Lease candidates contain only IDs/versions and scoped witness IDs, never draft text.
pub fn candidates(db: &Connection, tdb: &Connection) -> Vec<Value> {
    let Ok(mut st)=db.prepare("SELECT id,version,owner_agent_id,workspace_key,source_tx_refs_json,created_at
      FROM episodic_items WHERE status='draft' AND visibility='private_only' AND draft_review_after<=? ORDER BY updated_at,id LIMIT ?") else {return vec![]};
    let Ok(rows) = st.query_map(
        params![chrono::Utc::now().timestamp_millis(), MAX_DRAFTS],
        |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
            ))
        },
    ) else {
        return vec![];
    };
    rows.flatten()
        .map(|(id, version, owner, ws, raw, created)| {
            let mut ids: Vec<i64> = serde_json::from_str(&raw).unwrap_or_default();
            if ids.is_empty() {
                // Nearby original utterances only; explicit references are preferred.
                if let Ok(mut q) = tdb.prepare(
                    "SELECT m.id FROM transcript_messages m
               LEFT JOIN transcript_sessions s ON s.session_key=m.session_key
               WHERE m.agent_id=? AND m.workspace_key=? AND m.status='active'
               AND COALESCE(s.status,'active')!='deleted' AND m.ts_ms BETWEEN ? AND ?
               ORDER BY m.ts_ms DESC,m.id DESC LIMIT 12",
                ) {
                    if let Ok(it) = q.query_map(
                        params![
                            owner,
                            ws,
                            created - 24 * 60 * 60 * 1000,
                            created + 60 * 60 * 1000
                        ],
                        |r| r.get(0),
                    ) {
                        ids = it.flatten().collect();
                    }
                }
            }
            ids.retain(|x| source(tdb, *x, &owner, &ws).is_some());
            json!({"draftId":id,"expectedVersion":version,"sourceTxRefs":ids})
        })
        .collect()
}

fn read(db: &Connection, id: i64, version: i64) -> Option<Value> {
    db.query_row("SELECT owner_agent_id,workspace_key,title,body,cues_json,created_at
      FROM episodic_items WHERE id=? AND version=? AND status='draft' AND visibility='private_only'",
      params![id,version], |r| {
        let cues:String=r.get(4)?;
        Ok(json!({"draftId":id,"expectedVersion":version,"ownerAgentId":r.get::<_,String>(0)?,
         "workspace":r.get::<_,String>(1)?,"title":r.get::<_,String>(2)?,"body":r.get::<_,String>(3)?,
         "cues":serde_json::from_str::<Value>(&cues).unwrap_or(json!([])),"createdAt":r.get::<_,i64>(5)?}))
    }).ok()
}

/// Reference materials are separate from normal transcripts and never become shared extraction sources.
pub fn bundle(db: &Connection, tdb: &Connection, cands: &[Value]) -> Vec<Value> {
    cands.iter().filter_map(|c|{
        let id=c["draftId"].as_i64()?;
        let version=c["expectedVersion"].as_i64()?;
        let mut d=read(db,id,version)?;
        let owner=d["ownerAgentId"].as_str()?.to_owned();
        let ws=d["workspace"].as_str()?.to_owned();
        d["sourceTranscripts"]=json!(refs(c.get("sourceTxRefs")).ok()?.into_iter().filter_map(|i|source(tdb,i,&owner,&ws)).collect::<Vec<_>>());
        let mut existing=Vec::new();
        if let Ok(mut st)=db.prepare("SELECT id,title,SUBSTR(body,1,240) FROM episodic_items
           WHERE owner_agent_id=? AND workspace_key=? AND status='active' AND visibility='private_only'
           ORDER BY updated_at DESC LIMIT 12") {
            if let Ok(rows)=st.query_map(params![owner,ws],|r|Ok(json!({"id":r.get::<_,i64>(0)?,"title":r.get::<_,String>(1)?,"snippet":r.get::<_,String>(2)?}))){
                existing.extend(rows.flatten());
            }
        }
        d["existingEpisodics"]=json!(existing);
        Some(d)
    }).collect()
}

pub struct Decision {
    id: i64,
    version: i64,
    action: String,
    title: String,
    body: String,
    cues: String,
    refs: String,
}

/// Validate only against the leased draft snapshot; promotion never changes owner/workspace/visibility.
pub fn validate(
    db: &Connection,
    tdb: &Connection,
    cands: &[Value],
    result: &Value,
) -> Result<Vec<Decision>, String> {
    let Some(raw) = result.get("draftDecisions") else {
        return Ok(vec![]);
    };
    let arr = raw.as_array().ok_or("draftDecisions 必须是数组")?;
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for v in arr {
        let id = v["draftId"].as_i64().ok_or("draftId 必填")?;
        let version = v["expectedVersion"]
            .as_i64()
            .ok_or("expectedVersion 必填")?;
        if !seen.insert(id) {
            return Err("同一草稿只能判定一次".into());
        }
        let c = cands
            .iter()
            .find(|c| {
                c["draftId"].as_i64() == Some(id) && c["expectedVersion"].as_i64() == Some(version)
            })
            .ok_or("草稿不在领取版本中")?;
        let d = read(db, id, version).ok_or("草稿已更新或已处理，请跳过并在下轮重新领取")?;
        if v.get("ownerAgentId").is_some()
            || v.get("workspace").is_some()
            || v.get("visibility").is_some()
            || v.get("eventId").is_some()
        {
            return Err("草稿判定不可指定归属、工作区、可见性或事件".into());
        }
        let action = v["action"].as_str().unwrap_or("");
        let (mut title, mut body, mut cues, mut ids) =
            (String::new(), String::new(), String::new(), String::new());
        match action {
            "promote" => {
                let mut final_data = d.clone();
                for k in ["title", "body", "cues"] {
                    if let Some(value) = v.get(k) {
                        final_data[k] = value.clone();
                    }
                }
                let (t, b, cs) = fields(&final_data)?;
                title = t;
                body = b;
                cues = json!(cs).to_string();
                let allowed = refs(c.get("sourceTxRefs"))?;
                let chosen = refs(v.get("sourceTxRefs"))?;
                let owner = d["ownerAgentId"].as_str().unwrap_or("");
                let ws = d["workspace"].as_str().unwrap_or("");
                if chosen.is_empty()
                    || chosen
                        .iter()
                        .any(|i| !allowed.contains(i) || source(tdb, *i, owner, ws).is_none())
                {
                    return Err("转正必须引用本草稿领取包中仍有效的同成员、同工作区原话".into());
                }
                ids = json!(chosen).to_string();
            }
            "archive" | "defer" => {
                if v["reason"].as_str().is_none_or(|s| s.trim().is_empty()) {
                    return Err("归档或延后需说明原因".into());
                }
            }
            _ => return Err("action 只能为 promote / archive / defer".into()),
        }
        out.push(Decision {
            id,
            version,
            action: action.into(),
            title,
            body,
            cues,
            refs: ids,
        });
    }
    Ok(out)
}

/// Within the existing Extract transaction. An archived draft never enters the vector pool.
pub fn apply(
    db: &Connection,
    decisions: &[Decision],
    now: i64,
) -> Result<(Vec<i64>, Vec<i64>, Vec<i64>), String> {
    let (mut promoted, mut archived, mut deferred) = (vec![], vec![], vec![]);
    for d in decisions {
        let changed=match d.action.as_str(){
            "promote"=> {
                promoted.push(d.id);
                db.execute("UPDATE episodic_items SET status='active',title=?,body=?,cues_json=?,source_tx_refs_json=?,version=version+1,updated_at=?
                    WHERE id=? AND version=? AND status='draft' AND visibility='private_only'",
                    params![d.title,d.body,d.cues,d.refs,now,d.id,d.version])
            }
            "archive"=>{archived.push(d.id);db.execute("UPDATE episodic_items SET status='archived',version=version+1,updated_at=? WHERE id=? AND version=? AND status='draft' AND visibility='private_only'",params![now,d.id,d.version])}
            _=>{deferred.push(d.id);db.execute("UPDATE episodic_items SET version=version+1,draft_review_after=?,updated_at=? WHERE id=? AND version=? AND status='draft' AND visibility='private_only'",params![now+MAX_WAIT_MS,now,d.id,d.version])}
        }.map_err(|e|e.to_string())?;
        if changed != 1 {
            return Err("草稿版本冲突".into());
        }
    }
    Ok((promoted, archived, deferred))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_claim_and_deferral_do_not_promote_or_requeue_early() {
        let temp = tempfile::TempDir::new().unwrap();
        let db = crate::db::open_sqlite(&temp.path().join("mem.db")).unwrap();
        let tdb =
            crate::transcript::open_transcript_sqlite(&temp.path().join("transcript.db")).unwrap();
        let now = chrono::Utc::now().timestamp_millis();
        let mut b = json!({"workspace":"d:/demo","title":"draft","body":"first person"});
        let id = write(&db, &tdb, "alice", &b, now).unwrap()["draftId"]
            .as_i64()
            .unwrap();
        let c = candidates(&db, &tdb);
        b["draftId"] = json!(id);
        b["expectedVersion"] = json!(1);
        b["body"] = json!("edited");
        assert_eq!(write(&db, &tdb, "alice", &b, now).unwrap()["version"], 2);
        assert!(bundle(&db, &tdb, &c).is_empty());
        let result = json!({"draftDecisions":[{"draftId":id,"expectedVersion":1,"action":"archive","reason":"duplicate"}]});
        assert!(validate(&db, &tdb, &c, &result).is_err());
        let c = candidates(&db, &tdb);
        let result = json!({"draftDecisions":[{"draftId":id,"expectedVersion":2,"action":"defer","reason":"wait for evidence"}]});
        let plan = validate(&db, &tdb, &c, &result).unwrap();
        assert_eq!(apply(&db, &plan, now).unwrap().2, vec![id]);
        assert!(candidates(&db, &tdb).is_empty());
        assert_eq!(gate(&db, now + MAX_WAIT_MS - 1), (1, false));
        assert_eq!(gate(&db, now + MAX_WAIT_MS), (1, true));
    }
}
