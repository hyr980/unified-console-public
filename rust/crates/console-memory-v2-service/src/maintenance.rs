// SPDX-License-Identifier: GPL-3.0-only
//! Isolated HTTP/MCP boundary for R2 maintenance, workspaces and handovers.
//! Identity and dedicated maintainer credentials come only from trusted startup configuration.
use super::ServiceConfig;
use console_memory_v2::compat::{json as cjson, HttpResponse};
use console_memory_v2::lane2_auto_handover as ho;
use console_memory_v2::lane2_maint as mt;
use console_memory_v2::lane2_service_support as sp;
use console_memory_v2::lane2_workspace_chain as wc;
use console_memory_v2::phase4 as p4;
use console_memory_v2::{
    ForgetAuthorization, MemoryError, MemoryLayer, MemoryStore, Prefix, UndoOutcome,
};
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock, Weak};

#[derive(Debug)]
pub struct ApiError {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
}
type R<T> = Result<T, ApiError>;

fn error(status: u16, code: &'static str, message: impl Into<String>) -> ApiError {
    ApiError {
        status,
        code,
        message: message.into(),
    }
}
fn bad(message: impl Into<String>) -> ApiError {
    error(400, "bad-args", message)
}
fn denied(message: impl Into<String>) -> ApiError {
    error(403, "forbidden", message)
}
fn missing() -> ApiError {
    error(404, "not-found", "条目不存在或当前调用者无权访问")
}
fn conflict(message: impl Into<String>) -> ApiError {
    error(409, "conflict", message)
}

impl From<MemoryError> for ApiError {
    fn from(e: MemoryError) -> Self {
        match e {
            MemoryError::InvalidArgument(_) => bad("请求不符合存储内核的参数或状态约束"),
            MemoryError::NotFound(_) => missing(),
            MemoryError::Forbidden(_) => denied("存储内核拒绝此操作"),
            MemoryError::Conflict(_) => conflict("与当前存储状态冲突"),
            MemoryError::ContentReadBlocked(_) => error(
                503,
                "content-read-blocked",
                "无法验证遗忘记录，已封锁内容读取",
            ),
            MemoryError::AllocatorUnsafe(_) => error(
                503,
                "allocator-unsafe",
                "无法保证编号或墓碑安全，已停止操作",
            ),
            MemoryError::Io(_) | MemoryError::Sqlite(_) => error(500, "internal", "存储内部错误"),
        }
    }
}
impl ApiError {
    fn value(&self) -> Value {
        json!({"ok": false, "code": self.code, "error": self.message})
    }
}

/// Trusted per-process configuration. None of these fields can be set by a request body.
#[derive(Debug, Clone, Default)]
pub struct MaintenanceContext {
    pub member: String,
    pub write: bool,
    pub permanent: bool,
    pub forget: bool,
    pub maintainer_grant: Option<String>,
    pub maintainer_session: Option<String>,
    pub host: Option<String>,
    pub session_id: Option<String>,
    pub room_id: Option<String>,
    pub policy: mt::MaintenancePolicy,
    bound_member: Option<String>,
    // Manual UI actions are bound to one trusted caller workspace. A body cannot
    // change it, and an HTTP workspace override cannot broaden the startup grant.
    manual_workspace: Option<String>,
    dedicated_profile: bool,
    pub(crate) selectors: Option<Vec<String>>,
}

pub const CLI_USAGE: &str = "[--maintainer-grant <id> --maintainer-session <id>] [--workspace-host <host>] [--workspace-session <id>] [--workspace-room <id>] [--maintenance-policy <json>]";

impl MaintenanceContext {
    pub fn for_member(member: &str) -> Self {
        Self {
            member: member.to_string(),
            bound_member: Some(member.to_string()),
            ..Self::default()
        }
    }

    pub fn with_permissions(mut self, write: bool, permanent: bool, forget: bool) -> Self {
        self.write = write;
        self.permanent = permanent;
        self.forget = forget;
        self
    }

