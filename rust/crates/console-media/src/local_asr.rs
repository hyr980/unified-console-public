//! 本地语音转写（SenseVoice Small INT8 + sherpa-onnx）与独立可选组件管理。
//!
//! 路径解析优先级：
//! 1. 环境变量 `UC_MEDIA_ASR_PYTHON` + `UC_MEDIA_ASR_MODEL_DIR`（source = "env"，兼容手动配置）；
//! 2. UC 独立托管目录 `<dataRoot>/media/asr/`（source = "managed"，开箱一键安装/检测/卸载，不依赖外部项目）。

use base64::Engine;
use serde_json::{json, Value};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command};

pub const DEFAULT_MODEL_URL: &str = "https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17.tar.bz2";
const FALLBACK_MODEL_URLS: &[&str] = &[
    DEFAULT_MODEL_URL,
    "https://ghfast.top/https://github.com/k2-fsa/sherpa-onnx/releases/download/asr-models/sherpa-onnx-sense-voice-zh-en-ja-ko-yue-2024-07-17.tar.bz2",
];

#[derive(Debug, Clone, Default)]
pub struct AsrInstallState {
    pub running: bool,
    pub phase: String,
    pub message: String,
    pub error: Option<String>,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

impl AsrInstallState {
    pub fn to_json(&self) -> Value {
        json!({
            "running": self.running,
            "phase": if self.phase.is_empty() { "idle" } else { self.phase.as_str() },
            "message": self.message,
            "error": self.error,
            "startedAt": self.started_at,
            "finishedAt": self.finished_at,
        })
    }
}

pub fn managed_root(data_root: &Path) -> PathBuf {
    data_root.join("media").join("asr")
}

pub fn managed_venv_dir(data_root: &Path) -> PathBuf {
    managed_root(data_root).join("venv")
}

pub fn managed_python_path(data_root: &Path) -> PathBuf {
    let venv = managed_venv_dir(data_root);
    #[cfg(windows)]
    {
        venv.join("Scripts").join("python.exe")
    }
    #[cfg(not(windows))]
    {
        venv.join("bin").join("python")
    }
}

pub fn managed_model_dir(data_root: &Path) -> PathBuf {
    managed_root(data_root).join("models").join("sense-voice")
}

fn model_files_present(dir: &Path) -> bool {
    dir.join("model.int8.onnx").is_file() && dir.join("tokens.txt").is_file()
}

fn env_paths() -> Option<(PathBuf, PathBuf)> {
    let python = PathBuf::from(std::env::var_os("UC_MEDIA_ASR_PYTHON")?);
    let model = PathBuf::from(std::env::var_os("UC_MEDIA_ASR_MODEL_DIR")?);
    if !python.is_absolute() || !model.is_absolute() || !python.is_file() || !model_files_present(&model) {
        return None;
    }
    Some((python, model))
}

fn managed_paths(data_root: &Path) -> Option<(PathBuf, PathBuf)> {
    let python = managed_python_path(data_root);
    let model = managed_model_dir(data_root);
    if !python.is_file() || !model_files_present(&model) {
        return None;
    }
    Some((python, model))
}

/// 返回 (python_exe, model_dir, source: "env" | "managed")
pub fn resolve_paths(data_root: &Path) -> Option<(PathBuf, PathBuf, &'static str)> {
    if let Some((py, model)) = env_paths() {
        return Some((py, model, "env"));
    }
    if let Some((py, model)) = managed_paths(data_root) {
        return Some((py, model, "managed"));
    }
    None
}

pub fn ready(data_root: &Path) -> bool {
    resolve_paths(data_root).is_some()
}

fn dir_size_bytes(path: &Path) -> u64 {
    let mut total = 0u64;
    let Ok(rd) = std::fs::read_dir(path) else {
        return 0;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            total = total.saturating_add(dir_size_bytes(&p));
        } else if let Ok(meta) = entry.metadata() {
            total = total.saturating_add(meta.len());
        }
    }
    total
}

