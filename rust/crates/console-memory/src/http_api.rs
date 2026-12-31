use crate::buckets::{self, canonical_agent};
use crate::db::{ensure_handover_id_floor, open_sqlite, MemoryPaths, HANDOVER_ID_FLOOR};
use crate::domain::{
    classify_domain, domain_of_category, handover_workspace_from_row,
    handover_workspace_label,
};
use crate::emotion;
use crate::inject::{decide_reinject, inject_version, select_injections};
use crate::notices;
use crate::pool;
use crate::readonly;
use crate::tasks;
use crate::toolcalls;
use crate::transcript;
use crate::unified_recall;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use axum::{Json, Router};
use base64::Engine;
use chrono::Utc;
use console_shared::address::address_template;
use console_shared::env::{constant_time_eq, read_internal_token};
use console_shared::identity::{is_valid_agent_id, normalize_agent_id};
use rand::Rng;
use rusqlite::{params, Connection};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

fn lock_poisoned_resp(label: &str) -> Response {
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "ok": false, "error": "lock-poisoned", "detail": label })),
    )
        .into_response()
}

fn lock_poisoned_json(label: &str) -> Json<Value> {
    Json(json!({ "ok": false, "error": "lock-poisoned", "detail": label }))
}

macro_rules! lock_resp {
    ($mutex:expr, $label:expr) => {
        match $mutex.lock() {
            Ok(g) => g,
            Err(_) => return lock_poisoned_resp($label),
        }
    };
}

macro_rules! lock_json {
    ($mutex:expr, $label:expr) => {
        match $mutex.lock() {
            Ok(g) => g,
            Err(_) => return lock_poisoned_json($label),
        }
    };
}

#[derive(Clone)]
pub struct MemoryState {
    pub paths: MemoryPaths,
    pub main_db: Arc<Mutex<Connection>>,
    pub handover_db: Arc<Mutex<Connection>>,
    pub transcript_db: Arc<Mutex<Connection>>,
    pub started_at: i64,
    pub internal_token_env: String,
    pub vector_graph_cache: Arc<Mutex<readonly::VectorGraphCache>>,
    pub unified_recall_sessions: Arc<Mutex<unified_recall::UnifiedRecallSessionStore>>,
}

impl MemoryState {
    pub fn open(paths: MemoryPaths) -> rusqlite::Result<Self> {
        let main_db = open_sqlite(&paths.main_db())?;
        transcript::ensure_transcript_refs_table(&main_db)?;
        let handover_db = open_sqlite(&paths.handover_db())?;
        let transcript_db = transcript::open_transcript_sqlite(&paths.transcript_db())?;
        ensure_handover_id_floor(&handover_db, HANDOVER_ID_FLOOR);
        let internal_token_env = std::env::var("CONSOLE_INTERNAL_TOKEN").unwrap_or_default();
        Ok(Self {
            paths,
            main_db: Arc::new(Mutex::new(main_db)),
            handover_db: Arc::new(Mutex::new(handover_db)),
            transcript_db: Arc::new(Mutex::new(transcript_db)),
            started_at: Utc::now().timestamp_millis(),
            internal_token_env,
            vector_graph_cache: Arc::new(Mutex::new(readonly::VectorGraphCache::default())),
            unified_recall_sessions: Arc::new(Mutex::new(unified_recall::UnifiedRecallSessionStore::new())),
        })
    }

    fn expected_internal_token(&self) -> String {
        if !self.internal_token_env.is_empty() {
            return self.internal_token_env.clone();
        }
        read_internal_token(&self.paths.data_root)
    }

    fn verify_internal_token(&self, headers: &HeaderMap) -> bool {
        let want = self.expected_internal_token();
        if want.is_empty() {
            return false;
        }
        let got = headers
            .get("x-console-internal")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        !got.is_empty() && constant_time_eq(got, &want)
    }
}

fn resolve_author(headers: &HeaderMap) -> (Option<String>, Option<String>) {
    let raw_id = headers
        .get("x-mem3-agent")
        .and_then(|v| v.to_str().ok())
        .map(normalize_agent_id)
        .filter(|s| !s.is_empty());
    let name = headers
        .get("x-mem3-agent-name-b64")
        .and_then(|v| v.to_str().ok())
        .and_then(|b64| base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok())
        .and_then(|bytes| String::from_utf8(bytes).ok())
        .filter(|s| !s.trim().is_empty());
    (raw_id, name)
}

/// Resolve the display name at write time, independent of a long-lived MCP
/// client's cached header. The member card never changes the author ID.
fn resolve_write_author(
    data_root: &std::path::Path,
    headers: &HeaderMap,
) -> (Option<String>, Option<String>) {
    let (id, header_name) = resolve_author(headers);
    let Some(id) = id else {
        return (None, None);
    };
    let profile_name = std::fs::read(data_root.join("desktop").join("member-profiles.json"))
        .ok()
        .and_then(|raw| serde_json::from_slice::<Value>(&raw).ok())
        .and_then(|profiles| {
            profiles.get(&id)?.get("nick")?.as_str().map(str::trim)
                .filter(|s| !s.is_empty()).map(str::to_owned)
        });
    let name = profile_name.or_else(|| {
        console_shared::store::ControlStore::new(data_root).get_agent(&id)
            .map(|agent| agent.host_name.trim().to_owned())
            .filter(|name| !name.is_empty())
    }).or(header_name).unwrap_or_else(|| id.clone());
    (Some(id), Some(name))
}

/// Exact Node.js authorization rule for `/bucket/*` and `/agent/budget`:
///   - If `?agentId=` or `?agent=` is specified: MUST provide valid `x-console-internal` (else 403 `internal-token-required`),
///     and normalized id must be valid (else 400 `invalid-agent-id`).
///   - Otherwise: MUST provide valid `x-mem3-agent` header (else 400 `no-identity`).
///   - NEVER reads `body.agentId`.
fn authorize_scoped_agent(
    st: &MemoryState,
    headers: &HeaderMap,
    q: &HashMap<String, String>,
    purpose_label: &str,
) -> Result<String, Response> {
    let qs_agent = q
        .get("agentId")
        .or_else(|| q.get("agent"))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    if let Some(raw_qs) = qs_agent {
        if !st.verify_internal_token(headers) {
            return Err((
                StatusCode::FORBIDDEN,
                Json(json!({
                    "ok": false,
                    "code": "internal-token-required",
                    "error": format!("点名读写别人的{purpose_label}需要内部凭条（x-console-internal）；读写自己的只需 x-mem3-agent"),
                })),
            )
                .into_response());
        }
        let norm = normalize_agent_id(raw_qs);
        if !is_valid_agent_id(&norm) {
            return Err((
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "code": "invalid-agent-id",
                    "error": format!("?agentId= 算不出合法 id：{raw_qs:?}"),
                })),
            )
                .into_response());
        }
        return Ok(norm);
    }

    let hdr_raw = headers
        .get("x-mem3-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let me = normalize_agent_id(hdr_raw);
    if hdr_raw.is_empty() || !is_valid_agent_id(&me) {
        return Err((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "no-identity",
                "error": format!("{purpose_label}要有主人：要么带 x-mem3-agent（自己的），要么用 ?agentId= 加内部凭条（读写别人的）"),
            })),
        )
            .into_response());
    }
    Ok(me)
}

fn maintenance_author(st: &MemoryState, headers: &HeaderMap) -> Result<String, Response> {
    let raw = headers.get("x-mem3-agent").and_then(|v| v.to_str().ok()).unwrap_or("");
    let deny = || (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"maintenance-auth-required","error":"维护接口未获授权"}))).into_response();
    if !is_valid_agent_id(raw) { return Err(deny()); }
    match tasks::maintenance_auth(&st.paths.data_root) {
        Ok(None) => Ok(raw.to_owned()),
        Ok(Some(auth)) => {
            let got = headers.get("x-console-maintenance-token").and_then(|v| v.to_str().ok()).unwrap_or("");
            if raw == auth.agent_id && !got.is_empty() && constant_time_eq(got,&auth.token) {
                Ok(raw.to_owned())
            } else { Err(deny()) }
        }
        Err(_) => Err(deny()),
    }
}

async fn legacy_maintenance_guard(
    State(st): State<MemoryState>, req: axum::extract::Request, next: axum::middleware::Next,
) -> Response {
    if urlencoding::decode(req.uri().path()).is_ok_and(|path|path.contains("/tasks/extract-history-")) {
        return (StatusCode::GONE,Json(json!({"ok":false,"code":"legacy-maintenance-retired","error":"historical episodic review requires strict /maint/*"}))).into_response();
    }
    match tasks::maintenance_auth(&st.paths.data_root) {
        Ok(None) => next.run(req).await,
        _ => (StatusCode::GONE, Json(json!({"ok":false,"code":"legacy-maintenance-retired","error":"旧维护执行入口已停用，请使用 /maint/*"}))).into_response(),
    }
}

async fn maintenance_admin_guard(
    State(st): State<MemoryState>, req: axum::extract::Request, next: axum::middleware::Next,
) -> Response {
    if matches!(tasks::maintenance_auth(&st.paths.data_root), Ok(None)) || st.verify_internal_token(req.headers()) {
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"internal-token-required","error":"此手动维护操作需要管理端授权"}))).into_response()
    }
}

async fn maintenance_material_guard(
    State(st): State<MemoryState>, req: axum::extract::Request, next: axum::middleware::Next,
) -> Response {
    if matches!(tasks::maintenance_auth(&st.paths.data_root), Ok(None)) || st.verify_internal_token(req.headers())
        || maintenance_author(&st,req.headers()).is_ok() {
        next.run(req).await
    } else {
        (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"maintenance-auth-required","error":"维护材料未获授权"}))).into_response()
    }
}

async fn internal_token_guard(
    State(st): State<MemoryState>, req: axum::extract::Request, next: axum::middleware::Next,
) -> Response {
    if st.verify_internal_token(req.headers()) {
        next.run(req).await
    } else {
        (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "internal-token-required",
                "error": "数据库管理与历史回滚接口需要内部管理凭条（x-console-internal）",
            })),
        )
            .into_response()
    }
}

// Public task dashboard shows progress, not private task material/results.
fn redact_task_material(task: &mut Value) {
    if let Some(o) = task.as_object_mut() {
        for key in ["candidates", "result", "error", "lastError"] { o.remove(key); }
    }
}

pub fn build_router(state: MemoryState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/stats", get(stats))
        .route("/inject", get(handle_inject).post(handle_inject))
        .route("/recall", get(handle_recall).post(handle_recall))
        .route("/recall/unified", post(handle_recall_unified))
        .route("/recall/unified/confirm", post(handle_recall_unified_confirm))
        .route("/recall/unified/status", get(handle_recall_unified_status))
        .route("/recall/unified/host-settings", get(handle_recall_host_settings_get).post(handle_recall_host_settings_post))
        .route("/events", get(handle_events_list))
        .route("/episodic", get(handle_episodic_list))
        .route("/episodic/draft", post(handle_episodic_draft))
        .route("/scoped-recall", get(handle_scoped_recall).post(handle_scoped_recall))
        // ⚠️ 2026-12-06 修（结构比对发现，真差异）：`/find` 原来**直接指向 handle_recall**。
        //    正本里它们是两套东西：
        //      · `/recall` → 给"注入"用（简短、带 `<memory-recall>` 块）
        //      · `/find`   → 给"人搜东西"用（tier 加权、双路加成 ★、一跳扩展、沉底嫌疑、耗时）
        //    两者的错误文案也不同：/find 是 `{"ok":false,"error":"缺少 q（查询词）"}`，
        //    /recall 是 `{"error":"query 必填"}`。
        .route("/find", get(handle_find).post(handle_find))
        .route("/get", get(handle_get))
        .route("/list", get(handle_list))
        .route("/remember", post(handle_remember))
        .route("/write", post(handle_write))
        .route("/save", post(handle_remember))
        .route("/edit", post(handle_edit))
        .route("/pool", get(handle_pool_get).post(handle_pool_post))
        .route("/pool/stats", get(handle_pool_stats))
        .route("/account/open", post(handle_account_open))
        .route("/agent/budget", get(handle_agent_budget_get).post(handle_agent_budget_post))
        .route("/agents", get(handle_agents))
        .route("/bucket/:which", get(handle_bucket_default).post(handle_bucket_save))
        .route("/bucket/:which/:action", get(handle_bucket_action).post(handle_bucket_action))
        .route("/tasks", get(handle_tasks_list))
        .route("/tasks/create", post(handle_tasks_create))
        .route("/tasks/:id", get(handle_tasks_get))
        .route("/transcript/ingest", post(handle_transcript_ingest))
        .route("/transcript/session-status", post(handle_transcript_session_status))
        .route("/transcript/search", get(handle_transcript_search).post(handle_transcript_search))
        .route("/transcript/context", get(handle_transcript_context).post(handle_transcript_context))
        .route("/maint/status", get(handle_maint_status))
        .route("/maint/category-register", post(handle_maint_category_register))
        .route("/maint/static-reclassify", post(handle_maint_static_reclassify))
        .route("/maint/claim", post(handle_maint_claim))
        .route("/maint/static-merge", post(handle_maint_static_merge))
        .route("/maint/apply", post(handle_maint_apply))
        .route("/nightly", get(handle_nightly).post(handle_nightly))
        // ⚠️ 2026-12-06 补：沉降机制（正本 `lib/protocol/lifecycle.mjs`）。
        //    这块原来整块缺失 —— 记忆只会在库里躺着，永远不会因为"很久没被用到"
        //    而沉淀，也永远不会因为"刚被看过"而回血。不报错，只是分层永远停在
        //    入库那一刻的样子。
        .route("/lifecycle", get(handle_lifecycle))
        .route("/lifecycle/config", get(handle_lifecycle_config_get).post(handle_lifecycle_config_post))
        // ⚠️ 2026-12-06 补：里程（正本 `lib/protocol/uptime.mjs`）。
        //    "里程＝后端真在跑的时间；关了就停、再开接着涨。墙钟不参与沉降"——用户 2026-11-03 定。
        .route("/uptime", get(handle_uptime))
        // ⚠️ 2026-12-06 补：缓冲区（给子代理取料 + 收消化结果）。
        //    这是**唯一**能让条目离开缓冲区的口，源条目只改 status 不真删。
        .route("/buffer", get(handle_buffer))
        // ⚠️ 2026-12-06 补：老条目发现（正本 `lib/items.mjs` 的 `listStale`）。
        //    用户 2026-10-31：「翻到过期的就该去改，所以得能先把老的捞出来」。
        .route("/stale", get(handle_stale))
        // ⚠️ 2026-12-06 补：待提炼候选簇（正本 `index.mjs` 的 `/pending`）。
        //    ⚠️ 类目 ≠ 簇：类目内还要按标题 bigram Jaccard 贪心聚类。
        //       实测「项目流水」926 条会被当成一个簇，但它们讲的是互不相干的事。
        .route(
            "/pending",
            get(handle_pending).route_layer(axum::middleware::from_fn_with_state(
                state.clone(),
                maintenance_material_guard,
            )),
        )
        // ⚠️ 2026-12-06 补：合并（正本 `lib/items.mjs` 的 `consolidateItems`）。
        //    源条目只改 status 不真删，可以 /edit 改回。默认 dryRun。
        // ⚠️ 2026-12-06 补：附件（正本 `lib/attachments.mjs`）。
        //    附件不写进 body，导出时动态渲染 —— 这样改附件不用重算向量。
        .route("/attach/list", get(handle_attach_list))
        .route("/attach/remove", post(handle_attach_remove))
        .route("/attach/gc", post(handle_attach_gc))
        // ⚠️ 2026-12-06 补：导出与类目说明（正本 `lib/exports.mjs`）。
        //    这些产物是**给人看的**；读内容一律走 /get，不直接读文件。
        .route("/export", post(handle_export))
        .route("/describe", get(handle_describe).post(handle_describe))
        // ⚠️ 2026-12-06 补：常驻层寿命分析（正本 `lib/protocol/resident.mjs`）。
        //    需要读**外部** memento 库做交叉分析，拿不到就如实报缺哪个文件。
        .route("/resident", get(handle_resident))
        .route("/emotion2/round", post(handle_emo2_round))
        .route("/emotion2/event", post(handle_emo2_event))
        .route("/emotion2/state", get(handle_emo2_state))
        .route("/emotion2/agents", get(handle_emo2_agents))
        .route("/emotion2/model", get(handle_emo2_model))
        .route("/emotion", get(handle_emo2_state))
        .route("/checkup", get(handle_checkup).post(handle_checkup))
        // ⚠️ 2026-12-06 修（结构比对发现，真差异）：
        //    `/tree` 和 `/catalog` 原来都**误挂到 `handle_list` 上**。
        //    在 `/list` 加上"三选一否则 400"的校验之后，这两条也跟着一起 400 了
        //    —— 实测 Node 200 / Rust 400。
        //    它们是**独立接口**，各有各的正本（`/catalog` → `buildCatalog`，
        //    `/tree` → `tree.mjs` 的 `ls`），不该共用 `/list` 的处理函数。
        .route("/tree", get(handle_tree))
        .route("/catalog", get(handle_catalog).post(handle_catalog))
        // ───────────────────── 只读接口（正本 backend/memory/service/index.mjs）─────────────────────
        // ⚠️ 这一批全部是**只读**：不改库、不改文件、不建表（唯一例外见下面 /audit 的说明）。
        //    实现集中在 `readonly.rs`，每条都标了正本行号。字段名/状态码/奇怪的格式
        //    都是照抄 —— 详细的"为什么"写在 `readonly.rs` 对应的函数头上。
        .route("/card", get(handle_card))
        .route("/where", get(handle_where))
        .route("/write-spec", get(handle_write_spec))
        .route("/timeline", get(handle_timeline))
        .route("/logs", get(handle_logs))
        .route("/audit", get(handle_audit))
        .route("/vectors", get(handle_vectors))
        // `/vector-graph`：桌面端向量图谱的真实语义布局（PCA 坐标 + 余弦近邻边）
        .route("/vector-graph", get(handle_vector_graph))
        .route("/retrievers", get(handle_retrievers))
        .route("/selfrecall", get(handle_selfrecall))
        // ─────────────────── 热度 / 遗忘曲线 / 多维检索 / 向量回填（正本见各模块）───────────────────
        // ⚠️ `/heat` `/forgetting` 走 `heat.rs`：那两个数（strength / recallNow / 半衰期）
        //    是 FSRS-6 公式的输出，必须与 ts-fsrs 逐位对齐，不能"按论文推一遍"。
        .route("/heat", get(handle_heat))
        .route("/forgetting", get(handle_forgetting))
        // ⚠️ `/multi` 走 `multi.rs`：四组结果来自三种不同量纲的检索路，
        //    正本为它们定的规矩（池子不进、superseded 分区、事实题跳过向量）逐条照抄。
        .route("/multi", get(handle_multi).post(handle_multi))
        // ⚠️ `/embed/backfill` 与 `/reload` 只认 POST（正本 `req.method === 'POST'`）——
        //    放开 GET 会让"误点一个链接"变成一次全库重算。
        //
        // ⚠️ 用 `any(...)` 而不是 `post(...)`，是照抄正本的**方法语义**：
        //    `index.mjs` 是"先判 path、再判 method"的大 if 链，所以 `GET /reload`
        //    不会停在"方法不对"，它会一路掉到末尾那条
        //    `404 {error:'not found', path}`。而 axum 对"路径存在但方法不对"
        //    默认回 **405** —— 状态码就不一样了。方法判断放在 handler 里。
        .route("/embed/backfill", any(handle_embed_backfill))
        .route("/reload", any(handle_reload))
        // ─────────── 注入成本 / 冻结快照 / 维护提醒 / Marvis 队列 / 云同步 / 真删 / 域同步 ───────────
        // 正本：`index.mjs` 的 `/budget`(680) `/snapshot`(347)
        //       `/marvis/*`(2386) `/remember/classify`(2458) `/remind`(1930)
        //       `/remove`(2084) `/domain/sync`(2656)。
        //
        // ⚠️ 两条**只认特定方法**的，必须在 handler 里判方法而不是靠 `post(...)`：
        //    `POST /remove`、`POST /marvis/pack` 在正本里带 `req.method === 'POST'` 守卫，
        //    别的方法会一路掉到块尾那条 `404 {error:'not found', path}`；
        //    用 `post()` 注册的话 axum 会回 **405**，状态码就不一样了。
        //    （理由与上面 `/reload` 那段同源。）
        //
        // ⚠️ `/snapshot` `/remind` `/budget` `/remember/classify` `/domain/sync`
        //    `/marvis/status` `/marvis/result` 在正本里**没有**方法守卫 ——
        //    任何方法都照常处理，所以这里用 `any(...)`。
        .route("/budget", any(handle_budget))
        .route("/snapshot", any(handle_snapshot))
        .route("/remove", any(handle_remove))
        .route("/remember/classify", any(handle_remember_classify))
        .route("/domain/sync", any(handle_domain_sync))
        .route("/marvis/pack", any(handle_marvis_pack))
        .route("/marvis/status", any(handle_marvis_status))
        .route("/marvis/result", any(handle_marvis_result))
        // ──────────────── 工具调用留痕 / 工具经验候选 / 系统通知 ────────────────
        // 正本＝旧 Node `lib/toolcalls.mjs`、`lib/lessons.mjs`、`lib/protocol/tasks.mjs`。
        //
        // ⚠️ 这里全部用 `any(...)` 而不是 `get(...).post(...)`，**是照抄正本的方法语义**：
        //    正本这几条里，只有 `/tool_calls/prune`、`/tool_lessons/analyze`、
        //    `/tool_lessons/review`、`/tool_lessons/link`、`/notices/ack` 带
        //    `req.method === 'POST'` 守卫（其余方法会落到块尾那条 **404**）；
        //    而 `/tool_calls`、`/tool_calls/stats`、`/tool_lessons`、`/notices/pending`、
        //    `/notices/undelivered` **没有**方法守卫 —— 任何方法都照常处理。
        //    用 `get()` 注册的话，PUT/PATCH 会被 axum 回 **405**，而正本回 200 ⇒ 不等价。
        //    方法判断放在各自的 handler 里，见各函数头注。
        //
        // ⚠️ 这两组路由都**不在** `/tasks` 那个前缀块下面（正本 2026-11-18 实撞过：
        //    写进 `/tasks` 块里会被块条件吃掉，全部落到 404，症状是"写的时候说留下了、
        //    查的时候永远 0 条"）。这里是平级的独立路由。
        .route("/tool_calls", any(toolcalls::handle_tool_calls))
        .route("/tool_calls/stats", any(toolcalls::handle_tool_calls_stats))
        .route("/tool_calls/prune", any(toolcalls::handle_tool_calls_prune))
        .route("/tool_lessons", any(toolcalls::handle_lessons_list))
        .route("/tool_lessons/analyze", any(toolcalls::handle_lessons_analyze))
        .route("/tool_lessons/review", any(toolcalls::handle_lessons_review))
        .route("/tool_lessons/link", any(toolcalls::handle_lessons_link))
        .route("/notices/pending", any(notices::handle_notices_pending))
        .route("/notices/ack", any(notices::handle_notices_ack))
        .route("/notices/undelivered", any(notices::handle_notices_undelivered))
        .merge(Router::new()
        .route("/tasks/expire", post(handle_tasks_expire))
        .route("/tasks/notify/pending", get(handle_tasks_notify_pending))
        .route("/tasks/notify/claim", post(handle_tasks_notify_claim))
        .route("/tasks/notify/:id", post(handle_tasks_notify_mark))
        .route("/tasks/notify/:id/pause", post(handle_tasks_notify_pause))
        .route("/tasks/:id/prompt", get(handle_tasks_prompt))
        .route("/tasks/:id/claim", post(handle_tasks_claim))
        .route("/tasks/:id/renew", post(handle_tasks_renew))
        .route("/tasks/:id/submit", post(handle_tasks_submit))
        .route("/tasks/:id/apply", post(handle_tasks_apply))
        .route("/tasks/:id/complete", post(handle_tasks_complete))
        .route("/tasks/:id/fail", post(handle_tasks_fail))
        .route("/tasks/:id/cancel", post(handle_tasks_cancel))
        .route("/buffer/digested", post(handle_buffer_digested))
        .route("/consolidate", post(handle_consolidate))
        .route("/remind", any(handle_remind))
            .route_layer(axum::middleware::from_fn_with_state(state.clone(), legacy_maintenance_guard)))
        .merge(Router::new()
        .route("/revive/set", post(handle_revive_set))
        .route("/revive/clear", post(handle_revive_clear))
            .route_layer(axum::middleware::from_fn_with_state(state.clone(), maintenance_admin_guard)))
        .merge(Router::new()
        .route("/dream/pending", get(handle_dream_pending))
        .route("/revive", get(handle_revive_list))
            .route_layer(axum::middleware::from_fn_with_state(state.clone(), maintenance_material_guard)))
        .merge(Router::new()
        .route("/db/overview", get(handle_db_overview))
        .route("/db/check", post(handle_db_check))
        .route("/db/snapshots", get(handle_db_snapshots_list).post(handle_db_snapshots_create))
        .route("/db/snapshots/restore", post(handle_db_snapshots_restore))
        .route("/db/snapshots/delete", post(handle_db_snapshots_delete))
        .route("/db/cleanup", post(handle_db_cleanup))
        .route("/db/history/recent", get(handle_db_history_recent))
        .route("/items/:id/history", get(handle_item_history_list))
        .route("/items/:id/history/restore", post(handle_item_history_restore))
            .route_layer(axum::middleware::from_fn_with_state(state.clone(), internal_token_guard)))
        .with_state(state)
}

fn embedding_status(st:&MemoryState)->Value {
    let root=models_root_of(st);
    let runtime=crate::encoder::status(&st.paths.data_root,&root);
    let index=match st.main_db.lock() {
        Ok(g) => crate::embedding_migration::index_state(&g),
        Err(_) => return json!({ "ok": false, "error": "lock-poisoned", "detail": "main_db" }),
    };
    let dim=runtime["loaded"]["dimension"].as_u64().filter(|d|*d>0).or_else(||index.as_ref().map(|(_,d)|*d as u64).filter(|d|*d>0));
    let loaded=runtime["modelFiles"]=="ok" && runtime["loaded"].get("error").is_none();
    json!({"loaded":loaded,"dim":dim.unwrap_or(0),"maxLen":crate::encoder::MAX_LEN,"runtime":runtime,
          "indexFingerprint":index.map(|(f,_)|f)})
}

async fn health(State(st): State<MemoryState>) -> Json<Value> {
    // ⚠️ 条目数不在这里算 —— 正本 health 没有那几个字段（要看统计走 `/stats`）。
    Json(json!({
        "ok": true,
        "service": "memory3",
        // ⚠️ 2026-12-06 补（结构比对发现）：正本 health 还有这几个字段，
        //    前端/探针按 `model.loaded` 判"模型加载了没"、按 `db` 看它到底读的哪个库。
        //    少了它们，探活只能知道"服务活着"，不知道"它读对库了没"。
        "version": "0.1.0",
        "model": embedding_status(&st),
        "db": st.paths.main_db().to_string_lossy(),
        "root": st.paths.memory_dir.parent().map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
        "pid": std::process::id(),
        "dataRoot": st.paths.memory_dir.to_string_lossy(),
        "uptimeMs": Utc::now().timestamp_millis() - st.started_at,
        // ⚠️ 2026-12-06：`items` / `handoverItems` / `handoverSplit` 是我自己加的
        //    （看起来有用，但正本没有）。结构比对里它们是"rust 独有"的键。
        //    要做到**与 Node 完全等价**就不能留 —— 前端若按"有这个键"做分支，
        //    两个版本行为会不一样。条目数看 `/stats`（那儿本来就是正本的字段）。
        //
        //    保留的理由不是"没人看"，而是"契约要一样"。
    }))
}

/// `/stats` —— 库的统计。
///
/// ⚠️ 2026-12-06 修（结构比对发现，真差异）：这里原来直接 `health(State(st)).await`，
///    于是 `/stats` 回的是 **health 的内容**（`{ok,service,pid,dataRoot,...}`），
///    跟正本完全是两回事。正本回的是
///    `{items,vectors,categories,archived,superseded,active,handover,memory,memoryActive,dbSizeMB,model}`。
async fn stats(State(st): State<MemoryState>) -> Json<Value> {
    let (mut body, db_path) = {
        let db = lock_json!(st.main_db, "main_db");
        (crate::statsmod::db_stats(&db), st.paths.main_db())
    };
    // 库文件大小（MB）
    if let Some(o) = body.as_object_mut() {
        o.insert(
            "dbSizeMB".into(),
            json!(crate::statsmod::db_size_mb(&db_path)),
        );
        // `model`：与正本同形（是否加载 / 维度 / 最大长度）
        o.insert("model".into(), embedding_status(&st));
    }
    Json(body)
}

async fn handle_inject(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let (hdr_agent, _) = resolve_author(&headers);
    let agent_id = hdr_agent
        .or_else(|| q.get("agentId").cloned())
        .or_else(|| b.get("agentId").and_then(|v| v.as_str()).map(String::from))
        .map(|s| canonical_agent(Some(&s)))
        .unwrap_or_else(|| buckets::DEFAULT_AGENT.to_string());

    let since = q
        .get("since")
        .cloned()
        .or_else(|| b.get("since").and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_default();
    let ctx_tokens = q
        .get("ctxTokens")
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| b.get("ctxTokens").and_then(|v| v.as_u64()))
        .unwrap_or(0);
    let prev_ctx_tokens = q
        .get("prevCtxTokens")
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| b.get("prevCtxTokens").and_then(|v| v.as_u64()))
        .unwrap_or(0);
    let budget_override = q
        .get("budgetChars")
        .and_then(|s| s.parse::<usize>().ok())
        .or_else(|| b.get("budgetChars").and_then(|v| v.as_u64()).map(|n| n as usize));

    let db = lock_json!(st.main_db, "main_db");
    let version = inject_version(&db, &st.paths, &agent_id);
    let decision = decide_reinject(&since, &version, ctx_tokens, prev_ctx_tokens, 0.8);
    if decision["needInject"].as_bool() == Some(false) {
        return Json(json!({
            "ok": true,
            "agentId": agent_id,
            "version": version,
            "needInject": false,
            "reason": decision["reason"],
            "text": "",
        }));
    }
    let mut sel = select_injections(&db, &st.paths, &agent_id, budget_override);
    if let Some(obj) = sel.as_object_mut() {
        obj.insert("ok".into(), json!(true));
        obj.insert("agentId".into(), json!(agent_id));
        obj.insert("version".into(), json!(version));
        obj.insert("needInject".into(), json!(true));
        obj.insert("reason".into(), decision["reason"].clone());
    }
    Json(sel)
}

