// 10 条只读路由的验收（走真实 HTTP，不 mock 路由器）。
//
// ⚠️ 为什么走真实 HTTP：这些接口的坑全在**穷举不到的细节**里 ——
//    字段名、状态码、"空结果是 200 还是 404"、时间格式是不是 UTC、NaN 参数是不是 500。
//    mock 掉路由器就一条都测不到了。
//
// 每条都**正反两面都验**（判据要能区分正反）：
//   成功的那一面：拿到期望的值 / 字段名 / 200
//   失败的那一面：该 404 的 404、该 400 的 400、该 500 的 500，而且**不能是"碰巧也返回了"**
//
// 期望值全部来自旧 Node 正本（`backend/memory/service/`），不是"我觉得应该是这样"。

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::PathBuf;
use tempfile::TempDir;

async fn spawn_memory() -> (TempDir, String, PathBuf) {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let paths = MemoryPaths::new(root.join("memory"), root.clone());
    let st = MemoryState::open(paths).expect("建 MemoryState 失败");
    let app = build_router(st);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    for _ in 0..80 {
        if reqwest::get(format!("http://127.0.0.1:{port}/health")).await.is_ok() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let mem_dir = root.join("memory");
    (tmp, format!("http://127.0.0.1:{port}"), mem_dir)
}

async fn get(base: &str, path: &str) -> (u16, Value) {
    let r = reqwest::Client::new()
        .get(format!("{base}{path}"))
        .send()
        .await
        .expect("请求失败");
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(json!({})))
}

/// 直接往库里塞一条 items（不走 /remember，避免被测接口跟写入路径互相影响）
fn seed_item(
    db: &Connection,
    rel: &str,
    title: &str,
    category: &str,
    body: &str,
    summary: &str,
    indexed_at: i64,
    domain: &str,
) -> i64 {
    db.execute(
        "INSERT INTO items (rel, title, category, body, summary, summary_head, status, version, domain, indexed_at, mtime, read_count)
         VALUES (?,?,?,?,?,?, 'active', 1, ?, ?, '2026-11-01', 0)",
        rusqlite::params![rel, title, category, body, summary, "", domain, indexed_at],
    )
    .unwrap();
    db.last_insert_rowid()
}

// ───────────────────────── /card ─────────────────────────

#[tokio::test]
async fn card_正反两面() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    main.execute(
        "INSERT INTO categories (seq, name, created_at) VALUES (7, '方法论', 1)",
        [],
    )
    .unwrap();
    let id = seed_item(
        &main,
        "mem://方法论/card-正面",
        "card-正面",
        "方法论",
        "正文不该出现在卡片里",
        "这是卡片要给的完整摘要",
        1_790_000_000_000,
        "memory",
    );

    // 正面：200 + 关键字段齐全，且**不给正文**
    let (code, card) = get(&base, &format!("/card?id={id}")).await;
    assert_eq!(code, 200, "有这条就该 200：{card}");
    assert_eq!(card["id"], json!(id));
    assert_eq!(card["title"], json!("card-正面"));
    assert_eq!(card["category"], json!("方法论"));
    // ⚠️ 字段名是驼峰：写成 category_seq 前端就取不到
    assert_eq!(card["categorySeq"], json!(7), "categorySeq 必须是类目编号：{card}");
    assert_eq!(card["summary"], json!("这是卡片要给的完整摘要"));
    assert_eq!(card["summaryHead"], json!("这是卡片要给的完整摘要"));
    assert_eq!(card["attachmentCount"], json!(0));
    assert!(card["attachments"].as_array().unwrap().is_empty());
    assert_eq!(card["hasBody"], json!(true));
    assert_eq!(card["hint"], json!(format!("要看正文调 /get?id={id}")));
    assert_eq!(card["db"], json!("mem.db"));
    // 分层设计：卡片**不给正文**，只给长度
    assert!(card.get("body").is_none(), "卡片不该给正文：{card}");
    assert!(card["bodyLength"].as_i64().unwrap() > 0);
    // 子结构字段名
    for k in ["timeline", "paths", "stale"] {
        assert!(card.get(k).is_some(), "卡片缺 {k}：{card}");
    }
    assert_eq!(card["stale"]["stale"], json!(true), "没核过的就该标 stale");

    // 反面①：不存在的 id 必须 404 + 「没有这条」
    let (code404, body404) = get(&base, "/card?id=999999").await;
    assert_eq!(code404, 404, "不存在的 id 必须 404：{body404}");
    assert_eq!(body404["error"], json!("没有这条"));

    // 反面②：一个定位条件都不给 → 找不到 → 404（不能 200 空对象）
    let (code_none, _) = get(&base, "/card").await;
    assert_eq!(code_none, 404, "什么条件都不给应该 404");
}

