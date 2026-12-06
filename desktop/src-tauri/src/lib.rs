use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;
use std::time::Duration;

#[cfg(target_os = "windows")]
use std::os::windows::process::CommandExt;

#[cfg(target_os = "windows")]
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InstanceConfig {
    pub control_port: u16,
    pub office_port: u16,
    pub memory_port: u16,
    pub bili_port: u16,
    pub douyin_port: u16,
    pub data_root: String,
    pub models_root: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspacePaths {
    pub workspace_root: String,
    pub data_dir: String,
    pub models_dir: String,
    pub logs_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyResponse {
    pub ok: bool,
    pub status: u16,
    pub data: Option<Value>,
    pub text: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ShellResult {
    pub ok: bool,
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

pub struct BackendState {
    pub config: Mutex<InstanceConfig>,
    pub client: reqwest::Client,
    pub workspace_root: PathBuf,
}

fn find_workspace_root() -> PathBuf {
    let candidates = [
        std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)),
        std::env::current_dir().ok(),
    ];
    for start in candidates.into_iter().flatten() {
        let mut cur = Some(start.as_path());
        while let Some(dir) = cur {
            if dir.join("rust").join("Cargo.toml").exists()
                || (dir.join("desktop").exists() && dir.join("CHANGELOG.md").exists())
            {
                return dir.to_path_buf();
            }
            cur = dir.parent();
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn env_port(name: &str, default: u16) -> u16 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .filter(|&p| p > 0)
        .unwrap_or(default)
}

fn default_instance_config(workspace_root: &Path) -> InstanceConfig {
    let data_root = std::env::var("CONSOLE_DATA_ROOT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| workspace_root.join("local").join("data").to_string_lossy().to_string());
    let models_root = std::env::var("CONSOLE_MODELS_ROOT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| workspace_root.join("local").join("models").to_string_lossy().to_string());

    InstanceConfig {
        control_port: env_port("CONSOLE_PORT", 19395),
        office_port: env_port("OFFICE_PORT", 8787),
        memory_port: env_port("MEM3_PORT", 19391),
        bili_port: env_port("BILI_PORT", 19394),
        douyin_port: env_port("DOUYIN_PORT", 19396),
        data_root,
        models_root,
    }
}

fn read_internal_token(data_root: &str) -> Option<String> {
    if let Ok(env_tok) = std::env::var("CONSOLE_INTERNAL_TOKEN") {
        let trimmed = env_tok.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let candidates = [
        PathBuf::from(data_root).join("control").join("internal.token"),
        PathBuf::from(data_root).join("internal.token"),
    ];
    for path in candidates {
        if let Ok(raw) = std::fs::read_to_string(path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

fn resolve_service_port(cfg: &InstanceConfig, service: &str) -> Result<u16, String> {
    match service {
        "control" | "supervisor" => Ok(cfg.control_port),
        "office" => Ok(cfg.office_port),
        "memory" => Ok(cfg.memory_port),
        "bili" => Ok(cfg.bili_port),
        "douyin" => Ok(cfg.douyin_port),
        _ => Err(format!("未知服务：{service}")),
    }
}

#[tauri::command]
fn get_instance_config(state: tauri::State<'_, BackendState>) -> Result<InstanceConfig, String> {
    state
        .config
        .lock()
        .map(|g| g.clone())
        .map_err(|e| e.to_string())
}

#[tauri::command]
fn set_instance_config(
    state: tauri::State<'_, BackendState>,
    config: InstanceConfig,
) -> Result<InstanceConfig, String> {
    let mut g = state.config.lock().map_err(|e| e.to_string())?;
    *g = config.clone();
    Ok(config)
}

#[tauri::command]
fn resolve_workspace_paths(state: tauri::State<'_, BackendState>) -> Result<WorkspacePaths, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let data_dir = PathBuf::from(&cfg.data_root);
    let models_dir = PathBuf::from(&cfg.models_root);
    let logs_dir = data_dir.join("logs");
    Ok(WorkspacePaths {
        workspace_root: state.workspace_root.to_string_lossy().to_string(),
        data_dir: data_dir.to_string_lossy().to_string(),
        models_dir: models_dir.to_string_lossy().to_string(),
        logs_dir: logs_dir.to_string_lossy().to_string(),
    })
}

#[tauri::command]
async fn backend_request(
    state: tauri::State<'_, BackendState>,
    service: String,
    method: Option<String>,
    path: String,
    body: Option<Value>,
    headers: Option<HashMap<String, String>>,
    with_internal_token: Option<bool>,
    binary_base64: Option<bool>,
    timeout_ms: Option<u64>,
) -> Result<ProxyResponse, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let port = resolve_service_port(&cfg, &service)?;
    let normalized_path = if path.starts_with('/') {
        path
    } else {
        format!("/{path}")
    };
    let url = format!("http://127.0.0.1:{port}{normalized_path}");
    let method_str = method.unwrap_or_else(|| "GET".to_string()).to_uppercase();
    let req_method = reqwest::Method::from_bytes(method_str.as_bytes())
        .map_err(|e| format!("无效 HTTP 方法: {e}"))?;

    let mut req = state
        .client
        .request(req_method, &url)
        .timeout(Duration::from_millis(timeout_ms.unwrap_or(10_000)));

    if with_internal_token.unwrap_or(false) {
        if let Some(tok) = read_internal_token(&cfg.data_root) {
            req = req.header("x-console-internal", tok);
        }
    }

    if let Some(hdrs) = headers {
        for (k, v) in hdrs {
            req = req.header(k, v);
        }
    }

    if let Some(b) = body {
        req = req.json(&b);
    }

    match req.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let is_ok = resp.status().is_success();
            if binary_base64.unwrap_or(false) {
                let content_type = resp
                    .headers()
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("application/octet-stream")
                    .to_string();
                match resp.bytes().await {
                    Ok(bytes) => {
                        if is_ok {
                            let encoded = base64::engine::general_purpose::STANDARD.encode(&bytes);
                            let data_url = format!("data:{content_type};base64,{encoded}");
                            Ok(ProxyResponse {
                                ok: true,
                                status,
                                data: Some(serde_json::json!({ "dataUrl": data_url, "contentType": content_type })),
                                text: None,
                                error: None,
                            })
                        } else {
                            let txt = String::from_utf8_lossy(&bytes).to_string();
                            let parsed = serde_json::from_str::<Value>(&txt).ok();
                            Ok(ProxyResponse {
                                ok: false,
                                status,
                                data: parsed,
                                text: Some(txt),
                                error: Some(format!("HTTP {status}")),
                            })
                        }
                    }
                    Err(e) => Ok(ProxyResponse {
                        ok: false,
                        status,
                        data: None,
                        text: None,
                        error: Some(e.to_string()),
                    }),
                }
            } else {
                match resp.text().await {
                    Ok(txt) => {
                        let parsed = serde_json::from_str::<Value>(&txt).ok();
                        // Auto-sync data_root when control /status reports the live instance's dataRoot
                        if is_ok && (service == "control" || service == "supervisor") && normalized_path.starts_with("/status") {
                            if let Some(live_root) = parsed
                                .as_ref()
                                .and_then(|v| v.get("dataRoot"))
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                if let Ok(mut g) = state.config.lock() {
                                    g.data_root = live_root.to_string();
                                }
                            }
                        }
                        let err_msg = if !is_ok {
                            parsed
                                .as_ref()
                                .and_then(|v| v.get("error").and_then(|e| e.as_str()))
                                .map(String::from)
                                .or_else(|| Some(format!("HTTP {status}")))
                        } else {
                            None
                        };
                        Ok(ProxyResponse {
                            ok: is_ok,
                            status,
                            data: parsed,
                            text: Some(txt),
                            error: err_msg,
                        })
                    }
                    Err(e) => Ok(ProxyResponse {
                        ok: false,
                        status,
                        data: None,
                        text: None,
                        error: Some(e.to_string()),
                    }),
                }
            }
        }
        Err(e) => Ok(ProxyResponse {
            ok: false,
            status: 0,
            data: None,
            text: None,
            error: Some(format!("连接 {service} (127.0.0.1:{port}) 失败：{e}")),
        }),
    }
}

#[tauri::command]
fn read_dot_wake_config(state: tauri::State<'_, BackendState>) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let path = PathBuf::from(&cfg.data_root)
        .join("office")
        .join("dot-wake-config.json");
    if !path.exists() {
        return Ok(serde_json::json!({
            "enabled": false,
            "from": "",
            "to": "",
            "clientId": "",
            "clientSecret": "",
            "refreshToken": ""
        }));
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string())
}

#[tauri::command]
fn write_dot_wake_config(
    state: tauri::State<'_, BackendState>,
    payload: Value,
) -> Result<(), String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let dir = PathBuf::from(&cfg.data_root).join("office");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("dot-wake-config.json");
    let serialized = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    std::fs::write(&path, serialized).map_err(|e| e.to_string())
}

#[tauri::command]
fn read_member_profiles(state: tauri::State<'_, BackendState>) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let path = PathBuf::from(&cfg.data_root)
        .join("desktop")
        .join("member-profiles.json");
    if !path.exists() {
        return Ok(serde_json::json!({}));
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    serde_json::from_str::<Value>(&raw).map_err(|e| e.to_string())
}

#[tauri::command]
fn write_member_profiles(
    state: tauri::State<'_, BackendState>,
    payload: Value,
) -> Result<(), String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let dir = PathBuf::from(&cfg.data_root).join("desktop");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join("member-profiles.json");
    let serialized = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    std::fs::write(&path, serialized).map_err(|e| e.to_string())
}

#[tauri::command]
fn save_member_avatar(
    state: tauri::State<'_, BackendState>,
    member_id: String,
    data_base64: String,
) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let safe_id: String = member_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Err("无效成员 ID".into());
    }
    let avatars_dir = PathBuf::from(&cfg.data_root).join("desktop").join("avatars");
    std::fs::create_dir_all(&avatars_dir).map_err(|e| e.to_string())?;

    let raw_b64 = data_base64
        .split_once(',')
        .map(|(_, b)| b)
        .unwrap_or(&data_base64);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw_b64.trim())
        .map_err(|e| format!("头像解码失败：{e}"))?;

    let avatar_path = avatars_dir.join(format!("{safe_id}.png"));
    std::fs::write(&avatar_path, &bytes).map_err(|e| format!("保存头像失败：{e}"))?;

    let normalized_data_url = format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&bytes)
    );
    Ok(serde_json::json!({
        "ok": true,
        "path": avatar_path.to_string_lossy().to_string(),
        "dataUrl": normalized_data_url,
    }))
}

