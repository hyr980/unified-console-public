//! 系统通知：「你的永久层可能要加东西，来自己看看」（3 条路由）。
//!
//! 正本＝旧 Node：
//!   · 路由分发 `backend/memory/service/index.mjs:1485-1522`
//!   · 实现 `backend/memory/service/lib/protocol/tasks.mjs:718-770`（`agent_notices` 那张表）
//!   · 身份解析 `index.mjs:2834-2862` 的 `resolveEmotionAgent`
//!
//! 分工（正本注释写明，别自己加戏）：
//!   「我弄完了对系统说一声『弄完了』，**由系统去叫**她们自己来看」——
//!   这里只递话，**不代写**永久层：永久层里是红线与人设，是谁的东西就该谁写。
//!   她不在就**留着**：通知不设过期（表里只有 `delivered_at` 与 `acked_at`，
//!   没有过期字段），等她自己过来时一次把没看的全给她。
//!
//! ⚠️ 三条都是**直接回数据库行**（`SELECT *`），字段名是 snake_case 的
//!    `agent_id / from_agent / task_id / created_at / delivered_at / acked_at`，
//!    **不是** camelCase。别"顺手统一"成本项目的驼峰风格 —— 前端按名取值。
//!
//! ⚠️ 已知的**一处不等价**（不假装一样）：
//!    serde_json 默认 object 是 `BTreeMap` ⇒ 字段按字典序输出，而 JS 保留建表顺序
//!    （id / agent_id / from_agent / task_id / kind / text / created_at / delivered_at / acked_at）。
//!    字段集合与取值完全一致，只是顺序不同。

use crate::http_api::MemoryState;
use crate::jscompat::js_number;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use console_shared::env::constant_time_eq;
use console_shared::identity::{is_valid_agent_id, normalize_agent_id};
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;

/// 没有身份时叫什么 —— 正本 `lib/agents.mjs:45` 的 `DEFAULT_AGENT`。
///
/// ⚠️ 这里**用不到**它作为"兜底身份"（`/notices/*` 没身份就直接 400），
///    但 `ackNotices`/`pendingNotices` 内部都会 `normalizeAgentId(agentId)`，
///    空串会变成 `unclaimed`。留着这个名字是为了和正本对得上。
pub const DEFAULT_AGENT: &str = "unclaimed";

/// 建表（幂等）—— 正本 `tasks.mjs` 的 SCHEMA 里那一段。
///
/// 主库由 `db::SCHEMA` 一次建好，这里只兜"测试里的内存库"这种没有主库 schema 的场合。
fn ensure_notices(db: &Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS agent_notices (
          id           INTEGER PRIMARY KEY AUTOINCREMENT,
          agent_id     TEXT NOT NULL,
          from_agent   TEXT,
          task_id      TEXT,
          kind         TEXT NOT NULL DEFAULT 'permanent-layer',
          text         TEXT NOT NULL,
          created_at   INTEGER NOT NULL,
          delivered_at INTEGER,
          acked_at     INTEGER
        );
        CREATE INDEX IF NOT EXISTS idx_notices_agent ON agent_notices(agent_id, acked_at);
        CREATE INDEX IF NOT EXISTS idx_notices_pending ON agent_notices(delivered_at, id);
        "#,
    )
}

/// `normalizeAgentId(v)` —— 正本 `lib/agents.mjs:57`：算不出来就退回 `unclaimed`。
///
/// ⚠️ 归一化规则的正本在 `shared/identity.mjs`（Rust 侧是 `console_shared::identity`），
///    这里只加"给空就当默认 agent"这一条本模块的语义，**不重抄规则**。
fn normalize_with_default(v: &str) -> String {
    let id = normalize_agent_id(v);
    if id.is_empty() {
        DEFAULT_AGENT.to_string()
    } else {
        id
    }
}

