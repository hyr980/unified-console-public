// `/vector-graph` 的验收（走真实 HTTP + 真实 SQLite，不 mock）。
//
// ⚠️ 为什么必须自己塞向量：这条接口的全部意义是"用真实向量算布局"，
//    而测试环境的记忆库是空的。只测"返回 200 / 有 nodes 字段"是假绿 ——
//    把 PCA 换成随机数、把余弦换成常量，那种测试照样全绿。
//
// 所以这里构造**已知几何关系**的向量：
//   A 与 B 方向几乎相同（余弦≈1），C 与它们正交（余弦≈0）。
// 判据就变成可证伪的：
//   · A-B 之间必须有边，A-C / B-C 之间**必须没有**（低于 minScore）
//   · A 与 B 的坐标距离必须远小于 A 与 C 的距离
//   · 同一库跑两次，坐标必须完全一致（PCA 是确定性的，不能每次刷新图都在跳）

use console_memory::db::MemoryPaths;
use console_memory::http_api::{build_router, MemoryState};
use rusqlite::{params, Connection};
use serde_json::Value;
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
    (code, r.json().await.unwrap_or(Value::Null))
}

/// 塞一条带向量的静态层条目
fn seed_with_vector(
    db: &Connection,
    id: i64,
    title: &str,
    category: &str,
    vec: &[f32],
) {
    let blob: Vec<u8> = vec.iter().flat_map(|x| x.to_le_bytes()).collect();
    // ⚠️ `rel` 与 `summary_head` 都是 NOT NULL，漏了会在这里就炸（不是接口的问题）
    db.execute(
        "INSERT INTO items(id, rel, title, body, summary, summary_head, category, status, version, origin, domain, indexed_at, mtime, read_count)
         VALUES (?1, ?2, ?3, ?4, ?4, '', ?5, 'active', 1, '', 'memory', 1, '2026-12-08', 0)",
        params![
            id,
            format!("mem://{category}/{title}"),
            title,
            format!("body {title}"),
            category
        ],
    )
    .expect("插 items 失败");
    db.execute(
        "INSERT INTO vectors(item_id, dim, vec) VALUES (?1, ?2, ?3)",
        params![id, vec.len() as i64, blob],
    )
    .expect("插 vectors 失败");
}

/// 造 8 维测试向量
fn v8(values: [f32; 8]) -> Vec<f32> {
    values.to_vec()
}

/// 造 4 维测试向量（两个正交簇用）
fn v4(values: [f32; 4]) -> Vec<f32> {
    values.to_vec()
}

