//! `/budget` `/snapshot` `/remind` `/remove` `/remember/classify` `/domain/sync`
//! `/cloudsync/status` `/cloudsync/push` `/marvis/pack` `/marvis/status` `/marvis/result`
//! 的**端到端**验收。
//!
//! 为什么必须有这一层（不能只有单元测试）：
//!    单元测试验的是函数；而这 11 条的契约有一大半在**路由层** ——
//!    状态码（`/remove` 非 POST 是 404 **不是 405**、`/marvis/pack` 没料是 **400**、
//!    `/marvis/result` 缺 batch 是 **400** 但找不到批次是 **200**）、
//!    以及"哪个方法才走这条路"。这些只有真发一次 HTTP 才证明得了。
//!
//! ⚠️ 用临时目录 + 自己造库，**绝不碰** `D:\统一控制台\data\`；
//!    `MARVIS_ROOT` / `MEM3_REMIND_REC` / `MEM3_SYNC_DIR` 全部指到临时目录，
//!    否则测试会往生产队列与生产维护记录里写。
//!
//! ⚠️⚠️ `/cloudsync/push` **只用状态码断言路径**：
//!    正本这里在环境变量没设时闸是**开着**的（见 `cloudsync.rs` 文件头实测记录），
//!    真跑会去 `git push --force` 私库。所以本文件里凡是碰 `/cloudsync/push` 的地方
//!    都把 `MEM3_CLOUDSYNC_H` 显式设成 `"0"`（＝关），只验"关掉时回 500 + disabled"。
//!    真推路径**没有在测试里验证**，如实标在报告里。

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// 一起把环境变量接管好：所有落盘路径都指进临时目录
struct EnvGuard {
    _tmp: TempDir,
}

fn spawn(tmp: &TempDir) -> (String, MemoryPaths) {
    let paths = MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
    let state = MemoryState::open(paths.clone()).unwrap();
    let app = build_router(state);
    // ⚠️ 用 std 的 TcpListener 同步绑端口、再交给 tokio —— 这样端口在 spawn 前就确定
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let port = std_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let listener = TcpListener::from_std(std_listener).unwrap();
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://127.0.0.1:{port}"), paths)
}

fn seed(paths: &MemoryPaths) {
    let conn = Connection::open(paths.main_db()).unwrap();
    let now = chrono::Local::now().timestamp_millis();
    conn.execute("INSERT INTO categories (seq, name) VALUES (7, '坑')", [])
        .unwrap();
    // 一条普通记忆
    conn.execute(
        "INSERT INTO items (id, rel, title, category, summary, summary_head, body, status,
                            domain, indexed_at, track, scope, agent_key)
         VALUES (1,'mem://坑/沙箱','沙箱 HTTPS 失败','坑','沙箱里 HTTPS 走不通','沙箱里 HTTPS 走不通',
                 '正文：schannel 被掐。','active','memory',?1,'agent','user-global','')",
        rusqlite::params![now],
    )
    .unwrap();
    // 一条会被 /marvis/pack 挑中的（带 markdown 壳）
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, status, domain, indexed_at, event_kind, event_at)
         VALUES (2,'pool://通用/pitfall/2','','坑',?1,'active','memory',?2,'pitfall',?2)",
        rusqlite::params!["- **字段**：值\n正文第二行", now],
    )
    .unwrap();
    // 一条裸「交接」类目但 domain 写错的（给 /domain/sync 修）
    conn.execute(
        "INSERT INTO items (id, rel, title, category, body, status, domain, indexed_at)
         VALUES (3,'r3','条目3','交接\\demo','x','active','memory',?1)",
        rusqlite::params![now],
    )
    .unwrap();
}

// ───────────────────────── /remember/classify ─────────────────────────

