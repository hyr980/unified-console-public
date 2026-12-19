//! 热度与遗忘曲线：`/heat`、`/forgetting`。
//!
//! 正本＝旧 Node `lib/heat.mjs` + `index.mjs` 里那两段（搜 `path === '/heat'`）。
//!
//! ⚠️⚠️ 这个文件里唯一"难"的东西是 **FSRS-6 的可提取性公式**，而它必须
//!    逐位对齐 `ts-fsrs@6.0.0`，不能"我按论文推一遍"。理由很实际：
//!    `/heat` 的 `strength`/`recallNow` 和 `/forgetting` 的整条曲线都是
//!    **这个公式的输出**，差一点点就是两个数，测试也没法判"差不多"。
//!
//!    所以下面每一个常量、每一次 `roundTo` 的位置，都是从
//!    `node_modules/ts-fsrs/dist/fsrs-6-*.mjs` 与 `index.mjs` 里抄下来的，
//!    包括那个看着多余、但确实存在的「先 round 8 位、再 toFixed(4)」两段取整。
//!
//! ⚠️ 另一件必须照抄的事：`forgettingCurve()` 里**绝不能乘 READ_SCALE**。
//!    正本注释点过这个坑：READ_SCALE 是给 `heatScore()` 放大分数可见度的，
//!    而曲线里的 stability 有物理含义（天）—— 放大 12 倍会算出 2500 天半衰期。

use crate::jscompat::{js_number, locale_zh_cn};
use rusqlite::Connection;
use serde_json::{json, Value};

// ───────────────────────── FSRS-6 常量与公式 ─────────────────────────

/// FSRS-6 的衰退指数（`fsrs-6-*.mjs` 的 `FSRS6_DECAY`）
const FSRS6_DECAY: f64 = 0.1542;

/// `heat.mjs` 的 `READ_SCALE`：稳定度 × 12 再映射，让"读过几次"能立刻看出差别
const READ_SCALE: f64 = 12.0;

/// `Math.round` 语义的取整（`.round()` 在 Rust 里是"远离零"，对正数与 JS 一致）
fn round_to(x: f64, decimals: i32) -> f64 {
    let f = 10f64.powi(decimals);
    (x * f).round() / f
}

/// `computeDecayFactor()` 的返回：`(decay, factor)`
///
/// 正本：`decay = -w20`（w20 默认 0.1542），`factor = roundTo(exp(ln(0.9)/decay) - 1, 8)`。
/// ⚠️ factor **必须 round 到 8 位** —— 它参与后面每一次乘法，不 round 的话
///    与 Node 的差距会在 4 位小数上露出来。
fn decay_factor() -> (f64, f64) {
    let decay = -FSRS6_DECAY;
    let factor = round_to((0.9f64.ln() / decay).exp() - 1.0, 8);
    (decay, factor)
}

/// `algo.forgetting_curve(elapsed_days, stability)` —— `R(t,S) = (1 + factor·t/S)^decay`
///
/// ⚠️ 这一步内部还有一次 `roundTo(.., 8)`（`fsrs-6-*.mjs` 的 `forgetting_curve`），
///    不是我们额外加的。
fn fsrs_forgetting_curve(elapsed_days: f64, stability: f64) -> f64 {
    let (decay, factor) = decay_factor();
    round_to((1.0 + factor * elapsed_days / stability).powf(decay), 8)
}

/// `heat.mjs` 的 `retrievability(stability, elapsedDays)`。
///
/// ⚠️⚠️ 这里有个极容易做错的细节（正本注释专门写了）：
///    `f.retrievability(card, now)` **不吃我们传的 `elapsed_days` 字段**，
///    它拿 `card.last_review` 和 `now` 现算：`t = floor((now - last_review) / 864e5)`，
///    再夹到 ≥0。正本于是把 `last_review` 设成 `now - elapsedDays 天` 来"喂"这个值。
///
///    所以等价实现是：`last = trunc(now - elapsed*86400000)`，
///    `t = max(floor((now - last)/86400000), 0)`。**不是**直接用 elapsed。
///    差别只在非整数天时露头，而折半查找那一段传的全是小数天。
///
/// ⚠️ `stability` 为 0/负 ⇒ 直接 0（正本 `if (!stability || stability <= 0) return 0`）。
pub fn retrievability(stability: f64, elapsed_days: f64, now_ms: i64) -> f64 {
    if stability <= 0.0 || !stability.is_finite() {
        return 0.0;
    }
    let elapsed = if elapsed_days.is_finite() { elapsed_days.max(0.0) } else { 0.0 };
    // `new Date(value)` 对小数毫秒是 ToIntegerOrInfinity（向零截断）
    let last = (now_ms as f64 - elapsed * 86_400_000.0) as i64;
    let diff = (now_ms - last) as f64 / 86_400_000.0;
    let t = diff.floor().max(0.0);
    // `+Number(...).toFixed(4)`
    round_to(fsrs_forgetting_curve(t, stability), 4)
}