/// 身份解析失败时的三种回执 —— 逐字照抄 `resolveEmotionAgent`。
///
/// ⚠️ 文案里写的是「情绪」而不是「通知」：正本 `resolveEmotionAgent` 原本是给
///    `/emotion2/*` 写的，`/notices/*` **复用了同一个函数**，所以错误文案就带着"情绪"两个字。
///    实测（本机起 Node 实例）`GET /notices/pending` 无身份时回的正是
///    `{"ok":false,"code":"no-identity","error":"情绪要有主人：……"}`。
///    照着改写成"通知要有主人"*看着*更像对的，但那就是行为不等价。
fn identity_error(status: StatusCode, code: &str, error: String) -> Response {
    (
        status,
        Json(json!({ "ok": false, "code": code, "error": error })),
    )
        .into_response()
}

/// `resolveEmotionAgent(req, url, body)`（拿不到 body 的分支）。
///
/// 规矩（正本注释）：
///   ① 默认 = 请求头 `x-mem3-agent`（插件代报的宿主身份，AI 改不了）；
///   ② `?agent=` 显式指定**别人** ⇒ 必须带内部凭条 `x-console-internal`（界面/管理端用）；
///   ③ 什么都不带 ⇒ 400。**不许**默默落到默认 agent —— 那等于谁都能读或写 `unclaimed` 的账。
///
/// ⚠️ 只认 `?agent=`，**不认** `?agentId=`（`/bucket/*` 那个 authorize 才认两个）。
/// ⚠️ **刻意不读 body 里的 agentId**：允许 body 自报等于「谁能读别人的通知」由调用方自己说了算。
///
/// ⚠️ 内部凭条**只认环境变量** `CONSOLE_INTERNAL_TOKEN`，不回退去读 token 文件 ——
///    正本 `index.mjs:2838` 就是 `String(process.env.CONSOLE_INTERNAL_TOKEN || '')`。
///    （本 crate 的 `/bucket/*`、`/agent/budget` 走的是"环境变量 + 文件"两路，
///     那是另一条路的既有实现；这里为了等价与 Node 保持一致，只认环境变量。）
fn resolve_agent(st: &MemoryState, headers: &HeaderMap, q: &HashMap<String, String>) -> Result<String, Response> {
    let qs_agent = q.get("agent").map(|s| s.trim()).unwrap_or("");
    let hdr = headers
        .get("x-mem3-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim()
        .to_string();

    if !qs_agent.is_empty() {
        let expect = st.internal_token_env.as_str();
        let got = headers
            .get("x-console-internal")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        if expect.is_empty() || !constant_time_eq(got, expect) {
            return Err(identity_error(
                StatusCode::FORBIDDEN,
                "internal-token-required",
                "用 ?agent= 读写别人的情绪需要内部凭条（x-console-internal）".to_string(),
            ));
        }
        let id = normalize_agent_id(qs_agent);
        if !is_valid_agent_id(&id) {
            return Err(identity_error(
                StatusCode::BAD_REQUEST,
                "invalid-agent-id",
                format!("?agent= 算不出合法 id：{qs_agent:?}"),
            ));
        }
        return Ok(id);
    }

    let me = normalize_agent_id(&hdr);
    if hdr.is_empty() || !is_valid_agent_id(&me) {
        return Err(identity_error(
            StatusCode::BAD_REQUEST,
            "no-identity",
            "情绪要有主人：要么带 x-mem3-agent（自己的），要么用 ?agent= 加内部凭条（看/管别人的）"
                .to_string(),
        ));
    }
    Ok(me)
}

/// 把一行 `agent_notices` 变成 JSON —— `SELECT *` 的等价物。
///
/// 字段名是**数据库列名原样**（snake_case），不是驼峰。
fn notice_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Value> {
    Ok(json!({
        "id": r.get::<_, i64>(0)?,
        "agent_id": r.get::<_, String>(1)?,
        "from_agent": r.get::<_, Option<String>>(2)?,
        "task_id": r.get::<_, Option<String>>(3)?,
        "kind": r.get::<_, String>(4)?,
        "text": r.get::<_, String>(5)?,
        "created_at": r.get::<_, i64>(6)?,
        "delivered_at": r.get::<_, Option<i64>>(7)?,
        "acked_at": r.get::<_, Option<i64>>(8)?,
    }))
}

const NOTICE_COLS: &str =
    "SELECT id, agent_id, from_agent, task_id, kind, text, created_at, delivered_at, acked_at \
     FROM agent_notices";

/// `pendingNotices(db, {agentId, limit})` —— 正本 `tasks.mjs:738`。
///
/// 「某人还没看的通知（她进会话时系统喂给她的就是这份）」。
/// 排序 `ORDER BY id DESC`：**最新的在前**（不是按创建时间升序）。
pub fn pending_notices(db: &Connection, agent_id: &str, limit: i64) -> Result<Vec<Value>, String> {
    ensure_notices(db).map_err(|e| e.to_string())?;
    let who = normalize_with_default(agent_id);
    let mut stmt = db
        .prepare(&format!(
            "{NOTICE_COLS} WHERE agent_id = ? AND acked_at IS NULL ORDER BY id DESC LIMIT ?"
        ))
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![who, limit], notice_row)
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rows)
}

