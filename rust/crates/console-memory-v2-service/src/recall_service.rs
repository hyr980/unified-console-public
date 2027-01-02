// SPDX-License-Identifier: GPL-3.0-only
//! 隔离 HTTP / MCP 服务的召回入口。旧兼容路由仍由 CompatAdapter 处理。
use std::collections::{BTreeSet, HashMap};
use std::sync::{Mutex, OnceLock};

use console_memory_v2::compat::{
    self, json::MAX_REQUEST_BYTES, CompatAdapter, CompatCaller, HttpRequest, HttpResponse,
};
use console_memory_v2::recall_ext::{
    CustomVector, ExtendedRecallQuery, RecallExt, RecallPolicy, RecallScope,
};
use console_memory_v2::recall_service_scope::{self as scope, ServiceScope};
use console_memory_v2::{
    format_display_id, parse_display_id, ContentObject, MemoryError, MemoryStore, Prefix,
};
use rusqlite::{params, OptionalExtension};
use serde_json::{json, Map, Value};

/// Trusted identity supplied by the dispatcher after authentication.
#[derive(Debug, Clone)]
pub struct RecallCaller {
    pub member: String,
    pub workspace: String,
    pub allow_write: bool,
}

type R<T> = std::result::Result<T, E>;

#[derive(Debug)]
struct E {
    status: u16,
    code: &'static str,
    message: String,
}
fn e(status: u16, code: &'static str, message: impl Into<String>) -> E {
    E {
        status,
        code,
        message: message.into(),
    }
}
fn bad(message: impl Into<String>) -> E {
    e(400, "bad-args", message)
}
fn missing() -> E {
    e(404, "not-found", "条目不存在或不属于当前成员与工作区")
}

impl From<MemoryError> for E {
    fn from(v: MemoryError) -> Self {
        match v {
            MemoryError::InvalidArgument(_) => bad("请求不符合存储内核的参数或状态约束"),
            MemoryError::NotFound(_) => missing(),
            MemoryError::Forbidden(_) => e(403, "forbidden", "存储内核拒绝此操作"),
            MemoryError::Conflict(_) => e(409, "conflict", "与当前存储状态冲突"),
            MemoryError::ContentReadBlocked(_) => e(
                503,
                "content-read-blocked",
                "无法验证遗忘记录，已封锁内容读取",
            ),
            MemoryError::AllocatorUnsafe(_) => e(
                503,
                "allocator-unsafe",
                "无法保证编号或墓碑安全，已停止操作",
            ),
            MemoryError::Io(_) | MemoryError::Sqlite(_) => e(500, "internal", "存储内部错误"),
        }
    }
}
impl From<rusqlite::Error> for E {
    fn from(v: rusqlite::Error) -> Self {
        MemoryError::from(v).into()
    }
}
impl E {
    fn value(&self) -> Value {
        json!({"ok": false, "code": self.code, "error": self.message})
    }
}

#[derive(Clone, Copy, PartialEq)]
enum K {
    Str,
    Id,
    Int,
    Num,
    Bool,
    Strs,
    Ints,
    Items,
    Vector,
    RecallId,
}

fn schema(k: K) -> Value {
    match k {
        K::Str => json!({"type":"string"}),
        K::Id => {
            json!({"type":"string","pattern":"^(TX|PM|ST|LT|EP|EV|TP|HO|VR|CM|WS)-[0-9]{12}-[0-9]{3,}$","description":"v2 字符串展示号；不接受旧数字 ID"})
        }
        K::RecallId => json!({"type":"string","description":"召回快照返回的字符串 recallId"}),
        K::Int => json!({"type":"integer"}),
        K::Num => json!({"type":"number"}),
        K::Bool => json!({"type":"boolean"}),
        K::Strs => json!({"type":"array","items":{"type":"string"},"maxItems":50}),
        K::Ints => json!({"type":"array","items":{"type":"integer","minimum":1},"maxItems":100}),
        K::Items => json!({"type":"array","maxItems":100,"items":{"oneOf":[
            schema(K::Id),
            {"type":"object","properties":{"id":schema(K::Id),"versionId":schema(K::Id)},"required":["id"],"additionalProperties":false}
        ]}}),
        K::Vector => json!({"type":"object","properties":{
            "space":{"type":"string"},
            "values":{"type":"array","items":{"type":"number"},"minItems":1,"maxItems":4096}
        },"required":["space","values"],"additionalProperties":false}),
    }
}

struct Op {
    path: &'static str,
    tool: &'static str,
    methods: &'static str,
    write: bool,
    desc: &'static str,
    required: &'static [&'static str],
    params: &'static [(&'static str, K)],
}

use K::*;
const OPS: &[Op] = &[
    Op {
        path: "/recall-api/full",
        tool: "memory_recall_full",
        methods: "GET, POST",
        write: false,
        desc: "完整自动召回：原话、短期、长期与情景；会话内冷却。record=true 需要写权限",
        required: &["query"],
        params: &[
            ("query", Str),
            ("emotion", Str),
            ("sessionId", Str),
            ("limit", Int),
            ("maxChars", Int),
            ("cooldownTurns", Int),
            ("minRelevance", Num),
            ("record", Bool),
            ("host", Str),
            ("turnId", Str),
            ("expiresAtMs", Int),
        ],
    },
    Op {
        path: "/recall-api/extended",
        tool: "memory_recall_extended",
        methods: "GET, POST",
        write: false,
        desc: "扩展召回：文本或已存储的自定义向量、冷热筛选及情绪辅助排序",
        required: &[],
        params: &[
            ("query", Str),
            ("limit", Int),
            ("maxChars", Int),
            ("includeCold", Bool),
            ("minSimilarity", Num),
            ("emotion", Str),
            ("vector", Vector),
        ],
    },
    Op {
        path: "/recall-api/transcript",
        tool: "memory_recall_transcript",
        methods: "GET, POST",
        write: false,
        desc: "按关键词、时间、发言人、会话或字符串 ID 检索原话；不向量化原话",
        required: &[],
        params: &[
            ("query", Str),
            ("keywords", Strs),
            ("id", Id),
            ("speaker", Str),
            ("sessionId", Str),
            ("fromMs", Int),
            ("toMs", Int),
            ("contextWindow", Int),
            ("limit", Int),
            ("timeoutMs", Int),
        ],
    },
    Op {
        path: "/recall-api/resident",
        tool: "memory_recall_resident",
        methods: "GET",
        write: false,
        desc: "返回当前成员与工作区的常驻开场内容和预算提醒，不截断正文",
        required: &[],
        params: &[
            ("personalSoftLimit", Int),
            ("sharedSoftLimit", Int),
            ("warnRatio", Num),
        ],
    },
    Op {
        path: "/recall-api/topic",
        tool: "memory_recall_topic",
        methods: "GET",
        write: false,
        desc: "列出可见主题，或按主题字符串 ID、名称、别名读取关联记忆",
        required: &[],
        params: &[
            ("id", Id),
            ("name", Str),
            ("memoryId", Id),
            ("includeDescendants", Bool),
            ("limit", Int),
            ("offset", Int),
        ],
    },
    Op {
        path: "/recall-api/event",
        tool: "memory_recall_event",
        methods: "GET",
        write: false,
        desc: "列出当前范围的事件锚点，或读取指定事件及可见关联条目",
        required: &[],
        params: &[("id", Id), ("limit", Int), ("offset", Int)],
    },
    Op {
        path: "/recall-api/vector-status",
        tool: "memory_recall_vector_status",
        methods: "GET",
        write: false,
        desc: "读取向量索引及指定记忆的向量资格；不加载模型、不重建索引",
        required: &[],
        params: &[("id", Id)],
    },
    Op {
        path: "/recall-api/record",
        tool: "memory_recall_record",
        methods: "POST",
        write: true,
        desc: "记录本轮实际注入的记忆及精确版本；空列表也会替换同轮快照",
        required: &["host", "sessionId", "turnId", "items"],
        params: &[
            ("host", Str),
            ("sessionId", Str),
            ("turnId", Str),
            ("items", Items),
            ("expiresAtMs", Int),
        ],
    },
    Op {
        path: "/recall-api/current",
        tool: "memory_recall_current",
        methods: "POST",
        write: true,
        desc: "展开本轮已注入记忆的精确版本，不重新搜索；可能更新热度",
        required: &["host", "sessionId"],
        params: &[
            ("host", Str),
            ("sessionId", Str),
            ("turnId", Str),
            ("recallId", RecallId),
            ("items", Ints),
        ],
    },
    Op {
        path: "/recall-api/access",
        tool: "memory_recall_access",
        methods: "POST",
        write: true,
        desc: "主动访问一条记忆并按内核规则更新热度",
        required: &["id"],
        params: &[("id", Id), ("sessionId", Str)],
    },
];

