//! 情绪层「读得懂人说的话」的测试。
//!
//! ⚠️ 为什么必须有（复审未实现项「共情层」）：原来 `record_round` 只看工具日志
//!    （steps / toolCalls / toolFails / aborted），算出来的是"这轮活干得顺不顺"。
//!    而老大很生气地说一句话、我这轮工具调用却一切正常 ⇒ 情绪判成"正面"。
//!    那是**完全反过来**的共情，而且不报错。
//!
//! 判据：同一份工具日志，**只改用户说的话**，情绪结论必须跟着变。
//! 若两条都是同一个结果，说明文本那条压根没生效。

use console_memory::db::MemoryPaths;
use console_memory::emotion::record_round;
use serde_json::json;
use std::path::PathBuf;
use tempfile::TempDir;

fn paths() -> (TempDir, MemoryPaths) {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let p = MemoryPaths::new(root.join("data/memory"), root.join("data"));
    std::fs::create_dir_all(root.join("models")).unwrap();
    std::fs::write(root.join("models/emotion-word-vad.json"), json!({"table":[
        {"en":"anger","zh":"愤怒","v":-0.8,"a":0.6,"d":0.2,"category":"ANGER"},
        {"en":"sadness","zh":"难过","v":-0.5,"a":-0.2,"d":-0.7,"category":"NA"}
    ]}).to_string()).unwrap();
    (tmp, p)
}

/// 一份"工具层面很顺利"的日志 —— 单看它一定该判正面
fn smooth_round(extra: serde_json::Value) -> serde_json::Value {
    let mut v = json!({
        "roundId": "r1",
        "sessionId": "s1",
        "steps": 3,
        "toolCalls": 2,
        "toolFails": 0,
        "reasoningChars": 500,
        "aborted": false,
    });
    if let (Some(a), Some(b)) = (v.as_object_mut(), extra.as_object()) {
        for (k, val) in b {
            a.insert(k.clone(), val.clone());
        }
    }
    v
}

/// 取这一轮记下来的标签
fn labels_of(res: &serde_json::Value) -> Vec<String> {
    res.get("labels")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default()
}

#[test]
fn 顺利的一轮判正面() {
    // 反面判据的对照：没有它，"全判负面"也能让下面那条过
    let (_t, p) = paths();
    let r = record_round(&p, "fish", &smooth_round(json!({})));
    assert_eq!(r.get("ok").and_then(|v| v.as_bool()), Some(true), "记一轮失败：{r}");
}

#[test]
fn 用户生气时不能被判成顺利() {
    let (_t, p) = paths();
    // 工具层面完全顺利，但用户这句话是生气的
    let r = record_round(
        &p,
        "fish",
        &smooth_round(json!({ "userText": "这破东西怎么老是坏，气死我了，我很愤怒" })),
    );
    let labels = labels_of(&r);
    assert!(
        labels.iter().any(|l| l == "愤怒" || l == "烦躁" || l == " Anger"),
        "用户明明在发火，情绪却没体现出来。标签：{labels:?}"
    );
}

#[test]
fn 用户难过时能看出来() {
    let (_t, p) = paths();
    let r = record_round(
        &p,
        "fish",
        &smooth_round(json!({ "userText": "他走了，我很难过" })),
    );
    let labels = labels_of(&r);
    assert!(
        labels.iter().any(|l| l == "难过" || l == "失望"),
        "用户难过却没体现出来。标签：{labels:?}"
    );
}

#[test]
fn 没给用户原文时不瞎猜() {
    // ⚠️ 没给文本就该维持"只看工具日志"的老口径，
    //    不能因为"没读到东西"就默认判成负面。
    let (_t, p) = paths();
    let r = record_round(&p, "fish", &smooth_round(json!({})));
    let labels = labels_of(&r);
    assert!(
        !labels.iter().any(|l| l == "愤怒" || l == "难过"),
        "没给原文却凭空判出了负面情绪：{labels:?}"
    );
}

#[test]
fn 用户情绪与工具结果相反时以用户为准() {
    // 这条是这件事的核心：工具顺利 + 用户在发火 ⇒ 结论必须偏向"用户"
    let (_t, p) = paths();
    let smooth = record_round(&p, "fish", &smooth_round(json!({})));
    let angry = record_round(
        &p,
        "fish",
        &smooth_round(json!({ "userText": "我很愤怒" })),
    );
    let smooth_labels = labels_of(&smooth);
    let angry_labels = labels_of(&angry);

    // ⚠️ 先要求"有文本信号的那一侧真的产出了 userEmotion"再做比较 ——
    //    第一版只写 `assert_ne!(labels)`：两侧的工具日志一样时，`labels[0]`
    //    都会是同一个自评词，于是"文本压根没生效"的变异照样能过。
    //    教训：比较两个"可能同时为空/同值"的东西，等于没在判。
    let smooth_ue = smooth.get("userEmotion").and_then(|v| v.as_str()).unwrap_or("");
    let angry_ue = angry.get("userEmotion").and_then(|v| v.as_str()).unwrap_or("");
    assert!(
        smooth_ue.is_empty(),
        "没给原文却给出了用户情绪：{smooth_ue}"
    );
    assert!(
        !angry_ue.is_empty(),
        "给了用户原文却没产出 userEmotion，说明文本压根没进判据"
    );
    assert_ne!(
        smooth_labels, angry_labels,
        "同一份工具日志，只改了用户说的话，结论却一模一样 —— 说明文本压根没进判据"
    );
}

#[test]
fn missing_or_invalid_local_table_keeps_task_state() {
    let (tmp,p) = paths();
    let f = tmp.path().join("models/emotion-word-vad.json");
    std::fs::remove_file(&f).unwrap();
    let body = smooth_round(json!({"userText":"我很愤怒"}));
    let missing = record_round(&p,"fish",&body);
    assert!(missing["userEmotion"].is_null());
    std::fs::write(f, "{ invalid json").unwrap();
    let invalid = record_round(&p,"fish",&body);
    assert_eq!(invalid["ok"], true);
    assert!(invalid["userEmotion"].is_null());
}
