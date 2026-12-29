//! `/heat` `/forgetting` `/multi` `/embed/backfill` `/reload` 的**端到端**验收。
//!
//! 为什么必须有这一层（不能只有单元测试）：
//!    单元测试验的是函数；而这几条的契约有一大半在**路由层**——
//!    状态码（`/forgetting` 的 404、`/heat` 的 500、`/multi` 的 400）、
//!    **错误文案**（`没有这条` / `query 必填` / `datatype mismatch`）、
//!    以及"GET 与 POST 哪个方法才对"。这些只有真发一次 HTTP 才证明得了。
//!
//! ⚠️ 用临时目录 + 自己造库，**绝不碰** `D:\统一控制台\data\`。
//!    正本字段名的判据全部来自 `backend/memory/service/index.mjs` 与 `lib/*.mjs`。

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use rusqlite::Connection;
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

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

/// 往主库里直接塞数据（绕过接口，模拟"库里有历史"）
fn seed(paths: &MemoryPaths) {
    let conn = Connection::open(paths.main_db()).unwrap();
    let now = chrono::Local::now().timestamp_millis();
    conn.execute(
        "INSERT INTO categories (seq, name) VALUES (7, '坑')",
        [],
    )
    .unwrap();
    // 一条「读过、有稳定性」的
    conn.execute(
        "INSERT INTO items (id, rel, title, category, summary, summary_head, body, aliases,
            status, domain, indexed_at, read_count, read_at, verified_at, origin, inject_kind)
         VALUES (1, 'mem://坑/沙箱报错', '沙箱 HTTPS 失败', '坑', '沙箱里 HTTPS 走不通，换 Node 验', '沙箱里 HTTPS 走不通',
                 '正文：schannel 被掐。`schannel` 是这个坑的关键词。', '[\"沙箱TLS\"]',
                 'active', 'memory', ?1, 5, ?1, ?2, NULL, 'none')",
        rusqlite::params![now, now],
    )
    .unwrap();
    // 一条「没读过」的
    conn.execute(
        "INSERT INTO items (id, rel, title, category, summary, body, aliases, status, domain, indexed_at)
         VALUES (2, 'mem://坑/另一条', '另一条记忆', '坑', '另一个未验证的结论', '不相关正文', '[]', 'active', 'memory', ?1)",
        rusqlite::params![now],
    )
    .unwrap();
    // 一条竞争档（**必须哪都进不去**）
    conn.execute(
        "INSERT INTO items (id, rel, title, category, summary, body, aliases, status, domain,
            indexed_at, origin, event_kind)
         VALUES (3, 'mem://池子/x', '沙箱 HTTPS 池子条目', '池子', '池子摘要', '池子正文',
                 '[]', 'active', 'memory', ?1, 'pool', 'task')",
        rusqlite::params![now],
    )
    .unwrap();
    // heat：1 有稳定性，2 没有
    conn.execute(
        "INSERT INTO heat (item_id, stability, difficulty, last_review, review_cnt, hits)
         VALUES (1, 2.31, 5.0, ?1, 4, 4)",
        rusqlite::params![now - 10 * 86_400_000i64],
    )
    .unwrap();
    conn.execute("INSERT INTO heat (item_id) VALUES (2)", []).unwrap();
}

// ───────────────────────── /heat ─────────────────────────

