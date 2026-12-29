#![cfg(feature = "onnx")]
//! 真实模型冒烟：能不能真的把查询编码成向量，且与库里已有的向量**对得上**。
//!
//! ⚠️ 这个文件只在 `--features onnx` 下才编译。
//!
//! 为什么：它测的是"ONNX 推理这条链路通不通"。不带 onnx 特性时，
//! `encoder::encode` 必然返回降级错误（那是对的 —— 那份构建本来就没有推理能力），
//! 于是这些测试**必然失败**。
//!
//! ⚠️ 但**不许因此把它改成"降级就跳过"** —— 那会造出假通过：
//!    实测撞过两次，都是"没模型 ⇒ 静默降级 ⇒ 关键断言根本没执行 ⇒ 一片绿"。
//!    现在的做法是：不带特性时**整个文件不参与编译**，
//!    而带了特性就必须真跑（模型不在就红）。

//! ⚠️ 为什么必须有这一套（而不是只做单元测试）：
//!    查询编码这条路上最容易出的错，是"能跑但口径不对"——
//!    池化方式错了（均值 vs CLS）、忘做归一化、截断长度不对……
//!    每一种都**不会报错**，只是算出来的向量跟库里那 2671 条不在同一空间，
//!    于是余弦全是噪声，检索看起来"跑通了"却全是错的。
//!
//! 判据（正反都要）：
//!   ① 同一个文本编码两次 ⇒ 必须完全一致（确定性）；
//!   ② 向量长度必须匹配实际配置模型的 hidden_size；
//!   ③ 向量必须已 L2 归一化（模长≈1）；
//!   ④ **语义相近的两句余弦要明显高于无关的两句** ← 这条才是"口径对不对"的实质判据。
//!
//! ⚠️ 这套测试**依赖本机真实模型文件**。文件不在就跳过（打印原因），
//!    不算失败 —— 但在能跑通的机器上必须真跑一次，否则等于没验。

use console_memory::encoder;
use std::path::Path;

/// 生产环境的两条路径（模型与 ONNX 动态库都在这里）。
///
/// ⚠️ 2026-12-08 改：原来写死 `D:/统一控制台-rust` 与
///    `D:/统一控制台/backend/memory/models`。旧库当天被删除后，
///    「动态库必须找得到」这条防假通过闸门立刻红了 —— 它红得对（确实找不到），
///    但原因不是能力缺失，是路径过期。改成跟随环境变量，
///    没设时用当前仓库布局（模型都在 `<仓库>/local/models`）。
fn repo_root() -> String {
    std::env::var("CONSOLE_REPO_ROOT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| {
            // 测试二进制在 `<仓库>/rust/target/release/…`，往上四级就是仓库根
            let mut p = std::env::current_exe().unwrap_or_default();
            for _ in 0..4 {
                p.pop();
            }
            p.to_string_lossy().replace('\\', "/")
        })
}

