//! 老条目：「可能已经过期、值得去核一遍」的那些。
//!
//! ⚠️ 2026-12-06 新增。正本＝旧 Node `lib/items.mjs` 的 `listStale`。
//!
//! 用户 2026-10-31 要的：「翻到过期的就该去改，所以得能先把老的捞出来」。
//!
//! ⚠️⚠️ 排序依据是**正文里最后提到的日期**，取不到才退回 `mtime`。为什么：
//!    `mtime` 大面积不可信 —— 它最早也是"导入那天"，永远压过正文里的旧日期，
//!    于是所有条目看起来一样新，这个接口就白算了。
//!
//! ⚠️ 但这仍**不精确**：正文里的日期可能是"引用别处的日期"。
//!    所以这个接口只是**给候选**，到底算不算过期得人读一眼正文自己判断。
//!    别把它当"过期判定器"。

use rusqlite::Connection;
use serde_json::{json, Value};

/// 从一段文字里找**最后提到的日期**（`YYYY-MM-DD`）。
///
/// 拿不到返回 None。多个日期取字符串最大的那个（ISO 格式下字典序＝时间序）。
pub fn last_mentioned_date(text: &str) -> Option<String> {
    // 与旧 Node 的正则等价：`\b20\d{2}-\d{2}-\d{2}\b`
    // ⚠️ 手工扫而不是引 regex crate：这里只要"20 开头 + 两位-两位-两位"，
    //    而且必须**两边都是边界**（前后不能紧贴字母数字），手写更直观。
    let b: Vec<char> = text.chars().collect();
    let is_d = |c: char| c.is_ascii_digit();
    let mut found: Vec<String> = Vec::new();
    let mut i = 0usize;
    while i + 10 <= b.len() {
        let ok = b[i] == '2'
            && b[i + 1] == '0'
            && is_d(b[i + 2])
            && is_d(b[i + 3])
            && b[i + 4] == '-'
            && is_d(b[i + 5])
            && is_d(b[i + 6])
            && b[i + 7] == '-'
            && is_d(b[i + 8])
            && is_d(b[i + 9]);
        if ok {
            // 左边界：前一个字符不能是「单词字符」。
            // ⚠️ **下划线也算单词字符** —— JS 正则的 `\b` 是 `[A-Za-z0-9_]` 的边界，
            //    所以 `_2026-12-06_` **不**匹配。第一版我用 `is_alphanumeric()` 判，
            //    把下划线当成了分隔符，行为和 Node 不一致。
            let word = |c: char| c.is_alphanumeric() || c == '_';
            let left_ok = i == 0 || !word(b[i - 1]);
            let right_ok = i + 10 >= b.len() || !word(b[i + 10]);
            if left_ok && right_ok {
                found.push(b[i..i + 10].iter().collect());
                i += 10;
                continue;
            }
        }
        i += 1;
    }
    found.sort();
    found.pop()
}

/// 距今多少天（按自然日算，不是按小时）。
///
/// ⚠️ 用 `(today - t) / 86400000` 向下取整 —— 与旧 Node 同口径。
///    按自然日算意味着"昨天下午"和"昨天凌晨"都算 1 天，这对"过期多久"是对的。
fn age_days(date: &str, today: chrono::NaiveDate) -> Option<i64> {
    let d = date.get(0..10)?;
    let t = chrono::NaiveDate::parse_from_str(d, "%Y-%m-%d").ok()?;
    Some((today - t).num_days())
}