async fn probe_python_imports(python: &Path) -> bool {
    let mut cmd = Command::new(python);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.args(["-I", "-B", "-c", "import numpy, sherpa_onnx"])
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    matches!(
        tokio::time::timeout(Duration::from_secs(6), cmd.status()).await,
        Ok(Ok(s)) if s.success()
    )
}

async fn find_host_tool(candidates: &[(&str, &[&str])]) -> Option<(String, Vec<String>)> {
    for (bin, prefix) in candidates {
        let mut cmd = Command::new(bin);
        #[cfg(windows)]
        cmd.creation_flags(0x08000000);
        cmd.args(*prefix)
            .arg("--version")
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if matches!(
            tokio::time::timeout(Duration::from_secs(4), cmd.status()).await,
            Ok(Ok(s)) if s.success()
        ) {
            return Some((
                (*bin).to_string(),
                prefix.iter().map(|s| (*s).to_string()).collect(),
            ));
        }
    }
    None
}

/// 检测本地语音转写组件状态（含环境与磁盘占用）。
pub async fn inspect_status(data_root: &Path, install_state: &Arc<Mutex<AsrInstallState>>, verify_imports: bool) -> Value {
    let root = managed_root(data_root);
    let m_py = managed_python_path(data_root);
    let m_model = managed_model_dir(data_root);
    let has_managed_py = m_py.is_file();
    let has_managed_model = model_files_present(&m_model);
    let resolved = resolve_paths(data_root);
    let (source, active_py, active_model) = match resolved {
        Some((py, model, src)) => (src, Some(py), Some(model)),
        None => ("none", None, None),
    };
    let imports_ok = if verify_imports {
        if let Some(ref py) = active_py {
            Some(probe_python_imports(py).await)
        } else {
            Some(false)
        }
    } else {
        None
    };
    let ready_now = active_py.is_some() && active_model.is_some() && imports_ok.unwrap_or(true);
    let disk_bytes = if root.exists() { dir_size_bytes(&root) } else { 0 };
    let host_uv = find_host_tool(&[("uv", &[])]).await.is_some();
    let host_python = find_host_tool(&[("python", &[]), ("python3", &[]), ("py", &["-3"])]).await.is_some();
    let install = install_state.lock().unwrap().to_json();
    json!({
        "ok": true,
        "ready": ready_now,
        "source": source,
        "managedInstalled": has_managed_py || has_managed_model || root.exists(),
        "hasPython": active_py.is_some(),
        "hasModel": active_model.is_some(),
        "importsVerified": imports_ok,
        "pythonPath": active_py.as_ref().map(|p| p.to_string_lossy().to_string()),
        "modelDir": active_model.as_ref().map(|p| p.to_string_lossy().to_string()),
        "managedDir": root.to_string_lossy().to_string(),
        "diskBytes": disk_bytes,
        "hostTools": {
            "uv": host_uv,
            "python": host_python,
        },
        "install": install,
    })
}

fn set_install_phase(state: &Arc<Mutex<AsrInstallState>>, phase: &str, message: impl Into<String>) {
    let mut s = state.lock().unwrap();
    s.phase = phase.to_string();
    s.message = message.into();
}

/// 启动后台一键安装：创建独立 venv → 安装 sherpa-onnx & numpy → 下载并解压 SenseVoice Small INT8 → 冒烟校验。
pub fn start_install(
    data_root: PathBuf,
    state: Arc<Mutex<AsrInstallState>>,
    custom_model_url: Option<String>,
) -> Result<Value, (&'static str, String)> {
    {
        let mut s = state.lock().unwrap();
        if s.running {
            return Err(("already-installing", "本地语音转写组件正在安装中，请稍候".into()));
        }
        s.running = true;
        s.phase = "checking".into();
        s.message = "正在检测本机 Python / uv 环境…".into();
        s.error = None;
        s.started_at = Some(chrono::Utc::now().to_rfc3339());
        s.finished_at = None;
    }
    let state_bg = state.clone();
    tokio::spawn(async move {
        let res = run_install_pipeline(&data_root, &state_bg, custom_model_url).await;
        let mut s = state_bg.lock().unwrap();
        s.running = false;
        s.finished_at = Some(chrono::Utc::now().to_rfc3339());
        match res {
            Ok(()) => {
                s.phase = "ready".into();
                s.message = "安装完成，本地语音转写已就绪（无需重启 UC）".into();
                s.error = None;
            }
            Err(e) => {
                s.phase = "error".into();
                s.message = format!("安装失败：{e}");
                s.error = Some(e);
            }
        }
    });
    Ok(json!({
        "ok": true,
        "started": true,
        "install": state.lock().unwrap().to_json(),
    }))
}

