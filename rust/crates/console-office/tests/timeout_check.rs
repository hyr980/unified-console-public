// 到点收尾（时限）的集成测试。
//
// ⚠️ 为什么必须有这套：Rust 版原来**整块没有**时限能力（旧 Node `timeout.js` 那一份 1392 行）。
//    后果是静默失效 —— 派出去的任务到点不收尾、派发者收不到「时限超过」、
//    界面「待处理」永远是空的，而且**不报错、不崩**。这类最难发现。
//
// 判据一律「板子上到底变成什么」，不看内部变量：
//   ① 没到点 ⇒ **不能**是 cancelled（否则说明它压根没等时限就收了）
//   ② 到点后 ⇒ **必须**是 cancelled
//   ③ tried 里要记下执行者（重派时用来拒原人）
//   ④ 日志里要有 `extra.event=timeout`（界面「待处理」按它挑）
// 只验 ② 不够：一个"立刻全 cancelled"的实现也能让 ② 过。

use chrono::Local;
use console_office::data::{OfficeDataLayer, Subtask, TaskRecord};
use console_office::timeout::{check_timeouts, handle_timeout, parse_stamp, timeout_minutes};
use serde_json::{json, Value};
use std::path::PathBuf;
use tempfile::TempDir;

fn temp_dl() -> (TempDir, OfficeDataLayer) {
    let tmp = TempDir::new().unwrap();
    let office = tmp.path().join("office");
    let dl = OfficeDataLayer::new(office, tmp.path().to_path_buf());
    (tmp, dl)
}

/// 造一个主任务，子任务带时限（分钟）
fn seed_task(dl: &OfficeDataLayer, timeout: Value, dispatched_ago_min: i64) {
    let start = (Local::now() - chrono::Duration::minutes(dispatched_ago_min))
        .format("%Y%m%d%H%M%S")
        .to_string();
    let task = TaskRecord {
        id: "00001-20261206000000".into(),
        assigner: "fish".into(),
        title: "时限实测".into(),
        note: "备注".into(),
        subtasks: vec![Subtask {
            id: "00001-20261206000000-1".into(),
            to: "codex".into(),
            desc: "干点什么".into(),
            state: "assigned".into(),
            tried: vec![],
            note: String::new(),
            timeout: Some(timeout),
            heavy: false,
            dispatch_at: Some(start.clone()),
            state_updated_at: Some(start.clone()),
            updated_at: start,
        }],
        closed: false,
        created_at: Local::now().format("%Y%m%d%H%M%S").to_string(),
        closed_at: None,
    };
    dl.upsert_task(task).unwrap();
}

fn sub_state(dl: &OfficeDataLayer) -> String {
    dl.list_tasks()
        .into_iter()
        .find(|t| t.id == "00001-20261206000000")
        .and_then(|t| t.subtasks.into_iter().next())
        .map(|s| s.state)
        .unwrap_or_default()
}

#[test]
fn 没到点不能收尾() {
    let (_tmp, dl) = temp_dl();
    // 时限 30 分钟，才派出去 5 分钟
    seed_task(&dl, json!(30), 5);

    let due = check_timeouts(&dl, Local::now());
    assert!(due.is_empty(), "没到点却判到点了：{due:?}");
    assert_eq!(sub_state(&dl), "assigned", "没到点就被改了状态");
}

#[test]
fn 到点了必须收尾() {
    let (_tmp, dl) = temp_dl();
    // 时限 1 分钟，已经派出去 5 分钟
    seed_task(&dl, json!(1), 5);

    let due = check_timeouts(&dl, Local::now());
    assert_eq!(due.len(), 1, "到点了却没判出来");

    let notices = handle_timeout(&dl, &due[0]);
    assert_eq!(sub_state(&dl), "cancelled", "到点了没收尾");
    assert!(!notices.is_empty(), "没给派发者生成通知");

    // tried 记下执行者
    let tried = dl
        .list_tasks()
        .into_iter()
        .find(|t| t.id == "00001-20261206000000")
        .and_then(|t| t.subtasks.into_iter().next())
        .map(|s| s.tried)
        .unwrap_or_default();
    assert!(tried.contains(&"codex".to_string()), "tried 没记下执行者：{tried:?}");
}