/// 查老条目。
///
/// - `days`：只返回"距今超过 N 天"的
/// - `category`：只看某个类目
/// - `include_archived`：默认排除 `archived`
/// - `domain`：`memory`（默认）／`handover`／`all`
pub fn list_stale(
    db: &Connection,
    limit: usize,
    category: Option<&str>,
    days: Option<i64>,
    include_archived: bool,
    domain: &str,
) -> Vec<Value> {
    let mut where_sql = vec![if include_archived {
        "1=1".to_string()
    } else {
        "status != 'archived'".to_string()
    }];
    let mut args: Vec<String> = Vec::new();
    // ⭐ 分域：默认只查记忆（交接是流水账，天天在变，不该混进"过期条目"）
    if !domain.is_empty() && domain != "all" {
        where_sql.push("COALESCE(domain,'memory') = ?".to_string());
        args.push(domain.to_string());
    }
    if let Some(c) = category {
        where_sql.push("category = ?".to_string());
        args.push(c.to_string());
    }

    let sql = format!(
        "SELECT id, title, category, tag, mtime, summary, status, body, COALESCE(domain,'memory')
         FROM items WHERE {}",
        where_sql.join(" AND ")
    );
    let Ok(mut stmt) = db.prepare(&sql) else {
        return Vec::new();
    };
    let rows: Vec<_> = stmt
        .query_map(rusqlite::params_from_iter(args.iter()), |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, String>(6).unwrap_or_else(|_| "active".into()),
                r.get::<_, Option<String>>(7)?,
            ))
        })
        .map(|it| it.flatten().collect())
        .unwrap_or_default();

    let today = chrono::Local::now().date_naive();
    let mut scored: Vec<Value> = rows
        .into_iter()
        .map(|(id, title, category, tag, mtime, summary, status, body)| {
            let text = format!("{} {}", title, body.unwrap_or_default());
            let in_text = last_mentioned_date(&text);
            // ⭐ 优先用正文里提到的日期；正文没日期才退回 mtime。
            //    ⚠️ 别取「两者里较新的」—— mtime 永远压过正文里的老日期，等于白算（旧 Node 踩过）。
            let content_date = in_text.clone().or(mtime.clone());
            let from = if in_text.is_some() { "正文" } else { "mtime" };
            let age = content_date.as_deref().and_then(|d| age_days(d, today));
            json!({
                "id": id,
                "title": title,
                "category": category,
                "tag": tag,
                "status": status,
                "summary": summary,
                "mtime": mtime,
                "contentDate": content_date,
                "dateFrom": from,
                "ageDays": age,
            })
        })
        .collect();

    if let Some(min_days) = days {
        scored.retain(|s| {
            s.get("ageDays")
                .and_then(|v| v.as_i64())
                .map(|a| a >= min_days)
                .unwrap_or(false)
        });
    }

    // 按日期升序（最老在前）；没日期的排最后，同日按 id
    scored.sort_by(|a, b| {
        let ca = a.get("contentDate").and_then(|v| v.as_str());
        let cb = b.get("contentDate").and_then(|v| v.as_str());
        match (ca, cb) {
            (None, None) => {
                a.get("id").and_then(|v| v.as_i64()).unwrap_or(0)
                    .cmp(&b.get("id").and_then(|v| v.as_i64()).unwrap_or(0))
            }
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(x), Some(y)) => x.cmp(y).then_with(|| {
                a.get("id").and_then(|v| v.as_i64()).unwrap_or(0)
                    .cmp(&b.get("id").and_then(|v| v.as_i64()).unwrap_or(0))
            }),
        }
    });

    scored.truncate(limit.min(500));
    scored
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;

    #[test]
    fn 取最后一个日期() {
        assert_eq!(
            last_mentioned_date("2026-01-01 开始，2026-12-06 结束").as_deref(),
            Some("2026-12-06")
        );
        // 只有 20 开头的才认
        assert_eq!(last_mentioned_date("1999-01-01 的事"), None);
        assert_eq!(last_mentioned_date("没有日期"), None);
    }

    #[test]
    fn 边界要卡住() {
        // ⚠️ 前后紧贴字母数字的不算（`\b` 的语义）
        assert_eq!(last_mentioned_date("x2026-12-06x"), None);
        assert_eq!(last_mentioned_date("_2026-12-06_"), None);
        // 正常分隔的算
        assert_eq!(last_mentioned_date("在 2026-12-06 那天").as_deref(), Some("2026-12-06"));
        // 行首行尾也算
        assert_eq!(last_mentioned_date("2026-12-06").as_deref(), Some("2026-12-06"));
    }

    #[test]
    fn 年龄按自然日算() {
        let today = chrono::NaiveDate::from_ymd_opt(2026, 12, 6).unwrap();
        assert_eq!(age_days("2026-12-06", today), Some(0));
        assert_eq!(age_days("2026-12-05", today), Some(1));
        assert_eq!(age_days("2026-11-06", today), Some(30));
        // 坏日期返回 None，不是 0 —— 0 会让它看起来"刚更新过"
        assert_eq!(age_days("乱码", today), None);
    }

    #[test]
    fn 正文日期优先于mtime() {
        // ⚠️ 这条是"sortStale 白算"那个坑的判据：
        //    正文里写着 2025-01-01，mtime 是 2026-12-01（导入那天）——
        //    必须认 2025-01-01（老），不能被 mtime 带新。
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                tag TEXT, mtime TEXT, summary TEXT, status TEXT DEFAULT 'active',
                body TEXT, domain TEXT DEFAULT 'memory'
            );",
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id,title,body,mtime) VALUES (1,'老事','这事发生在 2025-01-01','2026-12-01')",
            [],
        )
        .unwrap();

        let out = list_stale(&db, 10, None, None, false, "memory");
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["contentDate"], "2025-01-01", "被 mtime 带新了");
        assert_eq!(out[0]["dateFrom"], "正文");
        assert!(
            out[0]["ageDays"].as_i64().unwrap_or(0) > 300,
            "年龄算小了：{}",
            out[0]["ageDays"]
        );
    }

    #[test]
    fn 没有正文日期才退回mtime() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                tag TEXT, mtime TEXT, summary TEXT, status TEXT DEFAULT 'active',
                body TEXT, domain TEXT DEFAULT 'memory'
            );",
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id,title,body,mtime) VALUES (1,'没有日期','正文里没写日子','2026-12-01')",
            [],
        )
        .unwrap();

        let out = list_stale(&db, 10, None, None, false, "memory");
        assert_eq!(out[0]["contentDate"], "2026-12-01");
        assert_eq!(out[0]["dateFrom"], "mtime");
    }

    #[test]
    fn 归档默认不列出来() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                tag TEXT, mtime TEXT, summary TEXT, status TEXT DEFAULT 'active',
                body TEXT, domain TEXT DEFAULT 'memory'
            );",
        )
        .unwrap();
        db.execute("INSERT INTO items (id,title,status,mtime) VALUES (1,'活的','active','2026-01-01')", []).unwrap();
        db.execute("INSERT INTO items (id,title,status,mtime) VALUES (2,'归档的','archived','2025-01-01')", []).unwrap();

        let out = list_stale(&db, 10, None, None, false, "memory");
        assert_eq!(out.len(), 1, "归档的默认不该出现：{out:?}");

        let with_arch = list_stale(&db, 10, None, None, true, "memory");
        assert_eq!(with_arch.len(), 2, "显式要归档时应当都出来");
    }

    #[test]
    fn days筛掉不够老的() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                tag TEXT, mtime TEXT, summary TEXT, status TEXT DEFAULT 'active',
                body TEXT, domain TEXT DEFAULT 'memory'
            );",
        )
        .unwrap();
        let today = chrono::Local::now().date_naive();
        let fresh = today.format("%Y-%m-%d").to_string();
        let old = (today - chrono::Duration::days(400)).format("%Y-%m-%d").to_string();
        db.execute("INSERT INTO items (id,title,mtime) VALUES (1,'新的',?1)", params![fresh]).unwrap();
        db.execute("INSERT INTO items (id,title,mtime) VALUES (2,'老的',?1)", params![old]).unwrap();

        let out = list_stale(&db, 10, None, Some(180), false, "memory");
        assert_eq!(out.len(), 1, "只有超过 180 天的该留下：{out:?}");
        assert_eq!(out[0]["id"], 2);
    }

    #[test]
    fn 域名过滤生效() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                tag TEXT, mtime TEXT, summary TEXT, status TEXT DEFAULT 'active',
                body TEXT, domain TEXT DEFAULT 'memory'
            );",
        )
        .unwrap();
        db.execute("INSERT INTO items (id,title,mtime,domain) VALUES (1,'记忆','2026-01-01','memory')", []).unwrap();
        db.execute("INSERT INTO items (id,title,mtime,domain) VALUES (2,'交接','2026-01-01','handover')", []).unwrap();

        let mem = list_stale(&db, 10, None, None, false, "memory");
        assert_eq!(mem.len(), 1, "默认只查记忆：{mem:?}");
        assert_eq!(mem[0]["id"], 1);

        let all = list_stale(&db, 10, None, None, false, "all");
        assert_eq!(all.len(), 2, "domain=all 应当都出来");
    }
}
