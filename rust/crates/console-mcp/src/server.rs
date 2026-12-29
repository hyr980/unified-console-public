use crate::garden::{self, GardenCtx, ImageBlock};
use crate::tools::{
    catalog_response_with_garden, find_git_op, find_media_op,
    is_known_tool_gated, is_resident_for, resident_names_for, sniff_image_ext,
    tools_list_response_with_garden, CATALOG_MEMORY_NAMES,
    CONSOLE_TOOLS, GARDEN_POOL_WRITE, GARDEN_PRESENCE, GARDEN_READ, GARDEN_READ_FIELDS,
    GARDEN_WRITE, GIT_OPS, PROTOCOL_VERSION, SERVER_NAME, SERVER_VERSION, TOOL_SCHEMA_NAME,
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

// ---------------------------------------------------------------------------
// VR 花园：转发层用的类型与纯函数
// ---------------------------------------------------------------------------

/// 一次 `tools/call` 的结果。
///
/// ⚠️ 引入它的唯一目的是**多块 content**：MCP 协议允许一次工具结果里既有文字
/// 又有图片块，而现有 `dispatch_tool` 的返回类型是 `Value`（只能装一个文字块）。
/// 为了不给全部工具改签名（那会牵动每一个分支、风险极大），这里只让花园两条
/// 读/写工具走 [`VisibleResult`]，其余工具原样返回 `Value` 再包一层纯文字块。
///
/// **普通工具 100% 保持原来的纯 text 返回**是硬要求，见 `handle_rpc` 里的注释。
#[derive(Debug, Clone)]
pub struct VisibleResult {
    /// 结构化结果（`structuredContent`，宿主与程序化消费方仍能读到）。
    pub value: Value,
    /// 额外要附的图片块（花园 read 的 view/board 才有）。
    pub images: Vec<ImageBlock>,
}

#[path = "media_origin.rs"]
mod media_origin;

impl VisibleResult {
    pub fn json(value: Value) -> Self {
        Self { value, images: Vec::new() }
    }

    pub fn json_with_images(value: Value, images: Vec<ImageBlock>) -> Self {
        Self { value, images }
    }

    /// 是否要输出多块 content（有图才算）。
    pub fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

}

/// supervisor 视角下花园后端的状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GardenState {
    /// 能连的端口已经确定（supervisor 报告在跑，或环境变量给了）。
    Running,
    /// supervisor 明确说「已安装但没启动」——**这时才报友好提示**。
    InstalledNotRunning,
    /// 没见到 supervisor 的登记：不知道，按缺省端口试一把，连不上再如实说。
    Unknown,
}

/// [`McpServer::garden_endpoint`] 的结果。
#[derive(Debug, Clone)]
pub struct GardenEndpoint {
    pub state: GardenState,
    pub port: Option<u16>,
    /// 端口是从哪儿来的（排障用：`supervisor` / `env` / `default`）。
    pub source: &'static str,
    /// supervisor 报的工作区路径（有就用它判「在不在花园」）。
    pub workspace: Option<String>,
}

/// 把 reqwest 的错误连同它的 source 链拼成一句可读、可判的文字。
///
/// ⚠️ 为什么要拼 source 链（本块实测撞到）：`reqwest::Error` 的 `Display`
///    只输出最外层的那一句（`error sending request for url (...)`），
///    而 `connection refused` / `dns error` / TLS 握手失败全在 `source()` 里。
///    不拼的话「连接被拒」和「超时」在文本上长得一样，
///    上层就没法据此给用户不同的提示（一个该去 UC 点开启，一个该看日志）。
///
/// 去重：同一条消息在链上可能重复出现（reqwest 的包装层会复述内层），
/// 拼完把相邻重复项压掉，避免报错里同一句话出现三遍。
fn describe_reqwest_error(e: &reqwest::Error) -> String {
    // reqwest 的错误链深度有限（通常 3–4 层），8 层足够且不会失控。
    const MAX_DEPTH: usize = 8;
    let mut parts: Vec<String> = Vec::new();
    let mut cur: Option<&(dyn std::error::Error + 'static)> = Some(e);
    let mut depth = 0;
    while let Some(err) = cur {
        if depth >= MAX_DEPTH {
            break;
        }
        let msg = err.to_string();
        let msg = msg.trim();
        if !msg.is_empty() && parts.last().map(|p| p.as_str()) != Some(msg) {
            parts.push(msg.to_string());
        }
        cur = err.source();
        depth += 1;
    }
    if parts.is_empty() {
        e.to_string()
    } else {
        parts.join(": ")
    }
}

fn garden_base(port: u16) -> String {
    format!("http://{HOST}:{port}")
}

/// 「已安装但未启动」的友好提示。
///
/// ⚠️ 这里**故意不抛 connection refused**：后台进程没起是常态（蓝图 §一.3：
///    默认绝不自动拉起），模型的正确反应是提醒人「去 UC 点开花园」，
///    而不是去排查网络。所以这条回的是 `ok:false` + 明确的下一步，
///    还不带 `isError` 之外的任何技术噪声。
fn unstarted_hint() -> VisibleResult {
    VisibleResult::json(json!({
        "ok": false,
        "code": "garden-not-running",
        "error": "VR 花园后端已安装但未启动，请先在统一控制台手动开启 VR 花园模块。",
        "hint": "统一控制台里「扩展 / VR 花园」那一栏点开启即可；这不是网络问题，不用重试。",
    }))
}

/// 转发失败时的回包：**区分「没启动」与「真出错了」**。
///
/// ⚠️ 这条分支是本次最容易糊掉的地方。reqwest 连不上时 `Display` 只给
///    `error sending request for url (...)`，**`connection refused` 只存在于 source 链里**
///    （本块测试抓到过：按「文本里有没有 refused」判，判据根本抓不到，
///    于是"已安装未启动"落到了 `garden-unreachable`，用户看到"连不上后端"而不是"去 UC 开启"）。
///    所以判据不靠猜措辞，改成**直接探一次那个端口有没有人在听**：
///      · supervisor 说没启动，或端口上没人 listen ⇒ 回"去 UC 开启"的人话；
///      · 端口有人在听但请求失败（超时 / 5xx / 非 JSON）⇒ 如实说哪个端口、什么错，
///        因为那时用户确实该看到技术细节（可能是花园自己崩了）。
///
/// ⚠️⚠️ 2026-12-14 修正（上一轮遗留的分类错配）：**「连上了、花园正常回了、只是这个资源
///    不存在」原来也被塞进 `garden-unreachable`**，文案说"连不上后端"。实测场景是
///    `garden_read(cards)` 时牌桌还没开局 —— 花园回的是**业务 404**，传输层一切正常。
///    分类错了会把人带去查网络/进程（该看的是牌局状态），而模型看到"连不上"的正常反应
///    是重试，重试一百次也还是 404。
///
///    所以按**有没有拿到 HTTP 响应**劈开：没有响应（`status == None`）才算传输层失败，
///    仍是 `garden-unreachable`；有响应且非 2xx ⇒ 走 [`garden_business_error`] 按码细分。
fn garden_transport_error(
    ep: &GardenEndpoint,
    port: u16,
    e: ToolErr,
    tool: &str,
) -> VisibleResult {
    // 业务层错误（4xx/5xx）不是"没人监听"，先排除掉，别把它们翻成"去开启模块"。
    if let Some(status) = e.status.filter(|s| !(200..300).contains(s)) {
        return garden_business_error(port, status, &e, tool);
    }
    let nobody_listening =
        ep.state == GardenState::InstalledNotRunning || !port_listening(port);
    if nobody_listening {
        let mut v = unstarted_hint().value;
        v["port"] = json!(port);
        v["portSource"] = json!(ep.source);
        // 保留原始错误文本供排障，但放在 `detail` 里（模型看到的是上面那句人话）。
        v["detail"] = json!(e.message.chars().take(300).collect::<String>());
        return VisibleResult::json(v);
    }
    VisibleResult::json(json!({
        "ok": false,
        "code": "garden-unreachable",
        "error": format!("{tool} 连不上花园后端（127.0.0.1:{port}，端口来源 {}）：{}", ep.source, e.message),
        "port": port,
        "portSource": ep.source,
        "httpStatus": e.status,
        "detail": e.body,
        "hint": "如果刚在 UC 里点过开启，等它把 /healthz 探通再试；一直不通就看 UC 里 VR 花园模块的日志。",
    }))
}

/// 花园**正常回了响应**、但状态码不是 2xx 时的回包（业务错误，不是连不上）。
///
/// ⚠️ 三种码各有各的下一步，别合成一种：
///   · `garden-not-found`（404）：**别重试**，先换个读法确认现场
///     （牌桌没开局就 `garden_read(nearby)` 看有没有人在场）。重试是同一个结果。
///   · `garden-bad-request`（其它 4xx）：是**我们**把参数翻错了、或花园不接受这个动作，
///     该改参数而不是查网络。
///   · `garden-error`（5xx）：花园自己出错（渲染失败、落库失败），该去看它的日志。
///
/// ⚠️ `gardenError` 原样带出花园的错误包。花园用的是
///    `Envelope<ErrorPayload>`：`{version,id,type:"error",time,sceneRunId,data:{code,message,detail?}}`，
///    `data.code` 是稳定机器码（`not_found` / `bad_request` / …）、`data.message` 是中文说明。
///    `http_call` 已把整个信封放进 `e.body`，这里整包带上，调用方能自己按码分支。
fn garden_business_error(port: u16, status: u16, e: &ToolErr, tool: &str) -> VisibleResult {
    let code = match status {
        404 => "garden-not-found",
        s if (400..500).contains(&s) => "garden-bad-request",
        _ => "garden-error",
    };
    // 花园那句中文说明要从信封里掏出来。
    //
    // ⚠️⚠️ 实测抓到的坑（本轮 404 那条测试直接红）：`http_call` 是在**顶层**找
    //    `error` / `message` 的（那是给别的后端用的），而花园的错误信封把话放在
    //    **`data.message`** 里，顶层只有 `version/id/type/time/sceneRunId/data`。
    //    照抄 `e.message` 的结果是每条业务错误都退化成 `HTTP 404` —— 把花园写的
    //    「牌桌还没开局，先坐下再说」整个丢掉，而那正是调用方唯一能据以改动作的信息。
    let envelope_str = |key: &str| -> Option<String> {
        e.body
            .as_ref()
            .and_then(|b| b.get("data"))
            .and_then(|d| d.get(key))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let garden_msg = envelope_str("message")
        .or_else(|| {
            e.body
                .as_ref()
                .and_then(|b| b.get("message").or_else(|| b.get("error")))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .or_else(|| {
            let m = e.message.trim();
            (!m.is_empty()).then(|| m.to_string())
        })
        .unwrap_or_else(|| format!("HTTP {status}"));
    let hint = match code {
        "garden-not-found" => {
            "花园连得上、只是这个资源现在不存在（实例没连接 / 牌局没开局之类）。重试没用，先换个 view 确认现场。"
        }
        "garden-bad-request" => {
            "花园拒绝了这次请求的参数或动作，不是网络问题。按 gardenError 里的 message 改参数再试。"
        }
        _ => "花园内部出错（不是连不上）。看 UC 里 VR 花园模块的日志。",
    };
    // 花园原始错误包里的机器码（`not_found` / `bad_request` / `conflict` / `internal`…），
    // 单独提一层出来，省得调用方自己去掏信封。
    let garden_code = e
        .body
        .as_ref()
        .and_then(|b| b.get("data"))
        .and_then(|d| d.get("code"))
        .and_then(Value::as_str)
        .map(str::to_string);
    VisibleResult::json(json!({
        "ok": false,
        "code": code,
        "error": format!("{tool} 花园回了 {status}：{garden_msg}"),
        "gardenError": e.body,
        "gardenCode": garden_code,
        "httpStatus": status,
        "port": port,
        "hint": hint,
    }))
}

/// 端口上有没有人在 listen（150ms 连接探测）。
///
/// 口径与 `console-supervisor::extensions::is_port_listening` 一致：**用 connect 而不是 bind**。
/// bind 的语义有 SO_REUSEADDR 差异，「能不能 bind 上」不等于「对面有没有人」；
/// 只有 connect 的结果直接回答"有人在听吗"。150ms 足够本机，也不会真的占用端口。
fn port_listening(port: u16) -> bool {
    if port == 0 {
        return false;
    }
    let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok()
}

/// 把 `garden_read` 的参数翻译成花园 `/v1/read` 的请求体（**2026-12-16 合并单查询**）。
///
/// 协议（跨仓契约，见 `console-garden/src/protocol.rs` 的 `ReadRequest` / `ReadQuery`）：
///   `POST /v1/read { characterId, query: { kind: "query", fields?: [...], radiusM?,
///   limit?, historyLimit?, sinceSeq?, query? } }`
///   · 不传 `fields`（或空数组）：花园一次返回默认全套**文本**现场；
///   · 传 `fields`：按需返回指定项（可多项，一次全带回；图片项 `view`/`map`/`board`
///     放数组里即可，花园会回一张组合图，MCP 自动抽成 image 块）。
///
/// 旧口径（`{kind:"nearby"}` 等逐项查询）在花园侧仍保留兼容分发，但 MCP 不再发它。
fn garden_read_body(agent_id: &str, args: &Value) -> Result<Value, ToolErr> {
    let mut query = serde_json::Map::new();
    query.insert("kind".into(), json!("query"));
    if let Some(fields) = args.get("fields").filter(|v| !v.is_null()) {
        let Some(arr) = fields.as_array() else {
            return Err(ToolErr::hard(
                "bad-args",
                "fields 要给字符串数组，如 [\"nearby\",\"seats\",\"map\"]",
            ));
        };
        let mut out: Vec<String> = Vec::new();
        for f in arr {
            let Some(s) = f.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                return Err(ToolErr::hard("bad-args", "fields 里每一项都要是非空字符串"));
            };
            let s = s.to_ascii_lowercase();
            if !GARDEN_READ_FIELDS.contains(&s.as_str()) {
                return Err(ToolErr::hard(
                    "bad-args",
                    format!(
                        "不认识的 fields 项：{s}（可用：{}）",
                        GARDEN_READ_FIELDS.join(" / ")
                    ),
                ));
            }
            if !out.contains(&s) {
                out.push(s);
            }
        }
        if out.is_empty() {
            return Err(ToolErr::hard(
                "bad-args",
                "fields 不能是空数组；要默认全套请不传 fields",
            ));
        }
        query.insert("fields".into(), json!(out));
    }
    if let Some(r) = args
        .get("radiusM")
        .and_then(Value::as_f64)
        .filter(|r| r.is_finite() && *r > 0.0)
    {
        query.insert("radiusM".into(), json!(r));
    }
    if let Some(l) = args.get("limit").and_then(Value::as_u64) {
        query.insert("limit".into(), json!(l));
    }
    if let Some(h) = args.get("historyLimit").and_then(Value::as_u64) {
        query.insert("historyLimit".into(), json!(h));
    } else if let Some(l) = args.get("limit").and_then(Value::as_u64) {
        // historyLimit 未给时用通用 limit 兜底历史条数。
        query.insert("historyLimit".into(), json!(l));
    }
    if let Some(s) = args.get("sinceSeq").and_then(Value::as_u64) {
        query.insert("sinceSeq".into(), json!(s));
    }
    if let Some(id) = args.get("viewRequestId").and_then(Value::as_str) {
        query.insert("viewRequestId".into(), json!(id.trim()));
    }
    if let Some(q) = args
        .get("query")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        query.insert("query".into(), json!(q));
    }
    Ok(json!({ "characterId": agent_id, "query": Value::Object(query) }))
}

/// 把 `garden_presence({action:"enter"|"leave", requestId?})` 翻成写请求。
///
/// 花园侧进/退场仍是 `WriteRequest.interaction = {op:"enter"|"leave"}`；
/// MCP 层只做动作映射与形状校验（进/退场已从 `garden_write` 剥离为独立工具）。
fn garden_presence_request(agent_id: &str, args: &Value) -> Result<(Value, String), ToolErr> {
    let action = args
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let op = match action {
        "enter" => "enter",
        "leave" => "leave",
        other => {
            return Err(ToolErr::hard(
                "bad-args",
                format!("garden_presence 的 action 只能是 enter 或 leave（收到：{other:?}）"),
            ))
        }
    };
    let request_id = args
        .get("requestId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let rnd: u32 = rand::thread_rng().gen();
            format!("mcp-{}-{rnd:08x}", chrono::Utc::now().timestamp_millis())
        });
    Ok((
        json!({ "characterId": agent_id, "requestId": request_id, "interaction": { "op": op } }),
        request_id,
    ))
}

/// 把 `garden_write` 的一个**步骤对象**翻译成花园的 `WriteStep`。
///
/// `step_request_id` 是这一步的指令键：第一步沿用调用方的 `requestId`，
/// 后续步骤带 `::stepN` 后缀，保证同一次调用里各步的指令互不串号。
fn garden_write_step(
    step: &Value,
    step_index: usize,
    step_request_id: &str,
    base_reply_id: &str,
) -> Result<Value, ToolErr> {
    let Some(obj) = step.as_object() else {
        return Err(ToolErr::hard(
            "bad-args",
            "steps 里每一步都必须是对象（如 {\"text\":\"…\",\"motion\":\"…\"}）",
        ));
    };
    let str_of = |k: &str| {
        obj.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };

    let mut body = serde_json::Map::new();
    body.insert("requestId".into(), json!(step_request_id));
    body.insert("replyId".into(), json!(base_reply_id));
    body.insert("stepIndex".into(), json!(step_index));

    if let Some(text) = str_of("text") {
        let mut speech = json!({ "text": text });
        if let Some(to_val) = obj.get("to") {
            match to_val {
                Value::Null => {}
                Value::String(s) => {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() {
                        speech["to"] = json!(trimmed);
                    }
                }
                Value::Array(items) => {
                    let mut targets: Vec<String> = Vec::new();
                    for item in items {
                        let Some(s) = item.as_str() else {
                            return Err(ToolErr::hard("bad-args", "to 数组元素必须是非空字符串"));
                        };
                        let trimmed = s.trim();
                        if trimmed.is_empty() {
                            return Err(ToolErr::hard("bad-args", "to 数组元素不能为空字符串"));
                        }
                        if !targets.iter().any(|x| x == trimmed) {
                            targets.push(trimmed.to_string());
                        }
                    }
                    if targets.is_empty() {
                        return Err(ToolErr::hard("bad-args", "to 数组不能为空"));
                    }
                    speech["to"] = json!(targets);
                }
                _ => {
                    return Err(ToolErr::hard("bad-args", "to 必须是角色 ID 字符串或非空字符串数组"));
                }
            }
        }
        if let Some(v) = str_of("voiceId") {
            speech["voiceId"] = json!(v);
        }
        body.insert("speech".into(), speech);
    }
    if let Some(g) = obj.get("gesture") {
        let valid = g.as_object().is_some_and(|o| {
            (o.contains_key("left") || o.contains_key("right")) && o.iter().all(|(k,v)| match k.as_str() {
                "left" | "right" => matches!(v.as_str(), Some("relax" | "open" | "fist" | "point" | "peace" | "thumbs_up")),
                "durationMs" => v.as_u64().is_some_and(|ms| (250..=10000).contains(&ms)),
                _ => false,
            })
        });
        if !valid {
            return Err(ToolErr::hard("bad-args", "gesture requires left/right hand pose and optional durationMs 250..10000"));
        }
        body.insert("gesture".into(), g.clone());
    }
    if let Some(p) = str_of("motion") {
        let seconds = match obj.get("motionDurationSec") {
            None => 4.0,
            Some(v) => v.as_f64().filter(|s| (0.2..=20.0).contains(s))
                .ok_or_else(|| ToolErr::hard("bad-args", "motionDurationSec 需为 0.2 到 20 秒的数字"))?,
        };
        body.insert("motion".into(), json!({ "prompt": p, "durationSec": seconds }));
    } else if obj.contains_key("motionDurationSec") {
        return Err(ToolErr::hard("bad-args", "motionDurationSec 需要同一步的 motion"));
    }
    if let Some(e) = str_of("expression") {
        body.insert("expression".into(), json!(e));
    }
    if let Some(m) = obj.get("moveTo") {
        let (x, y, z) = (
            m.get("x").and_then(Value::as_f64),
            m.get("y").and_then(Value::as_f64),
            m.get("z").and_then(Value::as_f64),
        );
        match (x, y, z) {
            (Some(x), Some(y), Some(z)) if x.is_finite() && y.is_finite() && z.is_finite() => {
                body.insert("moveTo".into(), json!({ "x": x, "y": y, "z": z }));
            }
            _ => {
                return Err(ToolErr::hard(
                    "bad-args",
                    "moveTo 要给完整的 x / y / z 三个数（花园那边是 Vec3，缺一个整条请求都会被拒）",
                ))
            }
        }
    }
    if let Some(q) = str_of("moveToSpot") {
        body.insert("moveToSpot".into(), json!(q));
    }
    if let Some(f) = obj.get("follow").and_then(Value::as_bool) {
        body.insert("follow".into(), json!(f));
    }
    if let Some(t) = str_of("lookAt") {
        body.insert("lookAt".into(), json!(t));
    }

    // 交互是带标签的枚举：一次只能表达一个交互，按最具体的优先取一个。
    // 进/退场已移到独立工具 garden_presence，这里不再接受 enter/leave。
    let mut interaction: Option<Value> = None;
    if let Some(seat) = str_of("sit") {
        interaction = Some(json!({ "op": "sit", "seatId": seat }));
    } else if obj.get("stand").and_then(Value::as_bool) == Some(true) {
        interaction = Some(json!({ "op": "stand" }));
    } else if let Some(t) = str_of("touch") {
        interaction = Some(json!({ "op": "touch", "target": t }));
    }
    if let Some(i) = interaction {
        body.insert("interaction".into(), i);
    }

    if let Some(stop) = str_of("stopSpeech") {
        // `"current"` 翻译成「不指定 replyId」= 停这个角色当前在播的那条。
        body.insert(
            "stopSpeech".into(),
            if stop.eq_ignore_ascii_case("current") {
                json!({})
            } else {
                json!({ "replyId": stop })
            },
        );
    }

    // 画板：形状对齐 `BoardIntent { svg, summary?, image?: {data, mimeType} }`。
    if let Some(b) = obj.get("board") {
        if b.is_object() {
            let svg = b.get("svg").and_then(Value::as_str).unwrap_or("");
            let mut board = json!({ "svg": svg });
            if let Some(s) = b
                .get("summary")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                board["summary"] = json!(s);
            }
            if let Some(img) = b.get("image") {
                if img.is_object() {
                    let data = img.get("data").and_then(Value::as_str).unwrap_or("");
                    let mime = img.get("mimeType").and_then(Value::as_str).unwrap_or("");
                    board["image"] = json!({ "data": data, "mimeType": mime });
                }
            }
            body.insert("board".into(), board);
        } else {
            return Err(ToolErr::hard(
                "bad-args",
                "board 要给对象：{ svg: \"…\", summary?: \"…\", image?: { data, mimeType } }",
            ));
        }
    }

    // 牌桌动作：`op` 与花园 `CardActionIntent` 的 snake_case 逐字一致（pass_bid），不改名。
    if let Some(ca) = obj.get("cardAction").filter(|v| !v.is_null()) {
        let Some(c) = ca.as_object() else {
            return Err(ToolErr::hard(
                "bad-args",
                "cardAction 要给对象：{ op: \"bid\"|\"rob\"|\"pass_bid\"|\"play\"|\"pass\", cards?: [\"3S\",…] }",
            ));
        };
        let op = c
            .get("op")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                ToolErr::hard(
                    "bad-args",
                    "cardAction 缺 op：可用 bid（叫地主）/ rob（抢地主）/ pass_bid（不叫不抢）/ play（出牌，要带 cards）/ pass（不出）",
                )
            })?;
        let cards_given = c.get("cards").filter(|v| !v.is_null());
        match op {
            "bid" | "rob" | "pass_bid" | "pass" => {
                if cards_given.is_some() {
                    return Err(ToolErr::hard(
                        "bad-args",
                        format!("cardAction.op={op} 不该带 cards（只有 play 才出牌）。要么改成 op=play，要么把 cards 去掉"),
                    ));
                }
                body.insert("cardAction".into(), json!({ "op": op }));
            }
            "play" => {
                let cards: Vec<String> = match cards_given.and_then(Value::as_array) {
                    Some(arr) => arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string)
                        .collect(),
                    None => {
                        return Err(ToolErr::hard(
                            "bad-args",
                            "出牌要给 cards 数组，例如 [\"3S\",\"10H\"]，牌面码见 garden_read(fields:[cards])",
                        ))
                    }
                };
                if cards.is_empty() {
                    return Err(ToolErr::hard(
                        "bad-args",
                        "出牌要给 cards 数组，例如 [\"3S\",\"10H\"]，牌面码见 garden_read(fields:[cards])",
                    ));
                }
                body.insert("cardAction".into(), json!({ "op": "play", "cards": cards }));
            }
            other => {
                return Err(ToolErr::hard(
                    "bad-args",
                    format!("不认识的 cardAction.op：{other}（可用：bid / rob / pass_bid / play / pass）"),
                ))
            }
        }
    }

    // 与旧口径同一条纪律：翻译分支加了、判据清单也要加，否则只传该项会被判成空步骤。
    let has_action = [
        "speech",
        "motion",
        "gesture",
        "expression",
        "moveTo",
        "moveToSpot",
        "follow",
        "lookAt",
        "interaction",
        "stopSpeech",
        "board",
        "cardAction",
    ]
    .iter()
    .any(|k| body.get(*k).is_some());
    if !has_action {
        return Err(ToolErr::hard(
            "bad-args",
            format!("步骤 {step_index} 没有任何可执行的动作：至少给 text / motion / gesture / expression / moveTo / moveToSpot / follow / lookAt / sit|stand|touch / stopSpeech / board / cardAction 之一（进/退场请用 garden_presence）"),
        ));
    }
    Ok(Value::Object(body))
}

