//! VR 花园「来自 VR 空间」来源标记的验收。
//!
//! 蓝图 §一.6 的要求，拆成四件事：
//!   ① 带 `sourceSpace:"vr-garden"` 写入 ⇒ 条目自动带「来自 VR 空间」标签（AI 不用手填）；
//!   ② 普通写入（不带标记）⇒ **不带**标签，且回执与改造前逐字段一致；
//!   ③ 双向可读：普通查询（/pool、/recall、/list、/get）能读到 VR 条目并看见标签；
//!      VR 条目也能被普通 `pool_search` 按关键词/工作区搜到 —— 不搞隔离；
//!   ④ 老库兼容：造一个**没有 `source_space` 列**的旧 items 表，打开后能正常读写。
//!
//! ⚠️ 全部用 `tempfile::TempDir`，绝不碰 `local/data/memory/mem.db` 与任何真实数据。
//!
//! ⚠️ 为什么这里既要单元测试又要 HTTP 端到端：标签这条链横跨三层
//!    （HTTP 解析 → pool_write 落库 → pool_rows_realtime/listing/query_db_items 读回），
//!    只测 `pool_write` 证明不了"读接口里看得见"，只测 HTTP 又定位不到哪一层丢的字段。

use console_memory::db::{open_sqlite, MemoryPaths};
use console_memory::http_api::{build_router, MemoryState};
use console_memory::pool;
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// 起一个真跑在随机端口上的后端，数据全在临时目录里。
async fn spawn(tmp: &TempDir) -> (String, MemoryPaths) {
    let paths = MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
    let state = MemoryState::open(paths.clone()).unwrap();
    let app = build_router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://127.0.0.1:{port}"), paths)
}

/// ⚠️ `no_proxy()` 是必须的：本机有全局代理时 reqwest 会把 127.0.0.1 也往代理送，
///    表现是莫名其妙的超时，看起来像后端没起来（本仓库 memory_e2e 也这么处理）。
fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

async fn post_pool(base: &str, body: Value) -> (u16, Value) {
    let r = client()
        .post(format!("{base}/pool"))
        .header("x-mem3-agent", "fish")
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap())
}

async fn get_json(url: String) -> Value {
    client().get(url).send().await.unwrap().json().await.unwrap()
}

/// 取一个 JSON 对象的键集合，**排序后**比较。
///
/// ⚠️ 为什么必须排序：`serde_json` 默认的 Map 是 BTreeMap，序列化出来键是字典序，
///    跟源码里 `json!({...})` 的书写顺序无关。直接比顺序会变成比"字母表"，
///    那是断言写法的问题，不是被测行为的问题。这里要钉的是**字段集合**。
fn keys_sorted(v: &Value) -> Vec<String> {
    let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
    k.sort();
    k
}

// ═════════════════════ ① 带标记写入 ⇒ 自动带标签 ═════════════════════

#[tokio::test]
async fn vr_来源标记写入后条目自动带来自vr空间标签() {
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;

    let (code, w) = post_pool(
        &base,
        json!({
            "workspace": "通用",
            "kind": "fact",
            "body": "花园里那棵樱花树是第三版才定稿的，花瓣用的是自定义着色器",
            "sourceSpace": "vr-garden",
        }),
    )
    .await;

    assert_eq!(code, 200, "带合法标记的写入不该失败：{w}");
    assert_eq!(w["ok"], true, "{w}");
    // 写入回执里就该看见标记，调用方不用再查一次
    assert_eq!(w["sourceSpace"], "vr-garden", "回执要回显来源空间：{w}");
    assert_eq!(w["spaceLabel"], "来自 VR 空间", "回执要带中文标签：{w}");
    // ⚠️ kind 的语义**不能**被标记污染：蓝图明确要求不改原有 kind
    assert_eq!(w["kind"], "fact", "kind 必须还是原来那个 fact：{w}");

    // 读回来：/pool 里看得见标签，且条目就在**普通列表**里（没被隔离）
    let pool_v = get_json(format!("{base}/pool")).await;
    let items = pool_v["items"].as_array().unwrap();
    let hit = items
        .iter()
        .find(|it| it["id"] == w["id"])
        .unwrap_or_else(|| panic!("VR 条目必须出现在普通 /pool 列表里：{pool_v}"));
    assert_eq!(hit["sourceSpace"], "vr-garden", "{hit}");
    assert_eq!(hit["spaceLabel"], "来自 VR 空间", "{hit}");
    assert_eq!(hit["kind"], "fact", "读回来的 kind 也不能变：{hit}");
    assert_eq!(hit["workspace"], "通用", "{hit}");
    // 正文原样，不能被"加前缀"那种存法污染
    assert!(
        hit["body"].as_str().unwrap().starts_with("花园里那棵樱花树"),
        "正文不该被塞前缀：{hit}"
    );
}