    /// Consumes a maintenance-specific command-line option.
    pub fn parse_cli<I: Iterator<Item = String>>(
        &mut self,
        arg: &str,
        args: &mut I,
    ) -> Result<bool, String> {
        let mut value = || -> Result<String, String> {
            match args.next() {
                Some(v) if !v.trim().is_empty() => Ok(v.trim().to_string()),
                _ => Err(format!("{arg} requires a non-empty value")),
            }
        };
        match arg {
            "--maintainer-grant" => self.maintainer_grant = Some(value()?),
            "--maintainer-session" => self.maintainer_session = Some(value()?),
            "--workspace-host" => self.host = Some(value()?),
            "--workspace-session" => self.session_id = Some(value()?),
            "--workspace-room" => self.room_id = Some(value()?),
            "--maintenance-policy" => {
                let raw = value()?;
                self.policy = parse_policy(&raw)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }

    pub fn finish(
        mut self,
        member: &str,
        write: bool,
        permanent: bool,
        forget: bool,
    ) -> Result<Self, String> {
        if self.maintainer_grant.is_some() != self.maintainer_session.is_some() {
            return Err(
                "--maintainer-grant and --maintainer-session must be supplied together".into(),
            );
        }
        if (self.session_id.is_some() || self.room_id.is_some()) && self.host.is_none() {
            return Err("--workspace-session and --workspace-room require --workspace-host".into());
        }
        self.member = member.to_string();
        self.bound_member = Some(member.to_string());
        Ok(self.with_permissions(write, permanent, forget))
    }

    pub fn from_caller(caller: &console_memory_v2::compat::CompatCaller) -> Self {
        let (member, write, permanent, forget) = caller.service_scope();
        Self::for_member(member).with_permissions(write, permanent, forget)
            .with_workspace(caller.trusted_identity().1)
    }

    pub fn with_workspace(mut self, workspace:&str)->Self {
        self.manual_workspace=Some(workspace.to_string());
        self
    }

    pub fn with_member(&self, member: &str) -> Self {
        let mut c = self.clone();
        c.dedicated_profile=false;
        c.member = member.to_string();
        if self.bound_member.as_deref() != Some(member) {
            c.maintainer_grant = None;
            c.maintainer_session = None;
            c.host = None;
            c.session_id = None;
            c.room_id = None;
        }
        c
    }

    fn credentials(&self) -> R<mt::MaintainerCredentials> {
        match (&self.maintainer_grant, &self.maintainer_session) {
            (Some(g), Some(s)) if self.bound_member.as_deref() == Some(self.member.as_str()) => {
                Ok(mt::MaintainerCredentials {
                    grant_id: g.clone(),
                    member: self.member.clone(),
                    session_id: s.clone(),
                })
            }
            _ => Err(denied("当前服务未配置专门维护者授权")),
        }
    }

    fn has_maintainer(&self) -> bool {
        self.credentials().is_ok()
    }
}

fn policy_fields(p: &mt::MaintenancePolicy) -> Vec<(&'static str, i64)> {
    vec![
        ("poll_interval_ms", p.poll_interval_ms),
        ("lease_ttl_ms", p.lease_ttl_ms),
        ("extract_min_entries", p.extract_min_entries as i64),
        ("extract_min_sessions", p.extract_min_sessions as i64),
        ("extract_max_age_ms", p.extract_max_age_ms),
        (
            "extract_batch_max_entries",
            p.extract_batch_max_entries as i64,
        ),
        ("extract_batch_max_chars", p.extract_batch_max_chars as i64),
        ("draft_fallback_min_age_ms", p.draft_fallback_min_age_ms),
        (
            "draft_fallback_batch_max_entries",
            p.draft_fallback_batch_max_entries as i64,
        ),
        (
            "consolidate_min_candidates",
            p.consolidate_min_candidates as i64,
        ),
        ("consolidate_max_age_ms", p.consolidate_max_age_ms),
        (
            "consolidate_batch_max_entries",
            p.consolidate_batch_max_entries as i64,
        ),
        ("review_min_new_items", p.review_min_new_items as i64),
        ("review_max_age_ms", p.review_max_age_ms),
        (
            "review_batch_max_entries",
            p.review_batch_max_entries as i64,
        ),
    ]
}

fn parse_policy(raw: &str) -> Result<mt::MaintenancePolicy, String> {
    let v = parse_value(raw).map_err(|e| e.message)?;
    let m = v
        .as_object()
        .ok_or("maintenance policy must be a JSON object")?;
    let mut p = mt::MaintenancePolicy::default();
    for (k, v) in m {
        let n = v
            .as_i64()
            .filter(|n| *n > 0 && *n <= 365 * mt::DAY_MS)
            .ok_or_else(|| format!("invalid maintenance policy value: {k}"))?;
        let u = n as usize;
        match k.as_str() {
            "poll_interval_ms" => p.poll_interval_ms = n,
            "lease_ttl_ms" => p.lease_ttl_ms = n,
            "extract_min_entries" => p.extract_min_entries = u,
            "extract_min_sessions" => p.extract_min_sessions = u,
            "extract_max_age_ms" => p.extract_max_age_ms = n,
            "extract_batch_max_entries" => p.extract_batch_max_entries = u,
            "extract_batch_max_chars" => p.extract_batch_max_chars = u,
            "draft_fallback_min_age_ms" => p.draft_fallback_min_age_ms = n,
            "draft_fallback_batch_max_entries" => p.draft_fallback_batch_max_entries = u,
            "consolidate_min_candidates" => p.consolidate_min_candidates = u,
            "consolidate_max_age_ms" => p.consolidate_max_age_ms = n,
            "consolidate_batch_max_entries" => p.consolidate_batch_max_entries = u,
            "review_min_new_items" => p.review_min_new_items = u,
            "review_max_age_ms" => p.review_max_age_ms = n,
            "review_batch_max_entries" => p.review_batch_max_entries = u,
            _ => return Err(format!("unknown maintenance policy field: {k}")),
        }
    }
    Ok(p)
}

// Keep existing public service structs unchanged. Weak references prevent address reuse.
type Registry = Mutex<Vec<(Weak<ServiceConfig>, MaintenanceContext)>>;
fn registry() -> &'static Registry {
    static REGISTRY: OnceLock<Registry> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

pub fn attach(config: &Arc<ServiceConfig>, context: MaintenanceContext) -> Result<(), String> {
    let mut reg = registry()
        .lock()
        .map_err(|_| "maintenance context registry poisoned".to_string())?;
    reg.retain(|(w, _)| w.strong_count() > 0 && !std::ptr::eq(w.as_ptr(), Arc::as_ptr(config)));
    reg.push((Arc::downgrade(config), context.with_workspace(&config.caller_policy.workspace)));
    Ok(())
}

pub(crate) fn context_for(
    config: &Arc<ServiceConfig>,
    member_override: Option<&str>,
    workspace_override: Option<&str>,
) -> MaintenanceContext {
    let base = registry()
        .lock()
        .ok()
        .and_then(|reg| {
            reg.iter()
                .find(|(w, _)| std::ptr::eq(w.as_ptr(), Arc::as_ptr(config)))
                .map(|(_, c)| c.clone())
        })
        .unwrap_or_else(|| {
            let p = &config.caller_policy;
            MaintenanceContext::for_member(&p.member).with_permissions(
                p.allow_write,
                p.allow_permanent,
                p.allow_forget,
            ).with_workspace(&p.workspace)
        });
    let mut c=base.with_member(member_override.unwrap_or(&config.caller_policy.member));
    if let Some(w)=workspace_override {
        if w!=config.caller_policy.workspace {c.manual_workspace=None;}
    }
    c
}

fn parse_value(input: &str) -> R<Value> {
    if input.len() > cjson::MAX_REQUEST_BYTES {
        return Err(error(413, "too-large", "请求过大"));
    }
    let parsed = cjson::parse(input).map_err(|e| error(400, "bad-json", e))?;
    serde_json::from_str(&parsed.to_string()).map_err(|e| error(400, "bad-json", e.to_string()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Read,
    Write,
    MaintainerRead,
    MaintainerWrite,
}

#[derive(Clone, Copy)]
enum T {
    S,
    I,
    B,
    N,
    A,
}
use T::*;

struct Spec {
    name: &'static str,
    access: Access,
    desc: &'static str,
    required: &'static [&'static str],
    fields: &'static [(&'static str, T)],
}

macro_rules! s {
    ($name:literal, $access:ident, $desc:literal, [$($r:literal),*], [$($f:literal : $t:ident),*]) => {
        Spec { name: $name, access: Access::$access, desc: $desc, required: &[$($r),*], fields: &[$(($f, $t)),*] }
    };
}

const SPECS: &[Spec] = &[
    s!("workspace_create", Write, "按绝对路径登记工作区", ["absPath","name"], ["absPath":S,"name":S]),
    s!("workspace_list", Read, "列出当前成员所属工作区", [], []),
    s!("workspace_get", Read, "读取当前成员可访问的工作区", ["workspaceId"], ["workspaceId":S]),
    s!("workspace_resolve", Read, "按显式路径、会话、定向房间、成员默认顺序解析工作区", [], ["absPath":S,"globalOnly":B]),
    s!("workspace_rename", Write, "按修订号修改工作区显示名", ["workspaceId","name","expectedRevision"], ["workspaceId":S,"name":S,"expectedRevision":I]),
    s!("workspace_relocate", Write, "显式搬迁工作区并保留身份", ["workspaceId","newAbsPath"], ["workspaceId":S,"newAbsPath":S]),
    s!("workspace_copy", Write, "复制为新工作区", ["workspaceId","newAbsPath","name"], ["workspaceId":S,"newAbsPath":S,"name":S]),
    s!("workspace_add_member", Write, "工作区所有者添加成员", ["workspaceId","member"], ["workspaceId":S,"member":S]),
    s!("workspace_remove_member", Write, "工作区所有者移除成员", ["workspaceId","member"], ["workspaceId":S,"member":S]),
    s!("workspace_archive", Write, "归档或取消归档工作区", ["workspaceId","archived"], ["workspaceId":S,"archived":B]),
    s!("workspace_select", Write, "设置当前成员的默认工作区", ["workspaceId"], ["workspaceId":S]),
    s!("workspace_clear", Write, "清除当前成员的默认工作区", [], []),
    s!("workspace_memory_create", Write, "在工作区创建当前成员的记忆", ["workspaceId","prefix","body"], ["workspaceId":S,"prefix":S,"body":S]),
    s!("workspace_memory_bind", Write, "将本人未分配工作区的记忆绑定到工作区", ["workspaceId","id","expectedRevision"], ["workspaceId":S,"id":S,"expectedRevision":I]),
    s!("memory_maintain", Write, "维护本人工作区记忆", ["workspaceId","id","expectedRevision","action"], ["workspaceId":S,"id":S,"expectedRevision":I,"action":S,"body":S,"versionId":S,"heat":N,"prefix":S,"commitId":S,"explicit":B]),
    s!("handover_publish", Write, "发布工作区工作交接", ["workspace","body"], ["workspace":S,"body":S,"memoryIds":A]),
    s!("handover_read", Read, "读取最新有效工作交接全文；默认本人和当前工作区", [], ["agent":S,"workspace":S]),
    s!("handover_list", Read, "列出工作区工作交接", ["workspaceId"], ["workspaceId":S]),
    s!("handover_update", Write, "作者按修订号更新工作交接", ["id","body","expectedRevision"], ["id":S,"body":S,"expectedRevision":I]),
    s!("handover_auto_begin", Write, "固定交接编号与版本并准备换会话正文", ["transitionId","purpose","workspace","id","capabilities"], ["transitionId":S,"purpose":S,"workspace":S,"id":S,"versionNo":I,"capabilities":N]),
    s!("handover_auto_dispatch", Write, "记录已向新会话投递，不改绑", ["transitionId","newSessionId"], ["transitionId":S,"newSessionId":S]),
    s!("handover_auto_confirm", Write, "确认新会话接收后换绑", ["transitionId","newSessionId","id","versionNo","protocolTag","sourceIdentity"], ["transitionId":S,"newSessionId":S,"id":S,"versionNo":I,"protocolTag":S,"sourceIdentity":S]),
    s!("handover_auto_fail", Write, "记录换会话失败并保留旧绑定", ["transitionId","reason"], ["transitionId":S,"reason":S]),
    s!("handover_auto_get", Read, "读取当前成员的换会话记录", ["transitionId"], ["transitionId":S]),
    s!("handover_auto_list", Read, "列出当前成员的换会话记录", [], ["purpose":S]),
    s!("handover_session_get", Read, "读取当前成员的宿主会话绑定", ["purpose"], ["purpose":S]),
    s!(
        "maintenance_poll",
        Read,
        "每小时检查维护待办，有活且已授权才领取",
        [],
        []
    ),
    s!("maintenance_pending_semantic_st", MaintainerRead, "List explicit imported ST semantic-review backlog (not auto digest).", [], ["offset":I,"limit":I,"member":S]),
    s!("maintenance_task_candidates", MaintainerRead, "读取当前授权工作区真实待办候选及版本", ["kind"], ["kind":S]),
    s!("maintenance_task_create", MaintainerWrite, "显式登记短期整合或长期复核任务的版本固定候选", ["kind","candidates"], ["kind":S,"candidates":A,"requestId":S]),
    s!("maintenance_inspect", MaintainerRead, "查看授权范围内的维护待办", ["taskKind"], ["taskKind":S]),
    s!(
        "maintenance_lease_acquire",
        MaintainerWrite,
        "申请维护租约",
        [],
        []
    ),
    s!("maintenance_lease_renew", MaintainerWrite, "续期当前维护者的租约", ["leaseId","fencingToken"], ["leaseId":S,"fencingToken":I]),
    s!("maintenance_lease_release", MaintainerWrite, "释放当前维护者的租约", ["leaseId","fencingToken"], ["leaseId":S,"fencingToken":I]),
    s!("maintenance_plan", MaintainerRead, "持有租约时生成维护批次", ["leaseId","fencingToken","member","workspace","taskKind"], ["leaseId":S,"fencingToken":I,"member":S,"workspace":S,"taskKind":S]),
    s!("maintenance_commit", MaintainerWrite, "提交带来源的维护成果。提取、草稿转正和整合必须提供 outputs。", ["batchId","leaseId","fencingToken","member","workspace","taskKind","decisionKind","reason","evidenceRefs","items"], ["batchId":S,"leaseId":S,"fencingToken":I,"member":S,"workspace":S,"taskKind":S,"decisionKind":S,"reason":S,"evidenceRefs":A,"items":A,"outputs":A]),
    s!("maintenance_conflicts_list", MaintainerRead, "List unresolved conflict holds in an authorized bucket", ["member","workspace","taskKind"], ["member":S,"workspace":S,"taskKind":S]),
    s!("maintenance_conflict_resume", MaintainerWrite, "Resume named held work after explicit resolution; requires evidence and active lease", ["batchId","leaseId","fencingToken","member","workspace","taskKind","reason","evidenceRefs"], ["batchId":S,"leaseId":S,"fencingToken":I,"member":S,"workspace":S,"taskKind":S,"reason":S,"evidenceRefs":A]),
    s!("maintenance_register_memory", MaintainerWrite, "将记忆登记到维护队列", ["id","consolidationEligible"], ["id":S,"consolidationEligible":B,"evidenceRef":S]),
    s!("maintenance_review_state", MaintainerRead, "读取记忆的独立复核状态", ["id"], ["id":S]),
    s!("maintenance_bind_transcript", MaintainerWrite, "将记忆引用绑定到当前原话版本", ["id","transcriptId"], ["id":S,"transcriptId":S]),
    s!(
        "maintenance_detect_stale",
        MaintainerWrite,
        "检查原话版本变化并标记待复核",
        [],
        []
    ),
    s!("maintenance_branch_changed", MaintainerWrite, "原话分支变化时标记相关记忆待复核", ["transcriptId","branchId"], ["transcriptId":S,"branchId":S]),
    s!("maintenance_draft_enqueue", Write, "登记当前成员的情景草稿", ["workspace","sessionId","body"], ["workspace":S,"sessionId":S,"body":S]),
];

const POLL_KEY: &str = "maintenance";
const LEASE_KEY: &str = "maintenance";

fn field_type(spec: &Spec, name: &str, t: T) -> &'static str {
    if spec.name == "handover_auto_begin" && name == "capabilities" {
        return "object";
    }
    match t {
        S => "string",
        I => "integer",
        B => "boolean",
        N => "number",
        A => "array",
    }
}

fn visible(c: &MaintenanceContext, spec: &Spec) -> bool {
    if spec.name.starts_with("handover_auto_") || spec.name == "handover_session_get" {
        if c.host.is_none() {
            return false;
        }
    }
    match spec.access {
        Access::Read => true,
        Access::Write => c.write,
        Access::MaintainerRead => c.has_maintainer(),
        Access::MaintainerWrite => c.has_maintainer() && c.write,
    }
}

fn schema(spec: &Spec) -> Value {
    let mut props = Map::new();
    for (name, t) in spec.fields {
        let ty = field_type(spec, name, *t);
        let mut v = json!({"type": ty});
        if ty == "array" {
            if *name == "candidates" {
                v["items"] = json!({
                    "type":"object",
                    "properties":{"id":{"type":"string"},"version":{"type":"integer"},"versionId":{"type":"string"},"itemVersion":{"type":"string"}},
                    "required":["id"], "additionalProperties":false
                });
            } else if *name == "items" {
                v["items"] = json!({
                    "type":"object",
                    "properties":{"id":{"type":"string"},"itemVersion":{"type":"string"}},
                    "required":["id","itemVersion"],
                    "additionalProperties":false
                });
            } else {
                v["items"] = json!({"type":"string"});
            }
        }
        props.insert((*name).to_string(), v);
    }
    json!({"type":"object","properties":props,"required":spec.required,"additionalProperties":false})
}

fn tools(c: &MaintenanceContext) -> Vec<Value> {
    SPECS
        .iter()
        .filter(|sp| visible(c, sp))
        .map(|sp| {
            json!({
                "name": sp.name,
                "description": sp.desc,
                "inputSchema": schema(sp),
                "annotations": {"readOnlyHint": matches!(sp.access, Access::Read | Access::MaintainerRead) && sp.name != "maintenance_poll"}
            })
        })
        .collect()
}

struct Args<'a>(&'a Map<String, Value>);
impl<'a> Args<'a> {
    fn os(&self, k: &str) -> R<Option<String>> {
        match self.0.get(k) {
            None => Ok(None),
            Some(Value::String(s)) => {
                if s.trim().is_empty() {
                    Err(bad(format!("{k} 不能为空")))
                } else {
                    Ok(Some(s.clone()))
                }
            }
            Some(Value::Number(_)) => Err(error(
                400,
                "legacy-id-rejected",
                format!("{k} 必须是字符串"),
            )),
            Some(_) => Err(bad(format!("{k} 必须是字符串"))),
        }
    }
    fn s(&self, k: &str) -> R<String> {
        self.os(k)?.ok_or_else(|| bad(format!("缺少参数：{k}")))
    }
    fn oi(&self, k: &str) -> R<Option<i64>> {
        match self.0.get(k) {
            None => Ok(None),
            Some(v) => v
                .as_i64()
                .map(Some)
                .ok_or_else(|| bad(format!("{k} 必须是整数"))),
        }
    }
    fn i(&self, k: &str) -> R<i64> {
        self.oi(k)?.ok_or_else(|| bad(format!("缺少参数：{k}")))
    }
    fn ob(&self, k: &str) -> R<Option<bool>> {
        match self.0.get(k) {
            None => Ok(None),
            Some(Value::Bool(b)) => Ok(Some(*b)),
            Some(_) => Err(bad(format!("{k} 必须是布尔值"))),
        }
    }
    fn b(&self, k: &str) -> R<bool> {
        self.ob(k)?.ok_or_else(|| bad(format!("缺少参数：{k}")))
    }
    fn arr(&self, k: &str) -> R<&'a Vec<Value>> {
        self.0
            .get(k)
            .and_then(Value::as_array)
            .ok_or_else(|| bad(format!("{k} 必须是数组")))
    }
    fn strings(&self, k: &str) -> R<Vec<String>> {
        self.arr(k)?
            .iter()
            .map(|v| match v {
                Value::String(s) if !s.trim().is_empty() => Ok(s.clone()),
                Value::Number(_) => Err(error(
                    400,
                    "legacy-id-rejected",
                    format!("{k} 只接受字符串"),
                )),
                _ => Err(bad(format!("{k} 只接受非空字符串"))),
            })
            .collect()
    }
}