fn score_lexical(query: &str, title: &str, summary: &str, body: &str, category: &str) -> f64 {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return 0.1;
    }
    let tl = title.to_lowercase();
    let sl = summary.to_lowercase();
    let bl = body.to_lowercase();
    let cl = category.to_lowercase();

    let mut score = 0.0;
    if tl.contains(&q) {
        score += 10.0;
    }
    if sl.contains(&q) {
        score += 6.0;
    }
    if cl.contains(&q) {
        score += 4.0;
    }
    if bl.contains(&q) {
        score += 3.0;
    }
    for tok in q.split_whitespace().filter(|t| !t.is_empty()) {
        if tl.contains(tok) {
            score += 3.0;
        }
        if sl.contains(tok) {
            score += 2.0;
        }
        if bl.contains(tok) {
            score += 1.0;
        }
    }
    let chars: Vec<char> = q.chars().filter(|c| !c.is_whitespace()).collect();
    if chars.len() >= 2 && score == 0.0 {
        let mut hits = 0usize;
        let total = chars.len() - 1;
        for w in chars.windows(2) {
            let bg: String = w.iter().collect();
            if tl.contains(&bg) || sl.contains(&bg) || bl.contains(&bg) {
                hits += 1;
            }
        }
        if hits > 0 {
            score += (hits as f64 / total as f64) * 5.0;
        }
    }
    score
}

pub(crate) fn query_db_items(
    db: &Connection,
    q: &str,
    mine_author: Option<&str>,
    workspace_filter: Option<&str>,
    latest_only: bool,
    is_handover_db: bool,
) -> Vec<(f64, bool, Value)> {
    let now_ms = Utc::now().timestamp_millis();
    let revive_ids: std::collections::HashSet<i64> = db
        .prepare("SELECT item_id FROM revive_window WHERE until > ?")
        .ok()
        .and_then(|mut s| {
            s.query_map(params![now_ms], |r| r.get::<_, i64>(0))
                .ok()
                .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default();

    // ⚠️ `source_space` 走 `pool::space_col`：极简 items 表的库没有这一列，
    //    写死会让 `/recall`+`/find` 整条挂掉。缺列时求值成 NULL。
    let sql = format!(
        r#"
        SELECT id, title, category, COALESCE(summary,''), COALESCE(summary_head,''), COALESCE(body,''),
               status, version, COALESCE(domain,'memory'), COALESCE(mtime,''), author_id, author_name,
               COALESCE(workspace_key,''), indexed_at, {}
        FROM items
        WHERE status IN ('active', 'superseded')
        ORDER BY indexed_at DESC, id DESC
    "#,
        pool::space_col(db)
    );
    let Ok(mut stmt) = db.prepare(&sql) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let want_ws_raw = workspace_filter
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let want_ws_norm = want_ws_raw.map(|s| s.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase());
    let want_ws_is_path = want_ws_raw.is_some_and(|s| s.contains('/') || s.contains('\\'));
    let want_ws_label = want_ws_raw.map(handover_workspace_label);

    if let Ok(rows) = stmt.query_map([], |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, i64>(7)?,
            r.get::<_, String>(8)?,
            r.get::<_, String>(9)?,
            r.get::<_, Option<String>>(10)?,
            r.get::<_, Option<String>>(11)?,
            r.get::<_, String>(12)?,
            r.get::<_, i64>(13)?,
            r.get::<_, Option<String>>(14)?,
        ))
    }) {
        for r in rows.flatten() {
            let is_superseded = r.6 == "superseded";
            if latest_only && is_superseded {
                continue;
            }
            if is_handover_db {
                if let Some(me) = mine_author {
                    if r.10.as_deref() != Some(me) {
                        continue;
                    }
                }
                if let Some(ref wl) = want_ws_label {
                    let row_ws = handover_workspace_from_row(Some(&r.12), &r.2);
                    let row_is_path = row_ws.contains('/') || row_ws.contains('\\');
                    let matched = if want_ws_is_path && row_is_path {
                        let row_norm = row_ws.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
                        want_ws_norm.as_deref() == Some(row_norm.as_str())
                    } else {
                        handover_workspace_label(&row_ws) == *wl
                    };
                    if !matched {
                        continue;
                    }
                }
            }
            let base_score = score_lexical(q, &r.1, &r.3, &r.5, &r.2);
            if !q.trim().is_empty() && base_score <= 0.0 {
                continue;
            }
            let revived = revive_ids.contains(&r.0);
            let final_score = if revived { base_score * 1.2 } else { base_score };
            let mut item = json!({
                "id": r.0,
                "title": r.1,
                "category": r.2,
                "summary": if r.3.is_empty() { r.4 } else { r.3 },
                "status": r.6,
                "version": r.7,
                "domain": r.8,
                "mtime": r.9,
                "authorId": r.10,
                "authorName": r.11,
                "workspace": if is_handover_db { Some(handover_workspace_from_row(Some(&r.12), &r.2)) } else { None },
                "score": (final_score * 1000.0).round() / 1000.0,
                "revived": revived,
            });
            // ⚠️ 2026-12-13 加：`/recall`（也就是 MCP 的 memory_search）也要能看见来源标记，
            //    否则"普通查询能查到 VR 条目并且看得到标签"就只对 /pool 成立。
            //    仍然只在真有标记时插字段，老条目的键集合不变。
            let space = pool::space_of_row(r.14);
            pool::attach_space(&mut item, space.as_deref());
            out.push((final_score, is_superseded, item));
        }
    }
    out
}

async fn handle_recall(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let query = q
        .get("q")
        .cloned()
        .or_else(|| b.get("query").and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_default();
    // ⚠️⚠️ 2026-12-06 修（结构比对发现，真差异）：
    //    正本 `index.mjs` 里 `/find`、`/recall` 都是
    //    `if (!q.trim()) return send(res, 400, { ok:false, error:'缺少 q（查询词）' })`。
    //
    //    我原来**没有这道校验** ⇒ 不传 q 时词面匹配那把 `score_lexical("")` 返回 0.1，
    //    于是「啥也不传」把**整库条目**都捞回来了（实测返回几十条）。
    //    那不只是"多返回几条"：调用方少传一个参数，就会把全库记忆灌进上下文。
    if query.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            // ⚠️ 注意：`/recall` 与 `/find` 的**文案和形状本来就不同**（实测正本）：
            //      /recall → {"error":"query 必填"}          （没有 ok）
            //      /find   → {"ok":false,"error":"缺少 q（查询词）"}
            //    别"统一"成一样 —— 前端可能按形状分支。
            Json(json!({ "error": "query 必填" })),
        )
            .into_response();
    }
    let domain = q
        .get("domain")
        .cloned()
        .or_else(|| b.get("domain").and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_else(|| "memory".to_string());
    let top_k = q
        .get("topK")
        .and_then(|s| s.parse::<usize>().ok())
        .or_else(|| b.get("topK").and_then(|v| v.as_u64()).map(|n| n as usize))
        .unwrap_or(5)
        .clamp(1, 20);
    let mine = matches!(q.get("mine").map(String::as_str), Some("1" | "true"));
    let latest_only = matches!(
        q.get("latest_only").or_else(|| q.get("latestOnly")).map(String::as_str),
        Some("1" | "true")
    );
    let workspace = q
        .get("workspace")
        .cloned()
        .or_else(|| b.get("workspace").and_then(|v| v.as_str()).map(String::from));
    let owner = q
        .get("owner")
        .cloned()
        .or_else(|| b.get("owner").and_then(|v| v.as_str()).map(String::from))
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let include_others = q
        .get("includeOthers")
        .or_else(|| q.get("include_others"))
        .map(|s| matches!(s.as_str(), "1" | "true"))
        .or_else(|| {
            b.get("includeOthers")
                .or_else(|| b.get("include_others"))
                .and_then(|v| v.as_bool())
        })
        .unwrap_or(false);
    let session = q
        .get("session")
        .cloned()
        .or_else(|| b.get("session").and_then(|v| v.as_str()).map(String::from));

    let (caller_id, _) = resolve_author(&headers);
    if mine && caller_id.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "mine=true 需要有效的 Agent 身份头（x-mem3-agent）" })),
        )
            .into_response();
    }
    let mine_author = if mine { caller_id.as_deref() } else { None };

    let mut rows: Vec<(f64, bool, Value)> = Vec::new();
    let mut vec_status: Value = json!({ "used": false });
    if domain == "memory" || domain == "episodic" || domain == "all" {
        let mut query_vec: Option<Vec<f32>> = None;
        if domain == "memory" || domain == "all" {
            let is_fact = crate::vector::is_fact_query(&query);
            if is_fact {
                vec_status = json!({ "used": false, "reason": "事实式查询跳过向量路（实测融合反而更差）" });
            } else {
                let repo_root = st.paths.data_root.clone();
                let models_root = models_root_of(&st);
                let q_clone = query.clone();
                let enc_res = tokio::task::spawn_blocking(move || {
                    crate::encoder::encode(&repo_root, &models_root, &q_clone)
                })
                .await
                .unwrap_or_else(|e| Err(format!("向量编码任务异常：{e}")));
                match enc_res {
                    Ok(qv) => {
                        let vrows = {
                            let db = lock_resp!(st.main_db, "main_db");
                            crate::vector::load_vectors(&db).unwrap_or_default()
                        };
                        let vec_pool_size = vrows.len();
                        let vec_hits = crate::vector::rank_by_vector(&vrows, &qv, 40, latest_only).len();
                        query_vec = Some(qv);
                        vec_status = json!({
                            "used": true,
                            "poolSize": vec_pool_size,
                            "hits": vec_hits,
                            "fusion": "unified_active",
                        });
                    }
                    Err(e) => {
                        vec_status = json!({ "used": false, "reason": e });
                    }
                }
            }
        }

        let cfg = crate::recall_config::RecallConfig::load_from_dir(&st.paths.memory_dir);
        let ureq = unified_recall::UnifiedRecallRequest {
            mode: unified_recall::RecallMode::Active,
            touch: false,
            agent_id: caller_id.clone().unwrap_or_default(),
            owner: owner.clone(),
            include_others,
            workspace_key: workspace.clone().unwrap_or_default(),
            session_id: session.clone(),
            text: query.clone(),
            query_vec,
            limit: Some(top_k.max(20)),
            ..Default::default()
        };

        let uresp = {
            let db = lock_resp!(st.main_db, "main_db");
            let mut sessions = lock_resp!(st.unified_recall_sessions, "unified_recall_sessions");
            unified_recall::execute_unified_recall(
                &db,
                &st.paths.data_root,
                &cfg,
                &mut sessions,
                &ureq,
            )
        };

        if domain == "episodic" || domain == "all" {
            for it in uresp.episodic_items {
                let eid = it.episodic_id.unwrap_or(0);
                let item_json = json!({
                    "id": eid,
                    "episodicId": eid,
                    "domain": "episodic",
                    "sourceLayer": "episodic",
                    "channel": it.channel,
                    "eventId": it.event_id,
                    "ownerAgentId": it.owner_agent_id,
                    "visibility": it.visibility,
                    "title": it.title,
                    "summary": compact_summary(&it.body, "", &it.body),
                    "body": it.body,
                    "score": (it.score * 1000.0).round() / 1000.0,
                    "revived": false,
                    "createdAt": it.created_at,
                });
                rows.push((it.score, false, item_json));
            }
        }

        if domain == "memory" || domain == "all" {
            let now_ms = Utc::now().timestamp_millis();
            let db = lock_resp!(st.main_db, "main_db");
            let revive_ids: std::collections::HashSet<i64> = db
                .prepare("SELECT item_id FROM revive_window WHERE until > ?")
                .ok()
                .and_then(|mut s| {
                    s.query_map(params![now_ms], |r| r.get::<_, i64>(0))
                        .ok()
                        .map(|it| it.flatten().collect())
                })
                .unwrap_or_default();
            let space_expr = pool::space_col(&db);
            let meta_sql = format!(
                "SELECT id, title, category, COALESCE(summary,''), COALESCE(summary_head,''), COALESCE(body,''),
                        status, version, COALESCE(domain,'memory'), COALESCE(mtime,''), author_id, author_name,
                        COALESCE(workspace_key,''), COALESCE(scope,'user-global'), COALESCE(agent_key,''), {space_expr}
                   FROM items WHERE id = ?1"
            );
            for it in uresp.work_items {
                let Some(item_id) = it.item_id else {
                    continue;
                };
                let meta = db
                    .query_row(&meta_sql, params![item_id], |r| {
                        Ok((
                            r.get::<_, i64>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                            r.get::<_, String>(3)?,
                            r.get::<_, String>(4)?,
                            r.get::<_, String>(5)?,
                            r.get::<_, String>(6)?,
                            r.get::<_, i64>(7)?,
                            r.get::<_, String>(8)?,
                            r.get::<_, String>(9)?,
                            r.get::<_, Option<String>>(10)?,
                            r.get::<_, Option<String>>(11)?,
                            r.get::<_, String>(12)?,
                            r.get::<_, String>(13)?,
                            r.get::<_, String>(14)?,
                            r.get::<_, Option<String>>(15)?,
                        ))
                    })
                    .ok();
                let Some(m) = meta else {
                    continue;
                };
                let is_superseded = m.6 == "superseded";
                if latest_only && is_superseded {
                    continue;
                }
                if let Some(want_author) = mine_author {
                    if m.10.as_deref() != Some(want_author) {
                        continue;
                    }
                }
                let revived = revive_ids.contains(&m.0);
                let final_score = if revived { it.score * 1.2 } else { it.score };
                let mut item_json = json!({
                    "id": m.0,
                    "title": m.1,
                    "category": m.2,
                    "summary": if m.3.is_empty() { m.4 } else { m.3 },
                    "status": m.6,
                    "version": m.7,
                    "domain": m.8,
                    "mtime": m.9,
                    "authorId": m.10,
                    "authorName": m.11,
                    "workspace": Value::Null,
                    "score": (final_score * 1000.0).round() / 1000.0,
                    "revived": revived,
                    "via": it.channel,
                    "sourceLayer": it.source_layer,
                });
                let space = pool::space_of_row(m.15);
                pool::attach_space(&mut item_json, space.as_deref());
                rows.push((final_score, is_superseded, item_json));
            }
        }
    }
    if domain == "handover" || domain == "all" {
        let hdb = lock_resp!(st.handover_db, "handover_db");
        let mut hrows = query_db_items(&hdb, &query, mine_author, workspace.as_deref(), latest_only, true);
        if domain == "all" && vec_status.get("used").and_then(|v| v.as_bool()).unwrap_or(false) {
            const RRF_K: f64 = 15.0;
            hrows.sort_by(|a, b| {
                a.1.cmp(&b.1)
                    .then_with(|| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
            });
            for (rank, row) in hrows.iter_mut().enumerate() {
                let s = 1.0 / (RRF_K + rank as f64);
                row.0 = s;
                if let Some(obj) = row.2.as_object_mut() {
                    obj.insert("score".into(), json!((s * 1000.0).round() / 1000.0));
                    obj.insert("via".into(), json!("lexical+rrf"));
                }
            }
        }
        rows.extend(hrows);
    }

    rows.sort_by(|a, b| {
        a.1.cmp(&b.1)
            .then_with(|| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal))
    });
    rows.truncate(top_k);

    // ⚠️ 2026-12-06 加：**看见了就回血**（depth=2 ＝ 看了摘要）。
    //    ⚠️ 只对主库 items 做：episodic 和交接库的生命周期不在这一层。
    if domain == "memory" || domain == "all" {
        let sight_ids: Vec<i64> = rows
            .iter()
            .filter_map(|(_, _, v)| {
                let dom = v.get("domain").and_then(|d| d.as_str()).unwrap_or("memory");
                if dom == "episodic" || dom == "handover" {
                    None
                } else {
                    v.get("id").and_then(|x| x.as_i64())
                }
            })
            .collect();
        if !sight_ids.is_empty() {
            if let Ok(db) = st.main_db.lock() {
                crate::lifecycle::record_sightings(
                    &db,
                    &sight_ids,
                    2,
                    Utc::now().timestamp_millis(),
                    &crate::lifecycle::LifecycleCfg::default(),
                    session.as_deref(),
                );
            }
        }
    }

    let items: Vec<Value> = rows.into_iter().map(|(_, _, v)| v).collect();
    let block_lines: Vec<String> = items
        .iter()
        .map(|it| {
            let id = it["id"].as_i64().unwrap_or(0);
            let title = it["title"].as_str().unwrap_or("");
            let sum = it["summary"].as_str().unwrap_or("");
            let rev = if it["revived"].as_bool() == Some(true) { " [回升↑]" } else { "" };
            format!("- #{id}{rev} {title} — {sum}")
        })
        .collect();
    let block = if block_lines.is_empty() {
        String::new()
    } else {
        format!("<memory-recall>\n{}\n</memory-recall>", block_lines.join("\n"))
    };

    // 活动流水（旧 Node：`logEventAs(db,'recall',{q,mode,topK,took,n,ids,session})`）。
    if domain == "memory" || domain == "all" {
        if let Ok(db) = st.main_db.lock() {
            let ids: Vec<i64> = items
                .iter()
                .filter(|it| it.get("domain").and_then(|d| d.as_str()) != Some("episodic"))
                .take(10)
                .filter_map(|it| it["id"].as_i64())
                .collect();
            crate::lifecycle::log_activity(&db, "recall", json!({
                "q": query.chars().take(60).collect::<String>(),
                "mode": q.get("mode").cloned().unwrap_or_else(|| "hybrid".to_string()),
                "topK": top_k,
                "n": items.len(),
                "ids": ids,
                "session": session,
                "who": "agent",
            }));
        }
    }

    Json(json!({
        "ok": true,
        "query": query,
        "domain": domain,
        "count": items.len(),
        "items": items,
        "block": block,
        // ⚠️ 2026-12-06 加：向量那一路到底跑没跑、为什么没跑。
        //    没有这一格，调用方看到结果少会以为"库里就这些"，
        //    而实际可能是降级了 —— 假成功比降级更坏。
        "vector": vec_status,
    }))
    .into_response()
}

/// 规范化绝对工作区路径（与 `listing::list_own_handover` 及 `console-mcp` 同口径）。
fn canonical_workspace_key(raw: &str) -> String {
    console_shared::env::canonical_workspace_key(raw)
}

fn compact_summary(summary: &str, summary_head: &str, body: &str) -> String {
    let src = if !summary.trim().is_empty() {
        summary.trim()
    } else if !summary_head.trim().is_empty() {
        summary_head.trim()
    } else {
        body.trim()
    };
    let clean: String = src
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let mut chars = clean.chars();
    let head: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

/// 严格按当前工作区与可见性筛选的只读检索（供 `memory_call({tool:"recall"})` 使用）。
///
/// 规则：
/// - 必须先验明调用者身份（`x-mem3-agent`）与当前工作区绝对路径（`workspace`）；
/// - 先过滤 `status = 'active'`、可核验的 `workspace_key`（空值/`*` 一律排除，不猜旧记录归属）与可见性，
///   交接库（`handover`）额外限制 `author_id == caller`，全部筛选完再排序、按 `(domain, id)` 去重、截断；
/// - 保留冲突条目原样返回，不替调用方拼“最新结论”。
async fn handle_scoped_recall(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let hdr_raw = headers
        .get("x-mem3-agent")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .trim();
    let me = normalize_agent_id(hdr_raw);
    if hdr_raw.is_empty() || !is_valid_agent_id(&me) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "ok": false,
                "code": "no-identity",
                "error": "workspace 检索要有受信任调用者身份（x-mem3-agent）",
            })),
        )
            .into_response();
    }
    let b = body.map(|Json(v)| v).unwrap_or(Value::Null);
    let query = q
        .get("q")
        .or_else(|| q.get("query"))
        .cloned()
        .or_else(|| {
            b.get("q")
                .or_else(|| b.get("query"))
                .and_then(|v| v.as_str())
                .map(String::from)
        })
        .unwrap_or_default();
    let query = query.trim().to_string();
    if query.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad-args", "field": "query", "error": "query 必填" })),
        )
            .into_response();
    }
    let raw_ws = q
        .get("workspace")
        .cloned()
        .or_else(|| b.get("workspace").and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_default();
    let want_ws = canonical_workspace_key(&raw_ws);
    if want_ws.is_empty() || want_ws == pool::WS_ANY {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "workspace-required", "field": "workspace", "error": "workspace 必填且必须是明确的工作区绝对路径" })),
        )
            .into_response();
    }
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .or_else(|| b.get("limit").and_then(|v| v.as_u64()).map(|n| n as usize))
        .unwrap_or(5)
        .clamp(1, 20);

    // (score, indexed_at, id, domain, item_json)
    let mut candidates: Vec<(f64, i64, i64, String, Value)> = Vec::new();
    let db_err_resp = |stage: &str, err: rusqlite::Error| -> Response {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({
                "ok": false,
                "code": "db-error",
                "error": format!("{stage}: {err}"),
            })),
        )
            .into_response()
    };

    // 1. 主库（memory + pool + episodic）：经统一召回核心（mode=Active, touch=false），再按 workspace_key 与可见性二次核验
    {
        let cfg = crate::recall_config::RecallConfig::load_from_dir(&st.paths.memory_dir);
        let ureq = unified_recall::UnifiedRecallRequest {
            mode: unified_recall::RecallMode::Active,
            touch: false,
            agent_id: me.clone(),
            workspace_key: want_ws.clone(),
            text: query.clone(),
            limit: Some(limit.max(20)),
            ..Default::default()
        };
        let db = lock_resp!(st.main_db, "main_db");
        let uresp = {
            let mut sessions = lock_resp!(st.unified_recall_sessions, "unified_recall_sessions");
            unified_recall::execute_unified_recall(
                &db,
                &st.paths.data_root,
                &cfg,
                &mut sessions,
                &ureq,
            )
        };

        for epi in uresp.episodic_items {
            let eid = epi.episodic_id.unwrap_or(0);
            let item = json!({
                "id": eid,
                "domain": "episodic",
                "source": "episodic",
                "status": "active",
                "workspace": want_ws,
                "title": epi.title,
                "summary": compact_summary(&epi.body, "", &epi.body),
                "ownerAgentId": epi.owner_agent_id,
                "visibility": epi.visibility,
                "eventId": epi.event_id,
            });
            candidates.push((epi.score, epi.created_at, eid, "episodic".to_string(), item));
        }

        let space_expr = pool::space_col(&db);
        let body_sql = format!(
            "SELECT id, title, category, COALESCE(summary,''), COALESCE(summary_head,''), COALESCE(body,''), \
                    status, version, COALESCE(domain,'memory'), COALESCE(mtime,''), author_id, author_name, \
                    COALESCE(workspace_key,''), COALESCE(scope,'user-global'), COALESCE(origin,''), \
                    COALESCE(event_kind,''), COALESCE(indexed_at,0), COALESCE(agent_key,''), {space_expr} \
             FROM items \
             WHERE id = ?1"
        );
        for it in uresp.work_items {
            let Some(item_id) = it.item_id else {
                continue;
            };
            let row = db.query_row(&body_sql, params![item_id], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, String>(4)?,
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, i64>(7)?,
                    r.get::<_, String>(8)?,
                    r.get::<_, String>(9)?,
                    r.get::<_, Option<String>>(10)?,
                    r.get::<_, Option<String>>(11)?,
                    r.get::<_, String>(12)?,
                    r.get::<_, String>(13)?,
                    r.get::<_, String>(14)?,
                    r.get::<_, String>(15)?,
                    r.get::<_, i64>(16)?,
                    r.get::<_, String>(17)?,
                    r.get::<_, Option<String>>(18)?,
                ))
            });
            let r = match row {
                Ok(r) => r,
                Err(rusqlite::Error::QueryReturnedNoRows) => continue,
                Err(e) => return db_err_resp("主库候选正文读取失败", e),
            };
            if r.6 != "active" {
                continue;
            }
            let ws_trimmed = r.12.trim();
            if ws_trimmed.is_empty() || ws_trimmed == pool::WS_ANY {
                continue;
            }
            let row_ws = canonical_workspace_key(ws_trimmed);
            if row_ws != want_ws {
                continue;
            }
            let vis_probe = json!({ "scope": r.13, "agentKey": r.17 });
            if !item_visible_to(&vis_probe, &me) {
                continue;
            }
            let is_pool = r.14 == "pool" || !r.15.is_empty();
            let dom = if is_pool {
                "pool".to_string()
            } else {
                r.8.clone()
            };
            let source = if is_pool {
                if r.15.is_empty() {
                    "pool".to_string()
                } else {
                    format!("pool/{}", r.15)
                }
            } else if r.2.is_empty() {
                "memory".to_string()
            } else {
                r.2.clone()
            };
            let mut item = json!({
                "id": r.0,
                "domain": dom,
                "source": source,
                "status": r.6,
                "version": r.7,
                "workspace": row_ws,
                "date": r.9,
                "title": r.1,
                "summary": compact_summary(&r.3, &r.4, &r.5),
                "authorId": r.10,
            });
            let sp = pool::space_of_row(r.18);
            pool::attach_space(&mut item, sp.as_deref());
            candidates.push((it.score, r.16, r.0, dom, item));
        }
    }

    // 2. 交接库（handover）：先按 status/author_id/workspace_key 筛出候选 id（不读正文），再仅按命中 id 取正文
    {
        let hdb = lock_resp!(st.handover_db, "handover_db");
        let meta_sql = "SELECT id, COALESCE(workspace_key,'') \
                        FROM items \
                        WHERE status = 'active' \
                          AND author_id = ?1 \
                          AND workspace_key IS NOT NULL \
                          AND TRIM(workspace_key) != '' \
                          AND TRIM(workspace_key) != '*' \
                        ORDER BY indexed_at DESC, id DESC";
        let matched_ids: Result<Vec<i64>, rusqlite::Error> = (|| {
            let mut stmt = hdb.prepare(meta_sql)?;
            let rows = stmt.query_map(params![me], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
            })?;
            let mut ids = Vec::new();
            for row in rows {
                let (id, ws_raw) = row?;
                if canonical_workspace_key(&ws_raw) == want_ws {
                    ids.push(id);
                }
            }
            Ok(ids)
        })();
        let matched_ids = match matched_ids {
            Ok(ids) => ids,
            Err(e) => return db_err_resp("交接库候选筛选失败", e),
        };

        for chunk in matched_ids.chunks(200) {
            let placeholders = (1..=chunk.len())
                .map(|i| format!("?{i}"))
                .collect::<Vec<_>>()
                .join(",");
            let body_sql = format!(
                "SELECT id, title, category, COALESCE(summary,''), COALESCE(summary_head,''), COALESCE(body,''), \
                        status, version, COALESCE(mtime,''), author_id, COALESCE(workspace_key,''), COALESCE(indexed_at,0) \
                 FROM items \
                 WHERE id IN ({placeholders}) \
                 ORDER BY indexed_at DESC, id DESC"
            );
            let batch_res: Result<(), rusqlite::Error> = (|| {
                let mut stmt = hdb.prepare(&body_sql)?;
                let rows = stmt.query_map(rusqlite::params_from_iter(chunk.iter()), |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, String>(5)?,
                        r.get::<_, String>(6)?,
                        r.get::<_, i64>(7)?,
                        r.get::<_, String>(8)?,
                        r.get::<_, Option<String>>(9)?,
                        r.get::<_, String>(10)?,
                        r.get::<_, i64>(11)?,
                    ))
                })?;
                for row in rows {
                    let r = row?;
                    let row_ws = canonical_workspace_key(&r.10);
                    if row_ws != want_ws {
                        continue;
                    }
                    let score = score_lexical(&query, &r.1, &r.3, &r.5, &r.2);
                    if score <= 0.0 {
                        continue;
                    }
                    let item = json!({
                        "id": r.0,
                        "domain": "handover",
                        "source": "handover",
                        "status": r.6,
                        "version": r.7,
                        "workspace": row_ws,
                        "date": r.8,
                        "title": r.1,
                        "summary": compact_summary(&r.3, &r.4, &r.5),
                        "authorId": r.9,
                    });
                    candidates.push((score, r.11, r.0, "handover".to_string(), item));
                }
                Ok(())
            })();
            if let Err(e) = batch_res {
                return db_err_resp("交接库候选正文读取失败", e);
            }
        }
    }

    // 排序 -> 按 (domain, id) 去重 -> 截断
    candidates.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.1.cmp(&a.1))
            .then_with(|| b.2.cmp(&a.2))
    });
    let mut seen: std::collections::HashSet<(String, i64)> = std::collections::HashSet::new();
    let mut items: Vec<Value> = Vec::new();
    for (_, _, id, dom, item) in candidates {
        if seen.insert((dom, id)) {
            items.push(item);
            if items.len() >= limit {
                break;
            }
        }
    }

    Json(json!({
        "ok": true,
        "query": query,
        "workspace": want_ws,
        "count": items.len(),
        "items": items,
    }))
    .into_response()
}

/// 模型根目录：`CONSOLE_MODELS_ROOT` / `MEM3_MODELS_ROOT` / `<data_root>/../models`
fn models_root_of(st: &MemoryState) -> std::path::PathBuf {
    for k in ["CONSOLE_MODELS_ROOT", "MEM3_MODELS_ROOT"] {
        if let Ok(v) = std::env::var(k) {
            let v = v.trim();
            if !v.is_empty() {
                return std::path::PathBuf::from(v);
            }
        }
    }
    // 默认：数据根的兄弟目录 `models/`（本机真实布局）
    st.paths
        .data_root
        .parent()
        .map(|p| p.join("models"))
        .unwrap_or_else(|| std::path::PathBuf::from("models"))
}