fn legacy(field: &str) -> E {
    e(
        400,
        "legacy-id-rejected",
        format!("{field}: 旧数字 ID 不做在线兼容；请使用字符串展示号，旧 ID 只能通过离线对照转换"),
    )
}
fn is_legacy(s: &str) -> bool {
    let tail = s.strip_prefix("tx:").unwrap_or(s);
    let digits = tail.strip_prefix('-').unwrap_or(tail);
    !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit())
}
fn display_id(v: &Value, field: &str) -> R<(String, Prefix)> {
    let s = match v {
        Value::String(s) => s,
        Value::Number(_) => return Err(legacy(field)),
        _ => return Err(bad(format!("{field} 必须是字符串展示号"))),
    };
    if is_legacy(s) {
        return Err(legacy(field));
    }
    let (p, m, n) = parse_display_id(s)
        .map_err(|_| e(400, "bad-id", format!("{field} 不是有效的字符串展示号")))?;
    if format_display_id(p, &m, n) != *s {
        return Err(e(400, "bad-id", format!("{field} 不是规范的字符串展示号")));
    }
    Ok((s.clone(), p))
}

struct Args(Map<String, Value>);
impl Args {
    fn opt(&self, k: &str) -> Option<&str> {
        self.0.get(k).and_then(Value::as_str)
    }
    fn s(&self, k: &str) -> &str {
        self.opt(k).unwrap_or("")
    }
    fn int(&self, k: &str, d: i64) -> i64 {
        self.0.get(k).and_then(Value::as_i64).unwrap_or(d)
    }
    fn num(&self, k: &str, d: f64) -> f64 {
        self.0.get(k).and_then(Value::as_f64).unwrap_or(d)
    }
    fn yes(&self, k: &str, d: bool) -> bool {
        self.0.get(k).and_then(Value::as_bool).unwrap_or(d)
    }
    fn range(&self, k: &str, d: i64, min: i64, max: i64) -> R<i64> {
        let n = self.int(k, d);
        if n < min || n > max {
            Err(bad(format!("{k} 必须在 {min} 到 {max} 之间")))
        } else {
            Ok(n)
        }
    }
    fn nonempty(&self, k: &str) -> R<String> {
        let s = self.s(k);
        if s.trim().is_empty() || s.chars().count() > 256 {
            Err(bad(format!("{k} 必须是 1 到 256 个字符的字符串")))
        } else {
            Ok(s.to_string())
        }
    }
}

fn parse_json(input: &str) -> R<Value> {
    let j = compat::json::parse(input).map_err(|m| e(400, "bad-json", m))?;
    serde_json::from_str(&j.to_string()).map_err(|_| e(400, "bad-json", "无效的 JSON"))
}

fn validate(op: &Op, caller: &RecallCaller, input: Map<String, Value>) -> R<Args> {
    let mut out = Map::new();
    for (k, v) in input {
        let key = match k.as_str() {
            "q" if op.params.iter().any(|(p, _)| *p == "query") => "query",
            "include_cold" if op.params.iter().any(|(p, _)| *p == "includeCold") => "includeCold",
            "topK" if op.params.iter().any(|(p, _)| *p == "limit") => "limit",
            other => other,
        }
        .to_string();
        if key == "member" || key == "workspace" {
            let expected = if key == "member" {
                &caller.member
            } else {
                &caller.workspace
            };
            let Some(actual) = v.as_str() else {
                return Err(bad(format!("{key} 必须是字符串")));
            };
            if actual != expected {
                return Err(e(403, "forbidden", format!("{key} 与当前调用者不匹配")));
            }
        } else {
            let Some((_, kind)) = op.params.iter().find(|(p, _)| *p == key) else {
                return Err(bad(format!("不支持的参数：{key}")));
            };
            let valid = match kind {
                Str => v.is_string(),
                Id => {
                    display_id(&v, &key)?;
                    true
                }
                RecallId => {
                    if v.is_number() || v.as_str().map_or(false, is_legacy) {
                        return Err(legacy(&key));
                    }
                    v.as_str().map_or(false, |s| {
                        s.starts_with("RC-") && s.len() > 3 && s.len() <= 128
                    })
                }
                Int => v.as_i64().is_some(),
                Num => v.as_f64().map_or(false, f64::is_finite),
                Bool => v.is_boolean(),
                Strs => v.as_array().map_or(false, |a| {
                    a.len() <= 50
                        && a.iter().all(|x| {
                            x.as_str()
                                .map_or(false, |s| !s.trim().is_empty() && s.chars().count() <= 512)
                        })
                }),
                Ints => v.as_array().map_or(false, |a| {
                    a.len() <= 100
                        && a.iter()
                            .all(|x| x.as_u64().map_or(false, |n| n >= 1 && n <= 1000))
                }),
                Items => {
                    let Some(a) = v.as_array() else {
                        return Err(bad("items 必须是数组"));
                    };
                    if a.len() > 100 {
                        return Err(bad("items 最多 100 条"));
                    }
                    for item in a {
                        if let Some(o) = item.as_object() {
                            if o.keys().any(|k| k != "id" && k != "versionId") {
                                return Err(bad("items 包含不支持的字段"));
                            }
                            display_id(o.get("id").unwrap_or(&Value::Null), "items.id")?;
                            if let Some(ver) = o.get("versionId") {
                                let (_, p) = display_id(ver, "items.versionId")?;
                                if p != Prefix::Vr {
                                    return Err(bad("versionId 必须是 VR 字符串展示号"));
                                }
                            }
                        } else {
                            display_id(item, "items")?;
                        }
                    }
                    true
                }
                Vector => {
                    let Some(o) = v.as_object() else {
                        return Err(bad("vector 必须是对象"));
                    };
                    if o.keys().any(|k| k != "space" && k != "values") {
                        return Err(bad("vector 包含不支持的字段"));
                    }
                    let space = o.get("space").and_then(Value::as_str).unwrap_or("");
                    let values = o.get("values").and_then(Value::as_array);
                    space.trim().len() > 0
                        && space.len() <= 256
                        && values.map_or(false, |a| {
                            !a.is_empty()
                                && a.len() <= 4096
                                && a.iter().all(|n| n.as_f64().map_or(false, f64::is_finite))
                        })
                }
            };
            if !valid {
                return Err(bad(format!("{key} 类型或内容不正确")));
            }
        }
        if out.insert(key.clone(), v).is_some() {
            return Err(bad(format!("重复参数：{key}")));
        }
    }
    for r in op.required {
        if !out.contains_key(*r) {
            return Err(bad(format!("{r} 必填")));
        }
    }
    let a = Args(out);
    a.range("offset", 0, 0, i64::MAX)?;
    a.range(
        "limit",
        1,
        1,
        match op.path {
            "/recall-api/full" => 8,
            "/recall-api/extended" => 20,
            _ => 100,
        },
    )?;
    a.range(
        "maxChars",
        if op.path == "/recall-api/extended" { 4000 } else { 1000 },
        100,
        if op.path == "/recall-api/extended" { 8000 } else { 1000 },
    )?;
    Ok(a)
}

