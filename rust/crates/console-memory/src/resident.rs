//! 常驻层寿命分析：算 memento / core 里的条目「该不该沉进池子」。
//!
//! ⚠️ 2026-12-06 新增。正本＝旧 Node `lib/protocol/resident.mjs`（150 行）。
//!
//! 用户的要求（2026-10-31）：「memento 的条目也得加遗忘曲线，到了差不多的时候提醒我
//! 放进库里、不要再进常驻上下文」—— 常驻层每轮注入、吃 8000 字符硬限，
//! 要能自己吐出过期的条目，而不是永远堆在那里。
//!
//! ⚠️⚠️ **先说一个必须说清的坑**（正本原话）：
//!    memento 的 `recall_count` / `last_recalled` 是**注入次数**，不是真实使用次数 ——
//!    它每轮全量注入，所以每轮所有条目都 +1。
//!    实测：15 条全是「召回 27~31 次、最后 0.3 天前」。
//!    **这个数字对"还需不需要"零信息量**，不能拿它算遗忘曲线。
//!
//! ⇒ 改用**四个能分辨的判据**（每个都能被证伪）：
//!   ① **有没有下家**：池子里有没有能覆盖它的条目？有 ⇒ 沉下去零损失，最该沉
//!   ② **多久没改过**：`updated_at` 距今多久
//!   ③ **占多少预算**：字符数，越大越值得优先腾地方
//!   ④ **内容时效**：正文里最后一个日期距今多久
//!
//! 这四项加起来是个「沉底分」，**不是概率、不是遗忘曲线**，就是个排序依据。

use rusqlite::Connection;
use serde_json::{json, Value};

const DAY_MS: i64 = 86_400_000;

/// 从正文里抠出最后一个日期（支持 `2026-12-06` / `2026/12/6` / `2026年12月6日`）
///
/// ⚠️ 年月日三段的**分隔符要各自匹配**（正本正则是
///    `(20\d{2})[-/年](\d{1,2})[-/月](\d{1,2})`）——
///    不要求前后分隔符一致，所以 `2026-12/6` 也算。
fn last_date_in(text: &str) -> Option<i64> {
    let b: Vec<char> = text.chars().collect();
    let mut best: Option<i64> = None;
    let mut i = 0usize;
    while i + 4 <= b.len() {
        // 必须以 20 开头
        if !(b[i] == '2' && b[i + 1] == '0' && b[i + 2].is_ascii_digit() && b[i + 3].is_ascii_digit()) {
            i += 1;
            continue;
        }
        if let Some((year, mon, day, _end)) = parse_date_from(&b, i) {
            if let Some(ts) = utc_date_ms(year, mon, day) {
                if best.map(|x| ts > x).unwrap_or(true) {
                    best = Some(ts);
                }
            }
        }
        i += 1;
    }
    best
}

/// 从 `b[start]` 开始尝试解析一个日期，返回 `(年, 月, 日, 结束位置)`
fn parse_date_from(b: &[char], start: usize) -> Option<(i64, i64, i64, usize)> {
    // 年：4 位
    let year: i64 = b.get(start..start + 4)?.iter().collect::<String>().parse().ok()?;
    let mut p = start + 4;
    // 分隔符 1：`-` / `/` / `年`
    match b.get(p)? {
        '-' | '/' | '年' => p += 1,
        _ => return None,
    }
    // 月：1~2 位
    let (mon, np) = read_num(b, p, 2)?;
    p = np;
    match b.get(p)? {
        '-' | '/' | '月' => p += 1,
        _ => return None,
    }
    let (day, np) = read_num(b, p, 2)?;
    // 日期后面允许有个「日」
    let end = if b.get(np) == Some(&'日') { np + 1 } else { np };
    Some((year, mon, day, end))
}

/// 读 1~max 位数字，返回 `(值, 结束位置)`
fn read_num(b: &[char], start: usize, max: usize) -> Option<(i64, usize)> {
    let mut p = start;
    let mut s = String::new();
    while p < b.len() && s.chars().count() < max && b[p].is_ascii_digit() {
        s.push(b[p]);
        p += 1;
    }
    if s.is_empty() {
        return None;
    }
    Some((s.parse().ok()?, p))
}

/// `(年,月,日)` → UTC 毫秒（月份从 1 开始，与正本的 `Date.UTC(y, m-1, d)` 一致）
fn utc_date_ms(y: i64, m: i64, d: i64) -> Option<i64> {
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    chrono::NaiveDate::from_ymd_opt(y as i32, m as u32, d as u32)
        .map(|dt| dt.and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp_millis())
}

