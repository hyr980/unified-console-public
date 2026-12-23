//! 「被看见就回血」的集成测试。
//!
//! ⚠️ 为什么必须有：生命周期如果只有 `scan/apply`（沉降）而没有回血，
//!    热度就**只降不升** —— 所有条目迟早沉底，再也不会因为"刚被用过"而回来。
//!    那是单向漏斗，不是记忆。
//!
//! 判据（正反都要）：
//!   ① `/get` 读正文 ⇒ 热度上升（回血）
//!   ② `/get?noheat=1` ⇒ 热度**不变**（做梦那条路不能刷热度）
//!   ③ `/recall` 命中 ⇒ 回血 depth=2
//! 只验 ① 的话，一个"每次读都刷满"的实现也能过 —— 而那会让沉降机制失效。

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use rusqlite::Connection;
use serde_json::Value;
use std::path::PathBuf;
use tempfile::TempDir;

/// 造一个"已经沉到底"的库，起真实 HTTP 服务
async fn spawn() -> (TempDir, String) {
    let tmp = TempDir::new().unwrap();
    let root: PathBuf = tmp.path().to_path_buf();
    let mem_dir = root.join("memory");
    std::fs::create_dir_all(&mem_dir).unwrap();

    {
        let db = Connection::open(mem_dir.join("mem.db")).unwrap();
        db.execute_batch(
            "CREATE TABLE items (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                rel TEXT NOT NULL UNIQUE, title TEXT NOT NULL, category TEXT NOT NULL,
                tag TEXT, mtime TEXT, aliases TEXT, summary TEXT, body TEXT, keywords TEXT,
                status TEXT NOT NULL DEFAULT 'active', version INTEGER NOT NULL DEFAULT 1,
                source TEXT, summary_head TEXT, verified_at INTEGER, file_mtime INTEGER,
                file_atime INTEGER, file_path TEXT, read_at INTEGER,
                read_count INTEGER DEFAULT 0, indexed_at INTEGER NOT NULL,
                track TEXT NOT NULL DEFAULT 'agent',
                scope TEXT NOT NULL DEFAULT 'user-global',
                workspace_key TEXT, agent_key TEXT NOT NULL DEFAULT '',
                domain TEXT NOT NULL DEFAULT 'memory',
                importance INTEGER NOT NULL DEFAULT 3,
                tier TEXT NOT NULL DEFAULT 'dynamic',
                inject_kind TEXT NOT NULL DEFAULT 'none',
                origin TEXT, section TEXT, pinned INTEGER NOT NULL DEFAULT 0,
                event_kind TEXT, event_at INTEGER,
                author_id TEXT, author_name TEXT
            );
            CREATE TABLE heat (
                item_id INTEGER PRIMARY KEY, heat_pct REAL, last_review INTEGER,
                review_cnt INTEGER DEFAULT 0, hits INTEGER DEFAULT 0, last_seen_depth INTEGER,
                last_seen_session TEXT
            );
            CREATE TABLE events (id INTEGER PRIMARY KEY, ts INTEGER);",
        )
        .unwrap();

        // 造 500 个有效小时（很久之前），让热度掉下去
        let base = chrono::Local::now().timestamp_millis() - 600 * 3600 * 1000;
        for i in 0..500 {
            db.execute(
                "INSERT INTO events (ts) VALUES (?1)",
                rusqlite::params![base + i * 3600 * 1000],
            )
            .unwrap();
        }

        // 三条已沉底的竞争档条目
        for id in 1..=3 {
            db.execute(
                "INSERT INTO items (id, rel, title, category, summary, summary_head, body, indexed_at, event_kind)
                 VALUES (?1, ?2, ?3, '通用', ?4, ?4, ?4, 1, 'pool')",
                rusqlite::params![id, format!("r{id}"), format!("回血测试条目 {id}"), format!("正文 {id}")],
            )
            .unwrap();
            db.execute(
                "INSERT INTO heat (item_id, heat_pct, last_review) VALUES (?1, 20, ?2)",
                rusqlite::params![id, base],
            )
            .unwrap();
        }
    }

    let paths = MemoryPaths::new(mem_dir, root);
    let st = MemoryState::open(paths).expect("开库失败");
    let app = build_router(st);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (tmp, format!("http://127.0.0.1:{port}"))
}

/// 直接读库里的 heat_pct（绕过接口，看真实落库值）
fn heat_of(db_path: &std::path::Path, id: i64) -> f64 {
    let c = Connection::open(db_path).unwrap();
    c.query_row(
        "SELECT COALESCE(heat_pct,-1) FROM heat WHERE item_id = ?1",
        rusqlite::params![id],
        |r| r.get(0),
    )
    .unwrap_or(-1.0)
}