/// `undeliveredNotices(db, {limit})` —— 正本 `tasks.mjs:748`。
///
/// 「系统该叫但还没叫的」（后台把这份取走、挨个叫醒，然后 `markNoticed`）。
/// 排序 `ORDER BY id`（升序）—— 和 pending 相反，因为投递要按到达顺序来。
pub fn undelivered_notices(db: &Connection, limit: i64) -> Result<Vec<Value>, String> {
    ensure_notices(db).map_err(|e| e.to_string())?;
    let mut stmt = db
        .prepare(&format!("{NOTICE_COLS} WHERE delivered_at IS NULL ORDER BY id LIMIT ?"))
        .map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(params![limit], notice_row)
        .map_err(|e| e.to_string())?
        .filter_map(|r| r.ok())
        .collect();
    Ok(rows)
}

/// `ackNotices(db, {agentId, noticeId, now})` —— 正本 `tasks.mjs:761`。
///
/// 「她看过了（『我知道了』）。不给 id 就把这个人的**全部**标记为已看。」
///
/// ⚠️⚠️ 给了 id 的这条**不校验归属**：`WHERE id = ? AND acked_at IS NULL` 里
///     **没有** `agent_id` 条件 ⇒ 谁都能 ack 任何一条（包括别人的）。
///     实测（本机 Node）：拿 `agentId=codex` 去 ack fish 的 2 号，回 `{acked:1}`。
///     这是正本的既有行为，照抄；它是不是缺陷是另一个决定，补接口时不该顺手改。
///
/// ⚠️ `WHERE ... acked_at IS NULL` 让重复 ack 回 `{acked:0}` 而不是报错（幂等）。
pub fn ack_notices(db: &Connection, agent_id: &str, notice_id: Option<f64>, now: i64) -> Result<i64, String> {
    ensure_notices(db).map_err(|e| e.to_string())?;
    match notice_id {
        Some(id) if id.is_finite() => {
            // `Number(noticeId)`；非整数绑进去是 REAL，SQLite 里 `id = 1.5` 匹配不到任何行
            let n = db
                .execute(
                    "UPDATE agent_notices SET acked_at = ? WHERE id = ? AND acked_at IS NULL",
                    params![now, id],
                )
                .map_err(|e| e.to_string())?;
            Ok(n as i64)
        }
        // `noticeId == null` 走下面这条；NaN 也算"给不出 id"（比较恒假，效果等同 0 行）
        Some(_) => Ok(0),
        None => {
            let who = normalize_with_default(agent_id);
            let n = db
                .execute(
                    "UPDATE agent_notices SET acked_at = ? WHERE agent_id = ? AND acked_at IS NULL",
                    params![now, who],
                )
                .map_err(|e| e.to_string())?;
            Ok(n as i64)
        }
    }
}

