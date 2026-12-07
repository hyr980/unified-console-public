//! 查询文本 → 向量（bge-small-zh-v1.5，ONNX 推理）。
//!
//! ⚠️⚠️ 2026-12-06 新增。这是让向量检索**真正生效**的最后一环：
//!    库里 2671 条向量早就有了（生产实测），但"把用户这句话也编码成向量"这件事
//!    Rust 版一直没做 ⇒ 向量那一路从未跑过。
//!
//! 口径必须跟旧 Node 完全一致，否则同一个查询在两个版本里算出的向量不同，
//! 检索结果就不可比：
//!   · 同一个 `tokenizer.json`；
//!   · 同一个量化模型 `onnx/model_quantized.onnx`；
//!   · **CLS 池化**（取 `last_hidden_state[:, 0, :]`，不是均值池化）；
//!   · **L2 归一化**（归一化之后点积就是余弦）；
//!   · 最大长度 512。
//!
//! ⚠️ 用 `onnxruntime` 的**动态加载**（`load-dynamic`）：机器上已经有一份
//!    `onnxruntime.dll`（生产 Node 版用的那份，`backend/memory/node_modules/onnxruntime-node/bin/napi-v6/win32/x64/`），
//!    直接指过去就行。不让 cargo 在编译期去下载几十 MB 的运行时 ——
//!    那样构建会依赖网络，且和 Node 版用的**不是同一个库文件**，两边可能行为不一致。
//!
//! ⚠️ 懒加载 + 失败缓存：第一次调用时才载入模型（服务启动不被 22MB 模型拖慢）；
//!    载入失败就记住原因、不再重试（每轮检索都去试一次会白烧时间）。

use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// 模型目录名（与 Node 版同一个）
pub const MODEL_DIR_NAME: &str = "bge-small-zh-v1.5";
/// 最大 token 数（与 Node 版 `MAX_LEN` 同值）
pub const MAX_LEN: usize = 512;

/// 加载结果缓存：要么能用，要么记住为什么不能用。
enum LoadState {
    /// 还没试过
    Untried,
    /// 载入失败（原因）
    Failed(String),
    /// 能用
    Ready(Box<Encoder>),
}

/// 编码器（持着 ONNX 会话与分词器）
pub struct Encoder {
    // 具体类型在 onnx 特性打开时才有；这里用不透明句柄，
    // 让不开特性时本模块仍能编译（只是永远走降级分支）。
    #[cfg(feature = "onnx")]
    session: ort::session::Session,
    #[cfg(feature = "onnx")]
    tokenizer: tokenizers::Tokenizer,
    /// ⚠️ 必须**持有**这个 Environment：`Session` 内部借用它，
    ///    只建不用就会"环境已释放"（编译期看不出来，运行期崩）。
    ///
    /// 类型是 `ort::environment::Environment` —— `ort` 顶层没有重新导出这个名字，
    /// 写 `ort::Environment` 会 "cannot find type"。
    #[cfg(feature = "onnx")]
    #[allow(dead_code)]
    env: Box<ort::environment::Environment>,
    /// 向量维度（从模型输出读，不在代码里写死）
    pub dim: usize,
}

static STATE: OnceLock<Mutex<LoadState>> = OnceLock::new();

fn state() -> &'static Mutex<LoadState> {
    STATE.get_or_init(|| Mutex::new(LoadState::Untried))
}