fn decode(s: &str) -> R<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = |c: u8| (c as char).to_digit(16);
                if i + 2 >= b.len() {
                    return Err(bad("无效的百分号编码"));
                }
                match (h(b[i + 1]), h(b[i + 2])) {
                    (Some(x), Some(y)) => out.push((x * 16 + y) as u8),
                    _ => return Err(bad("无效的百分号编码")),
                }
                i += 3;
            }
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| bad("无效的百分号编码"))
}

fn query_value(op: &Op, key: &str, raw: String) -> R<Value> {
    let canonical = match key {
        "include_cold" => "includeCold",
        "topK" => "limit",
        k => k,
    };
    let kind = op
        .params
        .iter()
        .find(|(p, _)| *p == canonical)
        .map(|(_, k)| *k);
    match kind {
        Some(Int) => raw
            .parse::<i64>()
            .map(|n| json!(n))
            .map_err(|_| bad(format!("{key} 必须是整数"))),
        Some(Num) => {
            let n = raw
                .parse::<f64>()
                .map_err(|_| bad(format!("{key} 必须是数字")))?;
            if !n.is_finite() {
                return Err(bad(format!("{key} 必须是有限数字")));
            }
            Ok(json!(n))
        }
        Some(Bool) => match raw.as_str() {
            "true" | "1" => Ok(json!(true)),
            "false" | "0" => Ok(json!(false)),
            _ => Err(bad(format!("{key} 必须是布尔值"))),
        },
        Some(Strs) if !raw.trim_start().starts_with('[') => {
            Ok(json!(raw.split(',').map(str::trim).collect::<Vec<_>>()))
        }
        Some(Strs) | Some(Ints) | Some(Items) | Some(Vector) => parse_json(&raw),
        _ => Ok(Value::String(raw)),
    }
}

fn response(status: u16, value: Value) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "application/json; charset=utf-8",
        body: value.to_string(),
        allow: None,
    }
}
fn strip_v2(path: &str) -> &str {
    path.strip_prefix("/v2")
        .filter(|p| p.starts_with('/'))
        .unwrap_or(path)
}

fn object_by_id(store: &MemoryStore, s: &ServiceScope, id: &str) -> R<ContentObject> {
    let internal = store.resolve_display_id(id)?.ok_or_else(missing)?;
    scope::object(store, internal, s, false)?.ok_or_else(missing)
}
fn object_value(store: &MemoryStore, o: &ContentObject) -> R<Value> {
    Ok(json!({
        "id":o.display_id,
        "key":o.display_id,
        "prefix":o.prefix.as_str(),
        "body":o.body,
        "versionId":version_display(store,o.current_version_internal_id)?,
        "revision":o.content_revision,
    }))
}
fn version_display(store: &MemoryStore, id: Option<i64>) -> R<Option<String>> {
    match id {
        Some(id) => Ok(store.get_version(id)?.map(|v| v.display_id)),
        None => Ok(None),
    }
}
fn scoped_ids(store: &MemoryStore, s: &ServiceScope) -> R<Vec<i64>> {
    let mut st=store.core().prepare(
        "SELECT object_internal_id FROM memory_layer_scope WHERE (member=?1 AND workspace=?2) OR member='shared' ORDER BY object_internal_id"
    )?;
    let rows = st.query_map(params![s.member, s.workspace], |r| r.get::<_, i64>(0))?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}
fn page(items: Vec<Value>, a: &Args) -> Value {
    let total = items.len();
    let offset = usize::try_from(a.int("offset", 0)).unwrap_or(usize::MAX);
    let limit = a.int("limit", 20) as usize;
    let items: Vec<Value> = items.into_iter().skip(offset).take(limit).collect();
    json!({"ok":true,"items":items,"total":total,"offset":a.int("offset",0),"limit":limit})
}

type SessionKey = (std::path::PathBuf, String, String, String, String);
#[derive(Default)]
struct Sessions {
    clock: u64,
    entries: HashMap<
        SessionKey,
        (
            u64,
            console_memory_v2::lane1_full_recall::RecallSessionState,
        ),
    >,
}
const MAX_SESSIONS: usize = 256;
fn sessions() -> &'static Mutex<Sessions> {
    static S: OnceLock<Mutex<Sessions>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Sessions::default()))
}

fn backend(v: &console_memory_v2::lane1_vector_model::VectorBackendKind) -> Value {
    use console_memory_v2::lane1_vector_model::VectorBackendKind::*;
    match v {
        UnifiedOnnxModel {
            fingerprint,
            dim,
            provider,
            device_id,
        } => {
            json!({"kind":"unified-onnx","unified":true,"fingerprint":fingerprint,"dim":dim,"provider":provider,"deviceId":device_id})
        }
        LexicalKeywordFallback { space, reason } => {
            json!({"kind":"lexical-keyword-fallback","unified":false,"space":space,"reason":reason})
        }
    }
}
fn channel(c: console_memory_v2::lane1_full_recall::RecallChannel) -> &'static str {
    use console_memory_v2::lane1_full_recall::RecallChannel::*;
    match c {
        Transcript => "transcript",
        ShortTerm => "short-term",
        LongTerm => "long-term",
        Episodic => "episodic",
    }
}
fn expiry(a: &Args, now: i64) -> R<Option<i64>> {
    match a.0.get("expiresAtMs").and_then(Value::as_i64) {
        Some(t) if t <= now => Err(bad("expiresAtMs 必须晚于当前时间")),
        other => Ok(other),
    }
}
fn require_write(c: &RecallCaller) -> R<()> {
    if c.allow_write {
        Ok(())
    } else {
        Err(e(403, "forbidden", "当前调用者只读"))
    }
}
fn turn_context(s: &ServiceScope, a: &Args) -> R<console_memory_v2::phase4::RecallTurnContext> {
    Ok(console_memory_v2::phase4::RecallTurnContext {
        host: a.nonempty("host")?,
        member: s.member.clone(),
        workspace: s.workspace.clone(),
        session_id: a.nonempty("sessionId")?,
        turn_id: a.nonempty("turnId")?,
    })
}
fn recorded(v: console_memory_v2::phase4::RecordedRecallTurn) -> Value {
    json!({"recallId":v.recall_id,"itemCount":v.item_count,"createdAtMs":v.created_at_ms,"expiresAtMs":v.expires_at_ms})
}

fn execute(
    store: &mut MemoryStore,
    c: &RecallCaller,
    op: &Op,
    input: Map<String, Value>,
) -> R<Value> {
    let a = validate(op, c, input)?;
    if op.write {
        require_write(c)?;
    }
    let s = ServiceScope {
        member: c.member.clone(),
        workspace: c.workspace.clone(),
    };
    let guard = scope::enter(store, &c.member, &c.workspace)?;
    let generation = scope::gate(store)?;
    let result = execute_inner(store, c, &s, op, &a);
    let after = scope::gate(store)?;
    drop(guard);
    if after != generation {
        return Err(e(409, "conflict", "遗忘状态已变化，请重试"));
    }
    result
}