#[tokio::test]
async fn card_交接库也能查到() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let ho = Connection::open(mem_dir.join("handover.db")).unwrap();
    ho.execute(
        "INSERT INTO categories (seq, name, created_at) VALUES (3, '交接\\ws', 1)",
        [],
    )
    .unwrap();
    let id = seed_item(
        &ho,
        "mem://交接/ho-card",
        "ho-card",
        "交接\\ws",
        "交接正文",
        "交接摘要",
        1_790_000_000_500,
        "handover",
    );
    assert!(id >= 1_000_000, "交接 id 应当从 100 万起，实际 {id}");

    // 正面：按 id 查交接条目要能找到，并自报 handover.db
    let (code, card) = get(&base, &format!("/card?id={id}")).await;
    assert_eq!(code, 200, "交接条目也该查得到（先主后交接）：{card}");
    assert_eq!(card["db"], json!("handover.db"), "必须自报是哪个库：{card}");
    assert_eq!(card["title"], json!("ho-card"));
}

#[tokio::test]
async fn card_还能按_rel_和标题定位() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    let _ = seed_item(
        &main,
        "mem://方法论/by-rel",
        "by-rel标题",
        "方法论",
        "x",
        "摘要",
        1_790_000_000_100,
        "memory",
    );

    let (c1, v1) = get(&base, "/card?rel=mem://方法论/by-rel").await;
    assert_eq!(c1, 200, "按 rel 应当找得到：{v1}");
    assert_eq!(v1["title"], json!("by-rel标题"));

    let (c2, v2) = get(&base, "/card?title=by-rel标题").await;
    assert_eq!(c2, 200, "按 title 应当找得到：{v2}");
    assert_eq!(v2["title"], json!("by-rel标题"));

    // 反面：标题对但类目不对 ⇒ 定位不上
    let (c3, _) = get(&base, "/card?title=by-rel标题&category=不存在的类目").await;
    assert_eq!(c3, 404, "title+category 不该宽松匹配");
}

#[tokio::test]
async fn card_事件坏_json_必须_500_而不是静默少一段() {
    // ⚠️ 这条是 2026-12-06 与 Node 对拍时抓到的真不等价：
    //    正本 `lib/items.mjs:348` 那条 SQL 用 `json_extract(payload,'$.id')`，
    //    `events.payload` 是 TEXT、没人保证合法；坏一行就抛 `malformed JSON`，
    //    冒到 `index.mjs:2802` 的外层 catch ⇒ 500。
    //    我第一版用 `if let Ok(...)` 吞掉了，于是同一份库 Node 500 / Rust 200，
    //    而且 Rust 那份 history 还少了 —— 不报错、只是"看起来没有变更史"。
    //
    // 判据：必须 500，且错误文本带 malformed JSON（不是 200、不是 404）。
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    let id = seed_item(&main, "m://bad", "有坏事件", "方法论", "x", "s", 1_790_000_000_000, "memory");
    // 一条合法 + 一条坏的；坏的那条足以让整条查询挂掉
    main.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'save', ?)",
        rusqlite::params![1_790_000_000_100i64, r#"{"id":1}"#],
    )
    .unwrap();
    main.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'save', '{bad')",
        rusqlite::params![1_790_000_000_200i64],
    )
    .unwrap();

    let (code, body) = get(&base, &format!("/card?id={id}")).await;
    assert_eq!(code, 500, "坏 payload 必须 500，不能静默返回 200：{body}");
    let err = body["error"].as_str().unwrap_or("");
    assert!(
        err.contains("malformed JSON"),
        "错误文本要与 SQLite/Node 一致（malformed JSON）：{body}"
    );

    // 反面：把坏行删掉之后必须恢复正常 —— 证明上面的 500 是那条坏数据造成的，
    //      不是这个查询本身永远坏。
    main.execute("DELETE FROM events WHERE payload = '{bad'", []).unwrap();
    let (code2, ok) = get(&base, &format!("/card?id={id}")).await;
    assert_eq!(code2, 200, "坏行清掉后应当恢复 200：{ok}");
    assert_eq!(ok["id"], json!(id));
    assert_eq!(ok["timeline"]["history"].as_array().unwrap().len(), 1);
}

// ───────────────────────── /where ─────────────────────────

#[tokio::test]
async fn where_正反两面() {
    let (_tmp, base, _mem) = spawn_memory().await;

    // 正面：根目录
    let (code, root) = get(&base, "/where?path=").await;
    assert_eq!(code, 200, "{root}");
    assert_eq!(root["ok"], json!(true));
    assert_eq!(root["path"], json!(""));
    assert_eq!(root["kind"], json!("dir"));
    assert_eq!(root["parent"], Value::Null, "根没有上级");
    let kids = root["children"].as_array().unwrap();
    assert_eq!(kids.len(), 2);
    assert_eq!(kids[0]["path"], json!("dynamic"));
    assert_eq!(kids[0]["kind"], json!("dir"));
    assert_eq!(root["actions"], json!(["ls", "cd"]));

    // 正面：一个可写表 —— actions 要能区分它跟目录
    let (code2, item_node) = get(&base, "/where?path=static/memory").await;
    assert_eq!(code2, 200);
    assert_eq!(item_node["kind"], json!("items"));
    assert_eq!(
        item_node["actions"],
        json!(["ls", "read", "search", "write", "edit", "remove"]),
        "items 节点的动作清单错了"
    );
    assert_eq!(item_node["parent"], json!("static"));
    assert_eq!(item_node["parentLabel"], json!("静态层"));

    // 正常化：前导斜杠 / 尾随斜杠 / `.` 都该归一到同一节点
    for p in ["/static/memory", "static/memory/", "static/memory"] {
        let (c, v) = get(&base, &format!("/where?path={p}")).await;
        assert_eq!(c, 200, "路径 {p} 应当归一化后命中：{v}");
        assert_eq!(v["path"], json!("static/memory"));
    }

    // 反面：不存在的路径必须 404（不是 200 带个空节点）
    let (code404, miss) = get(&base, "/where?path=static/nope").await;
    assert_eq!(code404, 404, "不存在的目录必须 404：{miss}");
    assert_eq!(miss["ok"], json!(false));
    assert_eq!(miss["path"], json!("static/nope"));
    assert!(miss["error"].as_str().unwrap().contains("没有这个目录"));
    // 带了最近合法上级 ⇒ suggestions 给的是**那一级的子节点**
    assert_eq!(miss["parent"], json!("static"));
    assert_eq!(miss["suggestions"], json!(["static/memory", "static/handover"]));

    // 反面：连上级都不认识 → suggestions 退回全量顶层目录
    let (code_deep, deep) = get(&base, "/where?path=bogus/deep").await;
    assert_eq!(code_deep, 404);
    assert_eq!(deep["parent"], json!("bogus"));
    let sugg = deep["suggestions"].as_array().unwrap();
    assert!(sugg.contains(&json!("dynamic")), "应当退回全量顶层建议：{deep}");
    assert!(sugg.contains(&json!("static")));
}

