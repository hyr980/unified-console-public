// `/buffer` 与 `/buffer/digested` 的判据测试。
//
// ⚠️ 为什么单独一个文件（没写进 `buffer.rs` 的 `mod tests`）：
//    这两条是这轮「缓冲区与沉降」里**唯一会真的改库**的接口
//    （`/buffer` 只读、`/buffer/digested` 会写条目、改 status、建链、建类目）。
//    而 `buffer.rs` 原来一条单元测试都没有 —— 会改库的那部分没有测试兜着。
//
// ⚠️ 为什么不能在 `mod tests` 里做：`buffer.rs` 里那几个函数要一个**真实的
//    `items` + `heat` + `events` 表结构**才跑得动（要 `realtime_sunk` 的整条 SQL），
//    内联测试得把 `db::SCHEMA` 也拉进来；用集成测试直接 `open_sqlite` 更接近真实。
//
// 判据分正反两面，每条都要求"守住了"和"没守住"能被区分开：
//   ① 缓冲区**只装竞争档**，静态层（event_kind 为空）永远不进；
//   ② 判的是**实时热度**（decayedPct），不是 `heat_pct` 那个静态值；
//   ③ `superseded` / `archived` 不能回到缓冲区（否则消化完的原料立刻"沉回来"）；
//   ④ 总览按 `workspace × kind` 分桶，明细按 `event_at` **正序**；
//   ⑤ `keep=garbage` 只归档不写新条目；`rule`/`event` 写新条目且落对层；
//   ⑥ 默认预览（`dryRun` 不为 false）**一个字节都不改**。

use console_memory::buffer::{apply_digest, buffer_view, digest_preview, validate_digest};
use console_memory::db::open_sqlite;
use console_memory::lifecycle::{active_hour_marks, decayed_pct, effective_hours_between};
use rusqlite::params;
use serde_json::json;
use tempfile::TempDir;

/// 造一个**真实结构**的库（直接用 `db::SCHEMA`），再塞几条受控条目。
fn fresh_db(tmp: &TempDir) -> rusqlite::Connection {
    let conn = open_sqlite(&tmp.path().join("mem.db")).unwrap();
    conn
}

/// 塞一条"已经凉透"的竞争档条目。
///
/// 怎么让它凉：`realtime_sunk` 的判据是
///   `decayedPct(heat_pct, 距 last_review 过了几个有效小时) < sinkPct`
/// 所以只要把 `last_review` 推到很久以前、并造出足够的 `events` 有效小时，
/// 实时值就会掉到 30% 以下。
///
/// ⚠️ 不能只把 `heat_pct` 写成 20 就完事：那测的是"静态列"，恰好是正本
///    修掉的那个 bug 的行为（`COALESCE(h.heat_pct,0) < sinkPct` 恒回 0 条）。
///    这条测试要的正是"静态列很高、实时值很低"的情形。
fn insert_cold_pool_item(
    db: &rusqlite::Connection,
    id: i64,
    ws: &str,
    kind: &str,
    event_at: i64,
    heat_pct_static: f64,
    last_review: i64,
) {
    db.execute(
        "INSERT INTO items (id, rel, title, category, body, status, domain, tier,
                            workspace_key, event_kind, event_at, indexed_at, pinned, importance)
         VALUES (?1, ?2, '', '竞争档', ?3, 'active', 'memory', 'buffer',
                 ?4, ?5, ?6, ?6, 0, 3)",
        params![
            id,
            format!("pool://{ws}/{kind}/{id}"),
            format!("第 {id} 条的正文"),
            ws,
            kind,
            event_at
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO heat (item_id, heat_pct, last_review, review_cnt, hits) VALUES (?1,?2,?3,0,0)",
        params![id, heat_pct_static, last_review],
    )
    .unwrap();
}

