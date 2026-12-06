//! 跟**生产库**里的真实向量对齐验证。
//!
//! ⚠️ 这是整套向量检索里最有说服力的一条：
//!    库里 2671 条向量是旧 Node 版用同一份模型算出来的。
//!    Rust 版编码出的向量，如果跟它们在同一个空间，
//!    那么**编码某条的标题**，检索结果第一名必须就是它自己。
//!
//! 如果池化方式、归一化、截断长度任何一处不对，这条会立刻崩：
//! 自匹配都找不回来，说明算出来的向量跟库里那批不是一回事。
//!
//! ⚠️ 只读生产库（`readOnly`），不写任何东西。

use console_memory::encoder;
use console_memory::vector;
use rusqlite::Connection;
use std::path::Path;

const REPO: &str = "D:/统一控制台-rust";
const MODELS: &str = "D:/统一控制台/backend/memory/models";
const PROD_DB: &str = "D:/统一控制台/data/memory/mem.db";

fn open_ro() -> Option<Connection> {
    if !Path::new(PROD_DB).exists() {
        eprintln!("⚠️ 跳过：找不到生产库 {PROD_DB}");
        return None;
    }
    // ⚠️ 只读打开：这套测试绝不写生产库
    Connection::open_with_flags(PROD_DB, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).ok()
}

#[cfg(feature = "onnx")]
#[test]
fn 编码标题能找回它自己() {
    if !Path::new(MODELS).join("bge-small-zh-v1.5/onnx/model_quantized.onnx").exists() {
        eprintln!("⚠️ 跳过：找不到模型");
        return;
    }
    let Some(db) = open_ro() else { return };

    // 挑几条长度合适的真实条目（太短的标题区分度不够）
    let mut stmt = db
        .prepare(
            "SELECT i.id, i.title FROM items i
             WHERE i.status='active' AND COALESCE(i.origin,'') <> 'pool'
               AND length(i.title) BETWEEN 12 AND 60
             ORDER BY i.id LIMIT 5",
        )
        .expect("查条目失败");
    let samples: Vec<(i64, String)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .flatten()
        .collect();
    drop(stmt);

    assert!(!samples.is_empty(), "生产库里挑不出样本，测试没意义");

    let rows = vector::load_vectors(&db).expect("载入向量失败");
    assert!(!rows.is_empty(), "库里没有可用的向量");

    let repo = Path::new(REPO);
    let models = Path::new(MODELS);

    let mut hit_top1 = 0;
    for (id, title) in &samples {
        let qv = match encoder::encode(repo, models, title) {
            Ok(v) => v,
            Err(e) => panic!("编码「{title}」失败：{e}"),
        };
        let ranked = vector::rank_by_vector(&rows, &qv, 5, false);
        let top = ranked.first().and_then(|v| v.get("id")).and_then(|v| v.as_i64());
        println!(
            "查「{}」⇒ top5 = {:?}",
            title,
            ranked.iter().filter_map(|v| v.get("id").and_then(|x| x.as_i64())).collect::<Vec<_>>()
        );
        if top == Some(*id) {
            hit_top1 += 1;
        }
    }

    println!("自匹配 top1: {hit_top1}/{}", samples.len());
    // ⚠️ 要求全部命中。
    //    只要求"大部分命中"就松掉了判据 —— 而池化口径错一点点，
    //    恰好会表现为"大部分还中、少数不中"，那样就被放过去了。
    assert_eq!(
        hit_top1,
        samples.len(),
        "编码自己标题却找不回自己（{hit_top1}/{}）—— 说明 Rust 算的向量跟库里那批不在同一空间\
         （池化方式／归一化／截断长度任一处不对都会这样）",
        samples.len()
    );
}

#[test]
fn 竞争档确实不在向量池里() {
    let Some(db) = open_ro() else { return };
    let rows = vector::load_vectors(&db).expect("载入向量失败");

    // 库里 pool 条目其实有向量（历史遗留），但它们不该进检索池
    let pool_count: i64 = db
        .query_row(
            "SELECT COUNT(*) FROM items i JOIN vectors v ON v.item_id=i.id \
             WHERE COALESCE(i.origin,'')='pool' AND i.status!='archived'",
            [],
            |r| r.get(0),
        )
        .unwrap_or(0);
    println!("库里 pool 条目带向量的：{pool_count} 条");

    let pool_ids: Vec<i64> = {
        let mut s = db
            .prepare(
                "SELECT i.id FROM items i WHERE COALESCE(i.origin,'')='pool' AND i.status!='archived'",
            )
            .unwrap();
        s.query_map([], |r| r.get(0)).unwrap().flatten().collect()
    };
    let leaked: Vec<i64> = rows.iter().map(|r| r.id).filter(|id| pool_ids.contains(id)).collect();
    assert!(
        leaked.is_empty(),
        "竞争档条目混进向量池了（{} 条，例如 {:?}）—— 它们会淹没静态层",
        leaked.len(),
        &leaked[..leaked.len().min(5)]
    );
}