// ───────────────────────── /write-spec ─────────────────────────

#[tokio::test]
async fn write_spec_正反两面() {
    let (_tmp, base, _mem) = spawn_memory().await;

    // 正面①：普通 items 表 —— 域固定 memory
    let (c1, v1) = get(&base, "/write-spec?path=static/memory").await;
    assert_eq!(c1, 200, "{v1}");
    assert_eq!(v1["ok"], json!(true));
    assert_eq!(v1["table"], json!("items@mem.db"));
    assert_eq!(v1["params"], json!(["text", "title", "category", "force"]));
    assert_eq!(v1["note"], json!("域固定为 memory"));

    // 正面②：交接落**独立库**，这点最容易写错（写成 mem.db 分库就白分了）
    let (c2, v2) = get(&base, "/write-spec?path=static/handover").await;
    assert_eq!(c2, 200);
    assert_eq!(v2["table"], json!("items@handover.db"), "交接必须报另一个库：{v2}");
    assert_eq!(v2["note"], json!("域固定为 handover（落独立库 handover.db）"));

    // 正面③：preset 两种
    let (_, v3) = get(&base, "/write-spec?path=dynamic/persona").await;
    assert_eq!(v3["note"], json!("写入后会自动标成 persona"));
    let (_, v4) = get(&base, "/write-spec?path=dynamic/compete").await;
    assert_eq!(v4["note"], json!("写入后会自动标成 compete"));

    // 正面④：memos 两个桶 —— params 换成 topic 那套，并给出 topic 白名单
    let (c5, v5) = get(&base, "/write-spec?path=dynamic/builtin/agent").await;
    assert_eq!(c5, 200);
    assert_eq!(v5["table"], json!("memos@agent.db"));
    assert_eq!(v5["params"], json!(["text", "topic", "title"]));
    assert_eq!(
        v5["topics"],
        json!(["红线", "做事", "思考", "毛病", "交接", "能力", "输出", "演化"]),
        "agent 桶必须是 8 个 topic（少一个就写不进去）：{v5}"
    );
    let (_, v6) = get(&base, "/write-spec?path=dynamic/builtin/user").await;
    assert_eq!(v6["table"], json!("memos@user.db"));
    assert_eq!(
        v6["topics"],
        json!(["身份", "专业", "能力", "标准", "方式", "偏好", "关系", "设备", "兴趣"])
    );

    // 反面①：目录节点不可写 ⇒ 400，且错误里带 kind
    let (c7, v7) = get(&base, "/write-spec?path=dynamic").await;
    assert_eq!(c7, 400, "目录不能写必须 400：{v7}");
    assert_eq!(v7["ok"], json!(false));
    assert!(v7["error"].as_str().unwrap().contains("不是可以写入的表"), "{v7}");

    // 反面②：tools 节点也不可写（kind 不同的另一条）
    let (c8, v8) = get(&base, "/write-spec?path=dynamic/tools").await;
    assert_eq!(c8, 400);
    assert!(v8["error"].as_str().unwrap().contains("kind=tools"), "{v8}");

    // 反面③：路径压根不存在 ⇒ 400 且错误说的是"没有这个目录"
    let (c9, v9) = get(&base, "/write-spec?path=no/such").await;
    assert_eq!(c9, 400, "{v9}");
    assert!(v9["error"].as_str().unwrap().contains("没有这个目录"), "{v9}");
}

// ───────────────────────── /timeline ─────────────────────────