/// 从 `【xxx】` 或首行抠关键词，用于在池子里找下家。
fn key_of(text: &str) -> String {
    let t = text.trim();
    // `【...】` 开头：取里面第一个词组（按 ·、,／/ 切）
    if let Some(rest) = t.strip_prefix('【') {
        if let Some(end) = rest.find('】') {
            let inner = &rest[..end];
            let first = inner
                .split(|c| matches!(c, '·' | '、' | ',' | '，' | '／' | '/'))
                .next()
                .unwrap_or("")
                .trim();
            return first.to_string();
        }
    }
    // 没有【】：取第一句里前 12 个字符
    let first = t.split(|c| matches!(c, '。' | '；' | '\n')).next().unwrap_or("");
    first.chars().take(12).collect()
}

/// 一个"可能读成数字、也可能读不成"的时间戳字段。
///
/// ⚠️ 为什么要区分 `present` 和 `value`：
///    正本是 JS 的 `Number(e.updated_at || e.created_at || now)`，
///    而 `||` 判的是 **falsy**：ISO 字符串是 truthy，会被选中但 `Number()` 得 NaN。
///    所以"这格有没有东西"和"这格能不能用"是**两件事**，不能合成一个 `Option`。
#[derive(Clone, Copy, Default)]
struct TsField {
    /// 这格有值吗（非 NULL、非空串、非 0）
    present: bool,
    /// 能读成毫秒数吗（读不成就 None）
    value: Option<i64>,
}

impl TsField {
    fn from_row(r: &rusqlite::Row, i: usize) -> Self {
        match r.get::<_, rusqlite::types::Value>(i) {
            Ok(rusqlite::types::Value::Integer(n)) => TsField {
                present: n != 0,
                value: if n != 0 { Some(n) } else { None },
            },
            Ok(rusqlite::types::Value::Real(f)) => TsField {
                present: f != 0.0,
                value: if f != 0.0 { Some(f as i64) } else { None },
            },
            // 字符串：**present=true，但 value=None**（＝JS 的 truthy 但 Number() 得 NaN）
            Ok(rusqlite::types::Value::Text(s)) => TsField {
                present: !s.is_empty(),
                value: None,
            },
            _ => TsField::default(),
        }
    }
}