#[tauri::command]
fn clear_member_avatar(
    state: tauri::State<'_, BackendState>,
    member_id: String,
) -> Result<(), String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let safe_id: String = member_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Ok(());
    }
    let avatar_path = PathBuf::from(&cfg.data_root)
        .join("desktop")
        .join("avatars")
        .join(format!("{safe_id}.png"));
    if avatar_path.exists() {
        let _ = std::fs::remove_file(avatar_path);
    }
    Ok(())
}

#[tauri::command]
fn save_office_md(
    state: tauri::State<'_, BackendState>,
    filename: String,
    content: String,
) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let dir = PathBuf::from(&cfg.data_root).join("office").join("md");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let safe_name: String = filename
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let final_name = if safe_name.ends_with(".md") {
        safe_name
    } else if safe_name.is_empty() {
        "message.md".to_string()
    } else {
        format!("{safe_name}.md")
    };
    let full_path = dir.join(&final_name);
    std::fs::write(&full_path, content.as_bytes()).map_err(|e| format!("写入 md 失败：{e}"))?;
    Ok(serde_json::json!({
        "ok": true,
        "path": full_path.to_string_lossy().to_string(),
        "name": final_name,
    }))
}

#[tauri::command]
fn read_office_md(path: String) -> Result<String, String> {
    let p = PathBuf::from(&path);
    std::fs::read_to_string(&p).map_err(|e| format!("读取 md 失败：{e}"))
}