// ─────────────────────────── HTTP 层 ───────────────────────────

/// 正本块尾那条 404（`index.mjs:2799`）：`{error:'not found', path}`。
fn not_found(path: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "not found", "path": path })),
    )
        .into_response()
}

/// 正本外层 catch 的统一出口：500 `{"error": "..."}`。
fn internal_error(e: String) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": e })),
    )
        .into_response()
}

/// `Math.min(Number(limit) || def, cap)` —— 字符串参数的版本。
///
/// JS 语义（实测 Node）：
///   `?limit=`    → `'' || 20` → 20
///   `?limit=0`   → `'0'` 真值 → `Number('0') || 20` → 20
///   `?limit=abc` → `NaN || 20` → 20
///   `?limit=1.5` → 1.5 → `Math.min(1.5, cap)` → 1.5 → SQLite `LIMIT 1.5` ⇒ **500**
///   `?limit=1000`→ 夹到 cap
fn notice_limit(raw: Option<&str>, default: f64, cap: f64) -> Result<i64, ()> {
    let n = match raw {
        Some(s) if !s.is_empty() => js_number(s).unwrap_or(f64::NAN),
        _ => default,
    };
    let n = if n == 0.0 || n.is_nan() { default } else { n };
    let n = n.min(cap);
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(());
    }
    Ok(n as i64)
}

/// 空 body 当 `{}`；解析失败 → 500 `invalid JSON`（正本 `readBody` 的 reject 消息）。
fn parse_body(bytes: &Bytes) -> Result<Value, Response> {
    if bytes.is_empty() {
        return Ok(json!({}));
    }
    match serde_json::from_slice::<Value>(bytes) {
        Ok(v) => Ok(v),
        Err(_) => Err(internal_error("invalid JSON".to_string())),
    }
}

/// `GET /notices/pending` —— 她进会话时系统喂给她的那份。
pub async fn handle_notices_pending(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let agent_id = match resolve_agent(&st, &headers, &q) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    // `Math.min(Number(limit) || 20, 100)`
    let limit = match notice_limit(q.get("limit").map(String::as_str), 20.0, 100.0) {
        Ok(n) => n,
        Err(()) => return internal_error("datatype mismatch".to_string()),
    };
    let db = st.main_db.lock().unwrap();
    match pending_notices(&db, &agent_id, limit) {
        Ok(items) => Json(json!({
            "ok": true,
            "agentId": agent_id,
            "count": items.len(),
            "notices": items,
        }))
        .into_response(),
        Err(e) => internal_error(e),
    }
}