fn fetch_row_by_id(db: &Connection, id: i64, noheat: bool, session: Option<&str>) -> Option<Value> {
    // ⚠️ `source_space` 用 `pool::space_col` 而不是写死：极简 items 表的库
    //    （单元测试/工具造的那种）没有这一列，写死会让 `/get` 直接 404
    //    —— 一个可选标签不该让单条读取整条挂掉。缺列时它求值成 NULL。
    let sql = format!(
        "SELECT id, title, category, COALESCE(summary,''), COALESCE(body,''), status, version,
                COALESCE(domain,'memory'), COALESCE(mtime,''), author_id, author_name,
                COALESCE(read_count,0), verified_at, COALESCE(workspace_key,''),
                COALESCE(scope,'user-global'), COALESCE(agent_key,''),
                {}
         FROM items WHERE id = ?",
        pool::space_col(db)
    );
    let row = db
        .query_row(&sql, params![id], |r| {
            let mut v = json!({
                "ok": true,
                "id": r.get::<_, i64>(0)?,
                "title": r.get::<_, String>(1)?,
                "category": r.get::<_, String>(2)?,
                "summary": r.get::<_, String>(3)?,
                "body": r.get::<_, String>(4)?,
                "status": r.get::<_, String>(5)?,
                "version": r.get::<_, i64>(6)?,
                "domain": r.get::<_, String>(7)?,
                "mtime": r.get::<_, String>(8)?,
                "authorId": r.get::<_, Option<String>>(9)?,
                "authorName": r.get::<_, Option<String>>(10)?,
                "readCount": r.get::<_, i64>(11)?,
                "verifiedAt": r.get::<_, Option<i64>>(12)?,
                "workspaceKey": r.get::<_, String>(13)?,
                // ⚠️ 2026-12-06 加：这两个是 `/get` 做归属校验的判据（见 `item_visible_to`）。
                //    不返回它们，那道闸就只能盲判 —— 盲判的结果是"要么全放、要么全拦"。
                "scope": r.get::<_, String>(14)?,
                "agentKey": r.get::<_, String>(15)?,
            });
            // ⚠️ 2026-12-13 加：来源空间（VR 花园等）在**单条读取**里也要看得见 ——
            //    `memory_get` 走的就是这条路。照旧只在真有标记时才插字段：
            //    老条目返回的键集合与改动前一致。
            let space: Option<String> = r.get::<_, Option<String>>(16)?;
            let space = pool::space_of_row(space);
            pool::attach_space(&mut v, space.as_deref());
            Ok(v)
        },
        )
        .ok()?;

    if !noheat {
        let now = Utc::now().timestamp_millis();
        let _ = db.execute(
            "UPDATE items SET read_at = ?, read_count = COALESCE(read_count, 0) + 1 WHERE id = ?",
            params![now, id],
        );
        // 活动流水 read（旧 Node：`if (!noheat) logEventAs(db,'read',{id,db,session})`）：
        // 只看不记（noheat）不写 events，做梦批量回看不会虚增有效小时。
        // 注意：这里移到 handle_get 里统一写主库（旧 Node 的 active_hour_marks 只看主库 events；
        //       交接库条目被读也算一次活动，与旧版一致）。
        // (see handle_get)
        // ⚠️ 2026-12-06 加：读了正文 ⇒ 回血 depth=3（最重的一档）。
        //
        //    ⚠️ **只在 `!noheat` 时做**：`noheat` 的语义是"只看不记"（`/get?noheat=1`），
        //       做梦那条路用它批量读原文 —— 如果那里也回血，一次做梦会把
        //       几百条的热度全部刷满，沉降就再也沉不下去了。
        //       旧 Node 的注释点名过这个：架构 §5 写着做梦「其余仅更新时间，
        //       **不提高实际使用热度**」。
        crate::lifecycle::record_sightings(
            db,
            &[id],
            3,
            now,
            &crate::lifecycle::LifecycleCfg::default(),
            session,
        );
    }
    Some(row)
}

fn fetch_row_by_title(db: &Connection, title: &str, noheat: bool, session: Option<&str>) -> Option<Value> {
    let id: i64 = db
        .query_row("SELECT id FROM items WHERE title = ? LIMIT 1", params![title], |r| r.get(0))
        .ok()?;
    fetch_row_by_id(db, id, noheat, session)
}

async fn handle_get(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let domain = q.get("domain").map(String::as_str).unwrap_or("");
    let noheat = matches!(q.get("noheat").map(String::as_str), Some("1" | "true"));
    let session = q.get("session").map(String::as_str).filter(|s| !s.is_empty());
    let id = q.get("id").and_then(|s| s.parse::<i64>().ok());
    let title = q.get("title").map(String::as_str);
    // ⚠️ 调用者身份：优先认 `x-mem3-agent` 请求头（防止带头却靠省略或伪造 `?agent=` 绕过隔离），
    //    没有请求头时再退回 `?agent=`；两者都缺时维持界面/CLI 兼容。
    let caller = headers
        .get("x-mem3-agent")
        .and_then(|v| v.to_str().ok())
        .map(normalize_agent_id)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            q.get("agent")
                .map(|s| normalize_agent_id(s))
                .filter(|s| !s.is_empty())
        });

    let find_in = |db: &Connection| -> Option<Value> {
        if let Some(i) = id {
            fetch_row_by_id(db, i, noheat, session)
        } else if let Some(t) = title {
            fetch_row_by_title(db, t, noheat, session)
        } else {
            None
        }
    };

    // ⚠️ 2026-12-06 修（结构比对发现，真差异）：正本要求
    //    `if (!id && !title) return send(res, 400, { error: 'id 或 title 至少给一个' })`。
    //    我原来没有这道 —— 两个都不给时走到 `hit=None` ⇒ 回 **404「条目不存在」**。
    //    404 和 400 对调用方含义完全不同：前者是"要的东西没有"，
    //    后者是"你调用方式错了"。混成 404 会让人去查数据，其实该改参数。
    if id.is_none() && title.is_none() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "id 或 title 至少给一个" })),
        )
            .into_response();
    }

    let is_internal = st.verify_internal_token(&headers);

    if domain == "episodic" {
        let owner_filter = q
            .get("owner")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty());
        let include_others = matches!(
            q.get("includeOthers")
                .or_else(|| q.get("include_others"))
                .map(String::as_str),
            Some("1" | "true")
        );
        let viewer = caller.as_deref().unwrap_or("");
        let items = {
            let db = lock_resp!(st.main_db, "main_db");
            crate::episodic::query_episodic_items(&db, viewer, owner_filter, include_others, 500)
        };
        let found = items.into_iter().find(|it| {
            if let Some(want_id) = id {
                it.id == want_id
            } else if let Some(want_title) = title {
                it.title == want_title
            } else {
                false
            }
        });
        return match found {
            Some(it) => Json(json!({
                "ok": true,
                "id": it.id,
                "domain": "episodic",
                "ownerAgentId": it.owner_agent_id,
                "visibility": it.visibility,
                "workspaceKey": it.workspace_key,
                "eventId": it.event_id,
                "title": it.title,
                "body": it.body,
                "cues": it.cues,
                "sourceTxRefs": it.source_tx_refs,
                "emotionSource": it.emotion_source,
                "emotionSnapshot": it.emotion_snapshot,
                "status": it.status,
                "createdAt": it.created_at,
                "updatedAt": it.updated_at,
            }))
            .into_response(),
            None => (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "条目不存在" })),
            )
                .into_response(),
        };
    }

    let hit = match domain {
        "handover" => find_in(&*lock_resp!(st.handover_db, "handover_db")),
        "memory" => find_in(&*lock_resp!(st.main_db, "main_db")),
        _ => {
            let main_hit = st.main_db.lock().ok().and_then(|g| find_in(&g));
            main_hit.or_else(|| st.handover_db.lock().ok().and_then(|g| find_in(&g)))
        },
    };

    // 归属校验：
    // - 带身份（x-mem3-agent 或 ?agent=）：严格按 item_visible_to(v, who) 隔离；
    // - 不带身份但持有有效内部凭条（x-console-internal，如受信任桌面 UI）：允许查看任意条目；
    // - 既不带身份又无有效内部凭条：仅允许查看全局/无主条目（item_visible_to(v, "")），禁止绕过私有隔离。
    if let Some(v) = &hit {
        let allowed = match &caller {
            Some(who) => item_visible_to(v, who),
            None if is_internal => true,
            None => item_visible_to(v, ""),
        };
        if !allowed {
            return (
                StatusCode::NOT_FOUND,
                Json(json!({ "ok": false, "error": "条目不存在" })),
            )
                .into_response();
        }
    }

    // 活动流水 read（旧 Node：`if (!noheat) logEventAs(db,'read',{id,db,session})`）。
    // 只记主库 events（active_hour_marks 只看主库这张表）；noheat=1 是"只看不记"，不写。
    if !noheat {
        if let Some(v) = &hit {
            let rid = v.get("id").and_then(|x| x.as_i64()).unwrap_or(0);
            if rid > 0 {
                if let Ok(main) = st.main_db.lock() {
                    crate::lifecycle::log_activity(&main, "read", json!({
                        "id": rid,
                        "db": if domain == "handover" { "handover.db" } else { "mem.db" },
                        "session": q.get("session").cloned(),
                        "who": "agent",
                    }));
                }
            }
        }
    }

    match hit {
        Some(mut v) => {
            if domain != "handover" {
                if let Some(rid) = v.get("id").and_then(|x| x.as_i64()) {
                    let refs = {
                        let mdb = lock_resp!(st.main_db, "main_db");
                        let tdb = lock_resp!(st.transcript_db, "transcript_db");
                        transcript::get_item_source_refs(&mdb, &tdb, rid)
                    };
                    if !refs.is_empty() {
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert("sourceRefs".to_string(), json!(refs));
                        }
                    }
                }
            }
            Json(v).into_response()
        }
        None => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": "条目不存在" }))).into_response(),
    }
}

/// 一条 `items` 行对某个调用者是否可见。
///
/// 判据照旧 Node `lib/protocol/visibility.mjs`：
///   · `scope='user-global'` ⇒ 全局可见（这是设计，不算泄露）；
///   · 其余 scope ⇒ 要求 `agent_key` 为空（历史遗留的"大家都能看"）或等于调用者。
///
/// ⚠️ `agent_key` 为空算可见：老条目大多没写这一格，把它当"私有不给"会让
///    历史条目对所有 agent 一次性消失 —— 那是比"读得到"更坏的结果。
fn item_visible_to(item: &Value, who: &str) -> bool {
    let scope = item.get("scope").and_then(|v| v.as_str()).unwrap_or("user-global");
    if scope == "user-global" {
        return true;
    }
    let key = item.get("agentKey").and_then(|v| v.as_str()).unwrap_or("");
    key.is_empty() || key == who
}

/// `/find` —— 融合检索（给"人搜东西"用，与 `/recall` 分开）。
///
/// 正本＝`index.mjs` 的 `/find` 段。核心（说明书 6.1）：
///   **分层只影响排序加权，不决定能不能被搜到**。
/// 返回：`{ok, query, tookMs, byTier, linked, hits, note, suspectSunk, sunkNote}`
async fn handle_find(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let query = b
        .get("query")
        .and_then(|v| v.as_str())
        .map(String::from)
        .or_else(|| q.get("q").cloned())
        .unwrap_or_default()
        .trim()
        .to_string();
    // ⚠️ `/find` 的错误文案与 `/recall` **不同**（实测正本）：
    //      /find   → {"ok":false,"error":"缺少 q（查询词）"}
    //      /recall → {"error":"query 必填"}
    if query.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺少 q（查询词）" })),
        )
            .into_response();
    }

    let top_k = q
        .get("k")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(5);
    let recall_n = q
        .get("n")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(20);
    let t0 = std::time::Instant::now();

    let cfg = crate::recall_config::RecallConfig::load_from_dir(&st.paths.memory_dir);
    let ureq = unified_recall::UnifiedRecallRequest {
        mode: unified_recall::RecallMode::Active,
        touch: false,
        text: query.clone(),
        limit: Some(recall_n.clamp(1, 20)),
        ..Default::default()
    };

    let db = lock_resp!(st.main_db, "main_db");

    // ① 经统一召回核心（mode=Active, touch=false）取候选种子
    let uresp = {
        let mut sessions = lock_resp!(st.unified_recall_sessions, "unified_recall_sessions");
        unified_recall::execute_unified_recall(
            &db,
            &st.paths.data_root,
            &cfg,
            &mut sessions,
            &ureq,
        )
    };
    let space_expr = pool::space_col(&db);
    let meta_sql = format!(
        "SELECT id, title, category, COALESCE(summary,''), COALESCE(summary_head,''), {space_expr} \
         FROM items WHERE id = ?1"
    );
    let mut hits: Vec<Value> = uresp
        .work_items
        .into_iter()
        .filter_map(|it| {
            let item_id = it.item_id?;
            let meta = db
                .query_row(&meta_sql, params![item_id], |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                        r.get::<_, String>(4)?,
                        r.get::<_, Option<String>>(5)?,
                    ))
                })
                .ok()?;
            let mut h = json!({
                "id": meta.0,
                "title": meta.1,
                "category": meta.2,
                "summary": if meta.3.is_empty() { meta.4 } else { meta.3 },
                "score": it.score,
                "sources": ["bm25"],
            });
            let sp = pool::space_of_row(meta.5);
            pool::attach_space(&mut h, sp.as_deref());
            Some(h)
        })
        .collect();
    hits.truncate(recall_n);

    // ② 分层加权 + 双路加成 + 重排
    crate::find::apply_tier_boost(&db, &mut hits);

    // ③ 统计每层几条
    let mut tier_count = serde_json::Map::new();
    for h in &hits {
        let t = h.get("tier").and_then(|v| v.as_str()).unwrap_or("dynamic");
        let n = tier_count.get(t).and_then(|v| v.as_u64()).unwrap_or(0) + 1;
        tier_count.insert(t.to_string(), json!(n));
    }

    // ④ 一跳扩展（直接邻居、上限 5、绝不递归）
    let seed_ids: Vec<i64> = hits
        .iter()
        .take(10)
        .filter_map(|h| h.get("id").and_then(|v| v.as_i64()))
        .collect();
    let linked = crate::find::expand_one_hop(&db, &seed_ids, 5);

    // ⑤ 看见了就回血（与 /recall 同口径）
    let sight_ids: Vec<i64> = hits
        .iter()
        .map(|h| h.get("id").and_then(|v| v.as_i64()).unwrap_or(0))
        .collect();
    if !sight_ids.is_empty() {
        let session = q.get("session").cloned().or_else(|| b.get("session").and_then(|v| v.as_str()).map(String::from));
        crate::lifecycle::record_sightings(
            &db,
            &sight_ids,
            2,
            Utc::now().timestamp_millis(),
            &crate::lifecycle::LifecycleCfg::default(),
            session.as_deref(),
        );
    }

    // ⑥ 两路都空 ⇒ 把"沉底嫌疑"给出来（说明书 6.3 应急入口）
    let mut suspect = Vec::new();
    let mut sunk_note = Value::Null;
    if hits.is_empty() {
        suspect = crate::find::suspect_sunk(&db, 5, Utc::now().timestamp_millis());
        if !suspect.is_empty() {
            sunk_note = json!(
                "两路都空。下面是沉在静态层（静态热/冷）、最久没被看见的几条 —— \
                 可能被冤沉，也可能是你记的措辞不同，值得翻一眼（说明书 6.3 应急回访）"
            );
        }
    }

    let top: Vec<Value> = hits
        .iter()
        .take(top_k)
        .map(|h| {
            let mut item = json!({
                "id": h.get("id").cloned().unwrap_or(Value::Null),
                "title": h.get("title").cloned().unwrap_or(json!("")),
                "category": h.get("category").cloned().unwrap_or(json!("")),
                "categorySeq": Value::Null,
                "head": h.get("summary").cloned().unwrap_or(json!("")),
                "tier": h.get("tier").cloned().unwrap_or(json!("dynamic")),
                "roads": h.get("roads").cloned().unwrap_or(json!(1)),
                // ⚠️ 字段名叫 `star`（不是 both）—— 正本如此
                "star": h.get("both").cloned().unwrap_or(json!(false)),
                "score": h.get("score").cloned().unwrap_or(json!(0.0)),
                "baseScore": h.get("baseScore").cloned().unwrap_or(json!(0.0)),
            });
            // ⚠️ 2026-12-13 加：`/find` 的 `top` 是显式挑字段组装出来的，
            //    上游 `query_db_items` 已经带了 `sourceSpace`/`spaceLabel`，
            //    这里不搬过来就会被静默丢掉 ⇒ 来源标记只在 /recall 有、/find 没有。
            //    照旧只在真有标记时才插字段。
            for key in ["sourceSpace", "spaceLabel"] {
                if let Some(v) = h.get(key) {
                    if let Some(o) = item.as_object_mut() {
                        o.insert(key.to_string(), v.clone());
                    }
                }
            }
            item
        })
        .collect();

    // 活动流水（旧 Node：`logEventAs(db,'find',{q,topK,took,n,ids,session})`）
    {
        let ids: Vec<i64> = top.iter().take(10).filter_map(|it| it["id"].as_i64()).collect();
        crate::lifecycle::log_activity(&db, "find", json!({
            "q": query.chars().take(60).collect::<String>(),
            "topK": top_k,
            "took": t0.elapsed().as_millis() as u64,
            "n": hits.len(),
            "ids": ids,
            "session": q.get("session").cloned().or_else(|| b.get("session").and_then(|v| v.as_str()).map(String::from)),
            "who": "agent",
        }));
    }

    Json(json!({
        "suspectSunk": suspect,
        "sunkNote": sunk_note,
        "ok": true,
        "query": query,
        "tookMs": t0.elapsed().as_millis() as u64,
        "byTier": Value::Object(tier_count),
        "linked": linked,
        "hits": top,
        "note": "BM25 全表 ＋ 向量全库 → RRF k=60；分层只加权不排除；star=两路都命中；linked=一跳扩展（不递归）",
    }))
    .into_response()
}

/// `/catalog?full=1` —— 生成两份索引（记忆一份、交接一份，各写各的），并把内容回执前 600 字。
///
/// ⭐ 用户定的「所有交接单独建索引，不要跟记忆的混一起」——
///    所以是**两个文件**：`_总索引.md` 与 `交接/_交接索引.md`。
async fn handle_catalog(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    // 默认写文件；传 write:false 只返回文本
    let write = b.get("write").and_then(|v| v.as_bool()).unwrap_or(true);
    let full = q.get("full").map(|s| s == "1").unwrap_or(false);
    let out_dir = crate::exports::default_out_dir(&st.paths);
    if write {
        let _ = std::fs::create_dir_all(&out_dir);
    }

    let main = lock_resp!(st.main_db, "main_db");
    let handover = lock_resp!(st.handover_db, "handover_db");

    let (mem_text, mem_count, mem_cats) = crate::exports::build_catalog(&main, "memory");
    // ⚠️ 交接索引要读**交接库**，不是主库（主库里交接早就搬走了）
    let (ho_text, ho_count, ho_ws) = crate::exports::build_handover_catalog(&handover);

    let mem_file = out_dir.join("_总索引.md");
    let ho_file = out_dir.join("交接").join("_交接索引.md");
    if write {
        if let Some(p) = ho_file.parent() {
            let _ = std::fs::create_dir_all(p);
        }
        if let Err(e) = std::fs::write(&mem_file, &mem_text) {
            return Json(json!({ "ok": false, "error": format!("写入记忆索引失败: {e}") })).into_response();
        }
        if let Err(e) = std::fs::write(&ho_file, &ho_text) {
            return Json(json!({ "ok": false, "error": format!("写入交接索引失败: {e}") })).into_response();
        }
    }

    let preview: String = if full {
        mem_text.clone()
    } else {
        mem_text.chars().take(600).collect()
    };

    Json(json!({
        "ok": true,
        "memory": {
            "count": mem_count,
            "categories": mem_cats,
            "file": if write { json!(mem_file.to_string_lossy()) } else { Value::Null },
        },
        "handover": {
            "count": ho_count,
            "workspaces": ho_ws,
            "file": if write { json!(ho_file.to_string_lossy()) } else { Value::Null },
        },
        // ⚠️ 正本还有这个字段（两个文件都写了才算 written=true）——
        //    调用方靠它判断"到底落盘没有"，少了会以为一定写了
        "written": write,
        "preview": preview,
    }))
    .into_response()
}

/// `/tree?path=&limit=&offset=` —— 目录树。
///
/// ⚠️ 2026-12-06：这条**还没实现完**。正本走 `lib/tree.mjs` 的 `ls()`
///    （整库一级级往下浏览：动态层/静态层/桶/交接工作区/条目…），
///    那是一套完整的分层浏览逻辑，目前只做了路径解析与节点骨架。
///
///    ⇒ 现在**如实回 501**，不假装返回一个空树 ——
///      空树会让前端以为"库里什么都没有"，那比报错糟糕得多。
/// `/tree?path=&limit=&offset=&agentId=` —— 把记忆库当文件系统逛。
///
/// 正本＝`lib/tree.mjs` 的 `ls()`。三条设计要点见 `treeview.rs` 文件头。
///
/// ⚠️ 无状态：每次请求都带完整路径，后端不记"你现在在哪"（用户明确要的）。
async fn handle_tree(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let path = q.get("path").map(|s| s.as_str()).unwrap_or("");
    let limit = q
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(30);
    let offset = q
        .get("offset")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(0);

    let main = lock_resp!(st.main_db, "main_db");
    let handover = lock_resp!(st.handover_db, "handover_db");
    // agent 桶 / user 桶：读不到就是 None（`ls` 会回"库不存在"而不是崩）
    let agent = crate::treeview::open_read(&st.paths.agent_db(crate::buckets::DEFAULT_AGENT));
    let user = crate::treeview::open_read(&st.paths.user_db());

    let ctx = crate::treeview::TreeCtx {
        main_db: &main,
        handover_db: &handover,
        agent_db: agent.as_ref(),
        user_db: user.as_ref(),
        data_root: Some(&st.paths.data_root),
    };
    let (code, body) = crate::treeview::ls(&ctx, path, limit, offset);
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
    (status, Json(body)).into_response()
}

async fn handle_list(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let domain = q.get("domain").map(String::as_str).unwrap_or("memory");
    let categories_only = matches!(q.get("categories").map(String::as_str), Some("1" | "true"));
    let category = q.get("category").map(String::as_str).filter(|s| !s.is_empty());
    let kw = q.get("q").map(String::as_str).filter(|s| !s.is_empty());
    // ⚠️ 2026-12-09 放开上限：原先默认 200 且 .min(500) 封顶。老大要求「后端有多少
    //    前端就显示多少」—— 交接类目实测 dsh-vrchatwork 有 146 条，前端每类目只拉 50。
    //    不传 limit 就给全量；传了按传的来（只保留至少 1 条）。
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(usize::MAX)
        .max(1);

    // Opt-in only: leave the existing unfiltered list contract unchanged.
    let mine = matches!(q.get("mine").map(String::as_str), Some("1" | "true"));
    if mine || q.contains_key("workspace") {
        let workspace = q.get("workspace").map(|s| s.trim()).filter(|s| !s.is_empty());
        let Some(workspace) = workspace.filter(|_| domain == "handover" && mine && !categories_only && category.is_none() && kw.is_none()) else {
            return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "请同时传 domain=handover、mine=true 和完整 workspace，不带类目或关键词" }))).into_response();
        };
        let Some(author) = resolve_author(&headers).0 else {
            return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "找自己的交接需要有效的 Agent 身份" }))).into_response();
        };
        let handover = lock_resp!(st.handover_db, "handover_db");
        return match crate::listing::list_own_handover(&handover, &author, workspace, limit) {
            Ok(items) => Json(json!({ "ok": true, "domain": domain, "mine": true, "workspace": workspace, "items": items })).into_response(),
            Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": "读取交接列表失败" }))).into_response(),
        };
    }

    // ⚠️ 2026-12-06 改：交给 `listing::handle`（正本的三选一 + 分域合并都在那儿）。
    //    原来这里是"没有条件就列全部" + 固定返回形状，与正本差三处，见 listing.rs 文件头。
    let main = lock_resp!(st.main_db, "main_db");
    let handover = lock_resp!(st.handover_db, "handover_db");
    let (code, body) = crate::listing::handle(
        &main,
        &handover,
        false,
        domain,
        categories_only,
        category,
        kw,
        limit,
    );
    let status = StatusCode::from_u16(code).unwrap_or(StatusCode::OK);
    (status, Json(body)).into_response()
}

/// 2026-12-17 L2：在**数据库锁外**完成一次「重算旧条目向量」的昂贵部分。
///
/// 调用方在锁内用 `backfill::prepare_embed_static_item` 读出 `(index_text, text_hash)` 后立刻 `drop` 锁，
/// 把 plan 交给本函数：`spawn_blocking` 里跑 ONNX 编码（锁外，不堵别的读写），
/// 再短暂拿一次 `main_db` 锁用 `backfill::store_prepared_embed` 写回。
/// `store_prepared_embed` 会重新核对当前文本指纹：**编码期间条目若又被别人改了，就放弃写入**
/// （不把旧文本的向量贴到新文本上，也不覆盖别人刚写的新向量）。
///
/// 只用于 `domain == "memory"` 的条目（handover 等其它域不写向量；见 `prepare_embed_static_item` 的四层边界）。
async fn finish_embed_outside_lock(
    st: &MemoryState,
    item_id: i64,
    plan: Option<(String, String)>,
) {
    let Some((text, hash)) = plan else { return };
    let data_root = st.paths.data_root.clone();
    let models_root = models_root_of(st);
    let vec = tokio::task::spawn_blocking(move || {
        crate::backfill::encode_prepared_for_embed(&data_root, &models_root, &text)
    })
    .await
    .ok()
    .flatten();
    let Some(vec) = vec else { return };
    let main = st.main_db.clone();
    if let Ok(g) = main.lock() { let _ = crate::backfill::store_prepared_embed(&g, item_id, &vec, &hash); };
}

/// 2026-12-17 L2：「更新旧条目后重算向量」改为**后台补齐**，调用方不 await。
///
/// 为什么用 spawn 而不是在请求里 await：`main_db`/`handover_db` 是 `std::sync::Mutex`，
/// 它的 guard 不是 Send，不能跨 await 持有（axum Handler 的 future 必须 Send）；
/// 而且重算本来就不该让写请求等一次 ONNX 推理。这里在**已经释放数据库锁之后**把
/// `encode_prepared_for_embed`（spawn_blocking，锁外）+ `store_prepared_embed`（短锁，
/// 文本指纹一致才写）丢给后台任务，请求立即返回。并发下若期间又被别人改了，
/// 指纹核对会让这次旧向量自行放弃，不覆盖新向量。
fn spawn_embed_outside_lock(st: MemoryState, item_id: i64, plan: Option<(String, String)>) {
    if plan.is_none() {
        return;
    }
    tokio::spawn(async move {
        finish_embed_outside_lock(&st, item_id, plan).await;
    });
}