#[tokio::test]
async fn classify_字段与截断照正本() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    let r: Value = c
        .get(format!("{base}/remember/classify?text=今天完成了部署，下一步是验收"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
    assert_eq!(r["domain"], "handover", "两个流水词要判交接：{r}");
    // ⚠️ flowWords 按 FLOW 数组顺序，不是文本出现顺序
    assert_eq!(r["flowWords"], json!(["今天", "下一步"]));
    assert!(r["text"].as_str().unwrap().starts_with("今天完成了部署"));

    // 只一个流水词 ⇒ memory
    let r2: Value = c
        .get(format!("{base}/remember/classify?text=今天天气不错"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["domain"], "memory");

    // 不传 text ⇒ 空串 + memory（不报错）
    let r3: Value = c
        .get(format!("{base}/remember/classify"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r3["ok"], true);
    assert_eq!(r3["text"], "");
    assert_eq!(r3["domain"], "memory");
    assert_eq!(r3["flowWords"], json!([]));

    // 60 字截断
    let long: String = "字".repeat(100);
    let r4: Value = c
        .get(format!("{base}/remember/classify?text={long}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r4["text"].as_str().unwrap().chars().count(), 60);
}

// ───────────────────────── /domain/sync ─────────────────────────

#[tokio::test]
async fn domain_sync_的写闸是_dry_与方法两个条件() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    // GET 不带 dry ⇒ **不写**（判据是 `dry !== '1' && method !== 'GET'`）
    let g: Value = c
        .get(format!("{base}/domain/sync"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(g["ok"], true);
    assert_eq!(g["wrote"], false, "GET 永远只算不改：{g}");
    assert_eq!(g["changed"], 1, "只有 id=3 该改：{g}");
    assert_eq!(g["handover"], 1);
    assert_eq!(g["memory"], 2);
    assert_eq!(g["note"], "交接＝类目以「交接」开头的；其余都是记忆");
    // 库里没变
    let dom: String = {
        let conn = Connection::open(paths.main_db()).unwrap();
        conn.query_row("SELECT domain FROM items WHERE id=3", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(dom, "memory", "GET 不许改库");

    // POST + dry=1 ⇒ 仍不写
    let p_dry: Value = c
        .post(format!("{base}/domain/sync?dry=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p_dry["wrote"], false);

    // POST 不带 dry ⇒ 真写
    let p: Value = c
        .post(format!("{base}/domain/sync"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["wrote"], true);
    assert_eq!(p["changed"], 1);
    let dom2: String = {
        let conn = Connection::open(paths.main_db()).unwrap();
        conn.query_row("SELECT domain FROM items WHERE id=3", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(dom2, "handover", "POST 该真改");

    // 幂等：再 POST 一次 changed=0
    let p2: Value = c
        .post(format!("{base}/domain/sync"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p2["changed"], 0, "幂等：{p2}");
}

// ───────────────────────── /snapshot ─────────────────────────

#[tokio::test]
async fn snapshot_默认_ws_与可见性() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    let r: Value = c
        .get(format!("{base}/snapshot"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
    assert_eq!(r["agentKey"], "");
    // ⚠️ ws 缺省是 DSH_DATA_HOME（或字面量 dsh-data）把反斜杠换成正斜杠
    let ws = r["workspaceKey"].as_str().unwrap();
    assert!(!ws.is_empty(), "ws 不该是空串：{r}");
    assert!(!ws.contains('\\'), "反斜杠要换成正斜杠：{ws}");
    // 有 user-global 条目 ⇒ 正文非空、chars 与 text 的 UTF-16 长度一致
    let text = r["text"].as_str().unwrap();
    assert!(text.contains("沙箱里 HTTPS 走不通"), "要看到摘要：{text}");
    assert_eq!(
        r["chars"].as_i64().unwrap() as usize,
        console_memory::jscompat::js_len(text)
    );
    // usage 四行
    assert_eq!(r["usage"]["rows"].as_array().unwrap().len(), 4);
    assert!(r["usage"]["visibleCount"].as_i64().unwrap() >= 1);

    // 显式 ws：换成别的工作区后，workspace 条目就看不见（本例里没有 workspace 条目，
    // 但 ws 会被原样回显 —— 这是可区分的正向判据）
    let r2: Value = c
        .get(format!("{base}/snapshot?ws=D%3A%2Fwork%2Fdemo&agent=x"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["workspaceKey"], "D:/work/demo");
    assert_eq!(r2["agentKey"], "x");
}

// ───────────────────────── /budget ─────────────────────────

#[tokio::test]
async fn budget_字段齐全且能区分装得下与装不下() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    let r: Value = c
        .get(format!("{base}/budget?q=沙箱"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
    // limits 六个字段，值就是默认值
    let l = &r["limits"];
    assert_eq!(l["maxInlineChars"], 1200);
    assert_eq!(l["maxBodyChars"], 12000);
    assert_eq!(l["maxBlockChars"], 2000);
    assert_eq!(l["defaultTopK"], 5);
    assert_eq!(l["maxTopK"], 20);
    assert_eq!(l["summaryHeadChars"], 40);
    // sample 六个字段
    let s = &r["sample"];
    assert_eq!(s["query"], "沙箱");
    for k in ["hits", "estimateChars", "packedKept", "packedOmitted", "chars"] {
        assert!(s.get(k).is_some(), "sample 缺 {k}：{s}");
    }
    // 装得下时 verdict 长这样
    let est = s["estimateChars"].as_i64().unwrap();
    if est <= 1200 {
        assert_eq!(
            r["verdict"].as_str().unwrap(),
            format!("装得下（用 {est}/1200）"),
            "{r}"
        );
    }
    assert_eq!(
        r["note"],
        "3.0 的预算是「这一轮进多少字」，不是「库里有几个字」"
    );

    // 缺省 q 是字面量「测试」
    let r2: Value = c
        .get(format!("{base}/budget"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["sample"]["query"], "测试");
}

// ───────────────────────── /remove ─────────────────────────

#[tokio::test]
async fn remove_只认_post_且默认预览() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    // GET ⇒ 404 not found（不是 405）
    let g = c.get(format!("{base}/remove?id=1")).send().await.unwrap();
    assert_eq!(g.status(), 404, "非 POST 必须走块尾 404");
    let gb: Value = g.json().await.unwrap();
    assert_eq!(gb["error"], "not found");
    assert_eq!(gb["path"], "/remove");

    // POST 不带 confirm ⇒ 预览，库不动
    let p: Value = c
        .post(format!("{base}/remove"))
        .json(&json!({ "id": 1 }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["dryRun"], true, "{p}");
    assert_eq!(p["id"], 1);
    assert_eq!(p["wouldDelete"]["items"], 1);
    assert!(p["keeps"]["audit"].as_str().unwrap().contains("审计留痕"));
    // 条目还在
    let n: i64 = {
        let conn = Connection::open(paths.main_db()).unwrap();
        conn.query_row("SELECT COUNT(*) FROM items WHERE id=1", [], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(n, 1, "预览不许删");

    // 找不到 ⇒ 500（正本是 throw ⇒ 路由层 500）
    let miss = c
        .post(format!("{base}/remove"))
        .json(&json!({ "id": 999 }))
        .send()
        .await
        .unwrap();
    assert_eq!(miss.status(), 500, "找不到是 500 不是 404");
    let mb: Value = miss.json().await.unwrap();
    assert_eq!(mb["error"], "条目不存在（给 id / rel / title+category 之一）");
}

#[tokio::test]
async fn remove_确认后真删并留_audit() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    let p: Value = c
        .post(format!("{base}/remove"))
        .json(&json!({ "id": 1, "confirm": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(p["ok"], true);
    assert_eq!(p["dryRun"], false);
    assert_eq!(p["removed"]["items"], 1);
    let conn = Connection::open(paths.main_db()).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM items WHERE id=1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0, "要真删");
    let a: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM audit WHERE item_id=1 AND action='remove'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(a, 1, "audit 必须留痕");
}

// ───────────────────────── /remind ─────────────────────────

#[tokio::test]
async fn remind_按记录算到期并能重置倒计时() {
    let tmp = TempDir::new().unwrap();
    let rec = tmp.path().join("维护记录.json");
    // ⚠️ 本测试独占这个文件路径，不受并行测试影响
    std::env::set_var("MEM3_REMIND_REC", &rec);
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    // 从没记过 ⇒ 三项全到期，last 与 over 都是 null
    let r: Value = c
        .get(format!("{base}/remind?reset=0"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["ok"], true);
    let due = r["due"].as_array().unwrap();
    assert_eq!(due.len(), 3, "从没记过时三项都到期：{r}");
    assert_eq!(due[0]["key"], "最后体检");
    assert_eq!(due[0]["hours"], 12);
    assert_eq!(due[0]["last"], Value::Null);
    assert_eq!(due[0]["over"], Value::Null);
    // rules 是三条的元信息
    let rules = r["rules"].as_array().unwrap();
    assert_eq!(rules.len(), 3);
    assert_eq!(rules[0]["key"], "最后体检");
    assert_eq!(rules[0]["label"], "体检");
    assert_eq!(rules[0]["hours"], 12);
    assert_eq!(rules[0]["how"], "跑一次 /checkup");
    // 有到期项 ⇒ note 是 null，text 非空
    assert_eq!(r["note"], Value::Null);
    assert!(r["text"].as_str().unwrap().contains("⏰ 记忆维护提醒（来自 API）"));

    // reset=0 ⇒ 不写记录（文件不该被创建）
    assert!(!rec.exists(), "reset=0 不许写维护记录");

    // 默认（不传 reset）⇒ 会重置倒计时，文件被建出来
    let r2: Value = c
        .get(format!("{base}/remind"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["ok"], true);
    assert!(rec.exists(), "默认 reset=true 要落盘");
    let raw = std::fs::read_to_string(&rec).unwrap();
    assert!(raw.contains("最后体检·提醒"), "要写提醒时间：{raw}");

    // 刚提醒过 ⇒ 立刻再问就不该到期了
    let r3: Value = c
        .get(format!("{base}/remind?reset=0"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r3["due"].as_array().unwrap().len(), 0, "刚提醒过不该再到期：{r3}");
    assert_eq!(r3["text"], Value::Null);
    assert_eq!(r3["note"], "没有到期的维护项");
}

// ───────────────────────── /marvis/* ─────────────────────────

#[tokio::test]
async fn marvis_三条路的状态码与字段() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("marvis");
    std::env::set_var("MARVIS_ROOT", &root);
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    // ① pack 干跑：不落盘
    let dry: Value = c
        .post(format!("{base}/marvis/pack"))
        .json(&json!({ "dryRun": true }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(dry["ok"], true, "{dry}");
    assert_eq!(dry["dryRun"], true);
    // ⚠️ 只有 id=2 命中：id=1 没有 event_kind（存量口径），id=3 的 event_kind 也是 NULL
    //    ⇒ 口径是 `status='active' AND event_kind IS NOT NULL AND (带壳/超长/含换行)`
    assert_eq!(dry["count"], 1, "只有 id=2 命中：{dry}");
    assert_eq!(dry["categories"], json!(["坑"]));
    assert!(dry["wouldName"].as_str().unwrap().ends_with("-001"));
    assert!(!root.join("inbox").join(format!("{}.jsonl", dry["wouldName"].as_str().unwrap())).exists());

    // ② pack 真跑
    let real: Value = c
        .post(format!("{base}/marvis/pack"))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(real["ok"], true, "{real}");
    let batch = real["batch"].as_str().unwrap().to_string();
    assert!(root.join("inbox").join(format!("{batch}.jsonl")).exists());
    assert!(root.join("inbox").join(format!("{batch}.task.md")).exists());
    assert!(root.join("sent").join(format!("{batch}.task.md")).exists());

    // ③ pack 没料 ⇒ 400（不是 500）
    let none = c
        .post(format!("{base}/marvis/pack"))
        .json(&json!({ "category": "不存在的类目" }))
        .send()
        .await
        .unwrap();
    assert_eq!(none.status(), 400, "没料是 400");

    // ④ pack 非 POST ⇒ 404
    let wrong = c.get(format!("{base}/marvis/pack")).send().await.unwrap();
    assert_eq!(wrong.status(), 404);
    let wb: Value = wrong.json().await.unwrap();
    assert_eq!(wb["path"], "/marvis/pack");

    // ⑤ status：inbox 一批待处理
    let st: Value = c
        .get(format!("{base}/marvis/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["ok"], true);
    assert_eq!(st["inbox"]["count"], 1, "{st}");
    assert_eq!(st["inbox"]["batches"], json!([batch]));
    assert!(st.get("unverified").is_some());
    assert!(st.get("unverifiedCount").is_some());
    assert!(st["root"].as_str().unwrap().len() > 0);
    // ⚠️ mtime 是浮点毫秒（JS 的 st.mtimeMs），不是整数
    //    （这里只断言存在；浮点/整数在 JSON 数字里同型，用 as_f64 判）
    assert!(st["outbox"]["items"].as_array().unwrap().is_empty());

    // ⑥ result：缺 batch ⇒ 400，body 带 ok:false
    let nb = c
        .get(format!("{base}/marvis/result"))
        .send()
        .await
        .unwrap();
    assert_eq!(nb.status(), 400);
    let nbb: Value = nb.json().await.unwrap();
    assert_eq!(nbb["ok"], false);
    assert_eq!(nbb["error"], "batch 必填");

    // ⑦ result：找不到批次 ⇒ **200** + ok:false
    let miss = c
        .get(format!("{base}/marvis/result?batch=nope"))
        .send()
        .await
        .unwrap();
    assert_eq!(miss.status(), 200, "找不到批次仍是 200");
    let mb: Value = miss.json().await.unwrap();
    assert_eq!(mb["ok"], false);
    assert_eq!(mb["error"], "这批结果还没交回（outbox 和 done 都没有）");

    // ⑧ 执行方交回结果后再读
    std::fs::create_dir_all(root.join("outbox")).unwrap();
    std::fs::write(
        root.join("outbox").join(format!("{batch}.jsonl")),
        "{\"srcId\":2,\"action\":\"keep\"}\n",
    )
    .unwrap();
    let got: Value = c
        .get(format!("{base}/marvis/result?batch={batch}"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(got["ok"], true);
    assert_eq!(got["dir"], "outbox");
    assert_eq!(got["rows"].as_array().unwrap().len(), 1);
}

// ───────────────────────── /cloudsync/* ─────────────────────────

#[tokio::test]
async fn cloudsync_状态与关闸时的_push() {
    let tmp = TempDir::new().unwrap();
    // ⚠️⚠️ 必须显式关闸：正本没设环境变量时**闸是开的**，真跑会去强推私库。
    std::env::set_var("MEM3_CLOUDSYNC_H", "0");
    std::env::set_var("MEM3_SYNC_DIR", tmp.path().join("srv"));
    let (base, paths) = spawn(&tmp);
    seed(&paths);
    let c = reqwest::Client::new();

    // status：字段齐全，enabled=false
    let s: Value = c
        .get(format!("{base}/cloudsync/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["ok"], true);
    assert_eq!(s["enabled"], false, "MEM3_CLOUDSYNC_H=0 时是关：{s}");
    assert_eq!(s["everyH"], 6);
    assert_eq!(s["running"], false);
    assert_eq!(s["pushes"], 0);
    assert_eq!(s["skipped"], 0);
    assert_eq!(s["lastRunAt"], Value::Null);
    assert_eq!(s["lastError"], Value::Null);
    assert!(s["dir"].as_str().unwrap().ends_with("srv"));

    // push：关闸 ⇒ 500 + disabled（正本 `send(res, r.ok ? 200 : 500, r)`）
    let p = c
        .post(format!("{base}/cloudsync/push"))
        .send()
        .await
        .unwrap();
    assert_eq!(p.status(), 500, "关闸时手动推是 500");
    let pb: Value = p.json().await.unwrap();
    assert_eq!(pb["ok"], false);
    assert_eq!(pb["disabled"], true);
    assert_eq!(pb["reason"], "disabled");
    // 关闸时连 lastRunAt 都不该动（闸在 running 之前就 return 了）
    let s2: Value = c
        .get(format!("{base}/cloudsync/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s2["lastRunAt"], Value::Null);
}