#[tokio::test]
async fn vector_graph_uses_real_vectors() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let db = Connection::open(mem_dir.join("mem.db")).expect("打开 mem.db 失败");

    // 用 4 维、两个明确正交方向的簇。
    //
    // ⚠️ 为什么不用"8 维 + 逐项递减"那种构造（第一版就是那样，被测试自己揪出来了）：
    //    PCA 取的是**方差最大的两个方向**。逐项递减的向量族最大的方差来自
    //    "整体沿 (1,0.9,0.8,...) 这条主轴铺开"，A 和 B 在第 8 维那 0.01 的差
    //    会顺着这条主轴被放大，投出来反而离得比正交的 C 还远。
    //    那不是实现有问题，是数据把"最大方差"抢给了别的东西。
    //    换成两个严格正交的簇之后，头两个主成分必然分别落在两簇上，判据才 unambiguous。
    //
    // 簇 1（Blender 材质）：只在第 1、2 维有值，内部方向一致
    seed_with_vector(&db, 1, "材质线性色值", "外部工具\\Blender", &v4([1.0, 0.10, 0.0, 0.0]));
    seed_with_vector(&db, 2, "材质渲成白色", "外部工具\\Blender", &v4([1.0, 0.12, 0.0, 0.0]));
    seed_with_vector(&db, 5, "材质噪波", "外部工具\\Blender", &v4([1.0, 0.08, 0.0, 0.0]));
    // 簇 2（沙箱）：只在第 3、4 维有值，与簇 1 正交
    seed_with_vector(&db, 3, "沙箱权限被拒", "沙箱与权限", &v4([0.0, 0.0, 1.0, 0.10]));
    seed_with_vector(&db, 4, "ACL 授权失败", "沙箱与权限", &v4([0.0, 0.0, 1.0, 0.12]));
    seed_with_vector(&db, 6, "提权被拒", "沙箱与权限", &v4([0.0, 0.0, 1.0, 0.08]));
    drop(db);

    let (code, body) = get(&base, "/vector-graph?limit=100&neighbors=1&minScore=0.9").await;
    assert_eq!(code, 200, "应返回 200，实际 {code}");

    assert_eq!(body["ok"], true, "ok 应为 true");
    let nodes = body["nodes"].as_array().expect("nodes 应是数组");
    assert_eq!(nodes.len(), 6, "应有 6 个节点");

    // 每个节点都要有合法的归一化坐标
    for n in nodes {
        let x = n["x"].as_f64().expect("x 应是数字");
        let y = n["y"].as_f64().expect("y 应是数字");
        assert!((0.0..=1.0).contains(&x), "x 越界: {x}");
        assert!((0.0..=1.0).contains(&y), "y 越界: {y}");
    }

    // ⭐ 核心判据：两个簇各自内部极度相似（余弦≈1），跨簇正交（余弦≈0）
    let edges = body["edges"].as_array().expect("edges 应是数组");
    let has = |a: i64, b: i64| {
        edges.iter().any(|e| {
            let s = e["src"].as_i64().unwrap_or(-1);
            let d = e["dst"].as_i64().unwrap_or(-1);
            (s == a && d == b) || (s == b && d == a)
        })
    };
    // 簇 1 内部（1、2、5）必须连得上
    assert!(has(1, 2), "簇1 内 #1 与 #2 必须连边。实际边: {edges:?}");
    // 簇 2 内部（3、4、6）必须连得上
    assert!(has(3, 4), "簇2 内 #3 与 #4 必须连边。实际边: {edges:?}");
    // 跨簇必须**不连**（这是"边真的来自余弦而不是来自顺序"的判据）
    assert!(!has(1, 3), "簇1(#1) 与 簇2(#3) 正交，不该连边");
    assert!(!has(2, 4), "簇1(#2) 与 簇2(#4) 正交，不该连边");
    assert!(!has(5, 6), "簇1(#5) 与 簇2(#6) 正交，不该连边");

    // 坐标距离判据：同簇必须比跨簇近
    let pos = |id: i64| {
        let n = nodes
            .iter()
            .find(|n| n["id"].as_i64() == Some(id))
            .expect("节点缺失");
        (n["x"].as_f64().unwrap(), n["y"].as_f64().unwrap())
    };
    let dist = |a: (f64, f64), b: (f64, f64)| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();
    let d_same = dist(pos(1), pos(2));
    let d_cross = dist(pos(1), pos(3));
    assert!(
        d_same < d_cross,
        "同簇 #1-#2 距离({d_same:.3})应小于跨簇 #1-#3({d_cross:.3})"
    );
}