#[tokio::test]
async fn timeline_正反两面() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    main.execute(
        "INSERT INTO categories (seq, name, created_at) VALUES (5, '方法论', 1)",
        [],
    )
    .unwrap();
    // 落在 [2026-11-01, 2026-11-30] 窗口内的两条 + 窗口外一条
    let in1 = seed_item(&main, "m://a", "命中A", "方法论", "x", "h", 1_793_500_000_000, "memory");
    let in2 = seed_item(&main, "m://b", "命中B", "方法论", "x", "h", 1_793_600_000_000, "memory");
    let out = seed_item(&main, "m://c", "窗口外", "方法论", "x", "h", 1_700_000_000_000, "memory");
    // seed_item 把 summary_head 写成空串；这里补一个真值，好验 `COALESCE(i.summary_head,'')` 真的取到了列
    main.execute(
        "UPDATE items SET summary_head = '摘要头B' WHERE id = ?",
        rusqlite::params![in2],
    )
    .unwrap();
    let _ = (in1, in2, out);

    // 正面：按区间取，count 与 byDay 都对得上
    let (code, tl) = get(&base, "/timeline?from=2026-11-01&to=2026-11-30").await;
    assert_eq!(code, 200, "{tl}");
    assert_eq!(tl["ok"], json!(true));
    assert_eq!(tl["domain"], json!("memory"));
    assert_eq!(tl["category"], json!("(全部)"));
    assert_eq!(tl["count"], json!(2), "窗口内应当正好 2 条：{tl}");
    let items = tl["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    // 倒序（新的在前）
    assert_eq!(items[0]["title"], json!("命中B"));
    assert_eq!(items[1]["title"], json!("命中A"));
    // 字段名：head / ts / categorySeq 都是契约
    assert_eq!(items[0]["head"], json!("摘要头B"), "head 应当取 summary_head：{items:?}");
    // 没设 summary_head 的那条退化成空串（正本 `COALESCE(i.summary_head,'')`）
    assert_eq!(items[1]["head"], json!(""));
    assert_eq!(items[0]["categorySeq"], json!(5));
    assert!(items[0]["ts"].as_i64().unwrap() > 0);
    // time 是 `y-m-d hh:mm`（横杠、全补零、无秒）—— 跟 /card 的斜杠格式不一样
    let time = items[0]["time"].as_str().unwrap();
    assert_eq!(time.len(), 16, "time 应当是 16 字符 `y-m-d hh:mm`：{time}");
    assert!(time.contains('-') && time.contains(':'), "{time}");
    assert!(!time.contains('/'), "这里不该是斜杠格式：{time}");
    // byDay 按天聚合
    let by_day = tl["byDay"].as_object().unwrap();
    assert_eq!(by_day.values().map(|v| v.as_i64().unwrap()).sum::<i64>(), 2);
    // range 同时给文本和毫秒
    assert!(tl["range"]["fromMs"].as_i64().unwrap() < tl["range"]["toMs"].as_i64().unwrap());

    // 反面①：区间外的条目不能被带出来
    let (_, empty) = get(&base, "/timeline?from=2020-01-01&to=2020-01-02").await;
    assert_eq!(empty["count"], json!(0), "空区间就是 0 条：{empty}");
    assert!(empty["items"].as_array().unwrap().is_empty());

    // 反面②：category 过滤要真的生效
    let (_, by_cat) = get(&base, "/timeline?from=2026-11-01&to=2026-11-30&category=不存在的类目").await;
    assert_eq!(by_cat["count"], json!(0), "类目对不上就该 0 条：{by_cat}");
    assert_eq!(by_cat["category"], json!("不存在的类目"));

    // 反面③：limit 非法 ⇒ 500 datatype mismatch（正本不兜底）
    let (c3, v3) = get(&base, "/timeline?limit=abc").await;
    assert_eq!(c3, 500, "limit 非法必须 500 而不是静默用默认值：{v3}");
    assert_eq!(v3["error"], json!("datatype mismatch"));

    // 反面④：from 写错（少补 0 的日期）⇒ 退回默认区间，不报错也不崩
    let (c4, v4) = get(&base, "/timeline?from=2026-1-1").await;
    assert_eq!(c4, 200, "非法日期在正本里是退回 fallback：{v4}");
    assert!(v4["range"]["fromMs"].as_i64().unwrap() > 0);
}

#[tokio::test]
async fn timeline_按域选库与数字时间戳() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    let ho = Connection::open(mem_dir.join("handover.db")).unwrap();
    seed_item(&main, "m://m1", "主库条目", "方法论", "x", "h", 1_793_500_000_000, "memory");
    let hid = seed_item(&ho, "m://h1", "交接条目", "交接\\ws", "x", "h", 1_793_550_000_000, "handover");

    // 正面：domain=handover 必须查交接库（不按域选库的话这里永远空）
    let (code, ho_tl) = get(&base, "/timeline?domain=handover&from=2026-11-01&to=2026-11-30").await;
    assert_eq!(code, 200, "{ho_tl}");
    assert_eq!(ho_tl["domain"], json!("handover"));
    assert_eq!(ho_tl["count"], json!(1), "交接域应当只有那一条：{ho_tl}");
    assert_eq!(ho_tl["items"][0]["id"], json!(hid));

    // 反面：同一区间查 memory 域**不该**把交接条目带出来
    let (_, mem_tl) = get(&base, "/timeline?from=2026-11-01&to=2026-11-30").await;
    assert_eq!(mem_tl["count"], json!(1));
    assert_eq!(mem_tl["items"][0]["title"], json!("主库条目"), "域没隔开：{mem_tl}");

    // 纯数字 = 毫秒时间戳
    let (_, ts_tl) = get(&base, "/timeline?from=1793500000000&to=1793600000000").await;
    assert_eq!(ts_tl["count"], json!(1), "纯数字应当当毫秒用：{ts_tl}");
    assert_eq!(ts_tl["range"]["fromMs"], json!(1_793_500_000_000i64));
}

