//! `/emotion/appraise` 与 `/emotion/goals` —— GAMYGDALA v1 情绪评估。
//!
//! ⚠️⚠️ 2026-12-06 新增。**先说清楚：正本自己标了"已废弃"**。
//!
//! 旧 Node `lib/emotion.mjs` 文件头原话：
//!   「⚠️⚠️ 已废弃（2026-11-19 标记，**代码保留、不加新功能**）
//!    本文件（GAMYGDALA 评估模型，v1）在 4.0 里**没有任何调用方**：
//!      · 它只被 `/emotion`、`/emotion/appraise`、`/emotion/goals` 三条 v1 路由用到
//!      · 而 4.0 的插件／统一 MCP 全走 `/emotion2/*`（v2）
//!      · 实测 2026-11-19：日志里这三个端点出现 0 次
//!    ⚠️ **为什么留着不删**：用户 2026-11-19 原话「加个已废弃就好了，现在我们这个
//!       代码太多了还是别乱删，万一有那个代码有用到这个接口就完了」」
//!
//! ⇒ 所以这里也**照样实现**（"与 main 一致"包括那些留着不删的东西），
//!    但**不往这里加任何新功能**。新情绪功能走 `emotion2`。
//!
//! 公式、情绪分档、PAD 坐标表全部来自 GAMYGDALA（TU Delft 的 OCC 工程实现），
//! **别自己发明数值**。旧 Node 只改了三处：① 衰减尺度（原 0.8/秒给 60 帧游戏，
//! 这里改小时级）② 目标清单 ③ 事件来源。

use rusqlite::{params, Connection};
use serde_json::{json, Value};

/// PAD 坐标表：P=愉悦 A=激活 D=支配。数值来自 GAMYGDALA 原实现（心理学量表实测值）
pub fn pad_of(emotion: &str) -> Option<[f64; 3]> {
    Some(match emotion {
        "joy" => [0.76, 0.48, 0.35],
        "satisfaction" => [0.87, 0.20, 0.62],
        "hope" => [0.51, 0.23, 0.14],
        "relief" => [0.29, -0.19, -0.28],
        "fear" => [-0.64, 0.60, -0.43],
        "distress" => [-0.61, 0.28, -0.36],
        "anger" => [-0.51, 0.59, 0.25],
        "gratitude" => [0.64, 0.16, -0.21],
        "disappointment" => [-0.61, -0.15, -0.29],
        "fear-confirmed" => [-0.61, 0.06, -0.32],
        "happy-for" => [0.64, 0.35, 0.25],
        "resentment" => [-0.35, 0.35, 0.29],
        "pity" => [-0.52, 0.02, -0.21],
        "gloating" => [-0.45, 0.48, 0.42],
        "gratification" => [0.69, 0.57, 0.63],
        "remorse" => [-0.57, 0.28, -0.34],
        _ => return None,
    })
}

/// 衰减：原版 0.8/秒（60 帧游戏）。我们改小时级 —— 0.97/小时 ≈ 一天后剩 48%
pub fn decay_per_hour() -> f64 {
    std::env::var("MEM3_EMO_DECAY")
        .ok()
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(0.97)
}

/// 默认目标清单 + 重要性。`utility` 正=想要的，负=不想要的（GAMYGDALA 语义）
pub fn default_goals() -> Vec<(&'static str, f64)> {
    vec![
        ("把活干成", 1.0),
        ("不返工", 0.9),
        ("不踩旧坑", 0.8),
        ("不烧钱", 0.6),
        // 不问就动他的东西算负面目标
        ("不越界", 0.7),
    ]
}

fn clamp(v: f64, lo: f64, hi: f64) -> f64 {
    if v < lo {
        lo
    } else if v > hi {
        hi
    } else {
        v
    }
}

