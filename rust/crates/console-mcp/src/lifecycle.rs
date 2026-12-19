use console_shared::env::{resolve_binary, LocalLayout, Ports, HOST};
use serde_json::json;
use std::fs::{create_dir_all, OpenOptions};
use std::process::{Command, Stdio};
use std::time::Duration;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

pub fn host_lease_id(agent_id: &str) -> String {
    let who = if agent_id.trim().is_empty() {
        "anon"
    } else {
        agent_id.trim()
    };
    format!("mcp:{who}:{}", std::process::id())
}

async fn probe_supervisor_health(client: &reqwest::Client, control_port: u16) -> bool {
    let url = format!("http://{HOST}:{control_port}/health");
    match client
        .get(&url)
        .timeout(Duration::from_millis(1200))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => resp
            .json::<serde_json::Value>()
            .await
            .ok()
            .and_then(|v| v.get("service").and_then(|s| s.as_str()).map(|s| s == "console-supervisor"))
            .unwrap_or(false),
        _ => false,
    }
}

pub async fn ensure_supervisor_running(client: &reqwest::Client, ports: &Ports, layout: &LocalLayout) {
    if matches!(
        std::env::var("CONSOLE_NO_AUTO_ENSURE").ok().as_deref(),
        Some("1" | "true")
    ) {
        return;
    }
    if probe_supervisor_health(client, ports.control).await {
        return;
    }
    let Some(bin) = resolve_binary("console-supervisor") else {
        eprintln!("[console-mcp] 找不到 console-supervisor，跳过自动拉起");
        return;
    };

    let log_dir = layout.control_dir().join("logs");
    let _ = create_dir_all(&log_dir);
    let log_path = log_dir.join("supervisor.log");
    let (stdout_cfg, stderr_cfg) = match OpenOptions::new().create(true).append(true).open(&log_path) {
        Ok(file) => {
            let err_file = file.try_clone().ok();
            let out = Stdio::from(file);
            let err = err_file.map(Stdio::from).unwrap_or_else(Stdio::null);
            (out, err)
        }
        Err(_) => (Stdio::null(), Stdio::null()),
    };

    let mut cmd = Command::new(&bin);
    cmd.current_dir(&layout.repo_root)
        .stdin(Stdio::null())
        .stdout(stdout_cfg)
        .stderr(stderr_cfg)
        .env("CONSOLE_DATA_ROOT", &layout.data_root)
        .env("CONSOLE_MODELS_ROOT", &layout.models_root)
        .env("CONSOLE_PORT", ports.control.to_string())
        .env("OFFICE_PORT", ports.office.to_string())
        .env("MEM3_PORT", ports.memory.to_string())
        .env("BILI_PORT", ports.bili.to_string())
        .env("DOUYIN_PORT", ports.douyin.to_string())
        .env("GIT_PORT", ports.git.to_string());

    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        cmd.creation_flags(CREATE_NO_WINDOW | DETACHED_PROCESS);
    }

    if let Err(e) = cmd.spawn() {
        eprintln!("[console-mcp] 拉起 console-supervisor 失败：{e}");
        return;
    }

    for _ in 0..38 {
        tokio::time::sleep(Duration::from_millis(400)).await;
        if probe_supervisor_health(client, ports.control).await {
            return;
        }
    }
}

pub async fn send_lease_acquire(
    client: &reqwest::Client,
    control_port: u16,
    lease_id: &str,
    host_name: &str,
) {
    let url = format!("http://{HOST}:{control_port}/lease/acquire");
    let body = json!({
        "id": lease_id,
        "kind": "host",
        "pid": std::process::id(),
        "hostName": if host_name.trim().is_empty() { serde_json::Value::Null } else { json!(host_name.trim()) },
        "ttlMs": 60_000,
    });
    let _ = client
        .post(&url)
        .timeout(Duration::from_millis(1500))
        .json(&body)
        .send()
        .await;
}

pub async fn release_host_lease(client: &reqwest::Client, control_port: u16, lease_id: &str) {
    let url = format!("http://{HOST}:{control_port}/lease/release");
    let _ = client
        .post(&url)
        .timeout(Duration::from_millis(1200))
        .json(&json!({ "id": lease_id }))
        .send()
        .await;
}
