// SPDX-License-Identifier: GPL-3.0-only
//! 阶段 5：与传输层无关的 HTTP / MCP 兼容适配器。
//! 不监听端口、不启动宿主。身份与权限由调用宿主以受信任上下文传入。
//! 说明见 docs/memory-2.0/PHASE5.md。

#[path = "compat_json.rs"]
pub mod json;

use std::collections::BTreeMap;

use rusqlite::OptionalExtension;

use crate::alloc::{format_display_id, parse_display_id};
use crate::{
    CommitOutcome, ContentObject, ForgetAuthorization, MemoryError, MemoryLayer, MemoryStore,
    Prefix, RecallQuery, TranscriptEntry, VersionRecord, WriteContext,
};
use json::{obj, Json};

fn explicit_tx_body_hash_matches(body:&str,expected:&str)->bool{
    crate::lane_onnx::artifact_sha256(body.as_bytes())==expected
}

type Map = BTreeMap<String, Json>;

#[derive(Debug, Clone)]
pub struct CompatError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub details: Option<Json>,
}

type A<T> = std::result::Result<T, CompatError>;

fn err(status: u16, code: &'static str, message: impl Into<String>) -> CompatError {
    CompatError {
        status,
        code,
        message: message.into(),
        details: None,
    }
}
fn bad(message: impl Into<String>) -> CompatError {
    err(400, "bad-args", message)
}
fn missing() -> CompatError {
    err(404, "not-found", "条目不存在或不属于当前成员与工作区")
}
fn forbidden(message: impl Into<String>) -> CompatError {
    err(403, "forbidden", message)
}
fn legacy(field: &str) -> CompatError {
    err(
        400,
        "legacy-id-rejected",
        format!("{field}: 旧数字 ID 不做在线兼容；请使用字符串展示号，旧 ID 只能通过离线对照转换"),
    )
}

impl From<MemoryError> for CompatError {
    fn from(e: MemoryError) -> Self {
        // 内核不对外暴露内部数字身份、数据库细节或本地路径。
        match e {
            MemoryError::InvalidArgument(_) => bad("请求不符合存储内核的参数或状态约束"),
            MemoryError::NotFound(_) => missing(),
            MemoryError::Forbidden(_) => forbidden("存储内核拒绝此操作"),
            MemoryError::Conflict(_) => err(409, "conflict", "与当前存储状态冲突"),
            MemoryError::ContentReadBlocked(_) => err(
                503,
                "content-read-blocked",
                "无法验证遗忘记录，已封锁内容读取",
            ),
            MemoryError::AllocatorUnsafe(_) => err(
                503,
                "allocator-unsafe",
                "无法保证编号或墓碑安全，已停止操作",
            ),
            MemoryError::Io(_) | MemoryError::Sqlite(_) => err(500, "internal", "存储内部错误"),
        }
    }
}
impl From<rusqlite::Error> for CompatError {
    fn from(e: rusqlite::Error) -> Self {
        MemoryError::from(e).into()
    }
}

impl CompatError {
    pub fn to_json(&self) -> Json {
        let mut v = obj! {
            "ok" => false,
            "code" => self.code,
            "error" => &self.message,
        };
        if let Some(d) = &self.details {
            v.set("details", d.clone());
        }
        v
    }
}

/// 宿主认证后构造的调用者。默认只读，且限定一个成员和一个工作区。
#[derive(Debug, Clone)]
pub struct CompatCaller {
    member: String,
    workspace: String,
    write: bool,
    permanent: bool,
    forget: bool,
    offline_mapping: bool,
}

impl CompatCaller {
    pub fn read_only(member: &str, workspace: &str) -> A<Self> {
        if member.trim().is_empty() || member=="shared" || workspace.trim().is_empty() {
            return Err(forbidden("需要受信任的成员与工作区"));
        }
        Ok(Self {
            member: member.into(),
            workspace: workspace.into(),
            write: false,
            permanent: false,
            forget: false,
            offline_mapping: false,
        })
    }
    /// Read-only view of the authenticated caller for service extensions.
    pub fn trusted_identity(&self) -> (&str, &str, bool) {
        (&self.member, &self.workspace, self.write)
    }
    /// Read-only view of the trusted caller for additional isolated service modules.
    pub fn service_scope(&self) -> (&str, bool, bool, bool) {
        (&self.member, self.write, self.permanent, self.forget)
    }
    /// Trusted service dispatcher only. Preserve all existing permissions.
    pub fn canonical_for_store(mut self,store:&MemoryStore)->crate::Result<Self>{
        match crate::recall_service_scope::canonical_fixed_workspace(store,&self.member,&self.workspace){
            Ok(w)=>self.workspace=w,
            Err(e)=>{
                if crate::recall_service_scope::unregistered_opaque_global_fallback(store,&self.member,&self.workspace)?{
                    self.workspace=crate::recall_service_scope::GLOBAL_READONLY_SCOPE.into();
                    self.write=false;self.permanent=false;self.forget=false;self.offline_mapping=false;
                }else{return Err(e)}
            }
        }
        Ok(self)
    }
    pub fn with_write(mut self) -> Self {
        self.write = true;
        self
    }
    pub fn with_permanent_write(mut self) -> Self {
        self.write = true;
        self.permanent = true;
        self
    }
    pub fn with_forget(mut self) -> Self {
        self.write = true;
        self.forget = true;
        self
    }
    pub fn with_offline_mapping(mut self) -> Self {
        self.offline_mapping = true;
        self
    }
}

#[derive(Debug, Clone)]
pub struct HttpRequest<'a> {
    pub method: &'a str,
    /// 路径及可选的查询字符串，例如 /get?id=LT-202701011035-001
    pub target: &'a str,
    pub body: &'a str,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HttpResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub body: String,
    pub allow: Option<&'static str>,
}

impl HttpResponse {
    fn json(status: u16, body: Json) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body: body.to_string(),
            allow: None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Str,
    Id,
    Int,
    Num,
    Bool,
    Replace,
}

impl Kind {
    fn schema(self) -> Json {
        match self {
            Kind::Str => obj! {"type" => "string"},
            Kind::Id => obj! {
                "type" => "string",
                "pattern" => "^(TX|PM|ST|LT|EP|EV|TP|HO|VR|CM|WS)-[0-9]{12}-[0-9]{3,}$",
                "description" => "v2 字符串展示号；不接受旧数字 ID",
            },
            Kind::Int => obj! {"type" => "integer"},
            Kind::Num => obj! {"type" => "number"},
            Kind::Bool => obj! {"type" => "boolean"},
            Kind::Replace => obj! {
                "type" => "object",
                "description" => "{find, with} 或 {old, new}",
            },
        }
    }
}

use Kind::*;

#[derive(Clone, Copy)]
struct Spec {
    op: &'static str,
    tool: &'static str,
    write: bool,
    desc: &'static str,
    required: &'static [&'static str],
    params: &'static [(&'static str, Kind)],
}

macro_rules! spec {
    ($op:literal, $tool:literal, $w:literal, $d:literal, [$($r:literal),*], [$($p:literal : $k:ident),* $(,)?]) => {
        Spec { op: $op, tool: $tool, write: $w, desc: $d, required: &[$($r),*], params: &[$(($p, $k)),*] }
    };
}

const SPECS: &[Spec] = &[
    spec!("graph", "", false, "可见长期记忆的语义投影", [], []),
    spec!("health", "", false, "适配器状态", [], []),
    spec!("get", "memory_get", false, "Read by exact string ID or unique displayed title; active scoped objects only for title", [], ["id": Id, "title": Str]),
    spec!("list", "memory_list", false, "列出当前成员与工作区的记忆", [], ["query": Str, "layer": Str, "includeCold": Bool, "limit": Int, "offset": Int]),
    spec!("find", "memory_search", false, "按区分大小写的文本包含匹配检索", ["query"], ["query": Str, "layer": Str, "limit": Int]),
    spec!("recall", "recall", false, "召回：常驻优先，默认不含冷的长期记忆", [], ["query": Str, "includeCold": Bool, "limit": Int]),
    spec!("scoped_recall", "", false, "当前工作区召回", ["query"], ["query": Str, "includeCold": Bool, "limit": Int]),
    spec!("resident", "memory_resident", false, "列出常驻记忆", [], ["limit": Int, "offset": Int]),
    spec!("episodic", "", false, "列出情景记忆", [], ["limit": Int, "offset": Int]),
    spec!("events", "", false, "列出主题事件", [], ["limit": Int, "offset": Int]),
    spec!("episode_evidence", "memory_episode_evidence", false, "读取情景记忆的原话证据引用", ["id"], ["id": Id]),
    spec!("topic_events", "memory_topic_events", false, "读取主题下的事件", ["id"], ["id": Id]),
    spec!("write", "memory_write", true, "新建记忆，默认短期 ST", [], ["body": Str, "text": Str, "prefix": Str, "dryRun": Bool, "eventTimeMs": Int, "note": Str]),
    spec!("remember", "remember", true, "新建短期记忆", [], ["body": Str, "text": Str, "dryRun": Bool, "eventTimeMs": Int, "note": Str]),
    spec!("edit", "memory_edit", true, "编辑记忆并产生新版本", ["id"], ["id": Id, "body": Str, "append": Str, "replace": Replace, "expectedVersion": Int, "expectedRevision": Int, "note": Str]),
    spec!("remove", "memory_remove", true, "软删除；不等于彻底遗忘", ["id"], ["id": Id, "expectedRevision": Int]),
    spec!("forget", "memory_forget", true, "彻底遗忘记忆或原话，需要明确授权", ["id", "explicit"], ["id": Id, "explicit": Bool]),
    spec!("heat", "memory_heat", true, "设置热度，不产生正文版本", ["id", "heat"], ["id": Id, "heat": Num]),
    spec!("promote", "memory_promote", true, "提升记忆层级，保留旧展示号别名", ["id", "prefix"], ["id": Id, "prefix": Str, "expectedRevision": Int]),
    spec!("history", "memory_history", false, "读取版本历史", ["id"], ["id": Id, "limit": Int, "offset": Int]),
    spec!("lineage", "memory_lineage", false, "读取已有类型关系（归档需显式允许）", ["id"], ["id": Id, "includeArchived": Bool, "limit": Int, "offset": Int]),
    spec!("restore", "memory_restore", true, "把记忆恢复为历史版本并产生新版本", ["id", "historyId"], ["id": Id, "historyId": Id, "expectedVersion": Int, "expectedRevision": Int, "note": Str]),
    spec!("undo", "memory_undo", true, "撤销一次提交；后续改动会导致冲突", ["commitId"], ["commitId": Id]),
    spec!(
        "export",
        "memory_export",
        false,
        "以响应内容导出当前范围的有效记忆与原话，不写文件",
        [],
        []
    ),
    spec!("tx_get", "transcript_get", false, "按字符串 ID 读取原话", ["id"], ["id": Id]),
    spec!("tx_search", "transcript_search", false, "检索当前范围的原话", [], ["query": Str, "limit": Int, "offset": Int]),
    spec!(
        "emotion",
        "memory_emotion",
        false,
        "读取当前成员的情绪记录（排除其他工作区来源）",
        [],
        []
    ),
    spec!("offline_map", "", false, "显式离线对照旧 ID", ["sourceDb", "itemType", "oldId"], ["sourceDb": Str, "itemType": Str, "oldId": Str]),
];

fn get_spec(op: &str) -> Option<&'static Spec> {
    SPECS.iter().find(|s| s.op == op)
}