/// `heat.mjs` 的 `heatScore(row)` —— 记忆强度分（0~1）
pub fn heat_score(stability: Option<f64>, last_review: Option<i64>, now_ms: i64) -> f64 {
    let Some(s) = stability else { return 0.0 };
    if s == 0.0 || !s.is_finite() {
        return 0.0;
    }
    let s = s * READ_SCALE;
    let base = 1.0 - (-s / 30.0).exp();
    let fresh = match last_review {
        Some(lr) => (-((now_ms - lr) as f64 / 86_400_000.0) / 180.0).exp(),
        None => 1.0,
    };
    base * fresh
}

/// `heatStats(db)`
pub fn heat_stats(db: &Connection) -> Value {
    let row = db
        .query_row(
            "SELECT COUNT(*) AS total,
                    SUM(CASE WHEN review_cnt > 0 THEN 1 ELSE 0 END) AS touched,
                    AVG(stability) AS avgS,
                    MAX(stability) AS maxS
             FROM heat",
            [],
            |r| {
                Ok((
                    r.get::<_, i64>(0).unwrap_or(0),
                    r.get::<_, Option<i64>>(1).unwrap_or(None),
                    r.get::<_, Option<f64>>(2).unwrap_or(None),
                    r.get::<_, Option<f64>>(3).unwrap_or(None),
                ))
            },
        )
        .unwrap_or((0, None, None, None));
    let (total, touched, avg_s, max_s) = row;
    // `r.total || 0` / `(r.total||0) - (r.touched||0)`：SUM/AVG 在空表上是 NULL
    let total = total as f64;
    let touched = touched.unwrap_or(0) as f64;
    json!({
        "total": jnum(total),
        "touched": jnum(touched),
        "untouched": jnum(total - touched),
        "avgStability": jnum(round_to(avg_s.unwrap_or(0.0), 2)),
        "maxStability": jnum(round_to(max_s.unwrap_or(0.0), 2)),
    })
}

/// `heatRanking(db, limit)` —— 全库热度排行，**两个维度分开给**
///
/// ⚠️ 排序是 `ORDER BY COALESCE(i.read_count,0) DESC, h.stability DESC`，
///    **没有第三级 tiebreak**。这意味着并列条目的先后由 SQLite 自己决定 ——
///    两边用同一条 SQL 才谈得上一致，所以这里一个字都不改。
pub fn heat_ranking(db: &Connection, limit: i64, now_ms: i64) -> Vec<Value> {
    let mut out = Vec::new();
    let Ok(mut stmt) = db.prepare(
        "SELECT h.item_id AS id, h.stability, h.difficulty, h.last_review, h.review_cnt, h.hits,
                i.title, i.category, i.status, i.read_count, i.read_at
         FROM heat h JOIN items i ON i.id = h.item_id
         WHERE i.status != 'archived'
         ORDER BY COALESCE(i.read_count,0) DESC, h.stability DESC
         LIMIT ?",
    ) else {
        return out;
    };
    let Ok(rows) = stmt.query_map([limit], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, Option<f64>>(1)?,
            r.get::<_, Option<f64>>(2)?,
            r.get::<_, Option<i64>>(3)?,
            r.get::<_, Option<i64>>(4)?,
            r.get::<_, Option<String>>(6).unwrap_or(None),
            r.get::<_, Option<String>>(7).unwrap_or(None),
            r.get::<_, Option<i64>>(9).unwrap_or(None),
            r.get::<_, Option<i64>>(10).unwrap_or(None),
        ))
    }) else {
        return out;
    };
    for (id, stability, difficulty, last_review, review_cnt, title, category, read_count, read_at) in
        rows.flatten()
    {
        let stability = stability.unwrap_or(0.0);
        // ③ 现在还记得的概率 —— ⚠️ 用**原始** stability，不乘 READ_SCALE
        let recall_now = if stability != 0.0 {
            let elapsed = match last_review {
                Some(lr) => (now_ms - lr) as f64 / 86_400_000.0,
                None => 0.0,
            };
            jnum(retrievability(stability, elapsed, now_ms))
        } else {
            Value::Null
        };
        out.push(json!({
            "id": id,
            "title": title.unwrap_or_default(),
            "category": category.unwrap_or_default(),
            // ① 被读过几次（简单计数，对应 2.0 的 recall_count）
            "readTimes": review_cnt.unwrap_or(0),
            "readCount": read_count.unwrap_or(0),
            "lastRead": match read_at {
                Some(ms) => json!(locale_zh_cn(ms)),
                None => Value::Null,
            },
            // ② 记忆强度（FSRS 稳定性）
            "stability": jnum(round_to(stability, 2)),
            "difficulty": jnum(round_to(difficulty.unwrap_or(0.0), 2)),
            "strength": jnum(round_to(heat_score(Some(stability), last_review, now_ms), 4)),
            "recallNow": recall_now,
        }));
    }
    out
}

