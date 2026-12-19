//! 向量检索：用库里**已经算好的**向量做语义召回。
//!
//! ⚠️⚠️ 2026-12-06 新增（复审未实现项「向量检索」）。
//!    Rust 版原来只有词面匹配，换个说法就搜不到。而生产库里**向量已经全算好了**：
//!    实测 `mem.db` 有 2671 条 512 维向量，2593/2941 个活跃条目都有。
//!    ⇒ 不是"缺数据"，是"没读它"。
//!
//! 本模块只做**查询侧**：把查询文本编码成向量，再跟库里现成的向量比余弦。
//! 不负责写入时建向量（那条路要 ONNX，见文件末尾的说明）。
//!
//! 正本＝旧 Node `lib/recall.mjs`，三条规则必须照抄：
//!
//! ① **竞争档（`origin='pool'`）不进向量池**。
//!    理由：池子正文随时改／删，向量建下去就是过期快照，语义检索反而召回死内容。
//!    这条不加的后果实测过：搜「沙箱 schannel HTTPS 失败」，top-8 **全是池子条目**，
//!    静态层的真答案一条进不来（池子 2462 条占全库 83%）。
//!
//! ② **`superseded` 降权不剔除**。合并取代之后，旧条目仍能被 `/find` 命中
//!    （"原文永不销毁"那条规矩），但排序上要排在 active 后面，并标出来
//!    —— 否则合并等于白做（实测：搜「git 绝对路径」第一条仍是已被取代的 227）。
//!
//! ③ **事实式查询跳过向量路**。这条最反直觉，但是实测结论：
//!      仅 BM25   @5 74.1%  MRR 0.5739
//!      仅向量    @5 19.7%  MRR 0.1434
//!      两者 RRF  @5 61.8%  MRR 0.4582   ← 比只用 BM25 还差
//!    根因：向量只编码「标题＋首段160字＋≤12个关键词」，正文里的事实根本没进去，
//!    所以对事实查询它给的全是语义相似的噪声，一混就把真正命中正文的那条挤下去。
//!
//! ⚠️ 查询文本的编码（bge-small）需要 ONNX 运行时。这里留了一条**可降级**的路：
//!    拿不到编码能力时，`search_vector` 返回空并说明原因，由调用方退回词面匹配
//!    —— **不假装向量搜过了**（假成功比降级更坏）。

use rusqlite::Connection;
use serde_json::{json, Value};
use std::path::Path;

/// 竞争档的来源标记（不进向量池）
const POOL_ORIGIN: &str = "pool";

/// 库里的一条向量
#[derive(Debug, Clone)]
pub struct VecRow {
    pub id: i64,
    pub title: String,
    pub status: String,
    pub origin: String,
    pub vec: Vec<f32>,
}

/// 从 BLOB 解出 f32 向量（库里存的是小端 Float32 数组）。
///
/// ⚠️ 长度必须是 4 的倍数，否则说明写的时候就是坏的 —— 这时返回 None 而不是
///    "截断到能读的部分"，因为半个向量算出来的余弦是**没有意义的数**，
///    而它看起来又像个正常分数，最难发现。
pub fn blob_to_vec(blob: &[u8]) -> Option<Vec<f32>> {
    if blob.is_empty() || blob.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(blob.len() / 4);
    for chunk in blob.chunks_exact(4) {
        out.push(f32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]));
    }
    Some(out)
}

/// 余弦相似度。两边都按 L2 归一化过，所以点积就是余弦。
///
/// ⚠️ 维度不等时返回 0.0 而不是 panic：库里混着不同模型算的向量是有可能的，
///    一条维度不对不该把整次检索带崩（它会因为得 0 分自然排到最后）。
pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let mut dot = 0.0f32;
    for i in 0..a.len() {
        dot += a[i] * b[i];
    }
    // 若库里存的是未归一化的向量，这里补一次归一化，让结果仍然是余弦
    let na: f32 = a.iter().map(|x| x * x).sum::<f32>().sqrt();
    let nb: f32 = b.iter().map(|x| x * x).sum::<f32>().sqrt();
    if na == 0.0 || nb == 0.0 {
        return 0.0;
    }
    dot / (na * nb)
}