// ───────────────────────── /logs ─────────────────────────

#[tokio::test]
async fn logs_正反两面() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    let now = chrono::Utc::now().timestamp_millis();
    // 三条：一条完整 payload、一条坏 JSON、一条没有 who
    main.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'save', ?)",
        rusqlite::params![now - 1000, r#"{"who":"agent","id":7}"#],
    )
    .unwrap();
    main.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'read', ?)",
        rusqlite::params![now - 500, "{not json"],
    )
    .unwrap();
    main.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'find', ?)",
        rusqlite::params![now, r#"{"ids":[1,2]}"#],
    )
    .unwrap();

    // 正面：默认 30 条、倒序、字段名齐全
    let (code, logs) = get(&base, "/logs").await;
    assert_eq!(code, 200, "{logs}");
    assert_eq!(logs["ok"], json!(true));
    assert_eq!(logs["count"], json!(3));
    let arr = logs["logs"].as_array().unwrap();
    assert_eq!(arr.len(), 3);
    // ORDER BY id DESC ⇒ 最后插的在最前
    assert_eq!(arr[0]["type"], json!("find"));
    // 字段名：id / ts / time / type / who / payload
    assert!(arr[0]["ts"].as_i64().unwrap() > 0);
    let time = arr[0]["time"].as_str().unwrap();
    assert_eq!(time.len(), 19, "time 是 `toISOString` 截到秒：{time}");
    assert!(time.contains(' '), "T 要被换成空格：{time}");
    // ⚠️ 这里是 **UTC**，正本如此（index.mjs:978），别按本地时间去断言
    let utc_now = chrono::Utc::now().format("%Y-%m-%d").to_string();
    assert!(time.starts_with(&utc_now), "time 应当是 UTC 日期 {utc_now}：{time}");

    // who 提取：有就取值，没有就 '-'
    assert_eq!(arr[2]["who"], json!("agent"), "有 who 时要取出来：{logs}");
    assert_eq!(arr[0]["who"], json!("-"), "没有 who 时是 '-'：{logs}");
    assert_eq!(arr[0]["payload"]["ids"], json!([1, 2]));

    // 正面：坏 JSON 不炸，变成 {raw: 原文}
    let bad = arr.iter().find(|x| x["type"] == json!("read")).unwrap();
    assert_eq!(bad["payload"]["raw"], json!("{not json"), "坏 JSON 要降级成 raw：{bad}");

    // 正面：按 type 过滤
    let (_, by_type) = get(&base, "/logs?type=save").await;
    assert_eq!(by_type["count"], json!(1));
    assert_eq!(by_type["logs"][0]["type"], json!("save"));

    // 正面：按 who 过滤（payload LIKE 粗筛）
    let (_, by_who) = get(&base, "/logs?who=agent").await;
    assert_eq!(by_who["count"], json!(1), "who=agent 只该命中那条：{by_who}");
    let (_, by_user) = get(&base, "/logs?who=user").await;
    assert_eq!(by_user["count"], json!(0), "who=user 不该命中 agent 的：{by_user}");

    // 正面：limit 上限 500、且真的限量
    let (_, lim) = get(&base, "/logs?limit=2").await;
    assert_eq!(lim["count"], json!(2));
    let (_, lim0) = get(&base, "/logs?limit=0").await;
    assert_eq!(lim0["count"], json!(0), "limit=0 就是 0 条（不是全给）");

    // 反面：limit 非法 ⇒ 500 datatype mismatch
    let (c_bad, v_bad) = get(&base, "/logs?limit=abc").await;
    assert_eq!(c_bad, 500, "limit 非法必须 500：{v_bad}");
    assert_eq!(v_bad["error"], json!("datatype mismatch"));

    // 反面/边界：since 非数字在正本里**等于没传**（NaN 是假值），不能报错
    let (c_since, v_since) = get(&base, "/logs?since=abc").await;
    assert_eq!(c_since, 200, "since 非数字应当等于没传：{v_since}");
    assert_eq!(v_since["count"], json!(3));
    // since=1 小时 ⇒ 这三条都在窗内
    let (_, since_ok) = get(&base, "/logs?since=1").await;
    assert_eq!(since_ok["count"], json!(3));
}

// ───────────────────────── /audit ─────────────────────────