#[tokio::test]
async fn heat_字段与正本一致() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();

    let r: Value = c
        .get(format!("{base}/heat"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(r["ok"], true, "缺 ok:true");
    // stats 五个字段（`heat.mjs:heatStats`）
    let st = &r["stats"];
    assert_eq!(st["total"], 2, "stats.total 不对：{st}");
    assert_eq!(st["touched"], 1, "touched 只数 review_cnt>0 的");
    assert_eq!(st["untouched"], 1);
    assert_eq!(st["maxStability"], 2.31, "maxStability 要保留两位");
    assert!(st.get("avgStability").is_some(), "缺 avgStability");

    // ranking 的**两个维度**都要在，且是两个独立字段
    let rank = r["ranking"].as_array().unwrap();
    assert_eq!(rank.len(), 2, "归档/池子不该进排行：{rank:?}");
    let first = &rank[0];
    assert_eq!(first["id"], 1, "按 read_count 降序，第 1 条应当是 id=1");
    assert_eq!(first["readTimes"], 4, "readTimes 是 review_cnt");
    assert_eq!(first["readCount"], 5, "readCount 是 items.read_count（不是同一个数）");
    assert_eq!(first["stability"], 2.31);
    // strength 是 READ_SCALE 放大后的分；recallNow 用原始 stability
    assert!(first["strength"].as_f64().unwrap() > 0.0);
    assert!(first["recallNow"].as_f64().unwrap() > 0.0);
    assert!(first["lastRead"].as_str().unwrap().contains('/'), "lastRead 是 zh-CN 斜杠格式");
    // 没 stability 的那条：recallNow 必须是 null（不是 0）
    let second = rank.iter().find(|x| x["id"] == 2).unwrap();
    assert_eq!(second["recallNow"], Value::Null, "没稳定性时 recallNow 应当是 null");
    assert_eq!(second["strength"], 0);

    // explanation 三个键
    let ex = &r["explanation"];
    assert!(ex.get("读过几次").is_some(), "explanation 的键名是中文");
    assert!(ex.get("记忆强度").is_some());
    assert!(ex.get("还记得概率").is_some());
}

#[tokio::test]
async fn heat_参数错了要_500_而不是静默取一页() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();

    // `?limit=abc` ⇒ Number() 是 NaN ⇒ SQLite datatype mismatch ⇒ 正本 500
    let r = c.get(format!("{base}/heat?limit=abc")).send().await.unwrap();
    assert_eq!(r.status(), 500, "NaN 的 limit 必须是 500（静默返回一页最难发现）");
    let b: Value = r.json().await.unwrap();
    assert_eq!(b["error"], "datatype mismatch", "错误文案要照抄：{b}");

    // 对照：正常 limit 是 200
    let ok = c.get(format!("{base}/heat?limit=1")).send().await.unwrap();
    assert_eq!(ok.status(), 200);
    let ob: Value = ok.json().await.unwrap();
    assert_eq!(ob["ranking"].as_array().unwrap().len(), 1, "limit=1 只该回 1 条");
}

// ───────────────────────── /forgetting ─────────────────────────