fn execute_inner(
    store: &mut MemoryStore,
    c: &RecallCaller,
    s: &ServiceScope,
    op: &Op,
    a: &Args,
) -> R<Value> {
    match op.path {
        "/recall-api/full" => full(store, c, s, a),
        "/recall-api/extended" => {
            let mut q = ExtendedRecallQuery::new(
                RecallScope::new(s.member.clone(), Some(&s.workspace)),
                a.opt("query"),
            );
            q.limit = a.range("limit", 8, 1, 20)? as usize;
            q.max_chars = Some(a.range("maxChars", 4000, 1, 200_000)? as usize);
            q.include_cold = a.yes("includeCold", false);
            q.min_similarity = a.num("minSimilarity", q.min_similarity);
            q.emotion = a.opt("emotion").map(str::to_string);
            let mut unified_backend = None;
            let mut fallback_reason = None;
            if let Some(v) = a.0.get("vector") {
                q.vector = Some(CustomVector {
                    space: v["space"].as_str().unwrap_or("").to_string(),
                    values: v["values"]
                        .as_array()
                        .map(|xs| xs.iter().filter_map(Value::as_f64).collect())
                        .unwrap_or_default(),
                });
            } else if let Some(text) = a.opt("query") {
                match crate::onnx_service::encode_query_if_ready(store, text)? {
                    crate::onnx_service::QueryEncodeOutcome::Ready(vec, kind) => {
                        q.unified_query_vector = Some(vec);
                        unified_backend = Some(kind);
                    }
                    crate::onnx_service::QueryEncodeOutcome::Fallback(reason) => {
                        fallback_reason = reason;
                    }
                }
            }
            let hits = store.recall_extended(&q, scope::now_ms(store), &RecallPolicy::default())?;
            let mut items = Vec::new();
            for h in hits {
                let Some(o) = scope::object(store, h.hit.internal_id, s, false)? else {
                    continue;
                };
                let mut item = object_value(store, &o)?;
                // Keep the body bounded by the kernel output.
                item["body"] = json!(h.hit.body);
                item["similarity"] = json!(h.similarity);
                item["score"] = json!(h.score);
                item["importance"] = json!(h.importance);
                item["heat"] = json!(h.hit.heat);
                item["temperature"] = json!(h.hit.temperature.map(|t| t.as_str()));
                item["expiresAtMs"] = json!(h.expires_at_ms);
                items.push(item);
            }
            let mode = if a.0.contains_key("vector") {
                "stored-custom-vector"
            } else if unified_backend.is_some() {
                "unified-onnx"
            } else {
                "lexical-keyword-fallback"
            };
            let mut out = json!({"ok":true,"items":items,"mode":mode});
            if let Some(kind) = unified_backend {
                out["vectorBackend"] = backend(&kind);
            } else if let Some(reason) = fallback_reason {
                out["fallbackReason"] = json!(reason);
            }
            Ok(out)
        }
        "/recall-api/transcript" => transcript_search(store, s, a),
        "/recall-api/resident" => resident(store, s, a),
        "/recall-api/topic" => topics(store, s, a),
        "/recall-api/event" => events(store, s, a),
        "/recall-api/vector-status" => vector_status(store, s, a),
        "/recall-api/record" => {
            let ctx = turn_context(s, a)?;
            let expires = expiry(a, scope::now_ms(store))?;
            let mut versions = Vec::new();
            let mut seen = BTreeSet::new();
            for item in a.0["items"].as_array().cloned().unwrap_or_default() {
                let id = item.as_str().or_else(|| item["id"].as_str()).unwrap_or("");
                let o = object_by_id(store, s, id)?;
                if !seen.insert(o.internal_id) {
                    return Err(bad("items 包含重复记忆"));
                }
                let version = if let Some(v) = item.get("versionId").and_then(Value::as_str) {
                    store.core().query_row(
                "SELECT internal_id FROM versions WHERE display_id=?1 AND object_internal_id=?2",
                params![v,o.internal_id],|r|r.get::<_,i64>(0)
            ).optional()?.ok_or_else(missing)?
                } else {
                    o.current_version_internal_id.ok_or_else(missing)?
                };
                versions.push(console_memory_v2::phase4::InjectedRecallVersion {
                    object_internal_id: o.internal_id,
                    version_internal_id: version,
                });
            }
            let r = store.record_injected_recall_versions(&ctx, &versions, expires)?;
            Ok(json!({"ok":true,"snapshot":recorded(r)}))
        }
        "/recall-api/current" => {
            if !a.0.contains_key("turnId") && !a.0.contains_key("recallId") {
                return Err(bad("必须提供 turnId 或 recallId"));
            }
            for key in ["turnId", "recallId"] {
                if a.0.contains_key(key) {
                    a.nonempty(key)?;
                }
            }
            let req = console_memory_v2::phase4::RecallCurrentRequest {
                host: a.nonempty("host")?,
                member: s.member.clone(),
                workspace: s.workspace.clone(),
                session_id: a.nonempty("sessionId")?,
                turn_id: a.opt("turnId").map(str::to_string),
                recall_id: a.opt("recallId").map(str::to_string),
                items: a.0.get("items").and_then(Value::as_array).map(|xs| {
                    xs.iter()
                        .filter_map(Value::as_u64)
                        .map(|n| n as usize)
                        .collect()
                }),
                now_ms: scope::now_ms(store),
            };
            // Restrict exact snapshot scope before the kernel expands or heats anything.
            precheck_current(store, s, &req)?;
            let r = store.memory_recall_current(&req, &RecallPolicy::default())?;
            let mut filtered = r.filtered_unavailable;
            let mut items = Vec::new();
            for item in r.items {
                if scope::object(store, item.internal_id, s, false)?.is_none() {
                    filtered += 1;
                    continue;
                }
                let version:Option<i64>=store.runtime().query_row(
            "SELECT version_internal_id FROM runtime_recall_turn_versions WHERE recall_id=?1 AND item_index=?2",
            params![r.recall_id,item.index as i64],|r|r.get(0)
        ).optional()?.flatten();
                items.push(json!({
                    "index":item.index,"id":item.display_id,"key":item.display_id,
                    "layer":item.layer.as_str(),"body":item.body,
                    "versionId":version_display(store,version)?,
                    "heatedThisCall":item.heated_this_call,"heat":item.heat,
                }));
            }
            Ok(
                json!({"ok":true,"recallId":r.recall_id,"items":items,"filteredUnavailable":filtered}),
            )
        }
        "/recall-api/access" => {
            let o = object_by_id(store, s, a.s("id"))?;
            let rs = RecallScope::new(s.member.clone(), Some(&s.workspace));
            let now = scope::now_ms(store);
            let result = if a.0.contains_key("sessionId") {
                store.access_memory_in_session(
                    &rs,
                    o.internal_id,
                    &a.nonempty("sessionId")?,
                    now,
                    &RecallPolicy::default(),
                )?
            } else {
                store.access_memory(&rs, o.internal_id, now, &RecallPolicy::default())?
            };
            let current = object_by_id(store, s, a.s("id"))?;
            let mut item = object_value(store, &current)?;
            item["heat"] = json!(result.heat);
            item["temperature"] = json!(result.temperature.map(|t| t.as_str()));
            item["dedupedInSession"] = json!(result.deduped_in_session);
            Ok(json!({"ok":true,"item":item}))
        }
        _ => Err(missing()),
    }
}

