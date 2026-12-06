//! 时限与兜底 —— 子任务的到点收尾。
//!
//! ⚠️⚠️ 2026-12-06 新增（复审发现，阻断 B9）：
//!    Rust 版**整块没有**旧 Node `backend/office/timeout.js` 的能力（那一份 1392 行）。
//!    后果是日常最难察觉的一种：
//!      · 派出去的任务到了时限**不会收尾**，`cancelled` 永远不来；
//!      · 派发者**收不到**「时限超过，请重派」这条消息；
//!      · 执行者**不会被断开连接**，界面看起来一切正常；
//!      · 日志里没有 `timeout` 事件 ⇒ 界面「待处理」永远是空的。
//!    这属于"静默失效"：不报错、不崩，只是该发生的事不发生。
//!
//! 本模块只做**判据与收尾**，调度由 `main.rs` 起一个巡检。
//! 判据照抄旧 Node `timeout.js`：
//!   · 时限的**单位是分钟**，挂在每件子任务的 `timeout` 上；
//!   · **起算点是 `dispatchAt`（派发时刻）**，不是状态最后变动时刻
//!     （规范 `时限\01` §一："自派发者把表提交上去那一刻"）；
//!   · 已 `cancelled` / `done` 的件不再计时（到点也不重复收尾）。
//!
//! ⚠️ 本模块**不做**旧 Node 那份里的这些（它们依赖长驻状态与打断通道，
//!    在 Rust 版补上之前保持"没做"而不是"假装做了"）：
//!    打断插话（`interruptFn`）、派发者判挂（`checkAssignerDeaths`）、
//!    refuse 5 分钟窗口（`sweepRefuseDead`）、验收超时（`sweepAcceptDeadline`）、
//!    孤儿任务代收口（`sweepOrphanTasks`）。
//!    这些缺一块就要在报告里明说，别让"任务能跑"掩盖"异常没人管"。

use chrono::{DateTime, Local, NaiveDateTime, TimeZone};
use console_shared::store::read_json_value;
use serde_json::{json, Value};
use std::path::PathBuf;

use crate::data::OfficeDataLayer;

/// 一件到点没交的子任务
#[derive(Debug, Clone)]
pub struct DueSubtask {
    pub task_id: String,
    pub sub_id: String,
    pub to: String,
    pub assigner: String,
    pub deadline: DateTime<Local>,
    pub state: String,
}

/// 解析时间串。旧 Node `parseStamp`（`timeout.js:70-80`）支持三种：
/// `YYYYMMDDHHMMSS` 十四位数字 / 毫秒数 / 可被 `Date.parse` 的字符串。
///
/// ⚠️ 为什么必须三种都认：任务板是**两种写法混着存的**——旧 Node 写十四位本地串，
///    新代码写 ISO。只认一种就会把另一半当成"解析失败"，而失败时的兜底是"算作现在"，
///    于是那些任务永远不到点，且没有任何报错。
pub fn parse_stamp(s: &str) -> Option<DateTime<Local>> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    // ① 十四位本地串 YYYYMMDDHHMMSS
    if t.len() == 14 && t.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(naive) = NaiveDateTime::parse_from_str(t, "%Y%m%d%H%M%S") {
            return Local.from_local_datetime(&naive).single();
        }
    }
    // ② 毫秒数
    if t.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(ms) = t.parse::<i64>() {
            if let Some(dt) = chrono::DateTime::from_timestamp_millis(ms) {
                return Some(dt.with_timezone(&Local));
            }
        }
    }
    // ③ RFC3339 / ISO
    if let Ok(dt) = DateTime::parse_from_rfc3339(t) {
        return Some(dt.with_timezone(&Local));
    }
    // ④ 宽松：不带时区的 ISO（`2026-12-06T10:00:00`）
    if let Ok(naive) = NaiveDateTime::parse_from_str(t, "%Y-%m-%dT%H:%M:%S") {
        return Local.from_local_datetime(&naive).single();
    }
    if let Ok(naive) = NaiveDateTime::parse_from_str(t, "%Y-%m-%d %H:%M:%S") {
        return Local.from_local_datetime(&naive).single();
    }
    None
}

/// 子任务时限（分钟）→ `chrono::Duration`。
///
/// ⚠️ `timeout` 在板上是**数字或字符串**两种写法都出现过（旧 Node 没做类型收敛），
///    所以要两边都认。判不出正数就返回 None —— 宁可"这条不计时"，
///    也不要拿一个瞎猜的数去误伤别人正在干的活。
pub fn timeout_minutes(v: Option<&Value>) -> Option<i64> {
    let n = match v? {
        Value::Number(n) => n.as_f64()?,
        Value::String(s) => s.trim().parse::<f64>().ok()?,
        _ => return None,
    };
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    Some(n.round() as i64)
}