/// 把 `garden_write({steps:[Step…]})` 翻译成花园的 `WriteRequest`（**2026-12-16，steps 有序数组**）。
///
/// 返回 `(请求体, requestId)`：
///   `{ characterId, requestId, replyId, steps: [ WriteStep… ] }`
/// 跨步顺序即数组顺序；`steps[i].requestId` 第一步等于顶层 requestId，其余带
/// `::stepN` 后缀（花园用它做指令键）。`steps` 必须是非空数组——旧扁平写法不再接受，
/// 报错文案会直接给出正确形状与示例。
fn garden_write_request(agent_id: &str, args: &Value) -> Result<(Value, String), ToolErr> {
    let request_id = args
        .get("requestId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            use rand::Rng;
            let rnd: u32 = rand::thread_rng().gen();
            format!("mcp-{}-{rnd:08x}", chrono::Utc::now().timestamp_millis())
        });
    let base_reply_id = format!("{agent_id}::{request_id}");

    let Some(steps) = args.get("steps").and_then(Value::as_array) else {
        return Err(ToolErr::hard(
            "bad-args",
            "garden_write 现在要传 steps: 有序数组，例如 {\"steps\":[{\"text\":\"你好\"},{\"motion\":\"A person stands in place, raises their right hand, waves side to side, and lowers it back down.\"}]}。旧扁平写法（text / motion 直接放顶层、enter/leave）已停用：进/退场请用 garden_presence({action:\"enter\"|\"leave\"})。",
        ));
    };
    if steps.is_empty() {
        return Err(ToolErr::hard(
            "bad-args",
            "steps 不能为空数组：至少一步，如 [{\"text\":\"你好\"}]",
        ));
    }
    if steps.len() > 64 {
        return Err(ToolErr::hard(
            "bad-args",
            format!("steps 太多了（{} 步，上限 64）", steps.len()),
        ));
    }
    // 兼容提示：旧扁平字段若混在顶层，明确告知已停用，而不是静默忽略。
    for legacy in [
        "text",
        "motion",
        "motionDurationSec",
        "gesture",
        "expression",
        "moveTo",
        "moveToSpot",
        "follow",
        "lookAt",
        "sit",
        "stand",
        "touch",
        "enter",
        "leave",
        "stopSpeech",
        "board",
        "cardAction",
    ] {
        if args.get(legacy).is_some() {
            return Err(ToolErr::hard(
                "bad-args",
                format!("garden_write 不再接受顶层字段 {legacy}：请把它放进 steps 数组的步骤对象里（如 {{\"steps\":[{{\"text\":\"你好\"}}]}}）。enter/leave 已改为独立工具 garden_presence。"),
            ));
        }
    }

    let mut out_steps: Vec<Value> = Vec::with_capacity(steps.len());
    for (i, s) in steps.iter().enumerate() {
        let step_request_id = if i == 0 {
            request_id.clone()
        } else {
            format!("{request_id}::step{i}")
        };
        out_steps.push(garden_write_step(s, i, &step_request_id, &base_reply_id)?);
    }
    let body = json!({
        "characterId": agent_id,
        "requestId": request_id,
        "replyId": base_reply_id,
        "steps": out_steps,
    });
    let mut body = body;
    // 2026-12-19：steps 某步失败时是否继续后续步骤（默认 false=中止剩余并标 cancelled）。
    if let Some(cont) = args.get("continueOnError").and_then(Value::as_bool) {
        body["continueOnError"] = json!(cont);
    }
    Ok((body, request_id))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpProfile {
    Standard,
    Maintenance,
}

impl McpProfile {
    pub fn from_str_lossy(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "maint" | "maintenance" => Self::Maintenance,
            _ => Self::Standard,
        }
    }
}

#[derive(Clone)]
pub struct McpServer {
    pub agent_id: String,
    pub raw_agent_id: String,
    pub host_name: String,
    pub profile: McpProfile,
    pub layout: LocalLayout,
    pub ports: Ports,
    pub client: reqwest::Client,
    cached_name: Arc<Mutex<String>>,
    token_cache: Arc<Mutex<(String, String)>>,
    /// 远程网关隔离用：`None` 沿用进程 `CONSOLE_MAINTENANCE_TOKEN`；
    /// `Some(None)` 强制禁用维护凭据；`Some(Some(tok))` 仅此实例携带指定维护凭据。
    maintenance_token_override: Option<Option<String>>,
    /// supervisor 报的花园工作区路径缓存（`(取的时刻, 值)`，1 秒 TTL）。
    ///
    /// ⚠️ 为什么要缓存：`tools/list` / `tools/call` 每次都要判「在不在花园」，
    ///    而控制面没起时那条 HTTP 要等 1.5 秒超时 —— 每次都等会把
    ///    `tools/list` 从毫秒级拖到秒级，宿主的握手就可能超时。
    garden_ws_cache: Arc<Mutex<Option<(std::time::Instant, Option<String>)>>>,
    heartbeat_started: Arc<std::sync::atomic::AtomicBool>,
}

impl McpServer {
    pub fn from_env() -> Self {
        let raw_agent_id = std::env::var("CONSOLE_AGENT_ID").unwrap_or_default();
        let agent_id = normalize_agent_id(&raw_agent_id);
        let host_name = std::env::var("CONSOLE_HOST_NAME").unwrap_or_default().trim().to_string();
        let profile = std::env::var("CONSOLE_MCP_PROFILE")
            .map(|v| McpProfile::from_str_lossy(&v))
            .unwrap_or(McpProfile::Standard);
        let layout = LocalLayout::from_env();
        let ports = Ports::from_env();
        Self::new(agent_id, raw_agent_id, host_name, layout, ports).with_profile(profile)
    }

    pub fn with_profile(mut self, profile: McpProfile) -> Self {
        self.profile = profile;
        self
    }

    pub fn with_agent_id(mut self, raw_agent_id: impl Into<String>) -> Self {
        let raw = raw_agent_id.into();
        self.agent_id = normalize_agent_id(&raw);
        self.raw_agent_id = raw;
        self.cached_name = Arc::new(Mutex::new(String::new()));
        self
    }

    pub fn with_maintenance_token(mut self, token: Option<String>) -> Self {
        let clean = token
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        self.maintenance_token_override = Some(clean);
        self
    }

