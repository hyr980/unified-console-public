use crate::data::{MemberCard, OfficeDataLayer};
use crate::dot_wake::DotWakeQueue;
use crate::envelope::{apply_task_side_effects, check_over, ValidateOutcome};
use crate::wake::{
    deliver_to_target, plan_wake, DeliverTargetOutcome, DeliveredRecord, WakeGate,
    DEFAULT_PUSH_TIMEOUT_MS,
};
use chrono::Utc;
use console_shared::address::{address_label, normalize_term};
use console_shared::env::{constant_time_eq, read_internal_token};
use console_shared::store::{read_json_value, write_json_atomic, ControlStore};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

#[derive(Debug, Clone)]
pub struct CallOpts {
    pub ui_token: Option<String>,
    pub internal_token: Option<String>,
}

#[derive(Debug, Clone)]
pub enum InvokeError {
    StaleInternalToken(Value),
}

#[derive(Debug, Default)]
struct RuntimeState {
    presence: BTreeMap<String, String>,
    offline_reason: BTreeMap<String, String>,
    busy: BTreeMap<String, bool>,
    mcp_activity: BTreeMap<String, i64>,
    mcp_alive_ms: i64,
    sessions: BTreeMap<String, String>,
    alive_conns: BTreeMap<u64, String>,
    next_conn_id: u64,
    delivered_recent: BTreeMap<String, DeliveredRecord>,
    debug_bypass: bool,
    internal_calls: u64,
    stale_calls: u64,
    sys_seq: u64,
}

#[derive(Clone)]
pub struct OfficeBridge {
    pub dl: OfficeDataLayer,
    pub dot_wake: DotWakeQueue,
    pub client: reqwest::Client,
    pub internal_token_env: String,
    pub ui_token_env: String,
    pub push_timeout_ms: u64,
    state: Arc<Mutex<RuntimeState>>,
}

impl OfficeBridge {
    /// 今天 `YYYYMMDD`（**本地**时区，与旧 Node `stampNow().slice(0,8)` 同口径）
    fn today_stamp() -> String {
        chrono::Local::now().format("%Y%m%d").to_string()
    }

    /// 「我的文件夹」：用户在设置里自定的目录，没设过就是 `收件/`。
    ///
    /// 正本＝旧 Node `dirs.js:136-142`：设置文件是 `数据目录/设置.json` 的 `myFolder`。
    /// ⚠️ 设置文件坏了/没有都当"没设过"—— 设置坏掉不该让办公室起不来。
    fn my_folder(&self) -> (String, bool) {
        let inbox = self.dl.inbox_root().to_string_lossy().to_string();
        let settings_file = self.dl.data_dir.join("设置.json");
        let Ok(raw) = std::fs::read_to_string(&settings_file) else {
            return (inbox, false);
        };
        let Ok(v) = serde_json::from_str::<Value>(&raw) else {
            return (inbox, false);
        };
        let p = v.get("myFolder").and_then(|x| x.as_str()).unwrap_or("").trim();
        if p.is_empty() {
            return (inbox, false);
        }
        let _ = std::fs::create_dir_all(p);
        (p.to_string(), true)
    }

    /// 等用户点「我知道了」的判挂清单。
    ///
    /// ⚠️ 2026-12-06：Rust 版**没有**旧 Node `timeout.js` 那套超时引擎
    ///    （`sweepRefuseDead` 把条目放进 `refuseDeadConfirm` 表，等用户确认）。
    ///    这里先按**可算的事实**给出来：板子上 `state=refused` 且已无人可派走的子任务。
    ///    等超时引擎补上之后，这张表的来源改回内存表即可，对外形状不变。
    fn pending_refuse_dead(&self) -> Vec<Value> {
        let mut out = Vec::new();
        for task in self.dl.list_tasks() {
            for sub in task.subtasks.iter() {
                if sub.state != "refused" {
                    continue;
                }
                out.push(json!({
                    "kind": "refuse-dead",
                    "subId": sub.id,
                    "taskId": task.id,
                    "to": sub.to,
                    "taskTitle": task.title,
                    "taskNote": task.note,
                    "subNote": sub.note,
                    "text": "执行者无法完成、派发者未回应，任务已停止",
                    "action": "ack_refuse_dead",
                }));
            }
        }
        out
    }

    /// 从某天的日志里挑「告警」事件（「待处理」与「已处理」共用这一套）。
    ///
    /// 正本＝旧 Node `bridge.js:1334-1372`。判据一律用**结构化字段**
    /// （`type` / `extra.event` / `extra.kind` / `why`），不抠中文文案 ——
    /// 文案改了判据也不能塌。
    ///
    /// `include_refuse_dead`：`pending_alerts` 传 **false**（那条另有来源，重复挑会多一条）；
    /// `read_alerts` 传 **true**（历史里要能翻到它）。
    fn alert_feed(&self, day: &str, include_refuse_dead: bool) -> Vec<Value> {
        let rows = self.dl.read_log(Some(day)).unwrap_or_default();
        let mut alerts = Vec::new();
        for e in rows {
            let ev = e
                .get("extra")
                .and_then(|x| x.get("event"))
                .and_then(|x| x.as_str())
                .unwrap_or("");
            let etype = e.get("type").and_then(|x| x.as_str()).unwrap_or("");
            let why = e.get("why").and_then(|x| x.as_str()).unwrap_or("");
            let extra_kind = e
                .get("extra")
                .and_then(|x| x.get("kind"))
                .and_then(|x| x.as_str())
                .unwrap_or("");

            let is_timeout = ev == "timeout";
            let is_ack_timeout = is_timeout && extra_kind == "assign-ack";
            let is_refuse_dead = ev == "refuse-dead-notify";
            // ⚠️ 「干不了＋派发者死」那行的 type **也是** dispatcher-dead
            //    ⇒ 不排除它就会被「判挂」这道判据误命中，界面多出一个点不动的「我知道了」。
            let is_dispatcher_dead = etype == "dispatcher-dead" && !is_refuse_dead;
            let is_orphan_collected = etype == "over" && ev == "over-system" && why == "no-active-work";

            if !is_timeout
                && !is_dispatcher_dead
                && !is_orphan_collected
                && !(include_refuse_dead && is_refuse_dead)
            {
                continue;
            }

            let kind = if is_refuse_dead {
                "refuse-dead"
            } else if is_timeout {
                "timeout"
            } else if is_dispatcher_dead {
                "dispatcher-dead"
            } else {
                "orphan-collected"
            };
            let sub_id = e.get("subId").and_then(|x| x.as_str()).unwrap_or("");
            let task_id = e.get("taskId").and_then(|x| x.as_str()).unwrap_or("");
            let text = if is_refuse_dead {
                format!("{sub_id} 执行者无法完成、派发者未回应，任务已停止（等待确认）")
            } else if is_timeout {
                if is_ack_timeout {
                    format!("{sub_id} 派发后 5 分钟无回应，已停止并改派")
                } else {
                    format!("{sub_id} 时限超过，已停止并改派")
                }
            } else if is_dispatcher_dead {
                format!("{sub_id} 派发者未回应，判定离线；系统已自动收尾（无需确认）")
            } else {
                format!("{task_id} 已无进行中的任务且无人收口，系统已代为收口（无需确认）")
            };

            alerts.push(json!({
                "kind": kind,
                "subId": if sub_id.is_empty() { Value::Null } else { json!(sub_id) },
                "taskId": if task_id.is_empty() { Value::Null } else { json!(task_id) },
                "to": e.get("who").and_then(|x| x.as_str()).unwrap_or(""),
                "time": e.get("ts").and_then(|x| x.as_str()).unwrap_or(""),
                "text": text,
            }));
        }
        alerts
    }

    pub fn new(
        dl: OfficeDataLayer,
        internal_token_env: String,
        ui_token_env: String,
        push_timeout_ms: u64,
    ) -> Self {
        let mut st = RuntimeState {
            mcp_alive_ms: 15 * 60 * 1000,
            ..Default::default()
        };
        // Read legacy Node.js `"delivered"` key (including legacy numeric seq values) AND fallback `"deliveredRecent"`.
        if let Some(saved) = read_json_value(&dl.state_file()) {
            let map = saved
                .get("delivered")
                .or_else(|| saved.get("deliveredRecent"))
                .and_then(|v| v.as_object());
            if let Some(obj) = map {
                for (k, v) in obj {
                    if let Some(seq_num) = v.as_u64() {
                        st.delivered_recent.insert(
                            k.clone(),
                            DeliveredRecord {
                                seq: seq_num,
                                targets: vec!["*".to_string()],
                            },
                        );
                    } else if let Ok(rec) = serde_json::from_value::<DeliveredRecord>(v.clone()) {
                        st.delivered_recent.insert(k.clone(), rec);
                    }
                }
            }
        }
        let dot_wake = DotWakeQueue::new_with_root(dl.data_dir.clone(), dl.control_data_root.clone());
        Self {
            dl,
            dot_wake,
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            internal_token_env,
            ui_token_env,
            push_timeout_ms: if push_timeout_ms == 0 {
                DEFAULT_PUSH_TIMEOUT_MS
            } else {
                push_timeout_ms
            },
            state: Arc::new(Mutex::new(st)),
        }
    }