async fn handle_remember(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let text = body
        .get("text")
        .or_else(|| body.get("body"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    if text.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "text 必填" }))).into_response();
    }
    if text.chars().count() < 8 {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "text 太短，至少给一句能读懂的话" })),
        )
            .into_response();
    }

    let (auto_dom, _) = classify_domain(text);
    let domain = body
        .get("domain")
        .or_else(|| body.get("域"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(auto_dom)
        .to_string();

    // Match Node.js index.mjs:2123-2124 workspace aliases + x-console-workspace header
    let workspace = body
        .get("workspace")
        .or_else(|| body.get("ws"))
        .or_else(|| body.get("工作区"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| {
            headers
                .get("x-console-workspace")
                .and_then(|v| v.to_str().ok())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                // 2026-12-20：MCP 侧对中文工作区路径做了 URL 编码再放 header（HTTP 头不支持非 ASCII），
                // 这里解码还原；纯 ASCII 路径（含旧客户端直接传原路径）解码结果不变。
                .map(|s| urlencoding::decode(s).map(|c| c.into_owned()).unwrap_or_else(|_| s.to_string()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });

    let explicit_cat = body
        .get("category")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    if let Some(explicit_cat) = explicit_cat {
        let cat_dom = domain_of_category(explicit_cat);
        if cat_dom != domain {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": format!("类目「{explicit_cat}」属于 {cat_dom} 域，跟本条声明的 {domain} 域不一致。")
                })),
            )
                .into_response();
        }
    }

    let dry_run = body.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false);
    let force = body.get("force").and_then(|v| v.as_bool()).unwrap_or(false);

    // ── 向量判重（旧 Node lib/remember.mjs）───────────────────────────────
    // 先在锁外完成向量编码，缩短持有 main_db/handover_db 锁的时间。
    // ⚠️ 2026-12-17 L2：handover 域**不参与**语义判重/近邻（choose_category 里交接按工作区定类目，
    //    不跟近邻；MERGE 也只在 memory 域发生），所以 handover 根本不需要编码和近邻扫描 ——
    //    之前无条件编一次（真 ONNX 推理）再扫库，纯白烧 CPU。现在只在 memory 域才编。
    let models_root = models_root_of(&st);
    let need_semantic_dedupe = domain != "handover";
    let models_root_for_encode = models_root.clone();
    let data_root_for_encode = st.paths.data_root.clone();
    let text600: String = text.chars().take(600).collect();
    let encoded_qv = if need_semantic_dedupe {
        tokio::task::spawn_blocking(move || {
            crate::encoder::encode(&data_root_for_encode, &models_root_for_encode, &text600).ok()
        })
        .await
        .ok()
        .flatten()
    } else {
        None
    };

    let db_guard = if domain == "handover" {
        lock_resp!(st.handover_db, "handover_db")
    } else {
        lock_resp!(st.main_db, "main_db")
    };

    let near: Vec<crate::remember::Near> = if need_semantic_dedupe {
        encoded_qv
            .as_deref()
            .map(|qv| crate::remember::near_neighbors_with_vec(&db_guard, qv, &domain, 3))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let top = near.first().cloned();
    let near_json = crate::remember::near_to_json(&near);

    // ① 够像就并回已有条目（memory 域；未显式给 category、未 force）
    if domain != "handover" && explicit_cat.is_none() && !force {
        if let Some(ref t) = top {
            if t.score >= crate::remember::MERGE_AT {
                let decided = format!("dup>={}", crate::remember::MERGE_AT);
                let tip = "内容并进了已有条目，没新建。要强行另立一条就带 category 或 force:true";
                if dry_run {
                    return Json(json!({
                        "ok": true,
                        "mode": "would-merge",
                        "action": "merge",
                        "target": t,
                        "chars": text.chars().count(),
                        "decidedBy": decided,
                        "near": near_json,
                        "tip": tip,
                    }))
                    .into_response();
                }
                // 追加并回：与旧版 editItem append 同构（bump version、写 audit、写 edit/save 事件）
                let row = db_guard.query_row(
                    "SELECT COALESCE(body,''), COALESCE(summary,''), COALESCE(title,''), version FROM items WHERE id = ?",
                    params![t.id],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)),
                );
                if let Ok((cur_body, cur_summary, cur_title, cur_ver)) = row {
                    let today = Utc::now().format("%Y-%m-%d").to_string();
                    let append_txt = format!(
                        "\n\n## 补（{} 经 /remember 并回，余弦 {}）\n\n{}\n",
                        today, t.score, text
                    );
                    let new_body = format!("{}{}", cur_body.trim_end(), append_txt);
                    let new_ver = cur_ver + 1;
                    let now_ms = Utc::now().timestamp_millis();
                    let by_actor = body.get("by").and_then(|v| v.as_str()).unwrap_or("remember");
                    let changed = db_guard.execute(
                        "UPDATE items SET body=?, version=?, indexed_at=? WHERE id=? AND version=?",
                        params![new_body, new_ver, now_ms, t.id, cur_ver],
                    );
                    if changed == Ok(1) {
                        let _ = crate::tasks::sweep_dream_pending(&db_guard);
                        crate::audit::audit_write(
                            &db_guard,
                            by_actor,
                            t.id,
                            "update",
                            &["body".to_string()],
                            Some(&crate::audit::snapshot_row(Some(&cur_body), Some(&cur_summary))),
                            Some(&crate::audit::snapshot_row(Some(&new_body), Some(&cur_summary))),
                            Some(new_ver),
                            body.get("note").and_then(|v| v.as_str()),
                        );
                        let note_txt = body.get("note").and_then(|v| v.as_str()).unwrap_or("/remember 自动并回");
                        crate::lifecycle::log_activity(
                            &db_guard,
                            "edit",
                            json!({
                                "id": t.id,
                                "title": cur_title.chars().take(40).collect::<String>(),
                                "changed": ["append"],
                                "note": note_txt.chars().take(200).collect::<String>(),
                                "who": "agent",
                            }),
                        );
                        crate::lifecycle::log_activity(
                            &db_guard,
                            "save",
                            json!({
                                "id": t.id,
                                "title": cur_title.chars().take(40).collect::<String>(),
                                "category": t.category,
                                "created": false,
                                "attachments": 0,
                                "who": "agent",
                            }),
                        );
                        // 2026-12-17 L2：把「重算向量」的耗时编码移出数据库锁（见函数末尾注释）。
                        let embed_plan = crate::backfill::prepare_embed_static_item(&db_guard, t.id);
                        drop(db_guard);
                        spawn_embed_outside_lock(st.clone(), t.id, embed_plan);
                        return Json(json!({
                            "ok": true,
                            "mode": "merged",
                            "action": "merge",
                            "target": t,
                            "chars": text.chars().count(),
                            "decidedBy": decided,
                            "near": near_json,
                            "changed": true,
                            "version": new_ver,
                            "bodyLength": new_body.chars().count(),
                            "tip": tip,
                        }))
                        .into_response();
                    }
                }
            }
        }
    }

    // ② 定类目：跟最近邻走（够像才敢跟），否则按域兜底（旧 remember.mjs ②）
    let cat_exists = |name: &str| crate::remember::category_exists(&db_guard, name);
    let (category, decided_by) = crate::remember::choose_category(
        explicit_cat,
        &domain,
        workspace.as_deref(),
        top.as_ref(),
        &cat_exists,
    );

    let first_line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(text)
        .trim_start_matches(['#', '>', '*', '-', ' '])
        .chars()
        .take(80)
        .collect::<String>();
    let title = body
        .get("title")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().chars().take(80).collect::<String>())
        .unwrap_or(first_line);

    // 交接兜底类目（交接\<工作区>）第一次用时可能还不存在 ⇒ 旧版由 remember 显式建
    let need_create_category = domain == "handover" && !crate::remember::category_exists(&db_guard, &category);

    // 摘要 / 摘要头 / 关键词：显式给优先；否则从正文提取（旧 text.mjs extractFields）
    let summary_param = body.get("summary").and_then(|v| v.as_str());
    let (auto_summary, auto_kws, auto_head) = crate::remember::derive_fields(text, summary_param);
    let summary_text: String = match summary_param {
        Some(s) if !s.trim().is_empty() => s.to_string(),
        _ => auto_summary,
    };
    let summary_head: String = body
        .get("summaryHead")
        .and_then(|v| v.as_str())
        .or_else(|| body.get("summary_head").and_then(|v| v.as_str()))
        .map(|s| s.to_string())
        .unwrap_or(auto_head);
    let keywords: Vec<String> = match body.get("keywords").and_then(|v| v.as_array()) {
        Some(arr) => arr.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        None => auto_kws,
    };
    let keywords_json = if keywords.is_empty() { Value::Null } else { json!(keywords) };
    let aliases: Vec<String> = match body.get("aliases").and_then(|v| v.as_array()) {
        Some(arr) => arr.iter().filter_map(|v| v.as_str().map(String::from)).collect(),
        None => Vec::new(),
    };
    let aliases_json = json!(aliases);

    let (hdr_id, hdr_name) = resolve_write_author(&st.paths.data_root, &headers);
    let by = body.get("by").and_then(|v| v.as_str()).unwrap_or("api");
    let now = Utc::now().timestamp_millis();
    let today = Utc::now().format("%Y-%m-%d").to_string();
    let rnd: u32 = rand::thread_rng().gen();
    // 显式给了 rel（/save upsert 用）：走 upsert 分支；否则沿用 remember 的随机 rel
    let explicit_rel = body.get("rel").and_then(|v| v.as_str()).filter(|s| !s.trim().is_empty());
    let rel = explicit_rel
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("{domain}://{now}-{rnd:08x}"));

    let ho_mark = crate::remember::HO_MARK;
    let final_body = if domain == "handover" && !text.contains(ho_mark) {
        format!(
            "{text}{}",
            address_template(
                &st.paths.data_root,
                "\n\n---\n（给下一个我：开机后先按这份交接 ＋ 当前工作区 ＋ {user}第一句话，去记忆库搜相关条目再动手。竞争档不进常量注入了 —— 不搜就等于失忆，而且自己不觉得。）"
            )
        )
    } else {
        text.to_string()
    };

    let warn = top
        .as_ref()
        .filter(|t| t.score >= crate::remember::NEAR_WARN_AT)
        .map(|t| {
            format!(
                "注意：id={}（{}）讲的是相近的事，确认不是重复",
                t.id, t.score
            )
        });

    if dry_run {
        return Json(json!({
            "ok": true,
            "mode": "dry-run",
            "action": "create",
            "title": title,
            "category": category,
            "domain": domain,
            "decidedBy": decided_by,
            "near": near_json,
            "chars": text.chars().count(),
            "wouldCreateCategory": need_create_category,
            "dryRun": true,
            "warn": warn,
        }))
        .into_response();
    }

    // ── /save upsert：rel 已存在则按 COALESCE 语义更新（旧 saveItem） ──
    if explicit_rel.is_some() {
        if let Ok((cur_id, cur_ver)) = db_guard.query_row(
            "SELECT id, version FROM items WHERE rel = ?",
            params![rel],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        ) {
            // 旧 saveItem：给了 expectedVersion 就把它拼进 WHERE（不匹配 ⇒ changes=0 ⇒ 409）
            let expected = body.get("expectedVersion").and_then(|v| v.as_i64());
            let new_ver = cur_ver + 1;
            let res = if let Some(exp) = expected {
                db_guard.execute(
                    "UPDATE items SET title=?, category=?, body=?, status=COALESCE(?, status), version=?, indexed_at=? WHERE id=? AND version=?",
                    params![title, category, final_body, body.get("status").and_then(|v| v.as_str()), new_ver, now, cur_id, exp],
                )
            } else {
                db_guard.execute(
                    "UPDATE items SET title=?, category=?, body=?, status=COALESCE(?, status), version=?, indexed_at=? WHERE id=? AND version=?",
                    params![title, category, final_body, body.get("status").and_then(|v| v.as_str()), new_ver, now, cur_id, cur_ver],
                )
            };
            match res {
                Ok(0) => {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "ok": false,
                            "code": "version-conflict",
                            "error": format!("版本冲突：期望 v{:?} 与当前 v{} 不一致，未写入", expected, cur_ver),
                            "current": { "id": cur_id, "version": cur_ver },
                        })),
                    )
                        .into_response();
                }
                Ok(_) => {
                    if domain == "memory" {
                        let _ = crate::tasks::sweep_dream_pending(&db_guard);
                    }
                    crate::lifecycle::log_activity(&db_guard, "save", json!({
                        "id": cur_id, "title": title.chars().take(40).collect::<String>(),
                        "category": category, "created": false, "attachments": 0, "who": "agent",
                    }));
                    // 2026-12-17 L2：重算向量移出数据库锁（只在 memory 域；见函数末尾 finish_embed_outside_lock）。
                    let embed_plan = if domain == "memory" {
                        crate::backfill::prepare_embed_static_item(&db_guard, cur_id)
                    } else {
                        None
                    };
                    drop(db_guard);
                    spawn_embed_outside_lock(st.clone(), cur_id, embed_plan);
                    return Json(json!({
                        "ok": true, "mode": "updated", "action": "update", "id": cur_id,
                        "title": title, "category": category, "domain": domain,
                        "version": new_ver, "updated": true,
                        "author": hdr_id, "authorId": hdr_id, "authorName": hdr_name,
                    }))
                    .into_response();
                }
                Err(e) => {
                    return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response();
                }
            }
        }
    }

    // ── 结构化字段（照旧 Node saveItem 口径）──
    let tag = body
        .get("tag")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("常规");
    let inject_kind = body
        .get("injectKind")
        .or_else(|| body.get("inject_kind"))
        .and_then(|v| v.as_str())
        .filter(|s| matches!(*s, "none" | "index" | "always"))
        .unwrap_or("none");
    let importance = body
        .get("importance")
        .and_then(|v| v.as_i64())
        .map(|n| n.clamp(1, 5))
        .unwrap_or(3);
    let pinned = body
        .get("pinned")
        .and_then(|v| v.as_bool())
        .map(|b| if b { 1i64 } else { 0i64 })
        .unwrap_or(0);
    let tier = body
        .get("tier")
        .and_then(|v| v.as_str())
        .filter(|s| matches!(*s, "dynamic" | "buffer" | "hot" | "cold"))
        .unwrap_or("dynamic");
    let track = body
        .get("track")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("agent");
    let scope = body
        .get("scope")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("user-global");
    let agent_key = body
        .get("agentKey")
        .or_else(|| body.get("agent_key"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
        .or_else(|| {
            body.get("agent")
                .or_else(|| body.get("authorId"))
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
        })
        .unwrap_or_default();
    if domain == "handover" {
        ensure_handover_id_floor(&db_guard, HANDOVER_ID_FLOOR);
    }

    let res = db_guard.execute(
        "INSERT INTO items (rel, title, category, tag, mtime, aliases, summary, summary_head, body, keywords, status, version, source, domain, workspace_key, indexed_at, author_id, author_name, inject_kind, importance, pinned, tier, track, scope, agent_key, origin, section)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'active', 1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        params![
            rel,
            title,
            category,
            tag,
            today,
            aliases_json.to_string(),
            summary_text,
            summary_head,
            final_body,
            keywords_json.to_string(),
            format!("填表:{by}"),
            domain,
            workspace.clone().unwrap_or_default(),
            now,
            hdr_id,
            hdr_name,
            inject_kind,
            importance,
            pinned,
            tier,
            track,
            scope,
            agent_key,
            body.get("origin").and_then(|v| v.as_str()),
            body.get("section").and_then(|v| v.as_str()),
        ],
    );
    match res {
        Ok(_) => {
            let id = db_guard.last_insert_rowid();
            // 交接兜底类目第一次用时自动建出来（旧 remember.mjs 的 needCreateCategory）
            if need_create_category {
                let next_seq: i64 = db_guard
                    .query_row("SELECT COALESCE(MAX(seq),0) FROM categories", [], |r| r.get(0))
                    .unwrap_or(0)
                    + 1;
                let _ = db_guard.execute(
                    "INSERT OR IGNORE INTO categories (seq, name, description, created_at) VALUES (?1,?2,?3,?4)",
                    params![next_seq, category, "交接域兜底类目，首次写入时自动建", now],
                );
            }
            // 2026-12-17 L2：重算向量移出数据库锁（只在 memory 域；见 finish_embed_outside_lock）。
            let embed_plan = if domain == "memory" {
                crate::backfill::prepare_embed_static_item(&db_guard, id)
            } else {
                None
            };
            // 变更审计 create（旧 saveItem：fields=['create']）
            crate::audit::audit_write(
                &db_guard,
                by,
                id,
                "create",
                &["create".to_string()],
                None,
                Some(&crate::audit::snapshot_row(Some(&final_body), Some(&summary_text))),
                Some(1),
                body.get("note").and_then(|v| v.as_str()),
            );
            // 活动流水 save
            crate::lifecycle::log_activity(&db_guard, "save", json!({
                "id": id,
                "title": title.chars().take(40).collect::<String>(),
                "category": category,
                "created": true,
                "attachments": 0,
                "who": "agent",
            }));
            let mut resp = json!({
                "ok": true,
                "mode": "created",
                "action": "create",
                "id": id,
                "title": title,
                "category": category,
                "domain": domain,
                "decidedBy": decided_by,
                "near": near_json,
                "summary": summary_text,
                "chars": text.chars().count(),
                "author": hdr_id,
                "authorId": hdr_id,
                "authorName": hdr_name,
            });
            if let Some(w) = warn {
                resp["warn"] = json!(w);
            }
            if need_create_category {
                resp["createdCategory"] = json!(category);
            }
            if domain == "handover" {
                resp["table"] = json!("items@handover.db(handover)");
            }
            drop(db_guard);
            spawn_embed_outside_lock(st.clone(), id, embed_plan);
            Json(resp).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

/// Optimistic-lock edit (`POST /edit`): atomic `WHERE id=? AND version=?` -> HTTP 409 on conflict.
async fn handle_edit(State(st): State<MemoryState>, Json(body): Json<Value>) -> Response {
    let Some(id) = body.get("id").and_then(|v| v.as_i64()) else {
        return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "id 必填" }))).into_response();
    };
    let expected_ver = body.get("expectedVersion").and_then(|v| v.as_i64());
    // 旧编辑接口 `expectedVersion` 给了就必须是数字（null/缺省 = 没给）
    if let Some(ev) = body.get("expectedVersion") {
        if !ev.is_null() && !ev.is_i64() {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "code": "bad-expected-version", "error": format!("expectedVersion 要是数字，收到 {}", ev) })),
            )
                .into_response();
        }
    }

    let in_main = {
        let db = lock_resp!(st.main_db, "main_db");
        db.query_row("SELECT COUNT(*) FROM items WHERE id = ?", params![id], |r| r.get::<_, i64>(0))
            .unwrap_or(0)
            > 0
    };
    let db = if in_main {
        lock_resp!(st.main_db, "main_db")
    } else {
        lock_resp!(st.handover_db, "handover_db")
    };

    // 读整行能改的列（旧 editItem 支持这些字段透传；顺手取 keywords/tier 供 item_history 留档）
    let (cur_keywords, cur_tier): (String, String) = db
        .query_row(
            "SELECT COALESCE(keywords,'[]'), COALESCE(tier,'dynamic') FROM items WHERE id = ?",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap_or_else(|_| ("[]".to_string(), "dynamic".to_string()));
    type Row = (
        String, String, String, String, String, i64,        // title, summary, body, category, status, version
        String, String, Option<i64>, String, String, i64,   // aliases, origin, verified_at, track, scope, pinned
        String, String, String,                             // section, inject_kind, domain
    );
    let Ok((cur_title, cur_summary, cur_body, cur_cat, cur_status, cur_ver, cur_aliases, cur_origin, cur_verified_at, cur_track, cur_scope, cur_pinned, cur_section, cur_inject_kind, cur_domain)) = db
        .query_row::<Row, _, _>(
            "SELECT title, COALESCE(summary,''), COALESCE(body,''), category, status, version,
                    COALESCE(aliases,'[]'), COALESCE(origin,''), verified_at, COALESCE(track,'agent'),
                    COALESCE(scope,'user-global'), COALESCE(pinned,0), COALESCE(section,''), COALESCE(inject_kind,'none'), COALESCE(domain,'memory')
             FROM items WHERE id = ?",
            params![id],
            |r| {
                Ok((
                    r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?,
                    r.get(6)?, r.get(7)?, r.get(8)?, r.get(9)?, r.get(10)?, r.get(11)?,
                    r.get(12)?, r.get(13)?, r.get(14)?,
                ))
            },
        )
    else {
        return (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": format!("条目不存在：{id}") }))).into_response();
    };

    if let Some(exp) = expected_ver {
        if exp != cur_ver {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "ok": false,
                    "code": "version-conflict",
                    "error": format!("版本冲突：提交的 v{exp} 与当前 v{cur_ver} 不一致，未写入"),
                    "current": { "id": id, "version": cur_ver, "title": cur_title, "body": cur_body },
                })),
            )
                .into_response();
        }
    }

    let mut changed: Vec<String> = Vec::new();
    let mut new_body = cur_body.clone();
    if let Some(b) = body.get("body").and_then(|v| v.as_str()) {
        new_body = b.to_string();
        changed.push("body".to_string());
    }
    if let Some(reps) = body.get("replace").and_then(|v| v.as_array()) {
        for r in reps {
            let find = r.get("find").and_then(|v| v.as_str()).unwrap_or("");
            let with = r.get("with").and_then(|v| v.as_str()).unwrap_or("");
            if find.is_empty() {
                continue;
            }
            let hits = new_body.matches(find).count();
            if hits == 0 {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "error": format!("要替换的片段没找到：「{}」—— 先 /get 看一眼当前正文", find.chars().take(50).collect::<String>()) })),
                )
                    .into_response();
            }
            new_body = new_body.replace(find, with);
            changed.push(format!("replace×{hits}"));
        }
    }
    // 旧 editItem：append 先削掉正文尾部空白 + 补两行空行 + trim + 尾换行
    if let Some(app) = body.get("append").and_then(|v| v.as_str()) {
        let trimmed = app.trim();
        if !trimmed.is_empty() {
            let base = new_body.trim_end();
            new_body = format!("{base}\n\n{trimmed}\n");
            changed.push("append".to_string());
        }
    }

    // 旧 VALID_STATUS = ['active','superseded','archived']
    if let Some(s) = body.get("status").and_then(|v| v.as_str()) {
        if !matches!(s, "active" | "superseded" | "archived") {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": "status 只能是 active / superseded / archived" })),
            )
                .into_response();
        }
    }

    let new_title = body.get("newTitle").and_then(|v| v.as_str()).unwrap_or(&cur_title);
    if body.get("newTitle").is_some() {
        changed.push("title".to_string());
    }
    let new_summary = body.get("summary").and_then(|v| v.as_str()).unwrap_or(&cur_summary);
    if body.get("summary").is_some() {
        changed.push("summary".to_string());
    }
    let new_cat = body.get("category").and_then(|v| v.as_str()).unwrap_or(&cur_cat);
    if body.get("category").is_some() {
        changed.push("category".to_string());
    }
    let new_status = body.get("status").and_then(|v| v.as_str()).unwrap_or(&cur_status);
    if body.get("status").is_some() {
        changed.push(format!("status→{new_status}"));
    }
    let new_aliases: String = match body.get("aliases").and_then(|v| v.as_array()) {
        Some(arr) => {
            changed.push("aliases".to_string());
            json!(arr).to_string()
        }
        None => cur_aliases.clone(),
    };
    let new_origin: String = body
        .get("origin")
        .and_then(|v| v.as_str())
        .map(|s| {
            changed.push("origin".to_string());
            s.to_string()
        })
        .unwrap_or_else(|| cur_origin.clone());
    let new_domain: String = body
        .get("domain")
        .and_then(|v| v.as_str())
        .map(|s| {
            changed.push("domain".to_string());
            s.to_string()
        })
        .unwrap_or_else(|| cur_domain.clone());
    let verified_now = body.get("verified").and_then(|v| v.as_bool()).unwrap_or(false);
    let new_verified_at: Option<i64> = if verified_now {
        changed.push("verified".to_string());
        Some(Utc::now().timestamp_millis())
    } else {
        cur_verified_at
    };
    let new_track: String = body
        .get("track")
        .and_then(|v| v.as_str())
        .map(|s| {
            changed.push("track".to_string());
            s.to_string()
        })
        .unwrap_or_else(|| cur_track.clone());
    let new_scope: String = body
        .get("scope")
        .and_then(|v| v.as_str())
        .map(|s| {
            changed.push("scope".to_string());
            s.to_string()
        })
        .unwrap_or_else(|| cur_scope.clone());
    let new_section: String = body
        .get("section")
        .and_then(|v| v.as_str())
        .map(|s| {
            changed.push("section".to_string());
            s.to_string()
        })
        .unwrap_or_else(|| cur_section.clone());
    let new_inject_kind: String = body
        .get("injectKind")
        .or_else(|| body.get("inject_kind"))
        .and_then(|v| v.as_str())
        .filter(|s| matches!(*s, "none" | "index" | "always"))
        .map(|s| {
            changed.push("inject_kind".to_string());
            s.to_string()
        })
        .unwrap_or_else(|| cur_inject_kind.clone());
    let new_pinned: i64 = match body.get("pinned") {
        Some(Value::Bool(b)) => {
            changed.push("pinned".to_string());
            if *b { 1 } else { 0 }
        }
        Some(Value::Number(n)) if n.as_i64().is_some() => {
            changed.push("pinned".to_string());
            if n.as_i64().unwrap() != 0 { 1 } else { 0 }
        }
        _ => cur_pinned,
    };
    if verified_now || body.get("pinned").is_some() || body.get("section").is_some() {
        // 旧 `pinned:false` 显式也能取消置顶（bool 分支已处理）
    }

    // 旧行为：没给任何要改的东西 ⇒ 直接拦（早期 Rust 实现会白 bump 版本号）
    if changed.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "没给任何要改的东西：body / replace / append / status / summary / aliases / verified 至少给一个" })),
        )
            .into_response();
    }

    let new_ver = cur_ver + 1;
    let now = Utc::now().timestamp_millis();

    let touched = db
        .execute(
            "UPDATE items SET title=?, summary=?, body=?, category=?, status=?, version=?, indexed_at=?,
                    aliases=?, origin=?, verified_at=?, track=?, scope=?, section=?, inject_kind=?, pinned=?, domain=?
             WHERE id=? AND version=?",
            params![
                new_title, new_summary, new_body, new_cat, new_status, new_ver, now,
                new_aliases, new_origin, new_verified_at, new_track, new_scope, new_section, new_inject_kind, new_pinned, new_domain,
                id, cur_ver
            ],
        )
        .unwrap_or(0);
    if touched == 0 {
        return (
            StatusCode::CONFLICT,
            Json(json!({ "ok": false, "code": "version-conflict", "error": "并发更新冲突，未写入" })),
        )
            .into_response();
    }
    if in_main {
        // 正文改了（version+1）⇒ 该条在 dream_pending 的旧待办立刻失效，顺手清掉，
        // 不用等下一次做梦 apply 或每小时一次的调度 tick。
        let _ = crate::tasks::sweep_dream_pending(&db);
    }
    // 2026-12-17 L2：重算向量是耗时 ONNX 编码，不能持有 main_db 锁做（会堵住其它所有读写）。
    // 这里只做锁内的轻量准备（读该条最新文本 + 文本指纹），编码与写回交给锁外的 finish_embed_outside_lock。
    let embed_plan = if in_main {
        crate::backfill::prepare_embed_static_item(&db, id)
    } else {
        None
    };
    let by_actor = body.get("by").and_then(|v| v.as_str()).unwrap_or("api");
    let edit_reason = body
        .get("reason")
        .or_else(|| body.get("note"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let fallback_reason = changed.join(", ");
    let history_reason = if edit_reason.trim().is_empty() {
        fallback_reason.as_str()
    } else {
        edit_reason
    };
    if let Err(e) = crate::item_history::record_snapshot(
        &db,
        &crate::item_history::HistorySnapshot {
            item_id: id,
            version: cur_ver,
            action: "edit",
            actor: by_actor,
            reason: history_reason,
            title: &cur_title,
            summary: &cur_summary,
            body: &cur_body,
            category: &cur_cat,
            status: &cur_status,
            aliases: &cur_aliases,
            keywords: &cur_keywords,
            tier: &cur_tier,
            related_ids_json: "[]",
            archived_at: now,
        },
    ) {
        eprintln!("[console-memory] record_snapshot failed for item #{id}: {e}");
    }
    // 变更审计（旧 editItem：status-only 记 'status'，其余记 'update'）
    let audit_action = if changed.len() == 1 && changed[0].starts_with("status→") {
        "status"
    } else {
        "update"
    };
    crate::audit::audit_write(
        &db,
        by_actor,
        id,
        audit_action,
        &changed,
        Some(&crate::audit::snapshot_row(Some(&cur_body), Some(&cur_summary))),
        Some(&crate::audit::snapshot_row(Some(&new_body), Some(new_summary))),
        Some(new_ver),
        body.get("note").and_then(|v| v.as_str()),
    );
    // 活动流水 edit（旧 Node items.mjs: `logEventAs(db,'edit',{id,title,changed,note})`）
    crate::lifecycle::log_activity(&db, "edit", json!({
        "id": id,
        "title": new_title.chars().take(40).collect::<String>(),
        "changed": changed,
        "note": body.get("note").and_then(|v| v.as_str()).map(|s| s.chars().take(200).collect::<String>()),
        "who": body.get("by").and_then(|v| v.as_str()).unwrap_or("agent"),
    }));
    // 锁内的事全做完 ⇒ 释放 main_db 锁，再在锁外编码并写回向量（指纹仍一致才写）。
    drop(db);
    spawn_embed_outside_lock(st.clone(), id, embed_plan);
    Json(json!({
        "ok": true,
        "id": id,
        "version": new_ver,
        "changed": changed,
        "bodyLength": new_body.chars().count(),
        "status": new_status,
        "summary": new_summary,
        "title": new_title,
        "category": new_cat,
    }))
    .into_response()
}


async fn handle_pool_get(State(st): State<MemoryState>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let db = lock_json!(st.main_db, "main_db");
    // ⚠️ 2026-12-09：不传 limit 就给全量。原先 unwrap_or(5) —— 不传时只返 5 条，
    //    比传 200 还少。老大要求「后端有多少前端就显示多少」，默认不该截断。
    //    传了 limit 就按传的来（pool_search 里只剩 max(1) 下限，不再有 200 上限）。
    let lim = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(usize::MAX);
    // ⚠️ 2026-12-09：pool_search 改用实时热度（不再用静态 heat_pct + 硬写 >=30），
    //    half_life_hours 必须从配置读，否则衰减算出来跟 /buffer 对不上。
    let cfg = crate::lifecycle::LifecycleCfg::load_from_dir(&st.paths.memory_dir);
    let r = pool::pool_search(
        &db,
        q.get("workspace").map(String::as_str),
        q.get("kind").map(String::as_str),
        q.get("q").map(String::as_str),
        lim,
        cfg.half_life_hours,
    );
    // 活动流水 pool_hit（旧 Node：items 非空时 `logEventAs(db,'pool_hit',{q,workspace,kind,ids,session})`）
    let hit_n = r.get("items").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
    if hit_n > 0 {
        let ids: Vec<i64> = r
            .get("items")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().take(10).filter_map(|x| x.get("id").and_then(|i| i.as_i64())).collect())
            .unwrap_or_default();
        crate::lifecycle::log_activity(&db, "pool_hit", json!({
            "q": r.get("q").cloned().unwrap_or(Value::Null),
            "workspace": json!(q.get("workspace")),
            "kind": json!(q.get("kind")),
            "ids": ids,
            "session": json!(q.get("session")),
            "who": "agent",
        }));
    }
    Json(r)
}

