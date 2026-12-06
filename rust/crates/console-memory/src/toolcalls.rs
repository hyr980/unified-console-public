//! 工具调用留痕 + 工具经验候选（7 条路由）。
//!
//! 正本＝旧 Node：
//!   · `backend/memory/service/lib/toolcalls.mjs`（整份）
//!   · `backend/memory/service/lib/lessons.mjs`（整份）
//!   · 路由分发在 `index.mjs`：
//!       `/tool_lessons/analyze` → 923-929
//!       `/tool_lessons`         → 930-939
//!       `/tool_lessons/review`  → 940-947
//!       `/tool_lessons/link`    → 948-955
//!       `/tool_calls` POST      → 986-994
//!       `/tool_calls` GET       → 1055-1066
//!       `/tool_calls/stats`     → 1067-1069
//!       `/tool_calls/prune`     → 1070-1073
//!
//! ⚠️ 这一层**只记录事实**：调了什么工具、成没成、多久。它不判断"这条算不算经验"，
//!    也不自动写记忆 —— 记不记要人审（正本第 16 条的规矩，`lessons.mjs` 头注写明）。
//!    把判断塞进这里 = 改变正本的行为，不是"顺手改进"。
//!
//! 三条贯穿全文的规矩（和 `readonly.rs` 一致，理由也一致）：
//!
//! ① **字段名一个字都不能改**。`toolCalls` 不是 `tool_calls`，`failRate` 不是 `fail_rate`。
//!    前端按名取值，改一个字母就取不到，而且取不到时**不报错**、只是显示成空。
//!
//! ② **奇怪的数字/时间格式是照抄，不是笔误**。`time` 是本地时间 `YYYY-MM-DD HH:MM:SS`
//!    （**不是** `toLocaleString`，也别用 `toISOString` —— 正本 `toolcalls.mjs:10` 专门写了
//!    「别用 toISOString，那是 UTC，界面上会差 8 小时」）。
//!
//! ③ **参数错了要报错，别顺手改成默认值**。`/tool_calls?limit=1.5` 在正本里是
//!    500 `{"error":"datatype mismatch"}`（SQLite 的 `LIMIT` 不收小数）。把它"修"成
//!    用默认值 = 行为不等价，而且掩盖了调用方的错。
//!
//! ⚠️ 已知的**一处不等价**（不假装一样）：
//!    serde_json 默认的 object 是 `BTreeMap`，输出时**键按字典序**；
//!    JS 保留插入顺序。所以 `argsHead`/`resultHead`/`evidence` 里一旦有对象，
//!    序列化出来的那串文本的键顺序可能与 Node 不同（解析后的语义完全一样）。
//!    要对齐字节得给 serde_json 开 `preserve_order`，那是 workspace 级依赖、
//!    会连带影响别的 crate —— 不是补接口该顺手做的决定。

use crate::http_api::MemoryState;
use crate::jscompat::{js_number, js_truthy};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{Datelike, Local, TimeZone, Timelike};
use rusqlite::types::Value as SqlValue;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

// ─────────────────────────── JS 语义小工具 ───────────────────────────

/// `localTime(ts)` —— 正本 `toolcalls.mjs:11`。
///
/// ⚠️ 是**本地时间**、`YYYY-MM-DD HH:MM:SS`、每段都补零。
///    别换成 `toISOString()`（UTC，界面会差 8 小时，正本注释里专门警告过），
///    也别换成 `toLocaleString('zh-CN')`（那是斜杠且月日不补零，见 `jscompat::locale_zh_cn`）。
fn local_time(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        ),
        // JS 里 `new Date(NaN)` 的各 getter 都返回 NaN，拼出来是 `NaN-NaN-NaN NaN:NaN:NaN`
        None => "NaN-NaN-NaN NaN:NaN:NaN".to_string(),
    }
}

/// `Math.round(x)` —— 半数**向 +∞** 取整（不是 Rust 的"四舍六入五成双"）。
///
/// 实测（本机 Node v22）：`Math.round(0.5)=1`、`Math.round(-0.5)=0`、`Math.round(-1.5)=-1`。
/// Rust 的 `f64::round()` 是半数**远离零**（-0.5 -> -1），所以不能直接用。
fn js_round(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    (x + 0.5).floor()
}

/// `Number(x)` —— 算不出来（JS 的 NaN）返回 `None`。
///
/// 正本到处是 `Number(opts.durationMs)` 这种写法，语义是完整的一套：
///   `Number(null)=0`、`Number(true)=1`、`Number([])=0`、`Number([5])=5`、
///   `Number([1,2])=NaN`、`Number({})=NaN`、`Number("")=0`、`Number("abc")=NaN`。
/// 只处理"数字"是不够的 —— `durationMs: null` 在正本里存进去是 **0**，不是 NULL。
///
/// ⚠️ `pub(crate)`：`notices.rs` 的 `/notices/ack` 解析 `body.id` 也要同一套 Number 语义，
///    两处各写一份迟早会分叉（改一处忘一处）。
pub(crate) fn js_number_of_value(v: &Value) -> Option<f64> {
    match v {
        Value::Null => Some(0.0),
        Value::Bool(b) => Some(if *b { 1.0 } else { 0.0 }),
        Value::Number(n) => n.as_f64(),
        Value::String(s) => js_number(s),
        // `Number([])` 是 0、`Number([5])` 是 5、多于一个元素才是 NaN
        Value::Array(a) => match a.len() {
            0 => Some(0.0),
            1 => js_number_of_value(&a[0]),
            _ => None,
        },
        Value::Object(_) => None,
    }
}

/// `String(v)` —— JS 的字符串化。只覆盖正本真会碰到的形状。
fn js_string(v: &Value) -> String {
    match v {
        Value::Null => "null".to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.clone(),
        // `String([1,2])` === "1,2"；元素里的 null 变空串
        Value::Array(a) => a
            .iter()
            .map(|x| match x {
                Value::Null => String::new(),
                other => js_string(other),
            })
            .collect::<Vec<_>>()
            .join(","),
        // `String({})` === "[object Object]"
        Value::Object(_) => "[object Object]".to_string(),
    }
}

/// f64 → JSON 数字，按 JS `JSON.stringify` 的观感：整数**不带 `.0`**，NaN/±Inf 变 `null`。
///
/// ⚠️ 为什么不能直接 `json!(x)`：serde_json 把 `1.0f64` 序列化成 `1.0`，而
///    JS 的 `JSON.stringify(1)` 是 `1`。数值上等价、字节不同 ——
///    `failRate`/`avgMs` 这些字段前端可能当字符串比对，能对齐就别留坑。
fn js_num(v: f64) -> Value {
    if !v.is_finite() {
        // JSON.stringify(NaN) === "null"
        return Value::Null;
    }
    if v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        // -0 在 JSON 里也是 0
        json!(v as i64)
    } else {
        json!(v)
    }
}

/// `x.toFixed(3)` 之后再 `+`（转回数字）。
///
/// ⚠️ 为什么不能直接 `format!("{:.3}", x)`：Rust 的小数格式化是**五成双**，
///    JS 的 `toFixed` 是**五入**。实测（本机 Node v22）：
///      `(1/16).toFixed(3) = "0.063"`（0.0625 正在中间，JS 进位）
///    而 Rust 的 `format!("{:.3}", 0.0625)` 给 `"0.062"` —— 差一个末位。
///    `failRate` 恰好会撞上这种值（1 次失败 / 16 次调用），所以必须按 JS 来。
///
/// 做法：乘 1000 之后 `+0.5` 取 floor。IEEE 乘法是正确舍入的，
/// 实测这张表逐条对上（见文件末尾的测试）。
fn js_to_fixed3(x: f64) -> f64 {
    if !x.is_finite() {
        return x;
    }
    (x * 1000.0 + 0.5).floor() / 1000.0
}

/// `JSON.stringify(v)`。返回 `None` 表示 JS 里会得到 `undefined`。
fn js_stringify(v: &Value) -> Option<String> {
    match v {
        Value::Null => Some("null".to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::String(s) => serde_json::to_string(s).ok(),
        Value::Number(_) => Some(
            // 整数不带 `.0`；其余走 f64 的最短往返表示（与 JS 的 Number→String 一致）
            match v.as_f64() {
                Some(f) if f.fract() == 0.0 && f.abs() < 9.007_199_254_740_992e15 => {
                    (f as i64).to_string()
                }
                Some(f) => f.to_string(),
                None => v.to_string(),
            },
        ),
        Value::Array(a) => {
            let mut out = String::from("[");
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&js_stringify(x)?);
            }
            out.push(']');
            Some(out)
        }
        Value::Object(m) => {
            let mut out = String::from("{");
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&serde_json::to_string(k).ok()?);
                out.push(':');
                out.push_str(&js_stringify(x)?);
            }
            out.push('}');
            Some(out)
        }
    }
}