const GET: &str = "GET";
const POST: &str = "POST";
const BOTH: &str = "GET, POST";

/// (方法集合, HTTP 路径, 操作)
pub const HTTP_ROUTES: &[(&str, &str, &str)] = &[
    (GET, "/health", "health"),
    (GET, "/get", "get"),
    (GET, "/card", "get"),
    (GET, "/graph", "graph"),
    (GET, "/list", "list"),
    (BOTH, "/find", "find"),
    (BOTH, "/recall", "recall"),
    (BOTH, "/scoped-recall", "scoped_recall"),
    (GET, "/resident", "resident"),
    (GET, "/episodic", "episodic"),
    (GET, "/events", "events"),
    (GET, "/episodic/evidence", "episode_evidence"),
    (GET, "/topic/events", "topic_events"),
    (POST, "/remember", "remember"),
    (POST, "/save", "write"),
    (POST, "/edit", "edit"),
    (POST, "/remove", "remove"),
    (POST, "/forget", "forget"),
    (POST, "/heat", "heat"),
    (POST, "/promote", "promote"),
    (GET, "/items/:id/history", "history"),
    (GET, "/items/:id/lineage", "lineage"),
    (POST, "/items/:id/history/restore", "restore"),
    (POST, "/commits/undo", "undo"),
    (POST, "/export", "export"),
    (GET, "/transcript/get", "tx_get"),
    (BOTH, "/transcript/search", "tx_search"),
    (GET, "/emotion", "emotion"),
    (POST, "/offline-id-map", "offline_map"),
];

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

fn decode(s: &str, plus_space: bool) -> A<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' => {
                let h = b.get(i + 1).copied().and_then(hex);
                let l = b.get(i + 2).copied().and_then(hex);
                match (h, l) {
                    (Some(h), Some(l)) => out.push(h * 16 + l),
                    _ => return Err(bad("无效的百分号编码")),
                }
                i += 3;
            }
            b'+' if plus_space => {
                out.push(b' ');
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| bad("URL 编码不是 UTF-8"))
}

fn parse_id(v: &Json, field: &str) -> A<(String, Prefix)> {
    let s = match v {
        Json::String(s) => s,
        Json::Number(_) => return Err(legacy(field)),
        _ => return Err(bad(format!("{field} 必须是字符串展示号"))),
    };
    let tail = s.strip_prefix("tx:").unwrap_or(s);
    let digits = tail.strip_prefix('-').unwrap_or(tail);
    if !digits.is_empty() && digits.bytes().all(|c| c.is_ascii_digit()) {
        return Err(legacy(field));
    }
    let (p, m, n) = parse_display_id(s)
        .map_err(|_| err(400, "bad-id", format!("{field} 不是有效的字符串展示号")))?;
    if format_display_id(p, &m, n) != *s {
        return Err(err(
            400,
            "bad-id",
            format!("{field} 不是规范的字符串展示号"),
        ));
    }
    Ok((s.clone(), p))
}

struct Args<'a>(&'a Map);

impl Args<'_> {
    fn has(&self, k: &str) -> bool {
        self.0.contains_key(k)
    }
    fn s(&self, k: &str) -> Option<&str> {
        self.0.get(k).and_then(Json::as_str)
    }
    fn req(&self, k: &str) -> A<&str> {
        self.s(k).ok_or_else(|| bad(format!("{k} 必填")))
    }
    fn i(&self, k: &str) -> Option<i64> {
        self.0.get(k).and_then(Json::as_i64)
    }
    fn b(&self, k: &str, default: bool) -> bool {
        match self.0.get(k) {
            Some(Json::Bool(b)) => *b,
            _ => default,
        }
    }
    fn limit(&self) -> usize {
        self.i("limit").unwrap_or(20) as usize
    }
    fn offset(&self) -> usize {
        self.i("offset").unwrap_or(0) as usize
    }
    fn context(&self) -> WriteContext {
        WriteContext {
            note: self.s("note").map(str::to_string),
            event_time_ms: self.i("eventTimeMs"),
            ..WriteContext::default()
        }
    }
}

fn normalize(spec: &Spec, input: Map) -> A<Map> {
    let mut out = Map::new();
    for (k, v) in input {
        let key = match k.as_str() {
            "q" if spec.params.iter().any(|(p, _)| *p == "query") => "query",
            "include_cold" => "includeCold",
            "topK" if spec.params.iter().any(|(p, _)| *p == "limit") => "limit",
            other => other,
        }
        .to_string();
        if key != "workspace" && !spec.params.iter().any(|(p, _)| *p == key) {
            return Err(bad(format!("不支持的参数：{key}")));
        }
        if out.insert(key.clone(), v).is_some() {
            return Err(bad(format!("重复参数：{key}")));
        }
    }
    for r in spec.required {
        if !out.contains_key(*r) {
            return Err(bad(format!("{r} 必填")));
        }
    }
    for (k, v) in &out {
        let kind = if k == "workspace" {
            Str
        } else {
            spec.params
                .iter()
                .find(|(p, _)| *p == k)
                .map(|(_, t)| *t)
                .unwrap_or(Str)
        };
        let valid = match kind {
            Str => v.as_str().is_some(),
            Id => {
                parse_id(v, k)?;
                true
            }
            Int => v.as_i64().is_some(),
            Num => v.as_f64().is_some(),
            Bool => matches!(v, Json::Bool(_)),
            Replace => matches!(v, Json::Object(_)),
        };
        if !valid {
            return Err(bad(format!("{k} 类型不正确")));
        }
    }
    let a = Args(&out);
    if let Some(l) = a.i("limit") {
        if !(1..=100).contains(&l) {
            return Err(bad("limit 必须在 1 到 100 之间"));
        }
    }
    if let Some(o) = a.i("offset") {
        if o < 0 {
            return Err(bad("offset 不能为负数"));
        }
    }
    Ok(out)
}

fn query_value(spec: &Spec, key: &str, raw: String) -> A<Json> {
    let canonical = match key {
        "include_cold" => "includeCold",
        "topK" => "limit",
        k => k,
    };
    let kind = spec
        .params
        .iter()
        .find(|(p, _)| *p == canonical)
        .map(|(_, t)| *t);
    match kind {
        Some(Int) => {
            let n: i64 = raw.parse().map_err(|_| bad(format!("{key} 必须是整数")))?;
            Ok(Json::from(n))
        }
        Some(Num) => {
            let n: f64 = raw.parse().map_err(|_| bad(format!("{key} 必须是数字")))?;
            if !n.is_finite() {
                return Err(bad(format!("{key} 必须是有限数字")));
            }
            Ok(Json::from(n))
        }
        Some(Bool) => match raw.as_str() {
            "true" | "1" => Ok(Json::Bool(true)),
            "false" | "0" => Ok(Json::Bool(false)),
            _ => Err(bad(format!("{key} 必须是布尔值"))),
        },
        _ => Ok(Json::String(raw)),
    }
}

fn content(s: &str) -> A<String> {
    if s.trim().is_empty() {
        Err(bad("正文不能为空"))
    } else {
        Ok(s.to_string())
    }
}

fn rpc_ok(id: Json, result: Json) -> Json {
    obj! {"jsonrpc" => "2.0", "id" => id, "result" => result}
}
fn rpc_err(id: Json, code: i64, message: &str) -> Json {
    obj! {
        "jsonrpc" => "2.0",
        "id" => id,
        "error" => obj! {"code" => code, "message" => message},
    }
}

pub struct CompatAdapter<'a> {
    store: &'a mut MemoryStore,
    caller: CompatCaller,
    desktop_owner:bool,
    desktop_member:Option<String>,
    desktop_workspace:Option<String>,
    desktop_include_archived:bool,
}

impl<'a> CompatAdapter<'a> {
    pub fn new(store: &'a mut MemoryStore, caller: CompatCaller) -> Self {
        Self { store, caller, desktop_owner:false,desktop_member:None,desktop_workspace:None,desktop_include_archived:false }
    }

