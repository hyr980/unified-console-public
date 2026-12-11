use crate::tools::{
    catalog_response, find_bili_op, find_douyin_op, find_git_op, full_tool_def, is_known_tool,
    sniff_image_ext, tools_list_response, BILI_OPS, CATALOG_MEMORY_NAMES, DOUYIN_OPS, GIT_OPS,
    PROTOCOL_VERSION, RESIDENT_TOOLS, SERVER_NAME, SERVER_VERSION, TOOL_SCHEMA_NAME,
    VISIBLE_CORE_ORDER,
};
use base64::Engine;
use chrono::{Datelike, Local, Offset};
use console_shared::env::{read_internal_token, LocalLayout, Ports, HOST};
use console_shared::identity::normalize_agent_id;
use rand::Rng;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const MAX_IMAGE_BYTES: usize = 20 * 1024 * 1024;

#[derive(Debug)]
pub struct ToolErr {
    pub tool_code: Option<String>,
    pub message: String,
    pub status: Option<u16>,
    pub body: Option<Value>,
}

impl ToolErr {
    fn hard(code: &str, msg: impl Into<String>) -> Self {
        Self {
            tool_code: Some(code.to_string()),
            message: msg.into(),
            status: None,
            body: None,
        }
    }
}

#[derive(Clone)]
pub struct McpServer {
    pub agent_id: String,
    pub raw_agent_id: String,
    pub host_name: String,
    pub layout: LocalLayout,
    pub ports: Ports,
    pub client: reqwest::Client,
    cached_name: Arc<Mutex<String>>,
    token_cache: Arc<Mutex<(String, String)>>,
}

impl McpServer {
    pub fn from_env() -> Self {
        let raw_agent_id = std::env::var("CONSOLE_AGENT_ID").unwrap_or_default();
        let agent_id = normalize_agent_id(&raw_agent_id);
        let host_name = std::env::var("CONSOLE_HOST_NAME").unwrap_or_default().trim().to_string();
        let layout = LocalLayout::from_env();
        let ports = Ports::from_env();
        Self::new(agent_id, raw_agent_id, host_name, layout, ports)
    }

    pub fn new(
        agent_id: String,
        raw_agent_id: String,
        host_name: String,
        layout: LocalLayout,
        ports: Ports,
    ) -> Self {
        Self {
            agent_id,
            raw_agent_id,
            host_name,
            layout,
            ports,
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            cached_name: Arc::new(Mutex::new(String::new())),
            token_cache: Arc::new(Mutex::new((String::new(), String::new()))),
        }
    }

    fn control_base(&self) -> String {
        format!("http://{HOST}:{}", self.ports.control)
    }
    fn office_base(&self) -> String {
        format!("http://{HOST}:{}", self.ports.office)
    }
    fn memory_base(&self) -> String {
        format!("http://{HOST}:{}", self.ports.memory)
    }
    fn bili_base(&self) -> String {
        format!("http://{HOST}:{}", self.ports.bili)
    }
    fn douyin_base(&self) -> String {
        format!("http://{HOST}:{}", self.ports.douyin)
    }
    fn git_base(&self) -> String {
        format!("http://{HOST}:{}", self.ports.git)
    }

