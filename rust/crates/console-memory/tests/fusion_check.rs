//! RRF 融合的集成测试（**必须真跑编码器**）。
//!
//! ⚠️⚠️ 这个文件里所有测试都刻意**不跳过**降级分支 —— 因为跳过会制造"假通过"。
//!    实测撞过两次：
//!      ① 把 `origin <> 'pool'` 改成恒真，测试照样绿（它走进了"编码器降级"分支）；
//!      ② 把向量那一路的分数清零，测试照样绿（同上）。
//!    两次都是同一个根因：**没有模型 ⇒ 静默降级 ⇒ 关键断言根本没执行**。
//!
//! ⇒ 这里显式把 `CONSOLE_MODELS_ROOT` 指到真实模型，并且**断言编码器确实可用**。
//!    模型不在的机器上会红，那是对的 —— 它说明这台机器验不了向量检索，
//!    而不是"验过了没问题"。
//!
//! ⚠️ 环境变量是进程级的，并行测试会互相踩 ⇒ 用 `serial` 标记串起来。

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::PathBuf;
use tempfile::TempDir;

/// 模型根。
///
/// ⚠️ 2026-12-08 改：原来写死 `D:/统一控制台/backend/memory/models`。
///    旧库当天删除后这批测试全红 —— 红得对（文件确实不在了），
///    但原因是路径过期，不是融合逻辑坏了。改成跟随环境变量，
///    没设时用当前仓库布局（`<仓库>/local/models`）。
fn models_root() -> String {
    if let Ok(v) = std::env::var("CONSOLE_MODELS_ROOT") {
        let v = v.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    // 测试二进制在 `<仓库>/rust/target/release/…`，往上四级是仓库根
    let mut p = std::env::current_exe().unwrap_or_default();
    for _ in 0..4 {
        p.pop();
    }
    format!("{}/local/models", p.to_string_lossy().replace('\\', "/"))
}

/// 仓库根（找 onnxruntime.dll 用）
fn repo_root() -> String {
    if let Ok(v) = std::env::var("CONSOLE_REPO_ROOT") {
        let v = v.trim();
        if !v.is_empty() {
            return v.to_string();
        }
    }
    let mut p = std::env::current_exe().unwrap_or_default();
    for _ in 0..4 {
        p.pop();
    }
    p.to_string_lossy().replace('\\', "/")
}

/// 全局锁：这批测试要用环境变量，必须串行
fn serial_lock() -> std::sync::MutexGuard<'static, ()> {
    static L: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    L.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// 模型是否真的在（不在就直接 panic，不跳过）
fn require_models() {
    let p = PathBuf::from(models_root()).join("bge-small-zh-v1.5/onnx/model_quantized.onnx");
    assert!(
        p.exists(),
        "找不到模型文件 {}。这条测试**不能跳过** —— 跳过会让\"向量融合坏了\"看不出来。\
         要么把模型放回去，要么承认这台机器验不了向量检索。",
        p.display()
    );
}

async fn spawn_with(db_setup: impl FnOnce(&Connection)) -> (TempDir, String) {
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
            CREATE TABLE vectors (
                item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
                dim INTEGER NOT NULL, vec BLOB NOT NULL, text_hash TEXT
            );",
        )
        .unwrap();
        db_setup(&db);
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

fn seed(db: &Connection, id: i64, title: &str, body: &str, vec: &[f32]) {
    db.execute(
        "INSERT INTO items (id, rel, title, category, summary, summary_head, body, indexed_at)
         VALUES (?1, ?2, ?3, '通用', ?4, ?4, ?5, 1)",
        rusqlite::params![id, format!("r{id}"), title, title, body],
    )
    .unwrap();
    let mut blob = Vec::new();
    for v in vec {
        blob.extend_from_slice(&v.to_le_bytes());
    }
    db.execute(
        "INSERT INTO vectors (item_id, dim, vec) VALUES (?1, ?2, ?3)",
        rusqlite::params![id, vec.len() as i64, blob],
    )
    .unwrap();
}

async fn recall(base: &str, q: &str, top_k: usize) -> Value {
    let url = format!("{base}/recall?q={}&topK={top_k}", urlencoding(q));
    reqwest::get(&url).await.unwrap().json().await.unwrap()
}

fn urlencoding(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(feature = "onnx")]
#[tokio::test]
async fn 编码器必须可用否则本文件无意义() {
    let _g = serial_lock();
    require_models();
    std::env::set_var("CONSOLE_MODELS_ROOT", models_root());

    let (_tmp, base) = spawn_with(|db| {
        seed(db, 1, "随便一条", "正文", &[1.0, 0.0, 0.0]);
    })
    .await;

    let r = recall(&base, "概念性的问题", 5).await;
    let v = r.get("vector").cloned().unwrap_or(json!({}));
    assert_eq!(
        v.get("used").and_then(|x| x.as_bool()),
        Some(true),
        "编码器没用上（vector={v}）。这个文件里所有断言都依赖它，\
         降级就等于全部假通过"
    );
}

#[cfg(feature = "onnx")]
#[tokio::test]
async fn 向量分数真的参与了融合() {
    let _g = serial_lock();
    require_models();
    std::env::set_var("CONSOLE_MODELS_ROOT", models_root());

    // ⚠️⚠️ 造数据必须用**真实编码出来的 512 维向量**。
    //
    //    第一版这里手写了 3 维向量 `[1.0, 0.05, 0.0]`，
    //    而查询被编码成 512 维 ⇒ `cosine` 维度不等时返回 0.0
    //    ⇒ 那条条目永远"余弦=0"，根本进不来。测试红在一个跟融合无关的原因上。
    //
    //    ⇒ 用真编码器算出向量再塞进库，这样维度与语义都对得上。
    let enc = |t: &str| -> Vec<f32> {
        console_memory::encoder::encode(
            std::path::Path::new(&repo_root()),
            std::path::Path::new(&models_root()),
            t,
        )
        .expect("编码失败")
    };

    // #2 的正文用"权限被拒"的语义，向量就会贴近这个方向的查询
    let v2 = enc("沙箱里权限被拒，命令跑不起来");
    // #1 用完全无关的语义
    let v1 = enc("今天天气不错适合散步");

    let (_tmp, base) = spawn_with(move |db| {
        // #1 词面能命中（标题里有"权限"），但语义无关
        seed(db, 1, "权限问题的一条", "正文", &v1);
        // #2 词面完全对不上，但语义贴近
        seed(db, 2, "zzz 无关标题 aaa", "bbb 无关正文 ccc", &v2);
    })
    .await;

    let r = recall(&base, "沙箱权限被拒", 10).await;
    let v = r.get("vector").unwrap();
    assert_eq!(
        v.get("used").and_then(|x| x.as_bool()),
        Some(true),
        "编码器没用上：{v}"
    );

    let items = r.get("items").and_then(|x| x.as_array()).cloned().unwrap_or_default();
    let ids: Vec<i64> = items.iter().filter_map(|i| i.get("id").and_then(|x| x.as_i64())).collect();
    println!("结果 ids={ids:?}  vector={v}");
    for it in &items {
        println!(
            "    #{} via={} score={}",
            it.get("id").and_then(|x| x.as_i64()).unwrap_or(0),
            it.get("via").and_then(|x| x.as_str()).unwrap_or(""),
            it.get("score").and_then(|x| x.as_f64()).unwrap_or(0.0)
        );
    }

    // 只有向量能命中的那条必须在结果里
    assert!(
        ids.contains(&2),
        "只有向量能命中的条目没被捞出来（ids={ids:?}）—— 说明向量那一路的分数没参与融合。\
         第一版就是这毛病：词面分 10 量级、向量 ≤6，相加之后向量条目永远翻不进 top-K"
    );
}

#[tokio::test]
async fn 事实查询跳过向量() {
    let _g = serial_lock();
    let (_tmp, base) = spawn_with(|db| {
        seed(db, 1, "某个端口是多少", "正文", &[1.0, 0.0, 0.0]);
    })
    .await;

    let r = recall(&base, "端口是多少", 5).await;
    let v = r.get("vector").unwrap();
    assert_eq!(
        v.get("used").and_then(|x| x.as_bool()),
        Some(false),
        "事实查询应当跳过向量路：{v}"
    );
    let reason = v.get("reason").and_then(|x| x.as_str()).unwrap_or("");
    assert!(reason.contains("事实"), "跳过理由不清楚：{reason}");
}

#[tokio::test]
async fn 竞争档不进向量池() {
    // 纯 DB 断言，不依赖编码器 —— 任何环境都真跑
    let tmp = TempDir::new().unwrap();
    let db = Connection::open(tmp.path().join("t.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT, status TEXT DEFAULT 'active', origin TEXT);
         CREATE TABLE vectors (item_id INTEGER PRIMARY KEY, dim INTEGER, vec BLOB);",
    )
    .unwrap();
    let one = 1.0f32.to_le_bytes().to_vec();
    for (id, origin) in [(1i64, None), (2, Some("pool")), (3, None)] {
        db.execute(
            "INSERT INTO items (id,title,status,origin) VALUES (?1,?2,?3,?4)",
            rusqlite::params![id, format!("t{id}"), if id == 3 { "archived" } else { "active" }, origin],
        )
        .unwrap();
        db.execute(
            "INSERT INTO vectors (item_id,dim,vec) VALUES (?1,1,?2)",
            rusqlite::params![id, one.clone()],
        )
        .unwrap();
    }

    let rows = console_memory::vector::load_vectors(&db).expect("载入失败");
    let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
    assert_eq!(
        ids,
        vec![1],
        "向量池应当只剩状态正常且非竞争档的那条（id=1），实际是 {ids:?}。\
         竞争档混进来会淹没静态层（池子占全库 83%）"
    );
}