    fn desktop_workspace_match(&self,value:&str)->A<bool>{
        let Some(wanted)=self.desktop_workspace.as_deref() else{return Ok(true)};
        if value==wanted{return Ok(true)}
        if value.is_empty()||wanted.is_empty(){return Ok(false)}
        let resolve=|raw:&str|->Option<String>{
            if raw.starts_with("WS-"){return Some(raw.to_string())}
            self.store.resolve_workspace_by_path(raw).ok().flatten().map(|w|w.display_id)
        };
        Ok(resolve(value).zip(resolve(wanted)).is_some_and(|(a,b)|a==b))
    }
    fn desktop_object_matches(&self,id:i64)->A<bool>{
        if !self.desktop_owner{return Ok(true)}
        let scope:Option<(String,String)>=self.store.core().query_row(
            "SELECT member,workspace FROM memory_layer_scope WHERE object_internal_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let Some((m,w))=scope else{return Ok(self.desktop_member.is_none()&&self.desktop_workspace.is_none())};
        Ok(self.desktop_member.as_deref().map_or(true,|v|v==m)&&self.desktop_workspace_match(&w)?)
    }
    /// Raw source attribution is the recorded source (or explicit migration mapping),
    /// never the desktop credential name. Do not invent a scope for an ambiguous row.
    fn desktop_tx_scope(&self,id:i64)->A<Option<(String,String)>>{
        let mut q=self.store.transcript().prepare("SELECT DISTINCT member,workspace FROM formal_capture_sources WHERE transcript_internal_id=?1")?;
        let rows=q.query_map([id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;
        if rows.len()!=1{return Ok(None)}
        let (member,workspace)=rows.into_iter().next().unwrap();
        if crate::recall_service_scope::table(self.store,"lane4_workspace_bindings")?{
            let mut q=self.store.core().prepare("SELECT DISTINCT b.scope_key FROM offline_id_map m JOIN lane4_workspace_bindings b ON b.source_db=m.source_db AND b.legacy_workspace=m.workspace
                 WHERE m.new_internal_id=?1 AND m.item_type='transcript_messages' AND m.member=?2 AND m.workspace=?3 AND trim(b.evidence_ref)<>''")?;
            let mapped=q.query_map(rusqlite::params![id,member,workspace],|r|r.get::<_,String>(0))?.collect::<std::result::Result<Vec<_>,_>>()?;
            if mapped.len()==1{return Ok(Some((member,mapped.into_iter().next().unwrap())))}
            if mapped.len()>1{return Ok(None)}
        }
        Ok(Some((member,workspace)))
    }
    fn desktop_tx_matches(&self,id:i64)->A<bool>{
        if !self.desktop_owner || (self.desktop_member.is_none()&&self.desktop_workspace.is_none()){return Ok(true)}
        let Some((m,w))=self.desktop_tx_scope(id)? else{return Ok(false)};
        Ok(self.desktop_member.as_deref().map_or(true,|v|v==m)&&self.desktop_workspace_match(&w)?)
    }
    fn lineage_visible(&self,id:i64,scope:&crate::recall_service_scope::ServiceScope,archived:bool)->A<Option<ContentObject>>{
        if !self.desktop_owner{return Ok(crate::recall_service_scope::object(self.store,id,scope,archived)?)}
        let Some(o)=self.store.get_object(id)? else{return Ok(None)};
        if MemoryLayer::from_prefix(o.prefix).is_none()||self.live(&o).is_err()||(!archived&&Self::compat_object_archived(self.store,id)?){return Ok(None)}
        Ok(Some(o))
    }
    fn write_context(&self,a:&Args<'_>)->WriteContext{
        let mut c=a.context();
        if self.desktop_owner{c.note=Some(format!("desktop-owner explicit edit/restore{}",c.note.as_ref().map(|s|format!(": {s}")).unwrap_or_default()));}
        c
    }
    fn gate(&self) -> A<()> {
        self.store.ensure_content_reads_allowed()?;
        Ok(())
    }

    fn object_in_scope(&self, id: i64) -> A<bool> {
        if self.desktop_owner {return Ok(true)}
        if self.caller.workspace==crate::recall_service_scope::GLOBAL_READONLY_SCOPE {return Ok(false)}
        let scope: Option<(String, String)> = self
            .store
            .core()
            .query_row(
                "SELECT member, workspace FROM memory_layer_scope WHERE object_internal_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(matches!(scope, Some((m, w)) if m != "shared" && m == self.caller.member && w == self.caller.workspace))
    }

    /// 原话归属只取正式采集来源和离线对照。没有归属或记录互相矛盾时不暴露。
    fn workspace_scope_matches(&self, raw: &str, canonical_caller_ws: &str) -> A<bool> {
        if raw == self.caller.workspace || raw == canonical_caller_ws {
            return Ok(true);
        }
        if raw.trim().is_empty() || canonical_caller_ws.trim().is_empty() {
            return Ok(false);
        }
        Ok(self
            .store
            .resolve_workspace_by_path(raw)
            .ok()
            .flatten()
            .is_some_and(|w| w.display_id == canonical_caller_ws))
    }

    fn transcript_in_scope(&self, id: i64) -> A<bool> {
        if self.desktop_owner {return Ok(true)}
        if self.caller.workspace==crate::recall_service_scope::GLOBAL_READONLY_SCOPE {return Ok(false)}
        let canonical_caller_ws = if self.caller.workspace.starts_with("WS-") {
            self.caller.workspace.clone()
        } else {
            self.store
                .resolve_workspace_by_path(&self.caller.workspace)
                .ok()
                .flatten()
                .map(|w| w.display_id)
                .unwrap_or_else(|| self.caller.workspace.clone())
        };
        let mut scopes: Vec<(String, String)> = Vec::new();
        {
            let mut st = self.store.transcript().prepare(
                "SELECT member, workspace FROM formal_capture_sources WHERE transcript_internal_id = ?1",
            )?;
            let rows = st.query_map([id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for r in rows {
                scopes.push(r?);
            }
        }
        {
            let mut st = self.store.core().prepare(
                "SELECT member, workspace FROM offline_id_map WHERE new_internal_id = ?1",
            )?;
            let rows = st.query_map([id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            for r in rows {
                scopes.push(r?);
            }
        }
        if scopes.is_empty() {
            return Ok(false);
        }
        for (m, w) in &scopes {
            if m != &self.caller.member || !self.workspace_scope_matches(w, &canonical_caller_ws)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    fn shared_read(&self,id:i64)->A<bool>{
        let scope=crate::recall_service_scope::ServiceScope{member:self.caller.member.clone(),workspace:self.caller.workspace.clone()};
        Ok((crate::recall_service_scope::shared_visible(self.store,id,&scope)? || crate::recall_service_scope::member_global_visible(self.store,id,&scope)?)
            && crate::recall_service_scope::object(self.store,id,&scope,false)?.is_some())
    }

    /// Explicit history/VR access uses actual object visibility, not write
    /// ownership. This is deliberately separate from ordinary daily recall.
    fn history_scope(&self) -> A<crate::recall_service_scope::ServiceScope> {
        if self.desktop_owner{return Ok(crate::recall_service_scope::ServiceScope{member:"desktop-owner".into(),workspace:String::new()})}
        let workspace=if self.caller.workspace==crate::recall_service_scope::GLOBAL_READONLY_SCOPE {
            self.caller.workspace.clone()
        } else {crate::recall_service_scope::canonical_fixed_workspace(self.store,&self.caller.member,&self.caller.workspace)?};
        Ok(crate::recall_service_scope::ServiceScope{member:self.caller.member.clone(),workspace})
    }
    fn history_visible_object(&self,id:i64)->A<ContentObject>{
        if self.desktop_owner{
            let o=self.store.get_object(id)?.ok_or_else(missing)?;
            if MemoryLayer::from_prefix(o.prefix).is_none(){return Err(missing())}
            self.live(&o)?;
            return Ok(o)
        }
        let scope=self.history_scope()?;
        if let Some(o)=crate::recall_service_scope::object(self.store,id,&scope,true)?{return Ok(o);}
        // Preserve the established exact-owner 410 tombstone contract, without
        // disclosing a missing/shared/global-fallback object's existence.
        if scope.workspace==self.caller.workspace&&self.object_in_scope(id)? {
            if let Some(o)=self.store.get_object(id)?{if o.forgotten||self.store.is_forgotten(id)?{self.live(&o)?;}}
        }
        Err(missing())
    }
    fn history_object(&self,value:&str)->A<ContentObject>{
        self.gate()?;let id=self.store.resolve_display_id(value)?.ok_or_else(missing)?;
        self.history_visible_object(id)
    }
    fn history_version(&self,display:&str)->A<(ContentObject,VersionRecord)>{
        self.gate()?;
        let target:Option<(i64,i64)>=self.store.core().query_row("SELECT object_internal_id,internal_id FROM versions WHERE display_id=?1",[display],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
        let (object_id,version_id)=target.ok_or_else(missing)?;
        let object=self.history_visible_object(object_id)?;
        let version=self.store.get_version(version_id)?.filter(|v|v.object_internal_id==object_id).ok_or_else(missing)?;
        Ok((object,version))
    }
    /// Restore is the only exception to exact workspace write ownership: an
    /// independently visible own member-global PM, from a real granted WS.
    /// Never broaden object_in_scope, shared writes, TX/EP or read-only fallback.
    fn may_restore_history(&self,o:&ContentObject)->A<bool>{
        if self.desktop_owner{return Ok(true)}
        if self.caller.workspace==crate::recall_service_scope::GLOBAL_READONLY_SCOPE{return Ok(false);}
        let scope=self.history_scope()?;
        if self.object_in_scope(o.internal_id)? && scope.workspace==self.caller.workspace{return Ok(true);}
        if o.prefix!=Prefix::Pm||scope.workspace.is_empty(){return Ok(false);}
        let own:bool=self.store.core().query_row("SELECT EXISTS(SELECT 1 FROM memory_layer_scope WHERE object_internal_id=?1 AND member=?2 AND workspace='' AND layer='permanent')",rusqlite::params![o.internal_id,self.caller.member],|r|r.get(0))?;
        if !own||!crate::recall_service_scope::member_global_visible(self.store,o.internal_id,&scope)? {return Ok(false);}
        Ok(matches!(self.store.p4_recall_scope(&scope.member,&scope.workspace)?,Some((_,stable,_,false,true)) if stable==scope.workspace))
    }

    /// Explicit historical TX references only. This deliberately reads the
    /// immutable migrated relation ledger, not lane2 business bindings: an
    /// item→TX link may be unprojected precisely because shared→private would
    /// widen automatic graph/maintenance scope. Both endpoints independently
    /// pass normal read authorization, and the original TX identity is proven.
    fn tx_lineage(&self,object:&ContentObject,scope:&crate::recall_service_scope::ServiceScope,source_archived:bool)->A<Vec<Json>>{
        if scope.workspace==crate::recall_service_scope::GLOBAL_READONLY_SCOPE{return Ok(Vec::new())}
        for table in ["lane4_relation_tx_evidence","lane4_tx_projection_evidence","lane4_tx_origin_ledger","lane4_relation_projection"]{
            if !crate::recall_service_scope::table(self.store,table)?{return Ok(Vec::new())}
        }
        type Row=(String,Option<i64>,i64,String,String,String,String,String,String,Option<String>,Option<i64>);
        let rows:Vec<Row>={
            let mut q=self.store.core().prepare("SELECT l.rel_kind,l.created_at_ms,d.new_internal_id,l.src_new_display_id,l.dst_new_display_id,
                    e.msg_uid,o.original_role,o.origin,o.body_sha256,o.host_source_version,o.source_offset
                FROM lane4_migration_links l
                JOIN lane4_migration_batches b ON b.batch_id=l.batch_id AND b.status='committed'
                JOIN lane4_source_state z ON z.source_db=l.source_db AND z.status='completed'
                JOIN lane4_migration_dispositions s ON s.source_db=l.src_source_db AND s.source_table='items' AND s.old_id=l.src_old_id AND s.active=1 AND s.new_display_id=l.src_new_display_id
                JOIN lane4_migration_dispositions d ON d.source_db=l.dst_source_db AND d.source_table='transcript_messages' AND d.old_id=l.dst_old_id AND d.active=1 AND d.new_display_id=l.dst_new_display_id
                JOIN lane4_migration_batches sb ON sb.batch_id=s.batch_id AND sb.status='committed'
                JOIN lane4_migration_batches db ON db.batch_id=d.batch_id AND db.status='committed'
                JOIN lane4_source_state ss ON ss.source_db=s.source_db AND ss.status='completed'
                JOIN lane4_source_state ds ON ds.source_db=d.source_db AND ds.status='completed'
                JOIN lane4_relation_projection rp ON rp.link_id=l.id AND rp.state IN ('materialized','gap')
                JOIN lane4_relation_tx_evidence e ON e.link_id=l.id
                JOIN lane4_tx_projection_evidence p ON p.transcript_internal_id=d.new_internal_id AND p.legacy_source_db=d.source_db AND p.legacy_old_id=d.old_id AND p.session_key=e.session_key
                JOIN lane4_tx_origin_ledger o ON o.transcript_internal_id=d.new_internal_id AND o.source_db=d.source_db AND o.old_id=d.old_id
                    AND o.source_uid=e.msg_uid AND o.body_sha256=p.body_sha256 AND o.state='verified'
                WHERE l.active=1 AND l.status='resolved' AND l.source_table='transcript_refs' AND l.src_kind='item' AND l.dst_kind='transcript'
                    AND s.new_internal_id=?1 AND d.target_status='active' AND d.legacy_status='active'
                    AND l.rel_kind IN ('decision','correction','intent','proposal','fact')
                    AND o.origin IN ('actual_speech','explicit_source') AND o.original_role IN ('user','assistant')
                    AND length(trim(o.evidence_ref))>0 AND length(trim(e.session_key))>0 AND length(trim(e.msg_uid))>0
                    AND EXISTS(SELECT 1 FROM offline_id_map m WHERE m.source_db=s.source_db AND m.item_type LIKE 'items:%' AND m.old_id=s.old_id AND m.member=s.member AND m.workspace=s.workspace AND m.new_internal_id=s.new_internal_id AND m.new_display_id=s.new_display_id)
                    AND EXISTS(SELECT 1 FROM offline_id_map m WHERE m.source_db=d.source_db AND m.item_type='transcript_messages' AND m.old_id=d.old_id AND m.member=d.member AND m.workspace=d.workspace AND m.new_internal_id=d.new_internal_id AND m.new_display_id=d.new_display_id)
                ORDER BY l.created_at_ms,l.id")?;
            let rows=q.query_map([object.internal_id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?,r.get(5)?,r.get(6)?,r.get(7)?,r.get(8)?,r.get(9)?,r.get(10)?)))?
                .collect::<std::result::Result<Vec<_>,_>>()?;
            rows
        };
        let mut items=Vec::new();
        for (stance,created,target,src_display,dst_display,uid,role,origin,digest,version,offset) in rows{
            if self.store.resolve_display_id(&src_display)?!=Some(object.internal_id){continue}
            let tx=if self.desktop_owner{self.store.get_transcript(target)?}else{crate::recall_service_scope::transcript(self.store,target,scope)?};
            let Some(tx)=tx else{continue};
            if tx.forgotten||self.store.is_forgotten(target)?{continue}
            if tx.display_id!=dst_display || tx.origin.map(|o|o.as_str())!=Some(origin.as_str()) {continue}
            let Some(body)=tx.body.as_deref() else{continue};
            // Explicit verified raw speech may be inspected, but no machine or
            // unknown origin, stale formal body/version, or unpinned fallback.
            if !explicit_tx_body_hash_matches(body,&digest){continue}
            let expected_version=match version{
                Some(v) if !v.trim().is_empty()=>v,
                Some(_)=>continue,
                None=>{
                    let row:(String,String)=self.store.core().query_row(
                        "SELECT legacy_source_db,legacy_old_id FROM lane4_tx_projection_evidence WHERE transcript_internal_id=?1",[target],|r|Ok((r.get(0)?,r.get(1)?)))?;
                    format!("legacy-row:{}:{}:{}",row.0,row.1,digest.to_ascii_lowercase())
                }
            };
            use sha1::{Digest,Sha1};
            let sha1=format!("{:x}",Sha1::digest(body.as_bytes()));
            let current:bool=self.store.transcript().query_row("SELECT EXISTS(SELECT 1 FROM formal_capture_sources
               WHERE transcript_internal_id=?1 AND display_id=?2 AND (?11 OR (member=?3 AND workspace=?4)) AND source_uid=?5
                  AND role=?6 AND source_version=?7 AND source_offset IS ?8 AND source_status='active'
                  AND body_hash=?9 AND event_time_ms IS ?10)",rusqlite::params![target,tx.display_id,scope.member,scope.workspace,uid,role,expected_version,offset,sha1,tx.event_time_ms,self.desktop_owner],|r|r.get(0))?;
            if !current{continue}
            let exact_origin:bool=self.store.core().query_row("SELECT COUNT(*)=1 AND COALESCE(SUM(classification=?2),0)=1
                 FROM utterance_origin WHERE transcript_internal_id=?1",rusqlite::params![target,origin],|r|r.get(0))?;
            if !exact_origin{continue}
            items.push(obj!{"sourceId"=>&object.display_id,"targetId"=>&tx.display_id,"kind"=>"transcript_ref","stance"=>stance,
                "sourceArchived"=>source_archived,"targetArchived"=>false,"createdAt"=>created,"targetEventTimeMs"=>tx.event_time_ms});
        }
        Ok(items)
    }

    /// Expose existing proven typed old item relationships, never infer a
    /// relationship or widen the recall graph. Both real endpoints must be
    /// independently visible. Missing/ambiguous identities are offline audit only.
    fn lineage(&self, a:&Args<'_>)->A<Json>{
        let scope=self.history_scope()?;let requested=a.req("id")?;let include_archived=a.b("includeArchived",false);
        let id=self.store.resolve_display_id(requested)?.ok_or_else(missing)?;
        let object=self.lineage_visible(id,&scope,include_archived)?.ok_or_else(missing)?;
        if !matches!(object.prefix,Prefix::St|Prefix::Lt|Prefix::Pm|Prefix::Ho){return Err(bad("lineage requires an ordinary item ID"));}
        for table in ["lane4_migration_links","lane4_migration_dispositions","lane4_migration_batches","lane4_source_state"]{if !crate::recall_service_scope::table(self.store,table)?{let mut result=self.page(Vec::new(),a);result.set("id",&object.display_id);return Ok(result)}}
        let rows={let mut q=self.store.core().prepare("SELECT l.rel_kind,l.created_at_ms,s.new_internal_id,d.new_internal_id,l.src_new_display_id,l.dst_new_display_id FROM lane4_migration_links l
            JOIN lane4_migration_batches b ON b.batch_id=l.batch_id AND b.status='committed'
            JOIN lane4_source_state z ON z.source_db=l.source_db AND z.status='completed'
            JOIN lane4_migration_dispositions s ON s.source_db=l.src_source_db AND s.source_table='items' AND s.old_id=l.src_old_id AND s.active=1 AND s.new_display_id=l.src_new_display_id
            JOIN lane4_migration_dispositions d ON d.source_db=l.dst_source_db AND d.source_table='items' AND d.old_id=l.dst_old_id AND d.active=1 AND d.new_display_id=l.dst_new_display_id
            JOIN lane4_source_state ss ON ss.source_db=s.source_db AND ss.status='completed'
            JOIN lane4_source_state ds ON ds.source_db=d.source_db AND ds.status='completed'
            WHERE l.active=1 AND l.status='resolved' AND l.source_table='links' AND l.src_kind='item' AND l.dst_kind='item'
              AND (s.new_internal_id=?1 OR d.new_internal_id=?1)
              AND l.rel_kind IN ('same_incident','same_cluster','corrects','abstract_of','merged_into')
              AND EXISTS(SELECT 1 FROM offline_id_map m WHERE m.source_db=s.source_db AND m.item_type LIKE 'items:%' AND m.old_id=s.old_id AND m.member=s.member AND m.workspace=s.workspace AND m.new_internal_id=s.new_internal_id AND m.new_display_id=s.new_display_id)
              AND EXISTS(SELECT 1 FROM offline_id_map m WHERE m.source_db=d.source_db AND m.item_type LIKE 'items:%' AND m.old_id=d.old_id AND m.member=d.member AND m.workspace=d.workspace AND m.new_internal_id=d.new_internal_id AND m.new_display_id=d.new_display_id)
            ORDER BY l.created_at_ms,l.id")?;let rows=q.query_map([id],|r|Ok((r.get::<_,String>(0)?,r.get::<_,Option<i64>>(1)?,r.get::<_,i64>(2)?,r.get::<_,i64>(3)?,r.get::<_,String>(4)?,r.get::<_,String>(5)?)))?.collect::<std::result::Result<Vec<_>,_>>()?;rows};
        let mut items=Vec::new();
        for (kind,time,src,dst,old_src,old_dst) in rows {
            if self.store.resolve_display_id(&old_src)?!=Some(src)||self.store.resolve_display_id(&old_dst)?!=Some(dst){continue;}
            let (Some(s),Some(d))=(self.lineage_visible(src,&scope,include_archived)?,self.lineage_visible(dst,&scope,include_archived)?) else{continue};
            if !matches!(s.prefix,Prefix::St|Prefix::Lt|Prefix::Pm|Prefix::Ho)||!matches!(d.prefix,Prefix::St|Prefix::Lt|Prefix::Pm|Prefix::Ho){continue;}
            // Keep one row per proven source relation, even if migrated endpoints merge.
            let source_archived=Self::compat_object_archived(self.store,src)?;let target_archived=Self::compat_object_archived(self.store,dst)?;
            items.push(obj!{"sourceId"=>&s.display_id,"targetId"=>&d.display_id,"kind"=>&kind,"sourceArchived"=>source_archived,"targetArchived"=>target_archived,"createdAt"=>time});
        }
        let source_archived=Self::compat_object_archived(self.store,object.internal_id)?;
        items.extend(self.tx_lineage(&object,&scope,source_archived)?);
        items.sort_by_key(|row|row.at("createdAt").as_i64().unwrap_or(i64::MIN));
        let mut result=self.page(items,a);result.set("id",&object.display_id);Ok(result)
    }

    fn resolve_object(&self, value: &str) -> A<ContentObject> {
        self.gate()?;
        let id = self.store.resolve_display_id(value)?.ok_or_else(missing)?;
        if !self.object_in_scope(id)? && !self.shared_read(id)? {
            return Err(missing());
        }
        let o = self.store.get_object(id)?.ok_or_else(missing)?;
        if MemoryLayer::from_prefix(o.prefix).is_none() {
            return Err(missing());
        }
        Ok(o)
    }

    fn live(&self, o: &ContentObject) -> A<()> {
        if o.forgotten || self.store.is_forgotten(o.internal_id)? {
            return Err(err(410, "forgotten", "内容已彻底遗忘"));
        }
        if o.deleted || o.body.is_none() {
            return Err(err(404, "deleted", "条目已删除或不可用"));
        }
        Ok(())
    }

    fn live_object(&self, value: &str) -> A<ContentObject> {
        let o = self.resolve_object(value)?;
        self.live(&o)?;
        Ok(o)
    }

    fn resolve_transcript(&self, value: &str) -> A<TranscriptEntry> {
        self.gate()?;
        let id: Option<i64> = self
            .store
            .transcript()
            .query_row(
                "SELECT internal_id FROM transcript_entries WHERE display_id = ?1",
                [value],
                |r| r.get(0),
            )
            .optional()?;
        let id = id.ok_or_else(missing)?;
        self.transcript(id)
    }

    fn transcript(&self, id: i64) -> A<TranscriptEntry> {
        if !self.transcript_in_scope(id)? {
            return Err(missing());
        }
        let t = self.store.get_transcript(id)?.ok_or_else(missing)?;
        if t.forgotten || self.store.is_forgotten(id)? {
            return Err(err(410, "forgotten", "原话已彻底遗忘"));
        }
        Ok(t)
    }

    fn transcript_status(&self, id: i64) -> A<Option<String>> {
        Ok(self.store.transcript()
            .query_row(
                "SELECT source_status FROM formal_capture_sources WHERE transcript_internal_id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn check_write(&self, prefix: Prefix) -> A<()> {
        if self.desktop_owner && !matches!(prefix,Prefix::St|Prefix::Lt|Prefix::Pm){return Err(forbidden("此层不支持直接改写"))}
        if !self.caller.write {
            return Err(forbidden("当前调用者只读"));
        }
        if prefix == Prefix::Pm && !self.caller.permanent {
            return Err(forbidden("修改常驻层需要单独授权"));
        }
        Ok(())
    }

    fn check_lock(&self, o: &ContentObject, a: &Args<'_>) -> A<()> {
        if self.desktop_owner && (a.i("expectedRevision").is_none()||a.i("expectedVersion").is_none()){
            return Err(bad("必须同时指定版本和修订号"))
        }
        let mut conflict = false;
        if let Some(expected) = a.i("expectedRevision") {
            conflict |= expected != o.content_revision;
        }
        if let Some(expected) = a.i("expectedVersion") {
            let current = match o.current_version_internal_id {
                Some(v) => self.store.get_version(v)?.map(|v| v.version_no),
                None => None,
            };
            conflict |= current != Some(expected);
        }
        if conflict {
            let current = self.object_json(o)?;
            let mut e = err(409, "version-conflict", "版本冲突，未写入");
            e.details = Some(obj! {
                "id" => &o.display_id,
                "version" => current.at("version").clone(),
                "revision" => o.content_revision,
            });
            return Err(e);
        }
        Ok(())
    }

    fn version_display(&self, id: Option<i64>) -> A<Option<String>> {
        match id {
            Some(id) => Ok(self
                .store
                .core()
                .query_row(
                    "SELECT display_id FROM versions WHERE internal_id = ?1",
                    [id],
                    |r| r.get(0),
                )
                .optional()?),
            None => Ok(None),
        }
    }

    fn commit_display(&self, id: i64) -> A<Option<String>> {
        Ok(self
            .store
            .core()
            .query_row(
                "SELECT display_id FROM commits WHERE internal_id = ?1",
                [id],
                |r| r.get(0),
            )
            .optional()?)
    }

    fn displayed_title(body: &str) -> Option<String> {
        body.lines().find(|l| !l.trim().is_empty())
            .map(|l| l.trim().chars().take(80).collect::<String>())
    }

    // Desktop-owner view only: authoritative persisted metadata; never legacy
    // source refs, fabricated emotion provenance, heat, or lifecycle values.
    fn desktop_episode_event_metadata(&self,o:&ContentObject,member:&str,workspace:&str,item:&mut Json)->A<()> {
        let table=|name|crate::recall_service_scope::table(self.store,name);
        let migrated=|kind:&str|->A<bool>{
            if !table("lane4_read_projection")? {return Ok(false);}
            Ok(self.store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane4_read_projection WHERE target_internal_id=?1 AND projection_kind=?2 AND state='materialized')",rusqlite::params![o.internal_id,kind],|r|r.get(0))?)
        };
        let string_array=|raw:&str|->Option<Vec<Json>>{
            serde_json::from_str::<Vec<String>>(raw).ok().map(|v|v.into_iter().map(Json::from).collect())
        };
        if o.prefix==Prefix::Ev && table("lane1_event_anchors")? {
            let meta:Option<(i64,String,String,i64,i64)>=self.store.core().query_row(
                "SELECT event_id,title,summary,event_time_ms,created_at_ms FROM lane1_event_anchors WHERE display_id=?1 AND created_by=?2 AND workspace=?3",
                rusqlite::params![o.display_id,member,workspace],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?,r.get(4)?))).optional()?;
            if let Some((eid,title,summary,event_time,created))=meta {
                item.set("title",title); item.set("eventTimeMs",event_time); item.set("eventCreatedAt",created);
                // Only proven migration stored old cues_json in the summary field.
                if migrated("event")? {
                    if let Some(cues)=string_array(&summary){item.set("cues",cues);}
                } else {item.set("eventSummary",summary);}
                if table("lane1_event_parents")? {
                    let parent:Option<(i64,String)>=self.store.core().query_row(
                        "SELECT c.internal_id,p.display_id FROM lane1_event_parents l JOIN lane1_event_anchors p ON p.event_id=l.parent_event_id JOIN content_objects c ON c.display_id=p.display_id JOIN memory_layer_scope m ON m.object_internal_id=c.internal_id AND m.member=p.created_by AND m.workspace=p.workspace WHERE l.child_event_id=?1 AND p.created_by=?2 AND p.workspace=?3 AND c.prefix='EV' AND c.deleted=0 AND c.forgotten=0 AND c.body IS NOT NULL",
                        rusqlite::params![eid,member,workspace],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
                    if let Some((pid,display))=parent {
                        if !self.store.is_forgotten(pid)?{item.set("parentEventId",display);}
                    }
                }
            }
        } else if o.prefix==Prefix::Ep && table("lane1_episodic_meta")? {
            let meta:Option<(String,String,Option<String>,i64)>=self.store.core().query_row(
                "SELECT title,cues,emotion_snapshot,created_at_ms FROM lane1_episodic_meta WHERE object_internal_id=?1 AND owner_member=?2 AND is_formal=1",
                rusqlite::params![o.internal_id,member],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).optional()?;
            if let Some((title,cues,emotion,created))=meta {
                item.set("title",title); item.set("episodeCreatedAt",created);
                let values=if migrated("episodic")?{string_array(&cues)}else{
                    Some(cues.lines().map(str::trim).filter(|s|!s.is_empty()).map(Json::from).collect())
                };
                if let Some(values)=values {item.set("cues",values);}
                if let Some(raw)=emotion {
                    if let Ok(snapshot @ Json::Object(_))=json::parse(&raw){item.set("emotionSnapshot",snapshot);}
                }
            }
        }
        Ok(())
    }

    fn object_json(&self, o: &ContentObject) -> A<Json> {
        let version = match o.current_version_internal_id {
            Some(v) => self.store.get_version(v)?,
            None => None,
        };
        let hidden = o.forgotten || o.deleted || self.store.is_forgotten(o.internal_id)?;
        let body = if hidden { None } else { o.body.clone() };
        let title = body.as_deref().and_then(Self::displayed_title);
        let (temperature, heat) = if o.prefix == Prefix::Lt && !hidden {
            match crate::recall_ext::thermal_snapshot(
                self.store, o, self.store.now_ms(), &crate::recall_ext::RecallPolicy::default(),
            )? {
                Some((heat,temp)) => (Some(temp.as_str()), Some(heat)),
                None => (Some("unknown"), None),
            }
        } else if o.prefix == Prefix::St && !hidden {
            (None,crate::recall_ext::short_term_heat_snapshot(
                self.store,o,self.store.now_ms(),&crate::recall_ext::RecallPolicy::default(),
            )?)
        } else {
            (None, None)
        };
        let scope:(String,String)=self.store.core().query_row(
            "SELECT member,workspace FROM memory_layer_scope WHERE object_internal_id=?1",[o.internal_id],
            |r|Ok((r.get(0)?,r.get(1)?)))?;
        let mut author:Option<String>=if crate::recall_service_scope::table(self.store,"memory_shared_scope")?{
            self.store.core().query_row("SELECT source_author FROM memory_shared_scope WHERE object_internal_id=?1",[o.internal_id],|r|r.get(0)).optional()?
        }else{None};
        if author.is_none() && crate::recall_service_scope::table(self.store,"memory_member_global_scope")? {
            author=self.store.core().query_row("SELECT source_author FROM memory_member_global_scope WHERE object_internal_id=?1",[o.internal_id],|r|r.get(0)).optional()?;
        }
        let mut item=obj! {
            "id" => &o.display_id,
            "key" => &o.display_id,
            "href" => format!("/v2/get?id={}", o.display_id),
            "prefix" => o.prefix.as_str(),
            "layer" => MemoryLayer::from_prefix(o.prefix).map(|l| l.as_str()),
            "title" => title,
            "body" => body,
            "member" => &scope.0,
            "ownerAgentId" => &scope.0,
            "workspace" => &scope.1,
            "workspaceKey" => &scope.1,
            "sourceAuthor" => author,
            "pendingSemanticReview" => crate::st_semantic_guard::pending_st_semantic_review(self.store,o.internal_id,None)?,
            "heat" => heat,
            "temperature" => temperature,
            "version" => version.as_ref().map(|v| v.version_no),
            "versionId" => self.version_display(o.current_version_internal_id)?,
            "revision" => o.content_revision,
            "eventTimeMs" => o.event_time_ms,
            "createdAt" => o.created_at_ms,
            "updatedAt" => o.modified_at_ms,
            "status" => if o.forgotten { "forgotten" } else if o.deleted { "deleted" } else if Self::compat_object_archived(self.store, o.internal_id)? { "archived" } else { "active" },
        };
        if self.desktop_owner && !hidden {self.desktop_episode_event_metadata(o,&scope.0,&scope.1,&mut item)?;}
        Ok(item)
    }

    fn version_json(&self, v: &VersionRecord, object: &ContentObject) -> A<Json> {
        let archived_at:Option<i64>=if crate::recall_service_scope::table(self.store,"lane4_native_history_rows")? { self.store.core().query_row("SELECT archive_time_ms FROM lane4_native_history_rows WHERE version_internal_id=?1 AND object_internal_id=?2",rusqlite::params![v.internal_id,object.internal_id],|r|r.get(0)).optional()? }else{None};
        Ok(obj! {
            "id" => &v.display_id,
            "historyId" => &v.display_id,
            "objectId" => &object.display_id,
            "version" => v.version_no,
            "body" => v.body.clone(),
            "createdAt" => v.created_at_ms,
            "archivedAt" => archived_at,
            "historicalImported" => archived_at.is_some(),
            "commitId" => self.commit_display(v.commit_internal_id)?,
            "current" => object.current_version_internal_id == Some(v.internal_id),
        })
    }

    fn transcript_json(&self, t: &TranscriptEntry) -> A<Json> {
        let formal: Option<(String, String, String)> = self.store.transcript()
            .query_row(
                "SELECT role, source_status, time_source FROM formal_capture_sources WHERE transcript_internal_id = ?1",
                [t.internal_id],
                |r| Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                )),
            )
            .optional()?;
        let role = formal.as_ref().map(|f| {
            if t.origin == Some(crate::UtteranceOrigin::MachineInjection) {
                "machine".to_string()
            } else {
                f.0.clone()
            }
        });
        let scope=if self.desktop_owner{self.desktop_tx_scope(t.internal_id)?}else{Some((self.caller.member.clone(),self.caller.workspace.clone()))};
        let member=scope.as_ref().map(|(m,_)|m.clone());
        let workspace=scope.as_ref().map(|(_,w)|w.clone());
        Ok(obj! {
            "id" => &t.display_id,
            "key" => &t.display_id,
            "href" => format!("/v2/transcript/get?id={}", t.display_id),
            "body" => t.body.clone(),
            "origin" => t.origin.map(|o| o.as_str()),
            "captureMode" => t.capture_mode.as_str(),
            "sourceLabel" => t.source_label.clone(),
            "role" => role,
            "sourceStatus" => formal.as_ref().map(|f| f.1.clone()),
            "timeSource" => formal.and_then(|f| if f.2.is_empty() { None } else { Some(f.2) }),
            "eventTimeMs" => t.event_time_ms,
            "createdAt" => t.created_at_ms,
            "updatedAt" => t.modified_at_ms,
            "member" => member,
            "workspace" => workspace,
        })
    }

    fn committed(&self, c: CommitOutcome, status: &str) -> A<Json> {
        let object = c.objects.first().ok_or_else(missing)?;
        let item = self.object_json(object)?;
        Ok(obj! {
            "ok" => true,
            "result" => status,
            "id" => &object.display_id,
            "commitId" => &c.commit_display_id,
            "versionId" => c.versions.first().map(|v| v.display_id.clone()),
            "item" => item,
        })
    }


fn compat_object_archived(store: &MemoryStore, id: i64) -> A<bool> {
    let exists: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane1_object_archive_state')",
        [],
        |r| r.get(0),
    )?;
    if !exists {
        return Ok(false);
    }
    let archived: bool = store.core().query_row(
        "SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",
        [id],
        |r| r.get(0),
    )?;
    Ok(archived)
}

    fn scoped_live_objects(&self) -> A<Vec<ContentObject>> {
        self.gate()?;
        let ids: Vec<i64> = {
            let mut st = self.store.core().prepare(
                "SELECT object_internal_id FROM memory_layer_scope
                 WHERE ?3 OR (member = ?1 AND (workspace = ?2 OR workspace='')) OR member='shared' ORDER BY object_internal_id",
            )?;
            let rows = st.query_map(rusqlite::params![self.caller.member,self.caller.workspace,self.desktop_owner], |r| {
                r.get::<_, i64>(0)
            })?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        let mut out = Vec::new();
        for id in ids {
            if !self.object_in_scope(id)? && !self.shared_read(id)?{continue;}
            if !self.desktop_object_matches(id)?{continue;}
            if let Some(o) = self.store.get_object(id)? {
                if MemoryLayer::from_prefix(o.prefix).is_some()
                    && !o.deleted
                    && !o.forgotten
                    && o.body.is_some()
                    && !self.store.is_forgotten(id)?
                    && (self.desktop_owner&&self.desktop_include_archived || !Self::compat_object_archived(&self.store, id)?)
                {
                    out.push(o);
                }
            }
        }
        Ok(out)
    }

    fn scoped_transcripts(&self, query: &str) -> A<Vec<TranscriptEntry>> {
        let mut out = Vec::new();
        for t in self.store.search_transcripts(query)? {
            if t.forgotten || self.store.is_forgotten(t.internal_id)? {
                continue;
            }
            if !self.transcript_in_scope(t.internal_id)? || !self.desktop_tx_matches(t.internal_id)? {
                continue;
            }
            // 来源已删除或被新版本替代的原话不进入列表检索。
            if matches!(
                self.transcript_status(t.internal_id)?.as_deref(),
                Some("deleted" | "superseded")
            ) {
                continue;
            }
            out.push(t);
        }
        Ok(out)
    }

    fn page(&self, items: Vec<Json>, a: &Args<'_>) -> Json {
        let total = items.len();
        let page: Vec<Json> = items.into_iter().skip(a.offset()).take(a.limit()).collect();
        obj! {
            "ok" => true,
            "total" => total,
            "limit" => a.limit(),
            "offset" => a.offset(),
            "items" => page,
        }
    }

    fn objects_page(&self, objects: Vec<ContentObject>, a: &Args<'_>) -> A<Json> {
        let total = objects.len();
        let mut page = Vec::new();
        for o in objects.iter().skip(a.offset()).take(a.limit()) {
            page.push(self.object_json(o)?);
        }
        Ok(obj! {
            "ok" => true,
            "total" => total,
            "limit" => a.limit(),
            "offset" => a.offset(),
            "items" => page,
        })
    }

    fn permitted(&self, spec: &Spec) -> bool {
        if spec.op == "offline_map" {
            return self.caller.offline_mapping;
        }
        if spec.op == "forget" {
            return self.caller.write && self.caller.forget;
        }
        !spec.write || self.caller.write
    }

    fn execute(&mut self, spec: &Spec, input: Map) -> A<Json> {
        if self.desktop_owner && !matches!(spec.op,"graph"|"get"|"tx_get"|"list"|"history"|"lineage"|"edit"|"restore"|"episode_evidence"|"topic_events"|"tx_search"){
            return Err(forbidden("桌面入口不支持此操作"))
        }
        let m = normalize(spec, input)?;
        let a = Args(&m);
        if let Some(ws) = a.s("workspace") {
            if ws != self.caller.workspace {
                return Err(forbidden("workspace 与受信任调用者的工作区不一致"));
            }
        }
        if !self.permitted(spec) {
            return Err(forbidden("当前调用者没有此操作权限"));
        }
        if spec.op == "health" {
            let readable = self.store.ensure_content_reads_allowed().is_ok();
            return Ok(obj! {
                "ok" => readable,
                "adapter" => "console-memory-v2-compat",
                "idType" => "string",
                "contentReadable" => readable,
                "writable" => self.caller.write,
            });
        }
        self.gate()?;
        match spec.op {
            "graph" => graph::read(self),
            "get" => {
                if a.s("id").is_some() == a.s("title").is_some() {
                    return Err(bad("exactly one of id or title is required"));
                }
                if let Some(title) = a.s("title") {
                    if title.trim().is_empty() || title.len() > 320 || title.chars().count() > 80 || title.contains(['\r','\n']) {
                        return Err(bad("title must be an exact displayed nonempty title of at most 80 characters"));
                    }
                    let mut matches = self.scoped_live_objects()?.into_iter().filter(|o|
                        o.body.as_deref().and_then(Self::displayed_title).as_deref() == Some(title));
                    let o = matches.next().ok_or_else(missing)?;
                    if matches.next().is_some() {return Err(err(409,"ambiguous-title","Multiple active scoped records have this exact title; specify the display ID"));}
                    let mut item = self.object_json(&o)?;
                    item.set("ok",true);
                    item.set("requestedTitle",title);
                    return Ok(item);
                }
                let requested = a.req("id")?;
                if requested.starts_with("VR-"){let (o,v)=self.history_version(requested)?;let mut item=self.version_json(&v,&o)?;item.set("ok",true);item.set("requestedId",requested);return Ok(item);}
                let o = self.live_object(requested)?;
                let mut item = self.object_json(&o)?;
                item.set("ok", true);
                item.set("requestedId", requested);
                Ok(item)
            }
            "list" | "resident" | "episodic" | "events" | "find" => {
                let layer = match spec.op {
                    "resident" => Some(MemoryLayer::Permanent),
                    "episodic" => Some(MemoryLayer::Episodic),
                    "events" => Some(MemoryLayer::Event),
                    _ => match a.s("layer") {
                        None => None,
                        Some(l) => Some(
                            [
                                MemoryLayer::Permanent,
                                MemoryLayer::ShortTerm,
                                MemoryLayer::LongTerm,
                                MemoryLayer::Episodic,
                                MemoryLayer::Event,
                                MemoryLayer::Topic,
                            ]
                            .into_iter()
                            .find(|x| x.as_str() == l)
                            .ok_or_else(|| bad("未知的 layer"))?,
                        ),
                    },
                };
                let query = a.s("query").unwrap_or("");
                if spec.op == "find" && query.trim().is_empty() {
                    return Err(bad("query 必填"));
                }
                let include_cold = a.b("includeCold", true);
                let mut objects: Vec<ContentObject> = Vec::new();
                for o in self.scoped_live_objects()? {
                    if !layer.map_or(true, |l| MemoryLayer::from_prefix(o.prefix) == Some(l)) {
                        continue;
                    }
                    if !include_cold && o.prefix == Prefix::Lt
                        && self.store.long_term_temperature(o.internal_id)? != Some(crate::Temperature::Hot)
                    {
                        continue;
                    }
                    if query.is_empty() || o.body.as_deref().is_some_and(|b| b.contains(query)) {
                        objects.push(o);
                    }
                }
                let mut result = self.objects_page(objects, &a)?;
                if spec.op == "find" {
                    let hits = result.at("items").clone();
                    result.set("hits", hits);
                    result.set("query", query);
                }
                Ok(result)
            }
            "recall" | "scoped_recall" => {
                let query = a.s("query").unwrap_or("");
                if spec.op == "scoped_recall" && query.trim().is_empty() {
                    return Err(bad("query 必填"));
                }
                let hits = self.store.recall(&RecallQuery {
                    member: self.caller.member.clone(),
                    workspace: Some(self.caller.workspace.clone()),
                    text: Some(query.to_string()),
                    include_cold: a.b("includeCold", false),
                    limit: a.limit(),
                })?;
                let mut items = Vec::new();
                for h in hits {
                    if let Some(o) = self.store.get_object(h.internal_id)? {
                        if self.live(&o).is_ok() {
                            items.push(self.object_json(&o)?);
                        }
                    }
                }
                Ok(obj! {"ok" => true, "query" => query, "hits" => items.clone(), "items" => items})
            }
            "episode_evidence" => {
                let o = self.live_object(a.req("id")?)?;
                if o.prefix != Prefix::Ep {
                    return Err(bad("id 必须是 EP 情景记忆"));
                }
                let mut items = Vec::new();
                for (id, mode, origin) in self.store.episode_evidence(o.internal_id)? {
                    if !self.transcript_in_scope(id)? {
                        continue;
                    }
                    if let Some(t) = self.store.get_transcript(id)? {
                        if t.forgotten || self.store.is_forgotten(id)? {
                            continue;
                        }
                        items.push(obj! {
                            "id" => t.display_id,
                            "captureMode" => mode,
                            "origin" => origin,
                            "sourceStatus" => self.transcript_status(id)?,
                        });
                    }
                }
                Ok(obj! {"ok" => true, "id" => &o.display_id, "items" => items})
            }
            "topic_events" => {
                let o = self.live_object(a.req("id")?)?;
                if o.prefix != Prefix::Tp {
                    return Err(bad("id 必须是 TP 主题"));
                }
                let mut items = Vec::new();
                for id in self.store.topic_events(o.internal_id)? {
                    if !self.object_in_scope(id)? {
                        continue;
                    }
                    if let Some(e) = self.store.get_object(id)? {
                        if e.prefix == Prefix::Ev && self.live(&e).is_ok() {
                            items.push(self.object_json(&e)?);
                        }
                    }
                }
                Ok(obj! {"ok" => true, "id" => &o.display_id, "items" => items})
            }
            "write" | "remember" => {
                if a.has("body") == a.has("text") {
                    return Err(bad("body 与 text 必须且只能提供一个"));
                }
                let body = content(a.s("body").or_else(|| a.s("text")).unwrap_or(""))?;
                let prefix = Prefix::parse(a.s("prefix").unwrap_or("ST"))
                    .map_err(|_| bad("未知的 prefix"))?;
                let layer = MemoryLayer::from_prefix(prefix)
                    .ok_or_else(|| bad("prefix 必须是 PM、ST、LT、EP、EV 或 TP"))?;
                self.check_write(prefix)?;
                if a.b("dryRun", false) {
                    return Ok(obj! {
                        "ok" => true, "dryRun" => true, "mode" => "dry-run",
                        "action" => "create", "prefix" => prefix.as_str(),
                        "layer" => layer.as_str(), "id" => Json::Null,
                    });
                }
                let c = self.store.create_object_in_scope(
                    prefix,
                    &body,
                    &self.caller.member,
                    &self.caller.workspace,
                    &a.context(),
                )?;
                self.committed(c, "created")
            }
            "edit" => {
                let o = self.live_object(a.req("id")?)?;
                if !self.object_in_scope(o.internal_id)? {return Err(forbidden("shared memory requires explicit maintenance authorization"));}
                self.check_write(o.prefix)?;
                self.check_lock(&o, &a)?;
                let count = [a.has("body"), a.has("append"), a.has("replace")]
                    .iter()
                    .filter(|x| **x)
                    .count();
                if count != 1 {
                    return Err(bad("body、append、replace 必须且只能提供一个"));
                }
                let current = o.body.clone().unwrap_or_default();
                let next = if let Some(b) = a.s("body") {
                    content(b)?
                } else if let Some(app) = a.s("append") {
                    let app = content(app)?;
                    format!("{}\n\n{}\n", current.trim_end(), app.trim())
                } else {
                    let r = m.get("replace").ok_or_else(|| bad("replace 必填"))?;
                    let Json::Object(rm) = r else {
                        return Err(bad("replace 必须是对象"));
                    };
                    let (find, with) =
                        if rm.len() == 2 && rm.contains_key("find") && rm.contains_key("with") {
                            (rm.get("find"), rm.get("with"))
                        } else if rm.len() == 2 && rm.contains_key("old") && rm.contains_key("new")
                        {
                            (rm.get("old"), rm.get("new"))
                        } else {
                            return Err(bad("replace 必须是 {find, with} 或 {old, new}"));
                        };
                    let find = find
                        .and_then(Json::as_str)
                        .filter(|s| !s.is_empty())
                        .ok_or_else(|| bad("待替换片段必须是非空字符串"))?;
                    let with = with
                        .and_then(Json::as_str)
                        .ok_or_else(|| bad("替换内容必须是字符串"))?;
                    if !current.contains(find) {
                        return Err(bad("要替换的片段没找到"));
                    }
                    content(&current.replace(find, with))?
                };
                if next == current {
                    return Err(bad("内容未变化，未创建新版本"));
                }
                let c = self.store.update_body_if_revision(
                    o.internal_id,
                    a.i("expectedRevision").or(Some(o.content_revision)),
                    a.i("expectedVersion"),
                    &next,
                    &self.write_context(&a),
                )?;
                self.committed(c, "updated")
            }
            "remove" => {
                let o = self.resolve_object(a.req("id")?)?;
                if !self.object_in_scope(o.internal_id)? {return Err(forbidden("shared memory requires explicit maintenance authorization"));}
                self.check_write(o.prefix)?;
                if o.forgotten || self.store.is_forgotten(o.internal_id)? {
                    return Err(err(410, "forgotten", "内容已彻底遗忘"));
                }
                self.check_lock(&o, &a)?;
                self.store.delete_object_if_revision(
                    o.internal_id,
                    a.i("expectedRevision"),
                    a.i("expectedVersion"),
                )?;
                Ok(obj! {
                    "ok" => true, "id" => &o.display_id, "removed" => true,
                    "status" => "deleted", "permanentlyForgotten" => false,
                })
            }
            "forget" => {
                if !a.b("explicit", false) {
                    return Err(forbidden("彻底遗忘需要 explicit=true"));
                }
                let (id, p) = parse_id(m.get("id").ok_or_else(|| bad("id 必填"))?, "id")?;
                let auth = ForgetAuthorization {
                    explicit: true,
                    authorized_by: self.caller.member.clone(),
                };
                let display = if p == Prefix::Tx {
                    let t = self.resolve_transcript(&id)?;
                    self.store
                        .forget_transcript_permanently(t.internal_id, &auth)?;
                    t.display_id
                } else {
                    let o = self.resolve_object(&id)?;
                    if !self.object_in_scope(o.internal_id)? {return Err(forbidden("shared memory requires explicit maintenance authorization"));}
                self.check_write(o.prefix)?;
                    if o.forgotten || self.store.is_forgotten(o.internal_id)? {
                        return Err(err(410, "forgotten", "内容已彻底遗忘"));
                    }
                    self.store.forget_permanently(o.internal_id, &auth)?;
                    o.display_id
                };
                Ok(
                    obj! {"ok" => true, "id" => display, "status" => "forgotten", "permanentlyForgotten" => true},
                )
            }
            "heat" => {
                let o = self.live_object(a.req("id")?)?;
                if !self.object_in_scope(o.internal_id)? {return Err(forbidden("shared memory requires explicit maintenance authorization"));}
                self.check_write(o.prefix)?;
                let heat = m
                    .get("heat")
                    .and_then(Json::as_f64)
                    .ok_or_else(|| bad("heat 必填"))?;
                let max_heat = crate::recall_ext::RecallPolicy::default().max_heat;
                if !heat.is_finite() || heat < 0.0 || heat > max_heat {
                    return Err(bad("heat 必须是当前策略的有限非负热度比例"));
                }
                self.store.set_heat(o.internal_id, heat)?;
                let updated = self.live_object(&o.display_id)?;
                Ok(
                    obj! {"ok" => true, "id" => &updated.display_id, "item" => self.object_json(&updated)?},
                )
            }
            "promote" => {
                let o = self.live_object(a.req("id")?)?;
                if !self.object_in_scope(o.internal_id)? {return Err(forbidden("shared memory requires explicit maintenance authorization"));}
                self.check_write(o.prefix)?;
                self.check_lock(&o, &a)?;
                let target = Prefix::parse(a.req("prefix")?).map_err(|_| bad("未知的 prefix"))?;
                self.check_write(target)?;
                let allowed = matches!(
                    (o.prefix, target),
                    (Prefix::St, Prefix::Lt) | (Prefix::St, Prefix::Pm) | (Prefix::Lt, Prefix::Pm)
                );
                if !allowed {
                    return Err(bad("只支持 ST→LT、ST→PM、LT→PM"));
                }
                let new_id = self.store.promote(o.internal_id, target)?;
                let updated = self.live_object(&new_id)?;
                Ok(obj! {
                    "ok" => true, "id" => &new_id, "previousId" => &o.display_id,
                    "item" => self.object_json(&updated)?,
                })
            }
            "history" => {
                let o = self.history_object(a.req("id")?)?;

                let mut items = Vec::new();
                for v in self.store.list_versions(o.internal_id)? {
                    items.push(self.version_json(&v, &o)?);
                }
                let mut result = self.page(items, &a);
                result.set("id", &o.display_id);
                Ok(result)
            }
            "restore" => {
                let o = self.history_object(a.req("id")?)?;
                if !self.may_restore_history(&o)? {return Err(forbidden("historical restore requires exact owner and authorized write workspace"));}
                self.check_write(o.prefix)?;
                self.check_lock(&o, &a)?;
                let (hid, p) = parse_id(
                    m.get("historyId").ok_or_else(|| bad("historyId 必填"))?,
                    "historyId",
                )?;
                if p != Prefix::Vr {
                    return Err(bad("historyId 必须是 VR 版本号"));
                }
                let version = self
                    .store
                    .list_versions(o.internal_id)?
                    .into_iter()
                    .find(|v| v.display_id == hid)
                    .ok_or_else(missing)?;
                if version.body.is_some() && version.body == o.body {
                    return Err(bad("目标版本内容与当前内容相同，未创建新版本"));
                }
                let body=version.body.as_deref().ok_or_else(||forbidden("historical version body unavailable"))?;
                // Same restore semantics as the kernel helper (new version of
                // selected historical body), with atomic optimistic checks.
                let c=self.store.update_body_if_revision(o.internal_id,a.i("expectedRevision").or(Some(o.content_revision)),a.i("expectedVersion"),body,&self.write_context(&a))?;
                self.committed(c, "restored")
            }
            "lineage" => self.lineage(&a),
            "undo" => self.undo(&a),
            "export" => {
                let mut items = Vec::new();
                for o in self.scoped_live_objects()? {
                    let mut versions = Vec::new();
                    for v in self.store.list_versions(o.internal_id)? {
                        versions.push(self.version_json(&v, &o)?);
                    }
                    let mut item = self.object_json(&o)?;
                    item.set("versions", versions);
                    items.push(item);
                }
                let mut transcripts = Vec::new();
                for t in self.scoped_transcripts("")? {
                    transcripts.push(self.transcript_json(&t)?);
                }
                Ok(
                    obj! {"ok" => true, "format" => "console-memory-v2-compat", "items" => items, "transcripts" => transcripts},
                )
            }
            "tx_get" => {
                let t = self.resolve_transcript(a.req("id")?)?;
                let mut item = self.transcript_json(&t)?;
                item.set("ok", true);
                Ok(item)
            }
            "tx_search" => {
                let ts = self.scoped_transcripts(a.s("query").unwrap_or(""))?;
                let total = ts.len();
                let mut items = Vec::new();
                for t in ts.iter().skip(a.offset()).take(a.limit()) {
                    items.push(self.transcript_json(t)?);
                }
                Ok(obj! {
                    "ok" => true, "total" => total, "limit" => a.limit(),
                    "offset" => a.offset(), "items" => items.clone(), "hits" => items,
                })
            }
            "emotion" => {
                let mut items = Vec::new();
                for e in self.store.list_emotions(&self.caller.member)? {
                    let Some(id) = e.source_internal_id else {
                        continue;
                    };
                    if self.store.is_forgotten(id)? {
                        continue;
                    }
                    let source = if self.object_in_scope(id)? {
                        match self.store.get_object(id)? {
                            Some(o) if self.live(&o).is_ok() => Some(o.display_id),
                            _ => None,
                        }
                    } else if self.transcript_in_scope(id)? {
                        self.store
                            .get_transcript(id)?
                            .filter(|t| !t.forgotten)
                            .map(|t| t.display_id)
                    } else {
                        None
                    };
                    if let Some(source) = source {
                        items.push(obj! {
                            "member" => e.member, "label" => e.label, "intensity" => e.intensity,
                            "sourceId" => source, "recordedAt" => e.recorded_at_ms,
                        });
                    }
                }
                Ok(obj! {"ok" => true, "items" => items})
            }
            "offline_map" => {
                let mapping = self
                    .store
                    .lookup_offline_id_map(
                        a.req("sourceDb")?,
                        a.req("itemType")?,
                        &self.caller.member,
                        &self.caller.workspace,
                        a.req("oldId")?,
                    )?
                    .ok_or_else(missing)?;
                let id = mapping.new_internal_id;
                let display = if self.object_in_scope(id)? {
                    let o = self.store.get_object(id)?.ok_or_else(missing)?;
                    if o.forgotten || self.store.is_forgotten(id)? {
                        return Err(err(410, "forgotten", "内容已彻底遗忘"));
                    }
                    o.display_id
                } else if self.transcript_in_scope(id)? {
                    self.transcript(id)?.display_id
                } else {
                    return Err(missing());
                };
                Ok(obj! {"ok" => true, "oldId" => mapping.old_id, "id" => display})
            }
            _ => Err(bad("未知操作")),
        }
    }

    fn undo(&mut self, a: &Args<'_>) -> A<Json> {
        let (id, p) = parse_id(
            a.0.get("commitId").ok_or_else(|| bad("commitId 必填"))?,
            "commitId",
        )?;
        if p != Prefix::Cm {
            return Err(bad("commitId 必须是 CM 提交号"));
        }
        let commit: i64 = self
            .store
            .core()
            .query_row(
                "SELECT internal_id FROM commits WHERE display_id = ?1",
                [&id],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(missing)?;
        let ids: Vec<i64> = {
            let mut st = self.store.core().prepare(
                "SELECT DISTINCT object_internal_id FROM commit_items WHERE commit_internal_id = ?1 ORDER BY object_internal_id",
            )?;
            let rows = st.query_map([commit], |r| r.get::<_, i64>(0))?;
            rows.collect::<std::result::Result<Vec<_>, _>>()?
        };
        if ids.is_empty() {
            return Err(missing());
        }
        let mut objects = Vec::new();
        for oid in &ids {
            if !self.object_in_scope(*oid)? {
                return Err(missing());
            }
            let o = self.store.get_object(*oid)?.ok_or_else(missing)?;
            if MemoryLayer::from_prefix(o.prefix).is_none() {
                return Err(missing());
            }
            objects.push(o);
        }
        for o in &objects {
            if !o.forgotten && !self.store.is_forgotten(o.internal_id)? {
                if !self.object_in_scope(o.internal_id)? {return Err(forbidden("shared memory requires explicit maintenance authorization"));}
                self.check_write(o.prefix)?;
            }
        }
        let display = |internal: i64| -> Json {
            objects
                .iter()
                .find(|o| o.internal_id == internal)
                .map(|o| Json::from(&o.display_id))
                .unwrap_or(Json::Null)
        };
        match self.store.undo_commit(commit)? {
            crate::UndoOutcome::Undone {
                skipped_forgotten, ..
            } => Ok(obj! {
                "ok" => true, "commitId" => &id, "result" => "undone",
                "skippedForgotten" => skipped_forgotten.into_iter().map(display).collect::<Vec<_>>(),
            }),
            crate::UndoOutcome::AlreadyUndone { .. } => Ok(obj! {
                "ok" => true, "commitId" => &id, "result" => "already-undone",
            }),
            crate::UndoOutcome::Conflict { conflicts, .. } => {
                let mut e = err(409, "undo-conflict", "该提交之后内容又有改动，未撤销");
                e.details = Some(obj! {
                    "commitId" => &id,
                    "conflicts" => conflicts.into_iter().map(|c| obj! {
                        "id" => display(c.object_internal_id),
                        "reason" => c.reason,
                    }).collect::<Vec<_>>(),
                });
                Err(e)
            }
        }
    }

    /// 前端卡片数据：所有 id 均为字符串，前端不得转换为数字。
    pub fn frontend_card(&mut self, id: &str) -> A<Json> {
        let spec = get_spec("get").ok_or_else(|| bad("未知操作"))?;
        let mut m = Map::new();
        m.insert("id".into(), Json::from(id));
        self.execute(spec, m)
    }

    pub fn handle_http(&mut self, req: HttpRequest<'_>) -> HttpResponse {
        match self.http(req) {
            Ok(r) => r,
            Err(e) => HttpResponse::json(e.status, e.to_json()),
        }
    }

    fn http(&mut self, req: HttpRequest<'_>) -> A<HttpResponse> {
        if req.body.len() > json::MAX_REQUEST_BYTES || req.target.len() > 16_384 {
            return Err(err(413, "too-large", "请求过大"));
        }
        if req.target.contains('#') {
            return Err(bad("请求目标不能包含片段"));
        }
        let (raw_path, query) = req.target.split_once('?').unwrap_or((req.target, ""));
        let path = raw_path
            .strip_prefix("/v2")
            .filter(|p| p.starts_with('/'))
            .unwrap_or(raw_path);
        let method = req.method.to_ascii_uppercase();

        if self.desktop_owner && (path=="/mcp" || path.starts_with("/mcp/")){return Err(forbidden("桌面入口不接受 MCP"))}
        if path == "/mcp" {
            if method != POST {
                return Ok(method_not_allowed(POST));
            }
            return Ok(match self.handle_mcp(req.body) {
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

        let mut matched = None;
        let mut path_id = None;
        for (methods, route, op) in HTTP_ROUTES {
            if *route == path {
                matched = Some((*methods, *op));
                break;
            }
            if route.starts_with("/items/:id/") {
                let parts: Vec<&str> = path.split('/').collect();
                let pattern: Vec<&str> = route.split('/').collect();
                if parts.len() == pattern.len()
                    && parts
                        .iter()
                        .zip(pattern.iter())
                        .enumerate()
                        .all(|(i, (a, b))| i == 2 || a == b)
                    && !parts[2].is_empty()
                {
                    path_id = Some(decode(parts[2], false)?);
                    matched = Some((*methods, *op));
                    break;
                }
            }
        }
        let (methods, op) = matched.ok_or_else(|| {
            err(
                404,
                "unsupported-route",
                "适配器不支持此路由，不会转发给旧服务",
            )
        })?;
        if !methods.split(", ").any(|m| m == method) {
            return Ok(method_not_allowed(methods));
        }
        if self.desktop_owner && op=="list"{self.desktop_include_archived=true;}
        let spec = get_spec(op).ok_or_else(|| bad("未知操作"))?;
        let mut input = Map::new();
        if let Some(id) = path_id {
            input.insert("id".into(), Json::String(id));
        }
        if !query.is_empty() {
            for pair in query.split('&') {
                if pair.is_empty() {
                    continue;
                }
                let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
                let k = decode(k, true)?;
                let v = decode(v, true)?;
                if self.desktop_owner && matches!(op,"list"|"tx_search"){
                    if k=="member"||k=="workspace"{
                        let slot=if k=="member"{&mut self.desktop_member}else{&mut self.desktop_workspace};
                        if slot.is_some(){return Err(bad("duplicate desktop filter"))}
                        if v.len()>1024||v.chars().any(char::is_control){return Err(bad("invalid desktop filter"))}
                        if !v.is_empty(){*slot=Some(v);}
                        continue
                    }
                    if k=="includeArchived"&&op=="list"{self.desktop_include_archived=match v.as_str(){"true"=>true,"false"=>false,_=>return Err(bad("invalid includeArchived"))};continue}
                }
                if input.contains_key(&k) {
                    return Err(bad(format!("重复参数：{k}")));
                }
                let value = query_value(spec, &k, v)?;
                input.insert(k, value);
            }
        }
        if method == GET {
            if !req.body.trim().is_empty() {
                return Err(bad("GET 请求不接受正文"));
            }
        } else if !req.body.trim().is_empty() {
            let body = json::parse(req.body).map_err(|e| err(400, "bad-json", e))?;
            let Json::Object(body) = body else {
                return Err(bad("JSON 正文必须是对象"));
            };
            for (k, v) in body {
                if input.insert(k.clone(), v).is_some() {
                    return Err(bad(format!("重复参数：{k}")));
                }
            }
        }
        let result = self.execute(spec, input)?;
        let status = if op == "health" && result.at("ok") == &Json::Bool(false) {
            503
        } else {
            200
        };
        Ok(HttpResponse::json(status, result))
    }

    fn tool_spec(name: &str) -> Option<&'static Spec> {
        SPECS.iter().find(|s| !s.tool.is_empty() && s.tool == name)
    }

    /// MCP JSON-RPC。通知不执行写入，也不返回响应。
    pub fn handle_mcp(&mut self, input: &str) -> Option<String> {
        if input.len() > json::MAX_REQUEST_BYTES {
            return Some(rpc_err(Json::Null, -32600, "request too large").to_string());
        }
        let req = match json::parse(input) {
            Ok(v) => v,
            Err(e) => return Some(rpc_err(Json::Null, -32700, &e).to_string()),
        };
        let Json::Object(m) = &req else {
            return Some(rpc_err(Json::Null, -32600, "invalid request").to_string());
        };
        let id = match m.get("id") {
            Some(v @ (Json::String(_) | Json::Number(_))) => Some(v.clone()),
            Some(_) => return Some(rpc_err(Json::Null, -32600, "invalid id").to_string()),
            None => None,
        };
        let method = match (
            m.get("jsonrpc").and_then(Json::as_str),
            m.get("method").and_then(Json::as_str),
        ) {
            (Some("2.0"), Some(method)) => method,
            _ => {
                return Some(
                    rpc_err(id.unwrap_or(Json::Null), -32600, "invalid request").to_string(),
                )
            }
        };
        let id = id?;
        let empty = Map::new();
        let params = match m.get("params") {
            None => &empty,
            Some(Json::Object(p)) => p,
            Some(_) => return Some(rpc_err(id, -32602, "params must be an object").to_string()),
        };
        let response = match method {
            "initialize" => rpc_ok(
                id,
                obj! {
                    "protocolVersion" => "2024-11-05",
                    "capabilities" => obj! {"tools" => obj! {"listChanged" => false}},
                    "serverInfo" => obj! {
                        "name" => "unified-console-memory-v2-compat",
                        "version" => env!("CARGO_PKG_VERSION"),
                    },
                },
            ),
            "ping" => rpc_ok(id, Json::Object(Map::new())),
            "tools/list" => {
                if params.contains_key("cursor") {
                    rpc_err(id, -32602, "pagination cursor is not supported")
                } else {
                    rpc_ok(id, obj! {"tools" => self.tools()})
                }
            }
            "tools/call" => {
                if params
                    .keys()
                    .any(|k| k != "name" && k != "arguments" && k != "_meta")
                {
                    return Some(
                        rpc_err(id, -32602, "unsupported tools/call parameter").to_string(),
                    );
                }
                let Some(name) = params.get("name").and_then(Json::as_str) else {
                    return Some(rpc_err(id, -32602, "tool name is required").to_string());
                };
                let args = match arguments(params.get("arguments")) {
                    Ok(a) => a,
                    Err(e) => return Some(rpc_err(id, -32602, &e.message).to_string()),
                };
                let (name, args) = if name == "memory_call" {
                    if args.keys().any(|k| k != "tool" && k != "args") {
                        return Some(
                            rpc_err(id, -32602, "memory_call accepts tool and args").to_string(),
                        );
                    }
                    let Some(tool) = args.get("tool").and_then(Json::as_str) else {
                        return Some(rpc_err(id, -32602, "memory_call requires tool").to_string());
                    };
                    let inner = match arguments(args.get("args")) {
                        Ok(a) => a,
                        Err(e) => return Some(rpc_err(id, -32602, &e.message).to_string()),
                    };
                    (tool.to_string(), inner)
                } else {
                    (name.to_string(), args)
                };
                let Some(spec) = Self::tool_spec(&name) else {
                    return Some(rpc_err(id, -32602, "unknown tool").to_string());
                };
                let (payload, failed) = match self.execute(spec, args) {
                    Ok(v) => (v, false),
                    Err(e) => (e.to_json(), true),
                };
                let text = payload.to_string();
                rpc_ok(
                    id,
                    obj! {
                        "content" => vec![obj! {"type" => "text", "text" => text}],
                        "structuredContent" => payload,
                        "isError" => failed,
                    },
                )
            }
            _ => rpc_err(id, -32601, "method not found"),
        };
        Some(response.to_string())
    }

    fn tools(&self) -> Vec<Json> {
        let mut tools = Vec::new();
        for s in SPECS
            .iter()
            .filter(|s| !s.tool.is_empty() && self.permitted(s))
        {
            let mut props = Map::new();
            for (name, kind) in s.params {
                props.insert((*name).to_string(), kind.schema());
            }
            props.insert("workspace".into(), Str.schema());
            let mut input_schema = obj! {
                "type" => "object",
                "properties" => Json::Object(props),
                "required" => s.required.iter().map(|r| Json::from(*r)).collect::<Vec<_>>(),
                "additionalProperties" => false,
            };
            if s.op == "get" {
                input_schema.set("oneOf", vec![obj! {"required" => vec![Json::from("id")]}, obj! {"required" => vec![Json::from("title")]}]);
            }
            tools.push(obj! {
                "name" => s.tool,
                "description" => s.desc,
                "inputSchema" => input_schema,
                "annotations" => obj! {"readOnlyHint" => !s.write},
            });
        }
        tools.push(obj! {
            "name" => "memory_call",
            "description" => "调用本适配器的一个记忆工具；不支持嵌套",
            "inputSchema" => obj! {
                "type" => "object",
                "properties" => obj! {
                    "tool" => obj! {"type" => "string"},
                    "args" => obj! {"type" => "object"},
                },
                "required" => vec![Json::from("tool")],
                "additionalProperties" => false,
            },
        });
        tools
    }
}

fn arguments(v: Option<&Json>) -> A<Map> {
    match v {
        None => Ok(Map::new()),
        Some(Json::Object(m)) => Ok(m.clone()),
        Some(_) => Err(bad("arguments must be an object")),
    }
}

fn method_not_allowed(allow: &'static str) -> HttpResponse {
    let mut r = HttpResponse::json(
        405,
        obj! {
            "ok" => false, "code" => "method-not-allowed", "error" => "不支持的 HTTP 方法",
        },
    );
    r.allow = Some(allow);
    r
}





#[path = "compat_graph.rs"]
mod graph;
/// Only for the independently authenticated desktop HTTP dispatcher.
pub fn desktop_request(store:&mut MemoryStore,request:HttpRequest<'_>)->HttpResponse{
    let caller=CompatCaller::read_only("desktop-owner","desktop").unwrap().with_write().with_permanent_write();
    let mut adapter=CompatAdapter{store,caller,desktop_owner:true,desktop_member:None,desktop_workspace:None,desktop_include_archived:false};
    if request.method=="GET" && request.target=="/graph"{
        return match graph::desktop_graph(&adapter){
            Ok(data)=>HttpResponse::json(200,data),Err(e)=>HttpResponse::json(e.status,e.to_json())
        }
    }
    adapter.handle_http(request)
}