/// 建表（表结构在 `db::SCHEMA` 也建了，这里兜底一次性老库）
pub fn ensure_emotion_tables(db: &Connection) {
    let _ = db.execute_batch(
        "CREATE TABLE IF NOT EXISTS emo_goals (
            name    TEXT PRIMARY KEY,
            utility REAL NOT NULL,
            note    TEXT
         );
         CREATE TABLE IF NOT EXISTS emo_state (
            name       TEXT PRIMARY KEY,
            intensity  REAL NOT NULL,
            updated_at INTEGER NOT NULL
         );",
    );
    for (name, utility) in default_goals() {
        let _ = db.execute(
            "INSERT OR IGNORE INTO emo_goals (name, utility) VALUES (?1, ?2)",
            params![name, utility],
        );
    }
}

/// 把库里所有情绪先衰减到"现在" —— 每次读写前都要结算，否则强度只涨不落
pub fn settle(db: &Connection, now: i64) {
    let decay = decay_per_hour();
    let Ok(mut stmt) = db.prepare("SELECT name, intensity, updated_at FROM emo_state") else {
        return;
    };
    let rows: Vec<(String, f64, i64)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, f64>(1).unwrap_or(0.0),
                r.get::<_, i64>(2).unwrap_or(0),
            ))
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    for (name, intensity, updated_at) in rows {
        let hours = ((now - updated_at) as f64 / 3_600_000.0).max(0.0);
        if hours <= 0.0 {
            continue;
        }
        let v = intensity * decay.powf(hours);
        // GAMYGDALA 的规矩：衰减到 0.005 以下就删掉这个情绪
        if v < 0.005 {
            let _ = db.execute("DELETE FROM emo_state WHERE name = ?1", params![name]);
        } else {
            let _ = db.execute(
                "UPDATE emo_state SET intensity = ?1, updated_at = ?2 WHERE name = ?3",
                params![v, now, name],
            );
        }
    }
}

/// 计算 deltaLikelihood —— 这件事让目标的可能性变了多少。
///
/// 照搬 GAMYGDALA 的 `calculateDeltaLikelihood`：
///   增量式：`new = clamp(old + likelihood × congruence, -1, 1)`
///   绝对式：`new = (congruence × likelihood + 1) / 2`
pub fn delta_likelihood(old: Option<f64>, congruence: f64, likelihood: f64, incremental: bool) -> f64 {
    let o = old.unwrap_or(0.0);
    if incremental {
        return clamp(o + likelihood * congruence, -1.0, 1.0) - o;
    }
    clamp((congruence * likelihood + 1.0) / 2.0, -1.0, 1.0) - o
}

/// 由 utility / deltaLikelihood / likelihood 判定这是哪种情绪（GAMYGDALA 的分档逻辑）
pub fn classify(
    utility: f64,
    d_likelihood: f64,
    likelihood: f64,
    causal_agent: Option<&str>,
    about: Option<(&str, &str)>,
) -> Vec<&'static str> {
    let l = likelihood;
    // 正面 = 想要的变多了，或不想的要的变少了
    let positive = if utility >= 0.0 {
        d_likelihood >= 0.0
    } else {
        d_likelihood < 0.0
    };
    let mut out: Vec<&'static str> = Vec::new();

    if l > 0.0 && l < 1.0 {
        out.push(if positive { "hope" } else { "fear" });
    } else if l == 1.0 {
        // 已经发生
        if utility >= 0.0 {
            out.push(if d_likelihood >= 0.0 { "joy" } else { "distress" });
            if d_likelihood > 0.0 && d_likelihood < 0.5 {
                out.push("satisfaction");
            }
        } else {
            out.push(if d_likelihood <= 0.0 { "joy" } else { "distress" });
            if d_likelihood < 0.0 && d_likelihood > -0.5 {
                out.push("relief");
            }
        }
    } else {
        // l == 0，确定不会发生
        if utility >= 0.0 {
            out.push("distress");
            if d_likelihood < 0.0 {
                out.push("disappointment");
            }
        } else {
            out.push("joy");
            if d_likelihood > 0.0 {
                out.push("relief");
            }
        }
    }

    // ── 复合情绪：按「是谁造成的」再分一层 ──
    // 只在"事情已经确定发生"（l === 1）时才分，未定的事只能是 hope/fear。
    if l == 1.0 {
        match causal_agent {
            Some("self") => out.push(if positive { "gratification" } else { "remorse" }),
            Some("other") => out.push(if positive { "gratitude" } else { "anger" }),
            _ => {}
        }
    }

    // ── 对他人运气的情绪（OCC 的 well-being 复合）──
    //        对那个人好          对那个人坏
    // 对我是好事   happy-for（为你高兴）   gloating（幸灾乐祸）
    // 对我是坏事   resentment（怨气）      pity（同情）
    if let Some((name, fortune)) = about {
        if !name.is_empty() && name != "self" && (fortune == "good" || fortune == "bad") {
            let object_good = fortune == "good";
            if object_good && positive {
                out.push("happy-for");
            } else if !object_good && !positive {
                out.push("pity");
            } else if object_good && !positive {
                out.push("resentment");
            } else if !object_good && positive {
                out.push("gloating");
            }
        }
    }

    // ── 忧虑成真（fear-confirmed）──
    // 规则：一个**不想要的**目标（utility < 0）真的被推进了 ⇒ 之前怕的那件事发生了。
    if l == 1.0 && utility < 0.0 && d_likelihood > 0.0 {
        out.push("fear-confirmed");
    }

    out
}