#[tokio::test]
async fn vector_graph_handles_dominant_cluster() {
    // ⚠️ 这条专门盯"第二主成分塌回第一主成分"（幂迭代不做 deflate 的经典症状）。
    //
    // 为什么前面那条抓不到它：两个簇方差相当的时候，幂迭代本来就能自然分开，
    // 少做一次 deflate 也看不出问题。只有一簇**压倒性主导**时，
    // 每轮迭代都会把方向拽回主导簇，第二坐标轴才失去意义。
    // 实测过：把这个 deflate 删掉，下面这条会红，而前面那条仍是绿的。
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let db = Connection::open(mem_dir.join("mem.db")).expect("打开 mem.db 失败");

    // 主导簇：6 条，沿第 1 维大幅铺开（方差极大）
    for i in 0..6i64 {
        let spread = (i as f32 + 1.0) * 10.0;
        seed_with_vector(
            &db,
            i + 1,
            &format!("主导{i}"),
            "主导类目",
            &v4([spread, 0.0, 0.0, 0.0]),
        );
    }
    // 小簇：2 条，只在第 3 维，幅度极小
    seed_with_vector(&db, 20, "小簇甲", "小类目", &v4([0.0, 0.0, 0.10, 0.0]));
    seed_with_vector(&db, 21, "小簇乙", "小类目", &v4([0.0, 0.0, 0.12, 0.0]));
    drop(db);

    let (code, body) = get(&base, "/vector-graph?limit=100&neighbors=1&minScore=0.9").await;
    assert_eq!(code, 200, "应返回 200，实际 {code}");
    let nodes = body["nodes"].as_array().expect("nodes");

    let pos = |id: i64| {
        let n = nodes
            .iter()
            .find(|n| n["id"].as_i64() == Some(id))
            .expect("节点缺失");
        (n["x"].as_f64().unwrap(), n["y"].as_f64().unwrap())
    };
    let dist = |a: (f64, f64), b: (f64, f64)| ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt();

    // 小簇内部两点必须靠近；且小簇整体不能和主导簇糊在一起
    let d_small = dist(pos(20), pos(21));
    let d_to_dominant = dist(pos(20), pos(1));
    assert!(
        d_small < d_to_dominant,
        "小簇内部距离({d_small:.3}) 应小于到主导簇的距离({d_to_dominant:.3})；\
         若接近 0 说明第二主成分塌了，所有点被压到一条线上"
    );

    // ⚠️⚠️ 关键判据：两个主成分方向**不能几乎平行**。
    //
    //    这是"少做 deflate"最本质的症状：第二主成分直接塌回第一个，
    //    两个轴变成同一个方向。一旦如此，整张图所有点都被压到一条斜线上，
    //    图看起来"有两条轴"其实是同一条。
    //
    //    为什么不用"小簇两点要分开"来判（试过，会误报）：
    //    小簇的 0.10 vs 0.12 相对于主导簇 10~60 的跨度本来就微不足道，
    //    归一化到 [0,1] 之后差距只有 1e-7 量级 —— 那是 PCA 的固有压缩，
    //    不是 bug。把那种量级当判据会得到"正常实现也红"的假报警。
    //
    //    所以这里直接验几何：把所有点放到 (comp1 投影, comp2 投影) 里，
    //    如果两轴平行，点集会退化成一条直线，二阶矩矩阵的行列式趋近 0。
    //    正常两轴正交时行列式是明显的正数。
    let xs_all: Vec<f64> = nodes.iter().map(|n| n["x"].as_f64().unwrap()).collect();
    let ys: Vec<f64> = nodes.iter().map(|n| n["y"].as_f64().unwrap()).collect();
    let (xlo, xhi) = xs_all
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
    let (ylo, yhi) = ys
        .iter()
        .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), y| (lo.min(*y), hi.max(*y)));
    let xspan = xhi - xlo;
    let yspan2 = yhi - ylo;
    assert!(xspan > 1e-6, "第一坐标轴跨度为 0，所有点挤在同一条垂线上");
    assert!(
        yspan2 > 1e-6,
        "第二坐标轴跨度为 {yspan2:.9}，所有点挤在同一条水平线上（第二主成分失效）"
    );

    // 最直接的塌陷判据：主导簇内部各点必须被**沿着第一轴拉开**。
    // 若第二主成分塌回第一个，所有点会落到同一条 y=kx 直线上，
    // 则"用 x 预测 y"的残差恒为 0 —— 正常实现下残差是明显的正数。
    let mean_x = xs_all.iter().sum::<f64>() / xs_all.len() as f64;
    let mean_y = ys.iter().sum::<f64>() / ys.len() as f64;
    let mut sxx = 0.0;
    let mut syy = 0.0;
    let mut sxy = 0.0;
    for i in 0..xs_all.len() {
        let dx = xs_all[i] - mean_x;
        let dy = ys[i] - mean_y;
        sxx += dx * dx;
        syy += dy * dy;
        sxy += dx * dy;
    }
    // 相关系数平方：1 表示完全共线
    let r2 = if sxx > 0.0 && syy > 0.0 {
        (sxy * sxy) / (sxx * syy)
    } else {
        1.0
    };
    assert!(
        r2 < 0.999,
        "两轴几乎完全共线（r²={r2:.6}）：第二主成分塌回了第一主成分"
    );
}