async fn handle_pool_post(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (hdr_id, hdr_name) = resolve_write_author(&st.paths.data_root, &headers);
    let ws = body
        .get("workspace")
        .or_else(|| body.get("workspace_key"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let kind = body
        .get("kind")
        .or_else(|| body.get("event_kind"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let text = body
        .get("body")
        .or_else(|| body.get("text"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let by = body.get("by").and_then(|v| v.as_str()).unwrap_or("pool");
    let dry_run = body.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false);
    // ⚠️ 2026-12-13 加：可选来源空间（VR 花园自动打标签用）。
    //
    //    契约：`sourceSpace`（JSON body，可选，字符串）。目前只认 `"vr-garden"`
    //    ＝ 当前会话在 VR 花园专用工作区；不传/传 null/传空串 ⇒ 普通写入。
    //
    //    为什么在 HTTP 层就拦一次非法取值：pool_write 里也拦，但这一层先拦能给出
    //    明确的 400 + 文案，调用方（console-mcp 那边的花园收尾工具）一眼看出是自己
    //    字段拼错了，而不是从 ok:false 的堆栈里猜。
    //    ⚠️ 只在「传了非空值」时才校验 —— 老调用方不带这个字段，走的是完全相同的
    //       旧路径，回执形状也不变（见 pool.rs 的 attach_space 注释）。
    let source_space = match body.get("sourceSpace").and_then(|v| v.as_str()) {
        Some(raw) if !raw.trim().is_empty() => match pool::norm_source_space(Some(raw)) {
            Ok(v) => v,
            Err(e) => {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response();
            }
        },
        _ => None,
    };

    let db = lock_resp!(st.main_db, "main_db");
    let r = pool::pool_write(
        &db,
        ws,
        kind,
        text,
        by,
        dry_run,
        hdr_id.as_deref(),
        hdr_name.as_deref(),
        source_space,
    );
    let code = if r["ok"].as_bool() == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    // 活动流水 pool_write（旧 Node：成功后 `logEventAs(db,'pool_write',{id,kind,workspace,session,author})`）
    if r["ok"].as_bool() == Some(true) && !dry_run {
        crate::lifecycle::log_activity(&db, "pool_write", json!({
            "id": r.get("id").cloned().unwrap_or(Value::Null),
            "kind": kind,
            "workspace": ws,
            "session": body.get("session").cloned().unwrap_or(Value::Null),
            "author": hdr_id,
            "who": "agent",
        }));
    }
    (code, Json(r)).into_response()
}

/// `/pool/stats` —— 竞争档分布统计。
///
/// ⚠️ 2026-12-06 重写（结构比对发现）：原来 `pool::pool_stats` 只回 `{ok,total}`，
///    而正本回的是 `{ok,total,formatted,legacy,byKind,byWorkspace,kinds}` ——
///    前端要按 `byKind` 画分布、按 `byWorkspace` 分组，只有 total 什么也画不出来。
async fn handle_pool_stats(State(st): State<MemoryState>) -> Json<Value> {
    let db = lock_json!(st.main_db, "main_db");
    Json(crate::statsmod::pool_stats(&db))
}

async fn handle_account_open(State(st): State<MemoryState>, headers: HeaderMap) -> Response {
    let (hdr_id, _) = resolve_author(&headers);
    let Some(aid) = hdr_id else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "no-identity", "error": "缺 x-mem3-agent 身份头" })),
        )
            .into_response();
    };
    match buckets::open_account(&st.paths, &aid) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn handle_agent_budget_get(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let who = match authorize_scoped_agent(&st, &headers, &q, "预算") {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    Json(buckets::get_inject_budget(&st.paths, &who)).into_response()
}

async fn handle_agent_budget_post(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    Json(body): Json<Value>,
) -> Response {
    let who = match authorize_scoped_agent(&st, &headers, &q, "预算") {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let reset = body.get("reset").and_then(|v| v.as_bool()).unwrap_or(false);
    let chars = body.get("chars").and_then(|v| v.as_i64());
    match buckets::set_inject_budget(&st.paths, &who, chars, reset) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(e)).into_response(),
    }
}

/// `/agents` —— 列出所有 agent 桶。
///
/// ⚠️ 2026-12-06 重写（结构比对发现）：原来只回一个 id 字符串数组
///    `{ok, agents: ["codex","dot"]}`，而正本回的是**带元信息的对象数组**：
///    `{ok, default, agents: [{id, db, existed, injectBudget, injectBudgetSource}]}`。
///    前端按 `a.injectBudget` 取值会拿到 undefined。
async fn handle_agents(State(st): State<MemoryState>) -> Json<Value> {
    Json(crate::statsmod::list_agents(
        &st.paths.memory_dir,
        crate::buckets::DEFAULT_AGENT,
    ))
}

async fn handle_bucket_default(
    State(st): State<MemoryState>,
    AxumPath(which): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    handle_bucket_action(State(st), AxumPath((which, "list".to_string())), headers, Query(q), None).await
}

async fn handle_bucket_save(
    State(st): State<MemoryState>,
    AxumPath(which): AxumPath<String>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    handle_bucket_action(State(st), AxumPath((which, "save".to_string())), headers, Query(q), body).await
}

async fn handle_bucket_action(
    State(st): State<MemoryState>,
    AxumPath((which, action)): AxumPath<(String, String)>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    if which != "user" && which != "agent" {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": format!("未知桶：{which}") })),
        )
            .into_response();
    }
    let agent_id = match authorize_scoped_agent(&st, &headers, &q, "永久层") {
        Ok(a) => a,
        Err(resp) => return resp,
    };
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));

    match action.as_str() {
        "list" => match buckets::list_memos(&st.paths, &which, &agent_id, false) {
            Ok(items) => Json(json!({
                "ok": true,
                "bucket": which,
                "agentId": agent_id,
                "count": items.len(),
                "items": items,
                "stats": buckets::stats_memo(&st.paths, &which, &agent_id),
            }))
            .into_response(),
            Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
        },
        "find" => {
            let needle = q.get("q").map(String::as_str).unwrap_or("");
            // ⚠️ 2026-12-09：原先默认 20，不传 limit 时永久层搜索只返 20 条。
            //    改成不传就给全量（find_memos 里已放开 200 上限）。
            let limit = q
                .get("limit")
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(usize::MAX);
            match buckets::find_memos(&st.paths, &which, &agent_id, needle, limit) {
                Ok(items) => Json(json!({
                    "ok": true,
                    "bucket": which,
                    "agentId": agent_id,
                    "q": needle,
                    "count": items.len(),
                    "items": items,
                }))
                .into_response(),
                Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
            }
        }
        "stats" => Json(json!({
            "ok": true,
            "bucket": which,
            "agentId": agent_id,
            "stats": buckets::stats_memo(&st.paths, &which, &agent_id),
        }))
        .into_response(),
        "save" => {
            let topic = b.get("topic").and_then(|v| v.as_str()).unwrap_or("");
            let content = b.get("content").and_then(|v| v.as_str()).unwrap_or("");
            let detail = b.get("detail").and_then(|v| v.as_str());
            let keywords = b.get("keywords").and_then(|v| v.as_str());
            let source_item_id = b.get("sourceItemId").and_then(|v| v.as_i64());
            let shared = b.get("shared").and_then(|v| v.as_bool()).unwrap_or(false);
            match buckets::save_memo(&st.paths, &which, &agent_id, topic, content, detail, keywords, source_item_id, shared) {
                Ok(mut v) => {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("bucket".into(), json!(which));
                        obj.insert("agentId".into(), json!(agent_id));
                        obj.insert("stats".into(), buckets::stats_memo(&st.paths, &which, &agent_id));
                    }
                    Json(v).into_response()
                }
                Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
            }
        }
        "edit" => {
            let Some(id) = b.get("id").and_then(|v| v.as_i64()) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "id-required", "error": "edit 要带 id" }))).into_response();
            };
            match buckets::edit_memo(
                &st.paths,
                &which,
                &agent_id,
                id,
                b.get("topic").and_then(|v| v.as_str()),
                b.get("content").and_then(|v| v.as_str()),
                b.get("detail").and_then(|v| v.as_str()),
                b.get("keywords").and_then(|v| v.as_str()),
                b.get("shared").and_then(|v| v.as_bool()),
            ) {
                Ok(mut v) => {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("bucket".into(), json!(which));
                        obj.insert("agentId".into(), json!(agent_id));
                        obj.insert("stats".into(), buckets::stats_memo(&st.paths, &which, &agent_id));
                    }
                    Json(v).into_response()
                }
                Err((code, err)) => {
                    let st_code = if code == "no-memo" { StatusCode::NOT_FOUND } else { StatusCode::BAD_REQUEST };
                    (st_code, Json(json!({ "ok": false, "bucket": which, "agentId": agent_id, "code": code, "error": err }))).into_response()
                }
            }
        }
        "supersede" => {
            let Some(old_id) = b.get("id").or_else(|| b.get("oldId")).and_then(|v| v.as_i64()) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "id-required", "error": "supersede 要带 id" }))).into_response();
            };
            let new_id = b.get("byId").or_else(|| b.get("newId")).and_then(|v| v.as_i64());
            match buckets::supersede_memo(&st.paths, &which, &agent_id, old_id, new_id) {
                Ok(mut v) => {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("bucket".into(), json!(which));
                        obj.insert("agentId".into(), json!(agent_id));
                        obj.insert("stats".into(), buckets::stats_memo(&st.paths, &which, &agent_id));
                    }
                    Json(v).into_response()
                }
                Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
            }
        }
        "versions" => {
            let Some(id) = q.get("id").and_then(|s| s.parse::<i64>().ok()).or_else(|| b.get("id").and_then(|v| v.as_i64())) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "id-required", "error": "versions 要带 ?id=" }))).into_response();
            };
            match buckets::list_versions(&st.paths, &which, &agent_id, id) {
                Ok(mut v) => {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("bucket".into(), json!(which));
                        obj.insert("agentId".into(), json!(agent_id));
                    }
                    Json(v).into_response()
                }
                Err((code, err)) => {
                    let st_code = if code == "no-memo" { StatusCode::NOT_FOUND } else { StatusCode::BAD_REQUEST };
                    (st_code, Json(json!({ "ok": false, "bucket": which, "agentId": agent_id, "code": code, "error": err }))).into_response()
                }
            }
        }
        "restore" => {
            let Some(id) = b.get("id").and_then(|v| v.as_i64()) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "code": "id-required", "error": "id 必填" }))).into_response();
            };
            let Some(ver) = b.get("version").and_then(|v| v.as_i64()) else {
                return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "version 必填" }))).into_response();
            };
            match buckets::restore_version(&st.paths, &which, &agent_id, id, ver) {
                Ok(mut v) => {
                    if let Some(obj) = v.as_object_mut() {
                        obj.insert("bucket".into(), json!(which));
                        obj.insert("agentId".into(), json!(agent_id));
                        obj.insert("stats".into(), buckets::stats_memo(&st.paths, &which, &agent_id));
                    }
                    Json(v).into_response()
                }
                Err((code, err)) => {
                    let st_code = if code == "no-memo" || code == "no-such-version" { StatusCode::NOT_FOUND } else { StatusCode::BAD_REQUEST };
                    (st_code, Json(json!({ "ok": false, "bucket": which, "agentId": agent_id, "code": code, "error": err }))).into_response()
                }
            }
        }
        "budget" => {
            let cid = q.get("id").and_then(|s| s.parse::<i64>().ok());
            Json(json!({
                "ok": true,
                "bucket": which,
                "agentId": agent_id,
                "budget": buckets::budget_report(&st.paths, &which, &agent_id, cid),
            }))
            .into_response()
        }
        "inject" => {
            let max_chars = q.get("maxChars").and_then(|s| s.parse::<usize>().ok());
            let r = buckets::render_inject(&st.paths, &which, &agent_id, max_chars);
            Json(json!({
                "ok": true,
                "bucket": which,
                "agentId": agent_id,
                "text": r.text,
                "chars": r.chars,
                "includedIds": r.included_ids,
                "skippedIds": r.skipped_ids,
            }))
            .into_response()
        }
        _ => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": format!("未知桶操作：{action}") }))).into_response(),
    }
}

async fn handle_tasks_list(State(st): State<MemoryState>, Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let db = lock_json!(st.main_db, "main_db");
    let mut out = tasks::list_tasks(&db, q.get("state").map(String::as_str), q.get("kind").map(String::as_str));
    let strict=!matches!(tasks::maintenance_auth(&st.paths.data_root), Ok(None));
    if let Some(arr)=out["tasks"].as_array_mut() {for t in arr {
        if strict || t["id"].as_str().is_some_and(|id|id.starts_with("extract-history-")) {redact_task_material(t);}
    }}
    Json(out)
}

async fn handle_tasks_get(State(st): State<MemoryState>, AxumPath(id): AxumPath<String>) -> Response {
    let db = lock_resp!(st.main_db, "main_db");
    match tasks::get_task(&db, &id) {
        Some(mut t) => {
            if id.starts_with("extract-history-") || !matches!(tasks::maintenance_auth(&st.paths.data_root), Ok(None)) { redact_task_material(&mut t); }
            Json(json!({ "ok": true, "task": t })).into_response()
        },
        None => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "code": "not-found", "error": format!("任务不存在：{id}") }))).into_response(),
    }
}

async fn handle_tasks_prompt(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<String>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Response {
    let db = lock_resp!(st.main_db, "main_db");
    let Some(t) = tasks::get_task(&db, &id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not-found", "error": format!("任务不存在：{id}") })),
        )
            .into_response();
    };
    let kind = t.get("kind").and_then(|v| v.as_str()).unwrap_or("digest");
    let total = t.get("total").and_then(|v| v.as_i64()).unwrap_or(0);
    let agent_id = headers
        .get("x-mem3-agent")
        .and_then(|v| v.to_str().ok())
        .or_else(|| q.get("agent").map(|s| s.as_str()))
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("maintenance-agent");
    let memory_base = q
        .get("base")
        .map(|s| s.trim().trim_end_matches('/').to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("host")
                .and_then(|v| v.to_str().ok())
                .map(|h| format!("http://{h}"))
        })
        .unwrap_or_else(|| "http://127.0.0.1:19391".to_string());
    let rendered = tasks::render_task_prompt(kind, &id, total, &memory_base, agent_id, &st.paths.data_root);
    Json(rendered).into_response()
}

async fn handle_tasks_create(State(st): State<MemoryState>, headers: HeaderMap, Json(body): Json<Value>) -> Json<Value> {
    if !matches!(tasks::maintenance_auth(&st.paths.data_root),Ok(None)) && !st.verify_internal_token(&headers) {
        return Json(json!({"ok":false,"code":"internal-token-required","error":"手动建单需要桌面内部授权"}));
    }
    let db = lock_json!(st.main_db, "main_db");
    let kind = body.get("kind").and_then(|v| v.as_str()).unwrap_or("");
    let cands = body
        .get("candidates")
        .or_else(|| body.get("payload"))
        .cloned()
        .unwrap_or_else(|| json!([]));
    let dedupe_key = body.get("dedupeKey").and_then(|v| v.as_str());
    let mut out = tasks::create_task(&db, kind, &cands, dedupe_key);
    if !matches!(tasks::maintenance_auth(&st.paths.data_root), Ok(None)) { redact_task_material(&mut out["task"]); }
    Json(out)
}

async fn handle_tasks_claim(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let (hdr_id, _) = resolve_author(&headers);
    let owner = hdr_id
        .or_else(|| b.get("owner").or_else(|| b.get("agentId")).and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_else(|| "unknown".to_string());
    let ttl_ms = b.get("ttlMs").and_then(|v| v.as_i64());
    let db = lock_resp!(st.main_db, "main_db");
    let r = tasks::claim_task(&db, &id, &owner, ttl_ms);
    let code = if r["ok"].as_bool() == Some(true) { StatusCode::OK } else { StatusCode::CONFLICT };
    (code, Json(r)).into_response()
}

async fn handle_tasks_renew(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let token = body.get("token").or_else(|| body.get("claimToken")).and_then(|v| v.as_str()).unwrap_or("");
    let ttl_ms = body.get("ttlMs").and_then(|v| v.as_i64());
    let db = lock_resp!(st.main_db, "main_db");
    let r = tasks::renew_lease(&db, &id, token, ttl_ms);
    let code = if r["ok"].as_bool() == Some(true) { StatusCode::OK } else { StatusCode::CONFLICT };
    (code, Json(r)).into_response()
}

async fn handle_tasks_submit(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let token = body
        .get("token")
        .or_else(|| body.get("claimToken"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let result = body.get("result").cloned().unwrap_or_else(|| json!({}));
    let db = lock_resp!(st.main_db, "main_db");
    let r = tasks::submit_task(&db, &id, token, &result);
    let code = if r["ok"].as_bool() == Some(true) {
        StatusCode::OK
    } else if r["code"].as_str() == Some("invalid-result") {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::CONFLICT
    };
    (code, Json(r)).into_response()
}

async fn handle_tasks_apply(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let (hdr_id, _) = resolve_author(&headers);
    let reviewer = b.get("reviewer").and_then(|v| v.as_str()).or(hdr_id.as_deref());
    let allow_archive = b.get("allowArchive").and_then(|v| v.as_bool()).unwrap_or(false);
    let db = lock_json!(st.main_db, "main_db");
    let token = b.get("token").or_else(|| b.get("claimToken")).and_then(Value::as_str);
    let is_extract = db
        .query_row("SELECT kind FROM maint_tasks WHERE id = ?", params![id], |r| r.get::<_, String>(0))
        .ok()
        .as_deref()
        == Some("extract");
    let out = if is_extract {
        let tdb = lock_json!(st.transcript_db, "transcript_db");
        transcript::apply_extract_task(&db, &tdb, &id, reviewer, b.get("result"), token)
    } else {
        tasks::apply_task(&db, &id, reviewer, allow_archive, b.get("result"), token)
    };
    if out.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        let models_root = models_root_of(&st);
        if is_extract {
            if let Some(arr) = out.get("episodicIds").and_then(|v| v.as_array()) {
                for eid in arr.iter().filter_map(|x| x.as_i64()) {
                    let _ = crate::episodic::try_embed_episodic_item(&db, eid, &st.paths.data_root, &models_root);
                }
            }
        } else if let Some(arr) = out.get("writtenIds").and_then(|v| v.as_array()) {
            for wid in arr.iter().filter_map(|x| x.as_i64()) {
                let _ = crate::backfill::try_embed_static_item(&db, wid, &st.paths.data_root, &models_root);
            }
        }
    }
    Json(out)
}

async fn handle_tasks_complete(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let notify: Vec<String> = b
        .get("notify")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
        .unwrap_or_default();
    let kind = b.get("kind").and_then(|v| v.as_str()).unwrap_or("maintenance");
    let db = lock_resp!(st.main_db, "main_db");
    let r = tasks::complete_task(&db, &id, &notify, kind);
    let code = if r["ok"].as_bool() == Some(true) { StatusCode::OK } else { StatusCode::CONFLICT };
    (code, Json(r)).into_response()
}

async fn handle_tasks_fail(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<Value>,
) -> Response {
    let token = body.get("token").or_else(|| body.get("claimToken")).and_then(|v| v.as_str()).unwrap_or("");
    let error = body.get("error").and_then(|v| v.as_str()).unwrap_or("failed");
    let requeue = body.get("requeue").and_then(|v| v.as_bool()).unwrap_or(true);
    let db = lock_resp!(st.main_db, "main_db");
    let r = tasks::fail_task(&db, &id, token, error, requeue);
    let code = if r["ok"].as_bool() == Some(true) { StatusCode::OK } else { StatusCode::CONFLICT };
    (code, Json(r)).into_response()
}

async fn handle_tasks_cancel(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<String>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let reason = body
        .and_then(|b| b.0.get("reason").and_then(|v| v.as_str()).map(String::from))
        .unwrap_or_else(|| "cancelled".to_string());
    let db = lock_json!(st.main_db, "main_db");
    Json(tasks::cancel_task(&db, &id, &reason))
}

async fn handle_tasks_expire(State(st): State<MemoryState>) -> Json<Value> {
    let db = lock_json!(st.main_db, "main_db");
    Json(tasks::expire_leases(&db))
}

async fn handle_tasks_notify_pending(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let lim = q.get("limit").and_then(|s| s.parse::<usize>().ok()).unwrap_or(20);
    let db = lock_json!(st.main_db, "main_db");
    Json(tasks::pending_notifications(&db, lim))
}

async fn handle_tasks_notify_claim(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let (hdr_id, _) = resolve_author(&headers);
    let owner = b
        .get("owner")
        .and_then(|v| v.as_str())
        .or(hdr_id.as_deref())
        .unwrap_or("worker");
    let lim = b.get("limit").and_then(|v| v.as_u64()).unwrap_or(20) as usize;
    let db = lock_json!(st.main_db, "main_db");
    Json(tasks::claim_notifications(&db, owner, lim))
}

async fn handle_tasks_notify_mark(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    let ok = body.get("ok").and_then(|v| v.as_bool()).unwrap_or(true);
    let ntok = body.get("notifyToken").and_then(|v| v.as_str());
    let err = body.get("error").and_then(|v| v.as_str());
    let db = lock_resp!(st.main_db, "main_db");
    let r = tasks::mark_notified(&db, id, ok, ntok, err);
    let code = if r["ok"].as_bool() == Some(true) { StatusCode::OK } else { StatusCode::CONFLICT };
    (code, Json(r)).into_response()
}

async fn handle_tasks_notify_pause(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<i64>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let paused = body
        .and_then(|b| b.0.get("paused").and_then(|v| v.as_bool()))
        .unwrap_or(true);
    let db = lock_json!(st.main_db, "main_db");
    Json(tasks::pause_notification(&db, id, paused))
}

async fn handle_dream_pending(State(st): State<MemoryState>) -> Json<Value> {
    let db = lock_json!(st.main_db, "main_db");
    Json(tasks::list_dream_pending(&db))
}

/// `/nightly` —— 问「现在该不该做梦」。
///
/// ⚠️⚠️ 2026-12-13 改（审查报告 H1）：原来「上次做梦时间」读的是
///    `MemoryState.last_nightly_ms` 那个**内存变量**，启动初值 0、重启归零。
///    现在改成现查 `tasks::last_dream_at_ms`（`maint_tasks` 最近一条 dream 的
///    `created_at`），和 `scheduler::run_scheduler` 用的是**同一个函数同一个来源**。
///
///    为什么必须这样：这条接口就是给人/插件「界面问一句要不要跑」用的。若它还读内存
///    变量，就会出现「进程刚重启 ⇒ /nightly 说该跑了，但调度器查库说才刚做过」——
///    两边各算各的，谁都不知道该信哪个。正本只有一个：任务表。
async fn handle_nightly(State(st): State<MemoryState>) -> Json<Value> {
    let db = lock_json!(st.main_db, "main_db");
    let last = tasks::last_dream_at_ms(&db);
    let gate = tasks::check_nightly_gate(&db, last, chrono::Utc::now().timestamp_millis());
    Json(json!({ "ok": true, "gate": gate }))
}

/// `/resident?threshold=50` —— 常驻层寿命分析。
///
/// ⚠️ 这条要读**外部** memento 库（`dsh-memento/memory.db`）做交叉分析：
///    判断"池子里有没有能覆盖它的条目"，那必须看两边。
///
/// ⚠️ 拿不到 memento 库时**如实报缺哪个文件**，不假装"没有可沉的条目" ——
///    后者会让人以为常驻层很健康。
async fn handle_resident(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let threshold = q
        .get("threshold")
        .and_then(|s| s.trim().parse::<i64>().ok())
        .unwrap_or(50);
    let stale_days = 30i64;

    // 找 memento 库：环境变量 → `$DSH_HOME/dsh-memento/memory.db` → `<数据根>/../dsh-memento/memory.db`
    let memento_path = std::env::var("MEMENTO_DB")
        .ok()
        .map(|s| std::path::PathBuf::from(s.trim()))
        .filter(|p| p.exists())
        .or_else(|| {
            std::env::var("DSH_HOME").ok().and_then(|h| {
                let p = std::path::PathBuf::from(h).join("dsh-memento").join("memory.db");
                p.exists().then_some(p)
            })
        })
        .or_else(|| {
            let p = st
                .paths
                .data_root
                .parent()
                .map(|x| x.join("dsh-memento").join("memory.db"))?;
            p.exists().then_some(p)
        });

    let Some(mpath) = memento_path else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({
                "ok": false,
                "code": "no-memento-db",
                "error": "找不到常驻层的 memento 库（试着找过 MEMENTO_DB / $DSH_HOME/dsh-memento/memory.db）。\
                          这条接口要读它做交叉分析 —— 读不到就不能说「没有该沉的条目」",
            })),
        )
            .into_response();
    };

    // ⚠️ **只读**打开：绝不动 memento 的库
    let mdb = match rusqlite::Connection::open_with_flags(
        &mpath,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) {
        Ok(c) => c,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": format!("打开 memento 失败：{e}") })),
            )
                .into_response()
        }
    };

    let now = Utc::now().timestamp_millis();
    let db = lock_resp!(st.main_db, "main_db");
    match crate::resident::analyze_resident(&mdb, &db, stale_days, now) {
        Ok(all) => {
            let r = crate::resident::resident_reminders(&all, threshold);
            Json(json!({
                "ok": true,
                "threshold": threshold,
                "count": r["count"],
                "canDemoteNow": r["canDemoteNow"],
                "needSubmitFirst": r["needSubmitFirst"],
                // ⚠️ 字段名是 `ranking`（不是 `all`）—— 正本如此，前端按名取值
                "ranking": all,
                "note": r["note"],
                "warning": "⚠️ recall_count 是「注入次数」不是「真实使用次数」——每条每轮都涨，不能当使用热度看",
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

/// `POST /export { domain?, outDir? }` —— 把整库导出成 md 文件夹。
///
/// ⚠️ 交接会走**另一套目录**（`exports/交接/<工作区>/`），不进类目编号序列 ——
///    用户定的「所有交接单独建索引，不要跟记忆的混一起」。
async fn handle_export(State(st): State<MemoryState>, Json(body): Json<Value>) -> Response {
    let domain = body
        .get("domain")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("memory");
    let out_dir = if let Some(raw_dir) = body.get("outDir").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
        let candidate = std::path::PathBuf::from(raw_dir);
        if candidate.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "code": "forbidden-path", "error": "outDir 不允许包含路径穿越（..）" })),
            )
                .into_response();
        }
        let mut resolved = candidate.clone();
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        while !resolved.exists() {
            let Some(name) = resolved.file_name().map(|n| n.to_os_string()) else {
                break;
            };
            tail.push(name);
            let Some(parent) = resolved.parent() else {
                break;
            };
            resolved = parent.to_path_buf();
        }
        let Ok(mut canon) = std::fs::canonicalize(&resolved) else {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "code": "forbidden-path", "error": "outDir 路径不可解析或父目录不存在" })),
            )
                .into_response();
        };
        for seg in tail.into_iter().rev() {
            canon.push(seg);
        }
        let allowed_roots: Vec<std::path::PathBuf> = [&st.paths.memory_dir, &st.paths.data_root]
            .into_iter()
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .collect();
        if !allowed_roots.iter().any(|root| canon.starts_with(root)) {
            return (
                StatusCode::FORBIDDEN,
                Json(json!({ "ok": false, "code": "forbidden-path", "error": "outDir 必须位于当前 UC 数据目录或记忆目录之内" })),
            )
                .into_response();
        }
        canon
    } else {
        crate::exports::default_out_dir(&st.paths)
    };

    let att_root = attachments_root(&st);
    let db = lock_resp!(st.main_db, "main_db");
    match crate::exports::export_all(&db, &att_root, &out_dir, domain) {
        Ok(r) => {
            let mut v = r;
            if let Some(o) = v.as_object_mut() {
                o.insert("ok".into(), json!(true));
            }
            // 活动流水 export（旧 Node：`logEventAs(db,'export',{written,dir,domain})`）
            crate::lifecycle::log_activity(&db, "export", json!({
                "written": v.get("written").cloned().unwrap_or(Value::Null),
                "dir": out_dir.to_string_lossy(),
                "domain": domain,
                "who": "agent",
            }));
            Json(v).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

/// `/describe?category=xxx`（GET）或 `POST { category, existingText?, write? }`
///
/// ⚠️ 手写正文**优先用调用方给的** `existingText`；没给才读现成文件。
///    从旧文件读会因文件名不同而读空 ⇒ 手写正文丢失（旧 Node 踩过）。
async fn handle_describe(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let category = b
        .get("category")
        .and_then(|v| v.as_str())
        .or_else(|| q.get("category").map(|s| s.as_str()))
        .map(|s| s.trim())
        .unwrap_or("")
        .to_string();
    if category.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "category 必填" })),
        )
            .into_response();
    }
    let existing = b
        .get("existingText")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    // ⚠️ `write` 默认 true（旧 Node `body.write !== false`）
    let write = b.get("write").and_then(|v| v.as_bool()).unwrap_or(true);
    let out_dir = crate::exports::default_out_dir(&st.paths);

    let db = lock_resp!(st.main_db, "main_db");
    match crate::exports::describe_category(&db, &category, &existing, write, &out_dir) {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::NOT_FOUND, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

/// 附件根目录：`<数据根>/attachments`（与旧 Node `paths.mjs` 的 `attachmentsDir()` 同位置）
fn attachments_root(st: &MemoryState) -> std::path::PathBuf {
    st.paths.data_root.join("attachments")
}

/// `GET /attach/list?item=<id>` —— 列某个条目的附件
async fn handle_attach_list(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let Some(item_id) = q.get("item").and_then(|s| s.trim().parse::<i64>().ok()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺 item（条目 id）" })),
        )
            .into_response();
    };
    let db = lock_resp!(st.main_db, "main_db");
    let list = crate::attachments::list_attachments(&db, &attachments_root(&st), item_id);
    Json(json!({ "ok": true, "count": list.len(), "itemId": item_id, "items": list }))
        .into_response()
}

/// `POST /attach/remove { item, filename }`
async fn handle_attach_remove(State(st): State<MemoryState>, Json(body): Json<Value>) -> Response {
    let Some(item_id) = body.get("item").and_then(|v| v.as_i64()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺 item（条目 id）" })),
        )
            .into_response();
    };
    let filename = body.get("filename").and_then(|v| v.as_str()).unwrap_or("");
    if filename.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "缺 filename" })),
        )
            .into_response();
    }
    let db = lock_resp!(st.main_db, "main_db");
    let ok = crate::attachments::remove_attachment(&db, &attachments_root(&st), item_id, filename);
    if ok {
        Json(json!({ "ok": true, "itemId": item_id, "filename": filename })).into_response()
    } else {
        (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "error": "没有这个附件" })),
        )
            .into_response()
    }
}

/// `POST /attach/gc { dryRun }` —— 清理孤儿文件/死记录/孤儿目录。
///
/// ⚠️ 默认 `dryRun=true` 只报告不动手；要真删必须显式 `dryRun:false`。
async fn handle_attach_gc(State(st): State<MemoryState>, Json(body): Json<Value>) -> Response {
    let dry = body.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(true);
    let db = lock_resp!(st.main_db, "main_db");
    Json(crate::attachments::gc_attachments(&db, &attachments_root(&st), dry)).into_response()
}