/// 评估一个事件，更新情绪状态。
///
/// `belief` 形状：`{affectedGoals:[{name,congruence}], likelihood, oldLikelihood,
///                  isIncremental, causalAgent, about:{name,fortune}}`
pub fn appraise(db: &Connection, belief: &Value, now: i64) -> Value {
    ensure_emotion_tables(db);
    settle(db, now);

    // 目标表
    let goals: std::collections::HashMap<String, f64> = db
        .prepare("SELECT name, utility FROM emo_goals")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?)))
                .ok()
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();

    let affected = belief
        .get("affectedGoals")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let likelihood = belief.get("likelihood").and_then(|v| v.as_f64()).unwrap_or(0.0);
    let old_likelihood = belief.get("oldLikelihood").and_then(|v| v.as_f64());
    let incremental = belief.get("isIncremental").and_then(|v| v.as_bool()).unwrap_or(false);
    let causal_agent = belief.get("causalAgent").and_then(|v| v.as_str());
    let about = belief.get("about").and_then(|a| {
        Some((
            a.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            a.get("fortune").and_then(|v| v.as_str()).unwrap_or(""),
        ))
    });

    let mut produced: Vec<Value> = Vec::new();
    let mut took_goals: Vec<String> = Vec::new();

    for a in &affected {
        let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let congruence = a.get("congruence").and_then(|v| v.as_f64()).unwrap_or(0.0);
        // 没登记的目标不评估（GAMYGDALA 同样跳过）
        let Some(&utility) = goals.get(name) else { continue };
        took_goals.push(name.to_string());

        let dl = delta_likelihood(old_likelihood, congruence, likelihood, incremental);
        // 合意度（GAMYGDALA 原文：desirability = deltaLikelihood × utility）
        let desirability = dl * utility;
        // 强度（原文：|utility × deltaLikelihood|，无魔数）
        let intensity = (utility * dl).abs();
        if intensity < 0.005 {
            continue;
        }

        for emo in classify(utility, dl, likelihood, causal_agent, about) {
            // ⚠️ 强度夹回 ≤ 1.0：GAMYGDALA 的强度量纲是 0..1，
            //    原写法无限累加，实测 distress 涨到 1.706，越界后显示看着像坏了。
            let _ = db.execute(
                "INSERT INTO emo_state (name, intensity, updated_at) VALUES (?1,?2,?3)
                 ON CONFLICT(name) DO UPDATE SET
                   intensity = MIN(1.0, intensity + excluded.intensity),
                   updated_at = excluded.updated_at",
                params![emo, intensity, now],
            );
            produced.push(json!({
                "emotion": emo,
                "intensity": (intensity * 10000.0).round() / 10000.0,
                "goal": name,
                "desirability": (desirability * 10000.0).round() / 10000.0,
                "causalAgent": causal_agent,
                "about": about.map(|(n, _)| n),
            }));
        }
    }

    json!({
        "produced": produced,
        "tookGoals": took_goals,
    })
}