    async fn http_call(
        &self,
        base: &str,
        path: &str,
        method: &str,
        body: Option<Value>,
        extra_headers: &[(&str, String)],
        timeout_ms: u64,
    ) -> Result<Value, ToolErr> {
        let url = format!("{base}{path}");
        let mut req = match method {
            "POST" => self.client.post(&url),
            "DELETE" => self.client.delete(&url),
            _ => self.client.get(&url),
        };
        req = req
            .header("content-type", "application/json")
            .timeout(Duration::from_millis(timeout_ms));
        for (k, v) in extra_headers {
            req = req.header(*k, v);
        }
        if let Some(b) = body {
            req = req.json(&b);
        }
        let resp = req.send().await.map_err(|e| ToolErr {
            tool_code: None,
            message: e.to_string(),
            status: None,
            body: None,
        })?;
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        let data: Value = serde_json::from_str(&text).unwrap_or_else(|_| json!({ "raw": text }));
        if !status.is_success() {
            let msg = data
                .get("error")
                .or_else(|| data.get("message"))
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("HTTP {}", status.as_u16()));
            return Err(ToolErr {
                tool_code: None,
                message: msg,
                status: Some(status.as_u16()),
                body: Some(data),
            });
        }
        Ok(data)
    }

    async fn internal_token(&self, force: bool) -> String {
        if let Ok(env_tok) = std::env::var("CONSOLE_INTERNAL_TOKEN") {
            let t = env_tok.trim();
            if !t.is_empty() {
                return t.to_string();
            }
        }
        let mut root = String::new();
        if let Ok(st) = self
            .http_call(&self.control_base(), "/status", "GET", None, &[], 3000)
            .await
        {
            if let Some(r) = st.get("dataRoot").and_then(|v| v.as_str()) {
                root = r.to_string();
            }
        }
        if !root.is_empty() {
            let mut g = self.token_cache.lock().unwrap();
            if force || g.0 != root || g.1.is_empty() {
                let tok = read_internal_token(&PathBuf::from(&root));
                *g = (root, tok.clone());
                return tok;
            }
            return g.1.clone();
        }
        let mut g = self.token_cache.lock().unwrap();
        if g.1.is_empty() {
            let tok = read_internal_token(&self.layout.data_root);
            if !tok.is_empty() {
                *g = (self.layout.data_root.to_string_lossy().to_string(), tok.clone());
            }
            return tok;
        }
        g.1.clone()
    }

    async fn office_call_http(&self, path: &str, method: &str, body: Option<Value>) -> Result<Value, ToolErr> {
        let tok = self.internal_token(false).await;
        let mut hdrs = Vec::new();
        if !tok.is_empty() {
            hdrs.push(("x-console-internal", tok.clone()));
        }
        if !self.agent_id.is_empty() {
            hdrs.push(("x-console-agent", self.agent_id.clone()));
        }
        match self.http_call(&self.office_base(), path, method, body.clone(), &hdrs, 20000).await {
            Ok(v) => Ok(v),
            Err(e) if matches!(e.status, Some(401 | 403)) => {
                let tok2 = self.internal_token(true).await;
                if !tok2.is_empty() && tok2 != tok {
                    let mut hdrs2 = vec![("x-console-internal", tok2)];
                    if !self.agent_id.is_empty() {
                        hdrs2.push(("x-console-agent", self.agent_id.clone()));
                    }
                    return self.http_call(&self.office_base(), path, method, body, &hdrs2, 20000).await;
                }
                Err(e)
            }
            Err(e) => Err(e),
        }
    }

    async fn ensure_name(&self) -> String {
        {
            let g = self.cached_name.lock().unwrap();
            if !g.is_empty() {
                return g.clone();
            }
        }
        if self.agent_id.is_empty() {
            return String::new();
        }
        if let Ok(resp) = self.http_call(&self.control_base(), "/agents", "GET", None, &[], 5000).await {
            if let Some(arr) = resp.get("agents").and_then(|v| v.as_array()) {
                for a in arr {
                    if a.get("id").and_then(|v| v.as_str()) == Some(self.agent_id.as_str()) {
                        if let Some(nick) = a.get("nick").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                            let mut g = self.cached_name.lock().unwrap();
                            *g = nick.to_string();
                            return g.clone();
                        }
                    }
                }
            }
        }
        let mut g = self.cached_name.lock().unwrap();
        *g = self.agent_id.clone();
        g.clone()
    }

    fn mem_headers(&self) -> Vec<(&'static str, String)> {
        if self.agent_id.is_empty() {
            return Vec::new();
        }
        let mut h = vec![("x-mem3-agent", self.agent_id.clone())];
        let name = self.cached_name.lock().unwrap().clone();
        if !name.is_empty() {
            let b64 = base64::engine::general_purpose::STANDARD.encode(name.as_bytes());
            h.push(("x-mem3-agent-name-b64", b64));
        }
        h
    }

    pub async fn send_heartbeat(&self) {
        if self.agent_id.is_empty() {
            return;
        }
        let _ = self
            .office_call_http(
                "/api/call",
                "POST",
                Some(json!({
                    "memberId": self.agent_id,
                    "tool": "heartbeat",
                    "args": { "memberId": self.agent_id }
                })),
            )
            .await;
    }

    pub async fn handle_rpc(&self, msg: &Value) -> Option<Value> {
        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(|v| v.as_str()).unwrap_or("");
        let params = msg.get("params").cloned().unwrap_or_else(|| json!({}));

        if method == "notifications/initialized" || method == "initialized" {
            let srv = self.clone();
            tokio::spawn(async move {
                srv.send_heartbeat().await;
                let mut iv = tokio::time::interval(Duration::from_secs(300));
                iv.tick().await;
                loop {
                    iv.tick().await;
                    srv.send_heartbeat().await;
                }
            });
            return None;
        }

        let Some(req_id) = id else {
            return None;
        };

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": { "name": SERVER_NAME, "version": SERVER_VERSION },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({
                // ⚠️ 2026-12-09：改回瘦目录。驻留工具给完整 schema，其余只给一句话 + 参数名，
                // 完整 schema 走 tool_schema({name})。这样不依赖任何宿主的懒加载插件。
                "tools": tools_list_response(&self.agent_id, &self.layout.data_root)
            })),
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if !is_known_tool(name) {
                    Err((-32602, format!("没有这个工具：{name}")))
                } else {
                    let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    match self.dispatch_tool(name, &args).await {
                        Ok(res) => Ok(json!({
                            "content": [{ "type": "text", "text": serde_json::to_string_pretty(&res).unwrap_or_default() }],
                            "structuredContent": res,
                        })),
                        Err(e) => {
                            let code = e.tool_code.unwrap_or_else(|| {
                                if e.status.map(|s| (400..500).contains(&s)).unwrap_or(false) {
                                    "client-error".to_string()
                                } else {
                                    "backend-error".to_string()
                                }
                            });
                            let payload = json!({
                                "ok": false,
                                "code": code,
                                "error": e.message,
                                "httpStatus": e.status,
                                "detail": e.body,
                            });
                            Ok(json!({
                                "content": [{ "type": "text", "text": serde_json::to_string_pretty(&payload).unwrap_or_default() }],
                                "structuredContent": payload,
                                "isError": true,
                            }))
                        }
                    }
                }
            }
            _ => Err((-32601, format!("不支持的方法：{method}"))),
        };

        Some(match result {
            Ok(r) => json!({ "jsonrpc": "2.0", "id": req_id, "result": r }),
            Err((code, message)) => json!({ "jsonrpc": "2.0", "id": req_id, "error": { "code": code, "message": message } }),
        })
    }

    pub async fn dispatch_tool(&self, name: &str, args: &Value) -> Result<Value, ToolErr> {
        match name {
            "now" => {
                let now = Local::now();
                let wd = match now.weekday() {
                    chrono::Weekday::Sun => "日",
                    chrono::Weekday::Mon => "一",
                    chrono::Weekday::Tue => "二",
                    chrono::Weekday::Wed => "三",
                    chrono::Weekday::Thu => "四",
                    chrono::Weekday::Fri => "五",
                    chrono::Weekday::Sat => "六",
                };
                let off_sec = now.offset().fix().local_minus_utc();
                let sign = if off_sec >= 0 { "+" } else { "-" };
                let abs = off_sec.abs();
                let utc_offset = format!("UTC{sign}{:02}:{:02}", abs / 3600, (abs % 3600) / 60);
                let local = format!(
                    "{:04}-{:02}-{:02} 星期{wd} {}",
                    now.year(),
                    now.month(),
                    now.day(),
                    now.format("%H:%M:%S")
                );
                Ok(json!({
                    "ok": true,
                    "local": local,
                    "iso": now.to_rfc3339(),
                    "utcOffset": utc_offset,
                    "epochMs": now.timestamp_millis(),
                    "text": format!("{local}（{utc_offset}）"),
                }))
            }
            "console_status" => self.http_call(&self.control_base(), "/status", "GET", None, &[], 20000).await,
            "console_ensure" => self.http_call(&self.control_base(), "/ensure", "POST", None, &[], 25000).await,
            "console_list_agents" => self.http_call(&self.control_base(), "/agents", "GET", None, &[], 20000).await,
            "console_whoami" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID，无法确定我是谁" }));
                }
                let agents = self.http_call(&self.control_base(), "/agents", "GET", None, &[], 20000).await?;
                let me = agents
                    .get("agents")
                    .and_then(|v| v.as_array())
                    .and_then(|a| a.iter().find(|x| x.get("id").and_then(|i| i.as_str()) == Some(self.agent_id.as_str())))
                    .cloned();
                let Some(me) = me else {
                    return Ok(json!({ "ok": false, "code": "unknown-agent", "error": format!("我没有在控制面注册：{}", self.agent_id) }));
                };
                let b = self.http_call(&self.control_base(), "/bindings", "GET", None, &[], 20000).await?;
                let mine: Vec<Value> = b
                    .get("bindings")
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter(|x| x.get("agentId").and_then(|i| i.as_str()) == Some(self.agent_id.as_str()))
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                Ok(json!({ "ok": true, "agent": me, "bindings": mine }))
            }
            "open_account" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let mut ctrl_body = json!({
                    "id": self.agent_id,
                    "nick": args.get("nick"),
                    "model": args.get("model"),
                });
                if !self.host_name.is_empty() {
                    ctrl_body["hostName"] = json!(self.host_name);
                }
                let ctrl_res = self.http_call(&self.control_base(), "/agents", "POST", Some(ctrl_body), &[], 20000).await;
                let ctrl_step = match ctrl_res {
                    Ok(a) => json!({ "ok": a.get("ok").and_then(|v| v.as_bool()).unwrap_or(true), "agent": a.get("agent") }),
                    Err(e) => {
                        return Ok(json!({
                            "ok": false,
                            "agentId": self.agent_id,
                            "steps": { "control": { "ok": false, "error": e.message, "httpStatus": e.status, "code": e.body.as_ref().and_then(|b| b.get("code")) } },
                            "error": format!("开户没成：控制面没认下这个身份（{}）。身份没过就一个字节都不写 —— 办公室卡和永久层都没动。", e.message),
                        }));
                    }
                };
                let off_step = match self
                    .office_call_http(
                        "/api/call",
                        "POST",
                        Some(json!({
                            "memberId": self.agent_id,
                            "tool": "open_account",
                            "args": { "memberId": self.agent_id, "nick": args.get("nick"), "model": args.get("model") }
                        })),
                    )
                    .await
                {
                    Ok(c) => json!({ "ok": c.get("ok").and_then(|v| v.as_bool()).unwrap_or(false), "card": c.get("data").and_then(|d| d.get("card")) }),
                    Err(e) => json!({ "ok": false, "error": e.message }),
                };
                let mem_step = match self
                    .http_call(&self.memory_base(), "/account/open", "POST", Some(json!({})), &self.mem_headers(), 20000)
                    .await
                {
                    Ok(m) => m,
                    Err(e) => json!({ "ok": false, "error": e.message }),
                };
                let all_ok = ctrl_step["ok"] == true && off_step["ok"] == true && mem_step["ok"] == true;
                Ok(json!({
                    "ok": all_ok,
                    "agentId": self.agent_id,
                    "steps": { "control": ctrl_step, "office": off_step, "memory": mem_step },
                }))
            }
            "console_register_session" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let mut body = args.clone();
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("agentId".into(), json!(self.agent_id));
                }
                self.http_call(&self.control_base(), "/sessions", "POST", Some(body), &[], 20000).await
            }
            "console_list_sessions" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let q = format!("/sessions?agentId={}", urlencoding::encode(&self.agent_id));
                self.http_call(&self.control_base(), &q, "GET", None, &[], 20000).await
            }
            "console_bind_session" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let mut body = args.clone();
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("agentId".into(), json!(self.agent_id));
                }
                self.http_call(&self.control_base(), "/bindings", "POST", Some(body), &[], 20000).await
            }
            "console_unbind_session" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let mut body = args.clone();
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("agentId".into(), json!(self.agent_id));
                }
                self.http_call(&self.control_base(), "/bindings", "DELETE", Some(body), &[], 20000).await
            }
            "console_remove_agent" => {
                let target = args.get("agentId").and_then(|v| v.as_str()).unwrap_or("");
                if target.is_empty() {
                    return Ok(json!({ "ok": false, "code": "id-required", "error": "要删哪个 agent？agentId 必填" }));
                }
                let qs = if args.get("force").and_then(|v| v.as_bool()) == Some(true) { "?force=1" } else { "" };
                let path = format!("/agents/{}{qs}", urlencoding::encode(target));
                match self.http_call(&self.control_base(), &path, "DELETE", None, &[], 20000).await {
                    Ok(v) => Ok(v),
                    Err(e) => {
                        let mut out = json!({
                            "ok": false,
                            "code": e.body.as_ref().and_then(|b| b.get("code")).and_then(|v| v.as_str()).unwrap_or("http-error"),
                            "error": e.message,
                            "status": e.status,
                        });
                        if let Some(b) = &e.body {
                            if let Some(s) = b.get("sessions") {
                                out["sessions"] = s.clone();
                            }
                            if let Some(bd) = b.get("bindings") {
                                out["bindings"] = bd.clone();
                            }
                        }
                        Ok(out)
                    }
                }
            }
            "memory_search" => {
                let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("");
                let want = args.get("topK").and_then(|v| v.as_u64()).unwrap_or(5);
                let category = args.get("category").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
                let domain = args.get("domain").and_then(|v| v.as_str()).unwrap_or("memory");
                let mine_param = args.get("mine").and_then(|v| v.as_bool());
                let mine = if (domain == "handover" || domain == "all") && mine_param != Some(false) {
                    "1"
                } else {
                    "0"
                };
                let req_topk = if category.is_some() { 20 } else { want };
                let mut qs = format!(
                    "/recall?q={}&topK={req_topk}&domain={}&mine={mine}",
                    urlencoding::encode(query),
                    urlencoding::encode(domain)
                );
                if let Some(m) = args.get("mode").and_then(|v| v.as_str()) {
                    qs.push_str(&format!("&mode={}", urlencoding::encode(m)));
                }
                let mut r = self.http_call(&self.memory_base(), &qs, "GET", None, &self.mem_headers(), 20000).await?;
                if let Some(cat) = category {
                    if let Some(items) = r.get("items").and_then(|v| v.as_array()) {
                        let kept: Vec<Value> = items
                            .iter()
                            .filter(|i| i.get("category").and_then(|v| v.as_str()) == Some(cat))
                            .take(want as usize)
                            .cloned()
                            .collect();
                        r["items"] = json!(kept);
                        r["categoryFilter"] = json!(cat);
                    }
                }
                Ok(r)
            }
            "memory_get" => {
                let mut params = Vec::new();
                if let Some(id) = args.get("id").and_then(|v| v.as_i64()) {
                    params.push(format!("id={id}"));
                }
                if let Some(t) = args.get("title").and_then(|v| v.as_str()) {
                    params.push(format!("title={}", urlencoding::encode(t)));
                }
                if let Some(d) = args.get("domain").and_then(|v| v.as_str()) {
                    params.push(format!("domain={}", urlencoding::encode(d)));
                }
                let path = format!("/get?{}", params.join("&"));
                self.http_call(&self.memory_base(), &path, "GET", None, &self.mem_headers(), 20000).await
            }
            "memory_list" => {
                let mut params = Vec::new();
                if args.get("categories").and_then(|v| v.as_bool()) == Some(true) {
                    params.push("categories=1".to_string());
                }
                if let Some(c) = args.get("category").and_then(|v| v.as_str()) {
                    params.push(format!("category={}", urlencoding::encode(c)));
                }
                if let Some(d) = args.get("domain").and_then(|v| v.as_str()) {
                    params.push(format!("domain={}", urlencoding::encode(d)));
                }
                if let Some(l) = args.get("limit").and_then(|v| v.as_u64()) {
                    params.push(format!("limit={l}"));
                }
                if let Some(mine) = args.get("mine").and_then(Value::as_bool) {
                    params.push(format!("mine={mine}"));
                }
                if let Some(ws) = args.get("workspace").and_then(Value::as_str) {
                    params.push(format!("workspace={}", urlencoding::encode(ws)));
                }
                let path = format!("/list?{}", params.join("&"));
                self.http_call(&self.memory_base(), &path, "GET", None, &self.mem_headers(), 20000).await
            }
            "memory_write" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID，不能署名写入" }));
                }
                let name = self.ensure_name().await;
                let mut body = args.clone();
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("by".into(), json!(self.agent_id));
                }
                match self
                    .http_call(&self.memory_base(), "/remember", "POST", Some(body), &self.mem_headers(), 20000)
                    .await
                {
                    Ok(mut r) => {
                        if let Some(obj) = r.as_object_mut() {
                            obj.insert("authorId".into(), json!(self.agent_id));
                            obj.insert("authorName".into(), json!(name));
                        }
                        Ok(r)
                    }
                    Err(e) if e.message.contains("类目") && e.message.contains("不存在") => Ok(json!({
                        "ok": false,
                        "code": "unknown-category",
                        "error": e.message,
                        "hint": "这个类目还不存在。要么先不传 category 让后端自己归类，要么明确要新建就重发并带 createCategory=true。",
                    })),
                    Err(e) => Err(e),
                }
            }
            "memory_edit" => {
                let id = args.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
                let mut body = args.clone();
                let explicit_ver = args.get("expectedVersion").and_then(|v| v.as_i64());
                let mut used_ver = explicit_ver;
                if explicit_ver.is_none() {
                    if let Ok(cur) = self
                        .http_call(&self.memory_base(), &format!("/get?id={id}"), "GET", None, &self.mem_headers(), 10000)
                        .await
                    {
                        if let Some(v) = cur.get("version").and_then(|x| x.as_i64()) {
                            body["expectedVersion"] = json!(v);
                            used_ver = Some(v);
                        }
                    }
                }
                body["by"] = json!(if self.agent_id.is_empty() { "unknown" } else { &self.agent_id });
                match self
                    .http_call(&self.memory_base(), "/edit", "POST", Some(body), &self.mem_headers(), 20000)
                    .await
                {
                    Ok(mut r) => {
                        r["locked"] = json!(explicit_ver.is_some());
                        r["usedVersion"] = json!(used_ver);
                        Ok(r)
                    }
                    Err(e) if e.status == Some(409) => {
                        let b = e.body.unwrap_or_else(|| json!({}));
                        Ok(json!({
                            "ok": false,
                            "code": b.get("code").and_then(|v| v.as_str()).unwrap_or("version-conflict"),
                            "error": e.message,
                            "current": b.get("current"),
                        }))
                    }
                    Err(e) => Err(e),
                }
            }
            "memory_budget" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let new_chars = args.get("newChars");
                let reset = args.get("reset").and_then(|v| v.as_bool()).unwrap_or(false);
                if new_chars.is_none() && !reset {
                    return self.http_call(&self.memory_base(), "/agent/budget", "GET", None, &self.mem_headers(), 20000).await;
                }
                let body = if reset { json!({ "reset": true }) } else { json!({ "chars": new_chars }) };
                match self.http_call(&self.memory_base(), "/agent/budget", "POST", Some(body), &self.mem_headers(), 20000).await {
                    Ok(v) => Ok(v),
                    Err(e) if e.status == Some(400) => {
                        let b = e.body.unwrap_or_else(|| json!({}));
                        Ok(json!({ "ok": false, "code": b.get("code").unwrap_or(&json!("bad-budget")), "error": e.message, "range": b.get("range") }))
                    }
                    Err(e) => Err(e),
                }
            }
            "pool_write" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let name = self.ensure_name().await;
                let mut body = args.clone();
                body["by"] = json!(self.agent_id);
                let mut r = self.http_call(&self.memory_base(), "/pool", "POST", Some(body), &self.mem_headers(), 20000).await?;
                r["authorId"] = json!(self.agent_id);
                r["authorName"] = json!(name);
                Ok(r)
            }
            "pool_search" => {
                let mut params = Vec::new();
                for k in ["workspace", "kind", "q", "limit"] {
                    if let Some(v) = args.get(k) {
                        if let Some(s) = v.as_str() {
                            params.push(format!("{k}={}", urlencoding::encode(s)));
                        } else if let Some(n) = v.as_u64() {
                            params.push(format!("{k}={n}"));
                        }
                    }
                }
                let path = format!("/pool?{}", params.join("&"));
                self.http_call(&self.memory_base(), &path, "GET", None, &self.mem_headers(), 20000).await
            }
            "feel" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let mut s = args.get("strength").or_else(|| args.get("intensity")).and_then(|v| v.as_f64()).unwrap_or(0.55);
                if !s.is_finite() || s <= 0.0 { s = 0.55; }
                if s > 1.0 { s = 1.0; }
                let scope = match args.get("scope").and_then(|v| v.as_str()) {
                    Some("relation") => "relation",
                    Some("self") => "self",
                    _ => "task",
                };
                let reason = args
                    .get("causeZh")
                    .or_else(|| args.get("reason"))
                    .and_then(|v| v.as_str());
                let explicit_emotion = args.get("emotion").and_then(|v| v.as_str()).map(str::trim).filter(|v| !v.is_empty());
                let payload = if let Some(em) = explicit_emotion {
                    json!({
                        "emotion": em,
                        "intensity": s,
                        "scope": scope,
                        "causeZh": reason,
                        "source": "explicit_feel",
                        "checkKey": args.get("checkKey").or_else(|| args.get("taskKey")),
                    })
                } else {
                    let who = args.get("who").and_then(|v| v.as_str()).unwrap_or("");
                    if !matches!(who, "self" | "other" | "circumstance") {
                        return Ok(json!({ "ok": false, "code": "bad-who", "error": "需传 emotion（10种情绪之一）或 who(self/other/circumstance) + good" }));
                    }
                    let Some(good) = args.get("good").and_then(|v| v.as_bool()) else {
                        return Ok(json!({ "ok": false, "code": "bad-good", "error": "good 必须是 true / false" }));
                    };
                    let en = if good {
                        if who == "self" { "pride" } else { "gratitude" }
                    } else if who == "self" {
                        "remorse"
                    } else if who == "other" {
                        "anger"
                    } else {
                        "annoyance"
                    };
                    let valence = if good { s } else { -s };
                    let arousal = if good { s * 0.5 } else { (s * 0.8).min(1.0) };
                    json!({
                        "en": en,
                        "importance": s,
                        "valence": valence,
                        "arousal": arousal,
                        "owner": "self",
                        "scope": scope,
                        "causeZh": reason.map(|r| r.chars().take(80).collect::<String>()),
                        "cause": reason.map(|r| r.chars().take(80).collect::<String>()),
                        "source": "explicit_feel",
                    })
                };
                self.http_call(
                    &self.memory_base(),
                    "/emotion2/event",
                    "POST",
                    Some(payload),
                    &self.mem_headers(),
                    20000,
                )
                .await
            }
            "memory_call" => {
                let target = args.get("tool").and_then(|v| v.as_str()).unwrap_or("").trim();
                if target.is_empty() {
                    return Err(ToolErr::hard("bad-args", "必须给 tool（要调哪个工具）"));
                }
                let allowed = CATALOG_MEMORY_NAMES.contains(&target)
                    || (VISIBLE_CORE_ORDER.contains(&target)
                        && (target.starts_with("memory_") || target.starts_with("pool_") || target == "feel"));
                if !allowed {
                    return Err(ToolErr::hard("bad-args", format!("memory_call 不放行 {target}")));
                }
                let inner_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
                Box::pin(self.dispatch_tool(target, &inner_args)).await
            }
            "office_members" => {
                let caller = if self.agent_id.is_empty() { "boss" } else { &self.agent_id };
                self.office_call_http("/api/call", "POST", Some(json!({ "memberId": caller, "tool": "get_members", "args": {} }))).await
            }
            "office_send" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID，不能发消息" }));
                }
                let rnd: u32 = rand::thread_rng().gen();
                let env = json!({
                    "id": format!("msg-{}-{rnd:06x}", chrono::Utc::now().timestamp_millis()),
                    "source": self.agent_id,
                    "specversion": "1.0",
                    "type": args.get("type"),
                    "to": args.get("to"),
                    "data": args.get("data"),
                });
                self.office_call_http("/api/message", "POST", Some(json!({ "memberId": self.agent_id, "envelope": env }))).await
            }
            "office_call" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let tool = args.get("tool").and_then(|v| v.as_str()).unwrap_or("");
                if self.agent_id == "fish" && tool == "reply" {
                    let recipient = args
                        .get("to")
                        .or_else(|| args.get("args").and_then(|a| a.get("to")))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    let reply_text = args
                        .get("text")
                        .or_else(|| args.get("args").and_then(|a| a.get("text")))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .trim();
                    if recipient.is_empty() || reply_text.is_empty() {
                        return Ok(json!({ "ok": false, "code": "invalid-arguments", "error": "请填写收件人 to 和正文 text" }));
                    }
                    return Box::pin(self.dispatch_tool(
                        "office_send",
                        &json!({ "to": [recipient], "type": "chat.message", "data": { "text": reply_text } }),
                    ))
                    .await;
                }
                let inner_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
                self.office_call_http("/api/call", "POST", Some(json!({ "memberId": self.agent_id, "tool": tool, "args": inner_args }))).await
            }
            "office_tools" => self.office_call_http("/api/tools", "GET", None).await,
            "office_send_image" => {
                if self.agent_id.is_empty() {
                    return Err(ToolErr::hard("no-identity", "本进程没有配置 CONSOLE_AGENT_ID，不能发消息"));
                }
                let Some(to) = args.get("to").and_then(|v| v.as_array()).filter(|a| !a.is_empty()) else {
                    return Err(ToolErr::hard("bad-args", "to 必须是非空数组（收件人 id，或 [\"@all\"]）"));
                };
                let fp = args.get("filePath").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty());
                let b64 = args.get("base64").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty());
                let iurl = args.get("imageUrl").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty());
                let given = [fp.is_some(), b64.is_some(), iurl.is_some()].iter().filter(|&&b| b).count();
                if given != 1 {
                    return Err(ToolErr::hard("bad-args", "必须且只能给 filePath / base64 / imageUrl 三者之一"));
                }
                let bytes = if let Some(p) = fp {
                    let meta = std::fs::metadata(p.trim()).map_err(|e| ToolErr::hard("client-error", format!("读文件失败：{e}")))?;
                    if !meta.is_file() {
                        return Err(ToolErr::hard("bad-args", format!("不是文件：{p}")));
                    }
                    if meta.len() as usize > MAX_IMAGE_BYTES {
                        return Err(ToolErr::hard("too-large", "图片超过 20MB 上限"));
                    }
                    std::fs::read(p.trim()).map_err(|e| ToolErr::hard("client-error", e.to_string()))?
                } else if let Some(raw) = b64 {
                    let payload = if let Some(idx) = raw.find(',') {
                        if raw.starts_with("data:") { &raw[idx + 1..] } else { raw }
                    } else {
                        raw
                    };
                    base64::engine::general_purpose::STANDARD
                        .decode(payload.trim())
                        .map_err(|e| ToolErr::hard("not-an-image", format!("base64 解码失败：{e}")))?
                } else {
                    let resp = self
                        .client
                        .get(iurl.unwrap().trim())
                        .timeout(Duration::from_secs(15))
                        .send()
                        .await
                        .map_err(|e| ToolErr::hard("client-error", format!("下载失败：{e}")))?;
                    if !resp.status().is_success() {
                        return Err(ToolErr::hard("client-error", format!("下载失败 HTTP {}", resp.status().as_u16())));
                    }
                    resp.bytes().await.map_err(|e| ToolErr::hard("client-error", e.to_string()))?.to_vec()
                };
                if bytes.is_empty() {
                    return Err(ToolErr::hard("bad-args", "图片内容为空"));
                }
                if bytes.len() > MAX_IMAGE_BYTES {
                    return Err(ToolErr::hard("too-large", "图片超过 20MB 上限"));
                }
                let Some(ext) = sniff_image_ext(&bytes) else {
                    return Err(ToolErr::hard("not-an-image", "这段字节不像 png/jpg/gif/bmp/webp（按文件头判断）"));
                };
                let root = self
                    .http_call(&self.control_base(), "/status", "GET", None, &[], 3000)
                    .await
                    .ok()
                    .and_then(|st| st.get("dataRoot").and_then(|v| v.as_str()).map(PathBuf::from))
                    .unwrap_or_else(|| self.layout.data_root.clone());
                let attach_dir = root.join("office").join("attachments");
                std::fs::create_dir_all(&attach_dir).map_err(|e| ToolErr::hard("backend-error", e.to_string()))?;
                let rnd: u32 = rand::thread_rng().gen();
                let fname = format!("{}-{}-{rnd:06x}{ext}", self.agent_id, Local::now().format("%Y%m%d-%H%M%S"));
                let dest = attach_dir.join(&fname);
                std::fs::write(&dest, &bytes).map_err(|e| ToolErr::hard("backend-error", e.to_string()))?;
                let dest_str = dest.to_string_lossy().to_string();
                let header = args.get("text").and_then(|v| v.as_str()).unwrap_or("").trim();
                let body_text = if header.is_empty() { dest_str.clone() } else { format!("{header}\n{dest_str}") };
                let mtype = args.get("type").and_then(|v| v.as_str()).unwrap_or("chat.message");
                let mut r = Box::pin(self.dispatch_tool(
                    "office_send",
                    &json!({ "to": to, "type": mtype, "data": { "text": body_text } }),
                ))
                .await?;
                r["image"] = json!({ "path": dest_str, "bytes": bytes.len(), "ext": ext });
                Ok(r)
            }
            "bili_call" => {
                let op = args.get("op").and_then(|v| v.as_str()).unwrap_or("");
                let Some(def) = find_bili_op(op) else {
                    return Err(ToolErr::hard("bad-args", format!("没有这个操作：{op}")));
                };
                let mut body = args.get("args").cloned().unwrap_or_else(|| json!({}));
                if def.per_agent {
                    if self.agent_id.is_empty() {
                        return Err(ToolErr::hard("no-identity", format!("操作 {op} 需要身份，本进程没有 CONSOLE_AGENT_ID")));
                    }
                    body["agentId"] = json!(self.agent_id);
                }
                if def.self_sender {
                    if self.agent_id.is_empty() {
                        return Err(ToolErr::hard("no-identity", format!("操作 {op} 要署名，本进程没有 CONSOLE_AGENT_ID")));
                    }
                    let nick = self.ensure_name().await;
                    body["sender"] = json!({ "id": self.agent_id, "nick": nick });
                }
                let req_body = if def.method == "GET" { None } else { Some(body) };
                self.http_call(&self.bili_base(), def.path, def.method, req_body, &[], 20000).await
            }
            "bili_ops" => {
                let ops: Vec<Value> = BILI_OPS
                    .iter()
                    .map(|d| {
                        json!({
                            "op": d.op,
                            "what": d.what,
                            "args": d.args,
                            "needsLogin": d.needs_login,
                            "perAgent": d.per_agent,
                            "selfSender": d.self_sender,
                        })
                    })
                    .collect();
                let backend = match self.http_call(&self.bili_base(), "/api/status", "GET", None, &[], 3000).await {
                    Ok(r) => json!({ "ok": true, "credential": r.get("credential") }),
                    Err(e) => json!({ "ok": false, "error": e.message }),
                };
                Ok(json!({
                    "ok": true,
                    "count": ops.len(),
                    "ops": ops,
                    "hint": "调法：bili_call({op:\"video\", args:{bvid:\"BV1xx\"}})。bvid 和 url 二选一，给哪个都行。",
                    "backend": backend,
                }))
            }
            "douyin_call" => {
                let op = args.get("op").and_then(|v| v.as_str()).unwrap_or("");
                let Some(def) = find_douyin_op(op) else {
                    return Err(ToolErr::hard("bad-args", format!("没有这个操作：{op}")));
                };
                let body = args.get("args").cloned().unwrap_or_else(|| json!({}));
                let req_body = if def.method == "GET" { None } else { Some(body) };
                self.http_call(&self.douyin_base(), def.path, def.method, req_body, &[], 20000).await
            }
            "douyin_ops" => {
                let ops: Vec<Value> = DOUYIN_OPS
                    .iter()
                    .map(|d| {
                        json!({
                            "op": d.op,
                            "what": d.what,
                            "args": d.args,
                            "needsLogin": d.needs_login,
                        })
                    })
                    .collect();
                let backend = match self.http_call(&self.douyin_base(), "/api/status", "GET", None, &[], 3000).await {
                    Ok(r) => json!({ "ok": true, "cli": r.get("cli"), "config": r.get("config") }),
                    Err(e) => json!({ "ok": false, "error": e.message }),
                };
                Ok(json!({
                    "ok": true,
                    "count": ops.len(),
                    "ops": ops,
                    "hint": "调法：douyin_call({op:\"auth_status\"}) 或 douyin_call({op:\"search_video\", args:{keyword:\"VR\"}})。",
                    "backend": backend,
                }))
            }
            "git_call" => {
                let op = args.get("op").and_then(|v| v.as_str()).unwrap_or("");
                let Some(def) = find_git_op(op) else {
                    return Err(ToolErr::hard("bad-args", format!("没有这个操作：{op}")));
                };
                // ⚠️ 2026-12-11 复审（H1）：console-git 的非 GET 路由要 `x-console-internal`
                // 凭条（同机其他用户进程连得进来，登记表挡不住它们）。MCP 是「本机合法
                // 调用方」，读一次凭条就带上；读不到（单机独立跑、没控制面）就照旧空着，
                // 后端那边同样允许无凭条模式，两边口径一致。
                let tok = self.internal_token(false).await;
                let mut git_hdrs: Vec<(&str, String)> = Vec::new();
                if !tok.is_empty() {
                    git_hdrs.push(("x-console-internal", tok));
                }
                if def.method == "GET" {
                    // ⚠️ Git 的只读 op 参数走 query string（GET），不是 JSON body —— 后端接口是
                    // `GET /api/graph?repo=…&limit=…` 这种形状（跟 bili/douyin 不同）。
                    let mut qs: Vec<String> = Vec::new();
                    if let Some(m) = args.get("args").and_then(|v| v.as_object()) {
                        for (k, v) in m {
                            let val = match v {
                                Value::String(s) => s.clone(),
                                other => other.to_string(),
                            };
                            qs.push(format!("{}={}", k, urlencoding::encode(&val)));
                        }
                    }
                    let path = if qs.is_empty() {
                        def.path.to_string()
                    } else {
                        format!("{}?{}", def.path, qs.join("&"))
                    };
                    return self
                        .http_call(&self.git_base(), &path, def.method, None, &git_hdrs, 30000)
                        .await;
                }

                // ── 写操作（2026-12-09 补）：走 JSON body ──
                let mut body = args.get("args").cloned().unwrap_or_else(|| json!({}));
                if !body.is_object() {
                    return Err(ToolErr::hard("bad-args", "args 要是一个对象"));
                }
                if def.per_agent {
                    // ⚠️ 身份由 MCP 自己注入，调用方传的一律覆盖 ——
                    // 署名是「谁在 UC 里干的」，不能由调用方自己填。
                    if self.agent_id.is_empty() {
                        return Ok(json!({
                            "ok": false,
                            "code": "no-identity",
                            "error": "本进程没有配置 CONSOLE_AGENT_ID，UC 里不能提交/推送",
                        }));
                    }
                    let agents = self.http_call(&self.control_base(), "/agents", "GET", None, &[], 20000).await?;
                    let me = agents
                        .get("agents")
                        .and_then(|v| v.as_array())
                        .and_then(|a| a.iter().find(|x| x.get("id").and_then(|i| i.as_str()) == Some(self.agent_id.as_str())))
                        .cloned();
                    let Some(me) = me else {
                        return Ok(json!({
                            "ok": false,
                            "code": "unknown-agent",
                            "error": format!("我没有在控制面注册：{}", self.agent_id),
                        }));
                    };
                    let name = me
                        .get("name")
                        .or_else(|| me.get("nick"))
                        .and_then(|v| v.as_str())
                        .unwrap_or(&self.agent_id)
                        .to_string();
                    if let Some(o) = body.as_object_mut() {
                        o.insert("agentId".into(), json!(self.agent_id));
                        o.insert("agentName".into(), json!(name));
                    }
                }
                // ⚠️ 2026-12-10 dot #1343：**不替调用方自动确认** ——
                //    push 的二次确认必须由调用方在 args 里显式传 confirm:true；
                //    没传就让它如实返回 need-confirm（别把「谁确认的」糊掉）。
                self.http_call(&self.git_base(), def.path, def.method, Some(body), &git_hdrs, 60000).await
            }
            "git_ops" => {
                let ops: Vec<Value> = GIT_OPS
                    .iter()
                    .map(|d| {
                        json!({
                            "op": d.op,
                            "what": d.what,
                            "args": d.args,
                            "method": d.method,
                        })
                    })
                    .collect();
                let backend = match self.http_call(&self.git_base(), "/health", "GET", None, &[], 3000).await {
                    Ok(_) => json!({ "ok": true }),
                    Err(e) => json!({
                        "ok": false,
                        "error": e.message,
                        "hint": "Git 板块默认不启动；要启用设 CONSOLE_ENABLE_GIT=1 后重启控制面。",
                    }),
                };
                Ok(json!({
                    "ok": true,
                    "count": ops.len(),
                    "ops": ops,
                    "hint": "调法：git_call({op:\"repos\"}) 或 git_call({op:\"graph\", args:{repo:\"D:/path\", limit:200}})。repo 必须是已登记的仓库。",
                    "note": "写操作（commit / branch_* / merge* / pull / push）的身份由 MCP 自己注入，调用方传的 agentId 一律覆盖。",
                    "backend": backend,
                }))
            }
            "console_catalog" => {
                let group = args.get("group").and_then(|v| v.as_str());
                catalog_response(group, &self.layout.data_root)
                    .map_err(|(code, msg)| ToolErr::hard(&code, msg))
            }
            TOOL_SCHEMA_NAME => {
                // ⚠️ 2026-12-09：瘦目录的配套查询。tools/list 只给摘要，完整 schema 在这里按需取。
                let want = args.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                if want.is_empty() {
                    // 不传名字：列出全部工具名 + 是否驻留，方便模型知道有什么
                    let names: Vec<Value> = tools_list_response(&self.agent_id, &self.layout.data_root)
                        .iter()
                        .map(|t| {
                            let n = t.get("name").and_then(|v| v.as_str()).unwrap_or("");
                            json!({
                                "name": n,
                                "resident": RESIDENT_TOOLS.contains(&n),
                            })
                        })
                        .collect();
                    return Ok(json!({
                        "ok": true,
                        "tools": names,
                        "note": "resident=true 的工具在 tools/list 里就带完整 schema；其余的用 tool_schema({name}) 查。",
                    }));
                }
                let Some(def) = full_tool_def(&self.agent_id, &self.layout.data_root, want) else {
                    return Err(ToolErr::hard("unknown-tool", format!("没有这个工具：{want}")));
                };
                Ok(json!({
                    "ok": true,
                    "name": want,
                    "resident": RESIDENT_TOOLS.contains(&want),
                    "tool": def,
                }))
            }
            "console_switch_session" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let mut host_port = std::env::var("CONSOLE_HOST_PORT").unwrap_or_default().trim().to_string();
                if host_port.is_empty() {
                    if let Ok(a) = self.http_call(&self.control_base(), "/agents", "GET", None, &[], 5000).await {
                        if let Some(me) = a.get("agents").and_then(|v| v.as_array()).and_then(|arr| {
                            arr.iter().find(|x| x.get("id").and_then(|i| i.as_str()) == Some(self.agent_id.as_str()))
                        }) {
                            if let Some(hosts) = me.get("hosts").and_then(|v| v.as_object()) {
                                if let Some((h, _)) = hosts.iter().max_by_key(|(_, rec)| {
                                    rec.get("lastSeenAt").and_then(|v| v.as_str()).unwrap_or("").to_string()
                                }) {
                                    host_port = h.clone();
                                }
                            }
                        }
                    }
                }
                if host_port.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-host-endpoint", "error": format!("找不到 {} 的宿主端点", self.agent_id) }));
                }
                let tok = self.internal_token(false).await;
                let base = if host_port.starts_with("http://") || host_port.starts_with("https://") {
                    host_port.clone()
                } else {
                    format!("http://{host_port}")
                };
                let body = json!({
                    "agentId": self.agent_id,
                    "workspace": args.get("workspace").and_then(|v| v.as_str()).unwrap_or(""),
                    "fromSessionId": args.get("fromSessionId").and_then(|v| v.as_str()).unwrap_or(""),
                });
                match self
                    .http_call(&base, "/console/switch-session", "POST", Some(body), &[("x-console-internal", tok)], 30000)
                    .await
                {
                    Ok(mut d) => {
                        d["hostPort"] = json!(host_port);
                        Ok(d)
                    }
                    Err(e) => Ok(json!({ "ok": false, "code": "host-unreachable", "hostPort": host_port, "error": e.message })),
                }
            }
            _ => Err(ToolErr::hard("unknown-tool", format!("没有这个工具：{name}"))),
        }
    }
}