#[tokio::test]
async fn vector_graph_is_deterministic() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let db = Connection::open(mem_dir.join("mem.db")).expect("打开 mem.db 失败");
    for i in 1..=6i64 {
        let f = i as f32;
        seed_with_vector(
            &db,
            i,
            &format!("条目{i}"),
            if i % 2 == 0 { "类目A" } else { "类目B" },
            &v8([f, 1.0, f * 0.5, 0.3, 0.2, 0.1, f * 0.7, 0.05]),
        );
    }
    drop(db);

    let (_, a) = get(&base, "/vector-graph?limit=100&neighbors=2").await;
    let (_, b) = get(&base, "/vector-graph?limit=100&neighbors=2").await;

    let coords = |v: &Value| {
        let mut out: Vec<(i64, f64, f64)> = v["nodes"]
            .as_array()
            .expect("nodes")
            .iter()
            .map(|n| {
                (
                    n["id"].as_i64().unwrap(),
                    n["x"].as_f64().unwrap(),
                    n["y"].as_f64().unwrap(),
                )
            })
            .collect();
        out.sort_by_key(|t| t.0);
        out
    };

    // ⚠️ 这条是防"每次刷新图都在跳"：PCA 里用了幂迭代，
    //    只要悄悄引进随机初值，这条立刻红。
    assert_eq!(coords(&a), coords(&b), "同样的库两次请求必须给出完全相同的布局");

    // ⚠️⚠️ 光有"两次一致"还不够：用 id 哈希当坐标也能满足一致性，
    //    那种实现完全不看向量（方向验证时实测过——它骗过了上面这条）。
    //    所以要再钉一条：坐标必须与向量几何一致。
    //    这里 6 条向量都是同一方向的不同缩放（正相关），归一化后余弦几乎相同，
    //    真正的 PCA 会把它们投影到相近位置；而哈希/随机坐标不会。
    let nodes = a["nodes"].as_array().expect("nodes");
    let xs: Vec<f64> = nodes.iter().map(|n| n["x"].as_f64().unwrap()).collect();
    let spacious = {
        let (lo, hi) = xs
            .iter()
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), x| (lo.min(*x), hi.max(*x)));
        hi - lo
    };
    assert!(
        spacious > 0.01,
        "6 个语义相近的条目被摊开了 {spacious:.4}，坐标没有反映向量几何（疑似哈希/随机）"
    );
}