#[tokio::test]
async fn audit_正反两面() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    let id = seed_item(&main, "m://a1", "被审计的条目", "方法论", "正文", "摘要", 1_790_000_000_000, "memory");

    // 正面①：**全新库（从来没有 audit 表）也必须 200**。
    //        正本 Node 在启动时建过表，Rust 没那一步 —— 不补建就会 500，
    //        而同样场景 Node 是 200 + 空列表，那就是行为不等价。
    let (c0, empty) = get(&base, "/audit").await;
    assert_eq!(c0, 200, "空库也该 200：{empty}");
    assert_eq!(empty["ok"], json!(true));
    assert!(empty["recent"].as_array().unwrap().is_empty());
    assert_eq!(empty["stats"]["total"], json!(0));
    assert_eq!(empty["stats"]["byActor"], json!([]));
    assert_eq!(empty["stats"]["hashUnchanged"], json!(0));

    // 塞两条审计（一条有变化、一条没变化）
    main.execute(
        "INSERT INTO audit (ts, actor, item_id, action, fields, before_hash, after_hash, before_len, after_len, summary_before, summary_after, version, note)
         VALUES (?, 'api', ?, 'update', '[\"body\",\"summary\"]', 'aaa', 'bbb', 10, 12, '旧摘要', '新摘要', 2, '改了正文')",
        rusqlite::params![1_790_000_000_100i64, id],
    )
    .unwrap();
    main.execute(
        "INSERT INTO audit (ts, actor, item_id, action, fields, before_hash, after_hash, version)
         VALUES (?, 'merge', ?, 'append', '[]', 'same', 'same', 3)",
        rusqlite::params![1_790_000_000_200i64, id],
    )
    .unwrap();

    // 正面②：不给 id ⇒ recent + stats
    let (c1, all) = get(&base, "/audit").await;
    assert_eq!(c1, 200, "{all}");
    let recent = all["recent"].as_array().unwrap();
    assert_eq!(recent.len(), 2, "两条都该在：{all}");
    // ORDER BY ts DESC ⇒ 新的在前
    assert_eq!(recent[0]["action"], json!("append"));
    // fields 是 JSON 字符串，必须**解析成数组**再给
    assert_eq!(recent[1]["fields"], json!(["body", "summary"]), "fields 要解析成数组：{all}");
    assert_eq!(recent[1]["summary_before"], json!("旧摘要"));
    assert_eq!(recent[1]["summary_after"], json!("新摘要"));
    assert_eq!(recent[1]["version"], json!(2));
    assert_eq!(recent[1]["note"], json!("改了正文"));
    // at 是 locale 格式（斜杠）
    let at = recent[1]["at"].as_str().unwrap();
    assert!(at.contains('/'), "at 应当是 zh-CN locale 格式：{at}");
    // stats
    assert_eq!(all["stats"]["total"], json!(2));
    assert_eq!(all["stats"]["hashUnchanged"], json!(1), "hash 没变的要单独计数");
    let by_actor = all["stats"]["byActor"].as_array().unwrap();
    assert_eq!(by_actor.len(), 2);

    // 正面③：按 actor / action 过滤
    let (_, by_actor_q) = get(&base, "/audit?actor=merge").await;
    assert_eq!(by_actor_q["recent"].as_array().unwrap().len(), 1);
    assert_eq!(by_actor_q["recent"][0]["actor"], json!("merge"));
    let (_, by_action) = get(&base, "/audit?action=update").await;
    assert_eq!(by_action["recent"].as_array().unwrap().len(), 1);
    // 反面：过滤到不存在的 actor ⇒ 空，而且**不能**把别的带出来
    let (_, none_actor) = get(&base, "/audit?actor=nobody").await;
    assert!(none_actor["recent"].as_array().unwrap().is_empty(), "{none_actor}");

    // 正面④：给 id ⇒ 只回这一条的 history + db
    let (c2, hist) = get(&base, &format!("/audit?id={id}")).await;
    assert_eq!(c2, 200, "{hist}");
    assert_eq!(hist["ok"], json!(true));
    assert_eq!(hist["id"], json!(id));
    assert_eq!(hist["db"], json!("mem.db"));
    assert_eq!(hist["history"].as_array().unwrap().len(), 2);

    // 反面①：id 存在但没有任何审计记录 ⇒ history 是空数组（不是 404）
    let other = seed_item(&main, "m://a2", "没被审计过", "方法论", "x", "s", 1_790_000_000_300, "memory");
    let (c3, no_hist) = get(&base, &format!("/audit?id={other}")).await;
    assert_eq!(c3, 200);
    assert!(no_hist["history"].as_array().unwrap().is_empty(), "{no_hist}");

    // 反面②：limit 非法 ⇒ 500
    let (c4, v4) = get(&base, "/audit?limit=abc").await;
    assert_eq!(c4, 500, "limit 非法必须 500：{v4}");
    assert_eq!(v4["error"], json!("datatype mismatch"));
}

// ───────────────────────── /vectors ─────────────────────────

