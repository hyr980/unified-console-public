use crate::data::{OfficeDataLayer, Subtask, TaskRecord};
use chrono::Utc;
use console_shared::address::address_label;
use serde_json::{json, Value};
use std::collections::BTreeSet;

pub const KNOWN_TYPES: &[&str] = &[
    "chat.message",
    "task.assign",
    "task.ack",
    "task.status",
    "task.deliver",
];
pub const REQUIRED_FIELDS: &[&str] = &["id", "source", "specversion", "type", "to", "data"];
pub const ALL: &str = "@all";
pub const BOSS: &str = "boss";

#[derive(Debug, Clone)]
pub enum ValidateOutcome {
    Accept,
    Duplicate { seq: u64, existing: Value },
    Reject { reason: String, notify: String },
}

/// Compare two envelopes for idempotency, ignoring `seq` and `time` (2026-11-22 fix).
pub fn envelope_equals(a: &Value, b: &Value) -> bool {
    let (Some(ao), Some(bo)) = (a.as_object(), b.as_object()) else {
        return a == b;
    };
    let mut keys: BTreeSet<&str> = BTreeSet::new();
    for k in ao.keys() {
        if k != "seq" && k != "time" {
            keys.insert(k.as_str());
        }
    }
    for k in bo.keys() {
        if k != "seq" && k != "time" {
            keys.insert(k.as_str());
        }
    }
    for k in keys {
        if ao.get(k) != bo.get(k) {
            return false;
        }
    }
    true
}

fn find_assigner_of_sub(sub_id: &str, board: &[Value]) -> Option<String> {
    let mut last = None;
    for m in board {
        if m.get("type").and_then(|v| v.as_str()) != Some("task.assign") {
            continue;
        }
        let Some(subs) = m
            .get("data")
            .and_then(|d| d.get("subtasks"))
            .and_then(|s| s.as_array())
        else {
            continue;
        };
        if subs
            .iter()
            .any(|s| s.get("id").and_then(|v| v.as_str()) == Some(sub_id))
        {
            last = m.get("source").and_then(|v| v.as_str()).map(String::from);
        }
    }
    last
}

fn find_deliverer_of_sub(sub_id: &str, board: &[Value]) -> Option<String> {
    let mut last = None;
    for m in board {
        if m.get("type").and_then(|v| v.as_str()) != Some("task.deliver") {
            continue;
        }
        if m.get("data")
            .and_then(|d| d.get("task"))
            .and_then(|v| v.as_str())
            == Some(sub_id)
        {
            last = m.get("source").and_then(|v| v.as_str()).map(String::from);
        }
    }
    last
}

