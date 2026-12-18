//! Worker / 权重自动发现（2026-12-17 加）。
//!
//! 目标：不再要求用户手写死 `program`。启动时扫一遍：
//! - `workers/speech_output/worker.py` + `models/speech_output/MOSS-TTS-Nano-100M-ONNX` + `MOSS-Audio-Tokenizer-Nano-ONNX`
//! - `workers/speech_input/worker.py` + `models/speech_input/sherpa-onnx-sense-voice-*`（emotion2vec 可选）
//! - `workers/motion/worker.py` + `models/motion/ARDY-mini/`（`text_encoder.onnx` / `denoiser.onnx` / `decoder.onnx` / `model.json` / `tokenizer/tokenizer.json`）
//!   （2026-12-18：彻底去 Kimodo，三角色全部统一走 `workers/.venv` 纯 ONNX Python 3.12 环境）
//!
//! 三项（入口脚本、权重、Python 运行时）都在位时，自动装配 [`WorkerConfig`]：
//! `program = <python>`、`args = [<worker.py>]`、`cwd = <workers_dir>`、`enabled = true`。
//! 缺任意一项就不装配，并留一条可诊断的原因（日志里能直接看到缺什么）。
//!
//! **红线不变**：这里 `enabled = true` 只是「配置层认为这个模块可装配」；
//! 运行时开关 `settings::Switches` 默认仍是三个模型全关，关着绝不拉起子进程
//! （见 `AppState::has_role` / `SubprocessAdapter::exchange` 的 gate）。
//! `/v1/status` 里的 `models[].configured` 反映的是本发现的配置就绪，
//! `available` 才是「配置就绪且开关打开」。
//!
//! Python 运行时发现顺序（零硬编码本机路径）：
//! 1. `GARDEN_PYTHON` 环境变量（指向解释器；非空且存在才采用）
//! 2. 扩展自带 venv：`<workers_dir>/.venv/Scripts/python.exe`（Windows）/ `<workers_dir>/.venv/bin/python`（类 Unix）
//! 3. 系统 `PATH` 中的 `python`（Windows 还试 `python3` 与 `py` 的等价名）
//!
//! 三角色全部统一走上述 `workers/.venv`（纯 ONNX，无 PyTorch / 无双解释器）。

use std::path::{Path, PathBuf};

use super::{ModelConfig, ModelRole};

/// 一条发现结果（用于启动日志与 `/v1/status` 之外的排障）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveryNote {
    pub role: ModelRole,
    /// 是否已自动装配出可用的 [`super::WorkerConfig`]。
    pub ready: bool,
    /// 用的哪个 Python（ready 时有）。
    pub python: Option<String>,
    /// 入口脚本（ready 时有）。
    pub entry: Option<String>,
    /// 不 ready 时说明缺什么（中文，能直接进日志）。
    pub reason: String,
}

/// 解析 Python 解释器路径：`GARDEN_PYTHON` → `<workers_dir>/.venv` → `PATH` 上的 python。
pub fn discover_python(workers_dir: &Path) -> Result<PathBuf, String> {
    if let Ok(v) = std::env::var("GARDEN_PYTHON") {
        let v = v.trim();
        if !v.is_empty() {
            let p = PathBuf::from(v);
            if p.is_file() {
                return Ok(p);
            }
            return Err(format!(
                "GARDEN_PYTHON 指向的解释器不存在：{}",
                p.display()
            ));
        }
    }
    let venv_dirs = [
        workers_dir.join(".venv").join("Scripts").join("python.exe"),
        workers_dir.join(".venv").join("bin").join("python"),
        workers_dir.join(".venv").join("bin").join("python3"),
    ];
    for cand in &venv_dirs {
        if cand.is_file() {
            return Ok(cand.clone());
        }
    }
    // PATH 查找。Windows 上可执行文件名带 .exe（PATHEXT），逐个试。
    let names: &[&str] = if cfg!(windows) {
        &["python.exe", "python3.exe"]
    } else {
        &["python", "python3"]
    };
    let path_var = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&path_var) {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    Err("找不到 Python 运行时：GARDEN_PYTHON 未设、workers/.venv 不存在、PATH 里也没有 python".to_string())
}