/// 当前情绪状态 + 汇总 PAD（Σ 强度×坐标，照 GAMYGDALA 的做法）
pub fn emotion_state(db: &Connection, now: i64) -> Value {
    ensure_emotion_tables(db);
    settle(db, now);

    let rows: Vec<(String, f64)> = db
        .prepare("SELECT name, intensity FROM emo_state ORDER BY intensity DESC")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok((r.get::<_, String>(0).unwrap_or_default(), r.get::<_, f64>(1).unwrap_or(0.0)))
            })
            .ok()
            .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();

    let mut state: Vec<Value> = Vec::new();
    let (mut sp, mut sa, mut sd, mut sw) = (0.0f64, 0.0f64, 0.0f64, 0.0f64);
    for (name, intensity) in rows {
        if intensity < 0.005 {
            continue;
        }
        let pad = pad_of(&name);
        let label = zh_label(&name);
        state.push(json!({
            "name": name,
            "label": label,
            "intensity": (intensity * 1000.0).round() / 1000.0,
        }));
        if let Some([p, a, d]) = pad {
            sp += intensity * p;
            sa += intensity * a;
            sd += intensity * d;
            sw += intensity;
        }
    }
    if sw > 0.0 {
        sp /= sw;
        sa /= sw;
        sd /= sw;
    }

    json!({
        "ok": true,
        "state": state,
        "pad": {
            "pleasure": (sp * 1000.0).round() / 1000.0,
            "arousal": (sa * 1000.0).round() / 1000.0,
            "dominance": (sd * 1000.0).round() / 1000.0,
        },
    })
}

/// 情绪名的中文标签
fn zh_label(name: &str) -> &'static str {
    match name {
        "joy" => "喜悦",
        "satisfaction" => "满足",
        "hope" => "期待",
        "relief" => "释然",
        "fear" => "担忧",
        "distress" => "难受",
        "anger" => "愤怒",
        "gratitude" => "感激",
        "disappointment" => "失望",
        "fear-confirmed" => "忧虑成真",
        "happy-for" => "为你高兴",
        "resentment" => "怨气",
        "pity" => "同情",
        "gloating" => "幸灾乐祸",
        "gratification" => "欣慰",
        "remorse" => "懊悔",
        _ => "未知",
    }
}

/// 列目标
pub fn list_goals(db: &Connection) -> Vec<Value> {
    ensure_emotion_tables(db);
    db.prepare("SELECT name, utility, COALESCE(note,'') FROM emo_goals ORDER BY utility DESC")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok(json!({
                    "name": r.get::<_, String>(0).unwrap_or_default(),
                    "utility": r.get::<_, f64>(1).unwrap_or(0.0),
                    "note": r.get::<_, String>(2).unwrap_or_default(),
                }))
            })
            .ok()
            .map(|it| it.flatten().collect())
        })
        .unwrap_or_default()
}