// ═════════════════════ ② 普通写入 ⇒ 不带标签且形状不变 ═════════════════════

#[tokio::test]
async fn 普通写入不带标签且回执字段与改造前一致() {
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;

    let (code, w) = post_pool(
        &base,
        json!({
            "workspace": "通用",
            "kind": "pitfall",
            "body": "沙箱里 HTTPS 会被掐，别当网络坏",
        }),
    )
    .await;

    assert_eq!(code, 200, "{w}");
    // ⚠️ 这条是"老调用方不会炸"的硬判据：字段集合必须**恰好**是原来那 7 个。
    //    多出一个恒存在的 "sourceSpace": null 也算违约 —— 前端按 `in` 判断会误判。
    assert_eq!(
        keys_sorted(&w),
        vec!["authorId", "authorName", "heatPct", "id", "kind", "ok", "workspace"],
        "普通写入的回执字段集合必须与改造前逐字一致：{w}"
    );
    assert!(w.get("sourceSpace").is_none(), "普通写入不许出现 sourceSpace：{w}");
    assert!(w.get("spaceLabel").is_none(), "普通写入不许出现 spaceLabel：{w}");

    // 读回来也不该有标签
    let pool_v = get_json(format!("{base}/pool")).await;
    let hit = pool_v["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|it| it["id"] == w["id"])
        .expect("普通条目要在列表里");
    assert!(hit.get("sourceSpace").is_none(), "普通条目不该带来源标记：{hit}");
    // 老条目的字段集合也照旧（9 个）
    assert_eq!(
        keys_sorted(hit),
        vec![
            "authorId", "authorName", "body", "eventAt", "heatPct", "id", "kind", "mtime", "workspace"
        ],
        "普通条目的 /pool 字段集合必须与改造前一致：{hit}"
    );
}

#[tokio::test]
async fn 非法来源标记要_400_而不是静默丢标签() {
    // ⚠️ 静默降级成"没标记"会变成假成功：接口 ok 但标签没了，最难查。
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;

    let (code, w) = post_pool(
        &base,
        json!({
            "workspace": "通用",
            "kind": "fact",
            "body": "这条本来想打 VR 标签但字段拼错了",
            "sourceSpace": "vr_garden",
        }),
    )
    .await;
    assert_eq!(code, 400, "拼错的空间名必须 400：{w}");
    assert_eq!(w["ok"], false, "{w}");
    assert!(
        w["error"].as_str().unwrap().contains("vr-garden"),
        "错误文案要指出正确取值：{w}"
    );

    // 空串等于没传 ⇒ 走普通路径，不能报错（调用方可能把可选字段序列化成 ""）
    let (code, w) = post_pool(
        &base,
        json!({ "workspace": "通用", "kind": "fact", "body": "空串来源标记应当当没标记", "sourceSpace": "" }),
    )
    .await;
    assert_eq!(code, 200, "空串不该报错：{w}");
    assert!(w.get("sourceSpace").is_none(), "空串等于没标记：{w}");
}

// ═════════════════════ ③ 双向可读 ═════════════════════

#[tokio::test]
async fn 普通条目与vr条目双向可读且都不被隔离() {
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;

    let (_, vr) = post_pool(
        &base,
        json!({
            "workspace": "通用",
            "kind": "work",
            "body": "VR 花园这一轮把浇水壶的抓取手感调好了",
            "sourceSpace": "vr-garden",
        }),
    )
    .await;
    let (_, plain) = post_pool(
        &base,
        json!({
            "workspace": "通用",
            "kind": "work",
            "body": "控制台这一轮把端口递推算完了",
        }),
    )
    .await;

    // ── 方向 A：普通查询能查到 VR 条目（关键词 + 工作区筛）
    let searched = get_json(format!("{base}/pool?q=浇水壶")).await;
    let arr = searched["items"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "普通 pool_search 必须能搜到 VR 条目：{searched}");
    assert_eq!(arr[0]["id"], vr["id"]);
    assert_eq!(arr[0]["spaceLabel"], "来自 VR 空间", "搜到时要看得见标签：{searched}");

    // 按工作区筛也不该把它滤掉（它就在 通用 下，跟普通条目同一条路）
    let by_ws = get_json(format!("{base}/pool?workspace=通用")).await;
    let ids: Vec<i64> = by_ws["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|it| it["id"].as_i64())
        .collect();
    assert!(ids.contains(&vr["id"].as_i64().unwrap()), "工作区筛要含 VR 条目：{by_ws}");
    assert!(
        ids.contains(&plain["id"].as_i64().unwrap()),
        "工作区筛要含普通条目：{by_ws}"
    );

    // ── 方向 B：VR 会话也能读到普通条目（记忆库读取权限完全没变）
    let plain_body = "端口递推";
    let r = get_json(format!("{base}/pool?q={plain_body}")).await;
    let arr = r["items"].as_array().unwrap();
    assert_eq!(arr.len(), 1, "VR 侧读普通条目也必须照常：{r}");
    assert_eq!(arr[0]["id"], plain["id"]);

    // ── 单条读取（MCP 的 memory_get 走这条）也带标签
    let one = get_json(format!("{base}/get?id={}", vr["id"].as_i64().unwrap())).await;
    assert_eq!(one["id"], vr["id"], "{one}");
    assert_eq!(one["spaceLabel"], "来自 VR 空间", "memory_get 也要看得见标签：{one}");
    assert!(one["body"].as_str().unwrap().contains("浇水壶"), "{one}");

    // 普通条目单条读取不带标签
    let one_plain = get_json(format!("{base}/get?id={}", plain["id"].as_i64().unwrap())).await;
    assert!(
        one_plain.get("spaceLabel").is_none(),
        "普通条目的 /get 不该凭空多标签：{one_plain}"
    );

    // ── /recall（MCP 的 memory_search 走这条）
    let rec = get_json(format!("{base}/recall?q=浇水壶&domain=memory&topK=5")).await;
    let rec_items = rec["items"].as_array().unwrap();
    let hit = rec_items
        .iter()
        .find(|it| it["id"] == vr["id"])
        .unwrap_or_else(|| panic!("/recall 要能召回到 VR 条目：{rec}"));
    assert_eq!(hit["spaceLabel"], "来自 VR 空间", "memory_search 里要看得见标签：{hit}");

    // ⚠️ 竞争档不进向量池（库的既有规则），所以 /recall 的词面那一路必须把它捞回来；
    //    这里顺便确认向量路降级时也没有把结果吞掉。
    assert!(rec.get("vector").is_some(), "/recall 的 vector 状态格要照旧：{rec}");
}

#[tokio::test]
async fn memory_list_按类目也能看到来源标记() {
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;

    let (_, vr) = post_pool(
        &base,
        json!({
            "workspace": "通用",
            "kind": "fact",
            "body": "花园入口的传送门半径是 1.2 米",
            "sourceSpace": "vr-garden",
        }),
    )
    .await;
    let (_, plain) = post_pool(
        &base,
        json!({ "workspace": "通用", "kind": "fact", "body": "控制台默认端口是 8787" }),
    )
    .await;

    // 竞争档都在同一个「竞争档」类目下，一次 /list 全拿到
    let listed = get_json(format!("{base}/list?domain=memory&category={}", "竞争档")).await;
    let items = listed["items"].as_array().unwrap();
    let vr_row = items
        .iter()
        .find(|it| it["id"] == vr["id"])
        .unwrap_or_else(|| panic!("memory_list 要列出 VR 条目：{listed}"));
    assert_eq!(vr_row["spaceLabel"], "来自 VR 空间", "列表里要看得见标签：{vr_row}");
    let plain_row = items.iter().find(|it| it["id"] == plain["id"]).unwrap();
    assert!(
        plain_row.get("spaceLabel").is_none(),
        "普通条目在列表里不该多标签：{plain_row}"
    );
}

#[tokio::test]
async fn find_接口也要把来源标记带出来() {
    // ⚠️ `/find` 的 `hits` 是**显式挑字段**组装出来的（只要 id/title/head/tier/star/score...），
    //    上游查出来带了 `sourceSpace` 也会被静默丢掉。这条专门盯那个坑。
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;

    let (_, vr) = post_pool(
        &base,
        json!({
            "workspace": "通用",
            "kind": "fact",
            "body": "花园传送门的半径是一点二米",
            "sourceSpace": "vr-garden",
        }),
    )
    .await;

    let found = get_json(format!("{base}/find?q=传送门&k=5")).await;
    let hits = found["hits"].as_array().unwrap();
    let hit = hits
        .iter()
        .find(|h| h["id"] == vr["id"])
        .unwrap_or_else(|| panic!("/find 要能搜到 VR 条目：{found}"));
    assert_eq!(hit["sourceSpace"], "vr-garden", "/find 也要带来源空间：{hit}");
    assert_eq!(hit["spaceLabel"], "来自 VR 空间", "/find 也要带中文标签：{hit}");

    // 普通条目在 /find 里不该多字段
    let (_, plain) = post_pool(
        &base,
        json!({ "workspace": "通用", "kind": "fact", "body": "控制台默认端口是八七八七" }),
    )
    .await;
    let found2 = get_json(format!("{base}/find?q=端口&k=5")).await;
    let plain_hit = found2["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|h| h["id"] == plain["id"])
        .expect("普通条目也要能被 /find 找到");
    assert!(
        plain_hit.get("spaceLabel").is_none(),
        "普通条目在 /find 里不该凭空多标签：{plain_hit}"
    );
}

// ═════════════════════ ④ 老库兼容 ═════════════════════

/// 造一个**旧版** items 表：列跟改动前逐字一致，**没有 `source_space`**。
/// 顺便塞一条老 pool 行，模拟"迁移前就存在的数据"。
fn seed_legacy_db(path: &std::path::Path) {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        r#"
        CREATE TABLE items (
          id            INTEGER PRIMARY KEY AUTOINCREMENT,
          rel           TEXT NOT NULL UNIQUE,
          title         TEXT NOT NULL,
          category      TEXT NOT NULL,
          tag           TEXT,
          mtime         TEXT,
          aliases       TEXT,
          summary       TEXT,
          body          TEXT,
          keywords      TEXT,
          status        TEXT NOT NULL DEFAULT 'active',
          version       INTEGER NOT NULL DEFAULT 1,
          source        TEXT,
          summary_head  TEXT,
          verified_at   INTEGER,
          file_mtime    INTEGER,
          file_atime    INTEGER,
          file_path     TEXT,
          read_at       INTEGER,
          read_count    INTEGER DEFAULT 0,
          indexed_at    INTEGER NOT NULL,
          track         TEXT NOT NULL DEFAULT 'agent',
          scope         TEXT NOT NULL DEFAULT 'user-global',
          workspace_key TEXT,
          agent_key     TEXT NOT NULL DEFAULT '',
          domain        TEXT NOT NULL DEFAULT 'memory',
          importance    INTEGER NOT NULL DEFAULT 3,
          tier          TEXT NOT NULL DEFAULT 'dynamic',
          inject_kind   TEXT NOT NULL DEFAULT 'none',
          origin        TEXT,
          section       TEXT,
          pinned        INTEGER NOT NULL DEFAULT 0,
          event_kind    TEXT,
          event_at      INTEGER,
          author_id     TEXT,
          author_name   TEXT
        );
        CREATE TABLE heat (
          item_id INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
          stability REAL NOT NULL DEFAULT 0, difficulty REAL NOT NULL DEFAULT 0,
          last_review INTEGER, review_cnt INTEGER NOT NULL DEFAULT 0,
          hits INTEGER NOT NULL DEFAULT 0, seen_uptime_ms INTEGER,
          last_seen_session TEXT, last_seen_depth INTEGER, heat_pct REAL
        );
        INSERT INTO items (id, rel, title, category, tag, mtime, body, status, indexed_at,
                           workspace_key, domain, origin, event_kind, event_at,
                           author_id, author_name)
        VALUES (7, 'pool://通用/work/legacy','', '竞争档','常规','2026-12-01',
                '迁移前就存在的老条目：控制台端口 8787','active',1764547200000,
                '通用','memory','pool','work',1764547200000,'fish','蓝色大肥鱼');
        INSERT INTO heat (item_id, heat_pct, last_review) VALUES (7, 80.0, 1764547200000);
        "#,
    )
    .unwrap();
}

#[test]
fn 老库没有新列时打开能补列且老数据可读可写() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("mem.db");
    seed_legacy_db(&db_path);

    // 打开 → 触发迁移
    let db = open_sqlite(&db_path).expect("老库必须能打开（迁移失败会让整个服务起不来）");

    // ① 列补上了
    let has_col = pool::has_source_space(&db);
    assert!(has_col, "迁移必须补上 source_space 列");

    // ② 老行还在，值是 NULL（＝"没有来源标记"），正文没被动过
    let (body, space): (String, Option<String>) = db
        .query_row("SELECT body, source_space FROM items WHERE id = 7", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    assert!(body.contains("端口 8787"), "老数据正文被改了：{body}");
    assert_eq!(space, None, "老行的 source_space 应当是 NULL，不能凭空变成空串或 VR");

    // ③ 老行的读接口不带标签（与改造前一致）
    let listed = console_memory::listing::list_by_category(&db, "竞争档", 10);
    let old = listed.iter().find(|it| it["id"] == 7).unwrap();
    assert!(old.get("sourceSpace").is_none(), "老条目不该凭空带标记：{old}");

    // ④ 老库上照样能写普通条目（不带标记 ⇒ 列保持 NULL）
    let plain = pool::pool_write(
        &db, "通用", "work", "老库上新写的普通条目", "fish", false, Some("fish"), Some("蓝色大肥鱼"), None,
    );
    assert_eq!(plain["ok"], true, "{plain}");
    let (id, space): (i64, Option<String>) = db
        .query_row(
            "SELECT id, source_space FROM items WHERE id = ?",
            rusqlite::params![plain["id"].as_i64().unwrap()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(id, plain["id"].as_i64().unwrap());
    assert_eq!(space, None, "普通写入必须留 NULL，不能写空串");

    // ⑤ 老库上照样能写带标记的条目
    let vr = pool::pool_write(
        &db, "通用", "fact", "老库上新写的 VR 条目", "fish", false, Some("fish"), Some("蓝色大肥鱼"),
        Some(pool::SPACE_VR_GARDEN),
    );
    assert_eq!(vr["ok"], true, "{vr}");
    assert_eq!(vr["spaceLabel"], "来自 VR 空间", "{vr}");
    let space: Option<String> = db
        .query_row(
            "SELECT source_space FROM items WHERE id = ?",
            rusqlite::params![vr["id"].as_i64().unwrap()],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(space.as_deref(), Some("vr-garden"));

    // ⑥ 迁移完的库，/pool 那条读路径两条都拿得到
    let v = pool::pool_search(&db, None, None, None, 100, 24.0);
    let items = v["items"].as_array().unwrap();
    let vr_row = items.iter().find(|it| it["id"] == vr["id"]).unwrap();
    assert_eq!(vr_row["spaceLabel"], "来自 VR 空间", "{vr_row}");
    let old_row = items.iter().find(|it| it["id"] == 7).unwrap();
    assert!(old_row.get("sourceSpace").is_none(), "老条目在 /pool 里也不该有标记：{old_row}");
}

#[test]
fn 极简items表的库上读接口不会因为缺列而挂掉() {
    // ⚠️ 本仓库有若干"手搓极简 items 表"的测试库。读接口直接 SELECT source_space
    //    会让它们报 `no such column`，那是把一个可选功能做成硬依赖。
    //    这条就是钉住"缺列时退化成 NULL"的兜底。
    let tmp = TempDir::new().unwrap();
    let db = Connection::open(tmp.path().join("tiny.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE items (
            id INTEGER PRIMARY KEY, title TEXT, category TEXT DEFAULT '通用',
            mtime TEXT, status TEXT DEFAULT 'active', version INTEGER DEFAULT 1,
            author_id TEXT, author_name TEXT, indexed_at INTEGER DEFAULT 1,
            summary TEXT, summary_head TEXT
        );
        INSERT INTO items (id,title,category,summary) VALUES (1,'极简库的条目','通用','摘要');",
    )
    .unwrap();

    assert!(!pool::has_source_space(&db), "这个库确实没有新列");
    let listed = console_memory::listing::list_by_category(&db, "通用", 10);
    assert_eq!(listed.len(), 1, "缺列也要能列出条目：{listed:?}");
    assert!(listed[0].get("sourceSpace").is_none(), "缺列时视为没标记");
}

// ═════════════════════ 单元层面：pool_write 的契约细节 ═════════════════════

#[test]
fn dry_run_也回显来源标记但不落库() {
    let tmp = TempDir::new().unwrap();
    let db = open_sqlite(&tmp.path().join("t.db")).unwrap();

    let r = pool::pool_write(
        &db, "通用", "fact", "试跑一条 VR 条目", "fish", true, None, None, Some(pool::SPACE_VR_GARDEN),
    );
    assert_eq!(r["dryRun"], true, "{r}");
    assert_eq!(r["spaceLabel"], "来自 VR 空间", "dryRun 要如实回显：{r}");

    let n: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "dryRun 不能落库");

    // 不带标记的 dryRun 回执字段与原来一致
    let r = pool::pool_write(&db, "通用", "fact", "试跑一条普通条目", "fish", true, None, None, None);
    assert_eq!(
        keys_sorted(&r),
        vec!["authorId", "authorName", "body", "dryRun", "kind", "ok", "workspace"],
        "普通 dryRun 的回执字段集合必须与改造前一致：{r}"
    );
}

#[test]
fn 极简items表的库上写带标记的条目要如实报错不静默降级() {
    // ⚠️ 没有 source_space 列的库上硬写带标记的条目，SQLite 只会回
    //    `no such column: source_space`。调用方看到数据库报错会往 SQL 上查，
    //    其实该做的事是"用新版 open_sqlite 打开一次完成迁移"。
    //    这里要的是那句能指方向的文案，而不是静默把标签丢掉。
    let tmp = TempDir::new().unwrap();
    let db = Connection::open(tmp.path().join("tiny.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE items (
            id INTEGER PRIMARY KEY, rel TEXT UNIQUE, title TEXT NOT NULL,
            category TEXT NOT NULL, tag TEXT, mtime TEXT, body TEXT,
            status TEXT DEFAULT 'active', version INTEGER DEFAULT 1,
            indexed_at INTEGER NOT NULL, summary_head TEXT, origin TEXT,
            event_kind TEXT, event_at INTEGER, workspace_key TEXT,
            scope TEXT, source TEXT, track TEXT, domain TEXT, importance INTEGER,
            tier TEXT, inject_kind TEXT, author_id TEXT, author_name TEXT
        );
        CREATE TABLE heat (item_id INTEGER PRIMARY KEY, stability REAL, difficulty REAL,
                           heat_pct REAL, last_review INTEGER, review_cnt INTEGER, hits INTEGER);
        CREATE TABLE categories (seq INTEGER PRIMARY KEY, name TEXT UNIQUE,
                                 description TEXT, created_at INTEGER);",
    )
    .unwrap();

    let r = pool::pool_write(
        &db, "通用", "fact", "这库还没迁移就想打 VR 标签", "fish", false, None, None,
        Some(pool::SPACE_VR_GARDEN),
    );
    assert_eq!(r["ok"], false, "缺列时要报错而不是静默丢标签：{r}");
    assert!(
        r["error"].as_str().unwrap().contains("source_space"),
        "文案要指出缺的是哪一列：{r}"
    );
    let n: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "校验失败不能落半条数据");

    // 同一张没迁移的表上，**普通写入照旧能成功**（老调用方不受影响）
    let ok = pool::pool_write(
        &db, "通用", "fact", "普通写入在没迁移的库上也要能用", "fish", false, None, None, None,
    );
    assert_eq!(ok["ok"], true, "普通写入不该被这条新闸拦住：{ok}");
}

#[test]
fn 认不出的来源空间在函数层也不静默放过() {
    let tmp = TempDir::new().unwrap();
    let db = open_sqlite(&tmp.path().join("t.db")).unwrap();
    let r = pool::pool_write(&db, "通用", "fact", "空间名瞎写", "fish", false, None, None, Some("火星基地"));
    assert_eq!(r["ok"], false, "{r}");
    let n: i64 = db.query_row("SELECT COUNT(*) FROM items", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "校验失败不能落半条数据");
}