fn legal_recipients(msg: &Value, board: &[Value]) -> Option<Vec<String>> {
    let mtype = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let sub_id = msg
        .get("data")
        .and_then(|d| d.get("task"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    if mtype == "task.deliver" {
        return find_assigner_of_sub(sub_id, board).map(|a| vec![a]);
    }
    if mtype == "task.status"
        && msg
            .get("data")
            .and_then(|d| d.get("state"))
            .and_then(|v| v.as_str())
            == Some("done")
    {
        return find_deliverer_of_sub(sub_id, board).map(|d| vec![d]);
    }
    if mtype == "task.ack" {
        if let Some(reply_to) = msg.get("inreplyto").and_then(|v| v.as_str()) {
            if let Some(ref_msg) = board.iter().find(|m| {
                m.get("id").and_then(|v| v.as_str()) == Some(reply_to)
                    && matches!(
                        m.get("type").and_then(|v| v.as_str()),
                        Some("task.deliver") | Some("task.status")
                    )
            }) {
                if let Some(src) = ref_msg.get("source").and_then(|v| v.as_str()) {
                    return Some(vec![src.to_string()]);
                }
            }
        }
        return find_assigner_of_sub(sub_id, board).map(|a| vec![a]);
    }
    None
}

pub fn validate_envelope(
    dl: &OfficeDataLayer,
    msg: &Value,
    known_members: &BTreeSet<String>,
) -> ValidateOutcome {
    let Some(obj) = msg.as_object() else {
        return ValidateOutcome::Reject {
            reason: "信封必须是对象".into(),
            notify: "消息必须是对象".into(),
        };
    };

    for &f in REQUIRED_FIELDS {
        let missing = match obj.get(f) {
            None | Some(Value::Null) => true,
            Some(Value::String(s)) if s.is_empty() => true,
            _ => false,
        };
        if missing {
            return ValidateOutcome::Reject {
                reason: format!("信封缺必填字段: {f}"),
                notify: format!("消息缺必填字段 {f}"),
            };
        }
    }

    let source = obj.get("source").and_then(|v| v.as_str()).unwrap_or("");
    let id = obj.get("id").and_then(|v| v.as_str()).unwrap_or("");
    let mtype = obj.get("type").and_then(|v| v.as_str()).unwrap_or("");

    let Some(to_arr) = obj.get("to").and_then(|v| v.as_array()) else {
        return ValidateOutcome::Reject {
            reason: "to 必须是数组".into(),
            notify: "to 必须是数组".into(),
        };
    };
    let mut to_list: Vec<String> = Vec::with_capacity(to_arr.len());
    for item in to_arr {
        let Some(m) = item.as_str() else {
            return ValidateOutcome::Reject {
                reason: "to 元素必须是字符串".into(),
                notify: "to 元素必须是字符串".into(),
            };
        };
        if m != ALL && !known_members.contains(m) {
            return ValidateOutcome::Reject {
                reason: format!("收件人不存在: {m}"),
                notify: format!("收件人不存在: {m}"),
            };
        }
        to_list.push(m.to_string());
    }

    // @all only allowed by boss
    if to_list.iter().any(|x| x == ALL) && source != BOSS {
        let lbl = address_label(&dl.control_data_root);
        return ValidateOutcome::Reject {
            reason: format!("@all 只有{lbl}（{BOSS}）能发，{source} 不行，已拒收"),
            notify: "仅派发者可 @全体".into(),
        };
    }

    // Idempotency by (source, id)
    let board = dl.read_messages();
    if let Some(dup) = board.iter().find(|m| {
        m.get("source").and_then(|v| v.as_str()) == Some(source)
            && m.get("id").and_then(|v| v.as_str()) == Some(id)
    }) {
        if envelope_equals(dup, msg) {
            let seq = dup.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
            return ValidateOutcome::Duplicate {
                seq,
                existing: dup.clone(),
            };
        }
        return ValidateOutcome::Reject {
            reason: format!("source+id 撞已有记录且内容不同（{source}/{id}），已拒收"),
            notify: format!("source+id 已存在但内容不同（{source}/{id}），疑似冒充他人 id，拒收"),
        };
    }

    // Unknown task.* type rejected
    if !KNOWN_TYPES.contains(&mtype) && mtype.starts_with("task.") {
        return ValidateOutcome::Reject {
            reason: format!("未知路由类消息 type={mtype}，已拒收"),
            notify: format!("不支持的任务消息类型：{mtype}"),
        };
    }

    // Legal recipients check for task.deliver / task.ack / task.status(done)
    if let Some(mut expected) = legal_recipients(msg, &board) {
        let mut got = to_list.clone();
        expected.sort();
        got.sort();
        if expected != got && source != "system" {
            return ValidateOutcome::Reject {
                reason: format!(
                    "收件人不合法：{mtype} 必须发给 {:?}，实际填了 {:?}",
                    expected, to_list
                ),
                notify: format!("该消息必须发给 {}", expected.join(", ")),
            };
        }
    }

    ValidateOutcome::Accept
}

/// Apply task ledger side-effects after an envelope has been accepted and appended.
pub fn apply_task_side_effects(dl: &OfficeDataLayer, msg: &Value) {
    let mtype = msg.get("type").and_then(|v| v.as_str()).unwrap_or("");
    let source = msg.get("source").and_then(|v| v.as_str()).unwrap_or("");
    let Some(data) = msg.get("data").and_then(|d| d.as_object()) else {
        return;
    };
    let now = Utc::now().to_rfc3339();

    match mtype {
        "task.assign" => {
            if let Some(main_id) = data.get("task").and_then(|v| v.as_str()) {
                let subs: Vec<Subtask> = data
                    .get("subtasks")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|s| {
                                let id = s.get("id").and_then(|v| v.as_str())?.to_string();
                                let to = s.get("to").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                let desc = s.get("desc").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                // ⚠️ 2026-12-06 补：派发消息里 `timeout` / `heavy` / `note`
                                //    是**必带**的（旧 Node `data-layer.js:254-259` 逐格抄进任务板）。
                                //    这里原来一个都没抄 ⇒ 板上没有时限，超时引擎无从判起，
                                //    而且界面上的"重任务"标记也一并消失。
                                let timeout = s.get("timeout").cloned();
                                let heavy = s.get("heavy").and_then(|v| v.as_bool()).unwrap_or(false);
                                let note = s.get("note").and_then(|v| v.as_str()).unwrap_or("").to_string();
                                Some(Subtask {
                                    id,
                                    to,
                                    desc,
                                    state: "assigned".to_string(),
                                    tried: Vec::new(),
                                    note,
                                    timeout,
                                    heavy,
                                    // 派发时刻＝时限起算点（规范 `时限\01` §一）
                                    dispatch_at: Some(now.clone()),
                                    state_updated_at: Some(now.clone()),
                                    updated_at: now.clone(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if !subs.is_empty() {
                    // ⚠️ title 与 note 是**两个字段**，不能互相顶替：
                    //    旧 Node 建任务时 `title` 和 `note` 各自独立写（`data-layer.js:250-251`）。
                    //    原来这里写成 `title.or(note)` ⇒ 没有 title 时把备注抄进标题，
                    //    界面上的任务名就变成了备注全文。
                    let title = data.get("title").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let note = data.get("note").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let rec = TaskRecord {
                        id: main_id.to_string(),
                        assigner: source.to_string(),
                        title,
                        note,
                        subtasks: subs,
                        closed: false,
                        created_at: now,
                        closed_at: None,
                    };
                    if let Err(e) = dl.upsert_task(rec) {
                        eprintln!("[office] task.assign upsert_task 失败 ({main_id}): {e}");
                    }
                }
            }
        }
        "task.ack" => {
            if let Some(sub_id) = data.get("task").and_then(|v| v.as_str()) {
                if let Some(_t) = dl
                    .list_tasks()
                    .into_iter()
                    .find(|t| t.subtasks.iter().any(|s| s.id == sub_id && s.state == "assigned"))
                {
                    if let Err(e) = dl.set_subtask_state(sub_id, "working", data.get("note").and_then(|v| v.as_str())) {
                        eprintln!("[office] task.ack set_subtask_state 失败 ({sub_id}): {e}");
                    }
                }
            }
        }
        "task.deliver" => {
            if let Some(sub_id) = data.get("task").and_then(|v| v.as_str()) {
                if let Err(e) = dl.set_subtask_state(sub_id, "delivered", data.get("note").and_then(|v| v.as_str())) {
                    eprintln!("[office] task.deliver set_subtask_state 失败 ({sub_id}): {e}");
                }
            }
        }
        "task.status" => {
            if let (Some(sub_id), Some(state)) = (
                data.get("task").and_then(|v| v.as_str()),
                data.get("state").and_then(|v| v.as_str()),
            ) {
                if let Err(e) = dl.set_subtask_state(sub_id, state, data.get("note").and_then(|v| v.as_str())) {
                    eprintln!("[office] task.status set_subtask_state 失败 ({sub_id}->{state}): {e}");
                }
            }
        }
        _ => {}
    }
}

pub fn check_over(dl: &OfficeDataLayer, main_id: &str, by_member: &str) -> Result<TaskRecord, Value> {
    let Some(task) = dl.get_task(main_id) else {
        return Err(json!({ "ok": false, "error": format!("任务不存在：{main_id}"), "notify": "任务不存在" }));
    };
    if task.closed {
        return Err(json!({ "ok": false, "error": format!("任务已收口：{main_id}"), "notify": "任务已经收口" }));
    }
    if by_member != "system" && by_member != BOSS && task.assigner != by_member {
        return Err(json!({
            "ok": false,
            "error": format!("只有派发者（{}）或系统能报 over", task.assigner),
            "notify": "仅派发者可收口"
        }));
    }
    let unsettled: Vec<&str> = task
        .subtasks
        .iter()
        .filter(|s| s.state != "done" && s.state != "cancelled")
        .map(|s| s.id.as_str())
        .collect();
    if !unsettled.is_empty() {
        return Err(json!({
            "ok": false,
            "error": format!("还有未到终态的子任务：{}", unsettled.join(", ")),
            "notify": "还有子任务未完成或取消，不能收口"
        }));
    }
    Ok(task)
}