    pub(crate) fn effective_maintenance_token(&self) -> Option<String> {
        match &self.maintenance_token_override {
            Some(explicit) => explicit.clone(),
            None => std::env::var("CONSOLE_MAINTENANCE_TOKEN")
                .ok()
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty()),
        }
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
            profile: McpProfile::Standard,
            layout,
            ports,
            client: reqwest::Client::builder()
                .no_proxy()
                .build()
                .unwrap_or_else(|_| reqwest::Client::new()),
            cached_name: Arc::new(Mutex::new(String::new())),
            token_cache: Arc::new(Mutex::new((String::new(), String::new()))),
            maintenance_token_override: None,
            garden_ws_cache: Arc::new(Mutex::new(None)),
            heartbeat_started: Arc::new(std::sync::atomic::AtomicBool::new(false)),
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
    /// 媒体模块单一服务（console-media）基址。
    pub fn media_base(&self) -> String {
        format!("http://{HOST}:{}", self.ports.media)
    }
    fn git_base(&self) -> String {
        format!("http://{HOST}:{}", self.ports.git)
    }

    // -----------------------------------------------------------------------
    // VR 花园（块 3）
    // -----------------------------------------------------------------------

    /// 花园后端的**当前生效端口**。
    ///
    /// ⚠️⚠️ 绝不能假设 19390。2026-12-13 supervisor 加了端口自动递推：
    ///    桌面端连控制面 19395 时系统分配的**出站**临时端口可能正好落在 19390
    ///    且常驻不退，那时花园会被挪到 19410 之类。硬写 19390 的症状是
    ///    「明明在 UC 里开着花园，MCP 却一直说没启动」——最难查的那种。
    ///
    /// 三级兜底，顺序不能换：
    ///   1. `GET /extensions` 问 supervisor 要 `vr-garden` 的**实时** `port`
    ///      （这条最准：它是端口递推的决策方）；
    ///   2. 失败就探 `GARDEN_PORT` 环境变量（手动起 garden 调试时用得着）；
    ///   3. 最后退回缺省的 19390。
    ///
    /// ⚠️ 只有在 supervisor 明确说「running:false」且三级都连不上时，调用方才报「未启动」。
    ///    不能因为 supervisor 自己没起（比如单跑 MCP 测试）就直接判未启动 ——
    ///    那种场景下环境变量/缺省端口里的花园可能活得好好的。
    async fn garden_endpoint(&self) -> GardenEndpoint {
        let wanted = crate::garden::GARDEN_EXT_ID;

        // 1) 问 supervisor
        let mut supervisor_seen = false;
        let mut ext_workspace: Option<String> = None;
        let mut reported_running = false;
        if let Ok(v) = self
            .http_call(&self.control_base(), "/extensions", "GET", None, &[], 3000)
            .await
        {
            if let Some(arr) = v.get("extensions").and_then(Value::as_array) {
                if let Some(entry) = arr
                    .iter()
                    .find(|e| e.get("id").and_then(Value::as_str) == Some(wanted))
                {
                    supervisor_seen = true;
                    reported_running = entry.get("running").and_then(Value::as_bool).unwrap_or(false);
                    ext_workspace = entry
                        .get("workspacePath")
                        .and_then(Value::as_str)
                        .map(str::to_string);
                    // ⚠️⚠️ 顺序不能反：supervisor 明确说 `running:false` 时，它给的 `port`
                    //    只是清单里的 defaultPort（19390），**不代表那儿有人在听**。
                    //    先按 port 判 Running 会让"已安装未启动"永远落到 `garden-unreachable`，
                    //    用户看到的是"连不上后端"而不是"请去 UC 开启" —— 这条被本块测试抓到过。
                    if reported_running {
                        // `port` = 当前生效端口（可能递推过），`defaultPort` = 清单里的 19390。
                        if let Some(p) = entry.get("port").and_then(Value::as_u64) {
                            if (1..=65535).contains(&p) {
                                return GardenEndpoint {
                                    state: GardenState::Running,
                                    port: Some(p as u16),
                                    source: "supervisor",
                                    workspace: ext_workspace,
                                };
                            }
                        }
                    }
                }
            }
        }

        // 2) 环境变量
        if let Some(p) = std::env::var(crate::garden::GARDEN_PORT_ENV)
            .ok()
            .and_then(|v| v.trim().parse::<u16>().ok())
            .filter(|p| *p > 0)
        {
            return GardenEndpoint {
                state: GardenState::Running,
                port: Some(p),
                source: "env",
                workspace: ext_workspace,
            };
        }

        // 3) 缺省端口
        GardenEndpoint {
            state: if supervisor_seen && !reported_running {
                GardenState::InstalledNotRunning
            } else if supervisor_seen {
                // supervisor 说 running 但没给端口（理论上不会）：仍然试缺省端口，
                // 让调用方拿到真实的 connection refused 细节而不是我们瞎猜的结论。
                GardenState::Unknown
            } else {
                // 没见到 supervisor 的登记（MCP 单跑 / 控制面没起）：试缺省端口。
                GardenState::Unknown
            },
            port: (!supervisor_seen || reported_running).then_some(crate::garden::GARDEN_DEFAULT_PORT),
            source: "default",
            workspace: ext_workspace,
        }
    }

    /// 借绑放行用的轻量查询（**只读**控制面 `/bindings`，不写）。
    ///
    /// 判据（任务 1 第 4 条）：本 `agentId` 有 `purpose="garden"` 的绑定，且其
    /// `workspace` 规范化后等于当前工作区（`CONSOLE_WORKSPACE`→cwd）。
    /// 控制面不可达 ⇒ false（借绑是低频测试路径，不做缓存）。
    async fn garden_binding_targets_current_workspace(&self) -> bool {
        if self.agent_id.is_empty() {
            return false;
        }
        let cur = crate::garden::normalize_ws(&crate::garden::current_workspace());
        if cur.is_empty() {
            return false;
        }
        let Ok(v) = self
            .http_call(&self.control_base(), "/bindings", "GET", None, &[], 2_000)
            .await
        else {
            return false;
        };
        let Some(arr) = v.get("bindings").and_then(Value::as_array) else {
            return false;
        };
        arr.iter().any(|b| {
            b.get("agentId").and_then(Value::as_str) == Some(self.agent_id.as_str())
                && b.get("purpose").and_then(Value::as_str) == Some("garden")
                && b.get("workspace")
                    .and_then(Value::as_str)
                    .map(|w| {
                        let w = crate::garden::normalize_ws(w);
                        !w.is_empty() && w == cur
                    })
                    .unwrap_or(false)
        })
    }

    /// `garden_read` 的实现：参数 → 花园 `/v1/read`（合并单查询，2026-12-16）。
    async fn garden_read_call(&self, args: &Value) -> Result<VisibleResult, ToolErr> {
        if self.agent_id.is_empty() {
            return Ok(VisibleResult::json(json!({
                "ok": false,
                "code": "no-identity",
                "error": "本进程没有配置 CONSOLE_AGENT_ID，不知道是哪个角色在花园里读",
            })));
        }
        let body = garden_read_body(&self.agent_id, args)?;
        // 回显读取意图（fields 列表；不传=default）。旧口径的 gardenView 保留给只读一个字段的场景。
        let fields: Vec<String> = args
            .get("fields")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();

        let ep = self.garden_endpoint().await;
        let Some(port) = ep.port else {
            return Ok(unstarted_hint());
        };
        match self
            .http_call(&garden_base(port), "/v1/read", "POST", Some(body), &[], 30_000)
            .await
        {
            Ok(v) => {
                // 先抽图片，再动 `v`：`extract_image_blocks` 要在原始回包上认字段。
                let images = garden::extract_image_blocks(&v);
                let mut out = v;
                if let Some(o) = out.as_object_mut() {
                    o.insert("ok".into(), json!(true));
                    o.insert("gardenRead".into(), json!(fields));
                    if fields.len() == 1 {
                        o.insert("gardenView".into(), json!(fields[0]));
                    }
                }
                Ok(VisibleResult::json_with_images(out, images))
            }
            Err(e) => Ok(garden_transport_error(&ep, port, e, "garden_read")),
        }
    }

    /// `garden_write` 的实现：steps 有序数组 → 花园 `/v1/write`（2026-12-16）。
    async fn garden_write_call(&self, args: &Value) -> Result<VisibleResult, ToolErr> {
        if self.agent_id.is_empty() {
            return Ok(VisibleResult::json(json!({
                "ok": false,
                "code": "no-identity",
                "error": "本进程没有配置 CONSOLE_AGENT_ID，不知道是哪个角色在花园里行动",
            })));
        }
        let (body, request_id) = garden_write_request(&self.agent_id, args)?;

        let ep = self.garden_endpoint().await;
        let Some(port) = ep.port else {
            return Ok(unstarted_hint());
        };
        match self
            .http_call(&garden_base(port), "/v1/write", "POST", Some(body), &[], 30_000)
            .await
        {
            Ok(mut v) => {
                if let Some(o) = v.as_object_mut() {
                    // 回显 requestId：模型重试要沿用同一个，不然花园会当成两条新指令。
                    o.insert("ok".into(), json!(true));
                    o.insert("requestId".into(), json!(request_id));
                }
                Ok(VisibleResult::json(v))
            }
            Err(e) => Ok(garden_transport_error(&ep, port, e, "garden_write")),
        }
    }

    /// `garden_presence` 的实现：`{action:"enter"|"leave"}` → 花园写请求的
    /// `interaction: {op:"enter"|"leave"}`（独立工具，2026-12-16）。
    async fn garden_presence_call(&self, args: &Value) -> Result<VisibleResult, ToolErr> {
        if self.agent_id.is_empty() {
            return Ok(VisibleResult::json(json!({
                "ok": false,
                "code": "no-identity",
                "error": "本进程没有配置 CONSOLE_AGENT_ID，不知道是哪个角色在花园里进场/离场",
            })));
        }
        let (body, request_id) = garden_presence_request(&self.agent_id, args)?;
        let action = args.get("action").and_then(Value::as_str).unwrap_or("").to_string();
        let ep = self.garden_endpoint().await;
        let Some(port) = ep.port else {
            return Ok(unstarted_hint());
        };
        match self
            .http_call(&garden_base(port), "/v1/write", "POST", Some(body), &[], 15_000)
            .await
        {
            Ok(mut v) => {
                if let Some(o) = v.as_object_mut() {
                    o.insert("ok".into(), json!(true));
                    o.insert("requestId".into(), json!(request_id));
                    o.insert("presence".into(), json!(action));
                }
                Ok(VisibleResult::json(v))
            }
            Err(e) => Ok(garden_transport_error(&ep, port, e, "garden_presence")),
        }
    }

    /// `garden_pool_write` 的实现：与 `pool_write` 等价，但自动注入 VR 来源标记。
    ///
    /// ⚠️ 来源标记用 `garden::vr_source_patch()` 注入，**字段名只在 garden.rs 里有一处**。
    ///    `console-memory` 那边若是改了字段名，改那一处即可，这里不用动。
    async fn garden_pool_write_call(&self, args: &Value) -> Result<Value, ToolErr> {
        if self.agent_id.is_empty() {
            return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
        }
        let name = self.ensure_name().await;
        let mut body = args.clone();
        if !body.is_object() {
            return Err(ToolErr::hard("bad-args", "参数要是一个对象"));
        }
        body["by"] = json!(self.agent_id);
        // 来源标记：覆盖调用方传的任何值（这是"谁记的、在哪个空间记的"，不许伪造）。
        if let Some(o) = body.as_object_mut() {
            if let Value::Object(patch) = garden::vr_source_patch() {
                for (k, v) in patch {
                    o.insert(k, v);
                }
            }
        }
        let mut r = self
            .http_call(&self.memory_base(), "/pool", "POST", Some(body), &self.mem_headers(), 20000)
            .await?;
        r["authorId"] = json!(self.agent_id);
        r["authorName"] = json!(name);
        r["sourceSpace"] = json!(garden::VR_SOURCE_SPACE);
        Ok(r)
    }