#[tauri::command]
fn save_office_image(
    state: tauri::State<'_, BackendState>,
    data_base64: String,
    filename: Option<String>,
) -> Result<Value, String> {
    let cfg = state.config.lock().map_err(|e| e.to_string())?.clone();
    let dir = PathBuf::from(&cfg.data_root)
        .join("office")
        .join("attachments");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

    let raw_b64 = data_base64
        .split_once(',')
        .map(|(_, b)| b)
        .unwrap_or(&data_base64);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(raw_b64.trim())
        .map_err(|e| format!("图片解码失败：{e}"))?;

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let raw_name = filename.unwrap_or_else(|| "image.png".to_string());
    let safe_name: String = raw_name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let final_name = if safe_name.is_empty() {
        format!("img-{ts}.png")
    } else {
        format!("{ts}-{safe_name}")
    };
    let full_path = dir.join(&final_name);
    std::fs::write(&full_path, &bytes).map_err(|e| format!("写入图片失败：{e}"))?;

    Ok(serde_json::json!({
        "path": full_path.to_string_lossy().to_string(),
        "name": raw_name,
        "size": bytes.len(),
    }))
}

#[tauri::command]
fn read_image_data_url(path: String) -> Result<String, String> {
    let p = PathBuf::from(&path);
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "bmp" => "image/bmp",
        _ => return Err("不支持的图片格式".into()),
    };
    let bytes = std::fs::read(&p).map_err(|e| format!("读取图片失败：{e}"))?;
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    Ok(format!("data:{mime};base64,{b64}"))
}