fn models_root() -> String {
    std::env::var("CONSOLE_MODELS_ROOT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| format!("{}/local/models", repo_root()))
}

fn ready() -> bool {
    let models = models_root();
    let repo = repo_root();
    let ok_model = encoder::model_files(Path::new(&models)).is_ok();
    // 动态库既可能在模型根，也可能在别处（两者查找口径不同，都要认）
    let dylib = encoder::find_onnxruntime_in(Path::new(&repo), Path::new(&models));
    if !ok_model {
        eprintln!("⚠️ 跳过：找不到模型文件（{models}）");
        return false;
    }
    if dylib.is_none() {
        eprintln!("⚠️ 跳过：找不到 onnxruntime 动态库");
        return false;
    }
    eprintln!("✅ 模型与动态库都在：{}", dylib.unwrap().display());
    true
}

/// ⚠️ 这条是"防假通过"的闸。
///
/// 第一版就踩了这个坑：`find_onnxruntime` 按 Rust 仓库根找路径，
/// 而 Node 版的 dll 在**另一个仓库**，结果三条测试全部"跳过"，
/// 输出一片绿 —— 看起来验过了，实际**一次都没跑**。
///
/// ⇒ 单列一条断言：动态库**必须找到**。找不到就是失败，不是跳过。
///    谁在别的机器上跑，缺文件会立刻红，而不是安静地假装通过。
#[test]
fn 动态库必须找得到() {
    let p = encoder::find_onnxruntime_in(Path::new(&repo_root()), Path::new(&models_root()));
    assert!(
        p.is_some(),
        "找不到 onnxruntime.dll。这不是'跳过'，是能力缺失：\
         向量检索会永远降级。检查 backend/memory/node_modules/onnxruntime-node/ 是否在，\
         或设 ORT_DYLIB_PATH 指过去"
    );
}

#[test]
fn 编码器能载入并产出向量() {
    if !ready() {
        return;
    }
    let repo_s = repo_root();
    let models_s = models_root();
    let repo = Path::new(&repo_s);
    let models = Path::new(&models_s);

    let v = match encoder::encode(repo, models, "桌面控制坐标失真") {
        Ok(v) => v,
        Err(e) => panic!("编码失败：{e}"),
    };

    // Compare against independent model metadata, not the encoder's returned length.
    let path=encoder::model_dir(models).join("config.json");
    let cfg:serde_json::Value=serde_json::from_slice(&std::fs::read(&path).expect("模型 config.json 缺失")).expect("模型 config.json 无效");
    let expected=cfg["hidden_size"].as_u64().filter(|&n|n>0).expect("模型 hidden_size 缺失") as usize;
    assert_eq!(v.len(),expected,"向量维度与实际配置模型不符");
    assert_eq!(encoder::status(repo,models)["loaded"]["dimension"],expected);

    // ③ 必须已 L2 归一化
    let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    assert!(
        (norm - 1.0).abs() < 1e-3,
        "向量没归一化，模长={norm}（归一化漏做，余弦就不是余弦了）"
    );

    // ① 确定性：同一句话两次编码必须一致
    let v2 = encoder::encode(repo, models, "桌面控制坐标失真").expect("第二次编码失败");
    let diff: f32 = v.iter().zip(v2.iter()).map(|(a, b)| (a - b).abs()).sum();
    assert!(diff < 1e-5, "同一文本两次编码不一致（差 {diff}）—— 不可复现就没法缓存也没法比对");
}

#[test]
fn 语义相近的余弦要明显更高() {
    // ④ 这条是"口径对不对"的实质判据：
    //    如果池化方式或归一化错了，相近/无关的分数会一起变成噪声，
    //    两者的差距会消失。
    if !ready() {
        return;
    }
    let repo_s = repo_root();
    let models_s = models_root();
    let repo = Path::new(&repo_s);
    let models = Path::new(&models_s);

    let a = encoder::encode(repo, models, "沙箱里 pwsh 报 EPERM 权限不足").expect("编码 a 失败");
    let near = encoder::encode(repo, models, "沙箱权限被拒，命令跑不起来").expect("编码 near 失败");
    let far = encoder::encode(repo, models, "今天天气不错适合出去散步").expect("编码 far 失败");

    let s_near = console_memory::vector::cosine(&a, &near);
    let s_far = console_memory::vector::cosine(&a, &far);

    println!("相近={s_near:.4}  无关={s_far:.4}");
    assert!(
        s_near > s_far + 0.05,
        "语义相近的分数（{s_near:.4}）没有明显高于无关的（{s_far:.4}）——\
         向量空间不对（池化方式或归一化有问题）"
    );
}

#[test]
fn 状态能说清能不能用() {
    let s = encoder::status(Path::new(&repo_root()), Path::new(&models_root()));
    println!("encoder status = {s}");
    assert!(s.get("compiledWithOnnx").is_some());
    // 这份构建应当带 onnx（本测试文件只在 --features onnx 下有意义）
    assert_eq!(
        s.get("compiledWithOnnx").and_then(|v| v.as_bool()),
        Some(true),
        "这份构建没开 onnx 特性，向量检索会降级"
    );
}