/// `forgettingCurve(row, { days })`
///
/// `row` 为 None（没有 heat 行）或 `stability` 为假值 ⇒ `{known:false, note}`。
pub fn forgetting_curve(stability: Option<f64>, last_review: Option<i64>, days: &[f64], now_ms: i64) -> Value {
    let Some(stability) = stability.filter(|s| *s != 0.0 && s.is_finite()) else {
        return json!({
            "known": false,
            "note": "这条从没被读过，没有稳定性数据，算不出遗忘曲线",
        });
    };
    // ⚠️ 原始值，不放大（见文件头）
    let last = last_review.unwrap_or(now_ms);
    let elapsed = ((now_ms - last) as f64 / 86_400_000.0).max(0.0);
    let now = retrievability(stability, elapsed, now_ms);
    let future: Vec<Value> = days
        .iter()
        .map(|d| {
            json!({
                "afterDays": jnum(*d),
                "retrievability": jnum(retrievability(stability, elapsed + d, now_ms)),
            })
        })
        .collect();

    // 找到「掉到 50%」大概是第几天（从 0 起二分总天数，避免已衰减条目被 elapsed 下界抬高）
    let mut lo = 0.0;
    let mut hi = 3650.0;
    for _ in 0..40 {
        let mid = (lo + hi) / 2.0;
        if retrievability(stability, mid, now_ms) > 0.5 {
            lo = mid;
        } else {
            hi = mid;
        }
    }

    json!({
        "known": true,
        "stabilityDays": jnum(round_to(stability, 2)),
        "elapsedDays": jnum(round_to(elapsed, 2)),
        "now": jnum(now),
        "halfLifeDays": jnum(round_to((lo + hi) / 2.0, 1)),
        "future": future,
        "note": "R(t) = (1 + factor·t/S)^decay，FSRS-6 原公式（不自己推）；S＝稳定性（天，未放大）",
    })
}

/// 整数字面量输出成 JSON 整数 —— `JSON.stringify(3)` 是 `3`，不是 `3.0`
fn jnum(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// `findByIdEitherDb({db, handoverDb}, id)` —— 先主库、再交接库
fn find_id_either(main: &Connection, handover: &Connection, id: i64) -> Option<&'static str> {
    let in_main: Option<i64> = main.query_row("SELECT id FROM items WHERE id = ?", [id], |r| r.get(0)).ok();
    if in_main.is_some() {
        return Some("mem.db");
    }
    let in_ho: Option<i64> = handover.query_row("SELECT id FROM items WHERE id = ?", [id], |r| r.get(0)).ok();
    if in_ho.is_some() {
        return Some("handover.db");
    }
    None
}

/// `limit` 参数：`Math.min(Number(get('limit') || 20), 200)`
///
/// `Ok` 是能绑进 LIMIT 的整数；`Err` 是 JS 那边会得到 NaN/小数 ⇒ SQLite `datatype mismatch` ⇒ 500。
///
/// ⚠️ 交给 `jscompat::limit_arg` 算，别在这里再写一遍取整/夹上限 ——
///    NaN 那种坑（`f64::min` 会吞掉 NaN、`Math.min` 不会）已经在那边踩过并钉住了。
fn heat_limit(raw: Option<&String>) -> Result<i64, ()> {
    let n = raw.filter(|s| !s.is_empty()).map(|s| js_number(s).unwrap_or(f64::NAN));
    crate::jscompat::limit_arg(n.as_ref(), 20.0, Some(200.0))
}