/// JS 的 `s.length > n ? s.slice(0, n) + '…' : s`。
///
/// ⚠️ `length` / `slice` 在 JS 里按 **UTF-16 码元**算：中文一个字占 1 个码元、
///    表情占 2 个。按 Rust 字节切会切出乱码，按 char 切会和 JS 差一个位置。
///    这里按 UTF-16 计长，截断时退到 char 边界。
///    （JS 理论上能把代理对切成半个；那种串本身不是合法 UTF-8，
///      Rust 的 String 表示不了 —— 如实说明，不假装能复现。）
fn js_clip(s: &str, n: usize) -> String {
    if s.encode_utf16().count() <= n {
        return s.to_string();
    }
    let mut acc = String::new();
    let mut units = 0usize;
    for ch in s.chars() {
        let w = ch.len_utf16();
        if units + w > n {
            break;
        }
        acc.push(ch);
        units += w;
    }
    acc.push('…');
    acc
}

/// `clip200(s)` —— 正本 `toolcalls.mjs:48`。
///
/// `undefined`/`null` 原样变 `null`（**不是空串**）；其余先 `JSON.stringify`；
/// 超过 200 字符截断并补 `…`（一个 U+2026，不是三个点）。
fn clip200(v: Option<&Value>) -> Option<String> {
    let v = v?;
    if v.is_null() {
        return None;
    }
    let t = match v {
        Value::String(s) => s.clone(),
        other => js_stringify(other)?,
    };
    Some(js_clip(&t, 200))
}

/// `idText(v)` —— 正本 `toolcalls.mjs:41`（2026-11-02 那次血案之后才这么严的）。
///
/// 只接受**字符串**，对象一律当没传。为什么（正本注释原文）：
/// 以前写 `String(opts.session)`，传对象进来会得到 `"[object Object]"`（05:03 那批记录就是这么脏的）；
/// 传整个会话对象更惨 —— JSON.stringify 后请求体破 512KB，后端 readBody 直接拒，
/// 插件侧还被 `.catch` 吞掉 ⇒ 整条留痕静默丢失。所以这里对着 128 字截断兜底。
fn id_text(v: Option<&Value>) -> Option<String> {
    let s = v?.as_str()?;
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    Some(js_clip(t, 128))
}

/// 从 SQL 值恢复成 JSON 值（`ts`/`duration_ms` 可能是 REAL，不能硬当 i64 读）。
fn sql_to_json(v: SqlValue) -> Value {
    match v {
        SqlValue::Null => Value::Null,
        SqlValue::Integer(i) => json!(i),
        SqlValue::Real(f) => js_num(f),
        SqlValue::Text(t) => json!(t),
        SqlValue::Blob(_) => Value::Null,
    }
}

/// JSON 值 → i64 毫秒（`ts` 用）；非数字给 0。
fn ms_of(v: &Value) -> i64 {
    match v {
        Value::Number(n) => n
            .as_i64()
            .unwrap_or_else(|| n.as_f64().unwrap_or(0.0).trunc() as i64),
        _ => 0,
    }
}

/// f64 时间戳 → SQL 值：整数走 INTEGER，小数走 REAL，NaN/±Inf → NULL。
///
/// ⚠️ 为什么 NaN 要非绑成 NULL：SQLite 里 `x >= NULL` 与 `x < NULL` **恒不成立**，
///    正好就是正本 `Number('abc')` 算出来的效果（0 行 / 0 删除）。
fn ts_sql(v: f64) -> SqlValue {
    if !v.is_finite() {
        return SqlValue::Null;
    }
    if v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        SqlValue::Integer(v as i64)
    } else {
        SqlValue::Real(v)
    }
}

/// `Number(x || default)`，其中 `x` 是**查询串**（字符串或不存在）。
///
/// ⚠️ 关键在 JS 的 `||` 上：`''` 是假值 ⇒ 退回默认；而 `'0'` 是**真值**
///    （非空字符串），所以 `Number('0' || 7)` 是 **0**，不是 7。
///    实测（本机 Node v22）：`GET /tool_calls/stats?days=0` 回 `"days":0`；
///    `?days=` 回 `"days":7`；`?days=abc` 回 `"days":null`。
fn number_param_or(raw: Option<&str>, default: f64) -> f64 {
    match raw {
        Some(s) if !s.is_empty() => js_number(s).unwrap_or(f64::NAN),
        _ => default,
    }
}

/// `Math.min(Number(x || def) || def, cap)` 之后的 LIMIT。
///
/// 三种结果分开：
///   · `Ok(n)`  —— 正常整数，绑进 `LIMIT ?`
///   · `Err(())` —— 小数（SQLite 的 `LIMIT 1.5` 是 `datatype mismatch` ⇒ 正本 500）
///
/// ⚠️ `?limit=0` 回的是**默认 50 条**，不是 0 条：正本是 `Number(x || 50)` 再套一层
///    `Number(...) || 50`，0 在**第二层**被兜掉了。实测 Node：`?limit=0` 回全部（≤50 条）。
fn limit_param(raw: Option<&str>, default: f64, cap: f64) -> Result<i64, ()> {
    let n = number_param_or(raw, default);
    let n = if n == 0.0 || n.is_nan() { default } else { n };
    let n = n.min(cap);
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(());
    }
    Ok(n as i64)
}

// ─────────────────────────── 建表 ───────────────────────────

/// 建表（幂等）—— 正本 `toolcalls.mjs:18` / `lessons.mjs:10`。
///
/// ⚠️ 为什么在**用到时**才建，而不是塞进 `db.rs` 的全局 `SCHEMA`：
///    正本就是懒建的（第一次写留痕时才建）。跟着塞进全局 SCHEMA 会让
///    "一个从没记过工具调用的库"平白多两张空表 —— 而 `/selfrecall`
///    正是靠"表不存在"来判断"本场零检索"的（`index.mjs:1017` 那个 catch）。
pub fn ensure_tables(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS tool_calls (
          id          INTEGER PRIMARY KEY AUTOINCREMENT,
          ts          INTEGER NOT NULL,
          tool        TEXT    NOT NULL,
          ok          INTEGER NOT NULL,
          error_code  TEXT,
          args_head   TEXT,
          result_head TEXT,
          duration_ms INTEGER,
          session     TEXT,
          agent       TEXT
        );
        CREATE INDEX IF NOT EXISTS idx_tool_calls_ts   ON tool_calls(ts);
        CREATE INDEX IF NOT EXISTS idx_tool_calls_tool ON tool_calls(tool, ts);

        CREATE TABLE IF NOT EXISTS tool_lessons (
          id          INTEGER PRIMARY KEY AUTOINCREMENT,
          tool        TEXT    NOT NULL,
          kind        TEXT    NOT NULL,
          window_days INTEGER NOT NULL,
          fails       INTEGER NOT NULL,
          calls       INTEGER NOT NULL,
          evidence    TEXT,
          status      TEXT    NOT NULL DEFAULT 'candidate',
          created_at  INTEGER NOT NULL,
          reviewed_at INTEGER,
          note        TEXT,
          item_id     INTEGER,
          UNIQUE(tool, kind, window_days)
        );
        CREATE INDEX IF NOT EXISTS idx_lessons_status ON tool_lessons(status, created_at);
        "#,
    )
}

// ─────────────────────────── 记一笔 ───────────────────────────