#[tokio::test]
async fn forgetting_单条与全库两种形态() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();

    // 单条
    let one: Value = c
        .get(format!("{base}/forgetting?id=1"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(one["ok"], true);
    assert_eq!(one["readCount"], 5, "readCount 取自 items.read_count");
    assert_eq!(one["item"]["id"], 1);
    assert_eq!(one["item"]["title"], "沙箱 HTTPS 失败");
    let curve = &one["curve"];
    assert_eq!(curve["known"], true);
    assert_eq!(curve["stabilityDays"], 2.31);
    // 默认预测 1/7/30/90/180 五个点
    let fut = curve["future"].as_array().unwrap();
    assert_eq!(fut.len(), 5, "默认 days 是 1,7,30,90,180");
    assert_eq!(fut[0]["afterDays"], 1);
    assert_eq!(fut[4]["afterDays"], 180);
    // 半衰期与 Node 实算一致（2.31 天 ⇒ 208.7 天）
    assert!((curve["halfLifeDays"].as_f64().unwrap() - 208.7).abs() < 1.5);
    assert!(curve.get("note").is_some());

    // ⚠️ 曲线里**没有** READ_SCALE 放大：stabilityDays 就是库里的原始值
    assert_eq!(curve["stabilityDays"], 2.31, "曲线里的稳定性被放大了");

    // 没读过的那条：known:false，且不给 stabilityDays
    let two: Value = c
        .get(format!("{base}/forgetting?id=2"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(two["curve"]["known"], false);
    assert!(two["curve"].get("stabilityDays").is_none(), "known:false 不该有稳定性");

    // 不存在 ⇒ 404 `没有这条`
    let miss = c.get(format!("{base}/forgetting?id=99999")).send().await.unwrap();
    assert_eq!(miss.status(), 404);
    let mb: Value = miss.json().await.unwrap();
    assert_eq!(mb["error"], "没有这条", "404 文案要照抄：{mb}");

    // 全库：只列有稳定性的（id=1 那条），按 last_review 升序
    let all: Value = c
        .get(format!("{base}/forgetting"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(all["ok"], true);
    assert_eq!(all["count"], 1, "没被读过的不该出现在全库列表：{all}");
    let items = all["items"].as_array().unwrap();
    assert_eq!(items[0]["id"], 1);
    assert_eq!(items[0]["title"], "沙箱 HTTPS 失败");
    assert_eq!(items[0]["readCount"], 5);
    assert!(items[0].get("known").is_some(), "全库那条要把曲线摊平在同一层");
    assert!(all["note"].as_str().unwrap().contains("最快忘记"));
}

#[tokio::test]
async fn forgetting_days_参数可覆盖() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();
    let r: Value = c
        .get(format!("{base}/forgetting?id=1&days=3,6"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fut = r["curve"]["future"].as_array().unwrap();
    assert_eq!(fut.len(), 2, "days 覆盖没生效");
    assert_eq!(fut[0]["afterDays"], 3);
    assert_eq!(fut[1]["afterDays"], 6);

    // ⚠️ `filter(n => n > 0)`：0 和负数被滤掉（NaN 也顺带滤掉）
    let r2: Value = c
        .get(format!("{base}/forgetting?id=1&days=0,-5,7"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let f2 = r2["curve"]["future"].as_array().unwrap();
    assert_eq!(f2.len(), 1, "0 与负数应当被滤掉：{f2:?}");
    assert_eq!(f2[0]["afterDays"], 7);
}

// ───────────────────────── /multi ─────────────────────────

#[tokio::test]
async fn multi_四组都在且不给正文() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();

    let r: Value = c
        .get(format!("{base}/multi?q=沙箱"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(r["query"], "沙箱");
    assert_eq!(r["domain"], "memory", "默认只查记忆域");
    assert!(r.get("tookMs").is_some(), "缺 tookMs");
    // 四组齐
    for k in ["related", "diverse", "recent", "sameCategory"] {
        assert!(r.get(k).is_some(), "缺 {k} 这一组");
    }
    // 每组的条目只有这几个字段（**没有 body**）
    let rel = r["related"].as_array().unwrap();
    assert!(!rel.is_empty(), "q=沙箱 应当命中标题里带沙箱的那条：{r:?}");
    let it = &rel[0];
    for k in ["id", "catSeq", "category", "title", "head", "stale", "staleAgeDays"] {
        assert!(it.get(k).is_some(), "brief 缺字段 {k}：{it}");
    }
    assert!(it.get("body").is_none(), "第一层绝不能给正文");
    assert_eq!(it["catSeq"], 7, "catSeq 来自 categories.seq");
    // 这条核过（verified_at=now）⇒ stale=false 且 ageDays=0
    assert_eq!(it["stale"], false, "刚核过的不该标陈旧");
    assert_eq!(it["staleAgeDays"], 0);

    // ⚠️ 竞争档该不该出现，**四组不一样** —— 判据要照正本逐组写：
    //
    //   正本 `lib/multi.mjs`：
    //     · related（向量路）  → 走 `loadVectors`，那里 `origin='pool'` 被掐掉 ⇒ 不该出现
    //     · diverse / sameCategory → 同样的向量来源 ⇒ 不该出现
    //     · **recent → 不过滤 pool**（`:66-69` 只写 `status != 'archived'` 和 domain）
    //       「最近动过」本来就该包含池子里的东西：它们在竞争档里也是被写过的。
    //
    //   第一版这里四组一律不许出现 id=3，于是把"recent 含池子条目"这个**正确行为**
    //   判成了 bug（实测 [3,2,1] 被打红）。改的是判据，不是实现。
    for group in ["related", "diverse"] {
        let ids: Vec<i64> = r[group]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|x| x["id"].as_i64())
            .collect();
        assert!(!ids.contains(&3), "{group} 里混进了竞争档 id=3：{ids:?}");
    }
    // recent 允许含池子条目（正本就这么写的），所以这里**不给它加 pool 判据**。
    // ⚠️ 别为了"让判据更严"而编一条 archived 数据进来 —— 这套 fixture 里没有，
    //    拿不存在的 id 断言是假判据（永远为真，什么也证明不了）。
    let _recent_ids: Vec<i64> = r["recent"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["id"].as_i64())
        .collect();
    let same_ids: Vec<i64> = r["sameCategory"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|x| x["id"].as_i64())
        .collect();
    assert!(!same_ids.contains(&3), "sameCategory 里混进了竞争档：{same_ids:?}");

    assert!(r["note"].as_str().unwrap().contains("/card?id="));
}

#[tokio::test]
async fn multi_缺_query_是_400_且文案照抄() {
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;
    let c = reqwest::Client::new();

    let r = c.get(format!("{base}/multi")).send().await.unwrap();
    assert_eq!(r.status(), 400, "没给 query 应当 400");
    let b: Value = r.json().await.unwrap();
    // ⚠️ 这个 400 的 body **只有 error**，没有 ok:false —— 跟别的接口不一样
    assert_eq!(b["error"], "query 必填");
    assert!(b.get("ok").is_none(), "这条 400 的 body 不带 ok 字段（正本如此）：{b}");

    // POST 也支持，而且 body 优先
    let r2: Value = c
        .post(format!("{base}/multi"))
        .json(&json!({"query": "沙箱", "perGroup": 1}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["query"], "沙箱");
    assert!(r2["related"].as_array().unwrap().len() <= 1, "perGroup=1 生效");
}

#[tokio::test]
async fn multi_perGroup_NaN_要_500() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();
    let r = c.get(format!("{base}/multi?q=沙箱&perGroup=abc")).send().await.unwrap();
    assert_eq!(r.status(), 500, "NaN 的 perGroup 应当 500（不是静默用默认值）");
    let b: Value = r.json().await.unwrap();
    assert_eq!(b["error"], "datatype mismatch");
    // 对照：perGroup 上限 20
    let ok: Value = c
        .get(format!("{base}/multi?q=沙箱&perGroup=99"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(ok["related"].as_array().unwrap().len() <= 20);
}

#[tokio::test]
async fn multi_域分离() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    // 交接库里放一条同名的（域隔离的判据：默认查不到它）
    {
        let ho = Connection::open(paths.handover_db()).unwrap();
        let now = chrono::Local::now().timestamp_millis();
        ho.execute(
            "INSERT INTO items (id, rel, title, category, summary, body, aliases, status, domain, indexed_at)
             VALUES (1000001, 'mem://交接/沙箱交接', '沙箱交接记录', '交接\\\\ws', '交接摘要', '交接正文', '[]', 'active', 'handover', ?1)",
            rusqlite::params![now],
        )
        .unwrap();
    }
    let c = reqwest::Client::new();
    // 默认 memory：recall 里不该有交接那条
    let r: Value = c.get(format!("{base}/multi?q=沙箱")).send().await.unwrap().json().await.unwrap();
    let ids: Vec<i64> = r["related"].as_array().unwrap().iter().filter_map(|x| x["id"].as_i64()).collect();
    assert!(!ids.contains(&1000001), "默认域是 memory，交接条目不该进：{ids:?}");

    // domain=handover 时应当能查到它
    let r2: Value = c
        .get(format!("{base}/multi?q=沙箱&domain=handover"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["domain"], "handover");
}

// ───────────────────────── /embed/backfill ─────────────────────────

#[tokio::test]
async fn embed_backfill_干跑报候选且一条不写() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();

    let r: Value = c
        .post(format!("{base}/embed/backfill"))
        .json(&json!({"dryRun": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();

    assert_eq!(r["ok"], true);
    assert_eq!(r["dryRun"], true);
    assert_eq!(r["domain"], "memory");
    // 候选＝active 且非 always、非 pool ⇒ id 1 与 2
    assert_eq!(r["candidates"], 2, "候选数不对：{r}");
    assert_eq!(r["planned"], 2);
    assert!(r["chars"].as_i64().unwrap() > 0, "chars 应当是索引文本总长");
    assert_eq!(r["skippedAlways"], 0);
    assert_eq!(r["skippedPool"], 1, "池子那条要被记成跳过");
    assert_eq!(r["done"], 0, "干跑不该算任何一条");
    assert_eq!(r["ids"].as_array().unwrap().len(), 0);
    assert!(r.get("remaining").is_none(), "干跑提前返回，不带 remaining（正本如此）");

    // 一条向量都没落
    let n: i64 = {
        let d = Connection::open(paths.main_db()).unwrap();
        d.query_row("SELECT COUNT(*) FROM vectors", [], |x| x.get(0)).unwrap()
    };
    assert_eq!(n, 0, "dryRun 写库了");
}

#[tokio::test]
async fn embed_backfill_只认_POST() {
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;
    let c = reqwest::Client::new();
    // ⚠️ 正本只认 POST；GET 掉到末尾那条 `404 {error:'not found', path}`。
    //    **不是 405** —— 正本是"先判 path、再判 method"的 if 链，
    //    方法不对并不会停在"方法不允许"上。放开 GET 则会让"误点一个链接"
    //    变成一次全库重算。
    let r = c.get(format!("{base}/embed/backfill")).send().await.unwrap();
    assert_eq!(r.status(), 404, "GET 不该被接受");
    let b: Value = r.json().await.unwrap();
    assert_eq!(b["error"], "not found", "404 文案要照抄：{b}");
    assert_eq!(b["path"], "/embed/backfill", "404 要带 path：{b}");
    assert!(b.get("ok").is_none(), "这条 404 的 body 不带 ok（正本如此）：{b}");
}

#[tokio::test]
async fn embed_backfill_按域选库不静默得零() {
    // ⚠️ 正本 2026-11-19 那次翻车：一律传主库连接，于是 domain=handover
    //    变成"在主库里找交接"，恒 0 条且回执 {ok:true, candidates:0}，
    //    看着像"都已经算过了"。这条测试就是钉死它。
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    {
        let ho = Connection::open(paths.handover_db()).unwrap();
        let now = chrono::Local::now().timestamp_millis();
        ho.execute(
            "INSERT INTO items (id, rel, title, category, summary, body, aliases, status, domain, indexed_at)
             VALUES (1000002, 'mem://交接/x', '交接一条', '交接\\\\ws', '摘要', '正文', '[]', 'active', 'handover', ?1)",
            rusqlite::params![now],
        )
        .unwrap();
    }
    let c = reqwest::Client::new();
    let r: Value = c
        .post(format!("{base}/embed/backfill"))
        .json(&json!({"domain": "handover", "dryRun": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["domain"], "handover");
    assert_eq!(r["candidates"], 1, "交接域应当在**交接库**里找到 1 条（选错库就会是 0）：{r}");
}

#[tokio::test]
async fn embed_backfill_开关只认严格_true() {
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();

    // 字符串 "true" 不算开 ⇒ 池子仍然被跳过
    let r: Value = c
        .post(format!("{base}/embed/backfill"))
        .json(&json!({"dryRun": true, "includePool": "true"}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r["candidates"], 2, "字符串 \"true\" 不该打开 includePool：{r}");
    assert_eq!(r["skippedPool"], 1);

    // 真布尔才开
    let r2: Value = c
        .post(format!("{base}/embed/backfill"))
        .json(&json!({"dryRun": true, "includePool": true}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(r2["candidates"], 3, "includePool:true 应当把池子那条带上");
    assert_eq!(r2["skippedPool"], 0);
}

// ───────────────────────── /reload ─────────────────────────

#[tokio::test]
async fn reload_只认_POST_且文案照抄() {
    let tmp = TempDir::new().unwrap();
    let (base, _paths) = spawn(&tmp).await;
    let c = reqwest::Client::new();

    let r = c.post(format!("{base}/reload")).send().await.unwrap();
    assert_eq!(r.status(), 200);
    let b: Value = r.json().await.unwrap();
    assert_eq!(b["ok"], true);
    assert_eq!(b["msg"], "缓存已清，下次检索重建", "文案改了前端就认不出来");

    // GET 不接受（正本 `req.method === 'POST'`）
    let g = c.get(format!("{base}/reload")).send().await.unwrap();
    assert_eq!(g.status(), 404, "GET /reload 不该被接受");
}

// ───────────────────────── 交叉：五条路由都在 ─────────────────────────

#[tokio::test]
async fn 五条路由都注册上了() {
    // 判据：每条都返回**不是 axum 默认 404** 的东西。
    // axum 的默认 404 是空 body；而这五条要么 200 要么带 JSON 错误。
    let tmp = TempDir::new().unwrap();
    let (base, paths) = spawn(&tmp).await;
    seed(&paths);
    let c = reqwest::Client::new();
    for (method, path) in [
        ("GET", "/heat"),
        ("GET", "/forgetting"),
        ("GET", "/multi?q=沙箱"),
        ("POST", "/embed/backfill"),
        ("POST", "/reload"),
    ] {
        let resp = if method == "GET" {
            c.get(format!("{base}{path}")).send().await.unwrap()
        } else if path=="/reload" {
            // /reload has no JSON request contract; use exactly its dedicated route test.
            c.post(format!("{base}{path}")).send().await.unwrap()
        } else {
            c.post(format!("{base}{path}")).json(&json!({"dryRun": true,"force":false})).send().await.unwrap()
        };
        let status=resp.status();
        let body = resp.text().await.unwrap();
        assert!(!status.is_server_error(),"{method} {path}: {status}");
        assert!(!body.is_empty(), "{method} {path} 回了空 body（多半是没注册上）");
        // 解析不出来也算失败：这五条都回 JSON
        serde_json::from_str::<Value>(&body)
            .unwrap_or_else(|e| panic!("{method} {path} 回的不是 JSON（{e}）：{body}"));
    }
}
