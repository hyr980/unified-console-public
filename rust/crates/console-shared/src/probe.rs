use crate::env::{normalize_path_for_compare, HOST};
use serde_json::Value;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeState {
    Ready,
    Foreign,
    Down,
}

#[derive(Debug, Clone)]
pub struct ProbeResult {
    pub state: ProbeState,
    pub detail: String,
    pub body: Option<Value>,
}

/// Probe `http://127.0.0.1:<port>/health`, verifying BOTH `service == expect_service`
/// AND `dataRoot` belongs to `expected_root` (prevents adopting another instance's backend).
pub async fn identify(
    client: &reqwest::Client,
    port: u16,
    expect_service: &str,
    timeout_ms: u64,
    expected_root: Option<&Path>,
) -> ProbeResult {
    let url = format!("http://{HOST}:{port}/health");
    let resp = match client
        .get(&url)
        .timeout(Duration::from_millis(timeout_ms))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return ProbeResult {
                state: ProbeState::Down,
                detail: e.to_string(),
                body: None,
            };
        }
    };
    // ⚠️ 状态码要在 `resp.json()` 之前取 —— 那个调用会 move 掉 `resp`。
    let http_code = resp.status().as_u16();
    let body: Value = match resp.json().await {
        Ok(v) => v,
        Err(e) => {
            return ProbeResult {
                state: ProbeState::Foreign,
                detail: format!("非 JSON /health：{e}"),
                body: None,
            };
        }
    };
    // ⚠️⚠️ 2026-12-06 补（复审发现，缺陷 D15）：**先看 HTTP 状态码和 `ok` 字段**。
    //
    //    原来这里拿到 JSON 就往下走，只看 `service` 和 `dataRoot`。
    //    实测：stub 返回 `HTTP 503` + `{"ok":false}`，照样被判成 `phase=ready` 并记下 backendPid。
    //    旧 Node 的 `probe.mjs` 有 `if (!r.ok)` 这层检查，Rust 版丢了。
    //
    //    后果：后端"半死"（进程在、服务不正常）时，托管会以为它好好的，
    //    既不重启也不报错，用户侧只觉得"没反应"。
    {
        if !(200..300).contains(&http_code) {
            return ProbeResult {
                state: ProbeState::Down,
                detail: format!("HTTP {http_code}（服务自报不健康）"),
                body: Some(body),
            };
        }
        // `ok:false` 也要算不健康：本项目的 /health 约定里 ok 是总闸
        if body.get("ok").and_then(|v| v.as_bool()) == Some(false) {
            return ProbeResult {
                state: ProbeState::Down,
                detail: "健康检查返回 ok:false".to_string(),
                body: Some(body),
            };
        }
    }
    let svc = body.get("service").and_then(|v| v.as_str()).unwrap_or("");
    if svc != expect_service {
        return ProbeResult {
            state: ProbeState::Foreign,
            detail: format!("自报 service={svc:?}，预期 {expect_service:?}"),
            body: Some(body),
        };
    }
    if let Some(root) = expected_root {
        let reported = body.get("dataRoot").and_then(|v| v.as_str()).unwrap_or("");
        if !reported.is_empty() {
            let norm_rep = normalize_path_for_compare(reported);
            let norm_exp = normalize_path_for_compare(&root.to_string_lossy());
            let matches = norm_rep == norm_exp
                || norm_rep.starts_with(&format!("{norm_exp}/"));
            if !matches {
                return ProbeResult {
                    state: ProbeState::Foreign,
                    detail: format!(
                        "同服务但数据根不匹配：对方={reported}，本实例={}",
                        root.display()
                    ),
                    body: Some(body),
                };
            }
        }
    }
    ProbeResult {
        state: ProbeState::Ready,
        detail: String::new(),
        body: Some(body),
    }
}