/// `POST /consolidate` —— 把几条并成一条。
///
/// ⚠️ 默认 `dryRun`（预览），要真做必须显式 `dryRun: false`。
/// ⚠️ 校验失败时旧 Node 是 throw（路由层转 500）；这里保持同样的状态码，
///    文案逐字照抄 —— 前端可能按文案提示。
async fn handle_consolidate(State(st): State<MemoryState>, Json(body): Json<Value>) -> Response {
    let ids: Vec<i64> = {
        let mut v: Vec<i64> = body
            .get("ids")
            .and_then(|x| x.as_array())
            .map(|a| a.iter().filter_map(|y| y.as_i64()).collect())
            .unwrap_or_default();
        // 去重（旧 Node 用 Set）
        v.sort_unstable();
        v.dedup();
        v
    };
    let now = Utc::now().timestamp_millis();
    let db = lock_resp!(st.main_db, "main_db");

    let rows = match crate::consolidate::validate(&db, &ids, &body) {
        Ok(r) => r,
        // ⚠️ 旧 Node 是 throw ⇒ 路由层 500。这里保持一致。
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": e })),
            )
                .into_response()
        }
    };

    let dry = body.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(true);
    if dry {
        return Json(crate::consolidate::preview(&rows, &body)).into_response();
    }

    match crate::consolidate::apply(&db, &rows, &body, now) {
        Ok((nid, marked)) => {
            let models_root = models_root_of(&st);
            let _ = crate::backfill::try_embed_static_item(&db, nid, &st.paths.data_root, &models_root);
            let mode = body.get("mode").and_then(|v| v.as_str()).unwrap_or("supersede");
            let title = body
                .get("title")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    rows.first()
                        .and_then(|r| r.get("title"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string()
                });
            let sources: Vec<i64> = rows
                .iter()
                .filter_map(|r| r.get("id").and_then(|v| v.as_i64()))
                .collect();
            Json(json!({
                "ok": true,
                "dryRun": false,
                "id": nid,
                "title": title,
                "category": crate::consolidate::effective_category_pub(&rows, &body),
                "sources": sources,
                "marked": marked,
                "mode": mode,
                "note": format!(
                    "已合并成 #{nid}；源条目 {} 条置为 {}（没删，可 /edit 改回）",
                    marked.len(),
                    if mode == "supersede" { "superseded" } else { "archived" }
                ),
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

/// `/pending` —— 待提炼的候选簇。
///
/// ⚠️ 三个可选参数的作用完全不同，别搞混：
///    `?ids=1,2,3` ⇒ 导出这几条的完整内容（喂给 Marvis 出压缩稿）
///    `?brief=1`    ⇒ 只要一句话摘要
///    （都不给）    ⇒ 回簇列表
async fn handle_pending(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let min_cluster = q
        .get("min")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(3);
    let max_clusters = q
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(10);
    let only_cat = q.get("category").map(|s| s.as_str()).unwrap_or("");
    let sim = q
        .get("sim")
        .and_then(|s| s.trim().parse::<f64>().ok())
        .unwrap_or(0.4);
    let ids_param = q.get("ids").map(|s| s.as_str());
    let brief = q.get("brief").map(|s| s == "1").unwrap_or(false);

    let db = lock_json!(st.main_db, "main_db");
    Json(crate::pending::pending(
        &db,
        min_cluster,
        max_clusters,
        only_cat,
        sim,
        ids_param,
        brief,
    ))
}

/// `/stale` —— 老条目：可能已经过期、值得去核一遍的那些。
///
/// ⚠️ 只是**给候选**，不是"过期判定器"：正文里的日期可能是引用别处的日期，
///    到底算不算过期得人读一眼正文自己判断（旧 Node 注释里点名过）。
async fn handle_stale(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let limit = q
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .unwrap_or(20)
        .min(500);
    // ⚠️⚠️ `days` 的非法值与"没传"**不是一回事**：
    //    正本写 `days: days != null ? Number(days) : null`，`Number('abc')` = **NaN**，
    //    而 `s.ageDays >= NaN` 恒 false ⇒ **一条也不返回**。
    //    我原来把非法值 `.ok()` 成 None（当成没传）⇒ 回 20 条。
    //
    //    ⇒ 非法时给一个"永远筛不出东西"的值（i64::MAX），效果与 NaN 相同。
    let days = match q.get("days") {
        None => None,
        Some(raw) => match raw.trim().parse::<i64>() {
            Ok(n) => Some(n),
            // NaN 语义：比什么都大 ⇒ 什么也筛不出来
            Err(_) => Some(i64::MAX),
        },
    };
    let category = q.get("category").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let include_archived = q.get("archived").map(|s| s == "1").unwrap_or(false);
    let domain = q.get("domain").map(|s| s.as_str()).unwrap_or("memory");

    // ⚠️ 分库：过期条目也要按域选库（domain=handover 查交接库）
    let items = if domain == "handover" {
        let hdb = lock_json!(st.handover_db, "handover_db");
        crate::stale::list_stale(&hdb, limit, category, days, include_archived, domain)
    } else if domain == "all" {
        let m = {
            let db = lock_json!(st.main_db, "main_db");
            crate::stale::list_stale(&db, limit, category, days, include_archived, "all")
        };
        let h = {
            let hdb = lock_json!(st.handover_db, "handover_db");
            crate::stale::list_stale(&hdb, limit, category, days, include_archived, "all")
        };
        let mut all = m;
        all.extend(h);
        all.truncate(limit);
        all
    } else {
        let db = lock_json!(st.main_db, "main_db");
        crate::stale::list_stale(&db, limit, category, days, include_archived, domain)
    };

    Json(json!({
        "ok": true,
        "count": items.len(),
        "domain": domain,
        "note": "按日期升序（最老在前）。ageDays＝距今天数；这些是\"可能已经过期、值得去核一遍\"的条目。",
        "items": items,
    }))
}

/// `/buffer` —— 给子代理取料。
///
/// 不带 `ws`/`kind` 时回总览（分组计数）；带了就回那一桶的正文。
async fn handle_buffer(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let ws = q
        .get("ws")
        .or_else(|| q.get("workspace"))
        .map(|s| s.as_str())
        .unwrap_or("");
    let kind = q.get("kind").map(|s| s.as_str()).unwrap_or("");
    // ⚠️ 2026-12-09 放开上限：原先 clamp(1,500)。老大要求「后端有多少前端就显示多少」，
    //    不传 limit 就给全量；传了按传的来，只保留「至少 1 条」的下限。
    let limit = q
        .get("limit")
        .and_then(|s| s.trim().parse::<usize>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(usize::MAX)
        .max(1);
    let all = q.get("all").map(|s| s == "1").unwrap_or(false);
    let now = Utc::now().timestamp_millis();
    let cfg = crate::lifecycle::LifecycleCfg::load_from_dir(&st.paths.memory_dir);
    let db = lock_json!(st.main_db, "main_db");
    Json(crate::buffer::buffer_view_with_cfg(&db, ws, kind, limit, all, now, &cfg))
}

/// `POST /buffer/digested` —— 子代理交回的消化结果落库。
///
/// ⚠️ `dryRun` 的默认值是 **true**（预览），要真做必须显式 `dryRun: false`。
///    这是旧 Node 的规矩：这条接口会改数据状态，误触代价太大。
async fn handle_buffer_digested(
    State(st): State<MemoryState>,
    Json(body): Json<Value>,
) -> Response {
    let now = Utc::now().timestamp_millis();
    let ids: Vec<i64> = body
        .get("ids")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_i64()).collect())
        .unwrap_or_default();
    let keep = body.get("keep").and_then(|v| v.as_str()).unwrap_or("event");
    // ⚠️ 默认 true（预览）—— 见函数头
    let dry = body.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(true);

    let db = lock_resp!(st.main_db, "main_db");
    if let Err((code, payload)) = crate::buffer::validate_digest(&db, &ids, keep, &body, dry) {
        let status = StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST);
        return (status, Json(payload)).into_response();
    }
    if dry {
        return Json(crate::buffer::digest_preview(&ids, keep, &body)).into_response();
    }
    match crate::buffer::apply_digest(&db, &ids, keep, &body, now) {
        Ok((new_id, done)) => {
            if let Some(nid) = new_id {
                let models_root = models_root_of(&st);
                let _ = crate::backfill::try_embed_static_item(&db, nid, &st.paths.data_root, &models_root);
            }
            // 消化完要让检索缓存失效（BM25/向量缓存），否则刚归档的条目还能被搜到
            let note = if keep == "garbage" {
                format!("已把 {} 条当垃圾归档（没删，audit 留痕）", done.len())
            } else {
                format!(
                    "已写成 #{}；源条目 {} 条置 superseded（没删，可回）",
                    new_id.unwrap_or(0),
                    done.len()
                )
            };
            Json(json!({
                "ok": true,
                "dryRun": false,
                "keep": keep,
                "newId": new_id,
                "marked": done,
                "note": note,
            }))
            .into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
    }
}

/// `/uptime` —— 里程
async fn handle_uptime(State(st): State<MemoryState>) -> Json<Value> {
    let db = lock_json!(st.main_db, "main_db");
    let now = Utc::now().timestamp_millis();
    // 读之前先确保有那一行（第一次访问时建出来）
    let _ = crate::uptime::ensure(&db, now);
    Json(crate::uptime::uptime_payload(&db))
}

/// `/lifecycle` —— 沉降机制的对外口子。
///
/// 正本＝旧 Node `index.mjs` 里那段（搜 `path === '/lifecycle'`）。
/// 返回结构与字段名**逐字照抄**，包括那个 `note` 说明。
///
/// ⚠️ `?apply=1` 才改库；不带就只算不落 —— 这是旧 Node 的规矩，
///    因为 scan 本身是"算出该往哪走"，落库是另一回事。
async fn handle_lifecycle_config_get(State(st): State<MemoryState>) -> Json<Value> {
    let cfg = crate::lifecycle::LifecycleCfg::load_from_dir(&st.paths.memory_dir);
    Json(json!({ "ok": true, "config": cfg.to_json() }))
}

async fn handle_lifecycle_config_post(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !matches!(tasks::maintenance_auth(&st.paths.data_root),Ok(None)) && !st.verify_internal_token(&headers) {
        return (StatusCode::FORBIDDEN,Json(json!({"ok":false,"code":"internal-token-required"}))).into_response();
    }
    match crate::lifecycle::LifecycleCfg::save_to_dir(&st.paths.memory_dir, &body) {
        Ok(cfg) => Json(json!({ "ok": true, "config": cfg.to_json() })).into_response(),
        Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn handle_lifecycle(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
    headers: HeaderMap,
) -> Json<Value> {
    let now = Utc::now().timestamp_millis();
    let do_apply = q.get("apply").map(|s| s == "1").unwrap_or(false);
    let do_reseed = q.get("reseed").map(|s| s == "1").unwrap_or(false);
    if (do_apply || do_reseed) && !matches!(tasks::maintenance_auth(&st.paths.data_root),Ok(None)) && !st.verify_internal_token(&headers) {
        return Json(json!({"ok":false,"code":"internal-token-required"}));
    }
    let cfg = crate::lifecycle::LifecycleCfg::load_from_dir(&st.paths.memory_dir);
    let db = lock_json!(st.main_db, "main_db");

    let (inserted, seeded_n): (u64, u64) = if do_reseed {
        let r = crate::lifecycle::reseed(&db, now, &cfg);
        (
            r.get("inserted").and_then(|v| v.as_u64()).unwrap_or(0),
            r.get("seeded").and_then(|v| v.as_u64()).unwrap_or(0),
        )
    } else {
        let (a, b) = crate::lifecycle::init_seen(&db, now, &cfg);
        (a as u64, b as u64)
    };

    let plan = crate::lifecycle::scan(&db, now, &cfg);
    let applied = if do_apply {
        let m = crate::lifecycle::apply_plan(&db, &plan);
        json!({ "toDynamic": m.0, "toBuffer": m.1, "toHot": m.2, "toCold": m.3 })
    } else {
        Value::Null
    };

    // 每条最多列 10 个（旧 Node 是 slice(0,10)）
    let take = |v: &[crate::lifecycle::MoveItem]| -> Vec<Value> {
        v.iter()
            .take(10)
            .map(|x| {
                json!({
                    "id": x.id, "title": x.title, "pct": x.pct,
                    "from": x.from, "to": x.to, "hours": x.hours,
                })
            })
            .collect()
    };

    // ⚠️ 这个字段是旧 Node 里就有的，别漏 —— 前端拿它算"服务活了多久"
    let _ = crate::uptime::ensure(&db, now);
    let uptime_hours = ((crate::uptime::uptime(&db) as f64 / 3_600_000.0) * 100.0).round() / 100.0;

    Json(json!({
        "ok": true,
        "uptimeHours": uptime_hours,
        "seeded": if do_reseed {
            json!({ "cleared": inserted, "seeded": seeded_n })
        } else {
            json!({ "inserted": inserted, "seeded": seeded_n })
        },
        "plan": {
            "activeHours": plan.active_hours,
            "oldestHours": plan.max_hours,
            "minPct": (plan.min_pct * 10.0).round() / 10.0,
            "toDynamic": take(&plan.to_dynamic),
            "toDynamicCount": plan.to_dynamic.len(),
            "toBuffer": take(&plan.to_buffer),
            "toBufferCount": plan.to_buffer.len(),
            "pendingBuffer": plan.pending_total[1],
            "toHot": take(&plan.to_hot),
            "toHotCount": plan.to_hot.len(),
            "pendingHot": plan.pending_total[2],
            "toCold": take(&plan.to_cold),
            "toColdCount": plan.to_cold.len(),
            "pendingCold": plan.pending_total[3],
            "belowSink": plan.below_sink,
            "sinkPct": cfg.sink_pct,
            "refineNeed": cfg.refine_note_count,
            "refineDue": plan.below_sink >= cfg.refine_note_count,
        },
        "applied": applied,
        "note": "热度按指数衰减（半衰期 90 有效小时）；t 只算 events 有记录的小时；加 ?apply=1 才改库",
    }))
}

async fn handle_revive_list(State(st): State<MemoryState>) -> Json<Value> {
    let now = Utc::now().timestamp_millis();
    let db = lock_json!(st.main_db, "main_db");
    let items: Vec<Value> = db
        .prepare("SELECT item_id, until, task_id, verdict, reason, reviewer FROM revive_window WHERE until > ?")
        .ok()
        .and_then(|mut s| {
            s.query_map(params![now], |r| {
                Ok(json!({
                    "itemId": r.get::<_, i64>(0)?,
                    "until": r.get::<_, i64>(1)?,
                    "expiresAt": r.get::<_, i64>(1)?,
                    "taskId": r.get::<_, Option<String>>(2)?,
                    "verdict": r.get::<_, Option<String>>(3)?,
                    "reason": r.get::<_, Option<String>>(4)?,
                    "reviewer": r.get::<_, Option<String>>(5)?,
                }))
            })
            .ok()
            .map(|rows| rows.flatten().collect())
        })
        .unwrap_or_default();
    Json(json!({ "ok": true, "items": items }))
}

async fn handle_revive_set(State(st): State<MemoryState>, Json(body): Json<Value>) -> Json<Value> {
    let Some(item_id) = body.get("itemId").or_else(|| body.get("id")).and_then(|v| v.as_i64()) else {
        return Json(json!({ "ok": false, "error": "itemId 必填" }));
    };
    let now = Utc::now().timestamp_millis();
    let days = body.get("days").and_then(|v| v.as_i64()).unwrap_or(tasks::DEFAULT_REVIVE_DAYS).max(1);
    let until = now + days * 24 * 3600 * 1000;
    let reason = body.get("reason").and_then(|v| v.as_str()).unwrap_or("manual");
    let verdict = body.get("verdict").and_then(|v| v.as_str()).unwrap_or("revive");
    let db = lock_json!(st.main_db, "main_db");
    if let Err(e) = db.execute("INSERT OR REPLACE INTO revive_window (item_id, until, verdict, reason, created_at, refreshed_at) VALUES (?, ?, ?, ?, ?, ?)", params![item_id, until, verdict, reason, now, now]) {
        return Json(json!({ "ok": false, "error": format!("写入 revive_window 失败: {e}") }));
    }
    Json(json!({ "ok": true, "itemId": item_id, "until": until }))
}

async fn handle_revive_clear(State(st): State<MemoryState>, Json(body): Json<Value>) -> Json<Value> {
    let db = lock_json!(st.main_db, "main_db");
    let now = Utc::now().timestamp_millis();
    if let Some(id) = body.get("itemId").or_else(|| body.get("id")).and_then(|v| v.as_i64()) {
    if let Err(e) = db.execute("UPDATE revive_window SET until = ? WHERE item_id = ?", params![now, id]) {
        return Json(json!({ "ok": false, "error": format!("清除 revive_window 失败: {e}") }));
    }
    } else {
    if let Err(e) = db.execute("UPDATE revive_window SET until = ?", params![now]) {
        return Json(json!({ "ok": false, "error": format!("清除 revive_window 失败: {e}") }));
    }
    }
    Json(json!({ "ok": true }))
}

fn has_internal_token(st: &MemoryState, headers: &HeaderMap) -> bool {
    let want = if !st.internal_token_env.is_empty() {
        st.internal_token_env.clone()
    } else {
        console_shared::env::read_internal_token(&st.paths.data_root)
    };
    let got = headers
        .get("x-console-internal")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    !want.is_empty() && got == want
}

async fn handle_emo2_round(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (hdr_id, _) = resolve_author(&headers);
    let body_agent = body
        .get("agentId")
        .and_then(|v| v.as_str())
        .map(String::from);
    let aid = match crate::statsmod::require_emotion_identity(
        hdr_id.as_deref(),
        body_agent.as_deref(),
        has_internal_token(&st, &headers),
    ) {
        Ok(a) => a,
        Err((code, payload)) => {
            return (StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST), Json(payload))
                .into_response()
        }
    };
    Json(crate::emotion_engine::dispatch_round(
        crate::emotion_engine::active_engine_mode(),
        &st.paths,
        &aid,
        &body,
    ))
    .into_response()
}

async fn handle_emo2_event(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (hdr_id, _) = resolve_author(&headers);
    let body_agent = body
        .get("agentId")
        .and_then(|v| v.as_str())
        .map(String::from);
    let aid = match crate::statsmod::require_emotion_identity(
        hdr_id.as_deref(),
        body_agent.as_deref(),
        has_internal_token(&st, &headers),
    ) {
        Ok(a) => a,
        Err((code, payload)) => {
            return (StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST), Json(payload))
                .into_response()
        }
    };
    match crate::emotion_engine::dispatch_event(
        crate::emotion_engine::active_engine_mode(),
        &st.paths,
        &aid,
        &body,
    ) {
        Ok(v) => Json(v).into_response(),
        Err((code, payload)) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST),
            Json(payload),
        )
            .into_response(),
    }
}

async fn handle_emo2_state(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (hdr_id, _) = resolve_author(&headers);
    let q_agent = q.get("agent").or_else(|| q.get("agentId")).cloned();
    let aid = match crate::statsmod::require_emotion_identity(
        hdr_id.as_deref(),
        q_agent.as_deref(),
        has_internal_token(&st, &headers),
    ) {
        Ok(a) => a,
        Err((code, payload)) => {
            return (StatusCode::from_u16(code).unwrap_or(StatusCode::BAD_REQUEST), Json(payload))
                .into_response()
        }
    };
    let include_view = q
        .get("view")
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "items" | "v3" | "full"))
        .unwrap_or(false);
    let max_items = q
        .get("maxItems")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(2)
        .clamp(1, 3);
    Json(crate::emotion_engine::dispatch_state(
        crate::emotion_engine::active_engine_mode(),
        &st.paths,
        &aid,
        max_items,
        include_view,
    ))
    .into_response()
}

async fn handle_emo2_agents(State(st): State<MemoryState>) -> Json<Value> {
    Json(emotion::list_emotion_agents(&st.paths))
}

async fn handle_emo2_model() -> Json<Value> {
    Json(crate::emotion_engine::model_info(crate::emotion_engine::active_engine_mode()))
}

async fn handle_checkup(State(st): State<MemoryState>) -> Json<Value> {
    health(State(st)).await
}

// ═════════════════════════ 只读路由的 handler 外壳 ═════════════════════════
// 真正的实现在 `readonly.rs`（正本行号都标在那里）。这里只做三件事：
//   ① 取 Query 参数
//   ② 按需拿库锁（主库 / 交接库）
//   ③ 转成 Response
//
// ⚠️ 这些 handler 全部**不写库**。唯一的例外是 `/audit` —— 它会在读之前
//    幂等建一次 `audit` 表，原因写在 `readonly::ensure_audit_table` 的注释里
//    （正本 Node 在启动时建过，Rust 侧没有那一步，不补建的话全新库上
//    `/audit` 会 500，而同样场景 Node 是 200 + 空列表）。

async fn handle_card(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    let handover = lock_resp!(st.handover_db, "handover_db");
    readonly::handle_card(&main, &handover, &st.paths, &q)
}

/// `/where` —— 纯静态目录表，不碰库（正本 `lib/tree.mjs` 的 `TREE`）
async fn handle_where(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    readonly::handle_where(&st.paths, q.get("path").map(String::as_str))
}

/// `/write-spec` —— 同上，只回答"这个目录接受哪些参数"
async fn handle_write_spec(Query(q): Query<HashMap<String, String>>) -> Response {
    readonly::handle_write_spec(q.get("path").map(String::as_str))
}

/// `POST /write` —— 按目录树路径填表（正本旧 Node `lib/write.mjs` `writeTo`）。
///
/// 旧 Rust 把 `/write` 直接指到 `/remember`（要求 text，不认 path）⇒ 整个「按路径填表」
/// 没迁。2026-12-14 补：按 path 决定落哪张表：
///   static/memory → mem.db items（domain=memory）
///   static/handover → handover.db items（domain=handover，落独立库）
///   dynamic/persona → mem.db items，新建后 pinned=1 + inject_kind='always'
///   dynamic/compete → mem.db items，新建后 inject_kind='none' + tier='dynamic'
///   dynamic/builtin/agent|user → memos 表（agent.db / user.db），topic 走白名单
/// items 路径统一交给 `handle_remember`（含判重合并 / 类目 / 审核）；memos 路径走 `buckets::save_memo`。
async fn handle_write(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    const AGENT_TOPICS: &[&str] = &["红线", "做事", "思考", "毛病", "交接", "能力", "输出", "演化"];
    const USER_TOPICS: &[&str] = &["身份", "专业", "能力", "标准", "方式", "偏好", "关系", "设备", "兴趣"];
    let raw_path = body.get("path").and_then(|v| v.as_str()).unwrap_or("");
    if raw_path.trim().is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "path 必填：你要往哪个目录填" })),
        )
            .into_response();
    }
    // 路径归一：去首尾斜杠、压缩重复斜杠（旧 write.mjs 用 normalizePath）
    let norm: String = raw_path.trim().trim_matches('/').split('/').filter(|s| !s.is_empty()).collect::<Vec<_>>().join("/");
    let norm = norm.as_str();
    let text = body.get("text").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if text.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "text 必填：要记的话发过来" })),
        )
            .into_response();
    }
    let dry_run = body.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false);

    // ── memos 两库（只写不检索） ──
    if norm == "dynamic/builtin/agent" || norm == "dynamic/builtin/user" {
        let which = if norm == "dynamic/builtin/agent" { "agent" } else { "user" };
        let topics = if which == "agent" { AGENT_TOPICS } else { USER_TOPICS };
        let topic_raw = body
            .get("topic")
            .or_else(|| body.get("title"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from);
        let topic = match topic_raw {
            Some(t) => t,
            None => {
                // 旧 defaultTopicFor：按内容粗略猜一个（猜不准落通用组）
                let t = text.as_str();
                if which == "agent" {
                    if ["红线", "禁止", "不许", "绝不"].iter().any(|w| t.contains(w)) {
                        "红线".to_string()
                    } else if ["思考", "思维", "判断"].iter().any(|w| t.contains(w)) {
                        "思考".to_string()
                    } else if ["毛病", "容易", "偏小", "估不准"].iter().any(|w| t.contains(w)) {
                        "毛病".to_string()
                    } else if ["交接", "收尾", "换会话"].iter().any(|w| t.contains(w)) {
                        "交接".to_string()
                    } else {
                        "做事".to_string()
                    }
                } else if ["身份", "学生", "学号", "姓名"].iter().any(|w| t.contains(w)) {
                    "身份".to_string()
                } else if ["专业", "方向"].iter().any(|w| t.contains(w)) {
                    "专业".to_string()
                } else if ["偏好", "喜欢", "讨厌"].iter().any(|w| t.contains(w)) {
                    "偏好".to_string()
                } else if ["标准", "验收"].iter().any(|w| t.contains(w)) {
                    "标准".to_string()
                } else if ["设备", "机器", "显卡"].iter().any(|w| t.contains(w)) {
                    "设备".to_string()
                } else {
                    "方式".to_string()
                }
            }
        };
        if !topics.contains(&topic.as_str()) {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "error": format!("topic「{topic}」不合法，{which} 库只允许：{}", topics.join(" / "))
                })),
            )
                .into_response();
        }
        let hdr_agent = headers
            .get("x-mem3-agent")
            .and_then(|v| v.to_str().ok())
            .map(normalize_agent_id)
            .filter(|s| is_valid_agent_id(s));
        let body_agent = body
            .get("agentId")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let agent_id = if let Some(raw_body_agent) = body_agent {
            let norm_body = normalize_agent_id(raw_body_agent);
            if !is_valid_agent_id(&norm_body) {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({ "ok": false, "code": "invalid-agent-id", "error": format!("agentId 不合法：{raw_body_agent:?}") })),
                )
                    .into_response();
            }
            if hdr_agent.as_deref() == Some(norm_body.as_str()) || st.verify_internal_token(&headers) {
                norm_body
            } else {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "ok": false,
                        "code": "internal-token-required",
                        "error": "点名写别人的永久层需要内部凭条（x-console-internal）；写自己的请带匹配的 x-mem3-agent"
                    })),
                )
                    .into_response();
            }
        } else if let Some(me) = hdr_agent {
            me
        } else {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({
                    "ok": false,
                    "code": "no-identity",
                    "error": "写入永久层要有主人：请带 x-mem3-agent，或带内部凭条（x-console-internal）指定 agentId"
                })),
            )
                .into_response();
        };
        let table_name = if which == "agent" {
            format!("memos@agents/{agent_id}.db")
        } else {
            "memos@user.db".to_string()
        };
        if dry_run {
            return Json(json!({
                "ok": true, "dryRun": true, "path": norm, "table": table_name,
                "topic": topic, "chars": text.chars().count(),
            }))
            .into_response();
        }
        let detail = body.get("detail").and_then(|v| v.as_str());
        match buckets::save_memo(&st.paths, which, &agent_id, &topic, &text, detail, None, None, false) {
            Ok(v) => {
                let idem = v.get("idempotent").and_then(|x| x.as_bool()).unwrap_or(false);
                let id = v.get("id").cloned().unwrap_or(Value::Null);
                let mut out = json!({
                    "ok": true, "path": norm, "table": table_name,
                    "id": id, "topic": topic, "idempotent": idem, "chars": text.chars().count(),
                });
                if idem {
                    out["hint"] = json!("同样的话已经在库里，没重复写");
                }
                return Json(out).into_response();
            }
            Err(e) => return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e }))).into_response(),
        }
    }

    // ── items 四条路径：交给 handle_remember（自动判重 / 定类目 / 建向量） ──
    enum Preset { Persona, Compete }
    let (domain, preset): (&str, Option<Preset>) = match norm {
        "static/memory" => ("memory", None),
        "static/handover" => ("handover", None),
        "dynamic/persona" => ("memory", Some(Preset::Persona)),
        "dynamic/compete" => ("memory", Some(Preset::Compete)),
        _ => {
            // 与旧 planFor 错误一致：不存在 → 「没有这个目录：…」；存在但不可写 → 「… 不是可以写入的表」
            let known = ["", "dynamic", "dynamic/builtin", "dynamic/tools", "static"];
            let msg = if known.contains(&norm) {
                format!("{norm} 不是可以写入的表")
            } else {
                format!("没有这个目录：{norm}")
            };
            return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": msg }))).into_response();
        }
    };

    // 组装给 handle_remember 的 body（旧 writeTo 的 opts：text/by/title/category/force/dryRun/workspace）
    let mut rb = serde_json::Map::new();
    rb.insert("text".into(), json!(text));
    rb.insert("domain".into(), json!(domain));
    rb.insert("by".into(), json!(body.get("by").and_then(|v| v.as_str()).unwrap_or("tree")));
    for k in ["title", "category", "workspace", "ws"] {
        if let Some(v) = body.get(k) {
            if !v.is_null() {
                rb.insert(k.into(), v.clone());
            }
        }
    }
    if body.get("force").and_then(|v| v.as_bool()) == Some(true) {
        rb.insert("force".into(), json!(true));
    }
    if dry_run {
        rb.insert("dryRun".into(), json!(true));
    }
    let resp = handle_remember(State(st.clone()), headers, Json(Value::Object(rb))).await;
    let status = resp.status();
    let bytes = match axum::body::to_bytes(resp.into_body(), 4 * 1024 * 1024).await {
        Ok(b) => b,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    };
    // 交出去前，按旧 writeTo 的后处理：新建的 persona/compete 补分层字段（并回已有条目时不动别人的层）
    let mut rv: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({ "ok": false, "error": "响应解析失败" }));
    if status == StatusCode::OK {
        let created = rv.get("mode").and_then(|v| v.as_str()) == Some("created");
        let id = rv.get("id").and_then(|v| v.as_i64());
        if created && !dry_run {
            if let (Some(id), Some(p)) = (id, &preset) {
                let db = lock_resp!(st.main_db, "main_db");
                match p {
                    Preset::Persona => {
                        if let Err(e) = db.execute("UPDATE items SET pinned=1, inject_kind='always' WHERE id=?", params![id]) {
                            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": format!("更新 persona 分层失败: {e}") }))).into_response();
                        }
                    }
                    Preset::Compete => {
                        if let Err(e) = db.execute("UPDATE items SET inject_kind='none', tier='dynamic' WHERE id=?", params![id]) {
                            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": format!("更新 compete 分层失败: {e}") }))).into_response();
                        }
                    }
                }
            }
        }
        if let Some(obj) = rv.as_object_mut() {
            obj.insert("path".into(), json!(norm));
            let table = if domain == "handover" { "items@handover.db(handover)" } else { "items@mem.db" };
            obj.insert("table".into(), json!(table));
        }
        if !created && rv.get("mode").and_then(|v| v.as_str()) == Some("merged") {
            rv["note"] = json!("内容并回了已有条目，没有新建 —— 所以没给它打分层标记（不能把别人的条目改层）");
        }
    }
    (status, Json(rv)).into_response()
}

async fn handle_timeline(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    let handover = lock_resp!(st.handover_db, "handover_db");
    readonly::handle_timeline(&main, &handover, &q)
}

async fn handle_logs(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    readonly::handle_logs(&main, &q)
}

async fn handle_audit(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    let handover = lock_resp!(st.handover_db, "handover_db");
    readonly::handle_audit(&main, &handover, &q)
}

async fn handle_vectors(State(st): State<MemoryState>) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    readonly::handle_vectors(&main)
}

/// `/vector-graph` —— 桌面端向量图谱的数据源（真实向量投影 + 余弦近邻边）
async fn handle_vector_graph(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    readonly::handle_vector_graph_cached(&main, &q, Some(&st.vector_graph_cache))
}

/// `/retrievers` —— 不是探测本机能力，是"注册表里注册了什么"（恒定两条）
async fn handle_retrievers() -> Response {
    readonly::handle_retrievers()
}

async fn handle_selfrecall(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    readonly::handle_selfrecall(&main, &q)
}

// ───────────────── 热度 / 遗忘曲线 / 多维检索 / 向量回填 / 重建缓存 ─────────────────

/// `/heat` —— 热度排行与统计（**两个维度分开**：读过几次 vs 记忆强度）
///
/// ⚠️ 这里把 `(u16, Value)` 翻成 `Response` 的原因：正本这条路的失败形态是
///    **500 `{"error":"datatype mismatch"}`**（`?limit=abc` ⇒ `Number()` 是 NaN
///    ⇒ 绑进 `LIMIT ?` 被 SQLite 拒）。用 `Json<Value>` 返回就只能是 200，
///    那等于把"参数错了"变成"参数对了但库是空的"。
async fn handle_heat(State(st): State<MemoryState>, Query(q): Query<HashMap<String, String>>) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    let (code, body) = crate::heat::handle_heat(&main, &q);
    (StatusCode::from_u16(code).unwrap_or(StatusCode::OK), Json(body)).into_response()
}