fn check_id_type(k: &str, v: &str, prefixes: &[Prefix]) -> R<Prefix> {
    if !v.is_empty() && v.chars().all(|c| c.is_ascii_digit()) {
        return Err(error(
            400,
            "legacy-id-rejected",
            format!("{k}: 请使用字符串展示号"),
        ));
    }
    let (p, _, _) = match console_memory_v2::parse_display_id(v) {
        Ok(x) => x,
        Err(_) => return Err(bad(format!("{k}: 无效的字符串展示号"))),
    };
    if !prefixes.contains(&p) {
        return Err(bad(format!("{k}: 展示号类型不匹配")));
    }
    Ok(p)
}

const MEMORIES: &[Prefix] = &[
    Prefix::Pm,
    Prefix::St,
    Prefix::Lt,
    Prefix::Ep,
    Prefix::Ev,
    Prefix::Tp,
];

fn resolve_id(store: &MemoryStore, k: &str, v: &str, prefixes: &[Prefix]) -> R<i64> {
    check_id_type(k, v, prefixes)?;
    store.resolve_display_id(v)?.ok_or_else(missing)
}
fn obj_display(store: &MemoryStore, id: i64) -> R<String> {
    Ok(store.get_object(id)?.ok_or_else(missing)?.display_id)
}
fn version_display(store: &MemoryStore, id: Option<i64>) -> R<Option<String>> {
    match id {
        Some(id) => Ok(store.get_version(id)?.map(|v| v.display_id)),
        None => Ok(None),
    }
}
fn workspace_json(w: &p4::Workspace) -> Value {
    json!({
        "id": w.display_id,
        "absPath": w.abs_path,
        "name": w.display_name,
        "owner": w.owner,
        "members": w.members,
        "archived": w.archived,
        "revision": w.content_revision,
        "createdAtMs": w.created_at_ms,
    })
}
fn work_handover_json(h: &p4::WorkHandover) -> Value {
    json!({
        "id": h.display_id,
        "workspaceId": h.workspace_display_id,
        "workspace": h.workspace_abs_path,
        "member": h.member,
        "body": h.body,
        "revision": h.content_revision,
        "createdAtMs": h.created_at_ms,
    })
}
fn memory_json(store: &MemoryStore, m: &p4::CurrentMemory) -> R<Value> {
    Ok(json!({
        "id": m.display_id,
        "body": m.body,
        "versionId": version_display(store, m.version_internal_id)?,
        "revision": m.content_revision,
        "member": m.member,
        "workspace": m.workspace,
        "heat": m.heat,
        "modifiedAtMs": m.modified_at_ms,
    }))
}
fn handover_view_json(store: &MemoryStore, h: &p4::HandoverView) -> R<Value> {
    let mut refs = Vec::new();
    for r in &h.memories {
        let status = match r.status {
            p4::ReferenceStatus::Current => "current",
            p4::ReferenceStatus::Changed => "changed",
            p4::ReferenceStatus::Unavailable => "unavailable",
            p4::ReferenceStatus::Forgotten => "forgotten",
        };
        // Referenced memories are disclosed only when the core returned them to this caller.
        match &r.current {
            Some(m) => refs.push(json!({
                "id": m.display_id,
                "recordedVersionId": version_display(store, r.recorded_version_internal_id)?,
                "status": status,
                "current": memory_json(store, m)?,
            })),
            None => refs.push(json!({"status": status})),
        }
    }
    Ok(json!({
        "id": h.display_id,
        "workspaceId": h.workspace_display_id,
        "member": h.sender,
        "body": h.note,
        "redacted": h.redacted,
        "revision": h.content_revision,
        "createdAtMs": h.created_at_ms,
        "updatedAtMs": h.updated_at_ms,
        "memories": refs,
    }))
}
fn source_name(s: wc::WorkspaceResolutionSource) -> &'static str {
    match s {
        wc::WorkspaceResolutionSource::ExplicitPath => "explicit_path",
        wc::WorkspaceResolutionSource::SessionBinding => "session_binding",
        wc::WorkspaceResolutionSource::DirectedMessageRoom => "directed_message_room",
        wc::WorkspaceResolutionSource::MemberDefault => "member_default",
        wc::WorkspaceResolutionSource::GlobalOnlyFallback => "global_only",
    }
}
fn resolve_chain(
    store: &MemoryStore,
    c: &MaintenanceContext,
    explicit: Option<String>,
    global: bool,
) -> R<wc::ResolvedWorkspaceScope> {
    Ok(wc::resolve_workspace_chain(
        store,
        &wc::WorkspaceResolutionRequest {
            actor: c.member.clone(),
            host: c.host.clone(),
            explicit_path: explicit,
            session_id: c.session_id.clone(),
            directed_room_id: c.room_id.clone(),
            operation: if global {
                wc::WorkspaceOperationKind::GlobalOnly
            } else {
                wc::WorkspaceOperationKind::ProjectScoped
            },
        },
    )?)
}
fn member_workspace_path(
    store: &MemoryStore,
    c: &MaintenanceContext,
    path: &str,
) -> R<p4::Workspace> {
    let w = store.resolve_workspace_by_path(path)?.ok_or_else(missing)?;
    Ok(store.get_workspace_for(&c.member, w.internal_id)?)
}
// Native handover reads/writes accept exact registered paths or stable WS IDs.
    // The requested selector may not override the authenticated request scope.
fn handover_workspace(store:&MemoryStore,c:&MaintenanceContext,requested:&str)->R<p4::Workspace>{
    let canonical=console_memory_v2::recall_service_scope::canonical_fixed_workspace(store,&c.member,requested)?;
    if let Some(fixed)=c.manual_workspace.as_deref(){
        let bound=console_memory_v2::recall_service_scope::canonical_fixed_workspace(store,&c.member,fixed)?;
        if bound!=canonical{return Err(denied("handover workspace differs from authenticated scope"))}
    }
    let id=resolve_id(store,"workspace",&canonical,&[Prefix::Ws])?;
    Ok(store.get_workspace_for(&c.member,id)?)
}
fn workspace_for_id(store: &MemoryStore, c: &MaintenanceContext, a: &Args, k: &str) -> R<i64> {
    let id = resolve_id(store, k, &a.s(k)?, &[Prefix::Ws])?;
    store.get_workspace_for(&c.member, id)?;
    Ok(id)
}
fn host(c: &MaintenanceContext) -> R<String> {
    c.host
        .clone()
        .ok_or_else(|| denied("当前服务未配置 --workspace-host"))
}

fn checked_transition(
    store: &MemoryStore,
    c: &MaintenanceContext,
    id: &str,
) -> R<ho::SessionHandoverTransition> {
    let h = host(c)?;
    let t = ho::get_handover_transition(store, id)?.ok_or_else(missing)?;
    if t.member != c.member || t.host != h {
        return Err(missing());
    }
    store.get_workspace_for(&c.member, t.workspace_id)?;
    if let Some(scope)=c.manual_workspace.as_deref(){
        if handover_workspace(store,c,scope)?.internal_id!=t.workspace_id{return Err(denied("transition differs from authenticated workspace"))}
    }
    Ok(t)
}
fn transition_available(store: &MemoryStore, t: &ho::SessionHandoverTransition) -> R<bool> {
    Ok(sp::handover_available(
        store,
        t.handover_internal_id,
        t.handover_version_internal_id,
    )?)
}
fn require_transition_available(store: &MemoryStore, t: &ho::SessionHandoverTransition) -> R<()> {
    if transition_available(store, t)? {
        Ok(())
    } else {
        Err(conflict("交接或其固定版本已不可用"))
    }
}
fn transition_json(store: &MemoryStore, t: &ho::SessionHandoverTransition) -> R<Value> {
    let available = transition_available(store, t)?;
    let w = store.get_workspace(t.workspace_id)?;
    Ok(json!({
        "transitionId": t.transition_id,
        "host": t.host,
        "member": t.member,
        "purpose": t.purpose,
        "workspaceId": w.display_id,
        "id": t.handover_display_id,
        "versionId": t.handover_version_display_id,
        "versionNo": t.handover_version_no,
        "body": if available { Value::String(t.pinned_body.clone()) } else { Value::Null },
        "redacted": !available,
        "oldSessionId": t.old_host_session_id,
        "newSessionId": t.new_host_session_id,
        "protocolTag": t.protocol_tag,
        "sourceIdentity": t.source_identity,
        "state": t.state.as_str(),
        "failureReason": if available { json!(t.failure_reason) } else { Value::Null },
        "createdAtMs": t.created_at_ms,
        "updatedAtMs": t.updated_at_ms,
        "confirmedAtMs": t.confirmed_at_ms,
    }))
}
fn capabilities(a: &Args) -> R<ho::HostHandoverCapabilities> {
    let m =
        a.0.get("capabilities")
            .and_then(Value::as_object)
            .ok_or_else(|| bad("capabilities 必须是对象"))?;
    for k in m.keys() {
        if ![
            "supportsAutoSessionSwitch",
            "supportsDirectBodyDelivery",
            "supportsDeliveryAck",
            "protocolTag",
            "sourceIdentity",
        ]
        .contains(&k.as_str())
        {
            return Err(bad(format!("未知参数：capabilities.{k}")));
        }
    }
    let x = Args(m);
    Ok(ho::HostHandoverCapabilities {
        supports_auto_session_switch: x.ob("supportsAutoSessionSwitch")?.unwrap_or(false),
        supports_direct_body_delivery: x.ob("supportsDirectBodyDelivery")?.unwrap_or(false),
        supports_delivery_ack: x.ob("supportsDeliveryAck")?.unwrap_or(false),
        protocol_tag: x.s("protocolTag")?,
        source_identity: x.s("sourceIdentity")?,
    })
}

fn lease_json(l: &mt::MaintenanceLease) -> Value {
    json!({
        "leaseId": l.lease_id,
        "grantId": l.grant_id,
        "holderMember": l.holder_member,
        "holderSessionId": l.holder_session_id,
        "fencingToken": l.fencing_token,
        "acquiredAtMs": l.acquired_at_ms,
        "heartbeatAtMs": l.heartbeat_at_ms,
        "expiresAtMs": l.expires_at_ms,
    })
}
fn in_grant(g: &mt::MaintainerGrant, member: &str, workspace: &str) -> bool {
    g.scope_member
        .as_deref()
        .map(|m| m == member)
        .unwrap_or(true)
        && g.scope_workspace
            .as_deref()
            .map(|w| w == workspace)
            .unwrap_or(true)
}
fn summary_json(s: &mt::MaintenanceWorkSummary, g: Option<&mt::MaintainerGrant>) -> Value {
    let Some(g) = g else {
        return Value::Null;
    };
    let buckets: Vec<Value> = s
        .buckets
        .iter()
        .filter(|b| in_grant(g, &b.member, &b.workspace))
        .map(|b| {
            json!({
                "member": b.member,
                "workspace": b.workspace,
                "readyTasks": b.ready_tasks().iter().map(|t| t.as_str()).collect::<Vec<_>>(),
                "pendingExtractEntries": b.pending_extract_entries,
                "pendingExtractSessions": b.pending_extract_sessions,
                "pendingFallbackDrafts": b.pending_fallback_drafts,
                "pendingConsolidateCandidates": b.pending_consolidate_candidates,
                "pendingReviewNewItems": b.pending_review_new_items,
                "pendingReviewStaleItems": b.pending_review_stale_items,
            })
        })
        .collect();
    json!({"checkedAtMs": s.checked_at_ms, "buckets": buckets})
}

fn any_grant(store: &MemoryStore, c: &MaintenanceContext, now: i64) -> R<mt::MaintainerGrant> {
    let creds = c.credentials()?;
    let mut last = None;
    for action in [
        "lease",
        "extract",
        "draft_fallback",
        "consolidate",
        "review",
    ] {
        match mt::authorize_maintainer(store, &creds, action, None, None, now) {
            Ok(g) => return Ok(g),
            Err(e) => last = Some(e),
        }
    }
    Err(last
        .map(ApiError::from)
        .unwrap_or_else(|| denied("没有维护授权")))
}