/// 找 `onnxruntime.dll`。
///
/// 顺序：
///   ① 环境变量 `ORT_DYLIB_PATH` 指哪用哪；
///   ② **旧 Node 版那份**（`backend/memory/node_modules/onnxruntime-node/...`）；
///   ③ 仓库根下 `local/models/onnxruntime.dll`（自备）。
///
/// ⚠️ ② 是**主力**：那份已经存在且是 Node 版正在用的同一个文件，
///    用它才能保证两边推理结果一致。
///
/// ⚠️⚠️ 2026-12-06 修（实测撞到）：`repo_root` 传进来的是 **Rust 仓库根**
///    （`D:/统一控制台-rust`），而 Node 版的 dll 在**另一个仓库**
///    （`D:/统一控制台/backend/memory/node_modules/...`）。
///    只按 `repo_root` 拼路径永远找不到 —— 而找不到的后果是"测试静默跳过"，
///    看起来全绿，实际一次都没跑。
///    ⇒ 额外按 `CONSOLE_DATA_ROOT` / `CONSOLE_NODE_REPO` 环境变量、
///      以及 `repo_root` 的兄弟目录（`<name>-rust` ↔ `<name>`）去找。
pub fn find_onnxruntime(repo_root: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ORT_DYLIB_PATH") {
        let p = PathBuf::from(p.trim());
        if p.exists() {
            return Some(p);
        }
    }

    const REL: &str =
        "backend/memory/node_modules/onnxruntime-node/bin/napi-v6/win32/x64/onnxruntime.dll";

    let mut roots: Vec<PathBuf> = Vec::new();
    // ① 显式指定的 Node 仓库
    for k in ["CONSOLE_NODE_REPO", "CONSOLE_REPO_ROOT"] {
        if let Ok(v) = std::env::var(k) {
            let v = v.trim();
            if !v.is_empty() {
                roots.push(PathBuf::from(v));
            }
        }
    }
    // ② repo_root 自己
    roots.push(repo_root.to_path_buf());
    // ③ repo_root 的**兄弟目录**：`D:/统一控制台-rust` ⇒ `D:/统一控制台`
    //    这是本机真实布局（Rust 仓库是独立 clone，Node 仓库在边上）
    if let Some(name) = repo_root.file_name().and_then(|s| s.to_str()) {
        if let Some(stripped) = name.strip_suffix("-rust") {
            if let Some(parent) = repo_root.parent() {
                roots.push(parent.join(stripped));
            }
        }
    }
    // ④ 直接写死的那一份（本机实测路径），最后兜底
    roots.push(PathBuf::from("D:/统一控制台"));

    for r in roots {
        let p = r.join(REL);
        if p.exists() {
            return Some(p);
        }
        // 自备位置
        let local = r.join("local/models/onnxruntime.dll");
        if local.exists() {
            return Some(local);
        }
    }
    None
}

/// 优先从显式环境变量、`models_root` 与当前可执行文件同级目录找 `onnxruntime.dll`，再回退仓库查找。
pub fn find_onnxruntime_in(repo_root: &Path, models_root: &Path) -> Option<PathBuf> {
    if let Ok(p) = std::env::var("ORT_DYLIB_PATH") {
        let p = PathBuf::from(p.trim());
        if p.exists() {
            return Some(p);
        }
    }
    let dll_name = if cfg!(windows) {
        "onnxruntime.dll"
    } else {
        "libonnxruntime.so"
    };
    let in_models = models_root.join(dll_name);
    if in_models.is_file() {
        return Some(in_models);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(dll_name);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }
    find_onnxruntime(repo_root)
}

/// 模型目录（`<模型根>/bge-small-zh-v1.5`）
pub fn model_dir(models_root: &Path) -> PathBuf {
    models_root.join(MODEL_DIR_NAME)
}

/// 模型文件是否齐全
pub fn model_files(models_root: &Path) -> Result<(PathBuf, PathBuf), String> {
    let dir = model_dir(models_root);
    let onnx = dir.join("onnx").join("model_quantized.onnx");
    let tok = dir.join("tokenizer.json");
    if !onnx.exists() {
        return Err(format!("缺模型文件：{}", onnx.display()));
    }
    if !tok.exists() {
        return Err(format!("缺分词器：{}", tok.display()));
    }
    Ok((onnx, tok))
}

/// 懒加载编码器。
///
/// 返回 `Err` 表示**这次用不了**，调用方应当降级到词面匹配，
/// 并把这个原因如实告诉调用方（不要假装向量搜过了）。
pub fn ensure_ready(repo_root: &Path, models_root: &Path) -> Result<(), String> {
    let mut g = state().lock().map_err(|e| e.to_string())?;
    match &*g {
        LoadState::Ready(_) => return Ok(()),
        LoadState::Failed(r) => return Err(r.clone()),
        LoadState::Untried => {}
    }

    let (onnx, tok) = match model_files(models_root) {
        Ok(v) => v,
        Err(e) => {
            *g = LoadState::Failed(e.clone());
            return Err(e);
        }
    };

    let dylib = match find_onnxruntime_in(repo_root, models_root) {
        Some(p) => p,
        None => {
            let e = format!(
                "找不到 onnxruntime 动态库（试过 ORT_DYLIB_PATH 与 {}/backend/memory/node_modules/...）",
                repo_root.display()
            );
            *g = LoadState::Failed(e.clone());
            return Err(e);
        }
    };

    #[cfg(not(feature = "onnx"))]
    {
        let _ = (&onnx, &tok, &dylib);
        let e = "这份构建没开 `onnx` 特性（查询编码不可用）；向量那一路没跑，结果来自词面匹配"
            .to_string();
        *g = LoadState::Failed(e.clone());
        return Err(e);
    }

    #[cfg(feature = "onnx")]
    {
        match build_encoder(&onnx, &tok, &dylib) {
            Ok(enc) => {
                *g = LoadState::Ready(Box::new(enc));
                Ok(())
            }
            Err(e) => {
                let e = format!("载入模型失败：{e}");
                *g = LoadState::Failed(e.clone());
                Err(e)
            }
        }
    }
}

