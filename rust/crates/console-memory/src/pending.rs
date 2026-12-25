//! `/pending` —— 待提炼的候选簇。
//!
//! ⚠️ 2026-12-06 新增。正本＝旧 Node `index.mjs` 里 `path === '/pending'` 那段。
//!
//! ⚠️⚠️ 关键设计（旧 Node 注释原文）：
//!    **类目 ≠ 簇**。实测「项目流水」926 条会被当成一个"簇"，但它们讲的是
//!    互不相干的事。所以类目内还要再做一层按**标题 bigram Jaccard** 的贪心聚类
//!    （单链接，代表比成员）。
//!
//! 这一步**不调模型**：挑料是纯 SQL + 字符串相似度，抽规律才需要模型。

use rusqlite::Connection;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};

/// 标题的 bigram 集合（只留汉字/字母/数字，转小写）。
///
/// ⚠️ 与旧 Node 的 `bg()` 逐字一致：先 `replace(/[^\u4e00-\u9fa5a-z0-9]/gi, '')`
///    去掉所有标点空白，再取相邻两字。
fn bigrams(s: &str) -> HashSet<String> {
    let t: String = s
        .chars()
        .filter(|c| {
            // 汉字（CJK 统一表意）、ASCII 字母数字
            matches!(*c, '\u{4e00}'..='\u{9fa5}') || c.is_ascii_alphanumeric()
        })
        .flat_map(|c| c.to_lowercase())
        .collect();
    let ch: Vec<char> = t.chars().collect();
    let mut out = HashSet::new();
    if ch.len() < 2 {
        return out;
    }
    for i in 0..ch.len() - 1 {
        out.insert(format!("{}{}", ch[i], ch[i + 1]));
    }
    out
}

/// Jaccard 相似度
fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.iter().filter(|x| b.contains(*x)).count();
    inter as f64 / (a.len() + b.len() - inter) as f64
}

/// 一个候选簇
struct Cluster {
    gram: HashSet<String>,
    items: Vec<(i64, String)>,
}