#[tokio::test]
async fn vectors_正反两面() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    let with_vec = seed_item(&main, "m://v1", "有向量", "方法论", "x", "s", 1_790_000_000_000, "memory");
    let _no_vec = seed_item(&main, "m://v2", "没向量", "方法论", "x", "s", 1_790_000_000_001, "memory");
    main.execute(
        "INSERT INTO vectors (item_id, dim, vec, text_hash) VALUES (?, 4, X'00000000', 'h')",
        rusqlite::params![with_vec],
    )
    .unwrap();

    // 正面：按 domain+status 分组，hasVec 数得出来
    let (code, cov) = get(&base, "/vectors").await;
    assert_eq!(code, 200, "{cov}");
    assert_eq!(cov["ok"], json!(true));
    let rows = cov["coverage"].as_array().unwrap();
    assert_eq!(rows.len(), 1, "只有 memory/active 一组：{cov}");
    assert_eq!(rows[0]["d"], json!("memory"));
    assert_eq!(rows[0]["status"], json!("active"));
    assert_eq!(rows[0]["n"], json!(2));
    // ⚠️ 字段名是驼峰 hasVec
    assert!(rows[0].get("hasVec").is_some(), "字段名必须是 hasVec：{rows:?}");
    assert_eq!(rows[0]["hasVec"], json!(1), "两条里只有一条有向量：{cov}");

    // 反面：空库应当给出**空 coverage 数组**（不是 500、也不是一行 n=0）
    let (_tmp2, base2, _) = spawn_memory().await;
    let (c2, empty) = get(&base2, "/vectors").await;
    assert_eq!(c2, 200);
    assert_eq!(empty["coverage"], json!([]), "空库应当是空数组：{empty}");
}

// ───────────────────────── /retrievers ─────────────────────────

#[tokio::test]
async fn retrievers_清单是固定的两条() {
    let (_tmp, base, _mem) = spawn_memory().await;

    // 正面：注册表里恒定两条（substring 兜底 + vector）
    let (code, reg) = get(&base, "/retrievers").await;
    assert_eq!(code, 200, "{reg}");
    assert_eq!(reg["ok"], json!(true));
    let list = reg["retrievers"].as_array().unwrap();
    assert_eq!(list.len(), 2, "正本 createRegistry 恒注册这两条：{reg}");
    assert_eq!(list[0]["id"], json!("substring"));
    assert_eq!(list[0]["kind"], json!("substring"));
    assert_eq!(list[0]["name"], json!("子串匹配"));
    assert_eq!(list[1]["id"], json!("vector"));
    assert_eq!(list[1]["kind"], json!("vector"));
    assert_eq!(list[1]["name"], json!("向量语义"));
    // 字段名：id / name / description / kind —— 四个都得有
    for r in list {
        for k in ["id", "name", "description", "kind"] {
            assert!(r.get(k).is_some(), "检索器缺字段 {k}：{r}");
        }
    }

    // 反面：**不能**因为本机没加载模型就少给一条。
    // 正本那个 vectorSearch 箭头函数永远存在，所以清单是常量，不是能力探测。
    assert!(
        list.iter().any(|r| r["id"] == json!("vector")),
        "没加载模型也不能把 vector 从清单里删掉"
    );
}

// ───────────────────────── /selfrecall ─────────────────────────