fn check_lease_owner(
    store: &MemoryStore,
    creds: &mt::MaintainerCredentials,
    lease_id: &str,
) -> R<()> {
    let owner =
        sp::lease_owner(store, lease_id)?.ok_or_else(|| conflict("维护租约不存在或已失效"))?;
    if owner.grant_id != creds.grant_id
        || owner.member != creds.member
        || owner.session_id != creds.session_id
    {
        return Err(denied("维护租约不属于当前维护者"));
    }
    Ok(())
}
fn active_lease(
    store: &MemoryStore,
    c: &MaintenanceContext,
    a: &Args,
    now: i64,
) -> R<mt::MaintenanceLease> {
    let creds = c.credentials()?;
    let id = a.s("leaseId")?;
    check_lease_owner(store, &creds, &id)?;
    Ok(mt::verify_active_lease(
        store,
        &id,
        a.i("fencingToken")?,
        now,
    )?)
}

fn existing_buckets(
    store: &MemoryStore,
    c: &MaintenanceContext,
    now: i64,
) -> R<Vec<(String, String)>> {
    Ok(mt::inspect_maintenance_work(store, &c.policy, now)?
        .buckets
        .into_iter()
        .map(|b| (b.member, b.workspace))
        .collect())
}

/// Resolve a public workspace reference to the exact bucket string stored by capture.
fn bucket(
    store: &MemoryStore,
    c: &MaintenanceContext,
    member: &str,
    workspace: &str,
    now: i64,
) -> R<String> {
    let existing = existing_buckets(store, c, now)?;
    if existing.iter().any(|(m, w)| m == member && w == workspace) {
        return Ok(workspace.to_string());
    }
    let found = if workspace.starts_with("WS-") {
        let id = resolve_id(store, "workspace", workspace, &[Prefix::Ws])?;
        Some(store.get_workspace(id)?)
    } else {
        store.resolve_workspace_by_path(workspace)?
    };
    let w = found.ok_or_else(missing)?;
    let mut matches = Vec::new();
    for (m, stored) in existing {
        if m == member && equivalent(store, &stored, &w)? {
            matches.push(stored);
        }
    }
    match matches.len() {
        0 => Ok(w.display_id),
        1 => Ok(matches.remove(0)),
        _ => Err(conflict(
            "该工作区存在多个维护分组，请使用待办列表返回的 workspace",
        )),
    }
}

fn equivalent(store: &MemoryStore, stored: &str, w: &p4::Workspace) -> R<bool> {
    if stored == w.display_id || stored == w.abs_path {
        return Ok(true);
    }
    match store.resolve_workspace_by_path(stored) {
        Ok(Some(other)) => Ok(other.internal_id == w.internal_id),
        Ok(None) | Err(MemoryError::InvalidArgument(_)) => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn decision(s: &str) -> R<mt::MaintenanceDecisionKind> {
    use mt::MaintenanceDecisionKind as D;
    [
        D::Extract,
        D::NoMemory,
        D::DraftFallback,
        D::Consolidate,
        D::Review,
        D::Update,
        D::Correction,
        D::DifferentPerspective,
        D::ConflictHold,
    ]
    .into_iter()
    .find(|d| d.as_str() == s)
    .ok_or_else(|| bad("decisionKind 无效"))
}

fn plan(
    store: &MemoryStore,
    c: &MaintenanceContext,
    kind: mt::MaintenanceTaskKind,
    member: &str,
    workspace: &str,
    now: i64,
) -> R<mt::MaintenanceBatchPlan> {
    use mt::MaintenanceTaskKind as K;
    // Planning does not let a maintainer silently substitute a new version
    // for an expired manual pin or bypass configured thresholds.
    let summary=mt::inspect_maintenance_work(store,&c.policy,now)?;
    if !summary.buckets.iter().any(|b|b.member==member && b.workspace==workspace && b.ready_tasks().contains(&kind)){
        return Err(conflict("该维护分组尚未就绪或候选已失效"));
    }
    Ok(match kind {
        K::Extract => mt::plan_extract_batch(store, member, workspace, &c.policy)?,
        K::DraftFallback => {
            mt::plan_draft_fallback_batch(store, member, workspace, &c.policy, now)?
        }
        K::Consolidate => mt::plan_consolidate_batch(store, member, workspace, &c.policy)?,
        K::Review => mt::plan_review_batch(store, member, workspace, &c.policy)?,
    })
}

fn item_content(
    store: &MemoryStore,
    c: &MaintenanceContext,
    kind: mt::MaintenanceTaskKind,
    id: i64,
) -> R<(String, Option<String>, bool)> {
    use mt::MaintenanceTaskKind as K;
    match kind {
        K::Extract => {
            let src = sp::transcript_by_id(store, id)?.ok_or_else(missing)?;
            let t = store.get_transcript(id)?.ok_or_else(missing)?;
            let available = !t.forgotten && !store.is_forgotten(id)?;
            Ok((
                src.display_id,
                if available { t.body } else { None },
                available,
            ))
        }
        K::DraftFallback => {
            let d = sp::draft(store, id)?.ok_or_else(missing)?;
            let visible = c.dedicated_profile || d.member == c.member;
            Ok((
                format!("draft-{}", d.draft_id),
                if visible { Some(d.body) } else { None },
                true,
            ))
        }
        K::Consolidate | K::Review => {
            let o = store.get_object(id)?.ok_or_else(missing)?;
            let archived_table:bool=store.core().query_row("SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane1_object_archive_state')",[],|r|r.get(0)).map_err(MemoryError::from)?;
            let is_archived=if archived_table{
                store.core().query_row("SELECT EXISTS(SELECT 1 FROM lane1_object_archive_state WHERE object_internal_id=?1 AND archived<>0)",[id],|r|r.get::<_,bool>(0)).map_err(MemoryError::from)?
            }else{false};
            let scope=sp::memory_scope(store,id)?;
            let state=mt::get_memory_review_state(store,id)?;
            let consistent=match(scope.as_ref(),state.as_ref()){
                (Some((m,w)),Some(r))=>m==&r.member && same_stored_scope(store,w,&r.workspace)?,
                _=>false
            };
            let available = consistent && !is_archived && !o.deleted && !o.forgotten && !store.is_forgotten(id)?;
            let owner = scope.map(|(m, _)| m);
            let visible = available && (c.dedicated_profile || owner.as_deref() == Some(c.member.as_str()));
            Ok((o.display_id, if visible { o.body } else { None }, available))
        }
    }
}

fn execute(
    store: &mut MemoryStore,
    c: &MaintenanceContext,
    name: &str,
    input: &Map<String, Value>,
) -> R<Value> {
    let spec = SPECS
        .iter()
        .find(|s| s.name == name)
        .ok_or_else(|| error(404, "unsupported-route", "不支持此维护操作"))?;
    for k in input.keys() {
        if !spec.fields.iter().any(|(f, _)| *f == k.as_str()) {
            return Err(bad(format!("未知参数：{k}")));
        }
    }
    for k in spec.required {
        if !input.contains_key(*k) {
            return Err(bad(format!("缺少参数：{k}")));
        }
    }
    for (k, t) in spec.fields {
        if let Some(v) = input.get(*k) {
            let ty = field_type(spec, k, *t);
            let ok = match ty {
                "string" => v.is_string(),
                "integer" => v.as_i64().is_some(),
                "boolean" => v.is_boolean(),
                "number" => v.is_number(),
                "array" => v.is_array(),
                "object" => v.is_object(),
                _ => false,
            };
            if !ok {
                if ty == "string" && v.is_number() {
                    return Err(error(
                        400,
                        "legacy-id-rejected",
                        format!("{k} 必须是字符串"),
                    ));
                }
                return Err(bad(format!("{k} 类型错误，应为 {ty}")));
            }
        }
    }
    if !visible(c, spec) {
        return Err(denied("当前调用者没有此操作权限"));
    }
    sp::initialize(store)?;
    let a = Args(input);
    if name.starts_with("maintenance_") {
        // Also initialize additive request/receipt tables on existing isolated
        // stores where the previous lane2 schema may already have been created.
        mt::init_lane2_maint(store)?;
        return execute_maintenance(store, c, name, &a);
    }
    let actor = c.member.clone();
    let now = sp::now_ms(store);
    match name {
        "workspace_create" => {
            let w = store.create_workspace(&actor, &a.s("absPath")?, &a.s("name")?)?;
            Ok(workspace_json(&w))
        }
        "workspace_list" => Ok(
            json!({"globalOnly":c.manual_workspace.as_deref().is_some_and(|ws|
                console_memory_v2::recall_service_scope::unregistered_opaque_global_fallback(store,&c.member,ws).unwrap_or(false)),
                "canInspect":c.has_maintainer(),"canWrite":c.write,"canPermanent":c.permanent,
                "workspaces":store.list_workspaces(&actor)?.iter().map(|w|{
                    let mut row=workspace_json(w);
                    if let Some(selectors)=&c.selectors {
                        row["selector"]=json!(selectors.iter().find(|s| **s==w.display_id ||
                            crate::principal_registry::selector_equivalent(s,&w.abs_path)));
                    }
                    row
                }).collect::<Vec<_>>()}),
        ),
        "workspace_get" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            Ok(workspace_json(&store.get_workspace_for(&actor, id)?))
        }
        "workspace_resolve" => {
            let resolved = resolve_chain(
                store,
                c,
                a.os("absPath")?,
                a.ob("globalOnly")?.unwrap_or(false),
            )?;
            Ok(match resolved {
                wc::ResolvedWorkspaceScope::Workspace {
                    workspace,
                    source,
                    trace,
                } => json!({
                    "workspace": workspace_json(&workspace),
                    "source": source_name(source),
                    "trace": trace.iter().map(|t| json!({"level":t.level,"status":t.status})).collect::<Vec<_>>(),
                }),
                wc::ResolvedWorkspaceScope::GlobalOnly { trace } => json!({
                    "workspace": null,
                    "source": "global_only",
                    "trace": trace.iter().map(|t| json!({"level":t.level,"status":t.status})).collect::<Vec<_>>(),
                }),
            })
        }
        "workspace_rename" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            Ok(workspace_json(&store.rename_workspace_if_revision(
                &actor,
                id,
                &a.s("name")?,
                a.i("expectedRevision")?,
            )?))
        }
        "workspace_relocate" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            Ok(workspace_json(&store.relocate_workspace(
                &actor,
                id,
                &a.s("newAbsPath")?,
            )?))
        }
        "workspace_copy" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            Ok(workspace_json(&store.clone_workspace_as_new(
                &actor,
                id,
                &a.s("newAbsPath")?,
                &a.s("name")?,
            )?))
        }
        "workspace_add_member" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            store.add_workspace_member(&actor, id, &a.s("member")?)?;
            Ok(json!({"done":true}))
        }
        "workspace_remove_member" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            store.remove_workspace_member(&actor, id, &a.s("member")?)?;
            Ok(json!({"done":true}))
        }
        "workspace_archive" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            store.set_workspace_archived(&actor, id, a.b("archived")?)?;
            Ok(json!({"done":true}))
        }
        "workspace_select" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            Ok(workspace_json(&store.select_workspace(&actor, id)?))
        }
        "workspace_clear" => {
            store.clear_current_workspace(&actor)?;
            Ok(json!({"done":true}))
        }
        "workspace_memory_create" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            let prefix = Prefix::parse(&a.s("prefix")?)?;
            if MemoryLayer::from_prefix(prefix).is_none() {
                return Err(bad("prefix 必须是记忆层级"));
            }
            if prefix == Prefix::Pm && !c.permanent {
                return Err(denied("修改常驻层需要单独授权"));
            }
            let m = store.create_workspace_memory(&actor, id, prefix, &a.s("body")?)?;
            memory_json(store, &m)
        }
        "workspace_memory_bind" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            let object = resolve_id(store, "id", &a.s("id")?, MEMORIES)?;
            check_permanent(store, c, object)?;
            store.bind_unassigned_memory(&actor, id, object, a.i("expectedRevision")?)?;
            Ok(json!({"done":true}))
        }
        "memory_maintain" => maintain(store, c, &a),
        "handover_publish" => {
            let w = handover_workspace(store, c, &a.s("workspace")?)?;
            let body = a.s("body")?;
            if input.contains_key("memoryIds") {
                let memory_ids = a
                    .strings("memoryIds")?
                    .iter()
                    .map(|id| resolve_id(store, "memoryIds", id, MEMORIES))
                    .collect::<R<Vec<_>>>()?;
                let h = store.create_handover(
                    &actor,
                    &p4::HandoverInput {
                        workspace_internal_id: w.internal_id,
                        note: body,
                        memory_ids,
                    },
                )?;
                handover_view_json(store, &h)
            } else {
                Ok(work_handover_json(&store.publish_handover(
                    &actor,
                    &w.abs_path,
                    &body,
                )?))
            }
        }
        "handover_read" => {
            let agent = a.os("agent")?;
            let workspace = match a.os("workspace")? {
                Some(w) => handover_workspace(store,c,&w)?.abs_path,
                None if c.manual_workspace.is_some()=>handover_workspace(store,c,c.manual_workspace.as_deref().unwrap())?.abs_path,
                None => match resolve_chain(store, c, None, false)? {
                    wc::ResolvedWorkspaceScope::Workspace { workspace, .. } => workspace.abs_path,
                    wc::ResolvedWorkspaceScope::GlobalOnly { .. } => return Err(missing()),
                },
            };
            Ok(work_handover_json(&store.handover_read(
                &actor,
                agent.as_deref(),
                Some(&workspace),
            )?))
        }
        "handover_list" => {
            let id = workspace_for_id(store, c, &a, "workspaceId")?;
            let list = store.list_handovers(&actor, id)?;
            Ok(
                json!({"handovers": list.iter().map(|h| handover_view_json(store, h)).collect::<R<Vec<_>>>()?}),
            )
        }
        "handover_update" => {
            let id = resolve_id(store, "id", &a.s("id")?, &[Prefix::Ho])?;
            let h = store.update_handover(&actor, id, &a.s("body")?, a.i("expectedRevision")?)?;
            handover_view_json(store, &h)
        }
        "handover_auto_begin" => {
            let h = host(c)?;
            let w = handover_workspace(store, c, &a.s("workspace")?)?;
            let id = resolve_id(store, "id", &a.s("id")?, &[Prefix::Ho])?;
            let req=ho::BeginAutoHandoverRequest {
                    transition_id: a.s("transitionId")?,
                    host: h,
                    member: actor.clone(),
                    purpose: a.s("purpose")?,
                    workspace_id: w.internal_id,
                    handover_internal_id: id,
                    handover_version_no: a.oi("versionNo")?,
                    capabilities: capabilities(&a)?,
                    now_ms: now,
                };
            let out=match (c.session_id.as_deref(),c.manual_workspace.as_deref()){
                (Some(session),Some(scope)) if c.bound_member.as_deref()==Some(actor.as_str())
                    && handover_workspace(store,c,scope)?.internal_id==req.workspace_id
                    && ho::get_host_session_binding(store,&req.host,&actor,&req.purpose)?.is_none()=>
                    ho::begin_auto_handover_with_trusted_session(store,&req,session)?,
                _=>ho::begin_auto_handover(store,&req)?,
            };
            Ok(json!({
                "transition": transition_json(store, &out.transition)?,
                "manualFallbackReason": out.manual_fallback_reason,
            }))
        }
        "handover_auto_dispatch" => {
            let id = a.s("transitionId")?;
            let t = checked_transition(store, c, &id)?;
            require_transition_available(store, &t)?;
            let t = ho::record_new_session_dispatch(store, &id, &a.s("newSessionId")?, now)?;
            transition_json(store, &t)
        }
        "handover_auto_confirm" => {
            let id = a.s("transitionId")?;
            let t = checked_transition(store, c, &id)?;
            require_transition_available(store, &t)?;
            let w = store.get_workspace_for(&actor, t.workspace_id)?;
            if w.archived {
                return Err(conflict("工作区已归档"));
            }
            let t = ho::confirm_new_session_receipt_and_rebind(
                store,
                &ho::NewSessionReceiptAck {
                    transition_id: id,
                    new_host_session_id: a.s("newSessionId")?,
                    handover_display_id: a.s("id")?,
                    handover_version_no: a.i("versionNo")?,
                    protocol_tag: a.s("protocolTag")?,
                    source_identity: a.s("sourceIdentity")?,
                },
                now,
            )?;
            transition_json(store, &t)
        }
        "handover_auto_fail" => {
            let id = a.s("transitionId")?;
            checked_transition(store, c, &id)?;
            let t = ho::fail_handover_transition(store, &id, &a.s("reason")?, now)?;
            transition_json(store, &t)
        }
        "handover_auto_get" => {
            let t = checked_transition(store, c, &a.s("transitionId")?)?;
            transition_json(store, &t)
        }
        "handover_auto_list" => {
            let h = host(c)?;
            let purpose = a.os("purpose")?;
            let list = ho::list_handover_transitions(store, &h, &actor, purpose.as_deref())?;
            let mut out = Vec::new();
            for t in list {
                match store.get_workspace_for(&actor, t.workspace_id) {
                    Ok(_) => out.push(transition_json(store, &t)?),
                    Err(MemoryError::Forbidden(_))
                    | Err(MemoryError::NotFound(_))
                    | Err(MemoryError::Conflict(_)) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            Ok(json!({"transitions":out}))
        }
        "handover_session_get" => {
            let h = host(c)?;
            let binding = ho::get_host_session_binding(store, &h, &actor, &a.s("purpose")?)?;
            match binding {
                None => Ok(json!({"binding":null})),
                Some(b) => {
                    let workspace = match b.workspace_id {
                        Some(id) => Some(store.get_workspace_for(&actor, id)?.display_id),
                        None => None,
                    };
                    Ok(json!({"binding":{
                        "host":b.host,
                        "member":b.member,
                        "purpose":b.purpose,
                        "workspaceId":workspace,
                        "sessionId":b.active_host_session_id,
                        "updatedAtMs":b.updated_at_ms
                    }}))
                }
            }
        }
        _ => Err(error(404, "unsupported-route", "不支持此维护操作")),
    }
}