/// 算出「现在到点了、还没收尾」的子任务。
///
/// 主程序拿它逐件走 [`handle_timeout`]。分开的理由：判据是纯函数，能单测；
/// 收尾要写盘、要发消息，副作用各自独立。
pub fn check_timeouts(dl: &OfficeDataLayer, now: DateTime<Local>) -> Vec<DueSubtask> {
    let mut due = Vec::new();
    for task in dl.list_tasks() {
        for sub in task.subtasks.iter() {
            // 已终态的件不再计时（旧 Node `timeout.js:431`）
            if sub.state == "cancelled" || sub.state == "done" {
                continue;
            }
            let Some(mins) = timeout_minutes(sub.timeout.as_ref()) else {
                continue;
            };
            // 起算点：派发时刻优先，没有才退回状态更新时刻/创建时刻。
            // ⚠️ 旧 Node 曾拿 `stateUpdatedAt` 当起点，那要等"接任务"才写 ⇒ 起算点错，
            //    而且"派出去了但还没接"那段根本不进计时表。规范 `时限\01` §一 已定死是派发时刻。
            let start = sub
                .dispatch_at
                .as_deref()
                .and_then(parse_stamp)
                .or_else(|| sub.state_updated_at.as_deref().and_then(parse_stamp))
                .or_else(|| parse_stamp(&sub.updated_at))
                .or_else(|| parse_stamp(&task.created_at));
            let Some(start) = start else { continue };
            let deadline = start + chrono::Duration::minutes(mins);
            if deadline <= now {
                due.push(DueSubtask {
                    task_id: task.id.clone(),
                    sub_id: sub.id.clone(),
                    to: sub.to.clone(),
                    assigner: task.assigner.clone(),
                    deadline,
                    state: sub.state.clone(),
                });
            }
        }
    }
    due
}

/// 超时收尾：那件标 `cancelled` ＋ 记 `tried` ＋ 通知派发者 ＋ 记日志。
///
/// 照抄旧 Node `handleTimeout`（`timeout.js:460-527`）的**可做部分**。
/// ⚠️ 旧代码里还有两步这里没做，别以为已经做了：
///   · 打断执行者（`interruptFn` 那条插话）—— 需要推送通道，Rust 版还没有；
///   · 断开连接（`kick`）—— 同样依赖连接表。
/// 这两步缺着，就意味着"超时了但执行者的壳还在跑"。要在报告里写明。
pub fn handle_timeout(dl: &OfficeDataLayer, due: &DueSubtask) -> Vec<Value> {
    let mut notices = Vec::new();

    // ① 那件标 cancelled
    let _ = dl.set_subtask_state(&due.sub_id, "cancelled", Some("时限超过"));

    // ② tried 补上这个人（重派时用来拒原人）
    let _ = dl.add_subtask_tried(&due.sub_id, &due.to);

    // ③ 给派发者的那条真消息（不是内存事件）
    //    旧 Node 注释点名：这里原来**只 emit 不发消息**，派发者根本收不到，
    //    是靠盯日志才发现的。文案自带「谁异常＋主任务 id＋子任务 id＋请重派」四样。
    let text = format!(
        "子任务 {} 时限超过（执行者 {}，主任务 {}），已停止，请重派",
        due.sub_id, due.to, due.task_id
    );
    notices.push(json!({
        "to": due.assigner,
        "text": text,
        "taskId": due.task_id,
        "subId": due.sub_id,
    }));

    // ④ 日志：`type=state` + `extra.event=timeout`
    //    ⚠️ 字段形状必须是这一套 —— 界面「待处理」是按 `extra.event === 'timeout'`
    //    挑出来的（`bridge.rs` 的 `alert_feed`），改成别的写法就再也不显示了。
    let _ = dl.log_event(json!({
        "type": "state",
        "taskId": due.task_id,
        "subId": due.sub_id,
        "who": due.to,
        "why": "时限超过",
        "extra": { "event": "timeout", "kind": "subtask", "assigner": due.assigner }
    }));

    notices
}

/// 起点：每秒扫一次？
///
/// ⚠️ 不。任务时限的单位是**分钟**，扫太勤纯属空转（还占着板子的读锁）。
/// 旧 Node 的定时器是 1 秒一次，那是因为它同时还要处理 5 分钟级别的判挂窗口。
/// 这里只做子任务时限，15 秒足够——最坏情况是晚 15 秒收尾，不影响判据。
pub const SWEEP_INTERVAL_SECS: u64 = 15;

/// 后台巡检：起一个 loop，到点就收尾。
///
/// 收尾完成后要把「给派发者的消息」真发出去 —— 但发消息是 `OfficeBridge` 的事，
/// 所以这里回传出去，由调用方决定怎么发（`main.rs` 里接的是同一份 bridge）。
pub async fn run_sweeper<F>(dl: OfficeDataLayer, mut on_due: F)
where
    F: FnMut(Vec<Value>) + Send + 'static,
{
    let mut ticker = tokio::time::interval(std::time::Duration::from_secs(SWEEP_INTERVAL_SECS));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        ticker.tick().await;
        let now = Local::now();
        let due = check_timeouts(&dl, now);
        if due.is_empty() {
            continue;
        }
        let mut all = Vec::new();
        for d in due {
            all.extend(handle_timeout(&dl, &d));
        }
        if !all.is_empty() {
            on_due(all);
        }
    }
}

/// 「我的文件夹」设置文件路径（`数据目录/设置.json`）。
///
/// 放在这里是为了让 `bridge` 与自验共用同一处——两处各拼一次路径，迟早漂。
pub fn settings_file(dl: &OfficeDataLayer) -> PathBuf {
    dl.data_dir.join("设置.json")
}

/// 读「我的文件夹」（没设过/坏了都当没设过 —— 设置坏掉不该让办公室起不来）。
pub fn read_my_folder(dl: &OfficeDataLayer) -> Option<String> {
    let v: Value = read_json_value(&settings_file(dl))?;
    let p = v.get("myFolder").and_then(|x| x.as_str())?.trim().to_string();
    if p.is_empty() {
        None
    } else {
        Some(p)
    }
}