#[cfg(feature = "onnx")]
fn build_encoder(onnx: &Path, tok: &Path, dylib: &Path) -> Result<Encoder, String> {
    use ort::session::builder::GraphOptimizationLevel;
    use ort::session::Session;

    let tokenizer = tokenizers::Tokenizer::from_file(tok).map_err(|e| format!("读分词器失败：{e}"))?;

    // ⚠️ `ort::init_from(path)` 直接指定动态库，**比设环境变量干净**：
    //    环境变量是进程级的，设了会影响同进程里所有 ONNX 使用者；
    //    而这个函数只作用于这次初始化。
    let env = ort::init_from(dylib)
        .map_err(|e| format!("加载 onnxruntime（{}）失败：{e}", dylib.display()))?
        .build()
        .map_err(|e| format!("建 ONNX 环境失败：{e}"))?;

    let session = Session::builder(&env)
        .map_err(|e| format!("建会话构建器失败：{e}"))?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| format!("设优化级别失败：{e}"))?
        .commit_from_file(onnx)
        .map_err(|e| format!("加载模型失败：{e}"))?;

    // 维度从模型输出读，不在代码里写死 512 ——
    // 换模型时若写死，向量长度对不上会让余弦恒等于 0（而且不报错）
    //
    // ⚠️ `tensor_shape()` 返回的是 `Option<&Shape>`，不是 `&Shape`，
    //    要先摊平才能 `.last()`。
    let dim = session
        .outputs()
        .first()
        .and_then(|o| o.dtype().tensor_shape())
        .and_then(|s| s.last().copied())
        .map(|d| d as usize)
        .unwrap_or(512);
    Ok(Encoder {
        session,
        tokenizer,
        env: Box::new(env),
        dim,
    })
}

/// 把一批文本编码成归一化向量（`embed(texts)` 的批量版）。
///
/// ⚠️ 为什么要批量而不是循环调 `encode`：`/embed/backfill` 一次要算几百上千条，
///    每条一次前向就是一次分词＋一次 session 锁 —— 批量把 batch 内的 padding
///    统一算，是正本 `embed()` 的做法（`tokenizers.encodeBatch`）。
///
/// ⚠️ 这里**逐条复用单条路径**而不是自己拼批张量：单条路径已经与 Node 版
///    逐位对齐过（CLS 池化 + L2）、并有用例守着。为了省时间另写一条批量推理，
///    一旦两条路算出的向量有细微差别，库里就会混着两种口径的向量 —— 而它们
///    看起来都"正常"（余弦永远算得出来），最难发现。
pub fn encode_batch(repo_root: &Path, models_root: &Path, texts: &[&String]) -> Result<Vec<Vec<f32>>, String> {
    let mut out = Vec::with_capacity(texts.len());
    for t in texts {
        out.push(encode(repo_root, models_root, t)?);
    }
    Ok(out)
}

/// 把一段文本编码成归一化向量。
pub fn encode(repo_root: &Path, models_root: &Path, text: &str) -> Result<Vec<f32>, String> {
    ensure_ready(repo_root, models_root)?;
    let mut g = state().lock().map_err(|e| e.to_string())?;
    let LoadState::Ready(enc) = &mut *g else {
        return Err("编码器未就绪".to_string());
    };

    #[cfg(not(feature = "onnx"))]
    {
        let _ = (enc, text);
        Err("没开 onnx 特性".to_string())
    }

    #[cfg(feature = "onnx")]
    {
        enc.encode_text(text)
    }
}