/// 分析 memento 的每个条目。
///
/// `stale_days`：多久没改算"陈"（默认 30，与正本同）
pub fn analyze_resident(
    memento_db: &Connection,
    pool_db: &Connection,
    stale_days: i64,
    now: i64,
) -> Result<Vec<Value>, String> {
    let mut stmt = memento_db
        .prepare(
            "SELECT id, track, scope, workspace_key, agent_key, text, created_at, updated_at,
                    last_recalled, recall_count
             FROM entries",
        )
        .map_err(|e| format!("读 memento 失败：{e}"))?;

    // ⚠️⚠️ `created_at` / `updated_at` 在这一列里**有两种类型**：
    //    · 数字（毫秒时间戳）
    //    · **ISO 字符串**（`"2026-09-27T20:18:17.779Z"`）—— 实测某条就是这种
    //
    //    旧 Node 读出来是 JS 值，`Number("2026-09-27T...")` 得 **NaN**，
    //    于是 `daysSinceUpdate` 成了 `null`（JSON 里 NaN 序列化成 null）。
    //    ⇒ 用 `TsField` 把"有值"和"能读"分开，见它的注释。
    let entries: Vec<(String, Option<String>, Option<String>, Option<String>, String, TsField, TsField, Option<i64>)> = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, Option<String>>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(5)?.unwrap_or_default(),
                TsField::from_row(r, 6),
                TsField::from_row(r, 7),
                r.get::<_, Option<i64>>(9)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .flatten()
        .collect();

    // 池子里的候选（只取可能当"下家"的字段）
    let pool: Vec<(i64, String, String, String)> = pool_db
        .prepare("SELECT id, COALESCE(title,''), COALESCE(summary,''), COALESCE(category,'') FROM items WHERE status != 'archived'")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1).unwrap_or_default(),
                    r.get::<_, String>(2).unwrap_or_default(),
                    r.get::<_, String>(3).unwrap_or_default(),
                ))
            })
            .ok()
            .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();

    let mut rows: Vec<Value> = Vec::new();
    for (id, track, scope, agent_key, text, created_at, updated_at, recall_count) in entries {
        let chars = text.chars().count() as i64;
        let key = key_of(&text);

        // ⚠️⚠️ 这里有个 JS 语义的坑，必须照抄它的**结果**：
        //
        //    正本写的是 `Number(e.updated_at || e.created_at || now)`。
        //    注意 `||` 是 **falsy 判断**，不是"null 合并"：
        //      · `updated_at` 是 ISO **字符串** ⇒ **truthy** ⇒ 选中它 ⇒ `Number(ISO)` = **NaN**
        //        ⇒ 整个表达式是 NaN，**不会**退回 `created_at`。
        //      · 只有 `updated_at` 是 `null`/`0`/`""` 时才退回 `created_at`。
        //
        //    ⇒ Rust 不能用 `updated_at.or(created_at)`：那是"None 才退"，
        //      而 ISO 字符串在 Rust 这边被读成 None，于是错误地退回了 created_at，
        //      算出一个正常的"0 天"，那条就从结果里消失了。
        //
        //    做法：把"有没有值"和"值能不能用"分开。只要 updated_at 那格**有东西**
        //    （哪怕是读不成数字的字符串），就认为"选中了它，但算不出来" ⇒ None。
        let days_since_update: Option<i64> = if updated_at.present {
            updated_at.value.map(|t| (now - t) / DAY_MS)
        } else if created_at.present {
            created_at.value.map(|t| (now - t) / DAY_MS)
        } else {
            Some(0) // 两者都没有 ⇒ `now` ⇒ 0 天
        };
        let days_since_date = last_date_in(&text).map(|t| (now - t) / DAY_MS);

        // ① 找下家：池子里标题/摘要/类目含这个关键词的
        let matches: Vec<&(i64, String, String, String)> = if key.is_empty() {
            Vec::new()
        } else {
            pool.iter()
                .filter(|(_, title, summary, cat)| {
                    title.contains(&key) || summary.contains(&key) || cat.contains(&key)
                })
                .collect()
        };

        let mut score = 0i64;
        let mut reasons: Vec<String> = Vec::new();
        if !matches.is_empty() {
            score += 40;
            reasons.push(format!("池子里有 {} 条相关（可沉底）", matches.len()));
        } else {
            reasons.push("池子里没有对应条目（要先投进去才能沉）".to_string());
        }
        if let Some(d) = days_since_update {
            if d >= stale_days * 2 {
                score += 20;
                reasons.push(format!("{d} 天没改过"));
            } else if d >= stale_days {
                score += 10;
                reasons.push(format!("{d} 天没改过"));
            }
        }
        if chars >= 600 {
            score += 20;
            reasons.push(format!("占 {chars} 字符（较大）"));
        } else if chars >= 350 {
            score += 10;
            reasons.push(format!("占 {chars} 字符"));
        }
        if let Some(d) = days_since_date {
            if d > 60 {
                score += 20;
                reasons.push(format!("正文最新日期已是 {d} 天前"));
            }
        }

        let pool_matches: Vec<Value> = matches
            .iter()
            .take(5)
            .map(|(pid, title, _, cat)| json!({ "id": pid, "title": title, "category": cat }))
            .collect();

        rows.push(json!({
            "id": id,
            "track": track,
            "scope": scope,
            "agentKey": agent_key.unwrap_or_default(),
            "chars": chars,
            "daysSinceUpdate": days_since_update,
            "daysSinceDate": days_since_date,
            // ⚠️ 明确标注这个数字「不是使用次数」，防止以后被误读
            "recallCount": recall_count,
            "recallCountNote": "注入次数，不是真实使用次数（每轮全量注入 ⇒ 每条都在涨）",
            "poolMatches": pool_matches,
            "demoteScore": score,
            "reasons": reasons,
        }));
    }

    // 分数高的在前
    rows.sort_by(|a, b| {
        b.get("demoteScore").and_then(|v| v.as_i64()).unwrap_or(0)
            .cmp(&a.get("demoteScore").and_then(|v| v.as_i64()).unwrap_or(0))
    });
    Ok(rows)
}

/// 沉底提醒：分数过线的那些。
///
/// `threshold` 默认 50（＝有下家 + 至少一个别的理由）
pub fn resident_reminders(
    all: &[Value],
    threshold: i64,
) -> Value {
    let due: Vec<&Value> = all
        .iter()
        .filter(|r| r.get("demoteScore").and_then(|v| v.as_i64()).unwrap_or(0) >= threshold)
        .collect();

    // 分两类给建议：能直接沉的 vs 要先投池子才能沉的
    let can_demote_now: Vec<&&Value> = due
        .iter()
        .filter(|r| {
            r.get("poolMatches")
                .and_then(|v| v.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false)
        })
        .collect();
    let need_submit: Vec<&&Value> = due
        .iter()
        .filter(|r| {
            let has = r
                .get("poolMatches")
                .and_then(|v| v.as_array())
                .map(|a| !a.is_empty())
                .unwrap_or(false);
            !has
        })
        .collect();

    json!({
        "threshold": threshold,
        "count": due.len(),
        "canDemoteNow": can_demote_now.iter().map(|r| (*r).clone()).collect::<Vec<_>>(),
        "needSubmitFirst": need_submit.iter().map(|r| (*r).clone()).collect::<Vec<_>>(),
        "all": due.iter().map(|r| (*r).clone()).collect::<Vec<_>>(),
        "note": "「可以沉」＝池子里已有对应条目，删掉常驻这份不丢信息；「要先投」＝池子里没有，得先写进池子再删",
    })
}