/// `recordToolCall(db, opts)` —— 正本 `toolcalls.mjs:56`。
///
/// 返回 `{ok:true, id}`；`tool` 为空时是错误（路由层转 400）。
pub fn record_tool_call(db: &Connection, body: &Value) -> Result<Value, String> {
    ensure_tables(db).map_err(|e| e.to_string())?;

    // `String(opts.tool || '').trim()` —— 先判真假值：`null`/`0`/`false`/`""` 都当空
    let tool = match body.get("tool") {
        Some(v) if js_truthy(v) => js_string(v),
        _ => String::new(),
    };
    let tool = tool.trim();
    if tool.is_empty() {
        return Err("tool 必填".to_string());
    }

    // `opts.ok === true ? 1 : 0` —— **严格等于 true**。字符串 "true" 不算成功（实测 Node 一致）
    let ok: i64 = if body.get("ok").and_then(Value::as_bool) == Some(true) {
        1
    } else {
        0
    };

    // `Number(opts.ts) || Date.now()` —— 0 和 NaN 都退回"现在"
    let ts = body
        .get("ts")
        .and_then(js_number_of_value)
        .filter(|n| *n != 0.0 && n.is_finite())
        .unwrap_or_else(|| chrono::Utc::now().timestamp_millis() as f64);

    // `opts.errorCode ? String(opts.errorCode) : null` —— 真假值判断，不是"有没有这个键"
    let error_code = match body.get("errorCode") {
        Some(v) if js_truthy(v) => Some(js_string(v)),
        _ => None,
    };

    let args_head = clip200(body.get("argsHead"));
    let result_head = clip200(body.get("resultHead"));

    // `Number.isFinite(Number(opts.durationMs)) ? Math.round(...) : null`
    let duration_ms = body
        .get("durationMs")
        .and_then(js_number_of_value)
        .filter(|n| n.is_finite())
        .map(js_round);

    let session = id_text(body.get("session"));
    let agent = id_text(body.get("agent"));

    let dur_sql = match duration_ms {
        None => SqlValue::Null,
        Some(d) if d.fract() == 0.0 && d.abs() < 9.007_199_254_740_992e15 => {
            SqlValue::Integer(d as i64)
        }
        Some(d) => SqlValue::Real(d),
    };

    db.execute(
        "INSERT INTO tool_calls (ts, tool, ok, error_code, args_head, result_head, duration_ms, session, agent) \
         VALUES (?,?,?,?,?,?,?,?,?)",
        params![ts_sql(ts), tool, ok, error_code, args_head, result_head, dur_sql, session, agent],
    )
    .map_err(|e| e.to_string())?;

    Ok(json!({ "ok": true, "id": db.last_insert_rowid() }))
}

// ─────────────────────────── 查 ───────────────────────────

/// `listToolCalls(db, {limit, tool, ok, days})` —— 正本 `toolcalls.mjs:84`。
pub fn list_tool_calls(
    db: &Connection,
    limit: Result<i64, ()>,
    tool: Option<&str>,
    ok: Option<bool>,
    days: Option<f64>,
) -> Result<Value, String> {
    ensure_tables(db).map_err(|e| e.to_string())?;
    let lim = limit.map_err(|_| "datatype mismatch".to_string())?;

    let mut conds: Vec<&str> = Vec::new();
    let mut args: Vec<SqlValue> = Vec::new();

    // `if (tool)` —— 空串是假值，不当作过滤条件
    if let Some(t) = tool.filter(|t| !t.is_empty()) {
        conds.push("tool = ?");
        args.push(SqlValue::Text(t.to_string()));
    }
    if let Some(want) = ok {
        conds.push("ok = ?");
        args.push(SqlValue::Integer(if want { 1 } else { 0 }));
    }
    // `days != null && Number.isFinite(Number(days))`：NaN 就**直接不加条件**
    if let Some(d) = days.filter(|d| d.is_finite()) {
        conds.push("ts >= ?");
        args.push(ts_sql(chrono::Utc::now().timestamp_millis() as f64 - d * 86_400_000.0));
    }

    let where_sql = if conds.is_empty() {
        String::new()
    } else {
        format!("WHERE {}", conds.join(" AND "))
    };
    let sql = format!(
        "SELECT id, ts, tool, ok, error_code, args_head, result_head, duration_ms, session \
         FROM tool_calls {where_sql} ORDER BY ts DESC LIMIT ?"
    );
    args.push(SqlValue::Integer(lim));

    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let rows: Vec<Value> = stmt
        .query_map(rusqlite::params_from_iter(args.iter()), |r| {
            let ts = sql_to_json(r.get::<_, SqlValue>(1)?);
            Ok(json!({
                // ⚠️ `time` 是**读的时候**按 ts 现算的，不是入库时存的
                "id": r.get::<_, i64>(0)?,
                "time": local_time(ms_of(&ts)),
                "ts": ts,
                "tool": r.get::<_, String>(2)?,
                "ok": r.get::<_, i64>(3)? == 1,
                "errorCode": r.get::<_, Option<String>>(4)?,
                "argsHead": r.get::<_, Option<String>>(5)?,
                "resultHead": r.get::<_, Option<String>>(6)?,
                "durationMs": sql_to_json(r.get::<_, SqlValue>(7)?),
                "session": r.get::<_, Option<String>>(8)?,
            }))
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();

    Ok(json!({ "ok": true, "calls": rows }))
}

/// `toolCallStats(db, {days})` —— 正本 `toolcalls.mjs:111`。
pub fn tool_call_stats(db: &Connection, days: f64) -> Result<Value, String> {
    ensure_tables(db).map_err(|e| e.to_string())?;
    let since = chrono::Utc::now().timestamp_millis() as f64 - days * 86_400_000.0;

    let mut stmt = db
        .prepare(
            "SELECT tool, COUNT(*) AS calls, \
                    SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END) AS fails, \
                    AVG(duration_ms) AS avgMs, MAX(ts) AS lastTs \
             FROM tool_calls WHERE ts >= ? GROUP BY tool ORDER BY calls DESC",
        )
        .map_err(|e| e.to_string())?;
    let rows: Vec<(String, i64, i64, Option<f64>, Option<SqlValue>)> = stmt
        .query_map(params![ts_sql(since)], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?.unwrap_or(0),
                r.get::<_, Option<f64>>(3)?,
                r.get::<_, Option<SqlValue>>(4)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();

    let mut total = 0i64;
    let mut total_fails = 0i64;
    let mut tools = Vec::with_capacity(rows.len());
    for (tool, calls, fails, avg, last_ts) in rows {
        total += calls;
        total_fails += fails;
        // `r.calls ? +(r.fails / r.calls).toFixed(3) : 0`
        let fail_rate = if calls != 0 {
            js_to_fixed3(fails as f64 / calls as f64)
        } else {
            0.0
        };
        // `r.avgMs == null ? null : Math.round(r.avgMs)`
        let avg_ms = avg.filter(|v| v.is_finite()).map(js_round);
        // `r.lastTs ? localTime(r.lastTs) : null` —— 0 也算"没有"
        let last_at = match last_ts.map(sql_to_json) {
            Some(v) if ms_of(&v) != 0 => json!(local_time(ms_of(&v))),
            _ => Value::Null,
        };
        tools.push(json!({
            "tool": tool,
            "calls": calls,
            "fails": fails,
            "failRate": js_num(fail_rate),
            "avgMs": match avg_ms {
                Some(v) => js_num(v),
                None => Value::Null,
            },
            "lastAt": last_at,
        }));
    }

    Ok(json!({
        "ok": true,
        // `days: Number(days)` —— NaN 在 JSON 里是 null
        "days": js_num(days),
        "tools": tools,
        "total": total,
        "totalFails": total_fails,
    }))
}

/// `pruneToolCalls(db, {keepDays})` —— 正本 `toolcalls.mjs:139`。
pub fn prune_tool_calls(db: &Connection, keep_days: f64) -> Result<Value, String> {
    ensure_tables(db).map_err(|e| e.to_string())?;
    let cut = chrono::Utc::now().timestamp_millis() as f64 - keep_days * 86_400_000.0;
    // `DELETE ... WHERE ts < NULL` 恒不成立 ⇒ 0 行（正本 `keepDays: NaN` 也是这个结果）
    let deleted = db
        .execute("DELETE FROM tool_calls WHERE ts < ?", params![ts_sql(cut)])
        .map_err(|e| e.to_string())?;
    Ok(json!({
        "ok": true,
        "deleted": deleted,
        // `keepDays: Number(keepDays)` —— NaN → null
        "keepDays": js_num(keep_days),
    }))
}

// ─────────────────────────── 工具经验候选 ───────────────────────────

/// `analyzeLessons(db, {days, minFails})` —— 正本 `lessons.mjs:35`。
///
/// 规矩：同一个工具 N 天内失败 ≥ minFails 次 ⇒ 产出**候选**经验，须人审。
/// 幂等：同一 (tool, kind, window_days) 只留一条，重复跑只更新证据与计数
/// （`created_at` **不更新** —— 正本的 ON CONFLICT 里没写它，所以首次发现时间才是准的）。
///
/// ⚠️ `window_days` 原样写 `Number(days)`：小数也照写（SQLite 的 INTEGER 亲和度
///    存不下 7.5 时会留成 REAL，正本同样如此），不做取整。
pub fn analyze_lessons(db: &Connection, days: f64, min_fails: f64) -> Result<Value, String> {
    ensure_tables(db).map_err(|e| e.to_string())?;
    let now = chrono::Utc::now().timestamp_millis();
    let since = now as f64 - days * 86_400_000.0;
    let since_sql = ts_sql(since);
    let min_sql = ts_sql(min_fails);

    let mut stmt = db
        .prepare(
            "SELECT tool, COUNT(*) AS calls, SUM(CASE WHEN ok = 0 THEN 1 ELSE 0 END) AS fails \
             FROM tool_calls WHERE ts >= ? GROUP BY tool HAVING fails >= ? ORDER BY fails DESC",
        )
        .map_err(|e| e.to_string())?;
    let matched: Vec<(String, i64, i64)> = stmt
        .query_map(params![since_sql.clone(), min_sql], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, Option<i64>>(2)?.unwrap_or(0),
            ))
        })
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();

    let mut found = Vec::with_capacity(matched.len());
    for (tool, calls, fails) in matched {
        // 证据：错误码分布（`COALESCE(error_code,'(无错误码)')` 是正本原话，别改文案）
        let mut cstmt = db
            .prepare(
                "SELECT COALESCE(error_code,'(无错误码)') AS code, COUNT(*) AS n \
                 FROM tool_calls WHERE ts >= ? AND tool = ? AND ok = 0 \
                 GROUP BY code ORDER BY n DESC",
            )
            .map_err(|e| e.to_string())?;
        let codes: Vec<(String, i64)> = cstmt
            .query_map(params![since_sql.clone(), tool.clone()], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
            })
            .map_err(|e| e.to_string())?
            .filter_map(|r| r.ok())
            .collect();

        // 最近 3 条失败的参数头（给人看的，别整段塞）
        let mut rstmt = db
            .prepare(
                "SELECT ts, error_code, args_head FROM tool_calls \
                 WHERE ts >= ? AND tool = ? AND ok = 0 ORDER BY ts DESC LIMIT 3",
            )
            .map_err(|e| e.to_string())?;
        let recent: Vec<(SqlValue, Option<String>, Option<String>)> = rstmt
            .query_map(params![since_sql.clone(), tool.clone()], |r| {
                Ok((r.get::<_, SqlValue>(0)?, r.get(1)?, r.get(2)?))
            })
            .map_err(|e| e.to_string())?
            .filter_map(|r| r.ok())
            .collect();

        let codes_json: Vec<Value> = codes
            .iter()
            .map(|(c, n)| json!({ "code": c, "n": n }))
            .collect();
        let evidence = json!({
            "codes": codes_json,
            "recentFails": recent
                .iter()
                .map(|(at, code, args)| json!({
                    "at": sql_to_json(at.clone()),
                    "code": code,
                    "args": args,
                }))
                .collect::<Vec<_>>(),
        });
        let evidence_text = js_stringify(&evidence).unwrap_or_else(|| "{}".to_string());

        // ⚠️ ON CONFLICT 里**故意不动** created_at / status / reviewed_at / note / item_id：
        //    重跑分析不该把"已经审过的候选"打回未审状态 —— 那等于把人的决定抹掉。
        //    （正本 `lessons.mjs:52-56` 就是这么写的。）
        db.execute(
            "INSERT INTO tool_lessons (tool, kind, window_days, fails, calls, evidence, status, created_at) \
             VALUES (?,?,?,?,?,?,'candidate',?) \
             ON CONFLICT(tool, kind, window_days) DO UPDATE SET \
               fails = excluded.fails, calls = excluded.calls, evidence = excluded.evidence",
            params![tool, "repeat_fail", ts_sql(days), fails, calls, evidence_text, now],
        )
        .map_err(|e| e.to_string())?;

        found.push(json!({
            "tool": tool,
            "fails": fails,
            "calls": calls,
            "codes": codes_json,
        }));
    }

    Ok(json!({
        "ok": true,
        // `Number(days)` / `Number(minFails)` —— NaN 在 JSON 里是 null
        "windowDays": js_num(days),
        "minFails": js_num(min_fails),
        "candidates": found.len(),
        "found": found,
    }))
}