/// `POST /notices/ack` —— 她看过了。不给 id 就把这个人的全部标成已看。
///
/// ⚠️ `body.id ?? null`：显式 `null` 与"不传"都走"全部已看"那条路。
pub async fn handle_notices_ack(
    State(st): State<MemoryState>,
    method: Method,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Bytes,
) -> Response {
    if method != Method::POST {
        return not_found("/notices/ack");
    }
    let payload = match parse_body(&body) {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let agent_id = match resolve_agent(&st, &headers, &q) {
        Ok(id) => id,
        Err(resp) => return resp,
    };
    let notice_id = match payload.get("id") {
        None | Some(Value::Null) => None,
        Some(v) => crate::toolcalls::js_number_of_value(v),
    };
    let now = chrono::Utc::now().timestamp_millis();
    let db = st.main_db.lock().unwrap();
    match ack_notices(&db, &agent_id, notice_id, now) {
        Ok(acked) => Json(json!({ "ok": true, "agentId": agent_id, "acked": acked })).into_response(),
        Err(e) => internal_error(e),
    }
}

/// `GET /notices/undelivered` —— 后台取「该叫但还没叫」的那批。
///
/// ⚠️ 这条**不要身份**（正本没调 `resolveEmotionAgent`）：它是给后台投递方用的，
///    一次看全部待投，不分人。
pub async fn handle_notices_undelivered(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    // `Math.min(Number(limit) || 20, 200)`
    let limit = match notice_limit(q.get("limit").map(String::as_str), 20.0, 200.0) {
        Ok(n) => n,
        Err(()) => return internal_error("datatype mismatch".to_string()),
    };
    let db = st.main_db.lock().unwrap();
    match undelivered_notices(&db, limit) {
        Ok(items) => Json(json!({ "ok": true, "notices": items })).into_response(),
        Err(e) => internal_error(e),
    }
}

// ─────────────────────────── 测试 ───────────────────────────

#[cfg(test)]
mod tests {
    use super::*;

    fn memdb() -> Connection {
        let c = Connection::open_in_memory().unwrap();
        ensure_notices(&c).unwrap();
        c
    }

    fn seed(db: &Connection, agent: &str, text: &str, ts: i64) -> i64 {
        db.execute(
            "INSERT INTO agent_notices (agent_id, from_agent, task_id, kind, text, created_at) \
             VALUES (?,?,?,?,?,?)",
            params![agent, "system", Option::<String>::None, "permanent-layer", text, ts],
        )
        .unwrap();
        db.last_insert_rowid()
    }

    #[test]
    fn 待看_只给这个人的_且最新在前() {
        let db = memdb();
        seed(&db, "fish", "第一条", 1000);
        let second = seed(&db, "fish", "第二条", 2000);
        seed(&db, "codex", "别人的", 3000);

        let items = pending_notices(&db, "fish", 20).unwrap();
        assert_eq!(items.len(), 2, "只该有 fish 的两条：{items:?}");
        assert_eq!(items[0]["text"], "第二条", "ORDER BY id DESC ⇒ 最新的在前");
        assert_eq!(items[0]["id"], second);
        assert_eq!(items[0]["agent_id"], "fish");
    }

    #[test]
    fn 待看_回的是数据库列名不是驼峰() {
        let db = memdb();
        seed(&db, "fish", "x", 1);
        let items = pending_notices(&db, "fish", 20).unwrap();
        let row = &items[0];
        for k in ["id", "agent_id", "from_agent", "task_id", "kind", "text", "created_at", "delivered_at", "acked_at"] {
            assert!(row.get(k).is_some(), "缺字段 {k}：{row}");
        }
        // 驼峰版本**不该**出现 —— 多一个字段也是不等价
        assert!(row.get("agentId").is_none(), "不该有 agentId：{row}");
        assert_eq!(row["kind"], "permanent-layer");
        assert_eq!(row["delivered_at"], Value::Null);
        assert_eq!(row["acked_at"], Value::Null);
    }

    #[test]
    fn 待看_已看过的不会再出现() {
        let db = memdb();
        let id = seed(&db, "fish", "看过了", 1);
        seed(&db, "fish", "没看", 2);
        ack_notices(&db, "fish", Some(id as f64), 99).unwrap();
        let items = pending_notices(&db, "fish", 20).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["text"], "没看");
    }

    #[test]
    fn 待看_limit_生效() {
        let db = memdb();
        for i in 0..5 {
            seed(&db, "fish", &format!("n{i}"), i);
        }
        assert_eq!(pending_notices(&db, "fish", 2).unwrap().len(), 2);
    }

    #[test]
    fn 待投_不分人且按到达顺序() {
        let db = memdb();
        seed(&db, "fish", "一", 1000);
        seed(&db, "codex", "二", 2000);
        let items = undelivered_notices(&db, 20).unwrap();
        assert_eq!(items.len(), 2, "待投的是全体，不分人：{items:?}");
        assert_eq!(items[0]["text"], "一", "ORDER BY id ⇒ 先到先投");
        assert_eq!(items[1]["text"], "二");
    }

    #[test]
    fn 待投_看过不等于投过() {
        // delivered_at（系统叫过没）和 acked_at（她看过没）是两件事
        let db = memdb();
        let id = seed(&db, "fish", "看过了但没叫过", 1);
        ack_notices(&db, "fish", Some(id as f64), 99).unwrap();
        assert_eq!(
            undelivered_notices(&db, 20).unwrap().len(),
            1,
            "ack 不该顺手把 delivered_at 打上"
        );
        // 反过来：投过的仍在待看里
        db.execute("UPDATE agent_notices SET delivered_at = 5 WHERE id = ?", params![id]).unwrap();
        let _ = pending_notices(&db, "fish", 20).unwrap();
        // 上面那条已 ack，所以本来就不在待看；用一条新的来验
        let id2 = seed(&db, "fish", "叫过没看", 2);
        db.execute("UPDATE agent_notices SET delivered_at = 5 WHERE id = ?", params![id2]).unwrap();
        let items = pending_notices(&db, "fish", 20).unwrap();
        assert_eq!(items.len(), 1, "投递状态不影响『还没看』: {items:?}");
        assert_eq!(items[0]["text"], "叫过没看");
    }

    #[test]
    fn ack_给id时幂等() {
        let db = memdb();
        let id = seed(&db, "fish", "x", 1);
        assert_eq!(ack_notices(&db, "fish", Some(id as f64), 10).unwrap(), 1);
        assert_eq!(ack_notices(&db, "fish", Some(id as f64), 20).unwrap(), 0, "第二次该是 0");
    }

    #[test]
    fn ack_给id时不校验归属_照抄正本() {
        // ⚠️ 正本 `WHERE id = ? AND acked_at IS NULL` 里没有 agent_id ⇒ 谁都能 ack 别人的。
        //    实测 Node 一致（agentId=codex ack fish 的 2 号 ⇒ {acked:1}）。
        let db = memdb();
        let fish_id = seed(&db, "fish", "fish 的", 1);
        let n = ack_notices(&db, "codex", Some(fish_id as f64), 10).unwrap();
        assert_eq!(n, 1, "正本允许越权 ack，这里必须能复现（不是我去放宽的）");
        let acked: Option<i64> = db
            .query_row("SELECT acked_at FROM agent_notices WHERE id = ?", params![fish_id], |r| r.get(0))
            .unwrap();
        assert_eq!(acked, Some(10));
    }

    #[test]
    fn ack_不给id就把这个人的全部标掉() {
        let db = memdb();
        seed(&db, "fish", "一", 1);
        seed(&db, "fish", "二", 2);
        let other = seed(&db, "codex", "别人的", 3);
        let n = ack_notices(&db, "fish", None, 10).unwrap();
        assert_eq!(n, 2);
        assert_eq!(pending_notices(&db, "fish", 20).unwrap().len(), 0);
        // 别人的没被动
        let still: Option<i64> = db
            .query_row("SELECT acked_at FROM agent_notices WHERE id = ?", params![other], |r| r.get(0))
            .unwrap();
        assert_eq!(still, None, "不该顺手动别人的通知");
    }

    #[test]
    fn ack_id为null时走全部已看那条路() {
        let db = memdb();
        seed(&db, "fish", "一", 1);
        let n = ack_notices(&db, "fish", None, 10).unwrap();
        assert_eq!(n, 1, "null 必须等同于『没给 id』");
    }

    #[test]
    fn 身份_没头就是_400_no_identity() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = crate::db::MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
        let st = MemoryState::open(paths).unwrap();
        let headers = HeaderMap::new();
        let q: HashMap<String, String> = HashMap::new();
        let err = resolve_agent(&st, &headers, &q).unwrap_err();
        assert_eq!(err.status(), StatusCode::BAD_REQUEST);
    }

    #[test]
    fn 身份_带头就用头里的() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = crate::db::MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
        let st = MemoryState::open(paths).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert("x-mem3-agent", "The.Coding Assistant.exe".parse().unwrap());
        let q: HashMap<String, String> = HashMap::new();
        // 归一化之后才落库 —— 正本 `normalizeAgentId` 的规矩
        assert_eq!(resolve_agent(&st, &headers, &q).unwrap(), "the-coding-assistant");
    }

    #[test]
    fn 身份_点名别人必须带内部凭条() {
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = crate::db::MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
        let mut st = MemoryState::open(paths).unwrap();
        st.internal_token_env = "tok-123".to_string();

        let mut q: HashMap<String, String> = HashMap::new();
        q.insert("agent".to_string(), "codex".to_string());

        // 不带凭条 ⇒ 403
        let err = resolve_agent(&st, &HeaderMap::new(), &q).unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);

        // 带对了 ⇒ 放行
        let mut headers = HeaderMap::new();
        headers.insert("x-console-internal", "tok-123".parse().unwrap());
        assert_eq!(resolve_agent(&st, &headers, &q).unwrap(), "codex");
    }

    #[test]
    fn 身份_环境变量没设时点名别人一律403() {
        // 正本：`if (!expectTok || tok !== expectTok)` ⇒ 没配令牌时连"正确凭条"也进不来
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = crate::db::MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
        let mut st = MemoryState::open(paths).unwrap();
        st.internal_token_env = String::new();
        // 就算磁盘上有 token 文件也不该被用上（正本只认环境变量）
        let _ = console_shared::env::mint_internal_token(&tmp.path().to_path_buf());

        let mut q: HashMap<String, String> = HashMap::new();
        q.insert("agent".to_string(), "codex".to_string());
        let mut headers = HeaderMap::new();
        headers.insert("x-console-internal", "anything".parse().unwrap());
        let err = resolve_agent(&st, &headers, &q).unwrap_err();
        assert_eq!(err.status(), StatusCode::FORBIDDEN);
    }

    #[test]
    fn 身份_不认_agentId_只认_agent() {
        // `/bucket/*` 认 `?agentId=`，`/notices/*` 只认 `?agent=`（正本 `searchParams.get('agent')`）
        let tmp = tempfile::TempDir::new().unwrap();
        let paths = crate::db::MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
        let st = MemoryState::open(paths).unwrap();
        let mut q: HashMap<String, String> = HashMap::new();
        q.insert("agentId".to_string(), "codex".to_string());
        // 没有 x-mem3-agent ⇒ 400（说明 agentId 没被当成身份）
        assert_eq!(
            resolve_agent(&st, &HeaderMap::new(), &q).unwrap_err().status(),
            StatusCode::BAD_REQUEST
        );
    }

    #[test]
    fn 限额_语义与_js_一致() {
        assert_eq!(notice_limit(None, 20.0, 100.0), Ok(20));
        assert_eq!(notice_limit(Some(""), 20.0, 100.0), Ok(20));
        assert_eq!(notice_limit(Some("0"), 20.0, 100.0), Ok(20), "0 被 || 兜成默认");
        assert_eq!(notice_limit(Some("abc"), 20.0, 100.0), Ok(20), "NaN 被 || 兜成默认");
        assert_eq!(notice_limit(Some("5"), 20.0, 100.0), Ok(5));
        assert_eq!(notice_limit(Some("1000"), 20.0, 100.0), Ok(100), "夹到上限");
        assert_eq!(notice_limit(Some("1.5"), 20.0, 100.0), Err(()), "小数要 500");
    }

    #[test]
    fn 空库也能查() {
        let db = memdb();
        assert!(pending_notices(&db, "fish", 20).unwrap().is_empty());
        assert!(undelivered_notices(&db, 20).unwrap().is_empty());
        assert_eq!(ack_notices(&db, "fish", None, 1).unwrap(), 0);
    }
}