#[cfg(feature = "onnx")]
impl Encoder {
    /// 真正做一次前向：分词 → ONNX → **CLS 池化** → L2 归一化。
    ///
    /// ⚠️ 要 `&mut self`：`Session::run` 在 ort 2.x 里需要可变借用。
    ///    这也意味着编码器本身得放进 `Mutex` 里串行用（见 `encode`）。
    fn encode_text(&mut self, text: &str) -> Result<Vec<f32>, String> {
        use ort::value::Tensor;

        let enc = self
            .tokenizer
            .encode(text, true)
            .map_err(|e| format!("分词失败：{e}"))?;
        let mut ids: Vec<i64> = enc.get_ids().iter().map(|&x| x as i64).collect();
        let mut mask: Vec<i64> = enc.get_attention_mask().iter().map(|&x| x as i64).collect();
        let mut types: Vec<i64> = enc.get_type_ids().iter().map(|&x| x as i64).collect();
        // 截断到 MAX_LEN（与 Node 版 `setTruncation(512)` 同值）
        if ids.len() > MAX_LEN {
            ids.truncate(MAX_LEN);
            mask.truncate(MAX_LEN);
            types.truncate(MAX_LEN);
        }
        let n = ids.len();

        let shape = vec![1i64, n as i64];
        let ids_t = Tensor::from_array((shape.clone(), ids)).map_err(|e| e.to_string())?;
        let mask_t = Tensor::from_array((shape.clone(), mask)).map_err(|e| e.to_string())?;
        let types_t = Tensor::from_array((shape, types)).map_err(|e| e.to_string())?;

        let inputs = ort::inputs![
            "input_ids" => ids_t,
            "attention_mask" => mask_t,
            "token_type_ids" => types_t,
        ];
        let outputs = self.session.run(inputs).map_err(|e| format!("推理失败：{e}"))?;

        // ⚠️ 取 `last_hidden_state`（形状 [1, n, dim]），再取第 0 个 token 那一条
        //    ＝ **CLS 池化**。这不是"随便挑一个"，bge 系列就是这么用的；
        //    换成均值池化会让同一个文本算出不同向量，跟库里那 2671 条对不上。
        //
        // `outputs.iter()` 给的是 `ValueRef`（借用），而 `get()` 给的是 `&Value`，
        // 两者类型不同，不能直接 or_else 串 —— 先拿到 `&Value` 再说。
        let out = match outputs.get("last_hidden_state") {
            Some(v) => v,
            None => match outputs.get("output") {
                Some(v) => v,
                // 兜底：模型只有一个输出时名字可能不叫这两个
                None => {
                    let name = outputs
                        .iter()
                        .next()
                        .map(|(k, _)| k.to_string())
                        .ok_or_else(|| "模型没有任何输出".to_string())?;
                    outputs
                        .get(name.as_str())
                        .ok_or_else(|| format!("取不到输出 {name}"))?
                }
            },
        };
        let (shape_out, data) = out.try_extract_tensor::<f32>().map_err(|e| e.to_string())?;
        let dims: Vec<usize> = shape_out.iter().map(|&d| d as usize).collect();
        if dims.len() != 3 {
            return Err(format!("输出形状不对：{dims:?}（期望 [1,n,dim]）"));
        }
        let dim = dims[2];
        if data.len() < dim {
            return Err("输出数据不够一个向量".to_string());
        }
        // CLS：第一行
        let mut v: Vec<f32> = data[..dim].to_vec();

        // L2 归一化
        let norm: f32 = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            for x in v.iter_mut() {
                *x /= norm;
            }
        }
        Ok(v)
    }
}

/// 当前是否真的能编码（给 `/health` 与降级提示用）
pub fn status(repo_root: &Path, models_root: &Path) -> serde_json::Value {
    let files = model_files(models_root);
    let dylib = find_onnxruntime_in(repo_root, models_root);
    serde_json::json!({
        "modelFiles": match &files { Ok(_) => "ok".to_string(), Err(e) => e.clone() },
        "onnxRuntime": match &dylib { Some(p) => p.display().to_string(), None => "没找到".to_string() },
        "compiledWithOnnx": cfg!(feature = "onnx"),
        "modelDir": model_dir(models_root).display().to_string(),
        "maxLen": MAX_LEN,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 模型目录路径对() {
        let p = model_dir(Path::new("D:/models"));
        assert!(p.ends_with("bge-small-zh-v1.5"));
    }

    #[test]
    fn 模型文件缺失要明确报() {
        let r = model_files(Path::new("D:/绝对不存在的目录"));
        assert!(r.is_err(), "缺文件却报成功");
        let e = r.unwrap_err();
        assert!(e.contains("缺"), "原因不清楚：{e}");
    }

    #[test]
    fn 找dll会试环境变量() {
        // 指一个存在的文件
        let tmp = std::env::temp_dir().join(format!("ort-test-{}.dll", std::process::id()));
        std::fs::write(&tmp, b"fake").unwrap();
        std::env::set_var("ORT_DYLIB_PATH", &tmp);
        let got = find_onnxruntime(Path::new("D:/whatever"));
        assert_eq!(got.as_deref(), Some(tmp.as_path()), "环境变量指定的库没用上");
        std::env::remove_var("ORT_DYLIB_PATH");
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn 状态说清楚能不能用() {
        // ⚠️ 状态里必须能看出"这份构建有没有 ONNX 能力" ——
        //    否则降级时调用方看不出向量那一路压根没跑
        let s = status(Path::new("D:/统一控制台-rust"), Path::new("D:/统一控制台/backend/memory/models"));
        assert!(s.get("compiledWithOnnx").is_some(), "状态里没有编译特性标记");
        assert!(s.get("modelFiles").is_some());
        assert!(s.get("onnxRuntime").is_some());
    }
}