fn check_permanent(store: &MemoryStore, c: &MaintenanceContext, id: i64) -> R<()> {
    let o = store.get_object(id)?.ok_or_else(missing)?;
    if o.prefix == Prefix::Pm && !c.permanent {
        return Err(denied("修改常驻层需要单独授权"));
    }
    Ok(())
}

fn commit_display(store: &MemoryStore, id: i64) -> R<Option<String>> {
    Ok(sp::commit_display_id(store, id)?)
}

fn maintain(store: &mut MemoryStore, c: &MaintenanceContext, a: &Args) -> R<Value> {
    let wid = workspace_for_id(store, c, a, "workspaceId")?;
    let id = resolve_id(store, "id", &a.s("id")?, MEMORIES)?;
    let action_name = a.s("action")?;
    use p4::MaintenanceAction as M;
    let needed: Option<&str> = match action_name.as_str() {
        "update" => Some("body"),
        "restore_version" => Some("versionId"),
        "set_heat" => Some("heat"),
        "promote" => Some("prefix"),
        "undo_commit" => Some("commitId"),
        "forget" => Some("explicit"),
        "trash" | "restore_from_trash" => None,
        _ => return Err(bad("action 无效")),
    };
    for k in [
        "body",
        "versionId",
        "heat",
        "prefix",
        "commitId",
        "explicit",
    ] {
        if a.0.contains_key(k) && Some(k) != needed {
            return Err(bad(format!("action={action_name} 不接受参数 {k}")));
        }
    }
    check_permanent(store, c, id)?;
    let action = match action_name.as_str() {
        "update" => M::Update(a.s("body")?),
        "restore_version" => M::RestoreVersion(resolve_id(
            store,
            "versionId",
            &a.s("versionId")?,
            &[Prefix::Vr],
        )?),
        "trash" => M::Trash,
        "restore_from_trash" => M::RestoreFromTrash,
        "set_heat" => M::SetHeat(
            a.0.get("heat")
                .and_then(Value::as_f64)
                .ok_or_else(|| bad("缺少参数：heat"))?,
        ),
        "promote" => {
            let p = Prefix::parse(&a.s("prefix")?)?;
            if p == Prefix::Pm && !c.permanent {
                return Err(denied("修改常驻层需要单独授权"));
            }
            M::Promote(p)
        }
        "undo_commit" => {
            let v = a.s("commitId")?;
            check_id_type("commitId", &v, &[Prefix::Cm])?;
            let commit_id = sp::commit_internal_id(store, &v)?.ok_or_else(missing)?;
            for object in sp::commit_objects(store, commit_id)? {
                check_permanent(store, c, object)?;
            }
            M::UndoCommit(commit_id)
        }
        "forget" => {
            if !c.forget || !a.b("explicit")? {
                return Err(denied("彻底遗忘需要明确授权"));
            }
            M::Forget(ForgetAuthorization {
                explicit: true,
                authorized_by: c.member.clone(),
            })
        }
        _ => return Err(bad("action 无效")),
    };
    let out = store.maintain_memory(
        &c.member,
        &p4::MaintenanceRequest {
            workspace_internal_id: wid,
            object_internal_id: id,
            expected_revision: a.i("expectedRevision")?,
            action,
        },
    )?;
    match out {
        p4::MaintenanceOutcome::Applied {
            object_internal_id,
            commit_internal_id,
        } => {
            let o = store.get_object(object_internal_id)?.ok_or_else(missing)?;
            Ok(json!({
                "id": o.display_id,
                "revision": o.content_revision,
                "deleted": o.deleted,
                "forgotten": o.forgotten,
                "commitId": match commit_internal_id {
                    Some(x) => commit_display(store, x)?,
                    None => None,
                }
            }))
        }
        p4::MaintenanceOutcome::Undo(u) => match u {
            UndoOutcome::Undone {
                commit_internal_id,
                skipped_forgotten,
            } => Ok(json!({
                "status":"undone",
                "commitId":commit_display(store, commit_internal_id)?,
                "skippedForgottenCount":skipped_forgotten.len(),
            })),
            UndoOutcome::AlreadyUndone { commit_internal_id } => Ok(json!({
                "status":"already_undone",
                "commitId":commit_display(store, commit_internal_id)?,
            })),
            UndoOutcome::Conflict { .. } => Err(conflict("提交之后内容已有改动，撤销未执行")),
        },
    }
}

fn memory_bucket(store: &MemoryStore, a: &Args) -> R<(i64, String, String)> {
    let id = resolve_id(store, "id", &a.s("id")?, MEMORIES)?;
    let (member, workspace) = sp::memory_scope(store, id)?.ok_or_else(missing)?;
    if workspace.trim().is_empty() {
        return Err(conflict("记忆尚未分配工作区"));
    }
    Ok((id, member, workspace))
}

fn resolve_transcript(store: &MemoryStore, k: &str, v: &str) -> R<sp::TranscriptSource> {
    check_id_type(k, v, &[Prefix::Tx])?;
    sp::transcript_by_display(store, v)?.ok_or_else(missing)
}

fn authorize(
    store: &MemoryStore,
    c: &MaintenanceContext,
    action: &str,
    member: &str,
    workspace: &str,
    now: i64,
) -> R<mt::MaintainerGrant> {
    let creds = c.credentials()?;
    Ok(mt::authorize_maintainer(
        store,
        &creds,
        action,
        Some(member),
        Some(workspace),
        now,
    )?)
}

fn same_stored_scope(store: &MemoryStore, a: &str, b: &str) -> R<bool> {
    if a == b {
        return Ok(true);
    }
    let found = if a.starts_with("WS-") {
        match store.resolve_display_id(a)? {
            Some(id) => Some(store.get_workspace(id)?),
            None => None,
        }
    } else {
        match store.resolve_workspace_by_path(a) {
            Ok(w) => w,
            Err(MemoryError::InvalidArgument(_)) => None,
            Err(e) => return Err(e.into()),
        }
    };
    match found {
        Some(w) => equivalent(store, b, &w),
        None => Ok(false),
    }
}