/// 载入可参与向量检索的行。
///
/// ⚠️ 这里就是规则 ① 的唯一收口：`origin='pool'` 与 `archived` 都在 SQL 里掐掉。
///    漏在别处也没用 —— 所有向量检索都从这儿拿数据。
pub fn load_vectors(db: &Connection) -> Result<Vec<VecRow>, String> {
    let mut has_domain = false;
    let mut has_inject_kind = false;
    if let Ok(mut info) = db.prepare("PRAGMA table_info(items)") {
        if let Ok(cols) = info.query_map([], |r| r.get::<_, String>(1)) {
            for col in cols.flatten() {
                if col == "domain" {
                    has_domain = true;
                } else if col == "inject_kind" {
                    has_inject_kind = true;
                }
            }
        }
    }
    let mut sql = String::from(
        "SELECT v.item_id, i.title, COALESCE(i.status,'active'), COALESCE(i.origin,''), v.vec
         FROM vectors v JOIN items i ON i.id = v.item_id
         WHERE i.status != 'archived' AND COALESCE(i.origin,'') <> ?1",
    );
    if has_domain {
        sql.push_str(" AND COALESCE(i.domain,'memory') = 'memory'");
    }
    if has_inject_kind {
        sql.push_str(" AND COALESCE(i.inject_kind,'') <> 'always'");
    }
    let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
    let rows = stmt
        .query_map(rusqlite::params![POOL_ORIGIN], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, Vec<u8>>(4)?,
            ))
        })
        .map_err(|e| e.to_string())?;

    let mut out = Vec::new();
    for r in rows.flatten() {
        let (id, title, status, origin, blob) = r;
        if let Some(vec) = blob_to_vec(&blob) {
            out.push(VecRow {
                id,
                title,
                status,
                origin,
                vec,
            });
        }
    }
    Ok(out)
}