/// `listLessons(db, {status, limit})` —— 正本 `lessons.mjs:80`。
pub fn list_lessons(
    db: &Connection,
    status: Option<&str>,
    limit: Result<i64, ()>,
) -> Result<Value, String> {
    ensure_tables(db).map_err(|e| e.to_string())?;
    let lim = limit.map_err(|_| "datatype mismatch".to_string())?;

    let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<Value> {
        let calls = r.get::<_, i64>(5)?;
        let fails = r.get::<_, i64>(4)?;
        let evidence_raw: Option<String> = r.get(10)?;
        // `(r.evidence || '{}')` 解析失败就当 `{}` —— 别让一条脏数据把整张列表打死
        let evidence: Value = evidence_raw
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .unwrap_or_else(|| json!({}));
        Ok(json!({
            "id": r.get::<_, i64>(0)?,
            "tool": r.get::<_, String>(1)?,
            "kind": r.get::<_, String>(2)?,
            "windowDays": r.get::<_, i64>(3)?,
            "fails": fails,
            "calls": calls,
            // `r.calls ? +(r.fails / r.calls).toFixed(3) : 0`
            "failRate": if calls != 0 {
                js_num(js_to_fixed3(fails as f64 / calls as f64))
            } else {
                json!(0)
            },
            "status": r.get::<_, String>(6)?,
            "createdAt": r.get::<_, i64>(7)?,
            "reviewedAt": r.get::<_, Option<i64>>(8)?,
            "note": r.get::<_, Option<String>>(9)?,
            "itemId": r.get::<_, Option<i64>>(11)?,
            "evidence": evidence,
        }))
    };

    const COLS: &str =
        "SELECT id, tool, kind, window_days, fails, calls, status, created_at, reviewed_at, note, evidence, item_id \
         FROM tool_lessons";

    let rows: Vec<Value> = match status {
        Some(s) => {
            let mut stmt = db
                .prepare(&format!("{COLS} WHERE status = ? ORDER BY created_at DESC LIMIT ?"))
                .map_err(|e| e.to_string())?;
            // ⚠️ 先收进局部变量再返回：`query_map` 的游标借着 `stmt`，
            //    直接把 `.collect()` 放在 match 分支尾部会让 `stmt` 先析构 ⇒ 借用检查不过。
            let collected: Vec<Value> = stmt
                .query_map(params![s, lim], map_row)
                .map_err(|e| e.to_string())?
                .filter_map(|r| r.ok())
                .collect();
            collected
        }
        None => {
            let mut stmt = db
                .prepare(&format!("{COLS} ORDER BY created_at DESC LIMIT ?"))
                .map_err(|e| e.to_string())?;
            let collected: Vec<Value> = stmt
                .query_map(params![lim], map_row)
                .map_err(|e| e.to_string())?
                .filter_map(|r| r.ok())
                .collect();
            collected
        }
    };

    Ok(json!({ "ok": true, "lessons": rows }))
}

/// `reviewLesson(db, {id, status, note})` —— 正本 `lessons.mjs:107`。
///
/// ⚠️ accepted **不自动写记忆**，只把状态标成 accepted。
///    真正写进记忆由人显式调用 remember —— 这样每一句都经过人手（正本注释原文）。
pub fn review_lesson(db: &Connection, body: &Value) -> Result<Value, String> {
    ensure_tables(db).map_err(|e| e.to_string())?;

    // `if (!['accepted','rejected'].includes(status))` —— 缺 status 时是 undefined，也不在数组里
    let status_ok = matches!(body.get("status").and_then(Value::as_str), Some("accepted") | Some("rejected"));
    if !status_ok {
        return Err("status 只能是 accepted / rejected".to_string());
    }
    let status = body.get("status").and_then(Value::as_str).unwrap().to_string();

    // `Number(id)`；NaN 绑进去是 NULL，`id = NULL` 恒不成立
    let id_num = body.get("id").and_then(js_number_of_value);
    let id_int = id_num.filter(|n| n.is_finite() && n.fract() == 0.0).map(|n| n as i64);

    let exists = match id_int {
        Some(id) => db
            .query_row("SELECT 1 FROM tool_lessons WHERE id = ?", params![id], |_| Ok(()))
            .is_ok(),
        None => false,
    };
    if !exists {
        // ⚠️ 错误文案里的 id 是**原值**的 JS 字符串化：键不存在 → `undefined`，
        //    显式 null → `null`。正本原话是 `'没有这条候选（id ' + id + '）'`，
        //    所以这两种要分开，别一律写 null（实测 Node 回的就是 undefined）。
        let shown = match body.get("id") {
            None => "undefined".to_string(),
            Some(v) => js_string(v),
        };
        return Err(format!("没有这条候选（id {shown}）"));
    }
    let id = id_int.unwrap();

    let now = chrono::Utc::now().timestamp_millis();
    match body.get("note") {
        // `note = COALESCE(?, note)`：没给 note 时保留原来的，别把已有备注清掉
        None | Some(Value::Null) => {
            db.execute(
                "UPDATE tool_lessons SET status = ?, reviewed_at = ? WHERE id = ?",
                params![status, now, id],
            )
            .map_err(|e| e.to_string())?;
        }
        Some(v) => {
            db.execute(
                "UPDATE tool_lessons SET status = ?, reviewed_at = ?, note = COALESCE(?, note) WHERE id = ?",
                params![status, now, js_string(v), id],
            )
            .map_err(|e| e.to_string())?;
        }
    }

    Ok(json!({ "ok": true, "id": id, "status": status }))
}