fn speech_output_weights_ok(models_dir: &Path) -> Result<(), String> {
    let tts = models_dir.join("speech_output").join("MOSS-TTS-Nano-100M-ONNX");
    let codec = models_dir.join("speech_output").join("MOSS-Audio-Tokenizer-Nano-ONNX");
    if !tts.join("browser_poc_manifest.json").is_file() {
        return Err(format!("缺少 MOSS-TTS 权重（{}）", tts.join("browser_poc_manifest.json").display()));
    }
    if !codec.join("codec_browser_onnx_meta.json").is_file() {
        return Err(format!("缺少 MOSS-Audio-Tokenizer 权重（{}）", codec.join("codec_browser_onnx_meta.json").display()));
    }
    if !tts.join("tokenizer.model").is_file() {
        return Err(format!("缺少 tokenizer.model（{}）", tts.join("tokenizer.model").display()));
    }
    Ok(())
}

fn speech_input_weights_ok(models_dir: &Path) -> Result<(), String> {
    let base = models_dir.join("speech_input");
    let Ok(rd) = std::fs::read_dir(&base) else {
        return Err(format!("缺少 {} 目录", base.display()));
    };
    let mut found = false;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("sherpa-onnx-sense-voice") {
            let d = e.path();
            let has_model = std::fs::read_dir(&d)
                .map(|mut it| it.any(|x| x.map(|x| x.path().extension().map(|e| e == "onnx").unwrap_or(false)).unwrap_or(false)))
                .unwrap_or(false);
            if has_model && d.join("tokens.txt").is_file() {
                found = true;
                break;
            }
        }
    }
    if !found {
        return Err(format!("在 {} 下找不到完整的 sherpa-onnx-sense-voice-*（含 .onnx 与 tokens.txt）", base.display()));
    }
    // emotion2vec 是可选的：缺了只是情绪降级为 None，不该阻止转写 worker 装配。
    Ok(())
}

/// motion 权重是否齐全（ARDY-mini 纯 ONNX 包）。
fn motion_weights_ok(models_dir: &Path) -> Result<(), String> {
    let dir = models_dir.join("motion").join("ARDY-mini");
    for rel in [
        "text_encoder.onnx",
        "denoiser.onnx",
        "decoder.onnx",
        "model.json",
    ] {
        let p = dir.join(rel);
        if !p.is_file() {
            return Err(format!("缺少 ARDY-mini 权重文件（{}）", p.display()));
        }
    }
    let tok = dir.join("tokenizer").join("tokenizer.json");
    if !tok.is_file() {
        return Err(format!("缺少 ARDY-mini 分词器（{}）", tok.display()));
    }
    Ok(())
}