/// 待提炼的主查询。
pub fn pending(
    db: &Connection,
    min_cluster: usize,
    max_clusters: usize,
    only_cat: &str,
    sim: f64,
    ids_param: Option<&str>,
    brief: bool,
) -> Value {
    // ① 先取候选
    let mut sql = String::from(
        "SELECT i.id, i.category, i.title, COALESCE(i.summary_head,'') AS head,
                i.importance, i.tier, i.inject_kind AS kind
         FROM items i
         WHERE i.status = 'active'
           AND i.inject_kind != 'always'
           AND COALESCE(i.domain,'memory') = 'memory'",
    );
    if !only_cat.is_empty() {
        sql.push_str(" AND i.category = ?");
    }
    sql.push_str(" ORDER BY i.category, i.id");

    let rows: Vec<(i64, String, String, String)> = {
        let Ok(mut stmt) = db.prepare(&sql) else {
            return json!({ "ok": false, "error": "查候选失败" });
        };
        let map = |r: &rusqlite::Row| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
            ))
        };
        let res = if only_cat.is_empty() {
            stmt.query_map([], map)
        } else {
            stmt.query_map(rusqlite::params![only_cat], map)
        };
        res.map(|it| it.flatten().collect()).unwrap_or_default()
    };

    // ② 按类目分组，类目内做贪心单链接聚类
    let mut by_cat: BTreeMap<String, Vec<(i64, String)>> = BTreeMap::new();
    for (id, cat, title, _head) in rows {
        by_cat.entry(cat).or_default().push((id, title));
    }

    let mut clusters: Vec<Value> = Vec::new();
    for (cat, list) in by_cat {
        let mut local: Vec<Cluster> = Vec::new();
        for (id, title) in list {
            let g = bigrams(&title);
            // 单链接：跟**已有的某个簇**相似就并进去（比的是簇代表，不是成员）
            let mut hit: Option<usize> = None;
            for (i, c) in local.iter().enumerate() {
                if jaccard(&g, &c.gram) >= sim {
                    hit = Some(i);
                    break;
                }
            }
            match hit {
                Some(i) => local[i].items.push((id, title)),
                None => local.push(Cluster {
                    gram: g,
                    items: vec![(id, title)],
                }),
            }
        }
        for c in local {
            if c.items.len() < min_cluster {
                continue;
            }
            let ids: Vec<i64> = c.items.iter().map(|(id, _)| *id).collect();
            let sample: Vec<String> = c
                .items
                .iter()
                .take(6)
                .map(|(id, t)| {
                    // ⚠️ 标题截到 38 个字符（旧 Node `slice(0, 38)`）
                    //    截断要在**字符**上做，不能在字节上做（会截坏中文）
                    let short: String = t.chars().take(38).collect();
                    format!("#{id} {short}")
                })
                .collect();
            clusters.push(json!({
                "category": cat,
                "count": c.items.len(),
                "ids": ids,
                "sample": sample,
            }));
        }
    }
    clusters.sort_by(|a, b| {
        b.get("count").and_then(|x| x.as_u64()).unwrap_or(0)
            .cmp(&a.get("count").and_then(|x| x.as_u64()).unwrap_or(0))
    });
    clusters.truncate(max_clusters);

    let total_pending: usize = clusters
        .iter()
        .map(|c| c.get("count").and_then(|x| x.as_u64()).unwrap_or(0) as usize)
        .sum();

    // ③ `?ids=1,2,3` ⇒ 导出这几条的完整内容（喂给 Marvis 出压缩稿用）
    if let Some(ids_str) = ids_param {
        let want: Vec<i64> = ids_str
            .split(',')
            .filter_map(|s| s.trim().parse::<i64>().ok())
            .collect();
        if want.is_empty() {
            return json!({ "ok": false, "error": "ids 解析为空" });
        }
        let has_scope_col: bool = db
            .prepare("PRAGMA table_info(items)")
            .ok()
            .and_then(|mut s| {
                s.query_map([], |r| r.get::<_, String>(1))
                    .ok()
                    .map(|it| it.flatten().any(|name| name == "scope"))
            })
            .unwrap_or(false);
        let scope_clause = if has_scope_col {
            " AND COALESCE(scope,'user-global') != 'agent-private'"
        } else {
            ""
        };
        let placeholders = vec!["?"; want.len()].join(",");
        let sql = format!(
            "SELECT id, title, category, COALESCE(summary,'') AS summary, COALESCE(body,'') AS body,
                    COALESCE(summary_head,'') AS head, importance
             FROM items
             WHERE id IN ({placeholders})
               AND status = 'active'
               AND COALESCE(domain,'memory') = 'memory'{scope_clause}"
        );
        let detail: Vec<Value> = db
            .prepare(&sql)
            .ok()
            .and_then(|mut stmt| {
                stmt.query_map(rusqlite::params_from_iter(want.iter()), |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "title": r.get::<_, String>(1).unwrap_or_default(),
                        "category": r.get::<_, String>(2).unwrap_or_default(),
                        "summary": r.get::<_, String>(3).unwrap_or_default(),
                        // ⚠️ 正文截到 4000 **字符**（旧 Node `slice(0, 4000)`）
                        "body": r.get::<_, String>(4).unwrap_or_default().chars().take(4000).collect::<String>(),
                        "head": r.get::<_, String>(5).unwrap_or_default(),
                        "importance": r.get::<_, Option<i64>>(6)?.unwrap_or(3),
                    }))
                })
                .ok()
                .map(|it| it.flatten().collect())
            })
            .unwrap_or_default();
        return json!({
            "ok": true,
            "count": detail.len(),
            "items": detail,
            "ask": "请把这几条压成一条（或判定它们不该合），输出 JSON：{title, summary, body, merges:[ids], drop:[ids]}；保留所有日期与关键数字，不许丢。",
        });
    }

    // ④ `?brief=1` ⇒ 只要一句话
    if brief {
        let text = if clusters.is_empty() {
            "待提炼：无".to_string()
        } else {
            let top_cat = clusters[0].get("category").and_then(|v| v.as_str()).unwrap_or("");
            let top_n = clusters[0].get("count").and_then(|v| v.as_u64()).unwrap_or(0);
            format!(
                "待提炼：{} 个簇、共 {} 条（最大簇「{}」{} 条）",
                clusters.len(),
                total_pending,
                top_cat,
                top_n
            )
        };
        return json!({
            "ok": true,
            "brief": text,
            "clusters": clusters.len(),
            "totalPending": total_pending,
        });
    }

    json!({
        "ok": true,
        "minCluster": min_cluster,
        "clusters": clusters,
        "totalPending": total_pending,
        "howto": "候选簇仅供人工核对；由指定维护者阅读同范围静态条目、核对版本和引用，再用 /maint/static-merge 预览，确认后显式提交。不得自动合并。",
        "note": "这一步不调模型；挑料是纯 SQL，抽规律才需要模型（7.5 / 7.0）",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
                status TEXT DEFAULT 'active', inject_kind TEXT DEFAULT 'none',
                domain TEXT DEFAULT 'memory', summary TEXT, summary_head TEXT,
                body TEXT, importance INTEGER DEFAULT 3, tier TEXT DEFAULT 'dynamic'
            );",
        )
        .unwrap();
        c
    }

    fn add(db: &Connection, id: i64, title: &str) {
        db.execute(
            "INSERT INTO items (id,title) VALUES (?1,?2)",
            rusqlite::params![id, title],
        )
        .unwrap();
    }

    #[test]
    fn bigram只留汉字字母数字() {
        let a = bigrams("PS 5.1 传参！");
        // "ps51传参" ⇒ bigram: ps s5 51 1传 传参
        assert!(a.contains("ps"), "字母没留：{a:?}");
        assert!(a.contains("传参"), "汉字没留：{a:?}");
        assert!(!a.contains("！"), "标点被留下了");
        assert!(!a.contains(" "), "空格被留下了");
    }

    #[test]
    fn 相似标题会聚成一簇() {
        let db = memdb();
        // ⚠️ 造数据要注意：**bigram 相似度对短标题很敏感**。
        //    第一版用的是「…的处理办法／…的判据／…怎么办」，实测
        //    jac(1,3)=0.385 < 0.4 ⇒ 第 3 条本来就聚不进来（Node 算法同样结果），
        //    于是 [2,1,1] 够不着 min=3，测试红在一个假的假设上。
        //    ⇒ 这里用真正高度重合的三条。
        add(&db, 1, "沙箱权限被拒的处理办法");
        add(&db, 2, "沙箱权限被拒的处理办法补充");
        add(&db, 3, "沙箱权限被拒的处理办法再补");
        // 一条无关的
        add(&db, 4, "完全不同的另一件事");

        let r = pending(&db, 3, 10, "", 0.4, None, false);
        let clusters = r.get("clusters").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert_eq!(clusters.len(), 1, "应当只聚出 1 簇：{r}");
        assert_eq!(clusters[0]["count"], 3, "簇里应当有 3 条");
    }

    #[test]
    fn 相似度不够的不硬凑() {
        // ⚠️ 反面判据：算法不能"随便什么都聚成一簇"。
        //    这三条只是共享"沙箱权限被拒"五个字，后半句完全不同，
        //    jac(1,3)=0.385 < 0.4 ⇒ 不该凑成 3 条一簇。
        let db = memdb();
        add(&db, 1, "沙箱权限被拒的处理办法");
        add(&db, 2, "沙箱权限被拒的判据");
        add(&db, 3, "沙箱权限被拒怎么办");

        let r = pending(&db, 3, 10, "", 0.4, None, false);
        let clusters = r.get("clusters").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert!(
            clusters.is_empty(),
            "相似度不够却硬凑成簇了：{r}（jac(1,3)=0.385 低于阈值 0.4）"
        );
    }

    #[test]
    fn 不够min条数的不算簇() {
        let db = memdb();
        // 只有 2 条相似 ⇒ 够不着 min=3 ⇒ 不该出簇
        add(&db, 1, "沙箱权限被拒的处理办法");
        add(&db, 2, "沙箱权限被拒的处理办法补充");
        let r = pending(&db, 3, 10, "", 0.4, None, false);
        let clusters = r.get("clusters").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert!(clusters.is_empty(), "不足 min 条数却出簇了：{r}");

        // 把 min 降到 2 ⇒ 同样两条就该出簇（证明上一条是"被 min 挡住了"，
        // 而不是"压根没聚起来"）
        let r2 = pending(&db, 2, 10, "", 0.4, None, false);
        let c2 = r2.get("clusters").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert_eq!(c2.len(), 1, "min=2 时应当出 1 簇：{r2}");
        assert_eq!(c2[0]["count"], 2);
    }

    #[test]
    fn 不同类目不会混成一簇() {
        // ⚠️ 这条防的是"类目边界被忽略"：
        //    两个类目里有相似标题，不该合在一起（它们的上下文完全不同）
        let db = memdb();
        for (id, title) in [
            (1, "沙箱权限被拒的处理办法"),
            (2, "沙箱权限被拒的处理办法补充"),
            (3, "沙箱权限被拒的处理办法再补"),
        ] {
            db.execute(
                "INSERT INTO items (id,title,category) VALUES (?1,?2,'甲')",
                rusqlite::params![id, title],
            )
            .unwrap();
        }
        for (id, title) in [
            (4, "沙箱权限被拒的处理办法"),
            (5, "沙箱权限被拒的处理办法补充"),
            (6, "沙箱权限被拒的处理办法再补"),
        ] {
            db.execute(
                "INSERT INTO items (id,title,category) VALUES (?1,?2,'乙')",
                rusqlite::params![id, title],
            )
            .unwrap();
        }

        let r = pending(&db, 3, 10, "", 0.4, None, false);
        let clusters = r.get("clusters").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert_eq!(clusters.len(), 2, "应当按类目分成 2 簇：{r}");
        for c in &clusters {
            assert_eq!(c["count"], 3, "每簇各 3 条（没跨类目混）");
        }
    }

    #[test]
    fn 永久层不进候选() {
        // ⚠️ `inject_kind='always'` 是永久层，永远不需要提炼
        let db = memdb();
        for (id, title) in [
            (1, "沙箱权限被拒的处理办法"),
            (2, "沙箱权限被拒的处理办法补充"),
            (3, "沙箱权限被拒的处理办法再补"),
        ] {
            db.execute(
                "INSERT INTO items (id,title,inject_kind) VALUES (?1,?2,'always')",
                rusqlite::params![id, title],
            )
            .unwrap();
        }
        let r = pending(&db, 3, 10, "", 0.4, None, false);
        let clusters = r.get("clusters").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert!(clusters.is_empty(), "永久层被当成待提炼候选了：{r}");
    }

    #[test]
    fn brief只要一句话() {
        let db = memdb();
        add(&db, 1, "沙箱权限被拒的处理办法");
        add(&db, 2, "沙箱权限被拒的处理办法补充");
        add(&db, 3, "沙箱权限被拒的处理办法再补");

        let r = pending(&db, 3, 10, "", 0.4, None, true);
        assert_eq!(r["ok"], true);
        assert!(r.get("brief").and_then(|v| v.as_str()).is_some(), "brief 没给：{r}");
        assert_eq!(r["clusters"], 1);
        assert_eq!(r["totalPending"], 3);
    }

    #[test]
    fn ids能导出完整内容() {
        let db = memdb();
        for (id, title) in [
            (1, "沙箱权限被拒的处理办法"),
            (2, "沙箱权限被拒的处理办法补充"),
            (3, "沙箱权限被拒的处理办法再补"),
        ] {
            db.execute(
                "INSERT INTO items (id,title,body) VALUES (?1,?2,?3)",
                rusqlite::params![id, title, format!("{title} 的正文内容")],
            )
            .unwrap();
        }
        let r = pending(&db, 3, 10, "", 0.4, Some("1,2"), false);
        assert_eq!(r["ok"], true);
        assert_eq!(r["count"], 2, "应当导出 2 条：{r}");
        let items = r.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        assert!(items[0].get("ask").is_none());
        assert!(items[0].get("body").and_then(|v| v.as_str()).unwrap_or("").contains("正文"));
        // ask 提示要在顶层
        assert!(r.get("ask").and_then(|v| v.as_str()).is_some(), "缺 ask 提示：{r}");
    }

    #[test]
    fn 空ids要报错() {
        let db = memdb();
        let r = pending(&db, 3, 10, "", 0.4, Some("abc"), false);
        assert_eq!(r["ok"], false, "ids 解析为空却没报错：{r}");
    }

    #[test]
    fn 超长标题按字符截断() {
        // ⚠️ 截断必须在**字符**上做。按字节截会把中文劈成半个字
        let db = memdb();
        let long = "沙箱权限被拒的处理办法".repeat(10); // 110 字
        for id in 1..=3 {
            db.execute(
                "INSERT INTO items (id,title) VALUES (?1,?2)",
                rusqlite::params![id, long.clone()],
            )
            .unwrap();
        }
        let r = pending(&db, 3, 10, "", 0.4, None, false);
        let clusters = r.get("clusters").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let sample = clusters[0]["sample"].as_array().cloned().unwrap_or_default();
        let s = sample[0].as_str().unwrap_or("");
        // "#1 " 加 38 个字符
        let title_part = s.trim_start_matches("#1 ");
        assert_eq!(title_part.chars().count(), 38, "标题没截到 38 字符：{s}");
    }
}