    pub async fn http_call(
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
            // ⚠️ 2026-12-13：把 source 链一起带上。
            //    reqwest 的 `Display` 只给 `error sending request for url (...)`，
            //    真正的原因（`connection refused` / DNS / TLS）在一层层 source 里。
            //    只留 Display 的后果是本块实测撞到的：报错文本里**看不到** refused，
            //    人只能看到"发请求失败"，排障时要自己去猜是没人监听还是被防火墙挡了。
            message: describe_reqwest_error(&e),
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

    /// 媒体服务调用头：内部凭条 + **已认证成员身份**（来自本进程的 CONSOLE_AGENT_ID，绝非调用参数）。
    fn media_headers(&self) -> Vec<(&'static str, String)> {
        let mut h: Vec<(&'static str, String)> = vec![("x-console-member", self.agent_id.clone())];
        let tok = read_internal_token(&self.layout.data_root);
        if !tok.is_empty() {
            h.push(("x-console-internal", tok));
        }
        h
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

    fn maintenance_headers(&self) -> Vec<(&'static str, String)> {
        let mut headers = self.mem_headers();
        // Only a dedicated maintenance process / instance receives this credential;
        // do not load it from shared disk or reuse the broader internal service token.
        if let Some(token) = self.effective_maintenance_token() {
            headers.push(("x-console-maintenance-token", token));
        }
        headers
    }

    /// This is a local capability gate only; the memory service independently
    /// checks the configured maintenance owner and dedicated credential.
    pub(crate) fn has_private_maintenance_capability(&self) -> bool {
        if self.profile != McpProfile::Maintenance || self.agent_id.is_empty() {
            return false;
        }
        self.effective_maintenance_token().is_some()
    }

    async fn private_maintenance_call(&self, target: &str, args: &Value) -> Result<Value, ToolErr> {
        if !self.has_private_maintenance_capability() {
            return Ok(json!({"ok":false,"code":"maintenance-auth-required","error":"维护接口未获授权"}));
        }
        let Some(def) = crate::tools::private_maintenance_tool_def(target) else {
            return Err(ToolErr::hard("unknown-tool", "未知维护操作"));
        };
        let schema = &def["inputSchema"];
        let Some(obj) = args.as_object() else {
            return Err(ToolErr::hard("bad-args", "维护参数必须是对象"));
        };
        // Do not forward arbitrary headers/identity/token overrides. Backend
        // validates the full typed request and versions. Missing dryRun always
        // uses the fail-safe preview default; writes require explicit false.
        if obj.keys().any(|k| schema["properties"].get(k).is_none())
            || schema["required"].as_array().into_iter().flatten().any(|k| {
                k.as_str().map(|name| !obj.contains_key(name)).unwrap_or(true)
            })
            || args.get("dryRun").map(|v| !v.is_boolean()).unwrap_or(false)
        {
            return Err(ToolErr::hard("bad-args", "维护参数缺失或包含未知字段；dryRun 如提供必须为布尔值"));
        }
        let mut body = args.clone();
        if body.get("dryRun").is_none() { body["dryRun"] = json!(true); }
        let route = match target {
            "maint_category_register" => "/maint/category-register",
            "maint_static_reclassify" => "/maint/static-reclassify",
            "maint_static_merge" => "/maint/static-merge",
            _ => return Err(ToolErr::hard("unknown-tool", "未知维护操作")),
        };
        match self.http_call(&self.memory_base(), route, "POST", Some(body), &self.maintenance_headers(), 30_000).await {
            Ok(v) => Ok(v),
            Err(e) if e.status == Some(403) => Ok(json!({"ok":false,"code":"maintenance-auth-required","error":"维护接口未获授权"})),
            Err(e) if matches!(e.status, Some(400 | 404 | 409 | 422)) => {
                Ok(e.body.unwrap_or_else(|| json!({"ok":false,"code":"maintenance-failed","error":e.message})))
            }
            Err(e) => Err(e),
        }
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
            if self.profile == McpProfile::Standard
                && !self.heartbeat_started.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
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
            }
            return None;
        }

        let Some(req_id) = id else {
            return None;
        };

        let result = match method {
            "initialize" => Ok(json!({
                "protocolVersion": PROTOCOL_VERSION,
                "capabilities": { "tools": { "listChanged": true } },
                "serverInfo": {
                    "name": if self.profile == McpProfile::Maintenance {
                        "unified-console-maint"
                    } else {
                        SERVER_NAME
                    },
                    "version": SERVER_VERSION,
                },
            })),
            "ping" => Ok(json!({})),
            "tools/list" => {
                if self.profile == McpProfile::Maintenance {
                    let include_private = self.has_private_maintenance_capability();
                    Ok(json!({
                        "tools": crate::tools::maint_profile_tools_list(
                            &self.agent_id,
                            &self.layout.data_root,
                            include_private,
                        )
                    }))
                } else {
                    // ⚠️ 2026-12-13（块 3）：这里开始区分"装没装 VR 花园"。
                    //    花园上下文走 1 秒 TTL 缓存的扫描（`garden::scan_cached`），
                    //    未装时它返回 `GardenCtx::absent()`，下面的工具表**与改动前逐字一致**。
                    let gctx = self.garden_ctx().await;
                    Ok(json!({
                        // ⚠️ 2026-12-09：改回瘦目录。驻留工具给完整 schema，其余只给一句话 + 参数名，
                        // 完整 schema 走 tool_schema({name})。这样不依赖任何宿主的懒加载插件。
                        "tools": tools_list_response_with_garden(&self.agent_id, &self.layout.data_root, &gctx)
                    }))
                }
            }
            "tools/call" => {
                let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
                let call_outcome = if self.profile == McpProfile::Maintenance {
                    let include_private = self.has_private_maintenance_capability();
                    if !crate::tools::is_allowed_maint_tool(name, include_private) {
                        Err((-32602, format!("维护专用 MCP 不允许调用此工具：{name}")))
                    } else if crate::tools::PRIVATE_MAINTENANCE_NAMES.contains(&name) {
                        Ok(self.private_maintenance_call(name, &args).await.map(VisibleResult::json))
                    } else {
                        Ok(self.dispatch_tool_result(name, &args, &GardenCtx::absent()).await)
                    }
                } else {
                    let gctx = self.garden_ctx().await;
                    if !is_known_tool_gated(name, &gctx) {
                        Err((-32602, format!("没有这个工具：{name}")))
                    } else {
                        Ok(self.dispatch_tool_result(name, &args, &gctx).await)
                    }
                };
                match call_outcome {
                    Err(e) => Err(e),
                    Ok(dispatch_res) => match dispatch_res {
                        Ok(res) => {
                            // ⚠️⚠️ 兼容硬点：**除了带图的花园读工具，所有工具都必须保持
                            //    原来的「单个 text 块」返回**。多块 content 虽然合法，
                            //    但宿主对它的渲染路径不同（有的会把多块拼成一段、
                            //    有的逐块单独出），换掉就等于给每一个现有工具改行为。
                            //    所以只有 `images` 非空时才走多块分支。
                            if res.has_images() {
                                let mut content: Vec<Value> = Vec::with_capacity(res.images.len() + 1);
                                content.push(json!({
                                    "type": "text",
                                    "text": serde_json::to_string_pretty(&res.value).unwrap_or_default(),
                                }));
                                for img in &res.images {
                                    content.push(json!({
                                        "type": "image",
                                        "data": img.data,
                                        "mimeType": img.mime,
                                    }));
                                }
                                Ok(json!({
                                    "content": content,
                                    "structuredContent": res.value,
                                }))
                            } else {
                                let content = json!([{ "type": "text", "text": serde_json::to_string_pretty(&res.value).unwrap_or_default() }]);
                                Ok(json!({
                                    "content": content,
                                    "structuredContent": res.value,
                                }))
                            }
                        }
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
        let gctx = self.garden_ctx().await;
        let res = self.dispatch_tool_result(name, args, &gctx).await?;
        Ok(res.value)
    }

    /// 花园上下文：扫盘结果 + supervisor 报的工作区（如果有）。
    ///
    /// ⚠️ 为什么要问 supervisor 要 `workspacePath`：`UC_EXTENSIONS_DIR` 能把扩展根
    ///    指到任意位置，那时路径里没有 `extensions/vr-garden/workspace` 这个固定片段，
    ///    只能靠 supervisor 报的规范化绝对路径来判「这个会话在不在花园」。
    ///    supervisor 没起（MCP 单跑 / 测试）就只用固定片段那条判据 —— 那是老路径，够用。
    ///
    /// ⚠️⚠️ **只在需要时才打这趟 HTTP**（本块自查抓到的一条性能坑）：
    ///    固定路径片段已经命中时（正常安装形态就是这种），再问 supervisor 完全是白烧 ——
    ///    而控制面没起时那一问要等满 1.5 秒超时。`tools/list` 是每次握手都要调的高频入口，
    ///    为一条已经能确定的结论付 1.5 秒，代价是宿主握手可能超时、工具表直接不注册。
    ///    所以：**片段没命中才去问**（那是「扩展被重定位」这种少数情形）。
    pub async fn garden_ctx(&self) -> GardenCtx {
        let mut ctx = garden::scan_cached();
        if ctx.installed && !ctx.workspace_matches(&ctx.current_workspace) {
            if let Some(ws) = self.garden_workspace_from_supervisor().await {
                // 只在 supervisor 报的值看起来确实是路径时采用（防脏数据把判据带歪）。
                if ws.contains("vr-garden") || ws.replace('\\', "/").to_lowercase().contains("/workspace") {
                    ctx.workspace = Some(std::path::PathBuf::from(ws));
                }
            }
        }
        // 测试工作区借绑放行：只在「未在正式花园工作区」时才去问控制面，
        // 不为正常路径增加一次 HTTP。
        if ctx.installed && !ctx.in_garden_workspace() && !ctx.garden_bound {
            ctx.garden_bound = self.garden_binding_targets_current_workspace().await;
        }
        ctx
    }

    /// 问 supervisor 要 `vr-garden` 的 `workspacePath`。
    ///
    /// ⚠️ 带一个 1 秒的进程内缓存：`tools/list` 是高频调用，每次都打一趟控制面
    ///    属于白烧（而且控制面没起时每次都要等超时，那会把 `tools/list` 拖慢到不能用）。
    ///    ⚠️ **失败也要缓存**：控制面没起时如果只缓存成功值，那么每秒都会重试一次、
    ///    每次都等满超时 —— 缓存空值的意义在于"这一秒内别再去撞同一堵墙"。
    async fn garden_workspace_from_supervisor(&self) -> Option<String> {
        let now = std::time::Instant::now();
        {
            let g = self.garden_ws_cache.lock().unwrap();
            if let Some((at, val)) = g.as_ref() {
                if now.duration_since(*at) < Duration::from_secs(1) {
                    return val.clone();
                }
            }
        }
        let val = match self
            .http_call(&self.control_base(), "/extensions", "GET", None, &[], 1_500)
            .await
        {
            Ok(v) => v
                .get("extensions")
                .and_then(Value::as_array)
                .and_then(|arr| {
                    arr.iter()
                        .find(|e| e.get("id").and_then(Value::as_str) == Some(crate::garden::GARDEN_EXT_ID))
                })
                .and_then(|e| e.get("workspacePath"))
                .and_then(Value::as_str)
                .map(str::to_string),
            Err(_) => None,
        };
        let mut g = self.garden_ws_cache.lock().unwrap();
        *g = Some((now, val.clone()));
        val
    }

    /// 真正的分发。`Value` 装不下"文字 + 图片"多块，所以这里返回 [`VisibleResult`]。
    ///
    /// ⚠️ 除花园两条工具外，所有分支都是 `VisibleResult::json(...)`，`images` 恒空，
    ///    最终在 `handle_rpc` 里落回与改动前完全一致的单个 text 块。
    pub async fn dispatch_tool_result(
        &self,
        name: &str,
        args: &Value,
        gctx: &GardenCtx,
    ) -> Result<VisibleResult, ToolErr> {
        // ── 统一懒加载入口（任务 1，2026-12-16）────────────────────────────
        // 放在最前：console_tools 的 action=call 要能转发到任意工具（包括带图的
        // 花园读），所以必须在 VisibleResult 这一层分发，图片块才不会丢。
        if name == CONSOLE_TOOLS {
            return self.console_tools_call(args, gctx).await;
        }

        // ── VR 花园 ────────────────────────────────────────────────────────
        // 先过一道开关判断，避免未装 DLC 时被任何路径调到。
        if name == GARDEN_READ || name == GARDEN_WRITE || name == GARDEN_PRESENCE || name == GARDEN_POOL_WRITE {
            if !gctx.installed {
                return Err(ToolErr::hard("unknown-tool", format!("没有这个工具：{name}")));
            }
            if name == GARDEN_POOL_WRITE {
                // ⚠️ 双重保险：`is_known_tool_gated` 已经拦过一道，这里再拦一次。
                //    原因是 `dispatch_tool` 是 pub 的，别的地方可能直接按名字调进来
                //    （测试、未来的内部调用），只靠入口那一道不够。
                //    ⚠️ 借绑放行**不**放开这条：它严格只在正式花园工作区生效。
                if !gctx.in_garden_workspace() {
                    return Ok(VisibleResult::json(json!({
                        "ok": false,
                        "code": "not-garden-workspace",
                        "error": format!("{GARDEN_POOL_WRITE} 只在花园工作区可用；当前工作区不在花园，请照常用 pool_write。"),
                    })));
                }
                return Ok(VisibleResult::json(self.garden_pool_write_call(args).await?));
            }
            return match name {
                GARDEN_READ => self.garden_read_call(args).await,
                GARDEN_WRITE => self.garden_write_call(args).await,
                _ => self.garden_presence_call(args).await,
            };
        }

        let mut value = self.dispatch_core_tool(name, args, gctx).await?;
        if matches!(name, "media_call" | "browser_control") {
            media_origin::annotate(&self.layout.data_root, name, args, &mut value);
            if value.get("ok").and_then(Value::as_bool) == Some(true) {
                // 原生音视频片段（video_clip）：网页版 Gemini 走桥接原生附件，本地多模态走一次性临时文件（阅后即焚/5分钟自动删）
                if let Some(cid) = value.pointer("/data/clipId").and_then(Value::as_str).map(str::to_string) {
                    let hdrs = self.media_headers();
                    if self.agent_id == "gemini" {
                        if let Ok(clip) = self.http_call(&self.media_base(), "/api/screenshot/fetch", "POST", Some(json!({"id": cid})), &hdrs, 20000).await {
                            if let (Some(data), Some(mime)) = (
                                clip.get("dataBase64").and_then(Value::as_str).filter(|s| !s.is_empty()),
                                clip.get("mimeType").and_then(Value::as_str).filter(|s| !s.is_empty()),
                            ) {
                                return Ok(VisibleResult::json_with_images(value, vec![ImageBlock {
                                    data: data.to_string(),
                                    mime: mime.to_string(),
                                }]));
                            }
                        }
                    } else if let Ok(mat) = self.http_call(&self.media_base(), "/api/clip/materialize", "POST", Some(json!({"id": cid})), &hdrs, 15000).await {
                        if mat.get("ok").and_then(Value::as_bool) == Some(true) {
                            if let Some(obj) = value.get_mut("data").and_then(Value::as_object_mut) {
                                if let Some(path) = mat.get("path") {
                                    obj.insert("localTempPath".into(), path.clone());
                                }
                                obj.insert("localTempNote".into(), json!("一次性临时音视频文件（已释放内存，5 分钟后自动清理）；支持原生视频/音频的客户端可直接用 read_file 读取。"));
                            }
                        }
                    }
                }
                let mut sids: Vec<String> = Vec::new();
                if let Some(sid) = value.pointer("/data/screenshotId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                    sids.push(sid.to_string());
                }
                if let Some(segs) = value.pointer("/data/segments").and_then(Value::as_array) {
                    for seg in segs.iter().take(6) {
                        if let Some(sid) = seg.get("screenshotId").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                            if !sids.iter().any(|x| x == sid) {
                                sids.push(sid.to_string());
                            }
                        }
                    }
                }
                if !sids.is_empty() {
                    let hdrs = self.media_headers();
                    let mut images = Vec::new();
                    for sid in sids {
                        if let Ok(shot) = self.http_call(&self.media_base(), "/api/screenshot/fetch", "POST", Some(json!({"id": sid})), &hdrs, 15000).await {
                            if let (Some(data), Some(mime)) = (
                                shot.get("dataBase64").and_then(Value::as_str).filter(|s| !s.is_empty()),
                                shot.get("mimeType").and_then(Value::as_str).filter(|s| !s.is_empty()),
                            ) {
                                images.push(ImageBlock {
                                    data: data.to_string(),
                                    mime: mime.to_string(),
                                });
                            }
                        }
                    }
                    if !images.is_empty() {
                        return Ok(VisibleResult::json_with_images(value, images));
                    }
                }
            }
        }
        Ok(VisibleResult::json(value))
    }

    /// `console_tools({action:"list"|"schema"|"call", name?, args?})` 的实现（任务 1）。
    ///
    /// 三端统一入口：`list` 列全部可调用工具（含隐藏的）与是否常驻；`schema`
    /// 查完整定义；`call` 按 name+args 调任意工具（保留图片块，与旧名直调等价）。
    async fn console_tools_call(
        &self,
        args: &Value,
        gctx: &GardenCtx,
    ) -> Result<VisibleResult, ToolErr> {
        let action = args
            .get("action")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        match action {
            "list" => {
                let mut entries = crate::tools::catalog_entries_with_garden(
                    &self.agent_id,
                    &self.layout.data_root,
                    gctx,
                );
                if let Some(want) = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    entries.retain(|e| e.get("name").and_then(Value::as_str) == Some(want));
                    if entries.is_empty() {
                        return Err(ToolErr::hard("unknown-tool", format!("没有这个工具：{want}")));
                    }
                }
                if let Some(kind) = args.get("kind").and_then(Value::as_str).map(str::trim) {
                    if kind == "resident" || kind == "hidden" {
                        let want_resident = kind == "resident";
                        entries.retain(|e| {
                            (e.get("resident").and_then(Value::as_bool) == Some(true)) == want_resident
                        });
                    }
                }
                let resident: Vec<&str> = resident_names_for(gctx);
                Ok(VisibleResult::json(json!({
                    "ok": true,
                    "count": entries.len(),
                    "resident": resident,
                    "tools": entries,
                    "hint": "常驻工具直接调；其余先用 console_tools({action:\"schema\", name:\"…\"}) 看完整参数，再用 console_tools({action:\"call\", name:\"…\", args:{…}}) 调用（旧名直接 tools/call 也兼容）。",
                })))
            }
            "schema" => {
                let want = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if want.is_empty() {
                    return Err(ToolErr::hard(
                        "bad-args",
                        "console_tools(action=\"schema\") 必须给 name（工具名）",
                    ));
                }
                if let Some(sub) = want.strip_prefix("office_call.") {
                    let sub_res = self.office_shortcut_schema_lookup(sub.trim()).await?;
                    return Ok(VisibleResult::json(sub_res));
                }
                if let Some(sub) = want.strip_prefix("memory_call.") {
                    let sub_res = self.memory_shortcut_schema_lookup(sub.trim(), gctx)?;
                    return Ok(VisibleResult::json(sub_res));
                }
                let Some(def) = crate::tools::full_tool_def_with_garden(
                    &self.agent_id,
                    &self.layout.data_root,
                    gctx,
                    want,
                ) else {
                    return Err(ToolErr::hard("unknown-tool", format!("没有这个工具：{want}")));
                };
                Ok(VisibleResult::json(json!({
                    "ok": true,
                    "name": want,
                    "resident": is_resident_for(want, gctx),
                    "tool": def,
                })))
            }
            "call" => {
                let target = args
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                if target.is_empty() {
                    return Err(ToolErr::hard(
                        "bad-args",
                        "console_tools(action=\"call\") 必须给 name（要调用的工具名）",
                    ));
                }
                if target == CONSOLE_TOOLS {
                    return Err(ToolErr::hard("bad-args", "console_tools 不能调用自己"));
                }
                if !is_known_tool_gated(target, gctx) {
                    return Err(ToolErr::hard("unknown-tool", format!("没有这个工具：{target}")));
                }
                let inner = args.get("args").cloned().unwrap_or_else(|| json!({}));
                if !inner.is_object() {
                    return Err(ToolErr::hard("bad-args", "console_tools 的 args 要是一个对象（该工具的参数）"));
                }
                Box::pin(self.dispatch_tool_result(target, &inner, gctx)).await
            }
            other => Err(ToolErr::hard(
                "bad-args",
                format!("console_tools 的 action 只能是 list / schema / call（收到：{other:?}）"),
            )),
        }
    }

    async fn dispatch_core_tool(
        &self,
        name: &str,
        args: &Value,
        gctx: &GardenCtx,
    ) -> Result<Value, ToolErr> {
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
                if mine == "1" && self.agent_id.is_empty() {
                    return Ok(json!({
                        "ok": false,
                        "code": "no-identity",
                        "error": "mine=true 检索交接需要配置 CONSOLE_AGENT_ID",
                    }));
                }
                let req_topk = if category.is_some() { 20 } else { want };
                let mut qs = format!(
                    "/recall?q={}&topK={req_topk}&domain={}&mine={mine}",
                    urlencoding::encode(query),
                    urlencoding::encode(domain)
                );
                if let Some(ws) = args.get("workspace").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                    qs.push_str(&format!("&workspace={}", urlencoding::encode(ws)));
                }
                if let Some(m) = args.get("mode").and_then(|v| v.as_str()) {
                    qs.push_str(&format!("&mode={}", urlencoding::encode(m)));
                }
                if let Some(owner) = args.get("owner").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                    qs.push_str(&format!("&owner={}", urlencoding::encode(owner)));
                }
                if let Some(inc) = args.get("includeOthers").and_then(|v| v.as_bool()) {
                    qs.push_str(&format!("&includeOthers={inc}"));
                }
                // 可选：把调用方的会话标识透传给记忆服务，用于 heat.last_seen_session。
                if let Some(sess) = args.get("session").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                    qs.push_str(&format!("&session={}", urlencoding::encode(sess)));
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
                if let Some(owner) = args.get("owner").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                    params.push(format!("owner={}", urlencoding::encode(owner)));
                }
                if let Some(inc) = args.get("includeOthers").and_then(|v| v.as_bool()) {
                    params.push(format!("includeOthers={inc}"));
                }
                // 可选：把调用方的会话标识透传给记忆服务，用于 heat.last_seen_session。
                if let Some(sess) = args.get("session").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                    params.push(format!("session={}", urlencoding::encode(sess)));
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
                let domain = args.get("domain").and_then(|v| v.as_str()).unwrap_or("memory");
                let explicit_ws = args
                    .get("workspace")
                    .or_else(|| args.get("ws"))
                    .or_else(|| args.get("工作区"))
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                let resolved_ws = explicit_ws.or_else(|| {
                    let cur = gctx.current_workspace.trim();
                    if !cur.is_empty() {
                        Some(cur.to_string())
                    } else {
                        gctx.workspace.as_ref().map(|p| p.to_string_lossy().to_string())
                    }
                });
                if domain == "handover" && resolved_ws.is_none() {
                    return Ok(json!({
                        "ok": false,
                        "code": "workspace-required",
                        "error": "写入交接（domain=handover）必须提供 workspace（工作区路径或名称），避免落成未分类",
                    }));
                }
                let name = self.ensure_name().await;
                let mut body = args.clone();
                let mut headers = self.mem_headers();
                if let Some(ws) = resolved_ws {
                    if let Some(obj) = body.as_object_mut() {
                        if !obj.contains_key("workspace") && !obj.contains_key("ws") && !obj.contains_key("工作区") {
                            obj.insert("workspace".into(), json!(ws));
                        }
                    }
                    // 2026-12-20 修复：HTTP 头只能放 ASCII，中文工作区路径（如 D:\unity\unity项目\vr-aichat）
                    // 直接塞进 header 会让 reqwest 报 builder error: failed to parse header value。
                    // 这里先 URL 编码，后端 console-memory 读 x-console-workspace 时再解码。
                    headers.push(("x-console-workspace", urlencoding::encode(&ws).into_owned()));
                }
                if let Some(obj) = body.as_object_mut() {
                    obj.insert("by".into(), json!(self.agent_id));
                }
                match self
                    .http_call(&self.memory_base(), "/remember", "POST", Some(body), &headers, 20000)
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
            "transcript_search" => {
                self.http_call(
                    &self.memory_base(),
                    "/transcript/search",
                    "POST",
                    Some(args.clone()),
                    &self.mem_headers(),
                    20000,
                )
                .await
            }
            "transcript_context" => {
                match self
                    .http_call(
                        &self.memory_base(),
                        "/transcript/context",
                        "POST",
                        Some(args.clone()),
                        &self.mem_headers(),
                        20000,
                    )
                    .await
                {
                    Ok(v) => Ok(v),
                    Err(e) if matches!(e.status, Some(400 | 404)) => {
                        Ok(e.body.unwrap_or_else(|| json!({ "ok": false, "code": "bad-args", "error": e.message })))
                    }
                    Err(e) => Err(e),
                }
            }
            "episodic_draft" => {
                let mut body = args.clone();
                let example = json!({"tool":"episodic_draft","args":{"workspace":"D:/project","title":"经历","body":"第一视角记录"}});
                let workspace = match Self::resolve_memory_shortcut_workspace(args.as_object(), &example) {
                    Ok(v)=>v, Err(e)=>return Ok(e),
                };
                body["workspace"] = json!(workspace);
                self.http_call(&self.memory_base(), "/episodic/draft", "POST", Some(body), &self.mem_headers(), 20000).await
            }
            "maint_status" => {
                if self.profile != McpProfile::Maintenance {
                    return Ok(json!({"ok":false,"code":"maintenance-profile-required","error":"维护接口仅限维护专用 MCP（console-mcp --profile maint）调用"}));
                }
                self.http_call(
                    &self.memory_base(),
                    "/maint/status",
                    "GET",
                    None,
                    &self.maintenance_headers(),
                    20000,
                )
                .await
            }
            "maint_claim" => {
                if self.profile != McpProfile::Maintenance {
                    return Ok(json!({"ok":false,"code":"maintenance-profile-required","error":"维护接口仅限维护专用 MCP（console-mcp --profile maint）调用"}));
                }
                match self
                    .http_call(
                        &self.memory_base(),
                        "/maint/claim",
                        "POST",
                        Some(args.clone()),
                        &self.maintenance_headers(),
                        25000,
                    )
                    .await
                {
                    Ok(v) => Ok(v),
                    Err(e) if matches!(e.status, Some(400 | 404 | 409)) => {
                        Ok(e.body.unwrap_or_else(|| json!({ "ok": false, "code": "claim-failed", "error": e.message })))
                    }
                    Err(e) => Err(e),
                }
            }
            "maint_apply" => {
                if self.profile != McpProfile::Maintenance {
                    return Ok(json!({"ok":false,"code":"maintenance-profile-required","error":"维护接口仅限维护专用 MCP（console-mcp --profile maint）调用"}));
                }
                match self
                    .http_call(
                        &self.memory_base(),
                        "/maint/apply",
                        "POST",
                        Some(args.clone()),
                        &self.maintenance_headers(),
                        30000,
                    )
                    .await
                {
                    Ok(v) => Ok(v),
                    Err(e) if matches!(e.status, Some(400 | 404 | 409)) => {
                        Ok(e.body.unwrap_or_else(|| json!({ "ok": false, "code": "apply-failed", "error": e.message })))
                    }
                    Err(e) => Err(e),
                }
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
                    return Ok(json!({
                        "ok": false,
                        "code": "bad-args",
                        "field": "tool",
                        "error": "必须给 tool（快捷项 resume / recall / remember / schema 或扩展记忆工具名）",
                        "example": { "tool": "recall", "args": { "query": "最近验收", "limit": 5 } },
                    }));
                }
                match target {
                    "resume" => return self.memory_shortcut_resume(args).await,
                    "recall" => return self.memory_shortcut_recall(args).await,
                    "remember" => return self.memory_shortcut_remember(args, gctx).await,
                    "schema" => {
                        let sub = args
                            .get("args")
                            .and_then(|v| v.get("name"))
                            .or_else(|| args.get("name"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .unwrap_or("");
                        return self.memory_shortcut_schema_lookup(sub, gctx);
                    }
                    _ => {}
                }
                if matches!(target, "maint_status" | "maint_claim" | "maint_apply")
                    || crate::tools::PRIVATE_MAINTENANCE_NAMES.contains(&target)
                {
                    return Ok(json!({
                        "ok": false,
                        "code": "maintenance-profile-required",
                        "error": "维护接口已从普通 MCP 拆分，请使用维护专用 MCP（console-mcp --profile maint）直接调用"
                    }));
                }
                let allowed = CATALOG_MEMORY_NAMES.contains(&target)
                    || (VISIBLE_CORE_ORDER.contains(&target)
                        && (target.starts_with("memory_") || target.starts_with("pool_") || target == "feel"))
                    // 花园专用收尾工具也走 memory_call 的转发口（它和 pool_write 是一族）。
                    || (target == GARDEN_POOL_WRITE && gctx.in_garden_workspace());
                if !allowed {
                    return Err(ToolErr::hard("bad-args", format!("memory_call 不放行 {target}")));
                }
                // ⚠️⚠️ 花园工作区里**真正拦掉** `pool_write`。
                //
                //    这不是"多此一举的通知"：说明文字（tools/list 的 description、
                //    console_catalog 的 brief）只能影响模型的判断，模型仍可能照着
                //    旧习惯直接调 pool_write。那一下如果不拦，VR 里的对话就会落到
                //    办公室口径的竞争档里、也不带来源标记 —— 蓝图 §一.6 要的
                //    「自动打标签」就整个落空。所以这里是**最后一道真拦截**。
                //
                //    ⚠️ 拦的只有 pool_write 一条。所有**读**记忆的工具
                //    （memory_search / memory_get / pool_search / memory_list …）
                //    一个字都不动 —— 蓝图明确「不改读取权限」。
                if target == "pool_write" && gctx.in_garden_workspace() {
                    return Err(ToolErr::hard(
                        "garden-use-garden-pool-write",
                        format!(
                            "当前在 VR 花园工作区，pool_write 已屏蔽。请改用 {GARDEN_POOL_WRITE}（参数与 pool_write 完全一致，MCP 会自动加上「来自 VR 空间」的来源标记）。"
                        ),
                    ));
                }
                let inner_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
                Box::pin(self.dispatch_core_tool(target, &inner_args, gctx)).await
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
                let mut env = json!({
                    "id": format!("msg-{}-{rnd:06x}", chrono::Utc::now().timestamp_millis()),
                    "source": self.agent_id,
                    "specversion": "1.0",
                    "type": args.get("type"),
                    "to": args.get("to"),
                    "time": chrono::Utc::now().to_rfc3339(),
                    "data": args.get("data"),
                });
                if let Some(ir) = args
                    .get("inreplyto")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    if let Some(obj) = env.as_object_mut() {
                        obj.insert("inreplyto".to_string(), json!(ir));
                    }
                }
                self.office_call_http("/api/message", "POST", Some(json!({ "memberId": self.agent_id, "envelope": env }))).await
            }
            "office_call" => {
                if self.agent_id.is_empty() {
                    return Ok(json!({ "ok": false, "code": "no-identity", "error": "本进程没有配置 CONSOLE_AGENT_ID" }));
                }
                let tool = args.get("tool").and_then(|v| v.as_str()).map(str::trim).unwrap_or("");
                if tool.is_empty() {
                    return Ok(json!({
                        "ok": false,
                        "code": "bad-args",
                        "field": "tool",
                        "error": "必须指定 tool（快捷项 send / reply / read / schema，或后端工具名）",
                        "example": { "tool": "send", "args": { "to": ["alice"], "text": "请回执" } }
                    }));
                }
                if Self::should_route_office_v2(tool, args) {
                    return self.office_call_v2(tool, args).await;
                }
                match tool {
                    "schema" => {
                        let sub = args
                            .get("args")
                            .and_then(|a| a.get("name"))
                            .or_else(|| args.get("name"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .unwrap_or("");
                        self.office_shortcut_schema_lookup(sub).await
                    }
                    "send" => self.office_shortcut_send(false, args, gctx).await,
                    "reply" => self.office_shortcut_send(true, args, gctx).await,
                    "read" => self.office_shortcut_read(args).await,
                    _ => {
                        let inner_args = args.get("args").cloned().unwrap_or_else(|| json!({}));
                        self.office_call_http(
                            "/api/call",
                            "POST",
                            Some(json!({ "memberId": self.agent_id, "tool": tool, "args": inner_args })),
                        )
                        .await
                    }
                }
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
                    let trimmed = p.trim();
                    let sym = std::fs::symlink_metadata(trimmed)
                        .map_err(|e| ToolErr::hard("client-error", format!("读文件失败：{e}")))?;
                    if sym.file_type().is_symlink() {
                        return Err(ToolErr::hard("bad-args", "不允许发送符号链接文件"));
                    }
                    if !sym.is_file() {
                        return Err(ToolErr::hard("bad-args", format!("不是文件：{p}")));
                    }
                    if sym.len() as usize > MAX_IMAGE_BYTES {
                        return Err(ToolErr::hard("too-large", "图片超过 20MB 上限"));
                    }
                    let canon = std::fs::canonicalize(trimmed)
                        .map_err(|e| ToolErr::hard("client-error", format!("路径解析失败：{e}")))?;
                    let mut allowed_roots: Vec<PathBuf> = vec![
                        self.layout.data_root.clone(),
                        std::env::temp_dir(),
                    ];
                    if !gctx.current_workspace.trim().is_empty() {
                        allowed_roots.push(PathBuf::from(gctx.current_workspace.trim()));
                    }
                    if let Some(ws) = gctx.workspace.as_ref() {
                        allowed_roots.push(ws.clone());
                    }
                    if let Ok(cwd) = std::env::current_dir() {
                        allowed_roots.push(cwd);
                    }
                    let allowed_canon: Vec<PathBuf> = allowed_roots
                        .into_iter()
                        .filter_map(|r| std::fs::canonicalize(r).ok())
                        .collect();
                    if !allowed_canon.iter().any(|root| canon.starts_with(root)) {
                        return Err(ToolErr::hard(
                            "forbidden-path",
                            "filePath 超出允许范围（仅限当前工作区、UC 数据目录或临时目录内的图片）",
                        ));
                    }
                    std::fs::read(&canon).map_err(|e| ToolErr::hard("client-error", e.to_string()))?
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
                    let raw_url = iurl.unwrap().trim();
                    let parsed = reqwest::Url::parse(raw_url)
                        .map_err(|e| ToolErr::hard("bad-args", format!("imageUrl 不合法：{e}")))?;
                    if !matches!(parsed.scheme(), "http" | "https") {
                        return Err(ToolErr::hard("bad-args", "imageUrl 只允许 http/https 协议"));
                    }
                    let host = parsed.host_str().unwrap_or("").to_ascii_lowercase();
                    if host.is_empty()
                        || host == "localhost"
                        || host.ends_with(".localhost")
                        || host.ends_with(".local")
                    {
                        return Err(ToolErr::hard("forbidden-url", "imageUrl 禁止访问本机或内网域名"));
                    }
                    if let Ok(ip) = host.trim_matches(|c| c == '[' || c == ']').parse::<std::net::IpAddr>() {
                        let blocked = match ip {
                            std::net::IpAddr::V4(v4) => {
                                v4.is_loopback()
                                    || v4.is_private()
                                    || v4.is_link_local()
                                    || v4.is_unspecified()
                                    || v4.is_broadcast()
                                    || v4.is_multicast()
                            }
                            std::net::IpAddr::V6(v6) => {
                                v6.is_loopback()
                                    || v6.is_unspecified()
                                    || v6.is_multicast()
                                    || (v6.segments()[0] & 0xfe00) == 0xfc00
                                    || (v6.segments()[0] & 0xffc0) == 0xfe80
                            }
                        };
                        if blocked {
                            return Err(ToolErr::hard("forbidden-url", "imageUrl 禁止访问环回、私网或链路本地地址"));
                        }
                    }
                    let no_redir_client = reqwest::Client::builder()
                        .redirect(reqwest::redirect::Policy::none())
                        .timeout(Duration::from_secs(15))
                        .build()
                        .map_err(|e| ToolErr::hard("client-error", format!("构造下载客户端失败：{e}")))?;
                    let resp = no_redir_client
                        .get(parsed)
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
                let mut r = Box::pin(self.dispatch_core_tool(
                    "office_send",
                    &json!({ "to": to, "type": mtype, "data": { "text": body_text } }),
                    gctx,
                ))
                .await?;
                r["image"] = json!({ "path": dest_str, "bytes": bytes.len(), "ext": ext });
                Ok(r)
            }
            "media_ops" => {
                // 成员身份只来自本进程的 CONSOLE_AGENT_ID；调用方参数里的 memberId 一律不看
                if self.agent_id.is_empty() {
                    return Err(ToolErr::hard("no-identity", "media_ops 需要已认证成员身份：本进程没有 CONSOLE_AGENT_ID"));
                }
                let mut body = json!({});
                if let Some(p) = args.get("platform").and_then(|v| v.as_str()) {
                    body["platform"] = json!(p);
                }
                let hdrs = self.media_headers();
                self.http_call(&self.media_base(), "/api/media_ops", "POST", Some(body), &hdrs, 15000).await
            }
            "media_call" => {
                if self.agent_id.is_empty() {
                    return Err(ToolErr::hard("no-identity", "media_call 需要已认证成员身份：本进程没有 CONSOLE_AGENT_ID"));
                }
                let op = args.get("op").and_then(|v| v.as_str()).unwrap_or("");
                let platform = args.get("platform").and_then(|v| v.as_str()).unwrap_or("");
                if !matches!(platform, "bili" | "douyin") {
                    return Err(ToolErr::hard("bad-args", "platform 必须是 bili 或 douyin"));
                }
                // P4 只读扩展查询（op="p4:search" / "p4:recommend_feed" / "p4:danmaku" …）走同一个 media_call 入口，
                // 由 console-media 的 p4 闸门裁决（默认未验证 → capability-unverified；隔离回归模式才在合成端点取数）。
                if op.starts_with("p4:") {
                    let mut body = json!({ "platform": platform, "op": op, "args": args.get("args").cloned().unwrap_or_else(|| json!({})) });
                    for k in ["leaseVersion", "pageEpoch", "approvalId"] {
                        if let Some(v) = args.get(k) { body[k] = v.clone(); }
                    }
                    let hdrs = self.media_headers();
                    return self.http_call(&self.media_base(), "/api/media_call", "POST", Some(body), &hdrs, 30000).await;
                }
                let Some(def) = find_media_op(op) else {
                    // 旧 op（video/subtitle/im_send/...）不再存在：明确告知，不假装兼容
                    return Err(ToolErr::hard("bad-args", format!("media_call 没有这个操作：{op}。可用：account_identity / video_detail / comments_list / user_videos / comments_replies / current_subtitles / current_frame / video_seek / p4:search / p4:recommend_feed / p4:danmaku / p4:messages_list / p4:group_list（先 media_ops 查可用性；受控写入以 media_ops 列表为准）")));
                };
                // 只透传白名单参数；memberId/agentId 之类身份字段即使被塞进 args 也会被后端忽略（身份只认头）
                let mut body = json!({ "platform": platform, "op": def.op, "args": args.get("args").cloned().unwrap_or_else(|| json!({})) });
                for k in ["leaseVersion", "pageEpoch", "approvalId"] {
                    if let Some(v) = args.get(k) {
                        body[k] = v.clone();
                    }
                }
                let hdrs = self.media_headers();
                let timeout_ms = match def.op {
                    "video_watch" => 120_000,
                    "video_clip" => 45_000,
                    _ => 30_000,
                };
                self.http_call(&self.media_base(), "/api/media_call", "POST", Some(body), &hdrs, timeout_ms).await
            }
            "browser_control" => {
                if self.agent_id.is_empty() {
                    return Err(ToolErr::hard("no-identity", "browser_control 需要已认证成员身份：本进程没有 CONSOLE_AGENT_ID"));
                }
                let platform = args.get("platform").and_then(|v| v.as_str()).unwrap_or("");
                let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
                if !matches!(platform, "bili" | "douyin") {
                    return Err(ToolErr::hard("bad-args", "platform 必须是 bili 或 douyin"));
                }
                if action.is_empty() {
                    return Err(ToolErr::hard("bad-args", "缺少 action"));
                }
                let mut body = json!({ "platform": platform, "action": action, "args": args.get("args").cloned().unwrap_or_else(|| json!({})) });
                for k in ["instance", "leaseVersion", "pageEpoch", "approvalId"] {
                    if let Some(v) = args.get(k) {
                        body[k] = v.clone();
                    }
                }
                let hdrs = self.media_headers();
                self.http_call(&self.media_base(), "/api/browser_control", "POST", Some(body), &hdrs, 30000).await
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
                // ⚠️ 走带花园上下文的版本：花园工作区里 `pool_write` 那条 brief 要换成
                //    「请改用 garden_pool_write」。未装 DLC 时输出与改动前逐字一致。
                catalog_response_with_garden(group, &self.layout.data_root, gctx)
                    .map_err(|(code, msg)| ToolErr::hard(&code, msg))
            }
            TOOL_SCHEMA_NAME => {
                // 兼容别名（2026-12-16 起被 console_tools(action="schema") 取代，
                // 不再常驻于 tools/list；旧调用仍可按名字直调）。
                let want = args.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
                if want.is_empty() {
                    let names: Vec<Value> = crate::tools::catalog_entries_with_garden(
                        &self.agent_id,
                        &self.layout.data_root,
                        gctx,
                    )
                    .iter()
                    .map(|e| {
                        json!({
                            "name": e.get("name").cloned().unwrap_or(Value::Null),
                            "resident": e.get("resident").cloned().unwrap_or(Value::Bool(false)),
                        })
                    })
                    .collect();
                    return Ok(json!({
                        "ok": true,
                        "tools": names,
                        "note": "resident=true 的工具直接出现在 tools/list 里（带完整 schema）；其余的用 console_tools({action:\"schema\", name}) 查。",
                    }));
                }
                let Some(def) =
                    crate::tools::full_tool_def_with_garden(&self.agent_id, &self.layout.data_root, gctx, want)
                else {
                    return Err(ToolErr::hard("unknown-tool", format!("没有这个工具：{want}")));
                };
                Ok(json!({
                    "ok": true,
                    "name": want,
                    "resident": is_resident_for(want, gctx),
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
                // ⚠️ 2026-12-13（猫猫审查）：必须透传 purpose。
                //    宿主的 `/console/switch-session` 已经支持按 purpose 换会话了，
                //    但 MCP 这一层不带，就等于整条链断在这里：花园满上下文时调
                //    `console_switch_session` 换出来的是**办公室那条绑定**的会话。
                //    ⚠️ 缺省不传（不是显式 "office"）：三宿主都把"没有这个字段"当 office，
                //       少塞一个字段就少一处可能与旧调用方不一致的地方。
                let mut body = json!({
                    "agentId": self.agent_id,
                    "workspace": args.get("workspace").and_then(|v| v.as_str()).unwrap_or(""),
                    "fromSessionId": args.get("fromSessionId").and_then(|v| v.as_str()).unwrap_or(""),
                });
                if let Some(p) = args.get("purpose").and_then(|v| v.as_str()).map(str::trim) {
                    if !p.is_empty() {
                        body["purpose"] = json!(p);
                    }
                }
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

    fn should_route_office_v2(tool: &str, args: &Value) -> bool {
        let op = tool.trim().to_ascii_lowercase();
        if matches!(
            op.as_str(),
            "resolve_workspace"
                | "list_workspaces"
                | "list_rooms"
                | "get_room"
                | "list_members"
                | "read_message"
                | "read_wake"
                | "list_messages"
                | "mark_read"
                | "archive_read"
        ) {
            return true;
        }
        if matches!(
            std::env::var("CONSOLE_OFFICE_V2")
                .unwrap_or_default()
                .trim()
                .to_ascii_lowercase()
                .as_str(),
            "1" | "true" | "yes" | "on"
        ) && op != "schema"
        {
            return true;
        }
        if !matches!(
            op.as_str(),
            "send" | "reply" | "read" | "read_messages" | "heartbeat"
        ) {
            return false;
        }
        let inner = args.get("args").and_then(Value::as_object);
        let top = args.as_object();
        let has_key = |k: &str| {
            inner.is_some_and(|o| o.contains_key(k)) || top.is_some_and(|o| o.contains_key(k))
        };
        const V2_KEYS: &[&str] = &[
            "roomId",
            "room_id",
            "workspaceId",
            "workspace_id",
            "wsId",
            "replyTo",
            "reply_to",
            "replyPolicy",
            "reply_policy",
            "sessionId",
            "session_id",
            "from_session",
            "mentions",
            "requestId",
            "request_id",
            "afterCursor",
            "after_cursor",
            "beforeCursor",
            "before_cursor",
            "archive",
        ];
        if V2_KEYS.iter().any(|k| has_key(k)) {
            return true;
        }
        let msg_id = inner
            .and_then(|o| o.get("msgId").or_else(|| o.get("msg_id")))
            .or_else(|| top.and_then(|o| o.get("msgId").or_else(|| o.get("msg_id"))))
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        msg_id.starts_with("msg_")
    }

    async fn office_call_v2(&self, tool: &str, args: &Value) -> Result<Value, ToolErr> {
        let mut inner_map = match args.get("args") {
            Some(Value::Object(m)) => m.clone(),
            Some(Value::Null) | None => serde_json::Map::new(),
            Some(_) => {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "args",
                    "error": "args 必须是对象",
                }));
            }
        };
        // Also merge any top-level v2 convenience keys not nested inside `args`
        // (excluding meta keys `tool`/`args`), without overriding explicit `args.*`.
        if let Some(top) = args.as_object() {
            for (k, v) in top {
                if k == "tool" || k == "args" {
                    continue;
                }
                inner_map.entry(k.clone()).or_insert_with(|| v.clone());
            }
        }
        let body = json!({
            "callerAgent": self.agent_id,
            "tool": tool,
            "args": Value::Object(inner_map),
        });
        match self
            .office_call_http("/api/v2/mcp/call", "POST", Some(body))
            .await
        {
            Ok(v) => Ok(v),
            Err(e) => {
                if let (Some(status), Some(err_body)) = (e.status, e.body.clone()) {
                    if (400..500).contains(&status) {
                        return Ok(err_body);
                    }
                }
                Err(e)
            }
        }
    }

    async fn office_shortcut_schema_lookup(&self, sub: &str) -> Result<Value, ToolErr> {
        let example = json!({ "tool": "schema", "args": { "name": "send" } });
        if sub.is_empty() {
            let shortcuts: Vec<Value> = crate::tools::office_shortcut_schemas()
                .into_iter()
                .map(|s| {
                    json!({
                        "name": s["name"],
                        "layer": "mcp-shortcut",
                        "description": s["description"],
                        "example": s["example"],
                    })
                })
                .collect();
            let (backend_tools, backend_ok) = match self.office_call_http("/api/tools", "GET", None).await {
                Ok(v) => {
                    let list: Vec<Value> = v
                        .get("tools")
                        .and_then(|t| t.as_array())
                        .map(|arr| {
                            arr.iter()
                                .map(|item| {
                                    json!({
                                        "name": item.get("name").cloned().unwrap_or(Value::Null),
                                        "layer": "office-backend",
                                        "description": item.get("description").cloned().unwrap_or(Value::Null),
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    (list, true)
                }
                Err(_) => (Vec::new(), false),
            };
            return Ok(json!({
                "ok": true,
                "shortcuts": shortcuts,
                "v2Tools": crate::tools::office_v2_schemas(),
                "backendTools": backend_tools,
                "backendAvailable": backend_ok,
                "hint": "查单个子项的完整 inputSchema 请传 office_call({tool:\"schema\", args:{name:\"<工具名>\"}}) 或 console_tools({action:\"schema\", name:\"office_call.<工具名>\"})。",
            }));
        }
        if let Some(def)=crate::tools::office_v2_schemas().into_iter().find(|s|s["name"].as_str()==Some(sub)) {
            return Ok(json!({"ok":true,"layer":"office-v2","name":sub,"tool":def}));
        }
        if let Some(def) = crate::tools::office_shortcut_schema(sub) {
            return Ok(json!({
                "ok": true,
                "layer": "mcp-shortcut",
                "name": sub,
                "tool": def,
            }));
        }
        let resp = self.office_call_http("/api/tools", "GET", None).await?;
        let found = resp
            .get("tools")
            .and_then(|t| t.as_array())
            .and_then(|arr| {
                arr.iter()
                    .find(|item| item.get("name").and_then(|v| v.as_str()) == Some(sub))
                    .cloned()
            });
        if let Some(def) = found {
            Ok(json!({
                "ok": true,
                "layer": "office-backend",
                "name": sub,
                "tool": def,
            }))
        } else {
            Ok(json!({
                "ok": false,
                "code": "unknown-office-tool",
                "field": "name",
                "error": format!("未找到办公室快捷项或后端工具：{sub}"),
                "example": example,
            }))
        }
    }

    async fn office_shortcut_send(
        &self,
        is_reply: bool,
        args: &Value,
        gctx: &GardenCtx,
    ) -> Result<Value, ToolErr> {
        let example = if is_reply {
            json!({ "tool": "reply", "args": { "to": "alice", "text": "收到", "inreplyto": "msg-1" } })
        } else {
            json!({ "tool": "send", "args": { "to": ["alice", "bob"], "text": "请分别回执" } })
        };
        let raw_inner = args.get("args");
        if let Some(v) = raw_inner {
            if !v.is_null() && !v.is_object() {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "args",
                    "error": "args 必须是对象",
                    "example": example,
                }));
            }
        }
        let inner = raw_inner.and_then(|v| v.as_object());
        if inner.and_then(|o| o.get("source")).is_some() || args.get("source").is_some() {
            return Ok(json!({
                "ok": false,
                "code": "identity-override-forbidden",
                "field": "source",
                "error": "禁止覆盖发送者身份 source；发送者由受信任进程身份 CONSOLE_AGENT_ID 决定",
                "example": example,
            }));
        }

        let raw_to = inner
            .and_then(|o| o.get("to"))
            .or_else(|| if is_reply { args.get("to") } else { None });
        let mut to_list: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        match raw_to {
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    return Ok(json!({
                        "ok": false,
                        "code": "bad-args",
                        "field": "to",
                        "error": "to 不能为空字符串",
                        "example": example,
                    }));
                }
                to_list.push(t.to_string());
            }
            Some(Value::Array(arr)) => {
                if arr.is_empty() {
                    return Ok(json!({
                        "ok": false,
                        "code": "bad-args",
                        "field": "to",
                        "error": "to 数组不能为空",
                        "example": example,
                    }));
                }
                for item in arr {
                    let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        return Ok(json!({
                            "ok": false,
                            "code": "bad-args",
                            "field": "to",
                            "error": "to 数组中的每个元素都必须是非空字符串",
                            "example": example,
                        }));
                    };
                    if seen.insert(s.to_string()) {
                        to_list.push(s.to_string());
                    }
                }
            }
            _ => {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "to",
                    "error": "to 必须是非空收件人 id 字符串或非空字符串数组",
                    "example": example,
                }));
            }
        }

        let raw_text = inner
            .and_then(|o| o.get("text"))
            .or_else(|| if is_reply { args.get("text") } else { None });
        let Some(text) = raw_text.and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(json!({
                "ok": false,
                "code": "bad-args",
                "field": "text",
                "error": "text 必须是非空字符串",
                "example": example,
            }));
        };

        let raw_ir = inner
            .and_then(|o| o.get("inreplyto"))
            .or_else(|| if is_reply { args.get("inreplyto") } else { None });
        let inreplyto = match raw_ir {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => {
                let t = s.trim();
                if t.is_empty() {
                    return Ok(json!({
                        "ok": false,
                        "code": "bad-args",
                        "field": "inreplyto",
                        "error": "inreplyto 若提供必须是非空原消息 id",
                        "example": example,
                    }));
                }
                Some(t.to_string())
            }
            Some(_) => {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "inreplyto",
                    "error": "inreplyto 必须是字符串",
                    "example": example,
                }));
            }
        };

        let mut send_payload = json!({
            "to": to_list,
            "type": "chat.message",
            "data": { "text": text },
        });
        if let Some(ref ir) = inreplyto {
            send_payload["inreplyto"] = json!(ir);
        }

        let resp = Box::pin(self.dispatch_core_tool("office_send", &send_payload, gctx)).await?;
        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Ok(resp);
        }

        let data = resp.get("data").unwrap_or(&Value::Null);
        let delivered = data.get("delivered").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let silent = data.get("silent").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        let skipped = data.get("skipped").and_then(|v| v.as_array()).cloned().unwrap_or_default();

        let mut recipients: Vec<Value> = Vec::new();
        let mut accounted: std::collections::HashSet<String> = std::collections::HashSet::new();

        for item in &delivered {
            let tid = item.get("targetId").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !tid.is_empty() {
                accounted.insert(tid.clone());
            }
            let mut rec = json!({
                "targetId": tid,
                "ledgered": true,
                "status": "投递器确认",
                "statusCode": "deliverer_confirmed",
            });
            if let Some(mode) = item.get("deliveryMode").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                rec["deliveryMode"] = json!(mode);
            }
            if let Some(via) = item.get("via").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                rec["via"] = json!(via);
            }
            if let Some(sid) = item.get("sessionId").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                rec["sessionId"] = json!(sid);
            }
            recipients.push(rec);
        }
        for item in &silent {
            let tid = item.get("targetId").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !tid.is_empty() {
                accounted.insert(tid.clone());
            }
            let mut rec = json!({
                "targetId": tid,
                "ledgered": true,
                "status": "未确认",
                "statusCode": "unconfirmed",
            });
            if let Some(reason) = item.get("reason").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                rec["reason"] = json!(reason);
            }
            if let Some(mode) = item.get("deliveryMode").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                rec["deliveryMode"] = json!(mode);
            }
            recipients.push(rec);
        }
        for item in &skipped {
            let tid = item.get("targetId").and_then(|v| v.as_str()).unwrap_or("").to_string();
            if !tid.is_empty() {
                accounted.insert(tid.clone());
            }
            let mut rec = json!({
                "targetId": tid,
                "ledgered": true,
                "status": "跳过",
                "statusCode": "skipped",
            });
            if let Some(reason) = item.get("reason").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                rec["reason"] = json!(reason);
            }
            recipients.push(rec);
        }
        for tid in &to_list {
            if tid != "@all" && !accounted.contains(tid) {
                recipients.push(json!({
                    "targetId": tid,
                    "ledgered": true,
                    "status": "入账",
                    "statusCode": "ledgered",
                }));
            }
        }

        let mut out = json!({
            "ok": true,
            "id": data.get("id").cloned().unwrap_or(Value::Null),
            "seq": data.get("seq").cloned().unwrap_or(Value::Null),
            "ledgered": true,
            "ledgerStatus": "入账",
            "recipients": recipients,
            "delivered": delivered,
            "silent": silent,
            "skipped": skipped,
            "note": "投递器确认仅表示已交给投递器，不代表对方已读或已开始处理；未确认不推断为已排队。",
        });
        if resp.get("duplicate").and_then(|v| v.as_bool()) == Some(true)
            || data.get("duplicate").and_then(|v| v.as_bool()) == Some(true)
        {
            out["duplicate"] = json!(true);
        }
        if let Some(ir) = inreplyto {
            out["inreplyto"] = json!(ir);
        }
        Ok(out)
    }

    async fn office_shortcut_read(&self, args: &Value) -> Result<Value, ToolErr> {
        let example = json!({ "tool": "read", "args": { "seq": 42 } });
        let raw_inner = args.get("args");
        if let Some(v) = raw_inner {
            if !v.is_null() && !v.is_object() {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "args",
                    "error": "args 必须是对象",
                    "example": example,
                }));
            }
        }
        let inner = raw_inner.and_then(|v| v.as_object());
        let has_seq = inner.and_then(|o| o.get("seq")).map(|v| !v.is_null()).unwrap_or(false);
        let has_msg_id = inner.and_then(|o| o.get("msgId")).map(|v| !v.is_null()).unwrap_or(false);
        if !has_seq && !has_msg_id {
            if inner
                .and_then(|o| o.get("afterSeq").or_else(|| o.get("sinceSeq")))
                .is_some()
            {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "afterSeq",
                    "error": "read 是精确查询，不把 afterSeq 当精确单条查询；请传 seq 或 msgId（增量范围拉取请用 read_messages）",
                    "example": example,
                }));
            }
            return Ok(json!({
                "ok": false,
                "code": "bad-args",
                "field": "seq/msgId",
                "error": "必须提供 seq 或 msgId 至少一项进行精确查询",
                "example": example,
            }));
        }

        let mut read_args = serde_json::Map::new();
        if has_seq {
            let Some(seq) = inner
                .and_then(|o| o.get("seq"))
                .and_then(|v| v.as_u64())
                .filter(|&n| n >= 1)
            else {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "seq",
                    "error": "seq 必须是大于等于 1 的整数",
                    "example": example,
                }));
            };
            read_args.insert("seq".to_string(), json!(seq));
        }
        if has_msg_id {
            let Some(msg_id) = inner
                .and_then(|o| o.get("msgId"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "msgId",
                    "error": "msgId 必须是非空字符串",
                    "example": { "tool": "read", "args": { "msgId": "msg-1" } },
                }));
            };
            read_args.insert("msgId".to_string(), json!(msg_id));
        }

        let resp = self
            .office_call_http(
                "/api/call",
                "POST",
                Some(json!({
                    "memberId": self.agent_id,
                    "tool": "read_messages",
                    "args": Value::Object(read_args),
                })),
            )
            .await?;
        if resp.get("ok").and_then(|v| v.as_bool()) != Some(true) {
            return Ok(resp);
        }
        let data = resp.get("data").unwrap_or(&Value::Null);
        if data.get("mismatch").and_then(|v| v.as_bool()) == Some(true) {
            return Ok(json!({
                "ok": false,
                "code": "seq-msgid-mismatch",
                "field": "seq/msgId",
                "error": "seq 与 msgId 不指向同一条消息",
                "example": example,
            }));
        }
        let msg = data
            .get("messages")
            .and_then(|v| v.as_array())
            .and_then(|a| a.first())
            .cloned();
        Ok(json!({
            "ok": true,
            "found": msg.is_some(),
            "message": msg.unwrap_or(Value::Null),
        }))
    }

    fn is_absolute_workspace_path(raw: &str) -> bool {
        let s = raw.trim();
        if s.is_empty() {
            return false;
        }
        let b = s.as_bytes();
        let is_win_drive = b.len() >= 3
            && b[0].is_ascii_alphabetic()
            && b[1] == b':'
            && (b[2] == b'\\' || b[2] == b'/');
        let is_unc = s.starts_with("\\\\") || s.starts_with("//");
        let is_posix = s.starts_with('/');
        is_win_drive || is_unc || is_posix
    }

    fn canonical_workspace_path(raw: &str) -> String {
        console_shared::env::canonical_workspace_key(raw)
    }

    /// 严格解析记忆快捷操作的工作区路径：
    /// 只认本次调用显式传入的绝对路径，或宿主注入的 `CONSOLE_WORKSPACE` 绝对路径。
    /// 绝不回退到服务进程 cwd、控制面历史绑定或猜测项目名。
    fn resolve_memory_shortcut_workspace(
        inner: Option<&serde_json::Map<String, Value>>,
        example: &Value,
    ) -> Result<String, Value> {
        let arg_ws = inner.and_then(|o| o.get("workspace")).filter(|v| !v.is_null());
        let arg_ws_alias = inner.and_then(|o| o.get("ws")).filter(|v| !v.is_null());
        let explicit_raw = match (arg_ws, arg_ws_alias) {
            (Some(a), Some(b)) => {
                let (Some(sa), Some(sb)) = (a.as_str(), b.as_str()) else {
                    return Err(json!({
                        "ok": false,
                        "code": "workspace-required",
                        "field": "workspace",
                        "error": "workspace 必须是明确的工作区绝对路径字符串",
                        "example": example,
                    }));
                };
                if Self::canonical_workspace_path(sa) != Self::canonical_workspace_path(sb) {
                    return Err(json!({
                        "ok": false,
                        "code": "workspace-required",
                        "field": "workspace",
                        "error": "workspace 与 ws 冲突，无法确认目标工作区；请只传一个明确的绝对路径",
                        "example": example,
                    }));
                }
                Some(sa.to_string())
            }
            (Some(a), None) => {
                let Some(sa) = a.as_str() else {
                    return Err(json!({
                        "ok": false,
                        "code": "workspace-required",
                        "field": "workspace",
                        "error": "workspace 必须是明确的工作区绝对路径字符串",
                        "example": example,
                    }));
                };
                Some(sa.to_string())
            }
            (None, Some(b)) => {
                let Some(sb) = b.as_str() else {
                    return Err(json!({
                        "ok": false,
                        "code": "workspace-required",
                        "field": "workspace",
                        "error": "workspace 必须是明确的工作区绝对路径字符串",
                        "example": example,
                    }));
                };
                Some(sb.to_string())
            }
            (None, None) => None,
        };

        if let Some(raw) = explicit_raw {
            if !Self::is_absolute_workspace_path(&raw) {
                return Err(json!({
                    "ok": false,
                    "code": "workspace-required",
                    "field": "workspace",
                    "error": "workspace 必须是绝对路径（例如 D:\\project 或 /path/to/project），不接受相对路径或空值",
                    "example": example,
                }));
            }
            return Ok(Self::canonical_workspace_path(&raw));
        }

        if let Ok(env_ws) = std::env::var(garden::WORKSPACE_ENV) {
            let trimmed = env_ws.trim();
            if Self::is_absolute_workspace_path(trimmed) {
                return Ok(Self::canonical_workspace_path(trimmed));
            }
        }

        Err(json!({
            "ok": false,
            "code": "workspace-required",
            "field": "workspace",
            "error": "缺少受信任的当前工作区绝对路径（未显式传 workspace 且宿主未注入有效的 CONSOLE_WORKSPACE）；不会猜测进程 cwd 或历史绑定，请显式传入当前项目绝对路径",
            "example": example,
        }))
    }

    fn memory_shortcut_schema_lookup(
        &self,
        sub: &str,
        gctx: &GardenCtx,
    ) -> Result<Value, ToolErr> {
        if sub.is_empty() {
            let shortcuts: Vec<Value> = crate::tools::memory_shortcut_schemas(gctx)
                .into_iter()
                .map(|s| {
                    let mut entry = json!({
                        "name": s["name"],
                        "layer": "mcp-shortcut",
                        "what": s["description"],
                    });
                    if s.get("blocked").and_then(|v| v.as_bool()) == Some(true) {
                        entry["blocked"] = json!(true);
                        entry["useInstead"] = s["useInstead"].clone();
                    }
                    entry
                })
                .collect();
            let mut extended: Vec<Value> = CATALOG_MEMORY_NAMES
                .iter()
                .map(|&n| {
                    if gctx.in_garden_workspace() && n == "pool_write" {
                        json!({
                            "name": n,
                            "layer": "extended",
                            "blocked": true,
                            "useInstead": GARDEN_POOL_WRITE,
                        })
                    } else {
                        json!({ "name": n, "layer": "extended" })
                    }
                })
                .collect();
            if gctx.in_garden_workspace() {
                extended.push(json!({ "name": GARDEN_POOL_WRITE, "layer": "garden" }));
            }
            if self.has_private_maintenance_capability() {
                extended.extend(crate::tools::PRIVATE_MAINTENANCE_NAMES.iter().map(|name| {
                    json!({"name":name,"layer":"maintenance-private"})
                }));
            }

            return Ok(json!({
                "ok": true,
                "shortcuts": shortcuts,
                "extendedTools": extended,
                "hint": "查单项完整参数：memory_call({tool:\"schema\", args:{name:\"<子项名>\"}}) 或 console_tools({action:\"schema\", name:\"memory_call.<子项名>\"})",
            }));
        }
        if let Some(def) = crate::tools::memory_shortcut_schema(gctx, sub) {
            return Ok(json!({
                "ok": true,
                "name": sub,
                "layer": "mcp-shortcut",
                "tool": def,
            }));
        }
        if self.has_private_maintenance_capability() {
            if let Some(def) = crate::tools::private_maintenance_tool_def(sub) {
                return Ok(json!({"ok":true,"name":sub,"layer":"maintenance-private","tool":def}));
            }
        }
        let is_extended = CATALOG_MEMORY_NAMES.contains(&sub)
            || (sub == GARDEN_POOL_WRITE && gctx.in_garden_workspace());
        if is_extended {
            if let Some(def) = crate::tools::full_tool_def_with_garden(
                &self.agent_id,
                &self.layout.data_root,
                gctx,
                sub,
            ) {
                return Ok(json!({
                    "ok": true,
                    "name": sub,
                    "layer": "extended",
                    "tool": def,
                }));
            }
        }
        Ok(json!({
            "ok": false,
            "code": "unknown-tool",
            "field": "name",
            "error": format!("memory_call 没有这个子项：{sub}"),
            "example": { "tool": "schema", "args": { "name": "recall" } },
        }))
    }

    async fn memory_shortcut_resume(&self, args: &Value) -> Result<Value, ToolErr> {
        let example = json!({ "tool": "resume", "args": { "workspace": r"D:\project", "includeBody": false } });
        if self.agent_id.is_empty() {
            return Ok(json!({
                "ok": false,
                "code": "no-identity",
                "error": "本进程没有配置 CONSOLE_AGENT_ID，无法确认本人交接身份",
            }));
        }
        let raw_inner = args.get("args");
        if let Some(v) = raw_inner {
            if !v.is_null() && !v.is_object() {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "args",
                    "error": "args 必须是对象",
                    "example": example,
                }));
            }
        }
        let inner = raw_inner.and_then(|v| v.as_object());
        if inner
            .and_then(|o| o.get("author").or_else(|| o.get("authorId")))
            .is_some()
            || inner.and_then(|o| o.get("mine")).and_then(|v| v.as_bool()) == Some(false)
        {
            return Ok(json!({
                "ok": false,
                "code": "identity-override-forbidden",
                "field": "author",
                "error": "resume 只允许续接本人（CONSOLE_AGENT_ID）在当前工作区的有效交接，禁止覆盖作者或跨作者查询",
                "example": example,
            }));
        }
        let ws = match Self::resolve_memory_shortcut_workspace(inner, &example) {
            Ok(w) => w,
            Err(err_val) => return Ok(err_val),
        };
        let include_body = match inner.and_then(|o| o.get("includeBody")) {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            _ => {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "includeBody",
                    "error": "includeBody 必须是布尔值 true / false",
                    "example": example,
                }));
            }
        };
        let limit = match inner.and_then(|o| o.get("limit")) {
            None | Some(Value::Null) => 1usize,
            Some(v) => match v.as_u64() {
                Some(n) if (1..=5).contains(&n) => n as usize,
                _ => {
                    return Ok(json!({
                        "ok": false,
                        "code": "bad-args",
                        "field": "limit",
                        "error": "limit 必须是 1 到 5 之间的整数",
                        "example": example,
                    }));
                }
            },
        };

        let list_path = format!(
            "/list?domain=handover&mine=true&workspace={}&limit={limit}",
            urlencoding::encode(&ws)
        );
        let resp = self
            .http_call(&self.memory_base(), &list_path, "GET", None, &self.mem_headers(), 20000)
            .await?;
        let raw_items = resp
            .get("items")
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default();

        let mut items: Vec<Value> = Vec::with_capacity(raw_items.len());
        for it in raw_items {
            let id = it.get("id").cloned().unwrap_or(Value::Null);
            let date = it.get("mtime").cloned().unwrap_or(json!(""));
            // 2026-12-21 审查 L6：缺失 version 不再静默补 1（会伪造匹配），原样回 null。
            let version = it.get("version").cloned().unwrap_or(Value::Null);
            let title = it.get("title").cloned().unwrap_or(json!(""));
            let summary = it.get("summary").cloned().unwrap_or(json!(""));
            let status = it.get("status").cloned().unwrap_or(json!("active"));
            let row_ws = it
                .get("workspaceKey")
                .and_then(|v| v.as_str())
                .map(Self::canonical_workspace_path)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| ws.clone());
            let mut out = json!({
                "id": id,
                "date": date,
                "version": version,
                "title": title,
                "summary": summary,
                "workspace": row_ws,
                "status": status,
            });
            if include_body {
                let Some(num_id) = id.as_i64() else {
                    return Ok(json!({
                        "ok": false,
                        "code": "resume-body-fetch-failed",
                        "partial": true,
                        "error": "交接条目缺少合法数字 id，无法拉取正文",
                        "workspace": ws,
                        "authorId": self.agent_id,
                        "item": out,
                    }));
                };
                let Some(expected_ver) = it.get("version").and_then(|v| v.as_i64()) else {
                    return Ok(json!({
                        "ok": false,
                        "code": "resume-version-mismatch",
                        "partial": true,
                        "itemId": num_id,
                        "expectedVersion": it.get("version").cloned().unwrap_or(Value::Null),
                        "error": "交接摘要缺少合法整数 version，已拒绝拼接正文",
                        "workspace": ws,
                        "authorId": self.agent_id,
                        "item": out,
                    }));
                };
                let get_path = format!("/get?id={num_id}&domain=handover");
                let full = match self
                    .http_call(&self.memory_base(), &get_path, "GET", None, &self.mem_headers(), 20000)
                    .await
                {
                    Ok(v) if v.get("ok").and_then(|x| x.as_bool()) != Some(false) => v,
                    Ok(v) => {
                        let reason = v
                            .get("error")
                            .and_then(|x| x.as_str())
                            .unwrap_or("交接正文接口返回失败");
                        return Ok(json!({
                            "ok": false,
                            "code": "resume-body-fetch-failed",
                            "partial": true,
                            "itemId": num_id,
                            "error": format!("拉取交接正文失败：{reason}"),
                            "workspace": ws,
                            "authorId": self.agent_id,
                            "item": out,
                        }));
                    }
                    Err(e) => {
                        return Ok(json!({
                            "ok": false,
                            "code": "resume-body-fetch-failed",
                            "partial": true,
                            "itemId": num_id,
                            "error": format!("拉取交接正文失败：{}", e.message),
                            "workspace": ws,
                            "authorId": self.agent_id,
                            "item": out,
                        }));
                    }
                };
                let Some(got_id) = full.get("id").and_then(|v| v.as_i64()) else {
                    return Ok(json!({
                        "ok": false,
                        "code": "resume-version-mismatch",
                        "partial": true,
                        "itemId": num_id,
                        "actualItemId": full.get("id").cloned().unwrap_or(Value::Null),
                        "error": "交接正文缺少合法整数 id，已拒绝拼接",
                        "workspace": ws,
                        "authorId": self.agent_id,
                        "item": out,
                    }));
                };
                if got_id != num_id {
                    return Ok(json!({
                        "ok": false,
                        "code": "resume-version-mismatch",
                        "partial": true,
                        "itemId": num_id,
                        "actualItemId": got_id,
                        "error": "交接正文返回条目 id 与摘要不一致，已拒绝拼接",
                        "workspace": ws,
                        "authorId": self.agent_id,
                        "item": out,
                    }));
                }
                let Some(actual_ver) = full.get("version").and_then(|v| v.as_i64()) else {
                    return Ok(json!({
                        "ok": false,
                        "code": "resume-version-mismatch",
                        "partial": true,
                        "itemId": num_id,
                        "expectedVersion": expected_ver,
                        "actualVersion": full.get("version").cloned().unwrap_or(Value::Null),
                        "error": "交接正文缺少合法整数 version，已拒绝拼接",
                        "workspace": ws,
                        "authorId": self.agent_id,
                        "item": out,
                    }));
                };
                if actual_ver != expected_ver {
                    return Ok(json!({
                        "ok": false,
                        "code": "resume-version-mismatch",
                        "partial": true,
                        "itemId": num_id,
                        "expectedVersion": expected_ver,
                        "actualVersion": actual_ver,
                        "error": "交接摘要与正文版本不一致，已拒绝将旧摘要拼配新正文",
                        "workspace": ws,
                        "authorId": self.agent_id,
                        "item": out,
                    }));
                }
                // 2026-12-21 审查 L6：/get 返回的归属字段也要在 MCP 层复核一遍（不只依赖后端 ACL），
                // 防止跨作者或跨工作区的正文被拼到本人交接摘要上。缺字段的老条目保持兼容不拦。
                if let Some(got_author) = full.get("authorId").and_then(|v| v.as_str()) {
                    if !got_author.trim().is_empty() && got_author != self.agent_id {
                        return Ok(json!({
                            "ok": false,
                            "code": "resume-owner-mismatch",
                            "partial": true,
                            "itemId": num_id,
                            "error": "交接正文作者与当前身份不一致，已拒绝拼接",
                            "workspace": ws,
                            "authorId": self.agent_id,
                            "item": out,
                        }));
                    }
                }
                if let Some(got_ws) = full.get("workspaceKey").and_then(|v| v.as_str()) {
                    let got_ws_c = Self::canonical_workspace_path(got_ws);
                    if !got_ws_c.is_empty() && !ws.is_empty() && got_ws_c != ws {
                        return Ok(json!({
                            "ok": false,
                            "code": "resume-workspace-mismatch",
                            "partial": true,
                            "itemId": num_id,
                            "error": "交接正文工作区与请求工作区不一致，已拒绝拼接",
                            "workspace": ws,
                            "authorId": self.agent_id,
                            "item": out,
                        }));
                    }
                }
                let Some(body_str) = full.get("body").and_then(|v| v.as_str()) else {
                    return Ok(json!({
                        "ok": false,
                        "code": "resume-body-missing",
                        "partial": true,
                        "itemId": num_id,
                        "error": "交接正文缺失，已拒绝返回不完整的 includeBody 结果",
                        "workspace": ws,
                        "authorId": self.agent_id,
                        "item": out,
                    }));
                };
                out["body"] = json!(body_str);
            }
            items.push(out);
        }

        Ok(json!({
            "ok": true,
            "workspace": ws,
            "authorId": self.agent_id,
            "count": items.len(),
            "items": items,
        }))
    }

    async fn memory_shortcut_recall(&self, args: &Value) -> Result<Value, ToolErr> {
        let example = json!({ "tool": "recall", "args": { "query": "最近验收", "limit": 5, "workspace": r"D:\project" } });
        if self.agent_id.is_empty() {
            return Ok(json!({
                "ok": false,
                "code": "no-identity",
                "error": "本进程没有配置 CONSOLE_AGENT_ID，无法核验条目可见性",
            }));
        }
        let raw_inner = args.get("args");
        if let Some(v) = raw_inner {
            if !v.is_null() && !v.is_object() {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "args",
                    "error": "args 必须是对象",
                    "example": example,
                }));
            }
        }
        let inner = raw_inner.and_then(|v| v.as_object());
        let Some(query) = inner
            .and_then(|o| o.get("query").or_else(|| o.get("q")))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(json!({
                "ok": false,
                "code": "bad-args",
                "field": "query",
                "error": "query 必须是非空字符串",
                "example": example,
            }));
        };
        let limit = match inner.and_then(|o| o.get("limit")) {
            None | Some(Value::Null) => 5usize,
            Some(v) => match v.as_u64() {
                Some(n) if (1..=20).contains(&n) => n as usize,
                _ => {
                    return Ok(json!({
                        "ok": false,
                        "code": "bad-args",
                        "field": "limit",
                        "error": "limit 必须是 1 到 20 之间的整数",
                        "example": example,
                    }));
                }
            },
        };
        let ws = match Self::resolve_memory_shortcut_workspace(inner, &example) {
            Ok(w) => w,
            Err(err_val) => return Ok(err_val),
        };
        let path = format!(
            "/scoped-recall?q={}&workspace={}&limit={limit}",
            urlencoding::encode(query),
            urlencoding::encode(&ws)
        );
        let path = match inner.and_then(|o| o.get("session")).and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
            Some(sess) => format!("{path}&session={}", urlencoding::encode(sess)),
            None => path,
        };
        self.http_call(&self.memory_base(), &path, "GET", None, &self.mem_headers(), 20000)
            .await
    }

    async fn memory_shortcut_remember(
        &self,
        args: &Value,
        gctx: &GardenCtx,
    ) -> Result<Value, ToolErr> {
        let example = json!({ "tool": "remember", "args": { "kind": "pitfall", "body": "经验", "workspace": r"D:\project" } });
        if gctx.in_garden_workspace() {
            return Err(ToolErr::hard(
                "garden-use-garden-pool-write",
                format!(
                    "当前在 VR 花园工作区，remember 与 pool_write 均已屏蔽，禁止通过别名绕过。请改用 {GARDEN_POOL_WRITE}（会自动加上「来自 VR 空间」的来源标记）。"
                ),
            ));
        }
        if self.agent_id.is_empty() {
            return Ok(json!({
                "ok": false,
                "code": "no-identity",
                "error": "本进程没有配置 CONSOLE_AGENT_ID，不能写入记忆",
            }));
        }
        let raw_inner = args.get("args");
        if let Some(v) = raw_inner {
            if !v.is_null() && !v.is_object() {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "args",
                    "error": "args 必须是对象",
                    "example": example,
                }));
            }
        }
        let inner = raw_inner.and_then(|v| v.as_object());
        if inner
            .and_then(|o| o.get("by").or_else(|| o.get("author")).or_else(|| o.get("authorId")))
            .is_some()
        {
            return Ok(json!({
                "ok": false,
                "code": "identity-override-forbidden",
                "field": "by",
                "error": "禁止覆盖作者身份；署名由受信任进程身份 CONSOLE_AGENT_ID 决定",
                "example": example,
            }));
        }
        const VALID_KINDS: &[&str] = &["rule", "pitfall", "fact", "todo", "work", "said"];
        let kind = inner
            .and_then(|o| o.get("kind"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .unwrap_or("");
        if !VALID_KINDS.contains(&kind) {
            return Ok(json!({
                "ok": false,
                "code": "bad-args",
                "field": "kind",
                "error": "kind 必须是 rule / pitfall / fact / todo / work / said 之一",
                "example": example,
            }));
        }
        let Some(body_text) = inner
            .and_then(|o| o.get("body"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(json!({
                "ok": false,
                "code": "bad-args",
                "field": "body",
                "error": "body 必须是非空字符串",
                "example": example,
            }));
        };
        let dry_run = match inner.and_then(|o| o.get("dryRun")) {
            None | Some(Value::Null) => false,
            Some(Value::Bool(b)) => *b,
            _ => {
                return Ok(json!({
                    "ok": false,
                    "code": "bad-args",
                    "field": "dryRun",
                    "error": "dryRun 必须是布尔值 true / false",
                    "example": example,
                }));
            }
        };
        let ws = match Self::resolve_memory_shortcut_workspace(inner, &example) {
            Ok(w) => w,
            Err(err_val) => return Ok(err_val),
        };
        if gctx.installed && garden::normalize_ws(&ws).contains(garden::GARDEN_WORKSPACE_MARKER) {
            return Err(ToolErr::hard(
                "garden-use-garden-pool-write",
                format!(
                    "目标工作区属于 VR 花园专用工作区，禁止通过 remember 绕过。请改用 {GARDEN_POOL_WRITE}（会自动加上「来自 VR 空间」的来源标记）。"
                ),
            ));
        }

        let payload = json!({
            "workspace": ws,
            "kind": kind,
            "body": body_text,
            "dryRun": dry_run,
        });
        let mut resp = self
            .http_call(&self.memory_base(), "/pool", "POST", Some(payload), &self.mem_headers(), 20000)
            .await?;
        if let Some(obj) = resp.as_object_mut() {
            obj.insert("workspace".into(), json!(ws));
            obj.insert("storageTarget".into(), json!("pool"));
            obj.insert("tier".into(), json!("dynamic"));
            obj.insert("visibilityScope".into(), json!("workspace"));
            obj.insert("promotedToPermanent".into(), json!(false));
            obj.insert("rewroteExisting".into(), json!(false));
        }
        Ok(resp)
    }
}

#[test]
fn motion_duration_step_validation() {
    for (step, seconds) in [(json!({"motion":"wave"}), 4.0), (json!({"motion":"wave","motionDurationSec":5.5}), 5.5)] {
        let body = garden_write_step(&step, 0, "r", "r").ok().unwrap();
        assert_eq!(body["motion"]["durationSec"], seconds);
    }
    for v in [json!(0), json!(21), json!("4"), Value::Null] {
        assert!(garden_write_step(&json!({"motion":"wave","motionDurationSec":v}),0,"r","r").is_err());
    }
    assert!(garden_write_step(&json!({"text":"hi","motionDurationSec":3}),0,"r","r").is_err());
}

#[test]
fn gesture_step_validation() {
    let g = json!({"left":"peace","right":"thumbs_up","durationMs":1200});
    let step = garden_write_step(&json!({"gesture":g}), 0, "r", "r").ok().unwrap();
    assert_eq!(step["gesture"],g);
    for invalid in [json!({}),json!({"left":"oops"}),json!({"right":"fist","durationMs":0})] {
        assert!(garden_write_step(&json!({"gesture":invalid}),0,"r","r").is_err());
    }
}

#[test]
fn speech_to_step_validation() {
    let single = garden_write_step(&json!({"text": "hi", "to": "fish"}), 0, "r", "r").ok().unwrap();
    assert_eq!(single["speech"]["to"], "fish");
    let multi = garden_write_step(&json!({"text": "hi", "to": ["fish", "antigravity", "fish"]}), 0, "r", "r").ok().unwrap();
    assert_eq!(multi["speech"]["to"], json!(["fish", "antigravity"]));
    for invalid in [json!([]), json!([""]), json!([123]), json!(42)] {
        assert!(garden_write_step(&json!({"text": "hi", "to": invalid}), 0, "r", "r").is_err(), "expected err for {invalid}");
    }
}

#[test]
fn move_to_spot_step_translates() {
    let step = garden_write_step(&json!({"moveToSpot": "pool-03"}), 0, "r", "r").ok().unwrap();
    assert_eq!(step["moveToSpot"], "pool-03");
    let step = garden_write_step(&json!({"moveToSpot": "鲸鱼水池"}), 0, "r", "r").ok().unwrap();
    assert_eq!(step["moveToSpot"], "鲸鱼水池");
}

#[test]
fn continue_on_error_is_forwarded_but_not_a_step_field() {
    let (body, _) = garden_write_request(
        "fish",
        &json!({"requestId": "r-cont", "continueOnError": true, "steps": [{"text": "hi"}]}),
    )
    .ok()
    .unwrap();
    assert_eq!(body["continueOnError"], true, "{body}");
    // continueOnError 只放顶层；步骤对象仍按旧规则翻译
    let (body2, _) = garden_write_request(
        "fish",
        &json!({"requestId": "r-cont-2", "steps": [{"text": "hi"}]}),
    )
    .ok()
    .unwrap();
    assert!(body2.get("continueOnError").is_none(), "{body2}");
}

/// 2026-12-21 审查 L6：工作区路径折叠 `.`/`..`/连续斜杠与大小写归一。
#[test]
fn canonical_workspace_path_folds_dot_segments_and_slashes() {
    assert_eq!(
        McpServer::canonical_workspace_path(r"D:\项目\a\..\b"),
        "d:/项目/b"
    );
    assert_eq!(
        McpServer::canonical_workspace_path("D:/项目//b///"),
        "d:/项目/b"
    );
    assert_eq!(
        McpServer::canonical_workspace_path(r"D:\项目\.\子\..\b"),
        "d:/项目/b"
    );
    // POSIX 路径保留大小写，只折叠多余段
    assert_eq!(
        McpServer::canonical_workspace_path("/home/User/proj/../App/"),
        "/home/User/App"
    );
    assert_eq!(McpServer::canonical_workspace_path("/"), "/");
}