/// `GET /heat?limit=`
pub fn handle_heat(main: &Connection, q: &std::collections::HashMap<String, String>) -> (u16, Value) {
    let limit = match heat_limit(q.get("limit")) {
        Ok(n) => n,
        // 正本这里没有 try：SQLite 抛 `datatype mismatch` ⇒ 兜底 catch 回 500 `{error}`
        Err(()) => return (500, json!({ "error": "datatype mismatch" })),
    };
    let now = now_ms();
    json_ok(json!({
        "stats": heat_stats(main),
        "ranking": heat_ranking(main, limit, now),
        "explanation": {
            "读过几次": "readTimes / readCount：纯计数，对应 2.0 的 recall_count。读得多＝我用得多。",
            "记忆强度": "stability / strength：FSRS 稳定性，读得越勤越难忘（单位=天）。和\"读了几次\"不是一回事。",
            "还记得概率": "recallNow：按遗忘曲线算的当前可提取性（0~1）。",
        },
    }))
}

/// `GET /forgetting?id=&days=`
pub fn handle_forgetting(
    main: &Connection,
    handover: &Connection,
    q: &std::collections::HashMap<String, String>,
) -> (u16, Value) {
    let now = now_ms();
    // `url.searchParams.get('days') || '1,7,30,90,180'`
    let days_raw = q
        .get("days")
        .filter(|s| !s.is_empty())
        .cloned()
        .unwrap_or_else(|| "1,7,30,90,180".to_string());
    let parse_days = |s: &str| -> Vec<f64> {
        s.split(',')
            .map(|p| js_number(p).unwrap_or(f64::NAN))
            .filter(|n| *n > 0.0) // `filter(n => n > 0)`：NaN 比较为假，自然被滤掉
            .collect()
    };

    // ⚠️ `if (id)` —— 有 id 走单条，没有就走全库概览
    if let Some(raw_id) = q.get("id").filter(|s| !s.is_empty()) {
        let id = js_number(raw_id).unwrap_or(f64::NAN);
        let Some(which) = (if id.is_finite() { find_id_either(main, handover, id as i64) } else { None }) else {
            return (404, json!({ "error": "没有这条" }));
        };
        let fdb = if which == "handover.db" { handover } else { main };
        let id_i = id as i64;
        let heat_row = fdb
            .query_row(
                "SELECT stability, last_review FROM heat WHERE item_id = ?",
                [id_i],
                |r| Ok((r.get::<_, Option<f64>>(0)?, r.get::<_, Option<i64>>(1)?)),
            )
            .ok();
        let item = fdb
            .query_row(
                "SELECT id, title, category, read_count, read_at FROM items WHERE id = ?",
                [id_i],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, i64>(0)?,
                        "title": r.get::<_, Option<String>>(1)?,
                        "category": r.get::<_, Option<String>>(2)?,
                        "read_count": r.get::<_, Option<i64>>(3)?,
                        "read_at": r.get::<_, Option<i64>>(4)?,
                    }))
                },
            )
            .ok();
        let read_count = item
            .as_ref()
            .and_then(|v| v.get("read_count"))
            .and_then(|v| v.as_i64())
            .unwrap_or(0);
        let (stab, lr) = heat_row.unwrap_or((None, None));
        return (
            200,
            json!({
                "ok": true,
                "item": item,
                "readCount": read_count,
                "curve": forgetting_curve(stab, lr, &parse_days(&days_raw), now),
            }),
        );
    }

    // 全库：有稳定性数据的那些，按「快忘记」排序
    let mut items = Vec::new();
    if let Ok(mut stmt) = main.prepare(
        "SELECT h.stability, h.last_review, h.item_id, i.title, i.category, i.read_count
         FROM heat h JOIN items i ON i.id = h.item_id
         WHERE h.stability > 0 AND i.status != 'archived'
         ORDER BY h.last_review ASC LIMIT 50",
    ) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<f64>>(0)?,
                r.get::<_, Option<i64>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, Option<String>>(3)?,
                r.get::<_, Option<String>>(4)?,
                r.get::<_, Option<i64>>(5)?,
            ))
        }) {
            for (stab, lr, id, title, category, read_count) in rows.flatten() {
                let mut obj = serde_json::Map::new();
                obj.insert("id".into(), json!(id));
                obj.insert("title".into(), json!(title.unwrap_or_default()));
                obj.insert("category".into(), json!(category.unwrap_or_default()));
                obj.insert("readCount".into(), json!(read_count.unwrap_or(0)));
                if let Value::Object(curve) = forgetting_curve(stab, lr, &[], now) {
                    for (k, v) in curve {
                        obj.insert(k, v);
                    }
                }
                items.push(Value::Object(obj));
            }
        }
    }
    (
        200,
        json!({
            "ok": true,
            "count": items.len(),
            "note": "按「最快忘记」排序（last_review 最早的在前）。没被读过的条目没有稳定性数据，不在列表里。",
            "items": items,
        }),
    )
}