/// 纯向量检索：给定查询向量，返回 topK。
///
/// 规则 ② 在这里落实：`superseded` 的条目**保留**（不剔除），但排到 active 之后，
/// 并在结果里标 `superseded: true`，让调用方看得见。
pub fn rank_by_vector(rows: &[VecRow], query_vec: &[f32], top_k: usize, latest_only: bool) -> Vec<Value> {
    let mut scored: Vec<(f32, bool, &VecRow)> = rows
        .iter()
        .filter_map(|r| {
            let is_old = r.status == "superseded";
            // `latest_only`：显式要"只要最新的"时才剔掉旧条目
            if is_old && latest_only {
                return None;
            }
            let s = cosine(query_vec, &r.vec);
            Some((s, is_old, r))
        })
        .collect();

    // 排序语义：**先把 active 与 superseded 分区，各自按分数降序**。
    // ⚠️ 不能只按分数排 —— 那会让"内容更接近但已被取代"的旧条目压在新条目上面，
    //    合并就等于白做（旧 Node 实测撞过）。
    scored.sort_by(|a, b| {
        a.1.cmp(&b.1) // false(active) 在前
            .then_with(|| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    scored.truncate(top_k);

    scored
        .into_iter()
        .map(|(s, is_old, r)| {
            json!({
                "id": r.id,
                "title": r.title,
                "score": (s * 1000.0).round() / 1000.0,
                "status": r.status,
                "superseded": is_old,
                "via": "vector",
            })
        })
        .collect()
}

/// 查询是不是"事实式"（这类查询要跳过向量路，见文件头规则 ③）。
///
/// 判据照旧 Node `isFactQuery` 的思路：**问的是"具体某个值／某条命令／某个文件"**，
/// 不是"某个概念"。
///
/// ⚠️ 这是启发式，不可能百分百准。它错判的代价是不对称的：
///    · 把概念题误判成事实题 ⇒ 少一路召回，但 BM25 通常还在（可接受）；
///    · 把事实题误判成概念题 ⇒ 向量噪声把真答案挤下去（**不可接受**，实测 @5 从 74% 掉到 62%）。
///    ⇒ 宁可宽松一点（偏向判成事实题）。
pub fn is_fact_query(q: &str) -> bool {
    let s = q.trim();
    if s.is_empty() {
        return false;
    }
    // ① 明显的"取某个值"的问法
    for kw in [
        "多少", "几号", "哪个端口", "什么端口", "什么路径", "什么命令", "配置文件", "怎么设置",
        "怎么写", "报错", "错误码", "退出码", "版本号", "路径是", "在哪", "叫什么",
    ] {
        if s.contains(kw) {
            return true;
        }
    }
    // ② 看起来像标识符 / 命令 / 路径
    let has_ident = s.contains('`')
        || s.contains("--")
        || s.contains("://")
        || s.contains('/')
        || s.contains('\\')
        || s.contains(".mjs")
        || s.contains(".rs")
        || s.contains(".json")
        || s.contains(".db");
    if has_ident {
        return true;
    }
    // ③ 含 ASCII 大写混排的标识符（EPERM / SESSDATA / WBI …）
    let ascii_upper = s.chars().filter(|c| c.is_ascii_uppercase()).count();
    if ascii_upper >= 2 {
        return true;
    }
    false
}

/// 把一次检索的**降级**说清楚。
///
/// ⚠️ 有这一句的原因：查询编码要 ONNX，拿不到时如果静默退回词面匹配，
///    调用方会以为"向量搜过了、就这些结果"，而不是"向量那一路根本没跑"。
///    假成功比降级更坏。
pub fn degraded_reason(model_dir: &Path) -> Option<String> {
    let onnx = model_dir.join("bge-small-zh-v1.5").join("onnx").join("model_quantized.onnx");
    let tok = model_dir.join("bge-small-zh-v1.5").join("tokenizer.json");
    if !onnx.exists() {
        return Some(format!("缺模型文件：{}", onnx.display()));
    }
    if !tok.exists() {
        return Some(format!("缺分词器：{}", tok.display()));
    }
    // 模型文件在，但本 crate 没有 ONNX 推理能力
    Some(
        "模型文件在，但这份构建没有接入 ONNX 运行时（Rust 版的查询编码暂未实现）；\
         向量那一路没跑，结果来自词面匹配"
            .to_string(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blob解出向量() {
        // 3 个 f32 的小端字节
        let vals = [1.0f32, 2.0, 3.0];
        let mut blob = Vec::new();
        for v in vals {
            blob.extend_from_slice(&v.to_le_bytes());
        }
        let got = blob_to_vec(&blob).unwrap();
        assert_eq!(got, vec![1.0, 2.0, 3.0]);
    }

    #[test]
    fn 坏blob返回None() {
        // ⚠️ 长度不是 4 的倍数 ⇒ 返回 None，不能"截断到能读的部分"。
        //    半个向量算出来的余弦是个看起来正常的数，最难发现。
        assert_eq!(blob_to_vec(&[1, 2, 3]), None);
        assert_eq!(blob_to_vec(&[]), None);
    }

    #[test]
    fn 余弦算得对() {
        let a = [1.0f32, 0.0, 0.0];
        let b = [1.0f32, 0.0, 0.0];
        assert!((cosine(&a, &b) - 1.0).abs() < 1e-6, "同向应当为 1");

        let c = [0.0f32, 1.0, 0.0];
        assert!(cosine(&a, &c).abs() < 1e-6, "正交应当为 0");

        let d = [-1.0f32, 0.0, 0.0];
        assert!((cosine(&a, &d) + 1.0).abs() < 1e-6, "反向应当为 -1");
    }

    #[test]
    fn 维度不等不崩() {
        // 一条维度不对不该把整次检索带崩，它得 0 分自然排后面
        assert_eq!(cosine(&[1.0, 0.0], &[1.0, 0.0, 0.0]), 0.0);
        assert_eq!(cosine(&[], &[]), 0.0);
    }

    #[test]
    fn 竞争档排不进向量池() {
        // 规则 ① —— 这条不加，池子条目会淹没静态层（实测 83% 占比）
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let db = Connection::open(tmp.path()).unwrap();
        db.execute_batch(
            "CREATE TABLE items (id INTEGER PRIMARY KEY, title TEXT, status TEXT DEFAULT 'active', origin TEXT);
             CREATE TABLE vectors (item_id INTEGER PRIMARY KEY, dim INTEGER, vec BLOB);",
        )
        .unwrap();
        let one = 1.0f32.to_le_bytes();
        db.execute("INSERT INTO items (id,title,status,origin) VALUES (1,'静态层','active',NULL)", []).unwrap();
        db.execute("INSERT INTO items (id,title,status,origin) VALUES (2,'竞争档','active','pool')", []).unwrap();
        db.execute("INSERT INTO items (id,title,status,origin) VALUES (3,'归档','archived',NULL)", []).unwrap();
        for id in 1..=3 {
            db.execute(
                "INSERT INTO vectors (item_id,dim,vec) VALUES (?1,1,?2)",
                rusqlite::params![id, one.to_vec()],
            )
            .unwrap();
        }
        let rows = load_vectors(&db).unwrap();
        let ids: Vec<i64> = rows.iter().map(|r| r.id).collect();
        assert_eq!(ids, vec![1], "竞争档或归档条目混进来了：{ids:?}");
    }

    #[test]
    fn 被取代的降权不剔除() {
        // 规则 ② —— 保留但排后面，并标出来
        let mk = |id: i64, status: &str, score_dir: f32| VecRow {
            id,
            title: format!("t{id}"),
            status: status.to_string(),
            origin: String::new(),
            vec: vec![score_dir, 0.0],
        };
        // 旧条目方向完全一致（分数最高），新条目差一点
        let rows = vec![mk(1, "superseded", 1.0), mk(2, "active", 0.9)];
        let q = [1.0f32, 0.0];

        let r = rank_by_vector(&rows, &q, 10, false);
        assert_eq!(r.len(), 2, "旧条目被剔掉了（应当保留）");
        assert_eq!(r[0]["id"], 2, "active 应当排在前面，实际是 {}", r[0]["id"]);
        assert_eq!(r[1]["superseded"], true, "旧条目没被标出来");

        // `latest_only` 时才剔
        let r2 = rank_by_vector(&rows, &q, 10, true);
        assert_eq!(r2.len(), 1, "latest_only 应当只留一条");
        assert_eq!(r2[0]["id"], 2);
    }

    #[test]
    fn 事实查询认得出来() {
        // 规则 ③ —— 误判成概念题的代价最大（向量噪声把真答案挤下去）
        for q in [
            "端口是多少",
            "sandbox EPERM 怎么解决",
            "读 D:/统一控制台/README.md",
            "npm install 报错",
            "SESSDATA 过期",
        ] {
            assert!(is_fact_query(q), "「{q}」应当判成事实查询");
        }
        // 概念题不该被判成事实题
        for q in ["怎么做好共情", "记忆的分层思路", "设计上的取舍"] {
            assert!(!is_fact_query(q), "「{q}」被误判成事实查询了");
        }
    }

    #[test]
    fn 降级要说清楚原因() {
        // ⚠️ 静默降级等于假成功
        let p = Path::new("D:/不存在的模型目录");
        let r = degraded_reason(p).expect("必须给出降级原因");
        assert!(r.contains("缺模型") || r.contains("ONNX"), "原因不清楚：{r}");
    }
}