#[tauri::command]
async fn run_shell_command(
    state: tauri::State<'_, BackendState>,
    command: String,
    cwd: Option<String>,
) -> Result<ShellResult, String> {
    let workdir = cwd
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| state.workspace_root.clone());

    let output = tauri::async_runtime::spawn_blocking(move || {
        #[cfg(target_os = "windows")]
        {
            let mut cmd = Command::new("powershell.exe");
            cmd.args(["-NoProfile", "-NonInteractive", "-Command", &command])
                .current_dir(&workdir)
                .creation_flags(CREATE_NO_WINDOW);
            cmd.output()
        }
        #[cfg(not(target_os = "windows"))]
        {
            Command::new("sh")
                .args(["-c", &command])
                .current_dir(&workdir)
                .output()
        }
    })
    .await
    .map_err(|e| e.to_string())?;

    match output {
        Ok(out) => Ok(ShellResult {
            ok: out.status.success(),
            code: out.status.code().unwrap_or(-1),
            stdout: String::from_utf8_lossy(&out.stdout).to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        }),
        Err(e) => Ok(ShellResult {
            ok: false,
            code: -1,
            stdout: String::new(),
            stderr: format!("执行失败：{e}"),
        }),
    }
}

#[tauri::command]
fn open_external_path(state: tauri::State<'_, BackendState>, path: String) -> Result<(), String> {
    let resolved = {
        let p = PathBuf::from(&path);
        if p.is_absolute() {
            p
        } else {
            state.workspace_root.join(p)
        }
    };
    let target = resolved.to_string_lossy().to_string();
    #[cfg(target_os = "windows")]
    {
        Command::new("cmd")
            .args(["/C", "start", "", &target])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("failed to open path: {e}"))?;
        return Ok(());
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = target;
        Err("unsupported platform".into())
    }
}

#[tauri::command]
fn win_start_drag(window: tauri::Window) -> Result<(), String> {
    window.start_dragging().map_err(|e| e.to_string())
}

#[tauri::command]
fn win_minimize(window: tauri::Window) -> Result<(), String> {
    window.minimize().map_err(|e| e.to_string())
}

#[tauri::command]
fn win_toggle_maximize(window: tauri::Window) -> Result<(), String> {
    if window.is_maximized().unwrap_or(false) {
        window.unmaximize().map_err(|e| e.to_string())
    } else {
        window.maximize().map_err(|e| e.to_string())
    }
}

#[tauri::command]
fn win_close(window: tauri::Window) -> Result<(), String> {
    window.close().map_err(|e| e.to_string())
}

use tauri::Manager;

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let workspace_root = find_workspace_root();
    let cfg = default_instance_config(&workspace_root);
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("failed to build reqwest client");

    tauri::Builder::default()
        .manage(BackendState {
            config: Mutex::new(cfg),
            client,
            workspace_root,
        })
        .setup(|app| {
            if let Some(win) = app.get_webview_window("main") {
                let _ = win.unminimize();
                let _ = win.center();
                let _ = win.show();
                let _ = win.set_focus();
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            get_instance_config,
            set_instance_config,
            resolve_workspace_paths,
            backend_request,
            read_dot_wake_config,
            write_dot_wake_config,
            read_member_profiles,
            write_member_profiles,
            save_member_avatar,
            clear_member_avatar,
            save_office_md,
            read_office_md,
            save_office_image,
            read_image_data_url,
            run_shell_command,
            open_external_path,
            win_start_drag,
            win_minimize,
            win_toggle_maximize,
            win_close
        ])
        .run(tauri::generate_context!())
        .expect("error while running UC desktop application");
}