fn item_limit(c: &MaintenanceContext, kind: mt::MaintenanceTaskKind) -> usize {
    match kind {
        mt::MaintenanceTaskKind::Extract => c.policy.extract_batch_max_entries,
        mt::MaintenanceTaskKind::DraftFallback => c.policy.draft_fallback_batch_max_entries,
        mt::MaintenanceTaskKind::Consolidate => c.policy.consolidate_batch_max_entries,
        mt::MaintenanceTaskKind::Review => c.policy.review_batch_max_entries,
    }
}

fn batch_json(b: &mt::MaintenanceBatchRecord) -> Value {
    json!({
        "batchId": b.batch_id,
        "leaseId": b.lease_id,
        "fencingToken": b.fencing_token,
        "member": b.bucket_member,
        "workspace": b.bucket_workspace,
        "taskKind": b.task_kind.as_str(),
        "decisionKind": b.decision_kind,
        "reason": b.reason,
        "itemCount": b.item_count,
        "charCount": b.char_count,
        "newlyAppliedItems": b.newly_applied_items,
        "skippedIdempotentItems": b.skipped_idempotent_items,
        "status": b.status,
    })
}


fn manual_kind(kind:&str)->R<mt::MaintenanceTaskKind>{
    match kind{
        "digest"=>Ok(mt::MaintenanceTaskKind::Consolidate),
        "dream"=>Ok(mt::MaintenanceTaskKind::Review),
        _=>Err(bad("kind 必须是 digest 或 dream"))
    }
}
fn manual_scope(store:&MemoryStore,c:&MaintenanceContext,kind:mt::MaintenanceTaskKind,now:i64)->R<String>{
    let raw=c.manual_workspace.as_deref().ok_or_else(||denied("手动维护必须绑定受信任工作区"))?;
    let w=if raw.starts_with("WS-"){
        let id=resolve_id(store,"workspace",raw,&[Prefix::Ws])?;
        store.get_workspace_for(&c.member,id)?
    }else{
        member_workspace_path(store,c,raw)?
    };
    if w.archived{return Err(conflict("工作区已归档"));}
    let resolved=bucket(store,c,&c.member,&w.display_id,now)?;
    authorize(store,c,kind.as_str(),&c.member,&resolved,now)?;
    Ok(resolved)
}
fn manual_receipt_json(r:&mt::ManualTaskReceipt)->Value{
    json!({"requestId":r.request_id,"member":r.member,"workspace":r.workspace,
        "kind":if r.kind==mt::MaintenanceTaskKind::Consolidate{"digest"}else{"dream"},
        "itemCount":r.item_count,"pendingCount":r.pending_count,"completedCount":r.completed_count,
        "staleCount":r.stale_count,"createdAtMs":r.created_at_ms,
        "status":if r.pending_count>0{"queued"}else if r.stale_count>0{"stale"}else{"completed"}})
}
fn pending_semantic_st(store:&MemoryStore,c:&MaintenanceContext,a:&Args,now:i64)->R<Value>{
    let workspace=manual_scope(store,c,mt::MaintenanceTaskKind::Consolidate,now)?;
    let offset=a.oi("offset")?.unwrap_or(0);let limit=a.oi("limit")?.unwrap_or(20);
    if !(0..=1_000_000).contains(&offset)||!(1..=100).contains(&limit){return Err(bad("invalid pending semantic review pagination"))}
    let member=a.os("member")?.unwrap_or_else(||c.member.clone());
    if member!=c.member && member!="shared"{return Err(denied("only caller or explicitly granted workspace shared backlog"))}
    authorize(store,c,"consolidate",&member,&workspace,now)?;
    let (ids,has_more)=mt::pending_semantic_st_ids(store,&member,&workspace,offset as usize,limit as usize)?;
    let mut items=Vec::new();
    for id in ids{
        let o=store.get_object(id)?.ok_or_else(missing)?;
        if member=="shared" && !console_memory_v2::recall_service_scope::shared_visible(store,id,
          &console_memory_v2::recall_service_scope::ServiceScope{member:c.member.clone(),workspace:workspace.clone()})?{continue}
        let version=match o.current_version_internal_id{Some(v)=>store.get_version(v)?,None=>None};
        items.push(json!({"id":o.display_id,"revision":o.content_revision,"versionId":version.map(|v|v.display_id),
           "semanticState":"pending_semantic_review","automaticDigestEligible":false}));
    }
    Ok(json!({"member":member,"workspace":workspace,"items":items,"offset":offset,"hasMore":has_more}))
}

fn manual_task_candidates(store:&MemoryStore,c:&MaintenanceContext,a:&Args,now:i64)->R<Value>{
    let name=a.s("kind")?;
    let kind=manual_kind(&name)?;
    let workspace=manual_scope(store,c,kind,now)?;
    let (items,has_more)=mt::manual_candidates(store,kind,&c.member,&workspace,&c.policy)?;
    Ok(json!({"kind":name,"member":c.member,"workspace":workspace,"hasMore":has_more,
        "items":items.into_iter().map(|v|json!({"id":v.display_id,"version":v.version_no,"versionId":v.version_id,"itemVersion":v.item.item_version})).collect::<Vec<_>>()}))
}
fn manual_task_create(store:&mut MemoryStore,c:&MaintenanceContext,a:&Args,now:i64)->R<Value>{
    let name=a.s("kind")?;
    let kind=manual_kind(&name)?;
    let workspace=manual_scope(store,c,kind,now)?;
    let creds=c.credentials()?;
    let raw=a.arr("candidates")?;
    if raw.is_empty() || raw.len()>item_limit(c,kind){return Err(bad("候选数量超出允许的维护批次范围"));}
    let mut candidates=Vec::new();
    let mut seen=HashSet::new();
    for v in raw{
        let m=v.as_object().ok_or_else(||bad("候选必须是对象"))?;
        if m.keys().any(|k|!matches!(k.as_str(),"id"|"version"|"versionId"|"itemVersion")){
            return Err(bad("候选只接受 id、version、versionId、itemVersion"));
        }
        let fields=Args(m);
        let id=fields.s("id")?;
        let prefix=check_id_type("id",&id,if kind==mt::MaintenanceTaskKind::Consolidate{&[Prefix::St]}else{&[Prefix::Lt,Prefix::Ep]})?;
        if !seen.insert(id.clone()){return Err(bad("候选包含重复 ID"));}
        let version=fields.oi("version")?;
        if version.is_some_and(|n|n<1){return Err(bad("version 必须为正整数"));}
        let version_id=fields.os("versionId")?;
        if let Some(v)=version_id.as_deref(){check_id_type("versionId",v,&[Prefix::Vr])?;}
        let item_version=fields.os("itemVersion")?;
        // Old digest had no version field; server pins current version at
        // creation. Dream always requires an explicit version from discovery.
        if kind==mt::MaintenanceTaskKind::Review && version.is_none() && version_id.is_none() && item_version.is_none(){
            return Err(bad("dream 必须携带读取候选时的版本"));
        }
        let _=prefix;
        candidates.push((id,version,version_id,item_version));
    }
    let payload=json!({"kind":name,"member":c.member,"workspace":workspace,
        "grant":creds.grant_id,"session":creds.session_id,"candidates":candidates}).to_string();
    let request_id=a.os("requestId")?.unwrap_or_else(||mt::derived_manual_request_id(&payload));
    if request_id.len()>256 || request_id.chars().any(|ch|ch.is_control() || ch.is_whitespace()){
        return Err(bad("requestId 无效"));
    }
    let mut req=mt::ManualTaskRequest{request_id,credentials:creds,member:c.member.clone(),workspace,kind,payload,items:Vec::new(),now_ms:now};
    if let Some(old)=mt::manual_task_replay(store,&req)?{return Ok(manual_receipt_json(&old));}
    for (id,version,version_id,item_version) in candidates{
        let internal=resolve_id(store,"id",&id,MEMORIES)?;
        let Some(item)=mt::manual_candidate(store,kind,&req.member,&req.workspace,internal)? else{return Err(conflict("候选已不可用、未登记或不属于当前工作区"));};
        if item.display_id!=id || version.is_some_and(|n|n!=item.version_no)
            || version_id.as_ref().is_some_and(|v|v!=&item.version_id)
            || item_version.as_ref().is_some_and(|v|v!=&item.item.item_version){
            return Err(conflict("候选展示号或版本已变化，请重新读取"));
        }
        req.items.push(item);
    }
    Ok(manual_receipt_json(&mt::enqueue_manual_task(store,&req,&c.policy)?))
}