/// `/forgetting` —— 单条（给 id）/ 全库概览（不给 id）
async fn handle_forgetting(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let main = lock_resp!(st.main_db, "main_db");
    let handover = lock_resp!(st.handover_db, "handover_db");
    let (code, body) = crate::heat::handle_forgetting(&main, &handover, &q);
    (StatusCode::from_u16(code).unwrap_or(StatusCode::OK), Json(body)).into_response()
}

/// `/multi` —— 一次返回 related / diverse / recent / 同类 四组
///
/// ⚠️ `query 必填` 是 **400**（正本 `if (!q) return send(res, 400, {error:'query 必填'})`），
///    而且那个 400 的 body **只有 `error`**，没有 `ok:false` —— 跟别的接口不一样，照抄。
async fn handle_multi(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    // `String(body.query || url.searchParams.get('q') || '').trim()`
    let query = b
        .get("query")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .or_else(|| q.get("q").map(String::as_str))
        .unwrap_or("")
        .trim()
        .to_string();
    if query.is_empty() {
        // ⚠️ 这条 400 的 body **不带 ok 字段**（正本 `send(res, 400, { error: 'query 必填' })`）。
        //    别顺手加 `ok:false` —— 那会让"照抄形状"的调用方对不上。
        return (StatusCode::BAD_REQUEST, Json(json!({ "error": "query 必填" }))).into_response();
    }

    // `Math.min(Number(body.perGroup || q || 5), 20)`
    let per_raw = b
        .get("perGroup")
        .and_then(|v| match v {
            Value::Number(n) => n.as_f64().map(|x| x.to_string()),
            Value::String(s) => Some(s.clone()),
            _ => None,
        })
        .filter(|s| !s.is_empty())
        .or_else(|| q.get("perGroup").cloned().filter(|s| !s.is_empty()));
    let per_group = match crate::multi::parse_per_group(per_raw.as_deref()) {
        Ok(n) => n,
        // NaN / 小数绑进 LIMIT 是 `datatype mismatch`；正本走兜底 catch ⇒ 500
        Err(()) => {
            return (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "error": "datatype mismatch" })))
                .into_response()
        }
    };

    let category_hint = b
        .get("category")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| q.get("category").cloned().filter(|s| !s.is_empty()));
    // ⭐ 分域：`body.domain || q.domain || 'memory'`
    let domain = b
        .get("domain")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| q.get("domain").cloned().filter(|s| !s.is_empty()))
        .unwrap_or_else(|| "memory".to_string());

    let data_root = st.paths.data_root.clone();
    let models_root = models_root_of(&st);
    // ⚠️ 检索在锁里跑：`multi` 要反复读 items（建 BM25 一次就要全表扫一遍），
    //    放开锁会让同一条查询的两个不同步快照混在一个结果里。
    let main = lock_resp!(st.main_db, "main_db");
    let mut r = crate::multi::search_multi(
        &main,
        &data_root,
        &models_root,
        &query,
        per_group as usize,
        category_hint.as_deref(),
        &domain,
    );
    // `logEventAs(db, 'multi', {q: q.slice(0,60), perGroup, took, domain})`
    if let Value::Object(ref mut m) = r {
        let took = m.get("tookMs").cloned().unwrap_or(json!(0));
        let _ = main.execute(
            "INSERT INTO events (ts, type, payload) VALUES (?, 'multi', ?)",
            params![
                Utc::now().timestamp_millis(),
                json!({
                    "q": query.chars().take(60).collect::<String>(),
                    "perGroup": per_group,
                    "took": took,
                    "domain": domain,
                    "who": "agent",
                })
                .to_string()
            ],
        );
        m.insert("domain".into(), json!(domain));
    }
    Json(r).into_response()
}

/// `/embed/backfill` —— 批量补向量
///
/// ⚠️ 只有 POST（正本 `req.method === 'POST'`）；别的方法走末尾那条
///    `404 {error:'not found', path}`，**不是 405**（理由见路由注册处那段注释）。
async fn handle_embed_backfill(
    State(st): State<MemoryState>,
    method: axum::http::Method,
    body: Option<Json<Value>>,
) -> Response {
    if method != axum::http::Method::POST {
        return not_found_fallthrough("/embed/backfill");
    }
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let data_root = st.paths.data_root.clone();
    let models_root = models_root_of(&st);
    let main = lock_resp!(st.main_db, "main_db");
    let handover = lock_resp!(st.handover_db, "handover_db");
    let (code, payload) =
        crate::backfill::handle_embed_backfill(&main, &handover, &b, &data_root, &models_root);
    (StatusCode::from_u16(code).unwrap_or(StatusCode::OK), Json(payload)).into_response()
}

/// `/reload` —— 重建索引缓存（外部改了库以后调）
///
/// ⚠️ 同样只有 POST；别的方法 404 而不是 405。
async fn handle_reload(method: axum::http::Method) -> Response {
    if method != axum::http::Method::POST {
        return not_found_fallthrough("/reload");
    }
    let (code, body) = crate::backfill::handle_reload();
    (StatusCode::from_u16(code).unwrap_or(StatusCode::OK), Json(body)).into_response()
}

/// `/budget` —— 这一轮进多少字（正本 `index.mjs:680`）
///
/// ⚠️ `sample` 里那个检索**必须是**与 `/recall` 同口径的混合检索（向量 + BM25 + RRF），
///    因为它报的 `estimateChars` / `packedKept` 全是**按融合名次从前往后装**算出来的。
///    自己另拼一条"差不多的"检索 = 造第二套名次 ⇒ 报的数跟真实检索对不上，而且不报错。
///
/// ⚠️ `q` 缺省是字面量 **`测试`**（不是空串）：没给 q 就试算"测试"这个词。
async fn handle_budget(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limits = crate::budget::limits_from_env();
    // `url.searchParams.get('q') || '测试'` —— ⚠️ 空串也会落到 '测试'（JS 的 || 判假）
    let query = q
        .get("q")
        .map(|s| s.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("测试")
        .to_string();

    let data_root = st.paths.data_root.clone();
    let models_root = models_root_of(&st);
    let top_k = limits.default_top_k;
    let hits = {
        let main = lock_resp!(st.main_db, "main_db");
        // `limits.defaultTopK` 可能被环境变量设成小数 ⇒ 按 `usize` 取整（检索层只要条数）
        let k = if top_k.is_finite() && top_k > 0.0 {
            top_k as usize
        } else {
            5
        };
        crate::multi::hybrid_meta_for_budget(&main, &data_root, &models_root, &query, k)
    };

    // head 是 `COALESCE(summary_head,'')` —— 正本 `head: i.head || ''`
    let est = crate::budget::estimate_recall_chars(
        &hits,
        limits.summary_head_chars,
        20.0,
    );
    let (kept, omitted, packed_chars, _full) = crate::budget::pack_by_budget(
        &hits,
        limits.max_inline_chars,
        limits.summary_head_chars,
        20.0,
    );

    // `est > limits.maxInlineChars`
    let verdict = if est as f64 > limits.max_inline_chars {
        format!(
            "超了 {} 字符，会少给 {} 条",
            js_num_text(est as f64 - limits.max_inline_chars),
            omitted
        )
    } else {
        format!(
            "装得下（用 {}/{}）",
            js_num_text(est as f64),
            js_num_text(limits.max_inline_chars)
        )
    };

    Json(json!({
        "ok": true,
        "limits": limits.to_json(),
        "sample": {
            "query": query,
            "hits": hits.len() as i64,
            "estimateChars": est,
            "packedKept": kept as i64,
            "packedOmitted": omitted as i64,
            "chars": packed_chars,
        },
        "verdict": verdict,
        "note": "3.0 的预算是「这一轮进多少字」，不是「库里有几个字」",
    }))
    .into_response()
}

/// 数字的 JS 文本形态（拼 `verdict` 用）：整数不带小数点
fn js_num_text(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// `/snapshot` —— 冻结快照（正本 `index.mjs:347`）
///
/// ⚠️ `ws` 缺省是 `DSH_DATA_HOME`（或 `dsh-data`）**把反斜杠换成斜杠**后的串 ——
///    不是 memory_dir、也不是空串。这个默认值决定了"哪些 workspace 条目可见"。
async fn handle_snapshot(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let ws = q.get("ws").map(|s| s.as_str()).filter(|s| !s.is_empty()).unwrap_or("").to_string();
    let ws = if ws.is_empty() {
        // `(process.env.DSH_DATA_HOME || 'dsh-data').replace(/\\/g, '/')`
        let raw = std::env::var("DSH_DATA_HOME").unwrap_or_default();
        let base = if raw.trim().is_empty() {
            "dsh-data".to_string()
        } else {
            raw
        };
        base.replace('\\', "/")
    } else {
        ws
    };
    let ag = q.get("agent").map(|s| s.as_str()).unwrap_or("").to_string();
    let db = lock_json!(st.main_db, "main_db");
    Json(crate::snapshot::snapshot_payload(&db, &st.paths.data_root, &ws, &ag))
}

/// `/remind` —— 维护提醒（正本 `index.mjs:1930`）
///
/// ⚠️ `reset` 判据是 `url.searchParams.get('reset') !== '0'` ——
///    **不传也算 true**（会重置倒计时）。只有显式 `?reset=0` 才不打扰。
async fn handle_remind(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    let reset = crate::remind::reset_from_query(q.get("reset").map(|s| s.as_str()));
    Json(crate::remind::remind_payload(reset))
}

/// `POST /remove` —— 真删（正本 `index.mjs:2084`）
///
/// ⚠️ 方法守卫：正本是 `path === '/remove' && req.method === 'POST'`。
///    非 POST 落到块尾的 404，不是 405。
///
/// ⚠️ 分库：先按"主库试查"定它属于哪个库，再用**那个库**的连接删。
///    判据与正本一致（`findByIdEitherDb(...).name === 'handover.db'`）。
async fn handle_remove(
    State(st): State<MemoryState>,
    method: axum::http::Method,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    if method != axum::http::Method::POST {
        return not_found_fallthrough("/remove");
    }
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let att_root = attachments_root(&st);
    // `body.id != null` —— 注意 null 与"没给"都是假值
    let has_id = b.get("id").map(|v| !v.is_null()).unwrap_or(false);
    let in_handover = if has_id {
        let id = b.get("id").and_then(|v| v.as_i64());
        match id {
            Some(n) => {
                let in_main = {
                    let main = lock_resp!(st.main_db, "main_db");
                    main.query_row("SELECT id FROM items WHERE id = ?", params![n], |_| Ok(true))
                        .unwrap_or(false)
                };
                if in_main {
                    false
                } else {
                    let hdb = lock_resp!(st.handover_db, "handover_db");
                    hdb.query_row("SELECT id FROM items WHERE id = ?", params![n], |_| Ok(true))
                        .unwrap_or(false)
                }
            }
            None => false,
        }
    } else {
        false
    };

    let (code, payload) = if in_handover {
        let hdb = lock_resp!(st.handover_db, "handover_db");
        crate::removal::remove_item(&hdb, &att_root, &b)
    } else {
        let main = lock_resp!(st.main_db, "main_db");
        crate::removal::remove_item(&main, &att_root, &b)
    };
    // ⚠️ `q` 只为对齐签名（正本这条不吃 query string）；显式丢弃避免 unused 告警
    let _ = &q;
    // 活动流水 remove（旧 Node items.mjs：`logEventAs(db,'remove',{id,title,category,removed,filesRemoved})`）
    if payload.get("ok").and_then(|v| v.as_bool()) == Some(true) {
        if let Ok(p) = serde_json::to_string(&payload) {
            let _ = p;
        }
        let in_a_table = payload.get("id").and_then(|v| v.as_i64()).unwrap_or(0);
        let logdb = if in_handover { &st.handover_db } else { &st.main_db };
        if let Ok(dbb) = logdb.lock() {
            crate::lifecycle::log_activity(&dbb, "remove", json!({
                "id": in_a_table,
                "title": payload.get("title").and_then(|v| v.as_str()).map(|s| s.chars().take(40).collect::<String>()),
                "category": payload.get("category").cloned().unwrap_or(Value::Null),
                "removed": payload.get("removed").cloned().unwrap_or(Value::Null),
                "who": "agent",
            }));
        }
    }
    (
        StatusCode::from_u16(code).unwrap_or(StatusCode::OK),
        Json(payload),
    )
        .into_response()
}

/// `/remember/classify` —— 分类试算（只读）
async fn handle_remember_classify(Query(q): Query<HashMap<String, String>>) -> Json<Value> {
    Json(crate::removal::classify_payload(q.get("text").map(|s| s.as_str())))
}

/// `/domain/sync` —— 按类目重算 memory/handover（幂等）
///
/// ⚠️ `write` 的判据是 **两个条件同时成立**：`?dry` 不为 `'1'` **且** 方法**不是 GET**。
///    ⇒ `GET /domain/sync` 永远只算不改（哪怕没带 dry=1）。
async fn handle_domain_sync(
    State(st): State<MemoryState>,
    method: axum::http::Method,
    Query(q): Query<HashMap<String, String>>,
) -> Json<Value> {
    let dry = q.get("dry").map(|s| s.as_str() == "1").unwrap_or(false);
    let write = crate::removal::domain_sync_write(dry, method == axum::http::Method::GET);
    let db = lock_json!(st.main_db, "main_db");
    let r = crate::removal::sync_domain(&db, write);
    let m = r.as_object().cloned().unwrap_or_default();
    let mut out = serde_json::Map::new();
    out.insert("ok".into(), json!(true));
    for (k, v) in m {
        out.insert(k, v);
    }
    out.insert(
        "note".into(),
        json!("交接＝类目以「交接」开头的；其余都是记忆"),
    );
    Json(Value::Object(out))
}

/// `POST /marvis/pack` —— 派活（正本 `index.mjs:2388`）
///
/// ⚠️ 方法守卫同 `/remove`：非 POST ⇒ 404 not found，不是 405。
/// ⚠️ 状态码是 `r.ok ? 200 : 400`（"没有待提炼的条目"是 **400**，不是 500）。
async fn handle_marvis_pack(
    State(st): State<MemoryState>,
    method: axum::http::Method,
    body: Option<Json<Value>>,
) -> Response {
    if method != axum::http::Method::POST {
        return not_found_fallthrough("/marvis/pack");
    }
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    // `body.limit` 交给 JS 语义数字（数字或字符串都认）
    let limit = b.get("limit").and_then(|v| match v {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => crate::jscompat::js_number(s),
        _ => None,
    });
    let category = b
        .get("category")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty());
    let dry = b.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false);

    let root = crate::marvis::marvis_root();
    let data_root = st.paths.data_root.clone();
    let r = {
        let main = lock_resp!(st.main_db, "main_db");
        crate::marvis::pack_queued(&main, &data_root, &root, limit, category, dry)
    };
    // ⚠️ SQL 层炸了（NaN 的 limit 之类）正本是兜底 catch ⇒ 500
    if r.get("__sqlError").and_then(|v| v.as_bool()) == Some(true)
        || r.get("__fsError").and_then(|v| v.as_bool()) == Some(true)
    {
        let msg = r
            .get("error")
            .and_then(|v| v.as_str())
            .unwrap_or("internal error")
            .to_string();
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": msg })),
        )
            .into_response();
    }
    let ok = r.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    (
        if ok {
            StatusCode::OK
        } else {
            StatusCode::BAD_REQUEST
        },
        Json(r),
    )
        .into_response()
}

/// `/marvis/status` —— 队列状态（正本 `index.mjs:2396`）
async fn handle_marvis_status() -> Response {
    let root = crate::marvis::marvis_root();
    Json(crate::marvis::queue_status(&root)).into_response()
}

/// `/marvis/result?batch=...` —— 读回一批结果（正本 `index.mjs:2400`）
///
/// ⚠️ 缺 `batch` 是 **400**，而且 body 只有 `{ok:false, error:'batch 必填'}`
///    （这条带 `ok:false`，跟 `/multi` 那种裸 `{error}` 不同）。
async fn handle_marvis_result(Query(q): Query<HashMap<String, String>>) -> Response {
    let batch = q.get("batch").map(|s| s.as_str()).filter(|s| !s.is_empty());
    let Some(batch) = batch else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "batch 必填" })),
        )
            .into_response();
    };
    let root = crate::marvis::marvis_root();
    // ⚠️ 找不到批次也是 **200**（正本 `send(res, 200, readResult(...))`），
    //    靠 body 里的 ok:false 表达"还没交回"。
    Json(crate::marvis::read_result(&root, batch)).into_response()
}

/// 正本末尾那条兜底：`send(res, 404, { error: 'not found', path })`
///
/// ⚠️ body 里**只有** `error` 和 `path` 两个键，没有 `ok:false` ——
///    跟 `/multi` 的 `query 必填` 一样，都是"不带 ok"的那一类。照抄。
fn not_found_fallthrough(path: &str) -> Response {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "error": "not found", "path": path })),
    )
        .into_response()
}

// ───────────────────── 对话原话库（transcript.db）与 Dot 维护快捷路由 ─────────────────────

async fn handle_transcript_ingest(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let (hdr_agent, _) = resolve_author(&headers);
    let tdb = lock_resp!(st.transcript_db, "transcript_db");
    let out = transcript::ingest_batch(&tdb, &body, hdr_agent.as_deref());
    let status = if out.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(out)).into_response()
}

async fn handle_transcript_session_status(
    State(st): State<MemoryState>,
    Json(body): Json<Value>,
) -> Response {
    let tdb = lock_resp!(st.transcript_db, "transcript_db");
    let out = transcript::update_session_status(&tdb, &body);
    let status = if out.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(out)).into_response()
}

fn merge_query_and_body(q: &HashMap<String, String>, body: Option<Json<Value>>) -> Value {
    let mut obj = match body.map(|j| j.0) {
        Some(Value::Object(m)) => m,
        _ => serde_json::Map::new(),
    };
    for (k, v) in q {
        if obj.contains_key(k) {
            continue;
        }
        if matches!(
            k.as_str(),
            "limit" | "contextWindow" | "window" | "sinceMs" | "untilMs" | "txId" | "msgSeq"
        ) {
            if let Ok(n) = v.parse::<i64>() {
                obj.insert(k.clone(), json!(n));
                continue;
            }
        }
        if k == "includeInactive" {
            obj.insert(k.clone(), json!(matches!(v.as_str(), "1" | "true")));
            continue;
        }
        obj.insert(k.clone(), json!(v));
    }
    Value::Object(obj)
}

async fn handle_transcript_search(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Json<Value> {
    let args = merge_query_and_body(&q, body);
    let tdb = lock_json!(st.transcript_db, "transcript_db");
    Json(transcript::search_transcripts(&tdb, &args))
}

async fn handle_transcript_context(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
    body: Option<Json<Value>>,
) -> Response {
    let args = merge_query_and_body(&q, body);
    let tdb = lock_resp!(st.transcript_db, "transcript_db");
    let out = transcript::get_transcript_context(&tdb, &args);
    let status = if out.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(out)).into_response()
}

async fn handle_maint_status(State(st): State<MemoryState>, headers: HeaderMap) -> Response {
    let owner = match maintenance_author(&st,&headers) { Ok(v)=>v, Err(e)=>return e };
    let mdb = lock_resp!(st.main_db, "main_db");
    let tdb = lock_resp!(st.transcript_db, "transcript_db");
    Json(transcript::maint_overview_status(
        &mdb,
        &tdb,
        &st.paths.memory_dir,
        Utc::now().timestamp_millis(),
        &owner,
    )).into_response()
}

/// Category maintenance is intentionally strict even in dev mode: no missing
/// policy-file fallback and no administrative-token shortcut.
fn static_category_author(st: &MemoryState, headers: &HeaderMap) -> Result<String, Response> {
    let denied = || (StatusCode::FORBIDDEN, Json(json!({"ok":false,
        "code":"maintenance-auth-required","error":"维护接口未获授权"}))).into_response();
    let agent = headers.get("x-mem3-agent").and_then(|v|v.to_str().ok()).unwrap_or("").trim();
    let token = headers.get("x-console-maintenance-token").and_then(|v|v.to_str().ok()).unwrap_or("");
    if !is_valid_agent_id(agent) {
        return Err(denied());
    }
    match tasks::maintenance_auth(&st.paths.data_root) {
        Ok(Some(auth)) if agent == auth.agent_id
            && !token.is_empty() && constant_time_eq(token, &auth.token) => Ok(agent.to_owned()),
        _ => Err(denied()),
    }
}

fn static_category_reply(result: Result<Value, crate::static_categories::CategoryError>) -> Response {
    match result {
        Ok(v) => Json(v).into_response(),
        Err(e) => (StatusCode::from_u16(e.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR), Json(e.message)).into_response(),
    }
}

async fn handle_maint_category_register(
    State(st): State<MemoryState>, headers: HeaderMap, Json(body): Json<Value>,
) -> Response {
    let actor = match static_category_author(&st, &headers) { Ok(v)=>v, Err(e)=>return e };
    let mut db = lock_resp!(st.main_db, "main_db");
    static_category_reply(crate::static_categories::register(&mut db, body, &actor, Utc::now().timestamp_millis()))
}

async fn handle_maint_static_reclassify(
    State(st): State<MemoryState>, headers: HeaderMap, Json(body): Json<Value>,
) -> Response {
    let actor = match static_category_author(&st, &headers) { Ok(v)=>v, Err(e)=>return e };
    let mut db = lock_resp!(st.main_db, "main_db");
    // Graph cache keys include sum(version); list/recall use live metadata.
    // No encoder invocation is needed (index text excludes category).
    static_category_reply(crate::static_categories::reclassify(&mut db, body, &actor, Utc::now().timestamp_millis()))
}

/// 一步建单（可选 `createIfDue` / `force`）+ 领取 + 打包全部候选材料（`noheat=1` 不刷热度）。
async fn handle_maint_claim(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    body: Option<Json<Value>>,
) -> Response {
    let b = body.map(|j| j.0).unwrap_or_else(|| json!({}));
    let owner = match maintenance_author(&st,&headers) { Ok(v)=>v, Err(e)=>return e };

    let create_if_due = b
        .get("createIfDue")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let force = b.get("force").and_then(Value::as_bool).unwrap_or(false);
    let ttl_ms = b.get("ttlMs").and_then(Value::as_i64);
    let memory_base = headers
        .get("host")
        .and_then(|v| v.to_str().ok())
        .map(|h| format!("http://{h}"))
        .unwrap_or_else(|| "http://127.0.0.1:19391".to_string());

    let mdb = lock_resp!(st.main_db, "main_db");
    let tdb = lock_resp!(st.transcript_db, "transcript_db");
    let _ = tasks::expire_leases(&mdb);

    // 1. 确定要领的任务 ID：优先显式 taskId，其次按 kind 找 claimable 或自动建单
    let mut target_id = b
        .get("taskId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let kind_req = b
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("extract");
    if !matches!(kind_req, "extract" | "digest" | "dream") {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad-kind", "error": format!("kind 只能是 extract / digest / dream（收到 {kind_req:?}）") })),
        )
            .into_response();
    }

    if b.get("historicalEpisodicTxIds").is_some() || b.get("historicalLinkEpisodicId").is_some() {
        if kind_req!="extract" || target_id.is_some() || force || !create_if_due {
            return (StatusCode::BAD_REQUEST,Json(json!({"ok":false,"code":"bad-args","error":"historical episodic review requires extract, explicit source IDs, and no taskId or force"}))).into_response();
        }
        if let Err(e)=static_category_author(&st,&headers) {return e;}
        let r = match (b.get("historicalEpisodicTxIds"), b.get("historicalLinkEpisodicId")) {
            (Some(ids), None) => transcript::create_historical_episodic_task(&mdb,&tdb,ids),
            (None, Some(id)) if id.as_i64().is_some_and(|v| v>0) =>
                transcript::create_private_link_task(&mdb,&tdb,id.as_i64().unwrap()),
            _ => return (StatusCode::BAD_REQUEST,Json(json!({"ok":false,"code":"bad-args",
                "error":"历史补录与已有情景挂接必须分开申请"}))).into_response(),
        };
        if r["ok"]!=true {
            let code=if r["code"]=="task-in-flight" {StatusCode::CONFLICT} else {StatusCode::BAD_REQUEST};
            return (code,Json(r)).into_response();
        }
        if r["state"]=="done" {
            return Json(json!({"ok":true,"claimed":false,"kind":"extract","historicalEpisodicReview":true,"reason":"already reviewed","taskId":r["id"]})).into_response();
        }
        target_id=r["id"].as_str().map(str::to_string);
    }

    if target_id.is_none() {
        target_id = mdb
            .query_row(
                "SELECT id FROM maint_tasks WHERE kind = ? AND state = 'claimable' ORDER BY created_at ASC LIMIT 1",
                params![kind_req],
                |r| r.get::<_, String>(0),
            )
            .ok();
    }

    if target_id.is_none() && create_if_due {
        let now = Utc::now().timestamp_millis();
        match kind_req {
            "extract" => {
                let cr = transcript::create_extract_task(&mdb, &tdb, force);
                if let Some(id) = cr.get("id").and_then(Value::as_str) {
                    let st_now = cr
                        .get("task")
                        .and_then(|t| t.get("state"))
                        .and_then(Value::as_str);
                    if st_now == Some("claimable") {
                        target_id = Some(id.to_string());
                    } else {
                        return (
                            StatusCode::CONFLICT,
                            Json(json!({
                                "ok": false,
                                "code": "task-in-flight",
                                "error": format!("已有在途 extract 任务 {id}（state={st_now:?}）"),
                                "taskId": id,
                            })),
                        )
                            .into_response();
                    }
                } else {
                    return Json(json!({
                        "ok": true,
                        "claimed": false,
                        "kind": "extract",
                        "reason": cr.get("reason").or_else(|| cr.get("gate").and_then(|g| g.get("reason"))).cloned().unwrap_or_else(|| json!("未达提炼门控")),
                        "gate": cr.get("gate"),
                    }))
                    .into_response();
                }
            }
            "digest" => {
                let cfg = crate::lifecycle::LifecycleCfg::load_from_dir(&st.paths.memory_dir);
                let cands = crate::scheduler::digest_candidates_for_agent(&mdb, now, &cfg, Some(&owner));
                if cands.is_empty() || (!force && cands.len() < cfg.refine_note_count) {
                    return Json(json!({
                        "ok": true,
                        "claimed": false,
                        "kind": "digest",
                        "candidates": cands.len(),
                        "refineNoteCount": cfg.refine_note_count,
                        "reason": "竞争档沉降候选未达消化阈值",
                    }))
                    .into_response();
                }
                let payload = crate::scheduler::candidates_payload(&mdb, &cands);
                let cr = tasks::create_task(&mdb, "digest", &payload, None);
                if let Some(id) = cr.get("id").and_then(Value::as_str) {
                    target_id = Some(id.to_string());
                }
            }
            "dream" => {
                let last = tasks::last_dream_at_ms(&mdb);
                let gate = tasks::check_nightly_gate(&mdb, last, now);
                if !force && gate.get("run").and_then(Value::as_bool) != Some(true) {
                    return Json(json!({
                        "ok": true,
                        "claimed": false,
                        "kind": "dream",
                        "gate": gate,
                        "reason": "未达做梦闸门",
                    }))
                    .into_response();
                }
                let ids = crate::scheduler::dream_candidates_for_agent(&mdb, 20, Some(&owner));
                if ids.is_empty() {
                    return Json(json!({
                        "ok": true,
                        "claimed": false,
                        "kind": "dream",
                        "reason": "暂无可复核的静态层候选条目",
                    }))
                    .into_response();
                }
                let payload = crate::scheduler::candidates_payload(&mdb, &ids);
                let cr = tasks::create_task(&mdb, "dream", &payload, None);
                if let Some(id) = cr.get("id").and_then(Value::as_str) {
                    target_id = Some(id.to_string());
                }
            }
            _ => {}
        }
    }

    let Some(tid) = target_id else {
        return Json(json!({
            "ok": true,
            "claimed": false,
            "kind": kind_req,
            "reason": "当前没有可领取的任务",
        }))
        .into_response();
    };

    if let Some(mut task) = tasks::get_task(&mdb,&tid) {
        if task["candidates"].as_array().is_some_and(|a|a.iter().any(|c|c["historicalEpisodicReview"]==true)) {
            if let Err(e)=static_category_author(&st,&headers) {return e;}
        }
        if task["kind"].as_str()!=Some(kind_req) {
            return (StatusCode::BAD_REQUEST,Json(json!({"ok":false,"code":"bad-kind","error":"taskId 的任务类型不匹配"}))).into_response();
        }
        if task["state"].as_str()!=Some("claimable") {
            redact_task_material(&mut task);
            return (StatusCode::CONFLICT,Json(json!({"ok":false,"claimed":false,"code":"task-in-flight","task":task}))).into_response();
        }
    }
    let claim = tasks::claim_task(&mdb, &tid, &owner, ttl_ms);
    if claim.get("ok").and_then(Value::as_bool) != Some(true) {
        return (StatusCode::CONFLICT, Json(claim)).into_response();
    }

    let task = tasks::get_task(&mdb, &tid).unwrap_or_else(|| json!({}));
    let actual_kind = task
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or(kind_req);
    let total = task.get("total").and_then(Value::as_i64).unwrap_or(0);

    if actual_kind == "extract" {
        let bundle = transcript::build_extract_bundle(
            &mdb,
            &tdb,
            &task,
            &memory_base,
            &owner,
            &st.paths.data_root,
        );
        return Json(json!({
            "ok": true,
            "claimed": true,
            "taskId": tid,
            "kind": "extract",
            "token": claim["token"],
            "leaseOwner": owner,
            "leaseUntil": claim["leaseUntil"],
            "safetyFence": bundle["safetyFence"],
            "prompt": bundle["prompt"],
            "transcripts": bundle["transcripts"],
            "existingMemories": bundle["existingMemories"],
            "activeEvents": bundle["activeEvents"],
            "episodicDrafts": bundle["episodicDrafts"],
            "existingEpisodics": bundle["existingEpisodics"],
            "historicalEpisodicReview": bundle["historicalEpisodicReview"],
            "linkTarget": bundle["linkTarget"],
        }))
        .into_response();
    }

    // digest / dream：顺带以 noheat=1 打包全部候选条目正文与最新 version，一步给齐
    let mut items = Vec::new();
    if let Some(arr) = task.get("candidates").and_then(Value::as_array) {
        for c in arr {
            if let Some(cid) = c.get("id").or(Some(c)).and_then(Value::as_i64) {
                if let Some(row) = fetch_row_by_id(&mdb, cid, true, None) {
                    if tasks::maintenance_item_visible(&mdb, cid, &owner) {
                        items.push(row);
                    }
                }
            }
        }
    }
    let categories: Vec<String> = mdb
        .prepare("SELECT name FROM categories ORDER BY seq ASC")
        .ok()
        .and_then(|mut s| {
            s.query_map([], |r| r.get::<_, String>(0))
                .ok()
                .map(|it| it.flatten().collect())
        })
        .unwrap_or_default();
    let rendered = tasks::render_task_prompt(
        actual_kind,
        &tid,
        total,
        &memory_base,
        &owner,
        &st.paths.data_root,
    );

    Json(json!({
        "ok": true,
        "claimed": true,
        "taskId": tid,
        "kind": actual_kind,
        "token": claim["token"],
        "leaseOwner": owner,
        "leaseUntil": claim["leaseUntil"],
        "prompt": rendered["prompt"],
        "categories": categories,
        "candidates": items,
    }))
    .into_response()
}