#[tokio::test]
async fn selfrecall_正反两面() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let main = Connection::open(mem_dir.join("mem.db")).unwrap();
    // 建 tool_calls（正本是懒建表）
    main.execute_batch(
        "CREATE TABLE IF NOT EXISTS tool_calls (
           id INTEGER PRIMARY KEY AUTOINCREMENT, ts INTEGER NOT NULL, tool TEXT NOT NULL,
           ok INTEGER NOT NULL, error_code TEXT, args_head TEXT, result_head TEXT,
           duration_ms INTEGER, session TEXT, agent TEXT);",
    )
    .unwrap();
    let now = chrono::Utc::now().timestamp_millis();

    // 一场「搜过也读过」的会话
    for (i, args) in [
        "node mem3.mjs find 记忆",
        "node mem3.mjs get 7",
        "ls -la",
        "node mem3.mjs recall 向量",
    ]
    .iter()
    .enumerate()
    {
        main.execute(
            "INSERT INTO tool_calls (ts, tool, ok, args_head, session, agent) VALUES (?, 'Bash', 1, ?, 's-good', 'fish')",
            rusqlite::params![now - 4000 + (i as i64 * 100), args],
        )
        .unwrap();
    }
    // 一场「一次都没搜」的会话
    for i in 0..10 {
        main.execute(
            "INSERT INTO tool_calls (ts, tool, ok, args_head, session, agent) VALUES (?, 'Bash', 1, 'ls -la', 's-zero', 'fish')",
            rusqlite::params![now - 2000 + i * 10],
        )
        .unwrap();
    }
    // events：find 命中过 7 和 9，只有 7 被读过
    main.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'find', ?)",
        rusqlite::params![now - 3900, r#"{"ids":[7,9]}"#],
    )
    .unwrap();
    main.execute(
        "INSERT INTO events (ts, type, payload) VALUES (?, 'read', ?)",
        rusqlite::params![now - 3800, r#"{"id":7}"#],
    )
    .unwrap();

    // 正面①：指定 session
    let (code, good) = get(&base, "/selfrecall?session=s-good").await;
    assert_eq!(code, 200, "{good}");
    assert_eq!(good["ok"], json!(true));
    assert_eq!(good["session"], json!("s-good"));
    assert_eq!(good["calls"], json!(4));
    // 4 条里 2 条是 find/recall、1 条是 get
    assert_eq!(good["searches"], json!(2), "find/recall 该算 2 次：{good}");
    assert_eq!(good["reads"], json!(1), "get 该算 1 次：{good}");
    assert_eq!(good["zeroRecall"], json!(false), "搜过就不该报零召回");
    // 命中集合 vs 读过集合 ⇒ 采用 1 条
    assert_eq!(good["hitIds"], json!(2));
    assert_eq!(good["readIds"], json!(1));
    assert_eq!(good["adopted"], json!(1));
    assert_eq!(good["adoptedIds"], json!([7]), "被采用的应当是 7：{good}");
    // window 用 ISO（UTC、带 Z）
    let ft = good["window"]["fromText"].as_str().unwrap();
    assert!(ft.ends_with('Z') && ft.contains('T'), "window 用 toISOString：{ft}");

    // 反面①：一次没搜的会话**必须**被判成 zeroRecall（这是这条路由存在的全部理由）
    let (c2, zero) = get(&base, "/selfrecall?session=s-zero").await;
    assert_eq!(c2, 200, "{zero}");
    assert_eq!(zero["calls"], json!(10));
    assert_eq!(zero["searches"], json!(0));
    assert_eq!(zero["reads"], json!(0));
    assert_eq!(zero["stepsSinceSearch"], json!(10), "从没搜过 ⇒ 步数就是全部调用数");
    assert_eq!(zero["zeroRecall"], json!(true), "10 步一次没搜必须点亮：{zero}");

    // 反面②：步数不够 minSteps 时**不该**误报零召回
    let (_, below) = get(&base, "/selfrecall?session=s-zero&minSteps=99").await;
    assert_eq!(below["zeroRecall"], json!(false), "没到门槛不该报：{below}");
    assert_eq!(below["minSteps"], json!(99));

    // 反面③：完全没有工具调用的会话 ⇒ 0 次、不报零召回
    let (c3, none) = get(&base, "/selfrecall?session=no-such-session").await;
    assert_eq!(c3, 200, "查不到的 session 应当是空账而不是报错：{none}");
    assert_eq!(none["calls"], json!(0));
    assert_eq!(none["zeroRecall"], json!(false), "0 步不算零召回");
    // ⚠️ 但**事件窗口会兜底成「最近 2 小时」**（正本 `index.mjs:1026-1027`：
    //    `rows.length ? rows[0].ts : Date.now() - 2*3600_000`）。
    //    上面那两条 events 是几十毫秒前塞的，正好落在这个窗口里 ⇒
    //    hitIds/readIds/adopted 会照常算出来。
    //    这不是 bug，是正本如此：一场没有任何工具调用的会话，它的"窗口"就是最近两小时。
    //    断言写成空的话，反而会把正解判成错。
    let from = none["window"]["from"].as_i64().unwrap();
    let to = none["window"]["to"].as_i64().unwrap();
    assert!(to - from >= 2 * 3_600_000 - 1000, "空会话的窗口应当是最近 2 小时：{none}");
    assert_eq!(none["hitIds"], json!(2), "窗口内的 find 命中要照算：{none}");
    assert_eq!(none["readIds"], json!(1));
    assert_eq!(none["adoptedIds"], json!([7]));

    // 正面②：latest=1 取最近有工具调用的那一场
    let (c4, latest) = get(&base, "/selfrecall?latest=1").await;
    assert_eq!(c4, 200, "{latest}");
    assert_eq!(latest["session"], json!("s-zero"), "最近的应当是 s-zero：{latest}");
}

#[tokio::test]
async fn selfrecall_工具调用表不存在也不炸() {
    // 正本是 try/catch：表还没建就当本场 0 次
    let (_tmp, base, _mem) = spawn_memory().await;
    let (code, v) = get(&base, "/selfrecall").await;
    assert_eq!(code, 200, "没有 tool_calls 表也该 200：{v}");
    assert_eq!(v["calls"], json!(0));
    assert_eq!(v["zeroRecall"], json!(false), "0 步不该报零召回");
    assert_eq!(v["searches"], json!(0));
}

// ───────────────────────── /uptime ─────────────────────────

#[tokio::test]
async fn uptime_字段名与正本一致() {
    let (_tmp, base, _mem) = spawn_memory().await;
    let (code, up) = get(&base, "/uptime").await;
    assert_eq!(code, 200, "{up}");
    assert_eq!(up["ok"], json!(true));
    // 字段名逐个点：uptimeMs / uptimeHours / epoch / startedAt / lastBeatAt / note
    for k in ["ok", "uptimeMs", "uptimeHours", "epoch", "startedAt", "lastBeatAt", "note"] {
        assert!(up.get(k).is_some(), "缺字段 {k}：{up}");
    }
    assert!(up.get("uptime_ms").is_none(), "不该出现下划线写法");
    assert_eq!(up["epoch"], json!(1_790_380_800_000i64), "里程起点是 2026-09-26 00:00 UTC");
    assert!(up["uptimeMs"].as_i64().unwrap() >= 0);
    assert!(up["uptimeHours"].as_f64().unwrap() >= 0.0);
    assert_eq!(
        up["note"],
        json!("里程＝后端真在跑的时间；关了就停、再开接着涨。墙钟不参与沉降")
    );

    // 反面：连查两次 uptimeMs 不该倒退（心跳只加不减）
    let (_, up2) = get(&base, "/uptime").await;
    assert!(
        up2["uptimeMs"].as_i64().unwrap() >= up["uptimeMs"].as_i64().unwrap(),
        "里程不能倒退"
    );
}