fn execute_maintenance(
    store: &mut MemoryStore,
    c: &MaintenanceContext,
    name: &str,
    a: &Args,
) -> R<Value> {
    let now = sp::now_ms(store);
    if name == "maintenance_draft_enqueue" {
        let w = member_workspace_path(store, c, &a.s("workspace")?)?;
        if w.archived {
            return Err(conflict("工作区已归档"));
        }
        let key = bucket(store, c, &c.member, &w.display_id, now)?;
        let id = mt::enqueue_episodic_draft(
            store,
            &c.member,
            &key,
            &a.s("sessionId")?,
            &a.s("body")?,
            now,
        )?;
        return Ok(json!({"id":format!("draft-{id}"),"workspace":key}));
    }
    if name == "maintenance_poll" {
        let credentials = if c.has_maintainer() {
            if !c.write {
                return Err(denied("当前调用者只读，不能领取维护任务"));
            }
            Some(c.credentials()?)
        } else {
            None
        };
        let grant = match &credentials {
            Some(_) => Some(any_grant(store, c, now)?),
            None => None,
        };
        let outcome = mt::hourly_poll_and_claim(
            store,
            &mt::HourlyPollRequest {
                poll_key: POLL_KEY.into(),
                lease_key: LEASE_KEY.into(),
                now_ms: now,
                force_check: false,
                maintainer: credentials,
            },
            &c.policy,
        )?;
        return Ok(match outcome {
            mt::HourlyPollOutcome::TooSoon { next_poll_at_ms } => json!({
                "status":"too_soon","nextPollAtMs":next_poll_at_ms
            }),
            mt::HourlyPollOutcome::Idle {
                next_poll_at_ms,
                summary,
            } => json!({
                "status":"idle","nextPollAtMs":next_poll_at_ms,
                "summary":summary_json(&summary, grant.as_ref())
            }),
            mt::HourlyPollOutcome::WorkPendingNoMaintainer {
                next_poll_at_ms, ..
            } => json!({
                "status":"work_pending_no_maintainer","nextPollAtMs":next_poll_at_ms
            }),
            mt::HourlyPollOutcome::Claimed {
                lease,
                assignment,
                summary,
            } => json!({
                "status":"claimed",
                "lease":lease_json(&lease),
                "assignment":{
                    "member":assignment.member,
                    "workspace":assignment.workspace,
                    "taskKind":assignment.task_kind.as_str()
                },
                "summary":summary_json(&summary, grant.as_ref())
            }),
        });
    }

    let creds = c.credentials()?;
    match name {
        "maintenance_pending_semantic_st"=>pending_semantic_st(store,c,a,now),
        "maintenance_task_candidates"=>manual_task_candidates(store,c,a,now),
        "maintenance_task_create"=>manual_task_create(store,c,a,now),
        "maintenance_inspect" => {
            let kind = mt::MaintenanceTaskKind::from_str(&a.s("taskKind")?)?;
            let g = mt::authorize_maintainer(store, &creds, kind.as_str(), None, None, now)?;
            let summary = mt::inspect_maintenance_work(store, &c.policy, now)?;
            let mut v = summary_json(&summary, Some(&g));
            let policy: Map<String, Value> = policy_fields(&c.policy)
                .into_iter()
                .map(|(k, n)| (k.to_string(), json!(n)))
                .collect();
            v["policy"] = Value::Object(policy);
            Ok(v)
        }
        "maintenance_lease_acquire" => {
            any_grant(store, c, now)?;
            let l = mt::acquire_lease(store, LEASE_KEY, &creds, now, c.policy.lease_ttl_ms)?;
            Ok(lease_json(&l))
        }
        "maintenance_lease_renew" => {
            any_grant(store, c, now)?;
            let l = active_lease(store, c, a, now)?;
            let l = mt::renew_lease(
                store,
                &l.lease_id,
                l.fencing_token,
                now,
                c.policy.lease_ttl_ms,
            )?;
            Ok(lease_json(&l))
        }
        "maintenance_lease_release" => {
            any_grant(store, c, now)?;
            let id = a.s("leaseId")?;
            check_lease_owner(store, &creds, &id)?;
            mt::release_lease(store, &id, a.i("fencingToken")?, now)?;
            Ok(json!({"released":true}))
        }
        "maintenance_plan" => {
            any_grant(store, c, now)?;
            active_lease(store, c, a, now)?;
            let kind = mt::MaintenanceTaskKind::from_str(&a.s("taskKind")?)?;
            let member = a.s("member")?;
            let workspace = bucket(store, c, &member, &a.s("workspace")?, now)?;
            authorize(store, c, kind.as_str(), &member, &workspace, now)?;
            let p = plan(store, c, kind, &member, &workspace, now)?;
            let mut items = Vec::new();
            for item in &p.items {
                let (id, body, available) = item_content(store, c, kind, item.item_id)?;
                if !available {continue;}
                let source=if kind==mt::MaintenanceTaskKind::Extract && body.is_some() {
                    store.transcript().query_row(
                        "SELECT role,session_id,sequence,event_time_ms FROM formal_capture_sources WHERE transcript_internal_id=?1",
                        [item.item_id],|r|Ok(json!({"role":r.get::<_,String>(0)?,"sessionId":r.get::<_,String>(1)?,
                            "sequence":r.get::<_,Option<i64>>(2)?,"eventTimeMs":r.get::<_,Option<i64>>(3)?}))).map_err(MemoryError::from)?
                }else{Value::Null};
                items.push(json!({
                    "id":id,"source":source,
                    "itemVersion":item.item_version,
                    "charCount":item.char_count,
                    "body":body,
                    "contentDisclosed":body.is_some(),
                    "available":available,
                }));
            }
            sp::ensure_readable(store)?;
            Ok(json!({
                "member":p.member,
                "workspace":p.workspace,
                "taskKind":p.task_kind.as_str(),
                "items":items,
                "totalChars":p.total_chars,
                "hasMore":p.has_more,
            }))
        }
        "maintenance_commit" => commit(store, c, a, &creds, now),
        "maintenance_conflicts_list" => {
            let kind=mt::MaintenanceTaskKind::from_str(&a.s("taskKind")?)?;
            let member=a.s("member")?;
            let workspace=bucket(store,c,&member,&a.s("workspace")?,now)?;
            authorize(store,c,kind.as_str(),&member,&workspace,now)?;
            let holds=mt::list_held_maintenance(store,&creds,&member,&workspace,kind,now)?;
            Ok(json!({"holds":holds.iter().map(|h|json!({"batchId":h.batch_id,"reason":h.reason,"evidenceRefs":h.evidence_refs,"pendingItems":h.live_item_count,"heldAtMs":h.held_at_ms})).collect::<Vec<_>>()}))
        }
        "maintenance_conflict_resume" => {
            let kind=mt::MaintenanceTaskKind::from_str(&a.s("taskKind")?)?;
            let member=a.s("member")?;
            let workspace=bucket(store,c,&member,&a.s("workspace")?,now)?;
            authorize(store,c,kind.as_str(),&member,&workspace,now)?;
            active_lease(store,c,a,now)?;
            let evidence=a.strings("evidenceRefs")?;
            if evidence.is_empty() || evidence.iter().any(|e|e.trim().is_empty()) {
                return Err(bad("explicit resolution evidence is required"));
            }
            let count=mt::resume_held_maintenance(store,&creds,&member,&workspace,kind,
                &a.s("batchId")?,&a.s("leaseId")?,a.i("fencingToken")?,&a.s("reason")?,&evidence.join(","),now)?;
            Ok(json!({"resumedItems":count}))
        }

        "maintenance_register_memory" => {
            any_grant(store, c, now)?;
            let (id, member, workspace) = memory_bucket(store, a)?;
            let eligible = a.b("consolidationEligible")?;
            let action = if eligible { "consolidate" } else { "review" };
            authorize(store, c, action, &member, &workspace, now)?;
            check_permanent(store, c, id)?;
            let o = store.get_object(id)?.ok_or_else(missing)?;
            if o.deleted || o.forgotten {
                return Err(conflict("记忆已删除或遗忘"));
            }
            if let Some(existing) = mt::get_memory_review_state(store, id)? {
                if existing.member != member || existing.workspace != workspace {
                    return Err(conflict("记忆已登记在其他维护分组"));
                }
            }
            if mt::is_migrated_maintenance_memory(store,id)?{
                let old=mt::get_memory_review_state(store,id)?.ok_or_else(||denied("迁移候选需要经核验的旧数据清单登记"))?;
                if old.consolidation_eligible!=eligible || !mt::maintenance_candidate_admitted(store,id,&member,&workspace)?{
                    return Err(denied("迁移候选需要经核验的旧数据清单登记"));
                }
            }else{
                // Existing non-migrated explicit registration stays supported.
                // Record caller authority (not invented legacy heat evidence).
                let evidence=a.os("evidenceRef")?.unwrap_or_else(||format!("explicit maintainer grant: {}",creds.grant_id));
                mt::register_memory_for_maintenance_with_evidence(store,id,&member,&workspace,eligible,&evidence,"explicit_maintainer",now)?;
            }
            Ok(json!({"id":o.display_id,"member":member,"workspace":workspace}))
        }
        "maintenance_review_state" => {
            any_grant(store, c, now)?;
            let id = resolve_id(store, "id", &a.s("id")?, MEMORIES)?;
            let r = mt::get_memory_review_state(store, id)?;
            let (member, workspace) = match &r {
                Some(r) => (r.member.clone(), r.workspace.clone()),
                None => sp::memory_scope(store, id)?.ok_or_else(missing)?,
            };
            authorize(store, c, "review", &member, &workspace, now)?;
            let display = obj_display(store, id)?;
            Ok(json!({"id":display,"review":r.map(|r| json!({
                "member":r.member,
                "workspace":r.workspace,
                "consolidationEligible":r.consolidation_eligible,
                "consolidationQueuedAtMs":r.consolidation_queued_at_ms,
                "consolidatedAtMs":r.consolidated_at_ms,
                "lastReviewedAtMs":r.last_reviewed_at_ms,
                "reviewCount":r.review_count,
                "needsReview":r.needs_review,
                "needsReviewReason":r.needs_review_reason,
            }))}))
        }
        "maintenance_bind_transcript" => {
            any_grant(store, c, now)?;
            let id = resolve_id(store, "id", &a.s("id")?, MEMORIES)?;
            let r = mt::get_memory_review_state(store, id)?
                .ok_or_else(|| conflict("记忆尚未登记到维护队列"))?;
            authorize(store, c, "review", &r.member, &r.workspace, now)?;
            let t = resolve_transcript(store, "transcriptId", &a.s("transcriptId")?)?;
            if t.member != r.member || !same_stored_scope(store, &r.workspace, &t.workspace)? {
                return Err(denied("原话与记忆不属于同一成员和工作区"));
            }
            let entry = store.get_transcript(t.internal_id)?.ok_or_else(missing)?;
            if entry.forgotten || t.source_status != "active" {
                return Err(conflict("原话已不可用"));
            }
            mt::bind_memory_transcript_ref(
                store,
                id,
                t.internal_id,
                &t.source_uid,
                &t.source_version,
                &t.source_status,
                None,
                now,
            )?;
            Ok(
                json!({"id":obj_display(store,id)?,"transcriptId":t.display_id,"sourceVersion":t.source_version}),
            )
        }
        "maintenance_detect_stale" => {
            let g = mt::authorize_maintainer(store, &creds, "review", None, None, now)?;
            if g.scope_member.is_some() || g.scope_workspace.is_some() {
                return Err(denied("全库陈旧引用检查需要不限成员和工作区的复核授权"));
            }
            let hits = mt::detect_stale_transcript_references(store, now)?;
            let mut out = Vec::new();
            for h in hits {
                let tx =
                    sp::transcript_by_id(store, h.transcript_internal_id)?.map(|t| t.display_id);
                let memory = store
                    .get_object(h.memory_internal_id)?
                    .map(|o| o.display_id);
                out.push(json!({
                    "id":memory,
                    "transcriptId":tx,
                    "sourceUid":h.source_uid,
                }));
            }
            Ok(json!({"hits":out}))
        }
        "maintenance_branch_changed" => {
            any_grant(store, c, now)?;
            let t = resolve_transcript(store, "transcriptId", &a.s("transcriptId")?)?;
            authorize(store, c, "review", &t.member, &t.workspace, now)?;
            for id in sp::transcript_ref_memories(store, &t.source_uid)? {
                let r = mt::get_memory_review_state(store, id)?.ok_or_else(missing)?;
                authorize(store, c, "review", &r.member, &r.workspace, now)?;
            }
            let n =
                mt::mark_transcript_branch_changed(store, &t.source_uid, &a.s("branchId")?, now)?;
            Ok(json!({"marked":n}))
        }
        _ => Err(error(404, "unsupported-route", "不支持此维护操作")),
    }
}

fn commit(
    store: &mut MemoryStore,
    c: &MaintenanceContext,
    a: &Args,
    creds: &mt::MaintainerCredentials,
    now: i64,
) -> R<Value> {
    any_grant(store, c, now)?;
    let batch_id = a.s("batchId")?.trim().to_string();
    let kind = mt::MaintenanceTaskKind::from_str(&a.s("taskKind")?)?;
    let member = a.s("member")?;
    let requested_workspace = a.s("workspace")?;
    let decision_kind = decision(&a.s("decisionKind")?)?;
    let outputs: Vec<mt::MaintenanceOutput>=match a.0.get("outputs"){
        None=>vec![],
        Some(v)=>serde_json::from_value(v.clone()).map_err(|_|bad("outputs 需要 layer、body、sourceIds"))?,
    };
    let reason = a.s("reason")?.trim().to_string();
    let evidence = a.strings("evidenceRefs")?;
    if evidence.is_empty() {
        return Err(bad("evidenceRefs 至少需要一项依据"));
    }
    let raw_items = a.arr("items")?;
    if raw_items.is_empty() || raw_items.len() > item_limit(c, kind) {
        return Err(bad("items 数量超出允许范围"));
    }
    let mut requested = Vec::new();
    let mut seen = HashSet::new();
    for raw in raw_items {
        let m = raw.as_object().ok_or_else(|| bad("items 元素必须是对象"))?;
        if m.len() != 2 || !m.contains_key("id") || !m.contains_key("itemVersion") {
            return Err(bad("items 元素只能包含 id 和 itemVersion"));
        }
        let x = Args(m);
        let id = x.s("id")?;
        if !seen.insert(id.clone()) {
            return Err(bad("items 包含重复条目"));
        }
        requested.push((id, x.s("itemVersion")?));
    }

    let lease_id = a.s("leaseId")?;
    let fencing_token = a.i("fencingToken")?;

    if let Some(prev) = sp::completed_batch(store, &batch_id)? {
        authorize(
            store,
            c,
            kind.as_str(),
            &prev.bucket_member,
            &prev.bucket_workspace,
            now,
        )?;
        if prev.grant_id != creds.grant_id
            || prev.member != creds.member
            || prev.session_id != creds.session_id
        {
            return Err(conflict("batchId 已被使用"));
        }
        let workspace_matches = prev.bucket_workspace == requested_workspace
            || same_stored_scope(store, &prev.bucket_workspace, &requested_workspace)?;
        if prev.bucket_member != member
            || !workspace_matches
            || prev.task_kind != kind.as_str()
            || prev.decision_kind != decision_kind.as_str()
            || prev.reason != reason
            || prev.evidence_refs != evidence.join(",")
            || prev.item_count != requested.len() as i64
        {
            return Err(conflict("相同 batchId 的请求内容不一致"));
        }
        let exact=mt::exact_batch_items(store,&batch_id)?;
        if exact.len()!=requested.len() || exact.iter().zip(requested.iter()).any(|((display,item),(id,version))|display!=id || &item.item_version!=version){
            return Err(conflict("相同 batchId 的候选身份或版本不一致，或缺少精确旧收据"));
        }
        let record = mt::commit_with_outputs(
            store,
            &mt::CommitMaintenanceBatchRequest {
                batch_id,
                lease_id,
                fencing_token,
                credentials: creds.clone(),
                member,
                workspace: prev.bucket_workspace,
                task_kind: kind,
                decision_kind,
                reason,
                evidence_refs: evidence,
                items: exact.into_iter().map(|(_,item)|item).collect(),
                now_ms: now,
            },
            &outputs,
        )?;
        let mut receipt=batch_json(&record);
        receipt["outputIds"]=json!(mt::output_receipts(store,&record.batch_id)?);
        return Ok(receipt);
    }

    let workspace = bucket(store, c, &member, &requested_workspace, now)?;
    authorize(store, c, kind.as_str(), &member, &workspace, now)?;
    active_lease(store, c, a, now)?;
    let p = plan(store, c, kind, &member, &workspace, now)?;
    let mut planned: HashMap<String, mt::PlannedBatchItem> = HashMap::new();
    for item in p.items {
        let (id, _, available) = item_content(store, c, kind, item.item_id)?;
        if available {planned.insert(id, item);}
    }
    let mut items = Vec::new();
    let mut chars = 0usize;
    for (id, version) in requested {
        let item = planned
            .get(&id)
            .ok_or_else(|| conflict("批次条目不在当前维护计划中"))?;
        if item.item_version != version {
            return Err(conflict("批次条目版本已变化"));
        }
        chars = chars.saturating_add(item.char_count);
        items.push(item.clone());
    }
    if kind == mt::MaintenanceTaskKind::Extract && chars > c.policy.extract_batch_max_chars {
        return Err(bad("提取批次超过字符上限"));
    }
    let record = mt::commit_with_outputs(
        store,
        &mt::CommitMaintenanceBatchRequest {
            batch_id,
            lease_id,
            fencing_token,
            credentials: creds.clone(),
            member,
            workspace,
            task_kind: kind,
            decision_kind,
            reason,
            evidence_refs: evidence,
            items,
            now_ms: now,
        },
        &outputs,
    )?;
    let mut receipt=batch_json(&record);
    receipt["outputIds"]=json!(mt::output_receipts(store,&record.batch_id)?);
    Ok(receipt)
}