/// 造足量"有效小时"，让衰减真的发生。
///
/// ⚠️ 有效小时来自 `events` 表里**有记录的那些小时**（见 `active_hour_marks`）。
///    不造 events 的话，`effective_hours_between` 恒为 0 ⇒ 热度永不衰减 ⇒
///    所有条目都不进缓冲区。这是这套设计里最容易写错的一步。
fn seed_active_hours(db: &rusqlite::Connection, from_ms: i64, n: i64) {
    for i in 0..n {
        db.execute(
            "INSERT INTO events (ts, type, payload) VALUES (?1, 'tick', '{}')",
            params![from_ms + i * 3600 * 1000],
        )
        .unwrap();
    }
}

/// 把某个 id 读成一张小表，便于断言
fn row_of(db: &rusqlite::Connection, id: i64) -> (String, String, String, i64) {
    db.query_row(
        "SELECT status, COALESCE(inject_kind,''), COALESCE(tier,''), COALESCE(pinned,0)
         FROM items WHERE id = ?1",
        params![id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
    )
    .unwrap()
}

/// 现在：造一个"很久以前"的时间锚点
fn long_ago() -> i64 {
    chrono::Utc::now().timestamp_millis() - 400 * 3600 * 1000
}

// ═══════════════════════ /buffer 的判据 ═══════════════════════

#[test]
fn 缓冲区只装竞争档静态层永远不进() {
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let ago = long_ago();
    // 有效小时造够：400 小时墙钟 + 400 条 events ⇒ 半衰期 90 小时下剩 ~4.6%
    seed_active_hours(&db, ago, 400);

    // ① 竞争档（event_kind 有值）且凉了 ⇒ **应当进**
    db.execute(
        "INSERT INTO items (id, rel, title, category, body, status, domain, tier,
                            workspace_key, event_kind, event_at, indexed_at)
         VALUES (1,'r1','','竞争档','竞争档正文','active','memory','buffer','wsA','pitfall',?1,?1)",
        params![ago],
    )
    .unwrap();
    db.execute(
        "INSERT INTO heat (item_id, heat_pct, last_review) VALUES (1, 100, ?1)",
        params![ago],
    )
    .unwrap();

    // ② 静态层（event_kind 为空）同样凉 ⇒ **永远不进**
    db.execute(
        "INSERT INTO items (id, rel, title, category, body, status, domain, tier,
                            workspace_key, event_kind, event_at, indexed_at)
         VALUES (2,'r2','静态层标题','方法论','静态层正文','active','memory','hot','wsA',NULL,?1,?1)",
        params![ago],
    )
    .unwrap();
    db.execute(
        "INSERT INTO heat (item_id, heat_pct, last_review) VALUES (2, 100, ?1)",
        params![ago],
    )
    .unwrap();

    let now = chrono::Utc::now().timestamp_millis();
    let v = buffer_view(&db, "", "", 500, false, now);

    // 正面：竞争档进来了
    assert_eq!(v["total"], 1, "缓冲区该只有 1 条（竞争档那条）：{v}");
    let groups = v["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["kind"], "pitfall");
    // 反面：静态层那条没被算进来
    let all_kinds: Vec<&str> = groups.iter().map(|g| g["kind"].as_str().unwrap()).collect();
    assert!(
        !all_kinds.contains(&"(空)"),
        "静态层（event_kind 为空）混进缓冲区了 —— 这就是「吃下去又吐出来」：{v}"
    );

    // 明细模式也再验一次（两段判据必须一致，不能总览对了明细错了）
    let d = buffer_view(&db, "wsA", "pitfall", 500, false, now);
    let items = d["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "明细该只有竞争档那条：{d}");
    assert_eq!(items[0]["id"], 1);
}

#[test]
fn 缓冲区判的是实时热度不是静态列() {
    // ⚠️⚠️ 这条钉的是正本 2026-11-09 修掉的那个真 bug。
    //    症状：`/buffer` 筛 `COALESCE(h.heat_pct,0) < sinkPct`（**静态列**），
    //    而 `heat_pct` 存的是"上次结算时的热度"、不会自己掉 ⇒ **恒回 0 条**。
    //    实测过：全库 heat_pct 最小 40（一条 <30 都没有），
    //    同一刻实时值 <30 的有 291 条。
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let ago = long_ago();
    seed_active_hours(&db, ago, 400);

    // 静态 heat_pct = 100（**远高于 30**），但过了 400 有效小时 ⇒ 实时值很低
    insert_cold_pool_item(&db, 10, "wsA", "rule", ago, 100.0, ago);

    let now = chrono::Utc::now().timestamp_millis();

    // 先确认前提成立：静态列确实 >= 30，实时值确实 < 30
    // （否则这条测试就变成"在测一个不存在的差异"）
    let marks = active_hour_marks(&db);
    let hours = effective_hours_between(&marks, ago, now);
    let live = decayed_pct(Some(100.0), hours, 90.0);
    assert!(
        live < 30.0,
        "前提不成立：实时值算出来是 {live}（该 < 30），hours={hours}"
    );

    let v = buffer_view(&db, "", "", 500, false, now);
    // 正面：实时值凉了 ⇒ 应当进缓冲区（哪怕静态列是 100）
    assert_eq!(v["total"], 1, "按实时热度该进缓冲区，却回了 0 条 —— 又回到静态列判据了：{v}");
}

#[test]
fn 热的竞争档不进缓冲区() {
    // 反面对照：同样是竞争档，但**没凉** ⇒ 不该进
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let now = chrono::Utc::now().timestamp_millis();
    // 刚结算过（last_review = now）⇒ 0 个有效小时 ⇒ 热度不掉
    insert_cold_pool_item(&db, 20, "wsA", "rule", now, 100.0, now);

    let v = buffer_view(&db, "", "", 500, false, now);
    assert_eq!(v["total"], 0, "刚看过的条目不该算进缓冲区：{v}");
}

#[test]
fn superseded与archived都不回缓冲区() {
    // ⚠️ 正本 2026-11-09 实测踩到：291 条刚消化完标了 superseded，
    //    `realtimeSunk` 又把它们全捞回来 ⇒ 纸条永远撤不掉。
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let ago = long_ago();
    seed_active_hours(&db, ago, 400);

    // 三条都凉了，只有 status 不同
    insert_cold_pool_item(&db, 31, "wsA", "rule", ago, 100.0, ago);
    insert_cold_pool_item(&db, 32, "wsA", "rule", ago, 100.0, ago);
    insert_cold_pool_item(&db, 33, "wsA", "rule", ago, 100.0, ago);
    db.execute("UPDATE items SET status='superseded' WHERE id=32", []).unwrap();
    db.execute("UPDATE items SET status='archived' WHERE id=33", []).unwrap();

    let now = chrono::Utc::now().timestamp_millis();
    let v = buffer_view(&db, "", "", 500, false, now);
    // 正面：只有 active 那条进
    assert_eq!(v["total"], 1, "只有 active 该进缓冲区：{v}");
    let d = buffer_view(&db, "wsA", "rule", 500, false, now);
    let ids: Vec<i64> = d["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, vec![31], "superseded/archived 回到了缓冲区：{ids:?}");
}

#[test]
fn 永久层不进缓冲区() {
    // ⚠️ pinned=1 是永久豁免：人设卡、红线这类永不沉降。
    //    若它进了缓冲区，提炼任务包里会混进红线。
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let ago = long_ago();
    seed_active_hours(&db, ago, 400);

    insert_cold_pool_item(&db, 41, "wsA", "rule", ago, 100.0, ago);
    db.execute("UPDATE items SET pinned=1 WHERE id=41", []).unwrap();

    let now = chrono::Utc::now().timestamp_millis();
    let v = buffer_view(&db, "", "", 500, false, now);
    assert_eq!(v["total"], 0, "pinned 条目进了缓冲区：{v}");
}

#[test]
fn 明细按事件时间正序不是倒序() {
    // ⚠️ 正本注释：消化要看"事情怎么一步步发生的"，所以按 event_at **正序**；
    //    倒序是"最近在干什么"用的，不能照抄 pool 的排法。
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let ago = long_ago();
    seed_active_hours(&db, ago, 400);

    // 故意**倒着插入**（晚的先插），若实现按 id 或插入序排就会露馅
    insert_cold_pool_item(&db, 51, "wsA", "work", ago + 3 * 3600_000, 100.0, ago);
    insert_cold_pool_item(&db, 52, "wsA", "work", ago + 1 * 3600_000, 100.0, ago);
    insert_cold_pool_item(&db, 53, "wsA", "work", ago + 2 * 3600_000, 100.0, ago);

    let now = chrono::Utc::now().timestamp_millis();
    let d = buffer_view(&db, "wsA", "work", 500, false, now);
    let ids: Vec<i64> = d["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["id"].as_i64().unwrap())
        .collect();
    // 正面：按 event_at 升序 ⇒ 52(最早) → 53 → 51
    assert_eq!(ids, vec![52, 53, 51], "明细没按 event_at 正序：{ids:?}");
}

#[test]
fn 总览分组按工作区乘事件类别() {
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let ago = long_ago();
    seed_active_hours(&db, ago, 400);

    insert_cold_pool_item(&db, 61, "wsA", "rule", ago, 100.0, ago);
    insert_cold_pool_item(&db, 62, "wsA", "rule", ago, 100.0, ago);
    insert_cold_pool_item(&db, 63, "wsA", "pitfall", ago, 100.0, ago);
    insert_cold_pool_item(&db, 64, "wsB", "rule", ago, 100.0, ago);

    let now = chrono::Utc::now().timestamp_millis();
    let v = buffer_view(&db, "", "", 500, false, now);
    assert_eq!(v["total"], 4);
    let groups = v["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 3, "该分成 wsA/rule、wsA/pitfall、wsB/rule 三桶：{v}");
    // 正本按 n 降序：最大的那桶在前
    assert_eq!(groups[0]["workspace"], "wsA");
    assert_eq!(groups[0]["kind"], "rule");
    assert_eq!(groups[0]["n"], 2);
    // 满没满：4 条远不到 100
    assert_eq!(v["full"], false);
    assert_eq!(v["need"], 100);
}

#[test]
fn 空工作区与空类别用括号占位() {
    // ⚠️ 正本：`workspace: it.workspace || '(空)'` —— 空串显示成 "(空)"，
    //    但**过滤时**用的是原始空串。这条容易在"显示"和"过滤"之间写岔。
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let ago = long_ago();
    seed_active_hours(&db, ago, 400);

    db.execute(
        "INSERT INTO items (id, rel, title, category, body, status, domain, tier,
                            workspace_key, event_kind, event_at, indexed_at)
         VALUES (71,'r71','','竞争档','正文','active','memory','buffer','','rule',?1,?1)",
        params![ago],
    )
    .unwrap();
    db.execute(
        "INSERT INTO heat (item_id, heat_pct, last_review) VALUES (71, 100, ?1)",
        params![ago],
    )
    .unwrap();

    let now = chrono::Utc::now().timestamp_millis();
    let v = buffer_view(&db, "", "", 500, false, now);
    assert_eq!(v["groups"][0]["workspace"], "(空)", "空工作区没显示成 (空)：{v}");
}

// ═══════════════════ /buffer/digested 的判据 ═══════════════════

/// 造库 + 两条凉的竞争档，供 digested 用
fn digested_fixture() -> (TempDir, rusqlite::Connection) {
    let tmp = TempDir::new().unwrap();
    let db = fresh_db(&tmp);
    let ago = long_ago();
    seed_active_hours(&db, ago, 400);
    insert_cold_pool_item(&db, 101, "wsA", "rule", ago, 100.0, ago);
    insert_cold_pool_item(&db, 102, "wsA", "rule", ago + 1000, 100.0, ago);
    db.execute(
        "INSERT INTO categories (seq, name, description, created_at) VALUES (1,'方法论','x',0)",
        [],
    )
    .unwrap();
    (tmp, db)
}

#[test]
fn 没有ids直接拒() {
    let (_t, db) = digested_fixture();
    let err = validate_digest(&db, &[], "event", &json!({}), false).unwrap_err();
    assert_eq!(err.0, 400);
    assert!(err.1["error"].as_str().unwrap().contains("ids 不能为空"));
}

#[test]
fn keep只许三个值() {
    let (_t, db) = digested_fixture();
    let err = validate_digest(&db, &[101, 102], "merge", &json!({}), false).unwrap_err();
    assert_eq!(err.0, 400);
    assert!(err.1["error"].as_str().unwrap().contains("keep 只能是"));
}

#[test]
fn 条数对不上要拒() {
    let (_t, db) = digested_fixture();
    // 给了 3 个，只有 2 个存在
    let err = validate_digest(&db, &[101, 102, 99999], "garbage", &json!({}), false).unwrap_err();
    assert_eq!(err.0, 400);
    assert!(
        err.1["error"].as_str().unwrap().contains("只找到 2 条"),
        "{}",
        err.1
    );
}

#[test]
fn 预览时不查类目真做才查() {
    // ⚠️⚠️ 正本的门禁分两段：`ids`/`keep`/条数**预览时也查**，
    //    而**类目门禁只在真做时查**（预览的 wouldWrite.category 里明写着
    //    "(缺，真做会 400)"）。这条钉住别把类目校验也塞进预览，
    //    否则 keep=rule 不给 category 时 Rust 回 400、Node 回 200。
    let (_t, db) = digested_fixture();
    // 预览：不给 category 也该过
    assert!(
        validate_digest(&db, &[101, 102], "rule", &json!({}), true).is_ok(),
        "预览阶段不该查类目"
    );
    // 真做：不给 category ⇒ 必须拒
    let err = validate_digest(&db, &[101, 102], "rule", &json!({}), false).unwrap_err();
    assert_eq!(err.0, 400);
    assert!(
        err.1["error"].as_str().unwrap().contains("缺 category"),
        "{}",
        err.1
    );
}

#[test]
fn 类目不存在要显式createCategory() {
    let (_t, db) = digested_fixture();
    // 未登记的新类目、没点头 ⇒ 拒
    let err = validate_digest(
        &db,
        &[101, 102],
        "event",
        &json!({ "category": "全新类目" }),
        false,
    )
    .unwrap_err();
    assert_eq!(err.0, 400);
    assert!(err.1["error"].as_str().unwrap().contains("不存在"));

    // 反：点头之后能过
    assert!(validate_digest(
        &db,
        &[101, 102],
        "event",
        &json!({ "category": "全新类目", "createCategory": true }),
        false
    )
    .is_ok());
}

#[test]
fn 预览不写库不改状态() {
    let (_t, db) = digested_fixture();
    let before: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    let p = digest_preview(&[101, 102], "rule", &json!({ "title": "T", "body": "一二三" }));
    assert_eq!(p["dryRun"], true);
    assert_eq!(p["wouldMark"]["source"], "superseded");
    // bodyChars 按**字符**算（正本 `[...body].length`），不是字节
    assert_eq!(p["wouldWrite"]["bodyChars"], 3, "{p}");
    // 没给类目时，预览里就明写会 400 —— 这是正本原话
    assert_eq!(p["wouldWrite"]["category"], "(缺，真做会 400)");

    let after: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(after, before, "预览却写了库");
    assert_eq!(row_of(&db, 101).0, "active", "预览却改了状态");
}

#[test]
fn garbage只归档不写新条目() {
    let (_t, db) = digested_fixture();
    let before: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    let (new_id, done) = apply_digest(&db, &[101, 102], "garbage", &json!({}), 5000).unwrap();
    // 正面：没有新条目
    assert_eq!(new_id, None, "garbage 不该写新条目");
    // 反面：源条目被归档（不是 superseded）
    assert_eq!(done, vec![101, 102]);
    assert_eq!(row_of(&db, 101).0, "archived");
    assert_eq!(row_of(&db, 102).0, "archived");
    let after: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(after, before, "garbage 却多写了条目");
}

#[test]
fn rule落永久层event落静态层() {
    let (_t, db) = digested_fixture();
    // rule ⇒ inject_kind='always'、tier='dynamic'
    let (nid, done) =
        apply_digest(&db, &[101], "rule", &json!({ "category": "方法论", "title": "规律", "body": "一句规律" }), 6000)
            .unwrap();
    let nid = nid.unwrap();
    let (st, ik, tier, _) = row_of(&db, nid);
    assert_eq!(st, "active");
    assert_eq!(ik, "always", "rule 该进永久层（inject_kind=always）");
    assert_eq!(tier, "dynamic");
    assert_eq!(done, vec![101]);

    // event ⇒ inject_kind='none'、tier='hot'
    let (nid2, _) = apply_digest(
        &db,
        &[102],
        "event",
        &json!({ "category": "方法论", "title": "事件", "body": "一段叙述" }),
        6001,
    )
    .unwrap();
    let nid2 = nid2.unwrap();
    let (_, ik2, tier2, _) = row_of(&db, nid2);
    assert_eq!(ik2, "none", "event 不该进永久层");
    assert_eq!(tier2, "hot", "event 该进静态层 hot");

    // 源条目都置 superseded（**没删**）
    assert_eq!(row_of(&db, 101).0, "superseded");
    assert_eq!(row_of(&db, 102).0, "superseded");
}

#[test]
fn 消化后源条目离开缓冲区() {
    // ⚠️ 这条是端到端的关键：消化完的原料**必须**从缓冲区消失，
    //    否则纸条永远撤不掉（正本 2026-11-09 实测踩过）。
    let (_t, db) = digested_fixture();
    let now = chrono::Utc::now().timestamp_millis();
    let before = buffer_view(&db, "", "", 500, false, now);
    assert_eq!(before["total"], 2, "前提：两条都在缓冲区：{before}");

    apply_digest(&db, &[101, 102], "garbage", &json!({}), 7000).unwrap();

    let after = buffer_view(&db, "", "", 500, false, now);
    assert_eq!(after["total"], 0, "消化完的原料还在缓冲区里：{after}");
}

#[test]
fn rule会在新条目与源之间建链() {
    let (_t, db) = digested_fixture();
    let (nid, _) =
        apply_digest(&db, &[101, 102], "rule", &json!({ "category": "方法论", "title": "规律", "body": "x" }), 8000)
            .unwrap();
    let nid = nid.unwrap();
    // rule ⇒ abstract_of（抽象条目 → 它覆盖的具象）
    let kinds: Vec<String> = db
        .prepare("SELECT kind FROM links WHERE src = ?1 ORDER BY dst")
        .unwrap()
        .query_map(params![nid], |r| r.get::<_, String>(0))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(kinds, vec!["abstract_of", "abstract_of"], "rule 该建 abstract_of 链：{kinds:?}");

    // 反：event 走 same_incident
    let (nid2, _) =
        apply_digest(&db, &[101], "event", &json!({ "category": "方法论", "title": "事件", "body": "y" }), 8001)
            .unwrap();
    let nid2 = nid2.unwrap();
    let k2: Vec<String> = db
        .prepare("SELECT kind FROM links WHERE src = ?1")
        .unwrap()
        .query_map(params![nid2], |r| r.get::<_, String>(0))
        .unwrap()
        .flatten()
        .collect();
    assert_eq!(k2, vec!["same_incident"], "event 该建 same_incident 链：{k2:?}");
}

#[test]
fn 显式createCategory会补登记且seq接着排() {
    let (_t, db) = digested_fixture();
    // 现有 seq=1；新建的该拿 2
    apply_digest(
        &db,
        &[101],
        "event",
        &json!({ "category": "新类目", "title": "t", "body": "b", "createCategory": true }),
        9000,
    )
    .unwrap();
    let seq: i64 = db
        .query_row("SELECT seq FROM categories WHERE name='新类目'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(seq, 2, "新类目编号该接着 MAX+1");
}