#[test]
fn 已终态的不再重复收尾() {
    let (_tmp, dl) = temp_dl();
    seed_task(&dl, json!(1), 5);
    dl.set_subtask_state("00001-20261206000000-1", "done", None)
        .unwrap();

    let due = check_timeouts(&dl, Local::now());
    assert!(due.is_empty(), "已 done 的件不该再被判到点：{due:?}");
}

#[test]
fn 收尾会写超时日志() {
    let (_tmp, dl) = temp_dl();
    seed_task(&dl, json!(1), 5);
    let due = check_timeouts(&dl, Local::now());
    handle_timeout(&dl, &due[0]);

    let rows = dl.read_log(None).unwrap();
    let hit = rows.iter().any(|e| {
        e.get("type").and_then(|v| v.as_str()) == Some("state")
            && e.get("extra")
                .and_then(|x| x.get("event"))
                .and_then(|x| x.as_str())
                == Some("timeout")
    });
    assert!(hit, "日志里没有 timeout 事件，界面「待处理」会一直空着：{rows:?}");
}

#[test]
fn 时限解析认两种写法() {
    // 数字与字符串都要认（旧数据里两种都出现过）
    assert_eq!(timeout_minutes(Some(&json!(30))), Some(30));
    assert_eq!(timeout_minutes(Some(&json!("30"))), Some(30));
    // 非法值返回 None —— 宁可"这条不计时"，也不要拿瞎猜的数误伤别人正在干的活
    assert_eq!(timeout_minutes(Some(&json!(0))), None);
    assert_eq!(timeout_minutes(Some(&json!(-5))), None);
    assert_eq!(timeout_minutes(Some(&json!("abc"))), None);
    assert_eq!(timeout_minutes(None), None);
}

#[test]
fn 时间串解析认三种写法() {
    // ① 十四位本地串（旧 Node 写的）
    assert!(parse_stamp("20261206203000").is_some(), "十四位本地串没认出来");
    // ② ISO（新代码写的）
    assert!(parse_stamp("2026-12-06T20:30:00+08:00").is_some(), "ISO 没认出来");
    // ③ 毫秒数
    assert!(parse_stamp("1796544900000").is_some(), "毫秒数没认出来");
    // 认不出来的要返回 None，不能"算作现在"（那会让任务永远不到点且不报错）
    assert!(parse_stamp("").is_none());
    assert!(parse_stamp("不是时间").is_none());
}

#[test]
fn 目录落在数据根同级() {
    // 收件/产出/日志 三个目录必须与 office 同级（旧 Node `dirs.js` 的口径）。
    // 拼在 office 里面的话，切换后历史产物与每天十几 MB 的日志会整段"看不见"。
    let tmp = TempDir::new().unwrap();
    let data_root: PathBuf = tmp.path().to_path_buf();
    let dl = OfficeDataLayer::new(data_root.join("office"), data_root.clone());

    assert_eq!(dl.inbox_root(), data_root.join("收件"));
    assert_eq!(dl.output_root(), data_root.join("产出"));
    assert_eq!(dl.log_root(), data_root.join("日志"));

    // 日志按天、文件名是 YYYYMMDD.jsonl
    let f = dl.log_file_for("20261206");
    assert_eq!(f, data_root.join("日志").join("20261206.jsonl"));

    // 产出目录：产出/<成员>/<日期>，调用即建
    let w = dl.work_dir("fish", "20261206").unwrap();
    assert_eq!(w, data_root.join("产出").join("fish").join("20261206"));
    assert!(w.exists(), "产出目录没建出来");

    // 非法输入必须挡掉（防路径注入）
    assert!(dl.work_dir("../逃逸", "20261206").is_err(), "成员 id 带路径没挡住");
    assert!(dl.work_dir("fish", "2026").is_err(), "日期不是八位没挡住");
}

#[test]
fn 消息按天筛选认两种时间格式() {
    // 账本里混着两种写法，`day_of_time` 必须都认。
    // 旧 Node 原来用 startsWith，对 ISO 恒 false ⇒ 那几条在任何一天都筛不到。
    assert_eq!(console_office::data::day_of_time("20261206203000"), "20261206");
    assert_eq!(console_office::data::day_of_time("2026-12-06T20:30:00+08:00"), "20261206");
    assert_eq!(console_office::data::day_of_time(""), "");
    assert_eq!(console_office::data::day_of_time("乱码"), "");
}