/// 给 `handle_heat` 用：把 `ok: true` 塞到最前面（字段顺序对前端无意义，但读起来顺手）
fn json_ok(mut body: Value) -> (u16, Value) {
    if let Value::Object(ref mut m) = body {
        let mut out = serde_json::Map::new();
        out.insert("ok".into(), json!(true));
        for (k, v) in m.iter() {
            out.insert(k.clone(), v.clone());
        }
        return (200, Value::Object(out));
    }
    (200, body)
}

fn now_ms() -> i64 {
    chrono::Local::now().timestamp_millis()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT, category TEXT,
                status TEXT DEFAULT 'active', read_count INTEGER DEFAULT 0, read_at INTEGER);
             CREATE TABLE heat (item_id INTEGER PRIMARY KEY, stability REAL DEFAULT 0,
                difficulty REAL DEFAULT 0, last_review INTEGER, review_cnt INTEGER DEFAULT 0,
                hits INTEGER DEFAULT 0);",
        )
        .unwrap();
        c
    }

    #[test]
    fn fsrs_衰减因子与官方实现一致() {
        // ts-fsrs 6.0.0：decay = -0.1542，
        // factor = roundTo(exp(ln(0.9)/decay) - 1, 8)
        let (decay, factor) = decay_factor();
        assert!((decay + 0.1542).abs() < 1e-12, "decay 抄错了：{decay}");
        // ⚠️ 期望值取自**本机 Node 实算**，不是我自己推的常数：
        //    exp(ln(0.9)/-0.1542) - 1 = 0.9803464944134799 ⇒ roundTo8 = 0.98034649
        assert_eq!(factor, 0.98034649, "factor 与 ts-fsrs 的 8 位取整结果不符");
        // 取整这一步不能省：不 round 的话是 0.9803464944134799
        let raw = (0.9f64.ln() / -0.1542).exp() - 1.0;
        assert_ne!(factor, raw, "factor 没按 8 位取整（原始值 {raw}）");
    }

    #[test]
    fn 可提取性与_node_实算一致() {
        // 用 `heat.mjs` 的公式在 Node 里实算出来的四个点（factor=0.98034649）：
        //   R(0, 2.31) = 1、R(10, 2.31) = 0.77451348
        // ⚠️ 期望值是对着 Node 算的，对着自己的输出抄回去证明不了任何事。
        let now = 1_800_000_000_000i64;
        assert_eq!(retrievability(2.31, 0.0, now), 1.0);
        assert!(
            (retrievability(2.31, 10.0, now) - 0.7745).abs() < 1e-4,
            "R(10,2.31) 应当是 0.7745，实际 {}",
            retrievability(2.31, 10.0, now)
        );
    }

    #[test]
    fn 刚读过时还记得概率接近一() {
        // t=0、S=任意正数 ⇒ (1+0)^decay = 1
        let now = 1_800_000_000_000i64;
        assert_eq!(retrievability(3.0, 0.0, now), 1.0);
    }

    #[test]
    fn 稳定性为零时不装出曲线() {
        // ⚠️ 正本 `if (!stability || stability <= 0) return 0` ——
        //    没被读过就没有稳定性，不能算一个"看起来正常"的概率
        let now = 1_800_000_000_000i64;
        assert_eq!(retrievability(0.0, 10.0, now), 0.0);
        assert_eq!(retrievability(-1.0, 10.0, now), 0.0);
        let c = forgetting_curve(Some(0.0), None, &[1.0], now);
        assert_eq!(c["known"], false);
        assert!(c.get("stabilityDays").is_none(), "known:false 时不该有 stabilityDays");
    }

    #[test]
    fn 越久越记不住() {
        // 判据要能区分正反：时间久了概率必须下降，且同一天数下稳定性高的更高
        let now = 1_800_000_000_000i64;
        let d1 = retrievability(5.0, 1.0, now);
        let d30 = retrievability(5.0, 30.0, now);
        assert!(d30 < d1, "30 天后应当比 1 天后低：{d30} vs {d1}");
        assert!(retrievability(50.0, 30.0, now) > retrievability(5.0, 30.0, now), "稳定性高的应当更难忘");
        // 夹在 0~1
        assert!(d30 > 0.0 && d1 <= 1.0);
    }

    #[test]
    fn 曲线里的稳定性不放大十二倍() {
        // ⚠️ 正本明写"绝不能乘 READ_SCALE"。
        //    半衰期的期望值来自 Node 实算：stability=2.31 ⇒ 208.7 天。
        //    乘 12 之后会变成两千多天 —— 那正是正本注释里说"明摆着不对"的那个数。
        let now = 1_800_000_000_000i64;
        let c = forgetting_curve(Some(2.31), None, &[], now);
        let hl = c["halfLifeDays"].as_f64().unwrap();
        assert!((hl - 208.7).abs() < 1.0, "半衰期应当是 208.7 天，实际 {hl}");
        // 反向确认判据能区分放大与不放大（否则这测试是安慰剂）
        let c2 = forgetting_curve(Some(2.31 * READ_SCALE), None, &[], now);
        assert!(
            c2["halfLifeDays"].as_f64().unwrap() > hl * 5.0,
            "判据区分不开放大与不放大，这测试就白写了"
        );
    }

    #[test]
    fn 未来几个时间点都要给且递减() {
        let now = 1_800_000_000_000i64;
        let c = forgetting_curve(Some(10.0), None, &[1.0, 7.0, 30.0], now);
        let fut = c["future"].as_array().unwrap();
        assert_eq!(fut.len(), 3);
        assert_eq!(fut[0]["afterDays"], 1);
        assert!(fut[0]["retrievability"].as_f64().unwrap() > fut[2]["retrievability"].as_f64().unwrap());
    }

    #[test]
    fn 热度统计空表不炸() {
        let db = memdb();
        let s = heat_stats(&db);
        assert_eq!(s["total"], 0);
        assert_eq!(s["touched"], 0);
        assert_eq!(s["untouched"], 0);
        assert_eq!(s["avgStability"], 0);
    }

    #[test]
    fn 热度排行两个维度分开且归档条目不进() {
        let db = memdb();
        db.execute(
            "INSERT INTO items (id,title,category,status,read_count,read_at) VALUES (1,'热','坑','active',9,1000)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id,title,category,status,read_count) VALUES (2,'冷','坑','active',1)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO items (id,title,category,status,read_count) VALUES (3,'归档','坑','archived',99)",
            [],
        )
        .unwrap();
        for (id, st, cnt) in [(1i64, 3.456f64, 4i64), (2, 0.0, 1), (3, 50.0, 9)] {
            db.execute(
                "INSERT INTO heat (item_id, stability, difficulty, last_review, review_cnt) VALUES (?,?,?,?,?)",
                rusqlite::params![id, st, 5.0, 1_799_000_000_000i64, cnt],
            )
            .unwrap();
        }
        let r = heat_ranking(&db, 20, 1_800_000_000_000);
        assert_eq!(r.len(), 2, "归档条目不该进排行：{r:?}");
        assert_eq!(r[0]["id"], 1);
        // ① 与 ② 是两个维度：readTimes 是 review_cnt，readCount 是 items.read_count
        assert_eq!(r[0]["readTimes"], 4);
        assert_eq!(r[0]["readCount"], 9);
        assert_eq!(r[0]["stability"], 3.46, "stability 应保留两位");
        // 没 stability 的那条 recallNow 是 null，不能是 0
        assert_eq!(r[1]["recallNow"], Value::Null);
        assert_eq!(r[1]["strength"], 0, "stability=0 时 strength 必须是 0");
    }

    #[test]
    fn limit_参数与正本同口径() {
        let s = |v: &str| Some(v.to_string());
        assert_eq!(heat_limit(None), Ok(20));
        assert_eq!(heat_limit(s("").as_ref()), Ok(20), "空串在 JS 里是假值 ⇒ 走默认");
        assert_eq!(heat_limit(s("5").as_ref()), Ok(5));
        assert_eq!(heat_limit(s("999").as_ref()), Ok(200), "上限 200");
        assert_eq!(heat_limit(s("abc").as_ref()), Err(()), "NaN 要走到 500");
        assert_eq!(heat_limit(s("1.5").as_ref()), Err(()), "小数 LIMIT 在 SQLite 也是 datatype mismatch");
    }
}