/// 把提醒渲染成一行文本
pub fn render_resident_hint(result: &Value) -> Option<String> {
    let count = result.get("count").and_then(|v| v.as_u64()).unwrap_or(0);
    if count == 0 {
        return None;
    }
    let mut lines: Vec<String> = vec![format!("常驻层有 {count} 条建议沉底（省额度）")];
    let ids_of = |key: &str| -> Vec<String> {
        result
            .get(key)
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|r| r.get("id").and_then(|v| v.as_str()))
                    .map(|s| s.chars().take(8).collect::<String>())
                    .collect()
            })
            .unwrap_or_default()
    };
    let can = ids_of("canDemoteNow");
    if !can.is_empty() {
        lines.push(format!("  · 可直接沉（池子已有）：{}", can.join("、")));
    }
    let need = ids_of("needSubmitFirst");
    if !need.is_empty() {
        lines.push(format!("  · 要先投进池子：{}", need.join("、")));
    }
    Some(lines.join("\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memento_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE entries (
                id TEXT PRIMARY KEY, track TEXT, scope TEXT, workspace_key TEXT, agent_key TEXT,
                text TEXT, created_at INTEGER, updated_at INTEGER,
                last_recalled INTEGER, recall_count INTEGER
            );",
        )
        .unwrap();
        c
    }

    fn pool_db() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT, summary TEXT, category TEXT, status TEXT DEFAULT 'active');",
        )
        .unwrap();
        c
    }

    #[test]
    fn 抠最后一个日期() {
        // 三种写法都要认
        assert!(last_date_in("2026-12-06 的事").is_some());
        assert!(last_date_in("2026/12/6").is_some());
        assert!(last_date_in("2026年12月6日").is_some());
        // 多个日期取最大的
        let a = last_date_in("2025-01-01 和 2026-12-06").unwrap();
        let b = last_date_in("2026-12-06").unwrap();
        assert_eq!(a, b, "应当取较晚那个");
        // 认不出来返回 None
        assert!(last_date_in("没有日期").is_none());
    }

    #[test]
    fn 关键词从方括号里抠() {
        assert_eq!(key_of("【沙箱·权限】被拒了"), "沙箱");
        assert_eq!(key_of("【成本、省钱】"), "成本");
        // 没有方括号取第一句前 12 字
        assert_eq!(key_of("这是一句话。后面还有"), "这是一句话");
    }

    #[test]
    fn 有下家的分数更高() {
        let m = memento_db();
        let p = pool_db();
        let now = 1_800_000_000_000i64;

        // 有下家
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('a','【沙箱】权限被拒的事',?1,?1)",
            rusqlite::params![now - 100 * DAY_MS],
        )
        .unwrap();
        p.execute("INSERT INTO items (id,title) VALUES (1,'沙箱权限判据')", []).unwrap();

        // 没下家
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('b','【别的】另一件事',?1,?1)",
            rusqlite::params![now - 100 * DAY_MS],
        )
        .unwrap();

        let rows = analyze_resident(&m, &p, 30, now).unwrap();
        let a = rows.iter().find(|r| r["id"] == "a").unwrap();
        let b = rows.iter().find(|r| r["id"] == "b").unwrap();
        assert!(
            a["demoteScore"].as_i64().unwrap() > b["demoteScore"].as_i64().unwrap(),
            "有下家的分数应当更高：a={} b={}",
            a["demoteScore"],
            b["demoteScore"]
        );
        assert_eq!(
            a["poolMatches"].as_array().unwrap().len(),
            1,
            "应当匹配到 1 个下家"
        );
    }

    #[test]
    fn 大条目加分() {
        let m = memento_db();
        let p = pool_db();
        let now = 1_800_000_000_000i64;

        let big = "x".repeat(700);
        let small = "y".repeat(50);
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('big',?1,?2,?2)",
            rusqlite::params![big, now],
        )
        .unwrap();
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('small',?1,?2,?2)",
            rusqlite::params![small, now],
        )
        .unwrap();

        let rows = analyze_resident(&m, &p, 30, now).unwrap();
        let big_score = rows.iter().find(|r| r["id"] == "big").unwrap()["demoteScore"]
            .as_i64()
            .unwrap();
        let small_score = rows.iter().find(|r| r["id"] == "small").unwrap()["demoteScore"]
            .as_i64()
            .unwrap();
        assert!(big_score > small_score, "大条目应当加分：{big_score} vs {small_score}");
    }

    #[test]
    fn 陈年日期加分() {
        let m = memento_db();
        let p = pool_db();
        let now = 1_800_000_000_000i64;
        // 正文里最新日期是 2020 年
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('old','这事发生在 2020-01-01',?1,?1)",
            rusqlite::params![now],
        )
        .unwrap();
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('fresh','没有日期的内容',?1,?1)",
            rusqlite::params![now],
        )
        .unwrap();

        let rows = analyze_resident(&m, &p, 30, now).unwrap();
        let old = rows.iter().find(|r| r["id"] == "old").unwrap();
        assert!(
            old["demoteScore"].as_i64().unwrap() >= 20,
            "陈年日期应当至少加 20 分：{}",
            old["demoteScore"]
        );
        assert!(
            old["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r.as_str().unwrap_or("").contains("天前")),
            "应当给出「正文最新日期已是 N 天前」的理由"
        );
    }

    #[test]
    fn 阈值把结果分成两组() {
        let m = memento_db();
        let p = pool_db();
        let now = 1_800_000_000_000i64;
        // 有下家 + 很久没改 ⇒ 分数高
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('high','【沙箱】很老的内容',?1,?1)",
            rusqlite::params![now - 100 * DAY_MS],
        )
        .unwrap();
        p.execute("INSERT INTO items (id,title) VALUES (1,'沙箱判据')", []).unwrap();
        // 没下家 + 刚改 ⇒ 分数低
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('low','【全新】刚写的',?1,?1)",
            rusqlite::params![now],
        )
        .unwrap();

        let all = analyze_resident(&m, &p, 30, now).unwrap();
        let r = resident_reminders(&all, 50);
        assert_eq!(r["count"], 1, "只有高分那条该进提醒：{r}");
        assert_eq!(
            r["canDemoteNow"].as_array().unwrap().len(),
            1,
            "高分那条有下家 ⇒ 可直接沉"
        );
        assert_eq!(r["needSubmitFirst"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn iso时间戳算不出天数要给null不是0() {
        // ⚠️⚠️ 这条防的是一个实测撞到的真差异。
        //
        //    memento 库的 `updated_at` 那一列里**混着两种类型**：
        //      · 数字（毫秒时间戳）
        //      · ISO 字符串（`"2026-09-27T20:18:17.779Z"`）
        //
        //    旧 Node 读出来是 JS 值，`Number("2026-09-27T...")` 得 **NaN**，
        //    于是 `daysSinceUpdate` 成了 `null`（JSON 里 NaN 序列化成 null）。
        //
        //    我的第一版把这一列按 `Option<i64>` 读，读失败返回 None，
        //    然后又用 `unwrap_or(now)` 兜底 ⇒ 算成"刚改过 0 天" ⇒ 那条**从结果里消失**
        //    （实测 Node 15 条、Rust 14 条，少的就是这条）。
        //
        //    正确做法：算不出来就给 None/null，与 Node 完全同效。
        let m = memento_db();
        let p = pool_db();
        let now = 1_800_000_000_000i64;
        m.execute(
            "INSERT INTO entries (id,text,created_at,updated_at) VALUES ('iso','【某条】内容',?1,?2)",
            rusqlite::params![now, "2026-09-27T20:18:17.779Z"],
        )
        .unwrap();

        let rows = analyze_resident(&m, &p, 30, now).unwrap();
        assert_eq!(rows.len(), 1, "那条被漏掉了：{rows:?}");
        assert!(
            rows[0]["daysSinceUpdate"].is_null(),
            "ISO 字符串应当算成 null（与 JS 的 NaN→null 同效），实际是 {}",
            rows[0]["daysSinceUpdate"]
        );
    }

    #[test]
    fn 提示文本只在有结果时给() {
        let empty = json!({ "count": 0 });
        assert_eq!(render_resident_hint(&empty), None);

        let some = json!({
            "count": 2,
            "canDemoteNow": [{ "id": "abcdefgh12345" }],
            "needSubmitFirst": [{ "id": "zyxwvuts54321" }],
        });
        let t = render_resident_hint(&some).unwrap();
        assert!(t.contains("2 条"), "条数不对：{t}");
        assert!(t.contains("abcdefgh"), "id 没截到 8 位：{t}");
    }
}