async fn run_cmd_checked(mut cmd: Command, step: &str, timeout_secs: u64) -> Result<(), String> {
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let out = tokio::time::timeout(Duration::from_secs(timeout_secs), cmd.output())
        .await
        .map_err(|_| format!("{step} 超时"))?
        .map_err(|e| format!("{step} 启动失败：{e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let tail: String = err.chars().rev().take(280).collect::<String>().chars().rev().collect();
        return Err(format!("{step} 失败（退出码 {:?}）：{}", out.status.code(), tail.trim()));
    }
    Ok(())
}

async fn run_install_pipeline(
    data_root: &Path,
    state: &Arc<Mutex<AsrInstallState>>,
    custom_model_url: Option<String>,
) -> Result<(), String> {
    let root = managed_root(data_root);
    let venv = managed_venv_dir(data_root);
    let venv_py = managed_python_path(data_root);
    let model_dir = managed_model_dir(data_root);
    std::fs::create_dir_all(&root).map_err(|e| format!("创建组件目录失败：{e}"))?;

    // 1. 创建独立 Python 虚拟环境并安装 sherpa-onnx + numpy
    if !venv_py.is_file() || !probe_python_imports(&venv_py).await {
        set_install_phase(state, "installing_env", "正在创建独立 Python 环境并安装 sherpa-onnx / numpy…");
        let uv = find_host_tool(&[("uv", &[])]).await;
        if let Some((uv_bin, _)) = uv {
            if !venv_py.is_file() {
                let mut c = Command::new(&uv_bin);
                c.args(["venv", "--seed"]).arg(&venv);
                run_cmd_checked(c, "创建独立虚拟环境 (uv venv)", 120).await?;
            }
            let mut c = Command::new(&uv_bin);
            c.args(["pip", "install", "--python"]).arg(&venv_py).args(["sherpa-onnx", "numpy"]);
            run_cmd_checked(c, "安装 sherpa-onnx 与 numpy (uv pip)", 300).await?;
        } else if let Some((py_bin, py_prefix)) = find_host_tool(&[("python", &[]), ("python3", &[]), ("py", &["-3"])]).await {
            if !venv_py.is_file() {
                let mut c = Command::new(&py_bin);
                c.args(&py_prefix).args(["-m", "venv"]).arg(&venv);
                run_cmd_checked(c, "创建独立虚拟环境 (python -m venv)", 120).await?;
            }
            let mut c = Command::new(&venv_py);
            c.args(["-m", "pip", "install", "--no-input", "--disable-pip-version-check", "sherpa-onnx", "numpy"]);
            run_cmd_checked(c, "安装 sherpa-onnx 与 numpy (pip)", 420).await?;
        } else {
            return Err("未检测到本机 uv 或 Python 3，请先安装 Python 3 或 uv 后重试".into());
        }
    }

    // 2. 下载并安全解压 SenseVoice Small INT8 模型（仅提取 model.int8.onnx 与 tokens.txt）
    if !model_files_present(&model_dir) {
        set_install_phase(state, "downloading_model", "正在下载 SenseVoice Small INT8 离线模型（约 160 MB）…");
        let tmp_dir = root.join("tmp");
        std::fs::create_dir_all(&tmp_dir).map_err(|e| format!("创建临时目录失败：{e}"))?;
        let archive_path = tmp_dir.join("sense-voice.tar.bz2");

        let urls: Vec<String> = match custom_model_url.filter(|u| !u.trim().is_empty()) {
            Some(u) => {
                let checked = validate_model_url(u.trim())?;
                vec![checked.to_string()]
            }
            None => FALLBACK_MODEL_URLS.iter().map(|s| (*s).to_string()).collect(),
        };
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(600))
            .redirect(reqwest::redirect::Policy::custom(|attempt| {
                if attempt.previous().len() >= 5 {
                    return attempt.error("重定向次数过多");
                }
                if let Err(e) = validate_model_url(attempt.url().as_str()) {
                    return attempt.error(e);
                }
                attempt.follow()
            }))
            .build()
            .map_err(|e| format!("初始化下载客户端失败：{e}"))?;
        let mut last_err = String::from("下载失败");
        let mut downloaded = false;
        for (idx, url) in urls.iter().enumerate() {
            if idx > 0 {
                set_install_phase(state, "downloading_model", "主源下载受阻，正在切换备用镜像下载模型…");
            }
            match download_file(&client, url, &archive_path).await {
                Ok(()) => {
                    downloaded = true;
                    break;
                }
                Err(e) => {
                    last_err = e;
                    let _ = std::fs::remove_file(&archive_path);
                }
            }
        }
        if !downloaded {
            return Err(format!("模型下载失败：{last_err}"));
        }

        set_install_phase(state, "extracting_model", "正在校验并解压模型文件…");
        std::fs::create_dir_all(&model_dir).map_err(|e| format!("创建模型目录失败：{e}"))?;
        let extract_py = r#"
import shutil, sys, tarfile
from pathlib import Path

archive = Path(sys.argv[1])
dest = Path(sys.argv[2])
want = {"model.int8.onnx", "tokens.txt"}
found = set()
with tarfile.open(archive, "r:*") as tf:
    for m in tf.getmembers():
        if not m.isfile():
            continue
        name = Path(m.name).name
        if name in want and name not in found:
            src = tf.extractfile(m)
            if src is None:
                continue
            with src, open(dest / name, "wb") as out:
                shutil.copyfileobj(src, out, length=1024 * 1024)
            found.add(name)
if found != want:
    sys.stderr.write(f"missing required files: {sorted(want - found)}\n")
    sys.exit(3)
"#;
        let mut c = Command::new(&venv_py);
        c.args(["-I", "-B", "-c", extract_py]).arg(&archive_path).arg(&model_dir);
        let extract_res = run_cmd_checked(c, "解压 SenseVoice 模型", 120).await;
        let _ = std::fs::remove_dir_all(&tmp_dir);
        extract_res?;
    }

    // 3. 冒烟验证
    set_install_phase(state, "verifying", "正在校验本地推理环境…");
    if !probe_python_imports(&venv_py).await {
        return Err("Python 环境校验失败：无法导入 sherpa_onnx / numpy".into());
    }
    if !model_files_present(&model_dir) {
        return Err("模型文件不完整（缺少 model.int8.onnx 或 tokens.txt）".into());
    }
    Ok(())
}

