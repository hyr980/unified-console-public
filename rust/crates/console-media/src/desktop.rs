//! 桌面端媒体实例管理器的回环控制通道客户端。
//!
//! 桌面端启动时在 127.0.0.1 随机端口开一个只认随机 token 的 HTTP 接口，并调用
//! `POST /api/desktop/register` 把 `{url, token}` 交给本服务；桌面完全退出时 unregister。
//! 本服务不在磁盘保存这个 token。

use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct DesktopEndpoint {
    pub url: String,
    pub token: String,
}

#[derive(Default)]
pub struct DesktopLink {
    pub endpoint: Mutex<Option<DesktopEndpoint>>,
}

impl DesktopLink {
    pub fn set(&self, url: String, token: String) {
        if let Ok(mut g) = self.endpoint.lock() {
            *g = Some(DesktopEndpoint { url, token });
        }
    }
    pub fn clear(&self) {
        if let Ok(mut g) = self.endpoint.lock() {
            *g = None;
        }
    }
    pub fn current(&self) -> Option<DesktopEndpoint> {
        self.endpoint.lock().ok().and_then(|g| g.clone())
    }
}

/// 调桌面端媒体实例管理器。`cmd` 见 desktop/src-tauri/src/media.rs：
/// instances / ensure / destroy / eval / capture / probe。
pub async fn call_desktop(client: &reqwest::Client, link: &DesktopLink, cmd: &str, args: Value) -> Result<Value, (String, String)> {
    call_desktop_with_timeout(client, link, cmd, args, Duration::from_secs(20)).await
}

pub async fn call_desktop_with_timeout(
    client: &reqwest::Client,
    link: &DesktopLink,
    cmd: &str,
    args: Value,
    timeout: Duration,
) -> Result<Value, (String, String)> {
    let Some(ep) = link.current() else {
        return Err(("desktop-offline".into(), "桌面端媒体实例管理器尚未注册（桌面端离线）".into()));
    };
    let url = format!("{}/cmd", ep.url.trim_end_matches('/'));
    let resp = client
        .post(&url)
        .timeout(timeout)
        .json(&json!({ "token": ep.token, "cmd": cmd, "args": args }))
        .send()
        .await
        .map_err(|e| ("desktop-unreachable".to_string(), format!("调用桌面端失败：{e}")))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or_else(|_| json!({}));
    if status == reqwest::StatusCode::UNAUTHORIZED {
        return Err(("desktop-unauthorized".into(), "桌面端拒绝了本服务的调用（令牌不匹配）".into()));
    }
    if !status.is_success() {
        return Err(("desktop-error".into(), format!("桌面端回 HTTP {}", status.as_u16())));
    }
    if body.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        Ok(body.get("data").cloned().unwrap_or(Value::Null))
    } else {
        let code = body.get("code").and_then(|v| v.as_str()).unwrap_or("desktop-error").to_string();
        let msg = body.get("error").and_then(|v| v.as_str()).unwrap_or("桌面端返回失败").to_string();
        Err((code, msg))
    }
}