/// Dedicated, explicitly configured Dot-maintenance-only static merge. The
/// legacy admin consolidate route is not used for this operation.
async fn handle_maint_static_merge(
    State(st):State<MemoryState>,
    headers:HeaderMap,
    Json(body):Json<Value>,
) -> Response {
    let actor=match static_category_author(&st,&headers) {
        Ok(actor)=>actor,
        Err(e)=>return e,
    };
    let mut db=lock_resp!(st.main_db, "main_db");
    let result=crate::static_merge::execute(&mut db,&actor,&body,Utc::now().timestamp_millis());
    match result {
        Err(e)=>{
            let code=match e.code {
                "forbidden"=>StatusCode::FORBIDDEN,
                "invalid-result"=>StatusCode::BAD_REQUEST,
                "store-error"=>StatusCode::INTERNAL_SERVER_ERROR,
                _=>StatusCode::CONFLICT,
            };
            (code,Json(json!({"ok":false,"code":e.code,"error":e.message}))).into_response()
        },
        Ok(r)=>{
            if r["dryRun"]==false && r["vectorRefresh"]=="target-only" {
                let id=r["target"]["id"].as_i64().unwrap();
                let plan=crate::backfill::prepare_embed_static_item(&db,id);
                drop(db);
                spawn_embed_outside_lock(st.clone(),id,plan);
            }
            Json(r).into_response()
        }
    }
}

/// 一步完成 `submit + apply`（或 `op = "renew" | "fail"`），确保失败/冲突不推进检查点。
async fn handle_maint_apply(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let owner = match maintenance_author(&st,&headers) { Ok(v)=>v, Err(e)=>return e };
    let task_id = body
        .get("taskId")
        .or_else(|| body.get("id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    let token = body
        .get("token")
        .or_else(|| body.get("claimToken"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("");
    if task_id.is_empty() || token.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad-args", "error": "taskId 与 token 必填" })),
        )
            .into_response();
    }

    let op = body
        .get("op")
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or("apply");
    let mdb = lock_resp!(st.main_db, "main_db");

    if task_id.starts_with("extract-history-") {
        if let Err(e)=static_category_author(&st,&headers) {return e;}
    }
    let task_owner = mdb.query_row("SELECT lease_owner FROM maint_tasks WHERE id=?", params![task_id], |r| r.get::<_,Option<String>>(0)).ok().flatten();
    if task_owner.as_deref() != Some(owner.as_str()) {
        return (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"maintenance-owner-mismatch","error":"不可应用或续租其他维护者的任务"}))).into_response();
    }

    match op {
        "renew" => {
            let ttl_ms = body.get("ttlMs").and_then(Value::as_i64);
            let r = tasks::renew_lease(&mdb, task_id, token, ttl_ms);
            let code = if r["ok"].as_bool() == Some(true) {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            return (code, Json(r)).into_response();
        }
        "fail" => {
            let err_msg = body
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("failed");
            let requeue = body
                .get("requeue")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let r = tasks::fail_task(&mdb, task_id, token, err_msg, requeue);
            let code = if r["ok"].as_bool() == Some(true) {
                StatusCode::OK
            } else {
                StatusCode::CONFLICT
            };
            return (code, Json(r)).into_response();
        }
        "apply" => {}
        other => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "code": "bad-op", "error": format!("op 只能是 apply / renew / fail（收到 {other:?}）") })),
            )
                .into_response();
        }
    }

    let Some(result) = body.get("result") else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "code": "bad-args", "error": "op=apply 时 result 必填" })),
        )
            .into_response();
    };

    // 若任务尚在 in_progress，先 submit 进入 pending_apply；若已在 pending_apply（如上次 stale 重试），直接带 correction apply
    let cur_state: Option<(String, String)> = mdb
        .query_row(
            "SELECT kind, state FROM maint_tasks WHERE id = ?",
            params![task_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok();
    let Some((kind, state)) = cur_state else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "ok": false, "code": "not-found", "error": format!("任务不存在：{task_id}") })),
        )
            .into_response();
    };

    if state == "in_progress" {
        let sub = tasks::submit_task(&mdb, task_id, token, result);
        if sub.get("ok").and_then(Value::as_bool) != Some(true) {
            let code = if sub["code"].as_str() == Some("invalid-result") {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::CONFLICT
            };
            return (code, Json(sub)).into_response();
        }
    }

    let reviewer = Some(owner.as_str());
    let allow_archive = body
        .get("allowArchive")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let out = if kind == "extract" {
        let mut res = {
            let tdb = lock_resp!(st.transcript_db, "transcript_db");
            transcript::apply_extract_task(&mdb, &tdb, task_id, reviewer, Some(result), Some(token))
        };
        if res.get("ok").and_then(Value::as_bool) == Some(true) {
            if let Some(arr) = res.get("episodicIds").and_then(Value::as_array) {
                let models_root = models_root_of(&st);
                let mut embedded = Vec::new();
                let mut missing = Vec::new();
                for eid in arr.iter().filter_map(Value::as_i64) {
                    if crate::episodic::try_embed_episodic_item(&mdb,eid,&st.paths.data_root,&models_root).unwrap_or(false) {
                        embedded.push(eid);
                    } else { missing.push(eid); }
                }
                res["episodicVectorIds"] = json!(embedded);
                res["episodicVectorMissingIds"] = json!(missing);
            }
        }
        res
    } else {
        let res = tasks::apply_task(&mdb, task_id, reviewer, allow_archive, Some(result), Some(token));
        if res.get("ok").and_then(Value::as_bool) == Some(true) {
            if let Some(arr) = res.get("writtenIds").and_then(Value::as_array) {
                let models_root = models_root_of(&st);
                for wid in arr.iter().filter_map(Value::as_i64) {
                    let _ = crate::backfill::try_embed_static_item(
                        &mdb,
                        wid,
                        &st.paths.data_root,
                        &models_root,
                    );
                }
            }
        }
        res
    };

    let status_code = if out.get("ok").and_then(Value::as_bool) == Some(true) {
        StatusCode::OK
    } else if matches!(
        out.get("code").and_then(Value::as_str),
        Some(
            "invalid-result"
                | "invalid-workspace"
                | "ai-summary-as-user-quote"
                | "shared-event-private-cue"
                | "invalid-event-link"
                | "invalid-emotion-source"
                | "bad-args"
        )
    ) {
        StatusCode::BAD_REQUEST
    } else {
        StatusCode::CONFLICT
    };
    (status_code, Json(out)).into_response()
}

async fn handle_recall_unified(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(mut req): Json<unified_recall::UnifiedRecallRequest>,
) -> Response {
    if req.agent_id.trim().is_empty() {
        let (hdr_id, _) = resolve_author(&headers);
        if let Some(id) = hdr_id {
            req.agent_id = id;
        }
    }
    // A member explicitly disabled by the desktop is rejected even by older
    // adapters whose local switch is still on. Active search is unaffected.
    if req.mode == unified_recall::RecallMode::Passive {
        let disabled = match crate::recall_host_settings::load(&st.paths.data_root) {
            Ok(doc) => doc.members.get(&req.agent_id).copied() == Some(false),
            Err(_) => true,
        };
        if disabled {
            return Json(json!({
                "ok":true,"mode":"passive","touch":false,"skippedReason":"member_disabled",
                "items":[],"episodicItems":[],"workItems":[],"formattedInjection":"",
                "slidingContextUpdated":false,"cooldownCommitted":false,"latencyMs":0
            })).into_response();
        }
    }
    let cfg = crate::recall_config::RecallConfig::load_from_dir(&st.paths.memory_dir);
    if req.query_vec.is_none() {
        let cleaned = crate::recall_config::clean_input_for_recall(&req.text, &cfg.strip_patterns);
        let skip_encode = cleaned.trim().is_empty()
            || (req.mode == unified_recall::RecallMode::Passive
                && (cleaned.chars().count() > cfg.max_paste_chars
                    || unified_recall::is_short_reply_or_noise(&cleaned)));
        if !skip_encode {
            let char_count = cleaned.chars().count();
            let enc_text = if char_count > 400 {
                let head: String = cleaned.chars().take(200).collect();
                let tail: String = cleaned.chars().skip(char_count - 200).collect();
                format!("{head}\n{tail}")
            } else {
                cleaned
            };
            let repo_root = st.paths.data_root.clone();
            let models_root = models_root_of(&st);
            if let Ok(Ok(qv)) = tokio::task::spawn_blocking(move || {
                crate::encoder::encode(&repo_root, &models_root, &enc_text)
            })
            .await
            {
                req.query_vec = Some(qv);
            }
        }
    }
    let db = match st.main_db.lock() {
        Ok(g) => g,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "main_db lock poisoned" })),
            )
                .into_response();
        }
    };
    let mut sessions = match st.unified_recall_sessions.lock() {
        Ok(g) => g,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "unified_recall_sessions lock poisoned" })),
            )
                .into_response();
        }
    };
    let resp = unified_recall::execute_unified_recall(
        &db,
        &st.paths.data_root,
        &cfg,
        &mut sessions,
        &req,
    );
    (StatusCode::OK, Json(resp)).into_response()
}

async fn handle_recall_unified_confirm(
    State(st): State<MemoryState>,
    Json(req): Json<unified_recall::ConfirmInjectionRequest>,
) -> Response {
    let cfg = crate::recall_config::RecallConfig::load_from_dir(&st.paths.memory_dir);
    let now_sec = Utc::now().timestamp();
    let mut sessions = match st.unified_recall_sessions.lock() {
        Ok(g) => g,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "unified_recall_sessions lock poisoned" })),
            )
                .into_response();
        }
    };
    let resp = sessions.confirm_injection(&req, now_sec, cfg.session_state_ttl_sec);
    let status = if resp.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    (status, Json(resp)).into_response()
}

async fn handle_events_list(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (viewer_opt, _) = resolve_author(&headers);
    let viewer = viewer_opt.unwrap_or_default();
    let is_internal = st.verify_internal_token(&headers);
    let scope_filter = q
        .get("scope")
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let status_filter = q
        .get("status")
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let ws_filter = q
        .get("workspace")
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let keyword = q
        .get("q")
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(200)
        .clamp(1, 500);

    let db = match st.main_db.lock() {
        Ok(g) => g,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "main_db lock poisoned" })),
            )
                .into_response();
        }
    };

    let Ok(mut stmt) = db.prepare(
        "SELECT id, title, scope, owner_agent_id, workspace_key, parent_event_id,
                cues_json, heat_pct, last_active_at, first_ts, last_ts, status,
                created_at, updated_at
           FROM event_anchors
          WHERE status IN ('active', 'dormant')
          ORDER BY last_active_at DESC, updated_at DESC, id ASC",
    ) else {
        return (
            StatusCode::OK,
            Json(json!({ "ok": true, "events": [], "total": 0 })),
        )
            .into_response();
    };

    let mut events: Vec<crate::episodic::EventAnchor> = stmt
        .query_map([], |r| {
            let cues_raw: String = r.get(6)?;
            let cues: Vec<String> = serde_json::from_str(&cues_raw).unwrap_or_default();
            Ok(crate::episodic::EventAnchor {
                id: r.get(0)?,
                title: r.get(1)?,
                scope: r.get(2)?,
                owner_agent_id: r.get(3)?,
                workspace_key: r.get(4)?,
                parent_event_id: r.get(5)?,
                cues,
                heat_pct: r.get(7)?,
                last_active_at: r.get(8)?,
                first_ts: r.get(9)?,
                last_ts: r.get(10)?,
                status: r.get(11)?,
                created_at: r.get(12)?,
                updated_at: r.get(13)?,
            })
        })
        .map(|rows| {
            rows.flatten()
                .filter(|ev| {
                    // Enforce personal anchor visibility: non-owners never see another agent's personal anchors
                    // unless calling with valid local internal token and no viewer override.
                    let visible = match ev.scope.as_str() {
                        "shared" => true,
                        "personal" => {
                            if !viewer.is_empty() {
                                ev.owner_agent_id == viewer
                            } else {
                                is_internal
                            }
                        }
                        _ => false,
                    };
                    if !visible {
                        return false;
                    }
                    if let Some(ref sf) = scope_filter {
                        if ev.scope != *sf {
                            return false;
                        }
                    }
                    if let Some(ref stf) = status_filter {
                        if ev.status != *stf {
                            return false;
                        }
                    }
                    if let Some(ref wf) = ws_filter {
                        if ev.workspace_key.to_lowercase() != *wf {
                            return false;
                        }
                    }
                    if let Some(ref kw) = keyword {
                        let hit_title = ev.title.to_lowercase().contains(kw);
                        let hit_ws = ev.workspace_key.to_lowercase().contains(kw);
                        let hit_cue = ev.cues.iter().any(|c| c.to_lowercase().contains(kw));
                        if !hit_title && !hit_ws && !hit_cue {
                            return false;
                        }
                    }
                    true
                })
                .collect()
        })
        .unwrap_or_default();

    let total = events.len();
    events.truncate(limit);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "events": events, "total": total })),
    )
        .into_response()
}

async fn handle_episodic_draft(State(st): State<MemoryState>, headers: HeaderMap, Json(body): Json<Value>) -> Response {
    let owner = match authorize_scoped_agent(&st, &headers, &HashMap::new(), "情景草稿") { Ok(v)=>v, Err(e)=>return e };
    let db = lock_resp!(st.main_db, "main_db");
    let tdb = lock_resp!(st.transcript_db, "transcript_db");
    match crate::episodic_draft::write(&db, &tdb, &owner, &body, chrono::Utc::now().timestamp_millis()) {
        Ok(v)=>Json(v).into_response(),
        Err(e) => {
            let status = if e.contains("版本已变化") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            (status, Json(json!({"ok":false,"code":"draft-write-rejected","error":e}))).into_response()
        }
    }
}

async fn handle_episodic_list(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let (viewer_opt, _) = resolve_author(&headers);
    let viewer = viewer_opt.unwrap_or_default();
    let owner_filter = q
        .get("owner")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty() && *s != "all");
    let include_others = q
        .get("includeOthers")
        .or_else(|| q.get("include_others"))
        .map(|s| matches!(s.trim().to_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(viewer.is_empty());
    let vis_filter = q
        .get("visibility")
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty() && s != "all");
    let keyword = q
        .get("q")
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty());
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(200)
        .clamp(1, 500);

    let db = match st.main_db.lock() {
        Ok(g) => g,
        Err(_) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "ok": false, "error": "main_db lock poisoned" })),
            )
                .into_response();
        }
    };

    // Trusted local desktop UI (valid internal token + no ordinary agent header)
    // is allowed to inspect all members' `shared_read` + `private_only` episodic items.
    // Ordinary agent callers ALWAYS go through `query_episodic_items` so `private_only`
    // items are strictly never returned to non-owners.
    let trusted_desktop_admin = viewer.is_empty() && st.verify_internal_token(&headers);
    let mut items = if trusted_desktop_admin {
        crate::episodic::query_episodic_items_admin(&db, owner_filter, limit.max(200))
    } else {
        crate::episodic::query_episodic_items(
            &db,
            &viewer,
            owner_filter,
            include_others,
            limit.max(200),
        )
    };
    if let Some(ref vf) = vis_filter {
        items.retain(|it| it.visibility.to_lowercase() == *vf);
    }
    if let Some(ref kw) = keyword {
        items.retain(|it| {
            it.title.to_lowercase().contains(kw)
                || it.body.to_lowercase().contains(kw)
                || it.owner_agent_id.to_lowercase().contains(kw)
                || it.workspace_key.to_lowercase().contains(kw)
                || it.cues.iter().any(|c| c.to_lowercase().contains(kw))
        });
    }
    let total = items.len();
    items.truncate(limit);
    (
        StatusCode::OK,
        Json(json!({ "ok": true, "items": items, "total": total })),
    )
        .into_response()
}

async fn handle_recall_host_settings_get(State(st): State<MemoryState>) -> Response {
    match crate::recall_host_settings::load(&st.paths.data_root) {
        Ok(doc) => Json(json!({"ok":true,"members":doc.members})).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":"成员召回设置读取失败"}))).into_response(),
    }
}

async fn handle_recall_host_settings_post(
    State(st): State<MemoryState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    if !st.verify_internal_token(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({"ok":false,"code":"internal-token-required"}))).into_response();
    }
    let Some(member) = body.get("memberId").and_then(Value::as_str).filter(|id| crate::recall_host_settings::supported_member(id)) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"error":"不支持的宿主成员"}))).into_response();
    };
    let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"ok":false,"error":"enabled 必须为布尔值"}))).into_response();
    };
    match crate::recall_host_settings::set(&st.paths.data_root, member, enabled) {
        Ok(doc) => Json(json!({"ok":true,"members":doc.members})).into_response(),
        Err(_) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({"ok":false,"error":"成员召回设置保存失败"}))).into_response(),
    }
}

async fn handle_recall_unified_status(State(st): State<MemoryState>) -> Response {
    let cfg = crate::recall_config::RecallConfig::load_from_dir(&st.paths.memory_dir);
    let active_sessions = st
        .unified_recall_sessions
        .lock()
        .map(|s| s.session_count())
        .unwrap_or(0);
    (
        StatusCode::OK,
        Json(json!({
            "ok": true,
            "activeSessions": active_sessions,
            "config": cfg,
        })),
    )
        .into_response()
}

// ───────────────────── 数据库管理与库内历史快照（internal-token 强制鉴权）─────────────────────

async fn handle_db_overview(State(st): State<MemoryState>) -> Response {
    match tokio::task::spawn_blocking(move || {
        let mut main_db = st.main_db.lock().map_err(|_| "main_db lock poisoned")?;
        let mut handover_db = st.handover_db.lock().map_err(|_| "handover_db lock poisoned")?;
        let mut transcript_db = st.transcript_db.lock().map_err(|_| "transcript_db lock poisoned")?;
        Ok::<_, &'static str>(crate::db_admin::build_overview(
            &st.paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
        ))
    })
    .await
    {
        Ok(Ok(overview)) => Json(overview).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("blocking task failed: {e}") })),
        )
            .into_response(),
    }
}

async fn handle_db_check(
    State(st): State<MemoryState>,
    Json(body): Json<Value>,
) -> Response {
    let action = body
        .get("action")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("integrity")
        .to_string();
    let db_id = body.get("dbId").and_then(|v| v.as_str()).map(str::to_string);
    match tokio::task::spawn_blocking(move || {
        let mut main_db = st.main_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "main_db lock poisoned".to_string()))?;
        let mut handover_db = st.handover_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "handover_db lock poisoned".to_string()))?;
        let mut transcript_db = st.transcript_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "transcript_db lock poisoned".to_string()))?;
        crate::db_admin::run_db_maintenance(
            &st.paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
            &action,
            db_id.as_deref(),
        )
        .map_err(|err| (StatusCode::BAD_REQUEST, err))
    })
    .await
    {
        Ok(Ok(res)) => Json(res).into_response(),
        Ok(Err((status, err))) => (status, Json(json!({ "ok": false, "error": err }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("blocking task failed: {e}") })),
        )
            .into_response(),
    }
}

async fn handle_db_snapshots_list(State(st): State<MemoryState>) -> Response {
    let snaps = crate::db_admin::list_snapshots(&st.paths);
    let total_bytes: u64 = snaps.iter().map(|s| s.total_bytes).sum();
    Json(json!({
        "ok": true,
        "count": snaps.len(),
        "totalBytes": total_bytes,
        "snapshots": snaps,
    }))
    .into_response()
}

async fn handle_db_snapshots_create(
    State(st): State<MemoryState>,
    Json(body): Json<Value>,
) -> Response {
    let label = body
        .get("label")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let scope = body
        .get("scope")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("core")
        .to_string();
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("manual")
        .to_string();
    let max_keep = body
        .get("maxKeep")
        .and_then(|v| v.as_u64())
        .filter(|n| *n >= 1 && *n <= 100)
        .map(|n| n as usize);

    match tokio::task::spawn_blocking(move || {
        let mut main_db = st.main_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "main_db lock poisoned".to_string()))?;
        let mut handover_db = st.handover_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "handover_db lock poisoned".to_string()))?;
        let mut transcript_db = st.transcript_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "transcript_db lock poisoned".to_string()))?;
        crate::db_admin::create_snapshot(
            &st.paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
            &reason,
            &label,
            &scope,
            max_keep,
        )
        .map_err(|err| (StatusCode::BAD_REQUEST, err))
    })
    .await
    {
        Ok(Ok(res)) => Json(res).into_response(),
        Ok(Err((status, err))) => (status, Json(json!({ "ok": false, "error": err }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("blocking task failed: {e}") })),
        )
            .into_response(),
    }
}

async fn handle_db_snapshots_restore(
    State(st): State<MemoryState>,
    Json(body): Json<Value>,
) -> Response {
    if body.get("confirm").and_then(|v| v.as_bool()) != Some(true) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "恢复快照是覆盖写操作，需要显式传入 confirm: true" })),
        )
            .into_response();
    }
    let Some(snapshot_id) = body.get("snapshotId").and_then(|v| v.as_str()).map(str::to_string) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "snapshotId 必填" })),
        )
            .into_response();
    };
    let only_dbs: Option<Vec<String>> = body
        .get("dbs")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .filter(|v| !v.is_empty());

    match tokio::task::spawn_blocking(move || {
        let mut main_db = st.main_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "main_db lock poisoned".to_string()))?;
        let mut handover_db = st.handover_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "handover_db lock poisoned".to_string()))?;
        let mut transcript_db = st.transcript_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "transcript_db lock poisoned".to_string()))?;
        let res = crate::db_admin::restore_snapshot(
            &st.paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
            &snapshot_id,
            only_dbs.as_deref(),
        )
        .map_err(|err| (StatusCode::BAD_REQUEST, err));
        // Failure may have required compensating restore; never retain a pre-operation graph.
        if let Ok(mut cache) = st.vector_graph_cache.lock() {
            *cache = crate::readonly::VectorGraphCache::default();
        }
        res
    })
    .await
    {
        Ok(Ok(res)) => Json(res).into_response(),
        Ok(Err((status, err))) => (status, Json(json!({ "ok": false, "error": err }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("blocking task failed: {e}") })),
        )
            .into_response(),
    }
}

async fn handle_db_snapshots_delete(
    State(st): State<MemoryState>,
    Json(body): Json<Value>,
) -> Response {
    let Some(snapshot_id) = body.get("snapshotId").and_then(|v| v.as_str()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "snapshotId 必填" })),
        )
            .into_response();
    };
    match crate::db_admin::delete_snapshot(&st.paths, snapshot_id) {
        Ok(res) => Json(res).into_response(),
        Err(err) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": err }))).into_response(),
    }
}

async fn handle_db_cleanup(
    State(st): State<MemoryState>,
    Json(body): Json<Value>,
) -> Response {
    let req: crate::db_admin::CleanupRequest = match serde_json::from_value(body) {
        Ok(v) => v,
        Err(e) => {
            return (
                StatusCode::BAD_REQUEST,
                Json(json!({ "ok": false, "error": format!("清理参数格式错误: {e}") })),
            )
                .into_response();
        }
    };
    match tokio::task::spawn_blocking(move || {
        let mut main_db = st.main_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "main_db lock poisoned".to_string()))?;
        let mut handover_db = st.handover_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "handover_db lock poisoned".to_string()))?;
        let mut transcript_db = st.transcript_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "transcript_db lock poisoned".to_string()))?;
        let res = crate::db_admin::run_cleanup(
            &st.paths,
            &mut main_db,
            &mut handover_db,
            &mut transcript_db,
            &req,
        )
        .map_err(|err| (StatusCode::BAD_REQUEST, err))?;
        if !req.dry_run {
            if let Ok(mut cache) = st.vector_graph_cache.lock() {
                *cache = crate::readonly::VectorGraphCache::default();
            }
        }
        Ok::<_, (StatusCode, String)>(res)
    })
    .await
    {
        Ok(Ok(res)) => Json(res).into_response(),
        Ok(Err((status, err))) => (status, Json(json!({ "ok": false, "error": err }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("blocking task failed: {e}") })),
        )
            .into_response(),
    }
}

async fn handle_db_history_recent(
    State(st): State<MemoryState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(50);
    let action = q
        .get("action")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match tokio::task::spawn_blocking(move || {
        let db = st.main_db.lock().map_err(|_| "main_db lock poisoned".to_string())?;
        crate::item_history::list_recent_history(&db, limit, action.as_deref())
            .map_err(|e| e.to_string())
    })
    .await
    {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("blocking task failed: {e}") })),
        )
            .into_response(),
    }
}

async fn handle_item_history_list(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<i64>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let limit = q
        .get("limit")
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(30);
    let domain = q.get("domain").map(String::as_str).unwrap_or("memory");
    let use_handover = domain == "handover" || id >= HANDOVER_ID_FLOOR;
    match tokio::task::spawn_blocking(move || {
        let db = if use_handover {
            st.handover_db.lock().map_err(|_| "handover_db lock poisoned".to_string())?
        } else {
            st.main_db.lock().map_err(|_| "main_db lock poisoned".to_string())?
        };
        crate::item_history::list_item_history(&db, id, limit).map_err(|e| e.to_string())
    })
    .await
    {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(e)) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": e })),
        )
            .into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("blocking task failed: {e}") })),
        )
            .into_response(),
    }
}

async fn handle_item_history_restore(
    State(st): State<MemoryState>,
    AxumPath(id): AxumPath<i64>,
    Json(body): Json<Value>,
) -> Response {
    let Some(history_id) = body.get("historyId").and_then(|v| v.as_i64()) else {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "ok": false, "error": "historyId 必填" })),
        )
            .into_response();
    };
    let expected_version = body.get("expectedVersion").and_then(|v| v.as_i64());
    let restore_merged_sources = body
        .get("restoreMergedSources")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let actor = body
        .get("actor")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("desktop")
        .to_string();
    let reason = body
        .get("reason")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let domain = body.get("domain").and_then(|v| v.as_str()).unwrap_or("memory");
    let use_handover = domain == "handover" || id >= HANDOVER_ID_FLOOR;
    let now_ms = Utc::now().timestamp_millis();

    let st_bg = st.clone();
    match tokio::task::spawn_blocking(move || {
        let mut db = if use_handover {
            st_bg.handover_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "lock-poisoned", "handover_db lock poisoned".to_string()))?
        } else {
            st_bg.main_db.lock().map_err(|_| (StatusCode::INTERNAL_SERVER_ERROR, "lock-poisoned", "main_db lock poisoned".to_string()))?
        };
        match crate::item_history::restore_item_history(
            &mut db,
            id,
            history_id,
            expected_version,
            restore_merged_sources,
            &actor,
            &reason,
            now_ms,
        ) {
            Ok(res) => {
                let plan = if !use_handover {
                    crate::backfill::prepare_embed_static_item(&db, id)
                } else {
                    None
                };
                drop(db);
                if !use_handover {
                    if let Ok(mut cache) = st_bg.vector_graph_cache.lock() {
                        *cache = crate::readonly::VectorGraphCache::default();
                    }
                }
                Ok((res, plan))
            }
            Err(e) => {
                let status = match e.code {
                    "not-found" => StatusCode::NOT_FOUND,
                    "version-conflict" => StatusCode::CONFLICT,
                    _ => StatusCode::INTERNAL_SERVER_ERROR,
                };
                Err((status, e.code, e.message))
            }
        }
    })
    .await
    {
        Ok(Ok((res, plan))) => {
            if !use_handover {
                spawn_embed_outside_lock(st.clone(), id, plan);
            }
            Json(res).into_response()
        }
        Ok(Err((status, code, message))) => {
            (status, Json(json!({ "ok": false, "code": code, "error": message }))).into_response()
        }
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "ok": false, "error": format!("blocking task failed: {e}") })),
        )
            .into_response(),
    }
}



#[cfg(test)]
mod attribution_tests {
    use super::*;

    #[test]
    fn current_member_nickname_overrides_a_stale_client_name_without_changing_id() {
        let root = tempfile::tempdir().unwrap();
        let profiles_dir = root.path().join("desktop");
        std::fs::create_dir(&profiles_dir).unwrap();
        let profile_file = profiles_dir.join("member-profiles.json");
        let mut headers = HeaderMap::new();
        headers.insert("x-mem3-agent", "demo-host".parse().unwrap());
        headers.insert("x-mem3-agent-name-b64", "T2xkIE5hbWU=".parse().unwrap());

        let store = console_shared::store::ControlStore::new(root.path());
        std::fs::create_dir_all(store.agents_file().parent().unwrap()).unwrap();
        store.upsert_agent("demo-host", None, None, None, Some("Demo Host"), None, None, None).unwrap();
        assert_eq!(resolve_write_author(root.path(), &headers), (Some("demo-host".into()), Some("Demo Host".into())));

        for nick in ["First Nick", "Updated Nick"] {
            std::fs::write(&profile_file, json!({"demo-host": {"nick": nick}}).to_string()).unwrap();
            assert_eq!(resolve_write_author(root.path(), &headers), (Some("demo-host".into()), Some(nick.into())));
        }
        headers.remove("x-mem3-agent");
        assert_eq!(resolve_write_author(root.path(), &headers), (None, None));
    }
}