    fn expected_internal_token(&self) -> String {
        if !self.internal_token_env.is_empty() {
            return self.internal_token_env.clone();
        }
        read_internal_token(&self.dl.control_data_root)
    }

    fn internal_call_state(&self, provided: Option<&str>) -> &'static str {
        let got = provided.unwrap_or("").trim();
        if got.is_empty() {
            return "absent";
        }
        let want = self.expected_internal_token();
        if want.is_empty() {
            return "stale";
        }
        if constant_time_eq(got, &want) {
            "ok"
        } else {
            "stale"
        }
    }

    pub fn is_alive_authorized(&self, opts: &CallOpts) -> bool {
        // Without either configured credential there is no authenticated
        // member identity. Do not accept a tokenless presence claim.
        self.internal_call_state(opts.internal_token.as_deref()) == "ok"
            || self.is_ui_token_ok(opts.ui_token.as_deref())
    }

    fn is_ui_token_ok(&self, provided: Option<&str>) -> bool {
        let got = provided.unwrap_or("").trim();
        !self.ui_token_env.is_empty() && !got.is_empty()
            && constant_time_eq(got, &self.ui_token_env)
    }

    fn is_boss_authorized(&self, opts: &CallOpts) -> bool {
        if self.ui_token_env.is_empty() {
            self.internal_call_state(opts.internal_token.as_deref()) == "ok"
        } else {
            // An explicitly configured UI token is a separate boundary; a
            // valid internal host credential may not substitute for it.
            self.is_ui_token_ok(opts.ui_token.as_deref())
        }
    }

    /// Authorize writes to `/api/usage` and `/api/context` (H11).
    /// Fails closed whenever neither `X-Console-Internal` nor `X-Office-UI` token is configured.
    pub fn is_usage_write_authorized(&self, opts: &CallOpts) -> bool {
        let expected_internal = self.expected_internal_token();
        let has_internal_policy = !expected_internal.is_empty();
        let has_ui_policy = !self.ui_token_env.is_empty();
        if !has_internal_policy && !has_ui_policy {
            return false;
        }
        if has_internal_policy {
            let got = opts.internal_token.as_deref().unwrap_or("").trim();
            if !got.is_empty() && constant_time_eq(got, &expected_internal) {
                return true;
            }
        }
        if has_ui_policy {
            let got = opts.ui_token.as_deref().unwrap_or("").trim();
            if !got.is_empty() && constant_time_eq(got, &self.ui_token_env) {
                return true;
            }
        }
        false
    }

    pub fn attach_alive(&self, member_id: &str) -> u64 {
        let Ok(mut g) = self.state.lock() else {
            eprintln!("[office::bridge] state lock poisoned in attach_alive");
            return 0;
        };
        g.next_conn_id += 1;
        let id = g.next_conn_id;
        g.alive_conns.insert(id, member_id.to_string());
        if !member_id.is_empty() {
            if g.offline_reason.get(member_id).map(String::as_str) == Some("disconnect") {
                g.offline_reason.remove(member_id);
            }
        }
        id
    }

    pub fn detach_alive(&self, conn_id: u64) {
        let Ok(mut g) = self.state.lock() else {
            eprintln!("[office::bridge] state lock poisoned in detach_alive");
            return;
        };
        if let Some(member_id) = g.alive_conns.remove(&conn_id) {
            if !member_id.is_empty()
                && !g.alive_conns.values().any(|m| m == &member_id)
            {
                g.presence.insert(member_id.clone(), "offline".to_string());
                g.offline_reason.insert(member_id, "heartbeat".to_string());
            }
        }
    }

    fn is_connected(&self, member_id: &str) -> bool {
        let Ok(g) = self.state.lock() else {
            eprintln!("[office::bridge] state lock poisoned in is_connected");
            return false;
        };
        g.alive_conns.values().any(|m| m == member_id)
    }

    pub fn is_online(&self, member_id: &str) -> bool {
        let Ok(g) = self.state.lock() else {
            eprintln!("[office::bridge] state lock poisoned in is_online");
            return false;
        };
        if g.offline_reason.get(member_id).map(String::as_str) == Some("kick")
            || g.offline_reason.get(member_id).map(String::as_str) == Some("disconnect")
        {
            return false;
        }
        if g.presence.get(member_id).map(String::as_str) == Some("online") {
            return true;
        }
        if let Some(&last_ms) = g.mcp_activity.get(member_id) {
            let now = Utc::now().timestamp_millis();
            if now - last_ms <= g.mcp_alive_ms {
                return true;
            }
        }
        false
    }

    pub fn all_known_members(&self) -> BTreeSet<String> {
        let mut set = BTreeSet::new();
        set.insert("boss".to_string());
        set.insert("system".to_string());
        for k in self.dl.load_members().keys() {
            set.insert(k.clone());
        }
        let store = ControlStore::new(&self.dl.control_data_root);
        for k in store.load_agents().keys() {
            set.insert(k.clone());
        }
        set
    }

    /// Persist under `"delivered"` matching Node.js `backend/office/bridge.js:233`.
    fn save_bridge_state(&self) {
        let Ok(recent) = self.state.lock().map(|g| g.delivered_recent.clone()) else {
            eprintln!("[office::bridge] state lock poisoned in save_bridge_state");
            return;
        };
        let _ = write_json_atomic(
            &self.dl.state_file(),
            &json!({
                "savedAt": Utc::now().to_rfc3339(),
                "delivered": recent,
            }),
        );
    }

    pub fn plan_wake_for(&self, msg: &Value) -> crate::wake::WakePlan {
        let members: Vec<String> = self.all_known_members().into_iter().collect();
        let recent = self.state.lock().map(|g| g.delivered_recent.clone()).unwrap_or_default();
        plan_wake(msg, &members, &recent)
    }

    pub async fn deliver(&self, msg: &Value) -> Value {
        let plan = self.plan_wake_for(msg);
        let mut delivered = Vec::new();
        let mut silent = Vec::new();
        let mut skipped = Vec::new();

        for v in &plan.verdicts {
            if !v.wake {
                skipped.push(json!({
                    "targetId": v.target_id,
                    "reason": v.reason.clone().unwrap_or_default(),
                }));
            }
        }
        if plan.gate != WakeGate::Proceed {
            return json!({
                "delivered": delivered,
                "silent": silent,
                "skipped": skipped,
            });
        }

        let source = msg.get("source").and_then(|v| v.as_str()).unwrap_or("");
        let id = msg.get("id").and_then(|v| v.as_str()).unwrap_or("");
        let seq = msg.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
        let event_id = format!("{source}:{id}");
        let mut woke = Vec::new();

        // ⚠️⚠️ 2026-12-06 修（复审发现，阻断 B8：并发去重在 `await` 之后）。
        //
        //    原实现：`plan_wake` 读防重表判"该叫谁" → 逐个 `await deliver_to_target` →
        //    **全部结束后**才把 `woke` 写回防重表。
        //    于是 6 个并发调用会**同时通过** plan_wake 的检查（那时谁都没叫成），
        //    然后各推一次。实测：6 个并发同一信封，插件被推 **6 次**。
        //
        //    旧 Node 版没有这个问题 —— 它单线程，`deliver` 一口气跑到尾，中间没有别的调用插进来。
        //    Rust 把这段搬进 async 之后，"检查"和"写入"之间隔着 `await`，
        //    并发第二个必然看到"还没叫过"。
        //
        //    ⇒ 改成**先占位、再投递**：
        //      · 在第一个 `await` **之前**，同步地把"这些目标即将被叫"写进防重表；
        //      · 投递失败的目标要**回滚**（旧口径：没叫成的允许重发补投），
        //        否则一次网络抖动就把该目标永久拉黑。
        //
        //    ⚠️ 占位必须发生在锁内、且立刻落盘（`save_bridge_state`），因为
        //       "另一个并发调用"可能在别的任务里、也可能在别的进程里。
        let mut placeholder_targets: Vec<String> = Vec::new();
        if let Some(key) = &plan.key {
            let plan_targets: Vec<String> = plan
                .targets
                .iter()
                .filter(|t| {
                    plan.verdicts
                        .iter()
                        .find(|v| &v.target_id == *t)
                        .map(|v| v.wake)
                        .unwrap_or(false)
                })
                .cloned()
                .collect();
            let Ok(mut g) = self.state.lock() else {
                eprintln!("[office::bridge] state lock poisoned in deliver placeholder");
                return json!({
                    "delivered": delivered,
                    "silent": silent,
                    "skipped": skipped,
                    "error": "bridge-lock-poisoned",
                });
            };
            let entry = g.delivered_recent.entry(key.clone()).or_insert(DeliveredRecord {
                seq,
                targets: Vec::new(),
            });
            entry.seq = seq;
            for t in &plan_targets {
                if !entry.targets.contains(t) {
                    entry.targets.push(t.clone());
                    placeholder_targets.push(t.clone());
                }
            }
            drop(g);
            self.save_bridge_state();   // 先落盘：并发那一侧才会看到占位
        }

        for target_id in &plan.targets {
            let should_wake = plan
                .verdicts
                .iter()
                .find(|v| &v.target_id == target_id)
                .map(|v| v.wake)
                .unwrap_or(false);
            if !should_wake {
                continue;
            }
            // 占位阶段没拿到（说明别的调用先占了）⇒ 这一轮不应该再叫
            if !placeholder_targets.iter().any(|t| t == target_id) {
                skipped.push(json!({
                    "targetId": target_id,
                    "reason": "这个目标已经叫醒过（按目标防重）",
                }));
                continue;
            }
            let mem_session = self.state.lock().ok().and_then(|g| g.sessions.get(target_id).cloned());
            let internal_token = self.expected_internal_token();
            let outcome = deliver_to_target(
                &self.client,
                &self.dl,
                &self.dot_wake,
                msg,
                target_id,
                &event_id,
                mem_session.as_deref(),
                self.push_timeout_ms,
                &internal_token,
            )
            .await;
            match outcome {
                // `via` 是 2026-12-13 下沉投递器时新增的（直写队列 / HTTP 插件），
                // 办公室的回执形状不变 —— `delivered[]` 里的字段由投递器给，这里原样搬。
                DeliverTargetOutcome::Woke { delivered: d, .. } => {
                    delivered.push(d);
                    woke.push(target_id.clone());
                }
                DeliverTargetOutcome::Silent { silent: s } => {
                    silent.push(s);
                }
            }
        }

        // 回滚：没叫成的目标把占位撤掉，让它下次还能补投（旧口径「失败允许重发」）
        if let Some(key) = &plan.key {
            let failed: Vec<String> = placeholder_targets
                .iter()
                .filter(|t| !woke.iter().any(|w| w == *t))
                .cloned()
                .collect();
            if !failed.is_empty() {
                let Ok(mut g) = self.state.lock() else {
                    eprintln!("[office::bridge] state lock poisoned in deliver rollback");
                    return json!({
                        "delivered": delivered,
                        "silent": silent,
                        "skipped": skipped,
                        "error": "bridge-lock-poisoned",
                    });
                };
                if let Some(entry) = g.delivered_recent.get_mut(key) {
                    entry.targets.retain(|t| !failed.contains(t));
                }
                drop(g);
            }
            self.save_bridge_state();
        }

        json!({
            "delivered": delivered,
            "silent": silent,
            "skipped": skipped,
        })
    }

    fn system_append(&self, partial_type: &str, to: Vec<String>, inreplyto: Option<&str>, data: Value) -> Value {
        let sys_seq = {
            let Ok(mut g) = self.state.lock() else {
                eprintln!("[office::bridge] state lock poisoned in system_append");
                return json!({ "error": "bridge-lock-poisoned" });
            };
            g.sys_seq += 1;
            g.sys_seq
        };
        let task_tag = data
            .get("task")
            .and_then(|v| v.as_str())
            .unwrap_or("x");
        let now = Utc::now().to_rfc3339();
        let mut env = json!({
            "id": format!("sys-{partial_type}-{task_tag}-{}-{sys_seq}", Utc::now().timestamp_millis()),
            "source": "system",
            "specversion": "1.0",
            "type": partial_type,
            "to": to,
            "time": now,
            "data": data,
        });
        if let Some(ir) = inreplyto {
            if let Some(obj) = env.as_object_mut() {
                obj.insert("inreplyto".to_string(), json!(ir));
            }
        }
        if let Ok(saved) = self.dl.append_message(env.clone()) {
            apply_task_side_effects(&self.dl, &saved);
            saved
        } else {
            env
        }
    }

    fn handle_boss_deliver(&self, msg: &Value) {
        let Some(sub_id) = msg.get("data").and_then(|d| d.get("task")).and_then(|v| v.as_str()) else {
            return;
        };
        let Some(pos) = sub_id.rfind('-') else {
            return;
        };
        let main_id = &sub_id[..pos];
        if self.dl.get_task(main_id).is_none() {
            return;
        }
        let exec = msg.get("source").and_then(|v| v.as_str()).unwrap_or("");
        let where_path = msg
            .get("data")
            .and_then(|d| d.get("where"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let has_explicit_where = where_path.is_some();
        let mut placed = false;
        let mut place_err: Option<String> = None;
        if let Some(src) = where_path {
            let src_p = std::path::Path::new(src);
            if src_p.exists() || std::fs::symlink_metadata(src_p).is_ok() {
                match self.dl.deliver_into_inbox(src_p, main_id) {
                    Ok(()) => placed = true,
                    Err(e) => place_err = Some(e.to_string()),
                }
            } else {
                place_err = Some(format!("源路径不存在：{src}"));
            }
        }
        let msg_id = msg.get("id").and_then(|v| v.as_str());
        self.system_append(
            "task.ack",
            vec![exec.to_string()],
            msg_id,
            json!({ "task": sub_id, "note": "收到了" }),
        );
        let lbl = address_label(&self.dl.control_data_root);
        // 显式指定了 where 但校验或复制失败：只记收件回执，**绝不**标 done 或误关主任务，保留可重试状态。
        if has_explicit_where && !placed {
            let err_note = format!(
                "系统自动判：交付校验/复制失败，任务保持进行中请修正 where 后重试（目标：{}；原因：{}）",
                where_path.unwrap_or(""),
                place_err.as_deref().unwrap_or("未知错误")
            );
            self.system_append(
                "task.status",
                vec![exec.to_string()],
                None,
                json!({ "task": sub_id, "state": "working", "note": err_note }),
            );
            return;
        }
        let note = if placed {
            format!("系统自动判：产出已进{lbl}收件目录")
        } else {
            format!("系统自动判：验收通过（无附件交付，未填写 where）")
        };
        self.system_append(
            "task.status",
            vec![exec.to_string()],
            None,
            json!({ "task": sub_id, "state": "done", "note": note }),
        );
        if let Some(t2) = self.dl.get_task(main_id) {
            if !t2.closed
                && t2
                    .subtasks
                    .iter()
                    .all(|s| s.state == "done" || s.state == "cancelled")
            {
                if let Err(e) = self.dl.close_task(main_id) {
                    eprintln!("[office] close_task 失败 ({main_id}): {e}");
                }
            }
        }
    }

    pub fn get_state(&self) -> Value {
        let Ok(g) = self.state.lock() else {
            return json!({
                "error": "bridge-lock-poisoned",
                "dotWake": self.dot_wake.get_status(),
            });
        };
        json!({
            "debug": g.debug_bypass,
            "aliveConnections": g.alive_conns.len(),
            "mcpAliveMs": g.mcp_alive_ms,
            "internalCalls": g.internal_calls,
            "staleCalls": g.stale_calls,
            "dotWake": self.dot_wake.get_status(),
        })
    }

    pub fn list_tools(&self) -> Vec<Value> {
        let obj = |props: Value, req: &[&str]| {
            json!({
                "type": "object",
                "properties": props,
                "required": req,
            })
        };
        let empty = || obj(json!({}), &[]);
        let specs: Vec<(&str, &str, Value)> = vec![
            ("heartbeat", "续命心跳（只更新时间戳不叫模型）", obj(json!({
                "memberId": { "type": "string", "description": "可选：成员 id（通常由外层 memberId 决定）" }
            }), &[])),
            ("register", "报到并更新成员卡与在线态", obj(json!({
                "host": { "type": "string", "description": "可选：宿主端点 host:port" },
                "sessionId": { "type": "string", "description": "可选：当前会话 id" }
            }), &[])),
            ("set_mcp_alive_ms", "设置 MCP 活动判在线的超时窗口（毫秒）", obj(json!({
                "ms": { "type": "integer", "minimum": 100, "description": "在线超时毫秒数（仅 boss）" },
                "mcpAliveMs": { "type": "integer", "minimum": 100, "description": "ms 的兼容别名" }
            }), &[])),
            ("open_account", "只发/更新成员卡（不伪造在线状态）", obj(json!({
                "nick": { "type": "string", "description": "可选：显示昵称" },
                "model": { "type": "string", "description": "可选：模型名" },
                "host": { "type": "string", "description": "可选：宿主端点 host:port" }
            }), &[])),
            ("presence", "切换在线/离线状态", obj(json!({
                "state": { "type": "string", "enum": ["online", "offline"], "description": "目标状态，默认 online" },
                "presence": { "type": "string", "enum": ["online", "offline"], "description": "state 的兼容别名" }
            }), &[])),
            ("get_member", "查单个成员卡与状态", obj(json!({
                "memberId": { "type": "string", "description": "可选：要查的成员 id，缺省为调用者本人" }
            }), &[])),
            ("list_members", "默认列全员与在线、忙闲状态。wakeMethods 表示配置的唤醒方式（plugin/email），不代表已送达", obj(json!({
                "availableOnly": { "type": "boolean", "default": false, "description": "仅列在线且空闲的成员" },
                "byMemberId": { "type": "string", "description": "可选：排除指定派发者" }
            }), &[])),
            ("next_task_id", "生成下一个主任务 id", empty()),
            ("send_message", "发送一条信封消息（入账＋定向唤醒）", obj(json!({
                "envelope": {
                    "type": "object",
                    "description": "完整信封对象（source 必须与调用者一致）",
                    "properties": {
                        "id": { "type": "string", "description": "全局唯一消息 id" },
                        "source": { "type": "string", "description": "发送者成员 id" },
                        "specversion": { "type": "string", "enum": ["1.0"], "description": "协议版本，固定 1.0" },
                        "type": { "type": "string", "description": "消息类型，如 chat.message / task.assign / task.deliver / task.ack / task.status" },
                        "to": { "type": "array", "items": { "type": "string" }, "description": "收件人 id 数组（或 [\"@all\"]）" },
                        "time": { "type": "string", "description": "可选：RFC3339 时间戳" },
                        "inreplyto": { "type": "string", "description": "可选：回复的原消息 id" },
                        "data": { "type": "object", "description": "消息载荷（如 chat.message 为 {text}）" }
                    },
                    "required": ["id", "source", "specversion", "type", "to", "data"]
                }
            }), &["envelope"])),
            ("reassign", "将子任务改派给另一成员", obj(json!({
                "task": { "type": "string", "description": "子任务 id" },
                "to": { "type": "string", "description": "新执行者成员 id" }
            }), &["task", "to"])),
            ("refuse", "拒绝/标记子任务无法完成", obj(json!({
                "task": { "type": "string", "description": "子任务 id" },
                "reason": { "type": "string", "description": "可选：拒绝原因" }
            }), &["task"])),
            ("over", "收口一个全部子任务已达终态的主任务", obj(json!({
                "task": { "type": "string", "description": "主任务 id" }
            }), &["task"])),
            ("ack_refuse_dead", "确认无活人可接的拒绝", obj(json!({
                "task": { "type": "string", "description": "子任务 id（仅 boss）" },
                "subId": { "type": "string", "description": "task 的兼容别名" }
            }), &[])),
            ("kick_member", "踢成员下线", obj(json!({
                "memberId": { "type": "string", "description": "目标成员 id（仅 boss）" },
                "target": { "type": "string", "description": "memberId 的兼容别名" }
            }), &[])),
            ("call_online", "呼叫成员上线", obj(json!({
                "memberId": { "type": "string", "description": "目标成员 id（仅 boss）" },
                "target": { "type": "string", "description": "memberId 的兼容别名" }
            }), &[])),
            ("set_busy", "设置成员忙闲状态", obj(json!({
                "memberId": { "type": "string", "description": "可选：目标成员 id（改他人仅限 boss）" },
                "target": { "type": "string", "description": "memberId 的兼容别名" },
                "busy": { "type": "boolean", "description": "true=忙碌，false=空闲" }
            }), &[])),
            ("set_debug", "开关调试绕过模式", obj(json!({
                "on": { "type": "boolean", "description": "是否开启调试绕过（仅 boss）" },
                "debug": { "type": "boolean", "description": "on 的兼容别名" },
                "enabled": { "type": "boolean", "description": "on 的兼容别名" }
            }), &[])),
            ("address", "读取或修改对用户的称呼（address.json）", obj(json!({
                "term": { "type": "string", "description": "可选：新称呼（1~16 字，修改仅限 boss；不传为读取）" }
            }), &[])),
            ("get_members", "列全部成员卡（含在线/忙闲/控制面身份）", empty()),
            ("connect_member", "登记或断开成员连接状态", obj(json!({
                "memberId": { "type": "string", "description": "可选：目标成员 id（改他人仅限 boss）" },
                "target": { "type": "string", "description": "memberId 的兼容别名" },
                "connected": { "type": "boolean", "description": "true=连接，false=断开（默认 true）" }
            }), &[])),
            ("read_messages", "按精确 seq/msgId 或范围 afterSeq/limit/member/date 读取消息账本", obj(json!({
                "seq": { "type": "integer", "minimum": 1, "description": "精确查单条：按消息序号匹配（未命中返回空，不回退近期消息）" },
                "msgId": { "type": "string", "description": "精确查单条：按消息 id 匹配；与 seq 同传时必须指向同一条消息" },
                "afterSeq": { "type": "integer", "minimum": 0, "description": "范围增量拉取：只返回 seq > afterSeq 的消息（不是精确单条查询）" },
                "sinceSeq": { "type": "integer", "minimum": 0, "description": "afterSeq 的兼容别名" },
                "limit": { "type": "integer", "minimum": 1, "description": "范围查询时最多返回末尾条数（缺省 200）" },
                "member": { "type": "string", "description": "范围查询时按发送者或收件人过滤" },
                "date": { "type": "string", "description": "范围查询时按天过滤（YYYYMMDD）" }
            }), &[])),
            ("list_tasks", "列出任务板", empty()),
            ("read_log", "读取事件日志", obj(json!({
                "date": { "type": "string", "description": "可选：日期 YYYYMMDD，缺省今天" }
            }), &[])),
            ("my_dirs", "我的产出目录：返回我今天的产出目录绝对路径（目录自动建好，直接拿去写文件）", empty()),
            ("pending_alerts", "待处理提示：判挂（等用户点\"我知道了\"）＋ 今天超时告知", empty()),
            ("read_alerts", "读告警历史（按天；缺省今天）", obj(json!({
                "date": { "type": "string", "description": "可选：日期 YYYYMMDD，缺省今天" }
            }), &[])),
            ("inbox_path", "返回收件目录路径", empty()),
            ("set_my_folder", "设置成员产出目录", obj(json!({
                "folder": { "type": "string", "description": "产出目录绝对路径" }
            }), &["folder"])),
            ("open_folder", "返回目录路径（服务端不弹窗）", obj(json!({
                "path": { "type": "string", "description": "可选：目录路径" }
            }), &[])),
            ("pick_folder", "目录选择占位接口", empty()),
        ];
        specs
            .into_iter()
            .map(|(name, desc, schema)| {
                json!({
                    "name": name,
                    "description": desc,
                    "inputSchema": schema
                })
            })
            .collect()
    }

    fn require_boss(member_id: &str, tool: &str) -> Option<Value> {
        if member_id == "boss" {
            None
        } else {
            Some(json!({
                "ok": false,
                "code": "forbidden",
                "error": format!("权限不足：{tool} 仅限 boss 调用（当前调用者：{member_id}）"),
                "notify": "该管理操作仅限管理员",
            }))
        }
    }

    pub async fn invoke_tool(
        &self,
        member_id: &str,
        tool: &str,
        args: &Value,
        opts: &CallOpts,
    ) -> Result<Value, InvokeError> {
        if !args.is_object() {
            return Ok(json!({ "ok": false, "error": "args 必须是对象", "notify": "参数必须是对象" }));
        }

        if member_id == "boss" && !self.is_boss_authorized(opts) {
            return Ok(json!({
                "ok": false,
                "error": "这个身份只认界面：boss 的调用要带界面口令（X-Office-UI），这次没带或不对",
                "notify": "该操作仅限界面，请从办公室界面上操作",
            }));
        }

        let istate = self.internal_call_state(opts.internal_token.as_deref());
        match istate {
            "ok" => {
                let Ok(mut g) = self.state.lock() else {
                    return Err(InvokeError::StaleInternalToken(json!({
                        "ok": false,
                        "code": "bridge-lock-poisoned",
                        "error": "办公室内部状态锁异常",
                        "httpStatus": 500,
                    })));
                };
                g.internal_calls += 1;
                g.mcp_activity
                    .insert(member_id.to_string(), Utc::now().timestamp_millis());
            }
            "stale" => {
                if let Ok(mut g) = self.state.lock() { g.stale_calls += 1; }
                return Err(InvokeError::StaleInternalToken(json!({
                    "ok": false,
                    "code": "stale-internal-token",
                    "error": "内部凭条对不上：控制面可能重启过、换了新凭条。请重新读取 control/internal.token。",
                    "notify": "内部凭条失效（重新读取凭条即可）",
                    "httpStatus": 401,
                })));
            }
            _ => {
                let Ok(debug_on) = self.state.lock().map(|g| g.debug_bypass) else {
                    return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                };
                if member_id != "boss" && !debug_on && !self.is_connected(member_id) {
                    return Ok(json!({
                        "ok": false,
                        "error": format!(
                            "没经控制面，也没挂接入连接：{member_id} 这个调用既没带内部凭条，也没有 /api/alive 连接。agent 走统一 MCP 时凭条由控制面签发（control/internal.token）；老办公室插件走挂流那条路。两种都不是 ⇒ 拒。"
                        ),
                        "notify": "该成员既没经控制面、也没挂接入连接",
                    }));
                }
            }
        }

        let res = match tool {
            "heartbeat" => {
                let Ok(mut g) = self.state.lock() else {
                    return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                };
                g.mcp_activity
                    .insert(member_id.to_string(), Utc::now().timestamp_millis());
                json!({ "ok": true, "data": { "memberId": member_id, "at": Utc::now().to_rfc3339() } })
            }
            "set_mcp_alive_ms" => {
                if let Some(deny) = Self::require_boss(member_id, tool) {
                    return Ok(deny);
                }
                let ms = args
                    .get("ms")
                    .or_else(|| args.get("mcpAliveMs"))
                    .and_then(|v| v.as_i64())
                    .unwrap_or(15 * 60 * 1000)
                    .max(100);
                let Ok(mut g) = self.state.lock() else {
                    return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                };
                g.mcp_alive_ms = ms;
                json!({ "ok": true, "data": { "mcpAliveMs": ms } })
            }
            "open_account" => {
                let id = member_id.to_string();
                // ⚠️ 2026-12-06：读—改—写 收进 `update_members`（文件锁内），
                //    否则两个并发开户各写一份整册，后写的把前一个成员抹掉。
                let card = self
                    .dl
                    .update_members(|map| {
                        let prev = map.get(&id).cloned();
                        let now = Utc::now().to_rfc3339();
                        let host_arg = args.get("host").and_then(|v| v.as_str()).unwrap_or("");
                        let card = MemberCard {
                    id: id.clone(),
                    name: args
                        .get("nick")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .unwrap_or_else(|| prev.as_ref().map(|p| p.name.clone()).unwrap_or_else(|| id.clone())),
                    nick: args
                        .get("nick")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .unwrap_or_else(|| prev.as_ref().map(|p| p.nick.clone()).unwrap_or_default()),
                    model: args
                        .get("model")
                        .and_then(|v| v.as_str())
                        .map(String::from)
                        .unwrap_or_else(|| prev.as_ref().map(|p| p.model.clone()).unwrap_or_default()),
                    host: if !host_arg.is_empty() {
                        host_arg.to_string()
                    } else {
                        prev.as_ref().map(|p| p.host.clone()).unwrap_or_default()
                    },
                    host_at: if !host_arg.is_empty() {
                        now.clone()
                    } else {
                        prev.as_ref().map(|p| p.host_at.clone()).unwrap_or_default()
                    },
                    host_name: prev.as_ref().map(|p| p.host_name.clone()).unwrap_or_default(),
                    joined_at: prev
                        .as_ref()
                        .map(|p| p.joined_at.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or(now),
                    folder: prev.as_ref().map(|p| p.folder.clone()).unwrap_or_default(),
                };
                        map.insert(id, card.clone());
                        card
                    });
                match card {
                    Ok(card) => json!({ "ok": true, "data": { "card": card } }),
                    Err(e) => json!({ "ok": false, "error": format!("保存成员册失败: {e}"), "notify": "开户落盘失败" }),
                }
            }
            "register" => {
                let store = ControlStore::new(&self.dl.control_data_root);
                let ctrl_agent = store.get_agent(member_id);
                let now = Utc::now().to_rfc3339();
                let host_arg = args.get("host").and_then(|v| v.as_str()).unwrap_or("");
                let card = match self.dl.update_members(|map| {
                    let prev = map.get(member_id).cloned();
                    let card = MemberCard {
                        id: member_id.to_string(),
                        name: ctrl_agent
                            .as_ref()
                            .map(|a| if a.nick.is_empty() { a.id.clone() } else { a.nick.clone() })
                            .unwrap_or_else(|| prev.as_ref().map(|p| p.name.clone()).unwrap_or_default()),
                        nick: ctrl_agent
                            .as_ref()
                            .map(|a| a.nick.clone())
                            .unwrap_or_else(|| prev.as_ref().map(|p| p.nick.clone()).unwrap_or_default()),
                        model: ctrl_agent
                            .as_ref()
                            .map(|a| a.model.clone())
                            .unwrap_or_else(|| prev.as_ref().map(|p| p.model.clone()).unwrap_or_default()),
                        host: if !host_arg.is_empty() {
                            host_arg.to_string()
                        } else {
                            prev.as_ref().map(|p| p.host.clone()).unwrap_or_default()
                        },
                        host_at: if !host_arg.is_empty() {
                            now.clone()
                        } else {
                            prev.as_ref().map(|p| p.host_at.clone()).unwrap_or_default()
                        },
                        host_name: ctrl_agent
                            .as_ref()
                            .map(|a| a.host_name.clone())
                            .unwrap_or_default(),
                        joined_at: prev
                            .as_ref()
                            .map(|p| p.joined_at.clone())
                            .filter(|s| !s.is_empty())
                            .unwrap_or(now),
                        folder: prev.as_ref().map(|p| p.folder.clone()).unwrap_or_default(),
                    };
                    map.insert(member_id.to_string(), card.clone());
                    card
                }) {
                    Ok(card) => card,
                    Err(e) => {
                        return Ok(json!({
                            "ok": false,
                            "error": format!("保存成员册失败: {e}"),
                            "notify": "注册落盘失败",
                        }));
                    }
                };
                if let Some(sid) = args.get("sessionId").and_then(|v| v.as_str()) {
                    if !sid.is_empty() {
                        if let Ok(mut g) = self.state.lock() {
                            g.sessions.insert(member_id.to_string(), sid.to_string());
                        } else {
                            return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                        }
                    }
                }
                {
                    let Ok(mut g) = self.state.lock() else {
                        return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                    };
                    g.presence.insert(member_id.to_string(), "online".to_string());
                    g.offline_reason.remove(member_id);
                }
                json!({ "ok": true, "data": { "card": card } })
            }
            "presence" => {
                let want = args.get("state").or_else(|| args.get("presence")).and_then(|v| v.as_str()).unwrap_or("online");
                let Ok(mut g) = self.state.lock() else {
                    return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                };
                if want == "online" {
                    if g.offline_reason.get(member_id).map(String::as_str) == Some("disconnect") {
                        return Ok(json!({ "ok": false, "error": "该成员已被断开连接，需先重新连接再上线", "notify": "请先重新连接" }));
                    }
                    g.presence.insert(member_id.to_string(), "online".to_string());
                    g.offline_reason.remove(member_id);
                } else {
                    g.presence.insert(member_id.to_string(), "offline".to_string());
                    g.offline_reason.insert(member_id.to_string(), "manual".to_string());
                }
                json!({ "ok": true, "data": { "memberId": member_id, "presence": want } })
            }
            "get_members" | "list_members" => {
                let compact = tool == "list_members";
                if compact && args.get("availableOnly").is_some_and(|v| !v.is_boolean()) {
                    return Ok(json!({"ok": false, "error": "availableOnly 必须是布尔值"}));
                }
                let available_only = compact && args["availableOnly"] == true;
                let exclude = args.get("byMemberId").and_then(Value::as_str).unwrap_or("");
                let wake = self.dot_wake.get_status();
                let email: BTreeSet<&str> = wake["targets"].as_array().into_iter().flatten()
                    .filter(|t| wake["enabled"] == true && t["configured"] == true)
                    .filter_map(|t| t["id"].as_str()).collect();
                let cards = self.dl.load_members();
                let store = ControlStore::new(&self.dl.control_data_root);
                let ctrl_agents = store.load_agents();
                // 2026-12-21 审查 L2：busy 快照一次读出，循环内不再逐个成员加锁。
                let busy_map: BTreeMap<String, bool> = {
                    let Ok(g) = self.state.lock() else {
                        return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                    };
                    g.busy.clone()
                };
                let mut ids: BTreeSet<String> = BTreeSet::new();
                for k in cards.keys() {
                    ids.insert(k.clone());
                }
                for k in ctrl_agents.keys() {
                    ids.insert(k.clone());
                }
                let list: Vec<Value> = ids
                    .into_iter()
                    .filter_map(|id| {
                        let c = cards.get(&id);
                        let a = ctrl_agents.get(&id);
                        let online = self.is_online(&id);
                        let busy = busy_map.get(&id).copied().unwrap_or(false);
                        if (compact && id == exclude) || (available_only && (!online || busy)) {
                            return None;
                        }
                        let mut methods = Vec::new();
                        if crate::codex_dot::registered(&self.dl.control_data_root, &id) {
                            methods.push("codex-dot");
                        }
                        if !crate::wake::pick_host(&self.dl, &id).0.is_empty() {
                            methods.push("plugin");
                        }
                        if email.contains(id.as_str()) {
                            methods.push("email");
                        }
                        if compact {
                            return Some(json!({"id": id, "online": online, "busy": busy, "wakeMethods": methods}));
                        }
                        Some(json!({
                            "wakeMethods": methods,
                            "id": id,
                            "name": a.map(|x| if x.nick.is_empty() { x.id.as_str() } else { x.nick.as_str() }).or_else(|| c.map(|x| x.name.as_str())).unwrap_or(&id),
                            "nick": a.map(|x| x.nick.as_str()).or_else(|| c.map(|x| x.nick.as_str())).unwrap_or(""),
                            "model": a.map(|x| x.model.as_str()).or_else(|| c.map(|x| x.model.as_str())).unwrap_or(""),
                            "host": c.map(|x| x.host.as_str()).unwrap_or(""),
                            "online": online,
                            "busy": busy,
                            "connected": self.is_connected(&id),
                        }))
                    })
                    .collect();
                json!({ "ok": true, "data": { "members": list } })
            }
            "get_member" => {
                let target = args.get("memberId").and_then(|v| v.as_str()).unwrap_or(member_id);
                let cards = self.dl.load_members();
                let store = ControlStore::new(&self.dl.control_data_root);
                let a = store.get_agent(target);
                let c = cards.get(target);
                if a.is_none() && c.is_none() {
                    json!({ "ok": false, "error": format!("成员不存在：{target}"), "notify": "成员不存在" })
                } else {
                    json!({
                        "ok": true,
                        "data": {
                            "id": target,
                            "nick": a.as_ref().map(|x| x.nick.as_str()).or_else(|| c.map(|x| x.nick.as_str())).unwrap_or(""),
                            "model": a.as_ref().map(|x| x.model.as_str()).or_else(|| c.map(|x| x.model.as_str())).unwrap_or(""),
                            "online": self.is_online(target),
                            "busy": self.state.lock().ok().and_then(|g| g.busy.get(target).copied()).unwrap_or(false),
                        }
                    })
                }
            }
            "next_task_id" => {
                json!({ "ok": true, "data": { "taskId": self.dl.next_task_id() } })
            }
            "send_message" => {
                let Some(mut env) = args.get("envelope").cloned() else {
                    return Ok(json!({ "ok": false, "error": "缺 envelope", "notify": "缺少消息信封" }));
                };
                if let Some(arr) = env.get_mut("to").and_then(|v| v.as_array_mut()) {
                    for item in arr.iter_mut() {
                        if item.as_str() == Some("all") {
                            *item = Value::String(crate::envelope::ALL.to_string());
                        }
                    }
                }
                // Strict identity match (matching Node.js bridge.js:1656-1657):
                // Do NOT silently overwrite `envelope.source`; reject mismatches!
                let env_src = env.get("source").and_then(|v| v.as_str()).unwrap_or("");
                if member_id != "system" && env_src != member_id {
                    return Ok(json!({
                        "ok": false,
                        "error": format!("消息 source（{env_src}）必须等于调用者（{member_id}）"),
                        "notify": "消息 source 必须等于你自己",
                    }));
                }
                let known = self.all_known_members();
                let appended = match self.dl.append_validated_message(env, &known) {
                    Ok(result) => result,
                    Err(e) => return Ok(json!({"ok": false, "error": format!("消息写入失败：{e}"), "notify": "保存失败"})),
                };
                match appended {
                    Err(ValidateOutcome::Reject { reason, notify }) => {
                        let _ = self.dl.log_event(json!({ "type": "reject", "who": member_id, "why": reason }));
                        json!({ "ok": false, "error": reason, "notify": notify })
                    }
                    Err(ValidateOutcome::Duplicate { seq, existing }) => {
                        let delivery = self.deliver(&existing).await;
                        json!({
                            "ok": true,
                            "duplicate": true,
                            "data": {
                                "seq": seq,
                                "duplicate": true,
                                "delivered": delivery["delivered"],
                                "silent": delivery["silent"],
                                "skipped": delivery["skipped"],
                            }
                        })
                    }
                    Err(ValidateOutcome::Accept) => unreachable!("accepted envelopes are appended under the board lock"),
                    Ok(saved) => {
                        apply_task_side_effects(&self.dl, &saved);
                        if saved.get("type").and_then(|v| v.as_str()) == Some("task.deliver")
                            && saved
                                .get("to")
                                .and_then(|v| v.as_array())
                                .map(|a| a.iter().any(|x| x.as_str() == Some("boss")))
                                .unwrap_or(false)
                        {
                            self.handle_boss_deliver(&saved);
                        }
                        let delivery = self.deliver(&saved).await;
                        json!({
                            "ok": true,
                            "data": {
                                "seq": saved.get("seq").and_then(|v| v.as_u64()).unwrap_or(0),
                                "id": saved.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                                "delivered": delivery["delivered"],
                                "silent": delivery["silent"],
                                "skipped": delivery["skipped"],
                            }
                        })
                    }
                }
            }
            "over" => {
                let main_id = args.get("task").or_else(|| args.get("taskId")).and_then(|v| v.as_str()).unwrap_or("");
                match check_over(&self.dl, main_id, member_id) {
                    Ok(_) => match self.dl.close_task(main_id) {
                        Ok(_) => json!({ "ok": true, "data": { "task": main_id, "closed": true } }),
                        Err(e) => json!({ "ok": false, "error": format!("关闭主任务落盘失败: {e}"), "notify": "结案落盘失败" }),
                    },
                    Err(e) => e,
                }
            }
            "refuse" => {
                let sub_id = args.get("task").and_then(|v| v.as_str()).unwrap_or("");
                let reason = args.get("reason").and_then(|v| v.as_str()).unwrap_or("无法完成");
                if sub_id.is_empty() {
                    json!({ "ok": false, "error": "缺 task", "notify": "缺少子任务 id" })
                } else {
                    match self.dl.set_subtask_state(sub_id, "blocked", Some(reason)) {
                        Ok(_) => json!({ "ok": true, "data": { "task": sub_id, "state": "blocked", "reason": reason } }),
                        Err(e) => json!({ "ok": false, "error": format!("更新子任务状态失败: {e}"), "notify": "拒收状态落盘失败" }),
                    }
                }
            }
            "reassign" => {
                let sub_id = args.get("task").and_then(|v| v.as_str()).unwrap_or("");
                let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("");
                if sub_id.is_empty() || to.is_empty() {
                    return Ok(json!({ "ok": false, "error": "task 与 to 必填", "notify": "参数不完整" }));
                }
                let now = Utc::now().to_rfc3339();
                enum ReassignStep {
                    Early(Value),
                    Reassigned { main_id: String, new_sub_id: String, old_desc: String },
                }
                let step = match self.dl.update_tasks(|tasks| {
                    let mut hit: Option<(usize, usize, String, Vec<String>, String)> = None;
                    for (ti, t) in tasks.iter().enumerate() {
                        for (si, st) in t.subtasks.iter().enumerate() {
                            if st.id == sub_id {
                                let assigner = t.assigner.clone();
                                hit = Some((ti, si, assigner, st.tried.clone(), st.state.clone()));
                            }
                        }
                    }
                    let Some((ti, si, assigner, tried, state)) = hit else {
                        return (false, ReassignStep::Early(json!({ "ok": false, "error": format!("子任务不存在: {sub_id}"), "notify": format!("子任务不存在: {sub_id}") })));
                    };
                    if state == "done" {
                        let why = format!("done 的子任务不重发（重派只补没完成的那份）: {sub_id}");
                        return (false, ReassignStep::Early(json!({ "ok": false, "error": why, "notify": why })));
                    }
                    if tried.contains(&to.to_string()) {
                        let why = format!("重派必须换人：{to} 已经试过（{}），已拒收", tried.join(","));
                        return (false, ReassignStep::Early(json!({ "ok": false, "error": why, "notify": why })));
                    }
                    if !assigner.is_empty() && member_id != assigner {
                        let why = format!("换人重派只能由派发者发起（{sub_id} 不是 {assigner} 派的那批，是 {member_id} 在调），已拒收");
                        return (false, ReassignStep::Early(json!({ "ok": false, "error": why, "notify": why })));
                    }
                    if to == assigner && !assigner.is_empty() {
                        return (false, ReassignStep::Early(json!({
                            "ok": true,
                            "data": { "selfDo": true, "reason": "无人可换，派发者自己干（服务端之外）", "assigner": assigner }
                        })));
                    }
                    let busy = tasks.iter().any(|t| {
                        t.subtasks.iter().any(|s| s.to == to && s.state == "delivered")
                    });
                    if busy {
                        let why = format!("重派目标 {to} 手上有「已交付、等验收」的任务，不能派新任务，已拒收");
                        return (false, ReassignStep::Early(json!({ "ok": false, "error": why, "notify": why })));
                    }

                    let main_id = tasks[ti].id.clone();
                    let old_desc = tasks[ti].subtasks[si].desc.clone();
                    let mut max_no = 0u32;
                    for s in &tasks[ti].subtasks {
                        if let Some(rest) = s.id.strip_prefix(&format!("{main_id}-")) {
                            if let Ok(n) = rest.parse::<u32>() {
                                if n > max_no { max_no = n; }
                            }
                        }
                    }
                    let new_sub_id = format!("{main_id}-{}", max_no + 1);
                    {
                        let st = &mut tasks[ti].subtasks[si];
                        if !st.tried.contains(&st.to) {
                            st.tried.push(st.to.clone());
                        }
                        st.tried.push(to.to_string());
                        st.state = "cancelled".to_string();
                        st.updated_at = now.clone();
                    }
                    {
                        let mut newst = tasks[ti].subtasks[si].clone();
                        newst.id = new_sub_id.clone();
                        newst.to = to.to_string();
                        newst.state = "assigned".to_string();
                        newst.updated_at = now.clone();
                        tasks[ti].subtasks.push(newst);
                    }
                    (true, ReassignStep::Reassigned { main_id, new_sub_id, old_desc })
                }) {
                    Ok(s) => s,
                    Err(e) => {
                        return Ok(json!({
                            "ok": false,
                            "error": format!("保存改派任务失败: {e}"),
                            "notify": "改派落盘失败",
                        }));
                    }
                };
                let (main_id, new_sub_id, old_desc) = match step {
                    ReassignStep::Early(resp) => return Ok(resp),
                    ReassignStep::Reassigned { main_id, new_sub_id, old_desc } => (main_id, new_sub_id, old_desc),
                };

                // 派发消息：id **稳定**（`reassign-<旧subId>`），重发不换 id
                let assign_env = json!({
                    "id": format!("reassign-{sub_id}"),
                    "source": member_id,
                    "specversion": "1.0",
                    "type": "task.assign",
                    "to": [to],
                    "time": now,
                    "data": {
                        "task": main_id,
                        "subtasks": [{ "id": new_sub_id, "to": to, "desc": old_desc }],
                        "note": format!("改派子任务 {sub_id} 给 {to}（新件 {new_sub_id}）"),
                    }
                });
                let delivery = if let Ok(saved) = self.dl.append_message(assign_env) {
                    self.deliver(&saved).await
                } else {
                    json!({ "delivered": [], "silent": [], "skipped": [] })
                };
                json!({
                    "ok": true,
                    "data": {
                        "task": sub_id,
                        "newTask": new_sub_id,
                        "to": to,
                        "delivered": delivery["delivered"],
                        "silent": delivery["silent"],
                        "skipped": delivery["skipped"],
                    }
                })
            }
            "ack_refuse_dead" => {
                if let Some(deny) = Self::require_boss(member_id, tool) {
                    return Ok(deny);
                }
                let sub_id = args
                    .get("task")
                    .or_else(|| args.get("subId"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                match self.dl.set_subtask_state(sub_id, "cancelled", Some("无可用执行者，已取消")) {
                    Ok(_) => json!({ "ok": true, "data": { "task": sub_id, "state": "cancelled" } }),
                    Err(e) => json!({ "ok": false, "error": format!("取消子任务落盘失败: {e}"), "notify": "取消落盘失败" }),
                }
            }
            "kick_member" => {
                if let Some(deny) = Self::require_boss(member_id, tool) {
                    return Ok(deny);
                }
                let target = args
                    .get("memberId")
                    .or_else(|| args.get("target"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim();
                if target.is_empty() || target == "boss" {
                    return Ok(json!({
                        "ok": false,
                        "error": format!("非法的踢出目标：{target}"),
                        "notify": "目标成员不合法",
                    }));
                }
                let Ok(mut g) = self.state.lock() else {
                    return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                };
                g.presence.insert(target.to_string(), "offline".to_string());
                g.offline_reason.insert(target.to_string(), "kick".to_string());
                g.mcp_activity.remove(target);
                json!({ "ok": true, "data": { "memberId": target, "kicked": true } })
            }
            "call_online" => {
                if let Some(deny) = Self::require_boss(member_id, tool) {
                    return Ok(deny);
                }
                let target = args
                    .get("memberId")
                    .or_else(|| args.get("target"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                json!({ "ok": true, "data": { "memberId": target, "called": true } })
            }
            "set_busy" => {
                let target = args
                    .get("memberId")
                    .or_else(|| args.get("target"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(member_id);
                if target != member_id {
                    if let Some(deny) = Self::require_boss(member_id, tool) {
                        return Ok(deny);
                    }
                }
                let busy = args.get("busy").and_then(|v| v.as_bool()).unwrap_or(false);
                if let Ok(mut g) = self.state.lock() {
                    g.busy.insert(target.to_string(), busy);
                } else {
                    return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                }
                json!({ "ok": true, "data": { "memberId": target, "busy": busy } })
            }
            "set_debug" => {
                if let Some(deny) = Self::require_boss(member_id, tool) {
                    return Ok(deny);
                }
                let on = args
                    .get("on")
                    .or_else(|| args.get("debug"))
                    .or_else(|| args.get("enabled"))
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if let Ok(mut g) = self.state.lock() {
                    g.debug_bypass = on;
                } else {
                    return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                }
                json!({ "ok": true, "data": { "debug": on } })
            }
            "address" => {
                // ⚠️⚠️ 2026-12-06 修（复审发现，阻断 C4 / 缺陷 D17）：
                //    原来写入是 `self.dl.data_dir.join("address.json")`，
                //    读取是 `address_label(&self.dl.control_data_root)` —— **两个不同目录**。
                //    默认配置下它们恰好相等（`data_dir == <root>/office`），所以平时看不出来；
                //    但 `OFFICE_DATA_DIR` 一旦被单独设置，写入落到 A、读取还是 B
                //    ⇒ 界面显示"改成功了"，实际永远改不过来，属于静默无效。
                //    旧 Node 的 `address.js` 里 `configPath()` 是**单一入口**，读写同一个文件。
                //    ⇒ 这里改成读写都走 `control_data_root/office/address.json`，
                //      与 `console_shared::address::address_label` 的查找顺序一致。
                let addr_file = self.dl.control_data_root.join("office").join("address.json");
                if let Some(term) = args.get("term").and_then(|v| v.as_str()) {
                    if let Some(deny) = Self::require_boss(member_id, tool) {
                        return Ok(deny);
                    }
                    match normalize_term(term) {
                        Some(norm) => {
                            if let Some(parent) = addr_file.parent() {
                                if let Err(e) = std::fs::create_dir_all(parent) {
                                    return Ok(json!({ "ok": false, "error": format!("创建称呼目录失败: {e}"), "notify": "称呼落盘失败" }));
                                }
                            }
                            match write_json_atomic(&addr_file, &json!({ "term": norm })) {
                                Ok(()) => json!({ "ok": true, "data": { "term": norm } }),
                                Err(e) => json!({ "ok": false, "error": format!("保存称呼失败: {e}"), "notify": "称呼落盘失败" }),
                            }
                        }
                        None => json!({ "ok": false, "error": "称呼不合法（1~16 字，不含换行或制表符）", "notify": "称呼不合法" }),
                    }
                } else {
                    json!({ "ok": true, "data": { "term": address_label(&self.dl.control_data_root) } })
                }
            }
            "connect_member" => {
                let target = args
                    .get("memberId")
                    .or_else(|| args.get("target"))
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(member_id);
                if target != member_id {
                    if let Some(deny) = Self::require_boss(member_id, tool) {
                        return Ok(deny);
                    }
                }
                let on = args.get("connected").and_then(|v| v.as_bool()).unwrap_or(true);
                let Ok(mut g) = self.state.lock() else {
                    return Ok(json!({ "ok": false, "code": "bridge-lock-poisoned", "error": "办公室内部状态锁异常" }));
                };
                if on {
                    g.offline_reason.remove(target);
                } else {
                    g.presence.insert(target.to_string(), "offline".to_string());
                    g.offline_reason.insert(target.to_string(), "disconnect".to_string());
                    g.mcp_activity.remove(target);
                }
                json!({ "ok": true, "data": { "memberId": target, "connected": on } })
            }
            "read_messages" => {
                // 2026-12-20（UC-MCP-design-v1）：支持按 seq / msgId 精确查询单条消息。
                // 同传 seq + msgId 时必须指向同一条；未命中绝不回退到近期消息。
                let has_seq = args.get("seq").map(|v| !v.is_null()).unwrap_or(false);
                let has_msg_id = args.get("msgId").map(|v| !v.is_null()).unwrap_or(false);
                if has_seq || has_msg_id {
                    let seq_want = if has_seq {
                        match args.get("seq").and_then(|v| v.as_u64()).filter(|&n| n >= 1) {
                            Some(n) => Some(n),
                            None => {
                                return Ok(json!({
                                    "ok": false,
                                    "code": "bad-args",
                                    "field": "seq",
                                    "error": "seq 必须是大于等于 1 的整数",
                                    "notify": "seq 参数不合法",
                                }));
                            }
                        }
                    } else {
                        None
                    };
                    let msg_id_want = if has_msg_id {
                        match args
                            .get("msgId")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            Some(s) => Some(s.to_string()),
                            None => {
                                return Ok(json!({
                                    "ok": false,
                                    "code": "bad-args",
                                    "field": "msgId",
                                    "error": "msgId 必须是非空字符串",
                                    "notify": "msgId 参数不合法",
                                }));
                            }
                        }
                    } else {
                        None
                    };
                    // 2026-12-21 审查 L8：先流式扫完必要行再提前停（命中即停），不再整账本解析后线性查。
                    let (seq_hit, id_hit) = self.dl.find_message(seq_want, msg_id_want.as_deref());
                    let (items, mismatch) = match (seq_want, msg_id_want.as_deref()) {
                        (Some(_), Some(id)) => {
                            if let Some(m) = seq_hit.as_ref() {
                                if m.get("id").and_then(|v| v.as_str()) == Some(id) {
                                    (vec![m.clone()], false)
                                } else {
                                    (Vec::new(), true)
                                }
                            } else if id_hit.is_some() {
                                (Vec::new(), true)
                            } else {
                                (Vec::new(), false)
                            }
                        }
                        (Some(_), None) => (seq_hit.into_iter().collect(), false),
                        (None, Some(_)) => (id_hit.into_iter().collect(), false),
                        (None, None) => (Vec::new(), false),
                    };
                    let count = items.len();
                    let found = count > 0;
                    let mut data = json!({
                        "count": count,
                        "messages": items,
                        "found": found,
                        "exact": true,
                    });
                    if mismatch {
                        data["mismatch"] = json!(true);
                    }
                    return Ok(json!({ "ok": true, "data": data }));
                }
                // ⚠️ 2026-12-06 修（复审发现，缺陷 D7）：旧 Node `bridge.js:2123-2148` 的口径是：
                //    · 参数 `date`（YYYYMMDD，缺省全部）/**`member`**/`limit`（缺省 **200**）；
                //    · `limit` **没有硬上限** —— 这里原来 `.min(500)`，界面翻历史时
                //      1229 条的账本只出 500 条，剩下 729 条怎么也翻不到，而且不报错；
                //    · `date` 过滤要按**两种 time 格式**都认（十四位本地串 / ISO），
                //      旧 Node 专门修过这个坑（`.startsWith(d)` 对 ISO 恒 false）。
                let limit = match args.get("limit").and_then(|v| v.as_u64()) {
                    Some(0) | None => 200usize,
                    Some(n) => n as usize,
                };
                let after = args
                    .get("afterSeq")
                    .or_else(|| args.get("sinceSeq"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0);
                let member_filter = args
                    .get("member")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty());
                let date_filter = args
                    .get("date")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty());
                if let Some(d) = date_filter {
                    if !crate::data::OfficeDataLayer::valid_date(d) {
                        return Ok(json!({
                            "ok": false,
                            "error": format!("date 必须是 YYYYMMDD: {d}"),
                            "notify": "日期格式不对",
                        }));
                    }
                }
                let all = self.dl.read_messages();
                let filtered: Vec<Value> = all
                    .into_iter()
                    .filter(|m| m.get("seq").and_then(|v| v.as_u64()).unwrap_or(0) > after)
                    .filter(|m| match date_filter {
                        Some(d) => {
                            let t = m.get("time").and_then(|v| v.as_str()).unwrap_or("");
                            crate::data::day_of_time(t) == d
                        }
                        None => true,
                    })
                    .filter(|m| {
                        let Some(mf) = member_filter else {
                            return true;
                        };
                        let src_match = m.get("source").and_then(|v| v.as_str()) == Some(mf);
                        let to_match = m
                            .get("to")
                            .and_then(|v| v.as_array())
                            .map(|a| a.iter().any(|x| x.as_str() == Some(mf) || x.as_str() == Some("@all")))
                            .unwrap_or(false);
                        src_match || to_match
                    })
                    .collect();
                let start = filtered.len().saturating_sub(limit);
                let items = filtered[start..].to_vec();
                json!({ "ok": true, "data": { "count": items.len(), "messages": items } })
            }
            "list_tasks" => {
                let tasks = self.dl.list_tasks();
                json!({ "ok": true, "data": { "count": tasks.len(), "tasks": tasks } })
            }
            "read_log" => {
                // ⚠️ 2026-12-06 修：旧 Node 这个工具是**按天**读（`bridge.js:2207-2231`），
                //    参数叫 `date`（YYYYMMDD，缺省今天），返回 `{date,count,entries}`，
                //    每行字段是 `{time,event,taskId,subId,who,why,extra}`（把 `ts/type` 改了名）。
                //    原来这里读 `events.jsonl` 的末尾 N 条 ⇒ 与界面口径完全对不上。
                let day = args.get("date").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                let day = if day.is_empty() { Self::today_stamp() } else { day };
                if !crate::data::OfficeDataLayer::valid_date(&day) {
                    return Ok(json!({
                        "ok": false,
                        "error": format!("date 必须是 YYYYMMDD: {day}"),
                        "notify": "日期格式不对",
                    }));
                }
                let rows = self.dl.read_log(Some(&day)).unwrap_or_default();
                let entries: Vec<Value> = rows
                    .iter()
                    .map(|e| {
                        json!({
                            "time": e.get("ts").cloned().unwrap_or(json!("")),
                            "event": e.get("type").cloned().unwrap_or(json!("")),
                            "taskId": e.get("taskId").cloned().unwrap_or(Value::Null),
                            "subId": e.get("subId").cloned().unwrap_or(Value::Null),
                            "who": e.get("who").cloned().unwrap_or(Value::Null),
                            "why": e.get("why").cloned().unwrap_or(json!("")),
                            "extra": e.get("extra").cloned().unwrap_or(Value::Null),
                        })
                    })
                    .collect();
                json!({ "ok": true, "data": { "date": day, "count": entries.len(), "entries": entries } })
            }
            "my_dirs" => {
                let id = args
                    .get("memberId")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.is_empty())
                    .unwrap_or(member_id);
                if id.is_empty() {
                    return Ok(json!({
                        "ok": false,
                        "error": "缺参数 memberId（调用者）",
                        "notify": "缺少成员身份（memberId）",
                    }));
                }
                let date = crate::data::OfficeDataLayer::date_stamp_now();
                match self.dl.work_dir(id, &date) {
                    Ok(p) => json!({ "ok": true, "data": { "path": p.to_string_lossy(), "date": date } }),
                    Err(e) => json!({ "ok": false, "error": e.to_string(), "notify": e.to_string() }),
                }
            }
            "pending_alerts" => {
                let day = Self::today_stamp();
                let mut alerts: Vec<Value> = self.pending_refuse_dead();
                // 日志里那几类告知（不含 refuse-dead：它另有来源，重复挑会多一条）
                alerts.extend(self.alert_feed(&day, false));
                json!({ "ok": true, "data": { "count": alerts.len(), "alerts": alerts } })
            }
            "read_alerts" => {
                let day = args
                    .get("date")
                    .and_then(|v| v.as_str())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(Self::today_stamp);
                let mut alerts = self.alert_feed(&day, true);
                // 倒序：新的在上（旧 Node `bridge.js:2484`）
                alerts.sort_by(|a, b| {
                    let ka = b.get("time").and_then(|v| v.as_str()).unwrap_or("");
                    let kb = a.get("time").and_then(|v| v.as_str()).unwrap_or("");
                    ka.cmp(kb)
                });
                json!({ "ok": true, "data": { "date": day, "count": alerts.len(), "alerts": alerts } })
            }
            "inbox_path" => {
                // ⚠️ 2026-12-06 修：旧 Node 的 `inbox_path` 返回的是**「我的文件夹」**
                //    （`dirs.myFolder()`：用户自定目录，没设过就是 `收件/`），
                //    参数为空。原来这里当成"收件/<主任务 id>"用，语义完全不对。
                let (p, is_custom) = self.my_folder();
                json!({ "ok": true, "data": { "path": p, "isCustom": is_custom } })
            }
            "set_my_folder" => {
                let folder = args.get("folder").and_then(|v| v.as_str()).unwrap_or("");
                // ⚠️ 2026-12-06：同样收进 `update_members`（锁内读改写）
                match self.dl.update_members(|map| {
                    if let Some(card) = map.get_mut(member_id) {
                        card.folder = folder.to_string();
                    }
                }) {
                    Ok(_) => json!({ "ok": true, "data": { "memberId": member_id, "folder": folder } }),
                    Err(e) => json!({ "ok": false, "error": format!("保存个人目录失败: {e}") }),
                }
            }
            "open_folder" | "pick_folder" => {
                json!({ "ok": true, "data": { "path": args.get("path").and_then(|v| v.as_str()).unwrap_or("") } })
            }
            _ => json!({ "ok": false, "error": format!("不认识工具: {tool}"), "notify": format!("不认识的操作: {tool}") }),
        };

        Ok(res)
    }
}