/// `linkLessonItem(db, {id, itemId})` —— 正本 `lessons.mjs:118`。
///
/// ⚠️ 正本**不查存在性**：给一个不存在的 id 也回 `{ok:true}`（UPDATE 影响 0 行而已）。
///    照抄 —— 加一个"必须先存在"的检查会让调用方看到正本没有的 400。
/// ⚠️ `Number(undefined)` 是 NaN ⇒ JSON 里是 `null`。也照抄。
pub fn link_lesson_item(db: &Connection, body: &Value) -> Result<Value, String> {
    ensure_tables(db).map_err(|e| e.to_string())?;
    let id_num = body.get("id").and_then(js_number_of_value);
    let item_num = body.get("itemId").and_then(js_number_of_value);

    // NaN 绑成 NULL：`item_id = NULL` 是合法的写入（就是"没回填"）
    db.execute(
        "UPDATE tool_lessons SET item_id = ? WHERE id = ?",
        params![ts_sql(item_num.unwrap_or(f64::NAN)), ts_sql(id_num.unwrap_or(f64::NAN))],
    )
    .map_err(|e| e.to_string())?;

    Ok(json!({
        "ok": true,
        // `Number(id)` / `Number(itemId)`：NaN 在 JSON 里是 null
        "id": js_num(id_num.unwrap_or(f64::NAN)),
        "itemId": js_num(item_num.unwrap_or(f64::NAN)),
    }))
}

// ─────────────────────────── HTTP 层 ───────────────────────────

/// 正本块尾那条 404：`send(res, 404, { error: 'not found', path })`（`index.mjs:2799`）。
///
/// ⚠️ 为什么自己造一条而不是让 axum 回 405：正本里 `/tool_calls/prune`
///    只有 POST 分支，所以 GET 会**落到块尾的 404** —— 不是 405。
///    前端如果按"404 ＝ 这条路不存在"做判断，回 405 就不等价了。
fn not_found(path: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "not found", "path": path })),
    )
        .into_response()
}

/// 正本外层 catch 的统一出口：500 `{"error": "..."}`（**没有** `ok` 字段）。
fn internal_error(e: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": e })),
    )
        .into_response()
}

/// Node 的 `readBody`：空 body 当 `{}`；`null` 会让后续 `opts.tool` 抛错 ⇒ 500。
fn parse_body(bytes: &Bytes) -> Result<Value, Response> {
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) if !v.is_null() => Ok(v),
        // 正本 `recordToolCall(db, null)` → `opts.tool` 抛 TypeError → 外层 catch → 500
        Ok(_) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "Cannot read properties of null (reading 'tool')" })),
        )
            .into_response()),
        // 正本 readBody 的 reject 消息就叫 invalid JSON，外层 catch 回 500
        Err(_) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": "invalid JSON" })),
        )
            .into_response()),
    }
}