const MAX_MODEL_DOWNLOAD_BYTES: u64 = 512 * 1024 * 1024;
const ALLOWED_MODEL_HOSTS: &[&str] = &[
    "github.com",
    "ghfast.top",
    "huggingface.co",
    "hf-mirror.com",
    "modelscope.cn",
];

fn is_allowed_model_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    ALLOWED_MODEL_HOSTS.iter().any(|allowed| h == *allowed)
        || h.ends_with(".githubusercontent.com")
        || h.ends_with(".hf.co")
        || h.ends_with(".huggingface.co")
}

fn is_disallowed_ip(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xfe00) == 0xfc00
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

pub(crate) fn validate_model_url(raw: &str) -> Result<reqwest::Url, String> {
    let url = reqwest::Url::parse(raw).map_err(|e| format!("模型地址无效：{e}"))?;
    if url.scheme() != "https" {
        return Err("模型下载地址仅允许 https://".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("模型下载地址不允许包含凭据".into());
    }
    let host = url.host_str().ok_or("模型下载地址缺少主机名")?;
    let host_low = host.to_ascii_lowercase();
    if host_low == "localhost" || host_low.ends_with(".local") || host_low.ends_with(".internal") {
        return Err("模型下载地址不允许指向本机或内网".into());
    }
    if let Ok(ip) = host.trim_matches(|c| c == '[' || c == ']').parse::<std::net::IpAddr>() {
        if is_disallowed_ip(ip) {
            return Err("模型下载地址不允许指向内网或回环 IP".into());
        }
        return Err("模型下载地址不允许使用裸 IP".into());
    }
    if !is_allowed_model_host(&host_low) {
        return Err(format!("不允许的模型下载域名：{host}"));
    }
    Ok(url)
}

async fn download_file(client: &reqwest::Client, url: &str, dest: &Path) -> Result<(), String> {
    validate_model_url(url)?;
    let mut resp = client
        .get(url)
        .send()
        .await
        .map_err(|e| format!("请求失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status().as_u16()));
    }
    if let Some(len) = resp.content_length() {
        if len > MAX_MODEL_DOWNLOAD_BYTES {
            return Err(format!("模型文件过大（{len} 字节），超过上限 {MAX_MODEL_DOWNLOAD_BYTES} 字节"));
        }
    }
    let mut file = tokio::fs::File::create(dest)
        .await
        .map_err(|e| format!("创建临时文件失败：{e}"))?;
    let mut total: u64 = 0;
    while let Some(chunk) = resp.chunk().await.map_err(|e| format!("读取响应流失败：{e}"))? {
        total = total.saturating_add(chunk.len() as u64);
        if total > MAX_MODEL_DOWNLOAD_BYTES {
            drop(file);
            let _ = tokio::fs::remove_file(dest).await;
            return Err(format!("模型下载超过大小上限 {MAX_MODEL_DOWNLOAD_BYTES} 字节"));
        }
        file.write_all(&chunk)
            .await
            .map_err(|e| format!("写入文件失败：{e}"))?;
    }
    file.flush().await.map_err(|e| format!("刷新文件失败：{e}"))?;
    Ok(())
}

/// 卸载 UC 托管的独立语音转写组件（绝不删除环境变量指向的外部路径）。
pub fn uninstall(data_root: &Path, state: &Arc<Mutex<AsrInstallState>>) -> Result<Value, (&'static str, String)> {
    {
        let s = state.lock().unwrap();
        if s.running {
            return Err(("install-in-progress", "正在安装中，请稍后再卸载".into()));
        }
    }
    let root = managed_root(data_root);
    let existed = root.exists();
    if existed {
        std::fs::remove_dir_all(&root).map_err(|e| ("uninstall-failed", format!("删除组件目录失败：{e}")))?;
    }
    {
        let mut s = state.lock().unwrap();
        s.phase = "idle".into();
        s.message = if existed { "已卸载 UC 托管的本地语音转写组件".into() } else { "未安装托管组件，无需卸载".into() };
        s.error = None;
    }
    Ok(json!({
        "ok": true,
        "removed": existed,
        "managedDir": root.to_string_lossy().to_string(),
        "envStillActive": env_paths().is_some(),
    }))
}

pub async fn transcribe(data_root: &Path, p: &Value, data: &Value) -> Result<Value, &'static str> {
    let id = p
        .get("bvid")
        .or_else(|| p.get("itemId"))
        .and_then(Value::as_str)
        .ok_or("missing-id")?;
    if data["contentId"] != id {
        return Err("audio-target-mismatch");
    }
    let seconds = p["seconds"]
        .as_u64()
        .filter(|n| (2..=8).contains(n))
        .ok_or("audio-duration")?;
    let start = data["atSec"].as_f64().ok_or("audio-time")?;
    let end = data["endSec"].as_f64().ok_or("audio-time")?;
    if start < 0. || end <= start || end - start > seconds as f64 * 4. + 1. {
        return Err("audio-time");
    }
    let raw = data["pcm"]
        .as_str()
        .filter(|v| v.len() <= 342000)
        .ok_or("audio-missing")?;
    let pcm = base64::engine::general_purpose::STANDARD
        .decode(raw)
        .map_err(|_| "audio-format")?;
    if pcm.len() != seconds as usize * 32000 {
        return Err("audio-length");
    }
    let (python, model, _src) = resolve_paths(data_root).ok_or("asr-unconfigured")?;
    let mut cmd = Command::new(python);
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    cmd.args(["-I", "-B", "-c", include_str!("local_asr.py")])
        .arg(model)
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let result = tokio::time::timeout(Duration::from_secs(12), async move {
        let mut child = cmd.spawn().map_err(|_| "asr-start-failed")?;
        child
            .stdin
            .take()
            .ok_or("asr-stdin")?
            .write_all(&pcm)
            .await
            .map_err(|_| "asr-input-failed")?;
        child
            .wait_with_output()
            .await
            .map_err(|_| "asr-output-failed")
    })
    .await
    .map_err(|_| "asr-timeout")??;
    if !result.status.success() {
        return Err("asr-failed");
    }
    let out: Value = serde_json::from_slice(&result.stdout).map_err(|_| "asr-output-invalid")?;
    let text = out["text"]
        .as_str()
        .filter(|x| !x.trim().is_empty())
        .ok_or("speech-not-found")?;
    Ok(
        json!({"contentId":id,"atSec":start,"endSec":end,"text":text,"language":out["language"],"source":"local-sensevoice","external":true}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rejects_wrong_id_and_bad_audio_before_launch() {
        let tmp = tempfile::tempdir().unwrap();
        let p = json!({"bvid":"BV1xx411c7mD","seconds":2});
        let mut data = json!({"contentId":"wrong","atSec":0,"endSec":2,"pcm":"AQ=="});
        assert_eq!(
            transcribe(tmp.path(), &p, &data).await.unwrap_err(),
            "audio-target-mismatch"
        );
        data["contentId"] = p["bvid"].clone();
        assert_eq!(transcribe(tmp.path(), &p, &data).await.unwrap_err(), "audio-length");
    }

    #[test]
    fn managed_paths_discovered_and_uninstalled_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(!managed_paths(tmp.path()).is_some());

        let py = managed_python_path(tmp.path());
        std::fs::create_dir_all(py.parent().unwrap()).unwrap();
        std::fs::write(&py, b"stub-python").unwrap();

        let model = managed_model_dir(tmp.path());
        std::fs::create_dir_all(&model).unwrap();
        std::fs::write(model.join("model.int8.onnx"), b"onnx").unwrap();
        std::fs::write(model.join("tokens.txt"), b"tokens").unwrap();

        let (got_py, got_model) = managed_paths(tmp.path()).expect("should discover managed ASR");
        assert_eq!(got_py, py);
        assert_eq!(got_model, model);

        let st = Arc::new(Mutex::new(AsrInstallState::default()));
        let removed = uninstall(tmp.path(), &st).unwrap();
        assert_eq!(removed["removed"], true);
        assert!(managed_paths(tmp.path()).is_none());
        assert!(!managed_root(tmp.path()).exists());
    }

    #[tokio::test]
    #[ignore = "requires an offline PCM fixture and local SenseVoice model"]
    async fn offline_speech() {
        let tmp = tempfile::tempdir().unwrap();
        let pcm = std::fs::read(std::env::var_os("UC_MEDIA_ASR_TEST_PCM").unwrap()).unwrap();
        let p = json!({"bvid":"BV1xx411c7mD","seconds":pcm.len()/32000});
        let x = transcribe(tmp.path(), &p, &json!({"contentId":p["bvid"],"atSec":0,"endSec":p["seconds"],"pcm":base64::engine::general_purpose::STANDARD.encode(pcm)})).await.unwrap();
        assert!(x.get("pcm").is_none());
        println!("{}", x["text"]);
        assert!(x["text"].as_str().unwrap().to_lowercase().contains("test"));
    }
}