/// 对 `models` 做自动发现并补齐（只补 `program` 为空的角色；手写配置优先）。
///
/// 返回每个角色的发现说明，供启动日志打印。
pub fn discover_workers(models: &mut ModelConfig, workers_dir: &Path, models_dir: &Path) -> Vec<DiscoveryNote> {
    let mut notes = Vec::new();
    let python = discover_python(workers_dir);

    let mut try_autofill = |role: ModelRole, sub: &str, py: &Result<PathBuf, String>, weights: &dyn Fn(&Path) -> Result<(), String>, timeout_ms: u64, models: &mut ModelConfig| {
        let cfg = models.get(role).clone();
        if cfg.program.is_some() {
            notes.push(DiscoveryNote {
                role,
                ready: true,
                python: None,
                entry: cfg.program.clone(),
                reason: "配置里已手写 program，未自动发现".to_string(),
            });
            return;
        }
        let entry = workers_dir.join(sub).join("worker.py");
        if !entry.is_file() {
            notes.push(DiscoveryNote { role, ready: false, python: None, entry: None, reason: format!("缺少入口脚本 {}", entry.display()) });
            return;
        }
        if let Err(e) = weights(models_dir) {
            notes.push(DiscoveryNote { role, ready: false, python: None, entry: Some(entry.display().to_string()), reason: e });
            return;
        }
        let py = match py {
            Ok(p) => p.clone(),
            Err(e) => {
                notes.push(DiscoveryNote { role, ready: false, python: None, entry: Some(entry.display().to_string()), reason: e.clone() });
                return;
            }
        };
        let w = models.get_mut(role);
        w.program = Some(py.to_string_lossy().to_string());
        w.args = vec![entry.to_string_lossy().to_string()];
        w.cwd = Some(workers_dir.to_string_lossy().to_string());
        w.enabled = true;
        w.timeout_ms = timeout_ms;
        notes.push(DiscoveryNote {
            role,
            ready: true,
            python: Some(py.display().to_string()),
            entry: Some(entry.display().to_string()),
            reason: "自动发现成功".to_string(),
        });
    };

    try_autofill(ModelRole::SpeechOutput, "speech_output", &python, &speech_output_weights_ok, 120_000, models);
    try_autofill(ModelRole::SpeechInput, "speech_input", &python, &speech_input_weights_ok, 120_000, models);

    // 2026-12-18：motion 切为 ARDY-mini 纯 ONNX，与语音共用 workers/.venv。
    try_autofill(ModelRole::Motion, "motion", &python, &motion_weights_ok, 180_000, models);
    notes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn touch(path: &Path) {
        if let Some(d) = path.parent() {
            fs::create_dir_all(d).unwrap();
        }
        fs::write(path, b"x").unwrap();
    }

    #[test]
    fn discovers_both_speech_workers_when_everything_present() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let workers = root.join("workers");
        let models = root.join("models");
        touch(&workers.join("speech_output").join("worker.py"));
        touch(&workers.join("speech_input").join("worker.py"));
        touch(&workers.join(".venv").join("Scripts").join("python.exe"));
        let tts = models.join("speech_output").join("MOSS-TTS-Nano-100M-ONNX");
        touch(&tts.join("browser_poc_manifest.json"));
        touch(&tts.join("tokenizer.model"));
        touch(&models.join("speech_output").join("MOSS-Audio-Tokenizer-Nano-ONNX").join("codec_browser_onnx_meta.json"));
        touch(&models.join("speech_input").join("sherpa-onnx-sense-voice-test").join("model.int8.onnx"));
        touch(&models.join("speech_input").join("sherpa-onnx-sense-voice-test").join("tokens.txt"));

        let mut cfg = ModelConfig::default();
        let notes = discover_workers(&mut cfg, &workers, &models);
        assert!(cfg.speech_output.program.is_some(), "speech_output 应自动装配：{notes:?}");
        assert!(cfg.speech_output.enabled);
        assert!(cfg.speech_output.args.iter().any(|a| a.ends_with("worker.py")));
        assert!(cfg.speech_input.program.is_some(), "speech_input 应自动装配：{notes:?}");
        assert!(cfg.speech_input.enabled);
        assert!(
            cfg.motion.program.is_none(),
            "测试临时目录没有 motion 权重/入口，不该被装配：{notes:?}"
        );
        assert!(notes.iter().find(|n| n.role == ModelRole::SpeechOutput).unwrap().ready);
    }

    #[test]
    fn missing_weights_or_entry_leaves_role_unconfigured() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let workers = root.join("workers");
        let models = root.join("models");
        touch(&workers.join(".venv").join("Scripts").join("python.exe"));
        let mut cfg = ModelConfig::default();
        // 只有 venv：两个都缺入口与权重
        let notes = discover_workers(&mut cfg, &workers, &models);
        assert!(cfg.speech_output.program.is_none());
        assert!(cfg.speech_input.program.is_none());
        assert!(notes.iter().all(|n| !n.ready));
        // 有入口但没权重：仍不装配
        touch(&workers.join("speech_output").join("worker.py"));
        let mut cfg2 = ModelConfig::default();
        discover_workers(&mut cfg2, &workers, &models);
        assert!(cfg2.speech_output.program.is_none(), "缺权重不该装配");
    }

    #[test]
    fn hand_written_program_wins_over_discovery() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        let workers = root.join("workers");
        let models = root.join("models");
        let mut cfg = ModelConfig::default();
        cfg.speech_output.program = Some("my-custom-tts.exe".into());
        cfg.speech_output.enabled = true;
        discover_workers(&mut cfg, &workers, &models);
        assert_eq!(cfg.speech_output.program.as_deref(), Some("my-custom-tts.exe"));
    }

    #[test]
    fn motion_weights_requires_ardy_mini_onnx_bundle() {
        let tmp = tempfile::TempDir::new().unwrap();
        let models = tmp.path().join("models");
        assert!(motion_weights_ok(&models).is_err(), "什么都没有时该报缺东西");
        let ardy = models.join("motion").join("ARDY-mini");
        for f in ["text_encoder.onnx", "denoiser.onnx", "decoder.onnx", "model.json"] {
            touch(&ardy.join(f));
        }
        assert!(motion_weights_ok(&models).is_err(), "缺 tokenizer.json 该失败");
        touch(&ardy.join("tokenizer").join("tokenizer.json"));
        assert!(motion_weights_ok(&models).is_ok(), "齐全时该通过：{:?}", motion_weights_ok(&models));
    }
}