fn precheck_current(
    store: &mut MemoryStore,
    s: &ServiceScope,
    req: &console_memory_v2::phase4::RecallCurrentRequest,
) -> R<()> {
    store.init_phase4()?;
    let mut st = store.runtime().prepare(
        "SELECT recall_id FROM runtime_recall_turns
         WHERE host=?1 AND member=?2 AND workspace=?3 AND session_id=?4
           AND (?5 IS NULL OR recall_id=?5) AND (?6 IS NULL OR turn_id=?6)",
    )?;
    let found = st
        .query_map(
            params![
                req.host,
                s.member,
                s.workspace,
                req.session_id,
                req.recall_id,
                req.turn_id
            ],
            |r| r.get::<_, String>(0),
        )?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(st);
    if found.is_empty() {
        return Err(missing());
    }
    if found.len() > 1 {
        return Err(e(409, "conflict", "存在多个召回快照，请提供 recallId"));
    }
    let mut st=store.runtime().prepare(
        "SELECT item_index,object_internal_id FROM runtime_recall_turn_items WHERE recall_id=?1 ORDER BY item_index"
    )?;
    let rows = st
        .query_map([&found[0]], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(st);
    for (idx, id) in rows {
        if req
            .items
            .as_ref()
            .map_or(true, |xs| xs.contains(&(idx as usize)))
        {
            // Deleted or forgotten entries are filtered by the kernel.
            let owner: Option<(String, String)> = store
                .core()
                .query_row(
                    "SELECT member,workspace FROM memory_layer_scope WHERE object_internal_id=?1",
                    [id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let exact = matches!(owner,Some((m,w)) if m==s.member&&w==s.workspace);
            if (!exact && !scope::shared_visible(store,id,s)?) || scope::object(store, id, s, false)?.is_none() {
                // Archived live objects are not expanded by this service either.
                if let Some(o) = store.get_object(id)? {
                    if !o.deleted && !o.forgotten && !store.is_forgotten(id)? {
                        return Err(e(
                            409,
                            "conflict",
                            "所选快照条目当前不可用于此范围，请选择其他条目",
                        ));
                    }
                }
            }
        }
    }
    Ok(())
}

fn full(store: &mut MemoryStore, c: &RecallCaller, s: &ServiceScope, a: &Args) -> R<Value> {
    use console_memory_v2::lane1_full_recall::{
        FullRecallRequest, RecallChannel, RecallSessionState,
    };
    let record = a.yes("record", false);
    let ctx = if record {
        require_write(c)?;
        Some(turn_context(s, a)?)
    } else {
        for key in ["turnId", "expiresAtMs"] {
            if a.0.contains_key(key) {
                return Err(bad(format!("{key} 仅在 record=true 时使用")));
            }
        }
        None
    };
    let expires = expiry(a, scope::now_ms(store))?;
    let host = if a.0.contains_key("host") {
        a.nonempty("host")?
    } else {
        String::new()
    };
    let session = if a.0.contains_key("sessionId") {
        Some(a.nonempty("sessionId")?)
    } else {
        None
    };
    let mut req = FullRecallRequest::new(
        s.member.clone(),
        session.clone().unwrap_or_default(),
        a.s("query"),
    );
    req.workspace = Some(s.workspace.clone());
    req.emotion = a.opt("emotion").map(str::to_string);
    req.allowed_workspaces = vec![s.workspace.clone()];
    req.max_items = a.int("limit", 8) as usize;
    req.max_total_chars = a.int("maxChars", 1000) as usize;
    req.cooldown_turns = a.range("cooldownTurns", 6, 0, 1000)? as u64;
    req.min_relevance_score = a.num("minRelevance", req.min_relevance_score);
    if !(0.0..=10.0).contains(&req.min_relevance_score) {
        return Err(bad("minRelevance 必须在 0 到 10 之间"));
    }

    let (outcome, turn) = if let Some(session) = session {
        let key = (
            store.root().to_path_buf(),
            s.member.clone(),
            s.workspace.clone(),
            host,
            session,
        );
        let mut state = sessions()
            .lock()
            .map_err(|_| e(500, "internal", "召回会话状态不可用"))?;
        state.clock = state.clock.saturating_add(1);
        let clock = state.clock;
        if !state.entries.contains_key(&key) && state.entries.len() >= MAX_SESSIONS {
            if let Some(old) = state
                .entries
                .iter()
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone())
            {
                state.entries.remove(&old);
            }
        }
        let entry = state
            .entries
            .entry(key)
            .or_insert_with(|| (clock, RecallSessionState::new()));
        entry.0 = clock;
        let mut next = entry.1.clone();
        let out = crate::onnx_service::recall(store, &mut next, &req)?;
        entry.1 = next;
        (out, Some(entry.1.turn_counter))
    } else {
        let mut state = RecallSessionState::new();
        let out = crate::onnx_service::recall(store, &mut state, &req)?;
        (out, None)
    };

    let mut items = Vec::new();
    let mut versions = Vec::new();
    let mut lines = Vec::new();
    let mut changed = false;
    for h in &outcome.hits {
        let (id, version) = match h.channel {
            RecallChannel::Transcript => {
                let internal: Option<i64> = store
                    .transcript()
                    .query_row(
                        "SELECT internal_id FROM transcript_entries WHERE display_id=?1",
                        [&h.display_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                match internal {
                    Some(i) => match scope::transcript(store, i, s)? {
                        Some(t) => (t.display_id, None),
                        None => {
                            changed = true;
                            continue;
                        }
                    },
                    None => {
                        changed = true;
                        continue;
                    }
                }
            }
            _ => {
                let Some(i) = store.resolve_display_id(&h.display_id)? else {
                    changed = true;
                    continue;
                };
                let Some(o) = scope::object(store, i, s, false)? else {
                    changed = true;
                    continue;
                };
                (
                    o.display_id.clone(),
                    Some((o.internal_id, o.current_version_internal_id)),
                )
            }
        };
        lines.push(format!(
            "{}. [{}|{}] {}",
            items.len() + 1,
            h.channel.label(),
            id,
            h.snippet
        ));
        let mut item = json!({
            "id":id,"key":id,"channel":channel(h.channel),"snippet":h.snippet,
            "score":h.score,"borrowedSlot":h.borrowed_slot,"reasons":h.reasons,
        });
        if let Some((internal, v)) = version {
            item["versionId"] = json!(version_display(store, v)?);
            if record {
                let v = v.ok_or_else(|| e(409, "conflict", "召回记忆缺少可记录的版本"))?;
                versions.push(console_memory_v2::phase4::InjectedRecallVersion {
                    object_internal_id: internal,
                    version_internal_id: v,
                });
                item["snapshotIndex"] = json!(versions.len());
            }
        }
        items.push(item);
    }
    let (formatted, total) = if !changed {
        (
            outcome.formatted_block.clone(),
            outcome.total_chars_with_frame,
        )
    } else if lines.is_empty() {
        (String::new(), 0)
    } else {
        let text = lines.join("\n");
        let n = text.chars().count() + req.frame_overhead_chars;
        (format!("[记忆召回]\n{}\n[/记忆召回]", text), n)
    };
    let mut result = json!({
       "ok":true,"items":items,"formatted":formatted,"totalCharsWithFrame":total,
       "skippedNoise":outcome.skipped_noise,"topicSwitched":outcome.topic_switched,
       "transcriptTimedOut":outcome.transcript_channel_timed_out,
       "vectorBackend":backend(&outcome.vector_backend),"sessionTurn":turn,
       "requestedProvider":crate::onnx_service::requested_provider(store)?,
    });
    if let Some(ctx) = ctx {
        let r = store.record_injected_recall_versions(&ctx, &versions, expires)?;
        result["snapshot"] = recorded(r);
    }
    Ok(result)
}

fn transcript_search(store: &MemoryStore, s: &ServiceScope, a: &Args) -> R<Value> {
    use console_memory_v2::lane1_transcript_search::{
        transcript_search, TranscriptSearchRequest, DEFAULT_TRANSCRIPT_TIMEOUT_MS,
    };
    let mut q = TranscriptSearchRequest::new(s.member.clone());
    q.workspace = Some(s.workspace.clone());
    q.allowed_workspaces = vec![s.workspace.clone()];
    q.member = Some(s.member.clone());
    if let Some(query) = a.opt("query") {
        if query.trim().is_empty() {
            return Err(bad("query 不能为空"));
        }
        q.keywords.push(query.to_string());
    }
    if let Some(xs) = a.0.get("keywords").and_then(Value::as_array) {
        q.keywords
            .extend(xs.iter().filter_map(Value::as_str).map(str::to_string));
    }
    if let Some(id) = a.opt("id") {
        let (_, p) = display_id(&json!(id), "id")?;
        if p != Prefix::Tx {
            return Err(bad("id 必须是 TX 字符串展示号"));
        }
        let internal: Option<i64> = store
            .transcript()
            .query_row(
                "SELECT internal_id FROM transcript_entries WHERE display_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let internal = internal.ok_or_else(missing)?;
        scope::transcript(store, internal, s)?.ok_or_else(missing)?;
        q.entry_id = Some(id.to_string());
    }
    q.speaker = a.opt("speaker").map(str::to_string);
    q.session_id = a.opt("sessionId").map(str::to_string);
    q.time_from_ms = a.0.get("fromMs").and_then(Value::as_i64);
    q.time_to_ms = a.0.get("toMs").and_then(Value::as_i64);
    if matches!((q.time_from_ms,q.time_to_ms),(Some(x),Some(y)) if x>y) {
        return Err(bad("fromMs 不能晚于 toMs"));
    }
    q.context_window = a.range("contextWindow", 0, 0, 10)? as usize;
    q.limit = a.int("limit", 20) as usize;
    q.timeout_ms = a.range("timeoutMs", DEFAULT_TRANSCRIPT_TIMEOUT_MS as i64, 1, 2000)? as u64;
    let out = transcript_search(store, &q)?;
    let mut items = Vec::new();
    if !out.timed_out {
        let convert=|lines:&[console_memory_v2::lane1_transcript_search::TranscriptContextLine]|->R<Vec<Value>>{
    let mut v=Vec::new();
    for l in lines{
        if scope::transcript(store,l.internal_id,s)?.is_some(){
            v.push(json!({"id":l.display_id,"speaker":l.speaker,"body":l.body,"eventTimeMs":l.event_time_ms}));
        }
    }
    Ok(v)
  };
        for h in &out.hits {
            if scope::transcript(store, h.internal_id, s)?.is_none() {
                continue;
            }
            items.push(json!({
        "id":h.display_id,"key":h.display_id,"body":h.body,"speaker":h.speaker,
        "sessionId":h.session_id,"eventTimeMs":h.event_time_ms,
        "captureMode":h.capture_mode,"origin":h.origin_classification,
        "matchedKeywords":h.matched_keywords,
        "contextBefore":convert(&h.context_before)?,"contextAfter":convert(&h.context_after)?,
    }));
        }
    }
    Ok(json!({"ok":true,"items":items,"timedOut":out.timed_out,"usedVectorSearch":false}))
}

fn budget(v: &console_memory_v2::lane1_resident_budget::ResidentBudgetStatus) -> Value {
    use console_memory_v2::lane1_resident_budget::ResidentBudgetStatus::*;
    match v {
        Ok {
            used_chars,
            soft_limit_chars,
        } => json!({"status":"ok","usedChars":used_chars,"softLimitChars":soft_limit_chars}),
        Warning80 {
            used_chars,
            soft_limit_chars,
            usage_ratio,
        } => {
            json!({"status":"warning80","usedChars":used_chars,"softLimitChars":soft_limit_chars,"usageRatio":usage_ratio})
        }
        OverLimitNeedsMaintainer {
            used_chars,
            soft_limit_chars,
            overflow_chars,
        } => {
            json!({"status":"over-limit","usedChars":used_chars,"softLimitChars":soft_limit_chars,"overflowChars":overflow_chars})
        }
    }
}


/// Resident opening scope only. Other recall endpoints keep exact member+workspace isolation.
/// Personal: caller member with explicit global workspace '' or the current workspace.
/// Shared: member 'shared' with explicit global workspace '' or the current workspace.
/// Private rows of other members never enter the shared bucket.
fn resident_scope_ids(store: &MemoryStore, s: &ServiceScope) -> R<Vec<(i64, &'static str)>> {
    let mut st = store.core().prepare(
        "SELECT object_internal_id, member, workspace FROM memory_layer_scope
         WHERE member=?1 OR member='shared'
         ORDER BY object_internal_id",
    )?;
    let rows = st.query_map(params![s.member], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, member, workspace) = row?;
        let global = workspace.is_empty() && if member=="shared" {
            scope::shared_visible(store,id,s)?
        }else{scope::member_global_visible(store,id,s)?};
        let current = !s.workspace.is_empty() && workspace == s.workspace;
        if !(global || current) {
            continue;
        }
        if member == "shared" {
            if scope::shared_visible(store,id,s)? {out.push((id, "shared"));}
        } else if member == s.member {
            out.push((id, "personal"));
        }
    }
    Ok(out)
}

fn explicit_global_scope(store: &MemoryStore, id: i64) -> R<bool> {
    if !scope::table(store, "lane4_read_projection")? {
        return Ok(true);
    }
    let withheld: bool = store.core().query_row(
        "SELECT EXISTS(
            SELECT 1 FROM lane4_read_projection
            WHERE target_internal_id=?1 AND projection_kind='scope' AND state<>'materialized'
         ) AND NOT EXISTS(
            SELECT 1 FROM lane4_read_projection
            WHERE target_internal_id=?1 AND projection_kind='scope' AND state='materialized'
         )",
        [id],
        |r| r.get(0),
    )?;
    Ok(!withheld)
}

fn resident_object(store: &MemoryStore, id: i64, caller:&ServiceScope) -> R<Option<ContentObject>> {
    let owner: Option<(String, String)> = store
        .core()
        .query_row(
            "SELECT member, workspace FROM memory_layer_scope WHERE object_internal_id=?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let Some((member, workspace)) = owner else {
        return Ok(None);
    };
    let owner_scope = if member=="shared" || workspace.is_empty(){caller.clone()}else{ServiceScope { member, workspace }};
    let Some(o) = scope::object(store, id, &owner_scope, false)? else {
        return Ok(None);
    };
    if o.prefix != Prefix::Pm {
        return Ok(None);
    }
    Ok(Some(o))
}

fn resident(store: &MemoryStore, s: &ServiceScope, a: &Args) -> R<Value> {
    use console_memory_v2::lane1_resident_budget::*;
    let config = ResidentBudgetConfig::with_user_overrides(
        if a.0.contains_key("sharedSoftLimit") {
            Some(a.range("sharedSoftLimit", 1500, 1, 1_000_000)? as usize)
        } else {
            None
        },
        if a.0.contains_key("personalSoftLimit") {
            Some(a.range("personalSoftLimit", 2000, 1, 1_000_000)? as usize)
        } else {
            None
        },
        a.0.get("warnRatio").and_then(Value::as_f64),
    )?;
    let mut personal = Vec::new();
    let mut shared = Vec::new();
    let mut items = Vec::new();
    for (id, bucket) in resident_scope_ids(store, s)? {
        if let Some(o) = resident_object(store, id,s)? {
            let entry = ResidentEntry {
                display_id: o.display_id.clone(),
                body: o.body.clone().unwrap_or_default(),
            };
            items.push(json!({"id":o.display_id,"key":o.display_id,"bucket":bucket}));
            if bucket == "shared" {
                shared.push(entry);
            } else {
                personal.push(entry);
            }
        }
    }
    let report = assemble_opening_context(
        &SystemOpeningTemplate::builtin(),
        &OpeningIdentityContext {
            member_name: s.member.clone(),
            role: "member".into(),
            workspace_name: s.workspace.clone(),
        },
        &shared,
        &personal,
        &config,
    )?;
    Ok(json!({
      "ok":true,"items":items,
      "systemOpening":report.system_opening_text,
      "systemOpeningChars":report.system_opening_chars,
      "personalText":report.personal_text,"personalBudget":budget(&report.personal_status),
      "sharedText":report.shared_text,"sharedBudget":budget(&report.shared_status),
      "truncated":report.truncated,"alerts":report.maintainer_alerts,
    }))
}

fn topic_value(
    store: &MemoryStore,
    s: &ServiceScope,
    t: &console_memory_v2::lane1_topic_event::TopicNode,
) -> R<Value> {
    use console_memory_v2::lane1_topic_event::get_topic;
    let parent = match t.parent_topic_id {
        Some(p) if scope::topic_visible(store, p, s)? => get_topic(store, p)?.map(|p| p.display_id),
        _ => None,
    };
    let creator: String = store.core().query_row(
        "SELECT created_by FROM lane1_topics WHERE topic_id=?1",
        [t.topic_id],
        |r| r.get(0),
    )?;
    let aliases = if creator == s.member {
        t.aliases.clone()
    } else {
        Vec::new()
    };
    Ok(json!({"id":t.display_id,"name":t.name,"parentId":parent,"aliases":aliases}))
}

fn topics(store: &MemoryStore, s: &ServiceScope, a: &Args) -> R<Value> {
    use console_memory_v2::lane1_topic_event::*;
    let selectors = ["id", "name", "memoryId"]
        .iter()
        .filter(|k| a.0.contains_key(**k))
        .count();
    if selectors > 1 {
        return Err(bad("id、name、memoryId 只能提供一个"));
    }
    if !scope::table(store, "lane1_topics")? {
        if selectors == 0 {
            return Ok(page(Vec::new(), a));
        }
        if !a.0.contains_key("memoryId") {
            return Err(missing());
        }
        object_by_id(store, s, a.s("memoryId"))?;
        return Ok(page(Vec::new(), a));
    }
    if let Some(id) = a.opt("memoryId") {
        let o = object_by_id(store, s, id)?;
        let mut items = Vec::new();
        for tid in list_object_topics(store, o.internal_id)? {
            if let Some(t) = get_topic(store, tid)? {
                if scope::topic_visible(store, tid, s)? {
                    items.push(topic_value(store, s, &t)?);
                }
            }
        }
        return Ok(page(items, a));
    }
    let mut st = store.core().prepare(
        "SELECT topic_id FROM lane1_topics WHERE merged_into_topic_id IS NULL ORDER BY topic_id",
    )?;
    let ids = st
        .query_map([], |r| r.get::<_, i64>(0))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(st);

    let mut selected_id = None;
    if let Some(id) = a.opt("id") {
        let (_, p) = display_id(&json!(id), "id")?;
        if p != Prefix::Tp {
            return Err(bad("id 必须是 TP 字符串展示号"));
        }
        let mut current: Option<i64> = store
            .core()
            .query_row(
                "SELECT topic_id FROM lane1_topics WHERE display_id=?1",
                [id],
                |r| r.get(0),
            )
            .optional()?;
        let mut seen = BTreeSet::new();
        while let Some(t) = current {
            if !seen.insert(t) {
                return Err(missing());
            }
            let node = get_topic(store, t)?.ok_or_else(missing)?;
            match node.merged_into_topic_id {
                Some(next) => current = Some(next),
                None => {
                    selected_id = Some(t);
                    break;
                }
            }
        }
        if selected_id.is_none() {
            return Err(missing());
        }
    }
    let name = if a.0.contains_key("name") {
        Some(a.nonempty("name")?.trim().to_lowercase())
    } else {
        None
    };
    let mut visible = Vec::new();
    for tid in ids {
        if let Some(want) = selected_id {
            if tid != want {
                continue;
            }
        }
        if !scope::topic_visible(store, tid, s)? {
            continue;
        }
        let Some(t) = get_topic(store, tid)? else {
            continue;
        };
        if let Some(ref n) = name {
            let creator: String = store.core().query_row(
                "SELECT created_by FROM lane1_topics WHERE topic_id=?1",
                [tid],
                |r| r.get(0),
            )?;
            let alias =
                creator == s.member && t.aliases.iter().any(|x| x.trim().to_lowercase() == *n);
            if t.name.trim().to_lowercase() != *n && !alias {
                continue;
            }
        }
        visible.push(t);
    }
    if selectors == 0 {
        let mut items = Vec::new();
        for t in &visible {
            items.push(topic_value(store, s, t)?);
        }
        return Ok(page(items, a));
    }
    if visible.is_empty() {
        return Err(missing());
    }
    if visible.len() > 1 {
        return Err(e(409, "conflict", "存在多个同名主题，请使用主题字符串 ID"));
    }
    let t = &visible[0];
    let found = find_objects_by_topic_for_actor(
        store,
        t.topic_id,
        a.yes("includeDescendants", true),
        &s.member,
        &[s.workspace.as_str()],
    )?;
    let mut items = Vec::new();
    for id in found {
        if let Some(o) = scope::object(store, id, s, false)? {
            items.push(object_value(store, &o)?);
        }
    }
    let mut result = page(items, a);
    result["topic"] = topic_value(store, s, t)?;
    Ok(result)
}

fn events(store: &MemoryStore, s: &ServiceScope, a: &Args) -> R<Value> {
    use console_memory_v2::lane1_topic_event::query_event_links_for_actor;
    if let Some(id) = a.opt("id") {
        let (_, p) = display_id(&json!(id), "id")?;
        if p != Prefix::Ev {
            return Err(bad("id 必须是 EV 字符串展示号"));
        }
    }
    if !scope::table(store, "lane1_event_anchors")? {
        return if a.0.contains_key("id") {
            Err(missing())
        } else {
            Ok(page(Vec::new(), a))
        };
    }
    let mut st = store.core().prepare(
        "SELECT event_id,display_id,title,summary,event_time_ms FROM lane1_event_anchors
    WHERE (created_by=?1 OR created_by='shared') AND workspace=?2 AND (?3 IS NULL OR display_id=?3)
    ORDER BY event_time_ms DESC,event_id DESC",
    )?;
    let rows = st
        .query_map(params![s.member, s.workspace, a.opt("id")], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    drop(st);
    let mut out = Vec::new();
    for (eid, id, title, summary, time) in rows {
        if !scope::event_visible(store,eid,s)? {continue;}
        let parent=console_memory_v2::lane1_topic_event::visible_event_parent(store,eid,&s.member,&[s.workspace.as_str()])?;
        out.push((
            eid,
            json!({"id":id,"title":title,"summary":summary,"eventTimeMs":time,"parentEventId":parent}),
        ));
    }
    if !a.0.contains_key("id") {
        return Ok(page(out.into_iter().map(|(_, v)| v).collect(), a));
    }
    let Some((eid, event)) = out.pop() else {
        return Err(missing());
    };
    let mut items = Vec::new();
    for link in query_event_links_for_actor(store, eid, &s.member, &[s.workspace.as_str()])? {
        if link.target_kind == "TX" {
            if let Some(t) = scope::transcript(store, link.target_id, s)? {
                items.push(
                    json!({"id":t.display_id,"key":t.display_id,"prefix":"TX","body":t.body}),
                );
            }
        } else if let Some(o) = scope::object(store, link.target_id, s, false)? {
            items.push(object_value(store, &o)?);
        }
    }
    let mut result = page(items, a);
    result["event"] = event;
    Ok(result)
}

fn vector_status(store: &MemoryStore, s: &ServiceScope, a: &Args) -> R<Value> {
    use console_memory_v2::lane1_vector_model::*;
    let active = if scope::table(store, "lane1_embedding_index_state")?
        && scope::table(store, "lane1_unified_vectors")?
    {
        active_index_state(store)?
    } else {
        None
    };
    let model_backend = crate::onnx_service::backend(store)?;
    let usable = model_backend.is_unified_model();
    let mut result = json!({
      "ok":true,
      "serviceBackend":backend(&model_backend),
      "requestedProvider":crate::onnx_service::requested_provider(store)?,
      "activeIndex":active.map(|v|json!({"fingerprint":v.fingerprint,"dim":v.dim,"provider":v.provider,"deviceId":v.device_id})),
    });
    if let Some(id) = a.opt("id") {
        let (_, prefix) = display_id(&json!(id), "id")?;
        if prefix == Prefix::Tx {
            let internal: Option<i64> = store
                .transcript()
                .query_row(
                    "SELECT internal_id FROM transcript_entries WHERE display_id=?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?;
            let t = match internal {
                Some(i) => scope::transcript(store, i, s)?,
                None => None,
            }
            .ok_or_else(missing)?;
            result["item"] = json!({"id":t.display_id,"eligible":false,"reason":"transcript_never_vectorized","hasUnifiedVector":false});
        } else {
            let o = object_by_id(store, s, id)?;
            let eligibility = check_vector_eligibility(store, o.internal_id)?;
            let vector = query_unified_vector(store, o.internal_id)?;
            result["item"] = match eligibility {
                VectorEligibility::Eligible { .. } => {
                    json!({"id":o.display_id,"eligible":true,"hasUnifiedVector":vector.is_some(),"usableUnifiedVector":usable && vector.is_some(),"dim":vector.map(|v|v.len())})
                }
                VectorEligibility::Ineligible { reason } => {
                    json!({"id":o.display_id,"eligible":false,"reason":reason,"hasUnifiedVector":false})
                }
            };
        }
    }
    Ok(result)
}

fn tool_writable(op: &Op, c: &RecallCaller) -> bool {
    !op.write || c.allow_write
}
fn tools(c: &RecallCaller) -> Vec<Value> {
    OPS.iter().filter(|op|tool_writable(op,c)).map(|op|{
   let mut props=Map::new();
   for (n,k) in op.params{props.insert((*n).to_string(),schema(*k));}
   props.insert("workspace".into(),json!({"type":"string"}));
   props.insert("member".into(),json!({"type":"string"}));
   json!({
     "name":op.tool,"description":op.desc,
     "inputSchema":{"type":"object","properties":props,"required":op.required,"additionalProperties":false},
     "annotations":{"readOnlyHint":!op.write&&op.path!="/recall-api/full"},
   })
 }).collect()
}

fn method_error(allow: &'static str) -> HttpResponse {
    let mut r = response(
        405,
        json!({"ok":false,"code":"method-not-allowed","error":"不支持的 HTTP 方法"}),
    );
    r.allow = Some(allow);
    r
}

/// Returns None for every route owned by the compatibility adapter or another service extension.
/// Caller must already be authenticated by the service dispatcher.
pub fn handle_http(
    store: &mut MemoryStore,
    caller: &RecallCaller,
    compat_caller: CompatCaller,
    req: HttpRequest<'_>,
) -> Option<HttpResponse> {
    let (raw_path, query) = req.target.split_once('?').unwrap_or((req.target, ""));
    let path = strip_v2(raw_path);
    if path == "/mcp" {
        if !req.method.eq_ignore_ascii_case("POST")
            || req.target.contains('#')
            || req.target.len() > 16_384
            || req.body.len() > MAX_REQUEST_BYTES
        {
            return None;
        }
        return handle_mcp_inner(store, caller, compat_caller, req.body).map(|r| match r {
            Some(body) => HttpResponse {
                status: 200,
                content_type: "application/json; charset=utf-8",
                body,
                allow: None,
            },
            None => HttpResponse {
                status: 204,
                content_type: "application/json; charset=utf-8",
                body: String::new(),
                allow: None,
            },
        });
    }
    let op = OPS.iter().find(|op| op.path == path);
    if op.is_none() && path != "/recall-api" {
        return None;
    }
    let result = (|| -> R<Option<HttpResponse>> {
        if req.body.len() > MAX_REQUEST_BYTES || req.target.len() > 16_384 {
            return Err(e(413, "too-large", "请求过大"));
        }
        if req.target.contains('#') {
            return Err(bad("请求目标不能包含片段"));
        }
        let methods = op.map(|o| o.methods).unwrap_or("GET");
        let method = req.method.to_ascii_uppercase();
        if !methods.split(", ").any(|m| m == method) {
            return Ok(Some(method_error(methods)));
        }
        let Some(op) = op else {
            if !query.is_empty() || !req.body.trim().is_empty() {
                return Err(bad("接口列表不接受参数"));
            }
            let routes:Vec<Value>=OPS.iter().filter(|o|tool_writable(o,caller)).map(|o|json!({
       "path":format!("/v2{}",o.path),"methods":o.methods,"tool":o.tool,"description":o.desc
     })).collect();
            return Ok(Some(response(200, json!({"ok":true,"routes":routes}))));
        };
        let mut input = Map::new();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            let k = decode(k)?;
            let v = query_value(op, &k, decode(v)?)?;
            if input.insert(k.clone(), v).is_some() {
                return Err(bad(format!("重复参数：{k}")));
            }
        }
        if method == "GET" {
            if !req.body.trim().is_empty() {
                return Err(bad("GET 请求不接受正文"));
            }
        } else if !req.body.trim().is_empty() {
            let Value::Object(body) = parse_json(req.body)? else {
                return Err(bad("JSON 正文必须是对象"));
            };
            for (k, v) in body {
                if input.insert(k.clone(), v).is_some() {
                    return Err(bad(format!("重复参数：{k}")));
                }
            }
        }
        Ok(Some(response(200, execute(store, caller, op, input)?)))
    })();
    Some(match result {
        Ok(Some(r)) => r,
        Ok(None) => return None,
        Err(err) => response(err.status, err.value()),
    })
}

fn rpc_result(id: Value, result: Value) -> String {
    json!({"jsonrpc":"2.0","id":id,"result":result}).to_string()
}
fn rpc_error(id: Value, code: i64, message: &str) -> String {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}).to_string()
}

// None: delegate unchanged. Some(None): notification, no response.
fn handle_mcp_inner(
    store: &mut MemoryStore,
    c: &RecallCaller,
    compat_caller: CompatCaller,
    input: &str,
) -> Option<Option<String>> {
    if input.len() > MAX_REQUEST_BYTES {
        return None;
    }
    let req = parse_json(input).ok()?;
    let m = req.as_object()?;
    if m.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return None;
    }
    let method = m.get("method").and_then(Value::as_str)?;
    let id = match m.get("id") {
        Some(v @ Value::String(_)) | Some(v @ Value::Number(_)) => v.clone(),
        _ => return None,
    };
    let empty = Map::new();
    let params = match m.get("params") {
        None => &empty,
        Some(Value::Object(p)) => p,
        _ => return None,
    };
    if method == "tools/list" {
        let original = CompatAdapter::new(store, compat_caller).handle_mcp(input);
        return Some(original.map(|text| {
            match serde_json::from_str::<Value>(&text) {
                Ok(mut v) => {
                    if let Some(list) = v
                        .get_mut("result")
                        .and_then(|r| r.get_mut("tools"))
                        .and_then(Value::as_array_mut)
                    {
                        list.extend(tools(c));
                        v.to_string()
                    } else {
                        text
                    }
                }
                Err(_) => text,
            }
        }));
    }
    if method != "tools/call" {
        return None;
    }
    let direct = params.get("name").and_then(Value::as_str)?;
    let wrapped = direct == "memory_call";
    let (name, args) = if wrapped {
        let outer = params.get("arguments").and_then(Value::as_object)?;
        let name = outer.get("tool").and_then(Value::as_str)?;
        (name, outer.get("args"))
    } else {
        (direct, params.get("arguments"))
    };
    let op = OPS.iter().find(|op| op.tool == name)?;
    if params
        .keys()
        .any(|k| k != "name" && k != "arguments" && k != "_meta")
    {
        return Some(Some(rpc_error(
            id,
            -32602,
            "unsupported tools/call parameter",
        )));
    }
    if wrapped {
        if let Some(outer) = params.get("arguments").and_then(Value::as_object) {
            if outer.keys().any(|k| k != "tool" && k != "args") {
                return Some(Some(rpc_error(
                    id,
                    -32602,
                    "memory_call accepts tool and args",
                )));
            }
        }
    }
    let args = match args {
        None => Map::new(),
        Some(Value::Object(o)) => o.clone(),
        _ => return Some(Some(rpc_error(id, -32602, "arguments must be an object"))),
    };
    let (payload, failed) = match execute(store, c, op, args) {
        Ok(v) => (v, false),
        Err(err) => (err.value(), true),
    };
    Some(Some(rpc_result(
        id,
        json!({
          "content":[{"type":"text","text":payload.to_string()}],
          "structuredContent":payload,"isError":failed,
        }),
    )))
}

/// MCP dispatcher: new recall tools plus all existing compatibility tools.
pub fn handle_mcp(
    store: &mut MemoryStore,
    c: &RecallCaller,
    compat_caller: CompatCaller,
    input: &str,
) -> Option<String> {
    match handle_mcp_inner(store, c, compat_caller.clone(), input) {
        Some(r) => r,
        None => CompatAdapter::new(store, compat_caller).handle_mcp(input),
    }
}