fn response(status: u16, value: Value) -> HttpResponse {
    HttpResponse {
        status,
        content_type: "application/json; charset=utf-8",
        body: value.to_string(),
        allow: None,
    }
}
fn http_result(r: R<Value>) -> HttpResponse {
    match r {
        Ok(v) => response(200, json!({"ok":true,"result":v})),
        Err(e) => response(e.status, e.value()),
    }
}

/// Returns None when the request belongs to the existing compatibility adapter.
pub fn handle_http(
    store: &mut MemoryStore,
    c: &MaintenanceContext,
    method: &str,
    target: &str,
    body: &str,
) -> Option<HttpResponse> {
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    let in_namespace = |p: &str| p == "/v2/maintenance" || p.starts_with("/v2/maintenance/");
    if matches!(path,"/tasks/create"|"/v2/tasks/create") {
        if !method.eq_ignore_ascii_case("POST"){
            let mut r=response(405,error(405,"method-not-allowed","仅支持 POST").value());
            r.allow=Some("POST");return Some(r);
        }
        if !query.is_empty() || target.contains('#'){return Some(http_result(Err(bad("任务创建不接受查询参数"))));}
        let result=(||->R<Value>{
            let value=parse_value(body)?;
            let input=value.as_object().ok_or_else(||bad("JSON 正文必须为对象"))?;
            execute(store,c,"maintenance_task_create",input)
        })();
        return Some(http_result(result));
    }
    if path == "/mcp" || path == "/v2/mcp" {
        if method.eq_ignore_ascii_case("POST") {
            if let Some(handled) = intercept_mcp(store, c, body) {
                if body.len() > cjson::MAX_REQUEST_BYTES || target.len() > 16_384 {
                    return Some(response(413, error(413, "too-large", "请求过大").value()));
                }
                return Some(match handled {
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
        }
        return None;
    }
    if !in_namespace(path) && !path.starts_with("/v2/maintenance#") {
        return None;
    }
    let result = (|| -> R<Option<Value>> {
        if body.len() > cjson::MAX_REQUEST_BYTES || target.len() > 16_384 {
            return Err(error(413, "too-large", "请求过大"));
        }
        if target.contains('#') {
            return Err(bad("请求目标不能包含片段"));
        }
        if !query.is_empty() {
            return Err(bad("维护接口不接受查询参数，请使用 JSON 正文"));
        }
        if path == "/v2/maintenance" {
            if !method.eq_ignore_ascii_case("GET") {
                return Ok(None);
            }
            if !body.trim().is_empty() {
                return Err(bad("GET 请求不接受正文"));
            }
            let operations: Vec<Value> = tools(c)
                .into_iter()
                .map(|t| {
                    let name = t["name"].as_str().unwrap_or("").to_string();
                    json!({
                        "name":name,
                        "method":"POST",
                        "path":format!("/v2/maintenance/{name}"),
                        "description":t["description"],
                        "inputSchema":t["inputSchema"],
                    })
                })
                .collect();
            return Ok(Some(json!({"operations":operations})));
        }
        let name = path.trim_start_matches("/v2/maintenance/");
        if !SPECS.iter().any(|s| s.name == name) {
            return Err(error(404, "unsupported-route", "不支持此维护操作"));
        }
        if !method.eq_ignore_ascii_case("POST") {
            return Ok(None);
        }
        let input = if body.trim().is_empty() {
            json!({})
        } else {
            parse_value(body)?
        };
        let input = input
            .as_object()
            .ok_or_else(|| bad("JSON 正文必须是对象"))?;
        execute(store, c, name, input).map(Some)
    })();
    Some(match result {
        Ok(None) => {
            let mut r = response(
                405,
                error(405, "method-not-allowed", "不支持的 HTTP 方法").value(),
            );
            r.allow = Some(if path == "/v2/maintenance" {
                "GET"
            } else {
                "POST"
            });
            r
        }
        Ok(Some(v)) => http_result(Ok(v)),
        Err(e) => http_result(Err(e)),
    })
}

fn validate_rpc(input: &str) -> Option<(Map<String, Value>, Option<Value>)> {
    let v = parse_value(input).ok()?;
    let m = v.as_object()?.clone();
    if m.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return None;
    }
    m.get("method")?.as_str()?;
    let id = match m.get("id") {
        Some(v @ (Value::String(_) | Value::Number(_))) => Some(v.clone()),
        Some(_) => return None,
        None => None,
    };
    match m.get("params") {
        None | Some(Value::Object(_)) => {}
        Some(_) => return None,
    }
    Some((m, id))
}

fn rpc_error(id: Value, code: i64, message: &str) -> String {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}).to_string()
}

/// Outer None means delegate the original request unchanged to the compatibility adapter.
pub(crate) fn intercept_mcp(
    store: &mut MemoryStore,
    c: &MaintenanceContext,
    input: &str,
) -> Option<Option<String>> {
    let (m, id) = validate_rpc(input)?;
    if m.get("method")?.as_str()? != "tools/call" {
        return None;
    }
    let empty = Map::new();
    let params = m.get("params").and_then(Value::as_object).unwrap_or(&empty);
    let outer = params.get("name")?.as_str()?;
    let (name, args) = if outer == "memory_call" {
        let args = params.get("arguments")?.as_object()?;
        let inner = args.get("tool")?.as_str()?;
        (inner, args.get("args"))
    } else {
        (outer, params.get("arguments"))
    };
    if !SPECS.iter().any(|s| s.name == name) {
        return None;
    }
    let Some(id) = id else {
        return Some(None);
    };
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
    if outer == "memory_call" {
        let outer_args = params.get("arguments").and_then(Value::as_object)?;
        if outer_args.keys().any(|k| k != "tool" && k != "args") {
            return Some(Some(rpc_error(
                id,
                -32602,
                "memory_call accepts tool and args",
            )));
        }
    }
    let args = match args {
        None => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Some(Some(rpc_error(id, -32602, "arguments must be an object"))),
    };
    let (payload, failed) = match execute(store, c, name, args) {
        Ok(v) => (json!({"ok":true,"result":v}), false),
        Err(e) => (e.value(), true),
    };
    Some(Some(
        json!({
            "jsonrpc":"2.0",
            "id":id,
            "result":{
                "content":[{"type":"text","text":payload.to_string()}],
                "structuredContent":payload,
                "isError":failed
            }
        })
        .to_string(),
    ))
}

pub fn augment_tools_list(c: &MaintenanceContext, input: &str, output: String) -> String {
    let Some((m, Some(_))) = validate_rpc(input) else {
        return output;
    };
    if m.get("method").and_then(Value::as_str) != Some("tools/list") {
        return output;
    }
    let Ok(mut v) = serde_json::from_str::<Value>(&output) else {
        return output;
    };
    if let Some(list) = v
        .get_mut("result")
        .and_then(|r| r.get_mut("tools"))
        .and_then(Value::as_array_mut)
    {
        list.extend(tools(c));
        v.to_string()
    } else {
        output
    }
}

pub fn dispatch_http(
    store: &mut MemoryStore,
    caller: console_memory_v2::compat::CompatCaller,
    c: &MaintenanceContext,
    method: &str,
    target: &str,
    body: &str,
) -> HttpResponse {
    if let Some(r) = handle_http(store, c, method, target, body) {
        return r;
    }
    let mut adapter = console_memory_v2::compat::CompatAdapter::new(store, caller);
    let mut r = adapter.handle_http(console_memory_v2::compat::HttpRequest {
        method,
        target,
        body,
    });
    let path = target.split_once('?').map(|(p, _)| p).unwrap_or(target);
    if method.eq_ignore_ascii_case("POST")
        && (path == "/mcp" || path == "/v2/mcp")
        && r.status == 200
    {
        r.body = augment_tools_list(c, body, r.body);
    }
    r
}

pub fn dispatch_mcp(
    store: &mut MemoryStore,
    caller: console_memory_v2::compat::CompatCaller,
    c: &MaintenanceContext,
    input: &str,
) -> Option<String> {
    if let Some(r) = intercept_mcp(store, c, input) {
        return r;
    }
    let mut adapter = console_memory_v2::compat::CompatAdapter::new(store, caller);
    adapter
        .handle_mcp(input)
        .map(|out| augment_tools_list(c, input, out))
}

/// The dedicated profile is bound to the operator credential, never to a chat thread.
/// Rotating/removing that credential invalidates access. Never revive a revoked grant.
pub(crate) fn profile_request(store:&mut MemoryStore,(member,grant):(String,String),name:&str,body:&str)->HttpResponse{
    http_result((||->R<Value>{
        sp::ensure_readable(store)?;
        let value=parse_value(body)?;
        let input=value.as_object().ok_or_else(||bad("JSON 正文必须为对象"))?;
        let session=format!("mcp-{grant}");
        mt::init_lane2_maint(store)?;
        let existing:bool=store.core().query_row(
            "SELECT EXISTS(SELECT 1 FROM lane2_maintainer_grants WHERE grant_id=?1)",
            [&grant],|r|r.get(0)).map_err(MemoryError::from)?;
        if !existing{
            let now=sp::now_ms(store);
            mt::grant_maintainer(store,&mt::MaintainerGrantInput{
                grant_id:grant.clone(),member:member.clone(),allowed_session_id:session.clone(),
                scope_member:None,scope_workspace:None,
                allowed_actions:["lease","extract","draft_fallback","consolidate","review"].map(String::from).to_vec(),
                granted_by:"local-maintenance-profile".into(),granted_at_ms:now,expires_at_ms:None,
            })?;
        }
        let mut ctx=MaintenanceContext::for_member(&member).with_permissions(true,false,false);
        ctx.maintainer_grant=Some(grant);
        ctx.maintainer_session=Some(session);
        ctx.dedicated_profile=true;
        execute(store,&ctx,name,input)
    })())
}
