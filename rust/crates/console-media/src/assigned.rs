//! Member-facing inbox. Resolve recipients and the last reference from the task,
//! not from caller-provided routing fields. Never return a conversation transcript.
use crate::{inbound, p2, MediaService, Policy};
use serde_json::{json, Value};
pub fn prepare(op: &str, args: &Value) -> Result<Value, String> {
    if op == "assigned_tasks" {
        return Ok(json!({}));
    }
    let task = args["taskId"]
        .as_str()
        .filter(|s| inbound::valid_stable_id(s))
        .ok_or("缺少 taskId")?;
    let last = args["lastMessageId"]
        .as_str()
        .filter(|s| inbound::valid_stable_id(s))
        .ok_or("需提供任务最后一条消息 ID")?;
    let mut out = json!({"taskId":task,"lastMessageId":last});
    if op == "dm_reply" {
        let text = args["text"].as_str().unwrap_or("").trim();
        if text.is_empty()
            || text.chars().count() > 460
            || text.chars().any(|c| c.is_control() && c != '\n')
        {
            return Err("回复须为 1 至 460 字".into());
        }
        out["text"] = json!(text);
        out["requestId"] = json!(format!("reply:{task}"));
    }
    Ok(out)
}
fn assigned(t: &p2::P2Task, member: &str, account: &str) -> bool {
    t.account == account
        && t.target.as_deref() == Some(member)
        && t.assignee.as_deref().is_none_or(|x| x == member)
        && matches!(t.state.as_str(), "woken" | "claimed")
}
impl MediaService {
    pub(crate) fn member_inbox(
        &self,
        p: &str,
        member: &str,
        op: &str,
        v: &mut Value,
    ) -> Result<Option<Value>, String> {
        let cfg = self.cfg.lock().unwrap().clone();
        if cfg.permissions(p, member, "private_content") != Policy::Allow {
            return Err("private-content-required".into());
        }
        let account = self
            .authz
            .lock()
            .unwrap()
            .instance(p)
            .and_then(|i| i.confirmed_account.clone())
            .ok_or("account-unconfirmed")?;
        let eng = self.p2.lock().unwrap();
        if op == "assigned_tasks" {
            let mut tasks: Vec<_> = eng
                .state
                .platforms
                .get(p)
                .into_iter()
                .flat_map(|ps| ps.tasks.iter())
                .filter(|t| assigned(t, member, &account))
                .collect();
            tasks.sort_by_key(|t| std::cmp::Reverse(t.updated_ms));
            let items:Vec<_>=tasks.into_iter().take(50).map(|t|json!({"taskId":t.id,"kind":t.kind,"source":t.source,"state":t.state,"lastMessageId":t.references.last(),"updatedMs":t.updated_ms,"attachments":t.attachments})).collect();
            return Ok(Some(
                json!({"ok":true,"platform":p,"op":op,"data":{"items":items},"source":"assigned-inbox"}),
            ));
        }
        let t = eng
            .task(p, v["taskId"].as_str().ok_or("task-missing")?)
            .filter(|t| assigned(t, member, &account))
            .ok_or("not-assigned")?;
        if t.kind != "dm" || t.references.last().map(String::as_str) != v["lastMessageId"].as_str()
        {
            return Err("stale-or-not-dm".into());
        }
        if !inbound::valid_stable_id(&t.sender_id) || t.conversation_id != t.sender_id {
            return Err("unverified-conversation".into());
        }
        let real = t.source == "real-page-dom";
        match inbound::mode() {
            inbound::Mode::Real if real => {}
            inbound::Mode::Synthetic if t.source == "synthetic-source" && op == "dm_reply" => {
                v["synthetic"] = json!(true);
            }
            _ => return Err("inbound-source-mismatch".into()),
        }
        v["targetId"] = json!(t.sender_id);
        v["targetType"] = json!("dm");
        v["account"] = json!(account);
        if op == "dm_reply" {
            let name = if member == "codex" { "Codex" } else { member };
            v["text"] =
                json!(p2::format_reply_text(p, name, v["text"].as_str().ok_or("missing-text")?).0);
        }
        Ok(None)
    }
    pub(crate) fn begin_reply(&self, p: &str, member: &str, v: &Value) -> Result<(), String> {
        let cfg = self.cfg.lock().unwrap().clone();
        let pc = &cfg.platforms[p];
        let perm = p2::ReplyPerm {
            platform_enabled: pc.enabled,
            platform_paused: pc.paused,
            member_send_allowed: cfg.permissions(p, member, "send_message") == Policy::Allow
                && cfg.permissions(p, member, "private_content") == Policy::Allow,
            member_display_name: member.into(),
        };
        let mut eng = self.p2.lock().unwrap();
        let id = v["taskId"].as_str().ok_or("task-missing")?;
        let now = chrono::Utc::now().timestamp_millis();
        let t = eng.task(p, id).ok_or("task-unknown")?;
        if t.account != v["account"]
            || t.sender_id != v["targetId"]
            || t.references.last().map(String::as_str) != v["lastMessageId"].as_str()
        {
            return Err("task-moved".into());
        }
        let conv = eng
            .state
            .platforms
            .get(p)
            .and_then(|ps| ps.accounts.get(&t.account))
            .and_then(|account| account.convs.get(&t.conversation_id))
            .ok_or("conversation-unavailable")?;
        if conv.phone_replied || conv.last_inbound_message_id.as_ref() != t.references.last() {
            return Err("conversation-moved-on".into());
        }
        if eng
            .cfg
            .platforms
            .get(p)
            .is_some_and(|rules| rules.blacklist.contains(&t.sender_id))
        {
            return Err("blocked-target".into());
        }
        eng.claim(p, id, member, now).map_err(|e| e.code)?;
        let result = eng.prepare_auto_reply(p, id, member, &perm, now);
        eng.save_state()?;
        result.map(|_| ()).map_err(|e| e.code)
    }
}