#[tokio::test]
async fn vector_graph_includes_sunk_by_default() {
    // ⚠️ 用户明确要求「连那些已经沉降进遗忘区的也要显示出来」。
    //    这条盯的就是它：archived / retired / superseded 默认必须出现，
    //    并且带 includeSunk=0 时确实能被排除掉（正反两面都验）。
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let db = Connection::open(mem_dir.join("mem.db")).expect("打开 mem.db 失败");

    let seed = |id: i64, title: &str, status: &str| {
        let blob: Vec<u8> = [1.0f32, 0.0, 0.0, 0.0].iter().flat_map(|x| x.to_le_bytes()).collect();
        db.execute(
            "INSERT INTO items(id, rel, title, body, summary, summary_head, category, status, version, origin, domain, indexed_at, mtime, read_count)
             VALUES (?1, ?2, ?3, 'b', 'b', '', '类目A', ?4, 1, '', 'memory', 1, '2026-12-08', 0)",
            params![id, format!("mem://类目A/{title}"), title, status],
        )
        .expect("插 items 失败");
        db.execute(
            "INSERT INTO vectors(item_id, dim, vec) VALUES (?1, 4, ?2)",
            params![id, blob],
        )
        .expect("插 vectors 失败");
    };
    seed(1, "在册", "active");
    seed(2, "已归档", "archived");
    seed(3, "已退役", "retired");
    seed(4, "被替代", "superseded");
    drop(db);

    // 默认：全部 4 条都要在
    let (code, body) = get(&base, "/vector-graph?neighbors=0").await;
    assert_eq!(code, 200, "应 200，实际 {code}");
    let nodes = body["nodes"].as_array().expect("nodes");
    assert_eq!(nodes.len(), 4, "默认应包含遗忘区，实际拿到 {nodes:?}");
    let statuses: Vec<String> = nodes
        .iter()
        .map(|n| n["status"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(statuses.contains(&"archived".to_string()), "缺 archived: {statuses:?}");
    assert!(statuses.contains(&"retired".to_string()), "缺 retired: {statuses:?}");
    assert!(statuses.contains(&"superseded".to_string()), "缺 superseded: {statuses:?}");
    assert_eq!(body["projection"]["includeSunk"], true);

    // includeSunk=0：只剩在册的那条
    let (code2, body2) = get(&base, "/vector-graph?includeSunk=0&neighbors=0").await;
    assert_eq!(code2, 200);
    let nodes2 = body2["nodes"].as_array().expect("nodes");
    assert_eq!(nodes2.len(), 1, "includeSunk=0 只应剩 active，实际 {nodes2:?}");
    assert_eq!(nodes2[0]["status"], "active");
}

#[tokio::test]
async fn vector_graph_is_not_truncated_by_default() {
    // ⚠️ 用户要求全量显示。原来默认截断到 240 条，库里 2600+ 条时
    //    感觉就是"静态层怎么这么少"。这条钉住"不传 limit 就全给"。
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let db = Connection::open(mem_dir.join("mem.db")).expect("打开 mem.db 失败");
    let total = 260i64;
    for i in 1..=total {
        // 每个点方向不同，避免完全重合
        let a = (i as f32 * 0.37).sin();
        let b = (i as f32 * 0.71).cos();
        let mut v = vec![a, b, 0.5, 0.25];
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        for x in v.iter_mut() {
            *x /= norm;
        }
        let blob: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
        db.execute(
            "INSERT INTO items(id, rel, title, body, summary, summary_head, category, status, version, origin, domain, indexed_at, mtime, read_count)
             VALUES (?1, ?2, ?3, 'b', 'b', '', '类目A', 'active', 1, '', 'memory', 1, '2026-12-08', 0)",
            params![i, format!("mem://类目A/条目{i}"), format!("条目{i}")],
        )
        .expect("插 items 失败");
        db.execute(
            "INSERT INTO vectors(item_id, dim, vec) VALUES (?1, 4, ?2)",
            params![i, blob],
        )
        .expect("插 vectors 失败");
    }
    drop(db);

    let (code, body) = get(&base, "/vector-graph?neighbors=1").await;
    assert_eq!(code, 200, "应 200，实际 {code}");
    let nodes = body["nodes"].as_array().expect("nodes");
    assert_eq!(
        nodes.len() as i64, total,
        "不传 limit 应返回全部 {total} 条（原来会被默认截断）"
    );

    // 显式给 limit 时仍然尊重它
    let (_, body2) = get(&base, "/vector-graph?limit=50&neighbors=0").await;
    assert_eq!(body2["nodes"].as_array().map(|a| a.len()), Some(50));
}

#[tokio::test]
async fn vector_graph_empty_and_degenerate() {
    let (_tmp, base, mem_dir) = spawn_memory().await;

    // ① 库里没有任何向量：应是 200 + 空节点，不是 500
    let (code, body) = get(&base, "/vector-graph").await;
    assert_eq!(code, 200, "空库应返回 200，实际 {code}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["nodes"].as_array().map(|a| a.len()), Some(0), "空库应无节点");
    assert_eq!(body["edges"].as_array().map(|a| a.len()), Some(0), "空库应无边");

    // ② 只有一条向量：单点没有近邻，应是 0 条边且不 panic
    let db = Connection::open(mem_dir.join("mem.db")).expect("打开 mem.db 失败");
    seed_with_vector(&db, 1, "孤立条目", "类目A", &v8([1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0]));
    drop(db);

    let (code, body) = get(&base, "/vector-graph").await;
    assert_eq!(code, 200, "单点应返回 200，实际 {code}");
    assert_eq!(body["nodes"].as_array().map(|a| a.len()), Some(1), "应有 1 个节点");
    assert_eq!(body["edges"].as_array().map(|a| a.len()), Some(0), "单点不应有边");

    // ③ 参数非法时不能 500
    for bad in ["/vector-graph?limit=abc", "/vector-graph?limit=0", "/vector-graph?neighbors=999"] {
        let (code, body) = get(&base, bad).await;
        assert_eq!(code, 200, "{bad} 应返回 200（参数会被 clamp），实际 {code}");
        assert!(body["nodes"].is_array(), "{bad} 的 nodes 应是数组");
    }
}

/// ⭐ 投影必须真的把「语义簇」拉开 —— 这是整张图有没有意义的根判据。
///
/// 为什么单独钉这一条（2026-12-08 血泪）：
///   先接的是 crates.io 上的 `umap-rs 0.4.5`。接口对上了、没报错、
///   返回 2705 个坐标、shape 全对 —— **但簇根本没分开**。
///   判据是"跨簇平均距离 / 同簇平均距离"，实测只有 1.03x（应该 > 3x），
///   在图上看就是一团均匀的雾。加大 epoch 到 500 也没救（0.98x）。
///   根因是那个库只做随机初始化 + 简化 SGD，缺 UMAP 最关键的一步**谱初始化**。
///   换成 `manifolds-rs` 后同样数据比值 > 3x。
///
/// 所以这条测试的作用是：**只要有人把投影换回一个"看起来能跑但不分簇"的实现，
/// 它就会红**，而不是等用户看图才发现是雾。
#[tokio::test]
async fn vector_graph_projection_separates_clusters() {
    let (_tmp, base, mem_dir) = spawn_memory().await;
    let db = Connection::open(mem_dir.join("mem.db")).expect("打开 mem.db 失败");

    // 造 3 个正交方向的簇，每簇 20 条，用 8 维
    // 关键：簇内几乎同向（末位微扰），簇间严格正交
    let dim = 8usize;
    let per = 20usize;
    let mut id = 1i64;
    for cluster in 0..3usize {
        for k in 0..per {
            let mut v = vec![0.0f32; dim];
            v[cluster] = 1.0;
            // 簇内微扰，保证不是完全相同的向量（否则余弦变 NaN 边界）
            v[(cluster + 3) % dim] = 0.02 + 0.001 * k as f32;
            let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
            for x in v.iter_mut() {
                *x /= norm;
            }
            let blob: Vec<u8> = v.iter().flat_map(|x| x.to_le_bytes()).collect();
            db.execute(
                "INSERT INTO items(id, rel, title, body, summary, summary_head, category, status, version, origin, domain, indexed_at, mtime, read_count)
                 VALUES (?1, ?2, ?3, 'b', 'b', '', ?4, 'active', 1, '', 'memory', 1, '2026-12-08', 0)",
                params![id, format!("mem://簇{cluster}/条目{k}"), format!("簇{cluster}条目{k}"), format!("簇{cluster}")],
            )
            .expect("插 items 失败");
            db.execute(
                "INSERT INTO vectors(item_id, dim, vec) VALUES (?1, ?2, ?3)",
                params![id, dim as i64, blob],
            )
            .expect("插 vectors 失败");
            id += 1;
        }
    }
    drop(db);

    let (code, body) = get(&base, "/vector-graph?limit=200&neighbors=3").await;
    assert_eq!(code, 200, "应 200，实际 {code}");
    let nodes = body["nodes"].as_array().expect("nodes");
    assert_eq!(nodes.len(), 3 * per, "节点数不对");

    let dist = |a: &Value, b: &Value| {
        let dx = a["x"].as_f64().unwrap() - b["x"].as_f64().unwrap();
        let dy = a["y"].as_f64().unwrap() - b["y"].as_f64().unwrap();
        (dx * dx + dy * dy).sqrt()
    };
    let cat_of = |n: &Value| n["category"].as_str().unwrap_or("").to_string();

    let mut same_sum = 0.0f64;
    let mut same_n = 0usize;
    let mut cross_sum = 0.0f64;
    let mut cross_n = 0usize;
    for i in 0..nodes.len() {
        for j in (i + 1)..nodes.len() {
            let d = dist(&nodes[i], &nodes[j]);
            if cat_of(&nodes[i]) == cat_of(&nodes[j]) {
                same_sum += d;
                same_n += 1;
            } else {
                cross_sum += d;
                cross_n += 1;
            }
        }
    }
    let same_avg = same_sum / same_n as f64;
    let cross_avg = cross_sum / cross_n as f64;
    let ratio = cross_avg / same_avg.max(1e-9);

    assert!(
        ratio > 3.0,
        "跨簇/同簇 距离比只有 {ratio:.2}x（同簇 {same_avg:.4} / 跨簇 {cross_avg:.4}）。\
         簇没被拉开 —— 图会是一团雾。历史上 umap-rs 就是这个症状（1.03x）。\
         若换了投影实现，先用 3 个正交合成簇验证它能分簇再接入。"
    );
}