/// `/tool_calls` —— POST 记账，其余方法都当"查"（正本这条没有方法守卫，照抄）。
pub async fn handle_tool_calls(
    State(st): State<MemoryState>,
    method: Method,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    let db = st.main_db.lock().unwrap();

    if method == Method::POST {
        let payload = match parse_body(&body) {
            Ok(v) => v,
            Err(resp) => return resp,
        };
        return match record_tool_call(&db, &payload) {
            Ok(r) => Json(r).into_response(),
            Err(e) => (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response(),
        };
    }

    // `okRaw === null ? null : (okRaw === '1' || okRaw === 'true')`
    // ⚠️ `?ok=` 空串与 `?ok=yes` 都会被当成"成败为 false"，即**过滤出失败的记录** ——
    //    不是"不过滤"。正本如此（实测 Node 一致）。
    let ok_filter = q.get("ok").map(|s| s == "1" || s == "true");
    // `?days=` 不存在 → null → 不加条件；`?days=abc` → NaN → 同样不加条件
    let days = q.get("days").map(|s| js_number(s).unwrap_or(f64::NAN));
    let limit = limit_param(q.get("limit").map(String::as_str), 50.0, 500.0);
    let tool = q.get("tool").map(String::as_str);

    match list_tool_calls(&db, limit, tool, ok_filter, days) {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal_error(e),
    }
}

/// `/tool_calls/stats`（正本无方法守卫）。
pub async fn handle_tool_calls_stats(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    // `Number(url.searchParams.get('days') || 7)`
    //   `?days=`  → '' 是假值 ⇒ 7
    //   `?days=0` → '0' 是真值 ⇒ **0**（窗口为空，回零行；实测 Node 一致）
    //   `?days=abc` → NaN ⇒ `days` 字段回 null、窗口比较恒假 ⇒ 零行
    let days = number_param_or(q.get("days").map(String::as_str), 7.0);
    let db = st.main_db.lock().unwrap();
    match tool_call_stats(&db, days) {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal_error(e),
    }
}

/// `/tool_calls/prune` —— 只有 POST 做事，其余落到 404（正本如此）。
pub async fn handle_tool_calls_prune(
    State(st): State<MemoryState>,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST {
        return not_found("/tool_calls/prune");
    }
    let payload = match parse_body(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    // `Number(body.keepDays || 30)`：0 / false / "" / null 都回 30
    let keep_days = match payload.get("keepDays") {
        Some(v) if js_truthy(v) => js_number_of_value(v).unwrap_or(f64::NAN),
        _ => 30.0,
    };
    let db = st.main_db.lock().unwrap();
    match prune_tool_calls(&db, keep_days) {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal_error(e),
    }
}

/// `/tool_lessons/analyze` —— POST only，其余 404。
pub async fn handle_lessons_analyze(
    State(st): State<MemoryState>,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST {
        return not_found("/tool_lessons/analyze");
    }
    let payload = match parse_body(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    // `Number(body.days || 7)` / `Number(body.minFails || 3)` —— 0 也是假值 ⇒ 退回默认
    let days = match payload.get("days") {
        Some(v) if js_truthy(v) => js_number_of_value(v).unwrap_or(f64::NAN),
        _ => 7.0,
    };
    let min_fails = match payload.get("minFails") {
        Some(v) if js_truthy(v) => js_number_of_value(v).unwrap_or(f64::NAN),
        _ => 3.0,
    };
    let db = st.main_db.lock().unwrap();
    match analyze_lessons(&db, days, min_fails) {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal_error(e),
    }
}

/// `/tool_lessons`（正本无方法守卫）。
pub async fn handle_lessons_list(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    // `status === 'all' ? null : (status || 'candidate')`
    let status_owned: Option<String> = match q.get("status").map(String::as_str) {
        Some("all") => None,
        Some(s) if !s.is_empty() => Some(s.to_string()),
        _ => Some("candidate".to_string()),
    };
    let limit = limit_param(q.get("limit").map(String::as_str), 50.0, 200.0);
    let db = st.main_db.lock().unwrap();
    match list_lessons(&db, status_owned.as_deref(), limit) {
        Ok(v) => Json(v).into_response(),
        Err(e) => internal_error(e),
    }
}

/// `/tool_lessons/review` —— POST only。业务错误回 **400** `{ok:false, error}`（不是 500）。
pub async fn handle_lessons_review(
    State(st): State<MemoryState>,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST {
        return not_found("/tool_lessons/review");
    }
    let payload = match parse_body(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let db = st.main_db.lock().unwrap();
    match review_lesson(&db, &payload) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

/// `/tool_lessons/link` —— POST only。
pub async fn handle_lessons_link(
    State(st): State<MemoryState>,
    method: Method,
    body: Bytes,
) -> Response {
    if method != Method::POST {
        return not_found("/tool_lessons/link");
    }
    let payload = match parse_body(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let db = st.main_db.lock().unwrap();
    match link_lesson_item(&db, &payload) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

// ─────────────────────────── 测试 ───────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        ensure_tables(&c).unwrap();
        c
    }

    /// 造料：直接写 tool_calls（时间可控，不依赖"现在"）
    fn seed(db: &Connection, tool: &str, ok: bool, ts: i64, code: Option<&str>, dur: Option<i64>) {
        db.execute(
            "INSERT INTO tool_calls (ts, tool, ok, error_code, args_head, result_head, duration_ms, session, agent) \
             VALUES (?,?,?,?,?,?,?,?,?)",
            params![
                ts, tool, if ok { 1 } else { 0 }, code,
                Option::<String>::None, Option::<String>::None, dur,
                Option::<String>::None, Option::<String>::None
            ],
        )
        .unwrap();
    }

    // ---- 格式工具 ----

    #[test]
    fn 本地时间是横杠补零的本地时间() {
        // 正本 `toolcalls.mjs:11`：**不是** toISOString（UTC），**不是** toLocaleString（斜杠、月日不补零）
        let ms = Local
            .with_ymd_and_hms(2026, 1, 2, 9, 5, 3)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(local_time(ms), "2026-01-02 09:05:03");
    }

    #[test]
    fn 半数向正无穷取整() {
        // 本机 Node v22 实测：Math.round(-0.5) === 0、Math.round(-1.5) === -1
        assert_eq!(js_round(0.5), 1.0);
        assert_eq!(js_round(1.5), 2.0);
        assert_eq!(js_round(-0.5), 0.0);
        assert_eq!(js_round(-1.5), -1.0);
        assert_eq!(js_round(2.5), 3.0);
    }

    #[test]
    fn tofixed3_是五入不是五成双() {
        // 这张表逐条对着本机 Node v22 的 `+(a/b).toFixed(3)` 抄的
        let cases: &[(f64, f64, f64)] = &[
            (1.0, 1.0, 1.0),
            (1.0, 8.0, 0.125),
            // ⚠️ 关键一条：1/16 = 0.0625 正在中间，JS 进位到 0.063；
            //    Rust 的 format!("{:.3}") 会给 0.062
            (1.0, 16.0, 0.063),
            (1.0, 3.0, 0.333),
            (2.0, 3.0, 0.667),
            (1.0, 7.0, 0.143),
            (3.0, 8.0, 0.375),
            (5.0, 16.0, 0.313),
            (7.0, 16.0, 0.438),
            (1.0, 800.0, 0.001),
            (1.0, 2000.0, 0.001),
        ];
        for (a, b, want) in cases {
            let got = js_to_fixed3(a / b);
            assert!((got - want).abs() < 1e-12, "{a}/{b} 应当是 {want}，实际 {got}");
        }
    }

    #[test]
    fn json_整数不带小数点_nan_变_null() {
        assert_eq!(serde_json::to_string(&js_num(1.0)).unwrap(), "1");
        assert_eq!(serde_json::to_string(&js_num(0.5)).unwrap(), "0.5");
        assert_eq!(js_num(f64::NAN), Value::Null);
        assert_eq!(js_num(f64::INFINITY), Value::Null);
    }

    #[test]
    fn number_语义覆盖_null_true_数组() {
        // 正本 `Number(opts.durationMs)`：null 是 0、true 是 1、[] 是 0、[5] 是 5、[1,2] 是 NaN
        assert_eq!(js_number_of_value(&json!(null)), Some(0.0));
        assert_eq!(js_number_of_value(&json!(true)), Some(1.0));
        assert_eq!(js_number_of_value(&json!([])), Some(0.0));
        assert_eq!(js_number_of_value(&json!([5])), Some(5.0));
        assert_eq!(js_number_of_value(&json!([1, 2])), None);
        assert_eq!(js_number_of_value(&json!("abc")), None);
        assert_eq!(js_number_of_value(&json!("")), Some(0.0));
    }

    #[test]
    fn 截断按_utf16_计数() {
        // `s.length > 200 ? s.slice(0,200) + '…'` —— 中文一个字 1 个码元
        let s: String = "鱼".repeat(200);
        assert_eq!(js_clip(&s, 200), s, "正好 200 不该被截");
        let s2: String = "鱼".repeat(201);
        let clipped = js_clip(&s2, 200);
        assert_eq!(clipped.chars().count(), 201, "200 个字 + 一个省略号");
        assert!(clipped.ends_with('…'));
        assert!(!clipped.ends_with("..."), "省略号必须是一个 U+2026");
    }

    #[test]
    fn id_text_只收字符串() {
        // 2026-11-02 血案的正本修法：对象一律当没传，不做 String() 兜底
        assert_eq!(id_text(Some(&json!("ses-1"))), Some("ses-1".to_string()));
        assert_eq!(id_text(Some(&json!("   "))), None);
        assert_eq!(id_text(Some(&json!({ "a": 1 }))), None);
        assert_eq!(id_text(Some(&json!(42))), None);
        assert_eq!(id_text(None), None);
    }

    // ---- 记录 ----

    #[test]
    fn 记账_最小字段() {
        let db = memdb();
        let r = record_tool_call(&db, &json!({ "tool": "Bash" })).unwrap();
        assert_eq!(r["ok"], true);
        assert_eq!(r["id"], 1);
        let (ok, dur, sess): (i64, Option<i64>, Option<String>) = db
            .query_row("SELECT ok, duration_ms, session FROM tool_calls WHERE id = 1", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?))
            })
            .unwrap();
        assert_eq!(ok, 0, "没写 ok 就是 0");
        assert_eq!(dur, None, "没写耗时就是 NULL");
        assert_eq!(sess, None);
    }

    #[test]
    fn 记账_空工具名报错() {
        let db = memdb();
        let err = record_tool_call(&db, &json!({ "tool": "   " })).unwrap_err();
        assert_eq!(err, "tool 必填");
        let err2 = record_tool_call(&db, &json!({})).unwrap_err();
        assert_eq!(err2, "tool 必填");
    }

    #[test]
    fn 记账_ok_必须是严格_true() {
        // `opts.ok === true` —— 字符串 "true" 不算成功（正本如此，实测 Node 一致）
        let db = memdb();
        record_tool_call(&db, &json!({ "tool": "S", "ok": "true" })).unwrap();
        let ok: i64 = db.query_row("SELECT ok FROM tool_calls", [], |r| r.get(0)).unwrap();
        assert_eq!(ok, 0, "字符串 \"true\" 不该被当成成功");
    }

    #[test]
    fn 记账_duration_null_存成_0() {
        // `Number.isFinite(Number(null))` → Number(null)=0 → 存的是 0，不是 NULL
        let db = memdb();
        record_tool_call(&db, &json!({ "tool": "D", "durationMs": null })).unwrap();
        let dur: Option<i64> = db.query_row("SELECT duration_ms FROM tool_calls", [], |r| r.get(0)).unwrap();
        assert_eq!(dur, Some(0), "null 应当变成 0（Number(null) === 0）");
    }

    #[test]
    fn 记账_小数耗时按_js_四舍五入() {
        let db = memdb();
        record_tool_call(&db, &json!({ "tool": "F", "durationMs": 12.6 })).unwrap();
        record_tool_call(&db, &json!({ "tool": "G", "durationMs": -1.5 })).unwrap();
        let a: i64 = db.query_row("SELECT duration_ms FROM tool_calls WHERE tool='F'", [], |r| r.get(0)).unwrap();
        let b: i64 = db.query_row("SELECT duration_ms FROM tool_calls WHERE tool='G'", [], |r| r.get(0)).unwrap();
        assert_eq!(a, 13);
        assert_eq!(b, -1, "Math.round(-1.5) 是 -1（向 +∞）");
    }

    #[test]
    fn 记账_参数头超200截断() {
        let db = memdb();
        record_tool_call(&db, &json!({ "tool": "C", "argsHead": "r".repeat(250) })).unwrap();
        let s: String = db.query_row("SELECT args_head FROM tool_calls", [], |r| r.get(0)).unwrap();
        assert_eq!(s.chars().count(), 201);
        assert!(s.ends_with('…'));
    }

    #[test]
    fn 记账_对象型_session_被丢弃() {
        // 2026-11-02 血案：以前会存成 "[object Object]"
        let db = memdb();
        record_tool_call(&db, &json!({ "tool": "X", "session": { "a": 1 }, "agent": 42 })).unwrap();
        let (sess, agent): (Option<String>, Option<String>) = db
            .query_row("SELECT session, agent FROM tool_calls", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap();
        assert_eq!(sess, None, "对象当没传，绝不该存成 \"[object Object]\"");
        assert_eq!(agent, None, "数字也不收（只收字符串）");
    }

    // ---- 查 ----

    #[test]
    fn 查_按成败过滤() {
        let db = memdb();
        seed(&db, "A", true, 1000, None, None);
        seed(&db, "A", false, 2000, Some("E"), None);

        let all = list_tool_calls(&db, Ok(50), None, None, None).unwrap();
        assert_eq!(all["calls"].as_array().unwrap().len(), 2);

        let only_ok = list_tool_calls(&db, Ok(50), None, Some(true), None).unwrap();
        assert_eq!(only_ok["calls"].as_array().unwrap().len(), 1);
        assert_eq!(only_ok["calls"][0]["ok"], true);

        let only_fail = list_tool_calls(&db, Ok(50), None, Some(false), None).unwrap();
        assert_eq!(only_fail["calls"].as_array().unwrap().len(), 1);
        assert_eq!(only_fail["calls"][0]["ok"], false);
        assert_eq!(only_fail["calls"][0]["errorCode"], "E");
    }

    #[test]
    fn 查_回执字段名与正本一致() {
        let db = memdb();
        seed(&db, "A", true, 1_700_000_000_000, None, Some(5));
        let r = list_tool_calls(&db, Ok(50), None, None, None).unwrap();
        let row = &r["calls"][0];
        for k in [
            "id", "time", "ts", "tool", "ok", "errorCode", "argsHead", "resultHead",
            "durationMs", "session",
        ] {
            assert!(row.get(k).is_some(), "缺字段 {k}：{row}");
        }
        // 正本**不**回 agent —— 多给一个字段也是不等价
        assert!(row.get("agent").is_none(), "多出了 agent 字段：{row}");
        assert_eq!(row["ok"], true);
        assert_eq!(row["durationMs"], 5);
    }

    #[test]
    fn 查_limit_小数是_500_不是兜底() {
        // SQLite 的 LIMIT 不收小数；把它"修"成默认值就不等价了
        let db = memdb();
        let e = list_tool_calls(&db, Err(()), None, None, None).unwrap_err();
        assert_eq!(e, "datatype mismatch");
    }

    #[test]
    fn 查_limit_参数语义与_js_一致() {
        // `Number(x) || 50` 之后 `Math.min(..., 500)`
        assert_eq!(limit_param(None, 50.0, 500.0), Ok(50));
        assert_eq!(limit_param(Some(""), 50.0, 500.0), Ok(50), "空串是假值 ⇒ 默认");
        assert_eq!(limit_param(Some("0"), 50.0, 500.0), Ok(50), "0 是假值 ⇒ 默认，不是 0 条");
        assert_eq!(limit_param(Some("abc"), 50.0, 500.0), Ok(50), "NaN ⇒ 默认");
        assert_eq!(limit_param(Some("-1"), 50.0, 500.0), Ok(-1), "负数原样（SQLite 里＝不限）");
        assert_eq!(limit_param(Some("1000"), 50.0, 500.0), Ok(500), "上限 500");
        assert_eq!(limit_param(Some("1.5"), 50.0, 500.0), Err(()), "小数要报错");
    }

    #[test]
    fn 查_days_非数字不加条件() {
        let db = memdb();
        seed(&db, "A", true, 1_700_000_000_000, None, None);
        // NaN 是"算不出来" ⇒ 正本不加 WHERE，仍是全部
        let r = list_tool_calls(&db, Ok(50), None, None, Some(f64::NAN)).unwrap();
        assert_eq!(r["calls"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn 查_按天数窗口过滤() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        seed(&db, "old", true, now - 10 * 86_400_000, None, None);
        seed(&db, "new", true, now - 1 * 86_400_000, None, None);
        let r = list_tool_calls(&db, Ok(50), None, None, Some(7.0)).unwrap();
        let arr = r["calls"].as_array().unwrap();
        assert_eq!(arr.len(), 1, "7 天窗口里只该剩最近那条：{r}");
        assert_eq!(arr[0]["tool"], "new");
    }

    // ---- 汇总 ----

    #[test]
    fn 汇总_计数与失败率() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        // 16 次调用里失败 1 次 ⇒ failRate 0.063（0.0625 五入，见 js_to_fixed3）
        for i in 0..16 {
            seed(&db, "Bash", i != 0, now - i * 1000, None, Some(10));
        }
        let r = tool_call_stats(&db, 7.0).unwrap();
        assert_eq!(r["total"], 16);
        assert_eq!(r["totalFails"], 1);
        let t = &r["tools"][0];
        assert_eq!(t["tool"], "Bash");
        assert_eq!(t["calls"], 16);
        assert_eq!(t["fails"], 1);
        assert_eq!(t["failRate"], json!(0.063), "1/16 必须进位成 0.063：{r}");
        assert_eq!(t["avgMs"], 10);
    }

    #[test]
    fn 汇总_days_非数字回_null_且零行() {
        let db = memdb();
        seed(&db, "A", true, chrono::Utc::now().timestamp_millis(), None, None);
        let r = tool_call_stats(&db, f64::NAN).unwrap();
        assert_eq!(r["days"], Value::Null, "Number(NaN) 在 JSON 里是 null");
        assert_eq!(r["tools"].as_array().unwrap().len(), 0, "NaN 比较恒假 ⇒ 零行");
    }

    #[test]
    fn 汇总_days_为0时窗口是空的() {
        let db = memdb();
        seed(&db, "A", true, chrono::Utc::now().timestamp_millis() - 1000, None, None);
        let r = tool_call_stats(&db, 0.0).unwrap();
        // since = now - 0 ⇒ 只剩"此刻及以后"，1 秒前那条不算
        assert_eq!(r["tools"].as_array().unwrap().len(), 0);
        assert_eq!(r["total"], 0);
    }

    #[test]
    fn 汇总_没有耗时记录时_avgMs_是_null() {
        let db = memdb();
        seed(&db, "A", false, chrono::Utc::now().timestamp_millis(), None, None);
        let r = tool_call_stats(&db, 7.0).unwrap();
        assert_eq!(r["tools"][0]["avgMs"], Value::Null, "AVG 全 NULL ⇒ avgMs null：{r}");
        assert_eq!(r["tools"][0]["failRate"], 1);
    }

    // ---- 清理 ----

    #[test]
    fn 清理_删掉老的留下新的() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        seed(&db, "old", true, now - 40 * 86_400_000, None, None);
        seed(&db, "new", true, now - 1 * 86_400_000, None, None);
        let r = prune_tool_calls(&db, 30.0).unwrap();
        assert_eq!(r["deleted"], 1);
        assert_eq!(r["keepDays"], 30);
        let left: i64 = db.query_row("SELECT COUNT(*) FROM tool_calls", [], |r| r.get(0)).unwrap();
        assert_eq!(left, 1, "只该删掉 40 天前那条");
        let name: String = db.query_row("SELECT tool FROM tool_calls", [], |r| r.get(0)).unwrap();
        assert_eq!(name, "new", "删错人了");
    }

    #[test]
    fn 清理_非数字天数不删任何东西() {
        let db = memdb();
        seed(&db, "x", true, 0, None, None);
        let r = prune_tool_calls(&db, f64::NAN).unwrap();
        assert_eq!(r["deleted"], 0);
        assert_eq!(r["keepDays"], Value::Null);
    }

    // ---- 经验候选 ----

    #[test]
    fn 分析_失败够三次才成候选() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..4 {
            seed(
                &db,
                "Bash",
                false,
                now - i * 1000,
                Some(if i == 0 { "E_PERM" } else { "E_TIMEOUT" }),
                None,
            );
        }
        for i in 0..5 {
            seed(&db, "Grep", true, now - i * 1000, None, None);
        }
        let r = analyze_lessons(&db, 7.0, 3.0).unwrap();
        assert_eq!(r["windowDays"], 7);
        assert_eq!(r["minFails"], 3);
        assert_eq!(r["candidates"], 1, "只有 Bash 够格：{r}");
        assert_eq!(r["found"][0]["tool"], "Bash");
        assert_eq!(r["found"][0]["fails"], 4);
        assert_eq!(r["found"][0]["codes"][0]["code"], "E_TIMEOUT");
        assert_eq!(r["found"][0]["codes"][0]["n"], 3);
        assert_eq!(r["found"][0]["codes"][1]["code"], "E_PERM");
    }

    #[test]
    fn 分析_阈值放宽会多出候选() {
        // minFails=2 时 Read（失败 2 次）也该进来 —— 这条能区分阈值有没有真生效
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..4 {
            seed(&db, "Bash", false, now - i * 1000, None, None);
        }
        for i in 0..2 {
            seed(&db, "Read", false, now - i * 1000, None, None);
        }
        let strict = analyze_lessons(&db, 7.0, 3.0).unwrap();
        assert_eq!(strict["candidates"], 1);
        let loose = analyze_lessons(&db, 7.0, 2.0).unwrap();
        assert_eq!(loose["candidates"], 2, "阈值放宽后 Read 也该成候选：{loose}");
    }

    #[test]
    fn 分析_重跑不会把已审的打回候选() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..3 {
            seed(&db, "Bash", false, now - i * 1000, None, None);
        }
        analyze_lessons(&db, 7.0, 3.0).unwrap();
        let id: i64 = db.query_row("SELECT id FROM tool_lessons", [], |r| r.get(0)).unwrap();
        review_lesson(&db, &json!({ "id": id, "status": "accepted", "note": "看过了" })).unwrap();
        analyze_lessons(&db, 7.0, 3.0).unwrap();

        let (status, note): (String, Option<String>) = db
            .query_row("SELECT status, note FROM tool_lessons WHERE id = ?", params![id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(status, "accepted", "重跑分析把审过的结果抹掉了");
        assert_eq!(note.as_deref(), Some("看过了"));
        let n: i64 = db.query_row("SELECT COUNT(*) FROM tool_lessons", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "同一 (tool,kind,window) 只该留一条");
    }

    #[test]
    fn 分析_无错误码要给中文兜底() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..3 {
            seed(&db, "Read", false, now - i * 1000, None, None);
        }
        let r = analyze_lessons(&db, 7.0, 3.0).unwrap();
        assert_eq!(r["found"][0]["codes"][0]["code"], "(无错误码)");
    }

    #[test]
    fn 分析_minFails_非数字不出候选() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..10 {
            seed(&db, "Bash", false, now - i * 1000, None, None);
        }
        let r = analyze_lessons(&db, 7.0, f64::NAN).unwrap();
        assert_eq!(r["minFails"], Value::Null);
        assert_eq!(r["candidates"], 0, "NaN 比较恒假 ⇒ 零候选");
    }

    #[test]
    fn 分析_证据里带最近三条失败的参数头() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..5 {
            db.execute(
                "INSERT INTO tool_calls (ts, tool, ok, error_code, args_head) VALUES (?,?,?,?,?)",
                params![now - i * 1000, "Bash", 0, "E", format!("cmd{i}")],
            )
            .unwrap();
        }
        analyze_lessons(&db, 7.0, 3.0).unwrap();
        let ev: String = db.query_row("SELECT evidence FROM tool_lessons", [], |r| r.get(0)).unwrap();
        let v: Value = serde_json::from_str(&ev).unwrap();
        let rf = v["recentFails"].as_array().unwrap();
        assert_eq!(rf.len(), 3, "正本 LIMIT 3：{ev}");
        assert_eq!(rf[0]["args"], "cmd0", "要按 ts DESC，最新那条在前");
    }

    // ---- 列候选 ----

    #[test]
    fn 列候选_按状态过滤() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..3 {
            seed(&db, "Bash", false, now - i * 1000, None, None);
        }
        analyze_lessons(&db, 7.0, 3.0).unwrap();

        let cand = list_lessons(&db, Some("candidate"), Ok(50)).unwrap();
        assert_eq!(cand["lessons"].as_array().unwrap().len(), 1);
        let acc = list_lessons(&db, Some("accepted"), Ok(50)).unwrap();
        assert_eq!(acc["lessons"].as_array().unwrap().len(), 0);
        let all = list_lessons(&db, None, Ok(50)).unwrap();
        assert_eq!(all["lessons"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn 列候选_回执字段名与正本一致() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..3 {
            seed(&db, "Bash", false, now - i * 1000, None, None);
        }
        analyze_lessons(&db, 7.0, 3.0).unwrap();
        let r = list_lessons(&db, Some("candidate"), Ok(50)).unwrap();
        let row = &r["lessons"][0];
        for k in [
            "id", "tool", "kind", "windowDays", "fails", "calls", "failRate", "status",
            "createdAt", "reviewedAt", "note", "itemId", "evidence",
        ] {
            assert!(row.get(k).is_some(), "缺字段 {k}：{row}");
        }
        assert_eq!(row["windowDays"], 7);
        assert_eq!(row["failRate"], 1);
        assert_eq!(row["status"], "candidate");
        assert_eq!(row["reviewedAt"], Value::Null);
        assert_eq!(row["itemId"], Value::Null);
        assert_eq!(row["evidence"]["codes"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn 列候选_坏证据不让整张列表挂掉() {
        // `(r.evidence || '{}')` 解析失败就当 {} —— 正本就是这么兜的
        let db = memdb();
        db.execute(
            "INSERT INTO tool_lessons (tool, kind, window_days, fails, calls, evidence, status, created_at) \
             VALUES ('X','repeat_fail',7,1,1,'不是 JSON','candidate',1)",
            [],
        )
        .unwrap();
        let r = list_lessons(&db, Some("candidate"), Ok(50)).unwrap();
        assert_eq!(r["lessons"].as_array().unwrap().len(), 1);
        assert_eq!(r["lessons"][0]["evidence"], json!({}));
    }

    // ---- 审 ----

    #[test]
    fn 审_状态只能是两种() {
        let db = memdb();
        let e = review_lesson(&db, &json!({ "id": 1, "status": "maybe" })).unwrap_err();
        assert_eq!(e, "status 只能是 accepted / rejected");
        // 缺 status 也一样拒（undefined 不在 ['accepted','rejected'] 里）
        let e2 = review_lesson(&db, &json!({ "id": 1 })).unwrap_err();
        assert_eq!(e2, "status 只能是 accepted / rejected");
    }

    #[test]
    fn 审_没有这条候选时文案照抄() {
        let db = memdb();
        let e = review_lesson(&db, &json!({ "id": 9999, "status": "accepted" })).unwrap_err();
        assert_eq!(e, "没有这条候选（id 9999）");
        // ⚠️ 键不存在时正本拼出来是 `undefined`（不是 null）—— 实测 Node 一致
        let e2 = review_lesson(&db, &json!({ "status": "accepted" })).unwrap_err();
        assert_eq!(e2, "没有这条候选（id undefined）");
        // 显式 null 才是 null
        let e3 = review_lesson(&db, &json!({ "id": null, "status": "accepted" })).unwrap_err();
        assert_eq!(e3, "没有这条候选（id null）");
    }

    #[test]
    fn 审_不传_note_时保留原备注() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..3 {
            seed(&db, "Bash", false, now - i * 1000, None, None);
        }
        analyze_lessons(&db, 7.0, 3.0).unwrap();
        let id: i64 = db.query_row("SELECT id FROM tool_lessons", [], |r| r.get(0)).unwrap();

        review_lesson(&db, &json!({ "id": id, "status": "accepted", "note": "第一版" })).unwrap();
        review_lesson(&db, &json!({ "id": id, "status": "rejected" })).unwrap();
        let (status, note): (String, Option<String>) = db
            .query_row("SELECT status, note FROM tool_lessons WHERE id = ?", params![id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .unwrap();
        assert_eq!(status, "rejected");
        assert_eq!(note.as_deref(), Some("第一版"), "COALESCE 没兜住，备注被清掉了");
    }

    #[test]
    fn 审_accepted_不会自己写进记忆() {
        // 正本的硬规矩：审只改状态，写不写记忆要人来调 remember
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..3 {
            seed(&db, "Bash", false, now - i * 1000, None, None);
        }
        analyze_lessons(&db, 7.0, 3.0).unwrap();
        let id: i64 = db.query_row("SELECT id FROM tool_lessons", [], |r| r.get(0)).unwrap();
        let r = review_lesson(&db, &json!({ "id": id, "status": "accepted" })).unwrap();
        assert_eq!(r["ok"], true);
        assert_eq!(r["status"], "accepted");
        let item_id: Option<i64> = db
            .query_row("SELECT item_id FROM tool_lessons WHERE id = ?", params![id], |r| r.get(0))
            .unwrap();
        assert_eq!(item_id, None, "审不该顺手回填 item_id（那等于偷偷写记忆）");
    }

    // ---- 链接 ----

    #[test]
    fn 链接_不存在也回_ok_照抄() {
        // 正本不查存在性：UPDATE 影响 0 行也回 {ok:true}
        let db = memdb();
        let r = link_lesson_item(&db, &json!({ "id": 9999, "itemId": 77 })).unwrap();
        assert_eq!(r["ok"], true);
        assert_eq!(r["id"], 9999);
        assert_eq!(r["itemId"], 77);
    }

    #[test]
    fn 链接_缺参数变_null() {
        // `Number(undefined)` 是 NaN ⇒ JSON null（正本实测一致）
        let db = memdb();
        let r = link_lesson_item(&db, &json!({ "itemId": 77 })).unwrap();
        assert_eq!(r["ok"], true);
        assert_eq!(r["id"], Value::Null);
        let r2 = link_lesson_item(&db, &json!({ "id": 1 })).unwrap();
        assert_eq!(r2["itemId"], Value::Null);
    }

    #[test]
    fn 链接_能把_item_id_回填进库() {
        let db = memdb();
        let now = chrono::Utc::now().timestamp_millis();
        for i in 0..3 {
            seed(&db, "Bash", false, now - i * 1000, None, None);
        }
        analyze_lessons(&db, 7.0, 3.0).unwrap();
        let id: i64 = db.query_row("SELECT id FROM tool_lessons", [], |r| r.get(0)).unwrap();
        link_lesson_item(&db, &json!({ "id": id, "itemId": 4048 })).unwrap();
        let got: Option<i64> = db
            .query_row("SELECT item_id FROM tool_lessons WHERE id = ?", params![id], |r| r.get(0))
            .unwrap();
        assert_eq!(got, Some(4048));
    }
}