#[tokio::test]
async fn 读正文会回血() {
    let (tmp, base) = spawn().await;
    let db_path = tmp.path().join("memory/mem.db");

    let before = heat_of(&db_path, 1);
    assert!(before < 30.0, "前置条件：条目的静态热度应当在 30 以下，实际 {before}");

    let _: Value = reqwest::get(format!("{base}/get?id=1&domain=memory"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    let after = heat_of(&db_path, 1);
    println!("读正文前后：{before} → {after}");
    assert!(
        after > before,
        "读了正文却没回血（{before} → {after}）—— 热度只降不升，所有条目迟早沉底"
    );
}

#[tokio::test]
async fn noheat_时不回血() {
    // ⚠️⚠️ 这条是**防刷热度**的判据，比上面那条更要紧。
    //
    //    `noheat` 的语义是"只看不记"（`/get?noheat=1`），做梦那条路用它批量读原文。
    //    如果那里也回血，一次做梦会把几百条的热度全部刷满 ——
    //    沉降机制立刻失效，而且**不报错**（只是"永远沉不下去"）。
    let (tmp, base) = spawn().await;
    let db_path = tmp.path().join("memory/mem.db");

    let before = heat_of(&db_path, 2);
    let _: Value = reqwest::get(format!("{base}/get?id=2&domain=memory&noheat=1"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let after = heat_of(&db_path, 2);

    println!("noheat 前后：{before} → {after}");
    assert_eq!(
        before, after,
        "noheat=1 却回血了（{before} → {after}）—— 做梦批量读会把整库热度刷满"
    );
}

#[tokio::test]
async fn 检索命中会回血() {
    let (tmp, base) = spawn().await;
    let db_path = tmp.path().join("memory/mem.db");

    let before = heat_of(&db_path, 3);
    let r: Value = reqwest::get(format!("{base}/recall?q=回血测试条目&topK=5&session=sess-recall"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let n = r.get("count").and_then(|x| x.as_u64()).unwrap_or(0);
    assert!(n > 0, "前置条件：这个查询应当有命中，实际 {n}");

    let after = heat_of(&db_path, 3);
    println!("检索前后：{before} → {after}");
    assert!(after > before, "检索命中了却没回血（{before} → {after}）");

    // 检索时带的 session 应当落到 heat.last_seen_session
    let c = Connection::open(&db_path).unwrap();
    let seen: Option<String> = c
        .query_row("SELECT last_seen_session FROM heat WHERE item_id = 3", [], |r| r.get(0))
        .unwrap();
    assert_eq!(seen.as_deref(), Some("sess-recall"), "检索命中后应记住最后看见的会话：{seen:?}");
}

#[tokio::test]
async fn 读正文会记住最后看见的会话() {
    let (tmp, base) = spawn().await;
    let db_path = tmp.path().join("memory/mem.db");

    let _: Value = reqwest::get(format!("{base}/get?id=1&domain=memory&session=sess-get"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let c = Connection::open(&db_path).unwrap();
    let seen: Option<String> = c
        .query_row("SELECT last_seen_session FROM heat WHERE item_id = 1", [], |r| r.get(0))
        .unwrap();
    assert_eq!(seen.as_deref(), Some("sess-get"), "读正文后应记住最后看见的会话：{seen:?}");

    // noheat=1 只看不记：不能写 last_seen_session
    let _: Value = reqwest::get(format!("{base}/get?id=2&domain=memory&noheat=1&session=sess-noheat"))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let seen2: Option<String> = c
        .query_row("SELECT last_seen_session FROM heat WHERE item_id = 2", [], |r| r.get(0))
        .unwrap();
    assert_eq!(seen2, None, "noheat=1 不该写 last_seen_session：{seen2:?}");
}

#[tokio::test]
async fn 回血有封顶() {
    // ⚠️ 反面判据：不能"看一次就无限涨"。
    //    旧 Node 定的上限是 110（看正文多给一截，多出来的那截会多撑几天）。
    let (tmp, base) = spawn().await;
    let db_path = tmp.path().join("memory/mem.db");

    // 连读三次
    for _ in 0..3 {
        let _: Value = reqwest::get(format!("{base}/get?id=1&domain=memory"))
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // 同会话保护会让第二次起不重复加，这里只验上限
    }
    let after = heat_of(&db_path, 1);
    println!("连读三次后：{after}");
    assert!(
        after <= 110.0 + 1e-6,
        "热度超过上限 110 了：{after} —— 无上限的话沉降机制永远不生效"
    );
}