/// 设一个目标（`utility` 不给就保留原值；没有就新建）
pub fn set_goal(db: &Connection, name: &str, utility: Option<f64>, note: Option<&str>) -> Value {
    ensure_emotion_tables(db);
    let cur: Option<f64> = db
        .query_row("SELECT utility FROM emo_goals WHERE name = ?1", params![name], |r| r.get(0))
        .ok();
    let u = utility.or(cur).unwrap_or(0.5);
    let _ = db.execute(
        "INSERT INTO emo_goals (name, utility, note) VALUES (?1,?2,?3)
         ON CONFLICT(name) DO UPDATE SET utility = excluded.utility, note = COALESCE(excluded.note, note)",
        params![name, u, note],
    );
    json!({ "name": name, "utility": u, "created": cur.is_none() })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        ensure_emotion_tables(&c);
        c
    }

    #[test]
    fn pad表覆盖十六种情绪() {
        // ⚠️ 表是从 GAMYGDALA 原实现抄的（心理学量表实测值），不是我编的
        for e in [
            "joy", "satisfaction", "hope", "relief", "fear", "distress", "anger", "gratitude",
            "disappointment", "fear-confirmed", "happy-for", "resentment", "pity", "gloating",
            "gratification", "remorse",
        ] {
            assert!(pad_of(e).is_some(), "{e} 缺 PAD 坐标");
        }
        assert!(pad_of("不存在的情绪").is_none());
    }

    #[test]
    fn deltaLikelihood两种算式() {
        // 增量式：`clamp(old + l×c, -1, 1) - old`
        //   old=0.5, l=0.5, c=1.0 ⇒ 0.5 + 0.5 = 1.0 ⇒ 1.0 - 0.5 = 0.5
        // ⚠️ 第一版这里写期望 0.0，是我自己算错（把差分当成了新值）
        let d1 = delta_likelihood(Some(0.5), 1.0, 0.5, true);
        assert!((d1 - 0.5).abs() < 1e-9, "增量式算错：{d1}（应当 0.5）");

        // 超界要夹住：old=0.9, l=1.0, c=1.0 ⇒ 1.9 夹到 1.0 ⇒ 1.0-0.9 = 0.1
        let d = delta_likelihood(Some(0.9), 1.0, 1.0, true);
        assert!((d - 0.1).abs() < 1e-9, "应当夹到 1.0 再减 0.9：{d}");

        // 绝对式：`clamp((c×l + 1)/2, -1, 1) - old`
        //   old=0（没给）, c=1.0, l=1.0 ⇒ (1+1)/2 = 1.0 ⇒ 1.0 - 0 = 1.0
        let a = delta_likelihood(None, 1.0, 1.0, false);
        assert!((a - 1.0).abs() < 1e-9, "绝对式算法不对：{a}");
    }

    #[test]
    fn 未定的事只有hope和fear() {
        // l 在 (0,1) 之间 ⇒ 只能是 hope / fear
        let out = classify(1.0, 0.3, 0.5, Some("self"), None);
        assert_eq!(out, vec!["hope"], "未定的事不该出复合情绪：{out:?}");

        let out2 = classify(1.0, -0.3, 0.5, Some("self"), None);
        assert_eq!(out2, vec!["fear"]);
    }

    #[test]
    fn 已发生才分是谁造成的() {
        // l === 1 且 causalAgent=self ⇒ gratification（好事）/ remorse（坏事）
        let good = classify(1.0, 0.6, 1.0, Some("self"), None);
        assert!(good.contains(&"gratification"), "自己做的好事该是欣慰：{good:?}");

        let bad = classify(1.0, -0.6, 1.0, Some("self"), None);
        assert!(bad.contains(&"remorse"), "自己做的坏事该是懊悔：{bad:?}");

        // 别人做的
        let other_good = classify(1.0, 0.6, 1.0, Some("other"), None);
        assert!(other_good.contains(&"gratitude"), "别人做的好事该是感激：{other_good:?}");
        let other_bad = classify(1.0, -0.6, 1.0, Some("other"), None);
        assert!(other_bad.contains(&"anger"), "别人做的坏事该是愤怒：{other_bad:?}");
    }

    #[test]
    fn 对他人运气的四象限() {
        // 对我是好事 + 对他好 ⇒ happy-for
        let a = classify(1.0, 0.6, 1.0, None, Some(("小明", "good")));
        assert!(a.contains(&"happy-for"), "{a:?}");
        // 对我是好事 + 对他坏 ⇒ gloating
        let b = classify(1.0, 0.6, 1.0, None, Some(("小明", "bad")));
        assert!(b.contains(&"gloating"), "{b:?}");
        // 对我是坏事 + 对他好 ⇒ resentment
        let c = classify(1.0, -0.6, 1.0, None, Some(("小明", "good")));
        assert!(c.contains(&"resentment"), "{c:?}");
        // 对我是坏事 + 对他坏 ⇒ pity
        let d = classify(1.0, -0.6, 1.0, None, Some(("小明", "bad")));
        assert!(d.contains(&"pity"), "{d:?}");
        // 说的是自己 ⇒ 不掺和
        let e = classify(1.0, 0.6, 1.0, None, Some(("self", "good")));
        assert!(!e.contains(&"happy-for"), "说自己的不该出 happy-for：{e:?}");
    }

    #[test]
    fn 忧虑成真要utility为负() {
        // 不想要的目标（utility<0）被推进了 ⇒ fear-confirmed
        let out = classify(-1.0, 0.6, 1.0, None, None);
        assert!(out.contains(&"fear-confirmed"), "该判忧虑成真：{out:?}");
        // 想要的目标被推进 ⇒ 不该出这个
        let out2 = classify(1.0, 0.6, 1.0, None, None);
        assert!(!out2.contains(&"fear-confirmed"));
    }

    #[test]
    fn 强度封顶在一() {
        // ⚠️ GAMYGDALA 的强度量纲是 0..1；原写法无限累加，实测涨到 1.706
        let db = memdb();
        let now = 1_800_000_000_000i64;
        // 连评 20 次高分事件
        for _ in 0..20 {
            let _ = appraise(
                &db,
                &json!({
                    "affectedGoals": [{ "name": "把活干成", "congruence": 1.0 }],
                    "likelihood": 1.0,
                    "isIncremental": true,
                }),
                now,
            );
        }
        let max: f64 = db
            .query_row("SELECT COALESCE(MAX(intensity),0) FROM emo_state", [], |r| r.get(0))
            .unwrap_or(0.0);
        assert!(max <= 1.0 + 1e-9, "强度超过了 1.0：{max}");
    }

    #[test]
    fn 没登记的目标不评估() {
        let db = memdb();
        let now = 1_800_000_000_000i64;
        let r = appraise(
            &db,
            &json!({
                "affectedGoals": [{ "name": "完全没登记的目标", "congruence": 1.0 }],
                "likelihood": 1.0,
            }),
            now,
        );
        assert_eq!(
            r["produced"].as_array().unwrap().len(),
            0,
            "没登记的目标不该产出情绪：{r}"
        );
        assert!(r["tookGoals"].as_array().unwrap().is_empty());
    }

    #[test]
    fn 情绪会随时间衰减() {
        let db = memdb();
        let t0 = 1_800_000_000_000i64;
        db.execute(
            "INSERT INTO emo_state (name,intensity,updated_at) VALUES ('joy',1.0,?1)",
            params![t0],
        )
        .unwrap();
        // 过 24 小时 ⇒ 剩 0.97^24 ≈ 0.48
        settle(&db, t0 + 24 * 3_600_000);
        let v: f64 = db
            .query_row("SELECT intensity FROM emo_state WHERE name='joy'", [], |r| r.get(0))
            .unwrap();
        assert!((v - 0.4814).abs() < 0.01, "24 小时后应当剩约 48%：{v}");
    }

    #[test]
    fn 衰减到阈值以下就删掉() {
        let db = memdb();
        let t0 = 1_800_000_000_000i64;
        db.execute(
            "INSERT INTO emo_state (name,intensity,updated_at) VALUES ('joy',0.006,?1)",
            params![t0],
        )
        .unwrap();
        // 过很久 ⇒ 掉到 0.005 以下 ⇒ 删掉
        settle(&db, t0 + 1000 * 3_600_000);
        let n: i64 = db
            .query_row("SELECT COUNT(*) FROM emo_state WHERE name='joy'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0, "衰减到阈值以下应当删掉");
    }

    #[test]
    fn 目标能设能列() {
        let db = memdb();
        let goals = list_goals(&db);
        assert_eq!(goals.len(), 5, "默认 5 个目标：{goals:?}");

        let r = set_goal(&db, "新目标", Some(0.8), Some("备注"));
        assert_eq!(r["created"], true);
        let after = list_goals(&db);
        assert_eq!(after.len(), 6);
        assert!(after.iter().any(|g| g["name"] == "新目标"));
    }
}
