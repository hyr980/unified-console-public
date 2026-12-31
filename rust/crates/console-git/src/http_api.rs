//! Git 板块的 HTTP 接口。
//!
//! | 路由 | 用途 |
//! | --- | --- |
//! | `GET /health` | 探活（supervisor 的 `identify` 要看 `service` / `dataRoot` / `ok`） |
//! | `GET /api/version` | git 版本与能力（占位符支持按版本分支） |
//! | `GET /api/repos` | 已登记的仓库列表 |
//! | `POST /api/repos/add` | 手动添加一个本地仓库 |
//! | `POST /api/repos/init` | 在用户选定的空目录新建仓库（不做首提、不接远端） |
//! | `POST /api/repos/scan` | 扫描发现仓库（**显式操作**，默认范围有限） |
//! | `GET /api/graph` | 读提交图（`?repo=<path>&limit=N`），带 state / diverged |
//! | `GET /api/status` | 工作区状态 |
//! | `GET /api/show` | 某次提交的改动内容 |
//! | `GET /api/diff` | 某文件的**工作区**改动（未提交虚化节点双击用） |
//! | `GET /api/attribution` | 该仓库的本地归因记录（谁提交的、谁推送的） |
//! | `POST /api/commit` | 只提交勾选的路径 |
//! | `POST /api/branch/create` | 从任意已有提交建分支 |
//! | `POST /api/branch/checkout` | 切分支（脏工作区不硬切） |
//! | `POST /api/merge/preview` | 合并预览（只读） |
//! | `POST /api/merge` | 合并（保留快进默认，不硬造 merge commit） |
//! | `POST /api/merge/resolve` | 逐文件解冲突 |
//! | `POST /api/merge/finish` | 冲突全解完后完成合并（生成合并提交） |
//! | `POST /api/merge/abort` | 取消合并回到合并前 |
//! | `POST /api/fetch` | 只更新远端引用 |
//! | `POST /api/pull` | 拉回远程改动（分叉不偷偷改历史） |
//! | `POST /api/push` | 推送（不自动强推） |
//!
//! ⚠️ 所有写接口都先过 `resolve_registered`：只有登记过的仓库能操作，
//! 否则任一 `POST /api/commit {repo:"C:\\Windows"}` 都能改本机任意目录。

use crate::{attribution, gh, git, ops, repos};
use axum::{
    http::{header::HeaderName, Method, StatusCode},
    extract::{Query, Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use console_shared::env::{constant_time_eq, read_internal_token, LocalLayout};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct GitState {
    pub data_root: PathBuf,
    pub git_dir: PathBuf,
    /// 已登记的仓库路径（去重后）。
    pub registry: Arc<Mutex<Vec<String>>>,
    /// GitHub 登录会话（全局只放一个，重复点登录不会起两个 gh 进程）。
    pub login_slot: gh::LoginSlot,
    /// 正在跑的 `gh auth login` 进程（取消时要 kill）。
    pub login_child: gh::LoginChild,
}

impl GitState {
    pub fn new(git_dir: PathBuf, data_root: PathBuf) -> Self {
        let registry_path = git_dir.join("repos.json");
        let mut list: Vec<String> = std::fs::read_to_string(&registry_path)
            .ok()
            .and_then(|raw| serde_json::from_str::<Vec<String>>(&raw).ok())
            .unwrap_or_default();
        list.retain(|p| Path::new(p).join(".git").exists() || Path::new(p).exists());
        list.sort();
        list.dedup();
        Self {
            data_root,
            git_dir,
            registry: Arc::new(Mutex::new(list)),
            login_slot: Arc::new(Mutex::new(None)),
            login_child: Arc::new(Mutex::new(None)),
        }
    }

    fn save(&self) {
        let list = self.registry.lock().unwrap().clone();
        let _ = std::fs::create_dir_all(&self.git_dir);
        let _ = std::fs::write(
            self.git_dir.join("repos.json"),
            serde_json::to_string_pretty(&list).unwrap_or_default(),
        );
    }
}

fn err(code: &str, msg: impl Into<String>) -> Response {
    Json(json!({ "ok": false, "code": code, "error": msg.into() })).into_response()
}

fn ok(v: Value) -> Response {
    let mut out = v;
    if let Some(o) = out.as_object_mut() {
        o.insert("ok".to_string(), json!(true));
    }
    Json(out).into_response()
}

/// 统一路径比较键：把 Windows 反斜杠和末尾斜杠归一，避免 `D:/foo` 与 `D:\foo` 失配。
fn normalize_path_key(raw: &str) -> String {
    let mut s = raw.trim().replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') && !s.ends_with(":/") {
        s.pop();
    }
    if cfg!(windows) {
        s.to_ascii_lowercase()
    } else {
        s
    }
}

/// 仓库路径必须是**已登记**的，否则谁都能读本机任意目录。
///
/// ⚠️ 第一版靠登记表做访问控制；没有登记表的话 `/api/graph?repo=C:\Users\...`
/// 就成了任意路径读取。
fn resolve_registered(state: &GitState, repo: &str) -> Option<PathBuf> {
    let target_key = normalize_path_key(repo);
    let p = PathBuf::from(repo);
    let list = state.registry.lock().unwrap();
    list.iter()
        .find(|r| {
            let rp = PathBuf::from(r);
            rp == p || normalize_path_key(r) == target_key
        })
        .map(|r| PathBuf::from(r))
}

/// 把同步 git 调用挪进阻塞线程池（与 `run_gh_blocking` 对称）。
///
/// ⚠️ 2026-12-11 复审（H2）：`ops::*` / `repos::scan` 里全是 `std::process::Command`
/// （`NET_TIMEOUT_SECS = 180s`）和同步递归扫目录。直接在 `async fn` 里跑会占住
/// Tokio worker 线程 —— 占满了 `/health` 就排不上队，supervisor 探活 800ms 超时，
/// 连续 `RECONCILE_MISS_LIMIT` 轮就把正在 clone / push 的服务当成挂了重拉。
async fn run_git_blocking<T, F>(f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(res) => res,
        Err(e) => Err(format!("后台执行中断：{e}")),
    }
}

/// 按仓库的真实 common-dir 锁定写操作；多个 worktree 共用引用，也共用锁。
/// 排队在异步线程上，真正持锁的 guard 移入阻塞任务，调用方断开也不会提前释放。
fn repository_write_key(repo: &Path) -> Result<String, String> {
    let raw = git::git(repo, &["rev-parse".into(), "--git-common-dir".into()])?;
    let common = Path::new(raw.trim());
    if common.as_os_str().is_empty() {
        return Err("无法解析仓库 common-dir".into());
    }
    let absolute = if common.is_absolute() {
        common.to_path_buf()
    } else {
        repo.join(common)
    };
    let canonical = absolute.canonicalize()
        .map_err(|e| format!("无法解析仓库写锁路径：{e}"))?;
    Ok(normalize_path_key(&canonical.to_string_lossy()))
}

fn repository_write_lock(key: String) -> Arc<tokio::sync::Mutex<()>> {
    use std::collections::HashMap;
    use std::sync::{OnceLock, Weak};
    type RepoLocks = Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>;
    static LOCKS: OnceLock<RepoLocks> = OnceLock::new();
    let mut locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()))
        .lock().unwrap_or_else(|e| e.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    if let Some(lock) = locks.get(&key).and_then(Weak::upgrade) {
        return lock;
    }
    let lock = Arc::new(tokio::sync::Mutex::new(()));
    locks.insert(key, Arc::downgrade(&lock));
    lock
}

async fn run_repo_write<T, F>(root: PathBuf, f: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(&Path) -> Result<T, String> + Send + 'static,
{
    let key_root = root.clone();
    let key = run_git_blocking(move || repository_write_key(&key_root)).await?;
    let guard = repository_write_lock(key).lock_owned().await;
    run_git_blocking(move || {
        let _guard = guard;
        f(&root)
    }).await
}

/// 本机互信凭条的头名。
const INTERNAL_HEADER: &str = "x-console-internal";

/// Host 只接受明确的回环地址，不让 DNS rebinding 通过 Host 尽管解析到了本机。
fn loopback_authority(raw: &str) -> bool {
    if raw.is_empty() || raw.contains('@') {
        return false;
    }
    let Ok(authority) = raw.parse::<axum::http::uri::Authority>() else {
        return false;
    };
    let host = authority.host();
    if !matches!(host.to_ascii_lowercase().as_str(), "127.0.0.1" | "localhost" | "[::1]") {
        return false;
    }
    // Authority parsing alone can preserve a malformed port; require the entire suffix to be valid.
    let suffix = &raw[host.len()..];
    suffix.is_empty() || suffix.strip_prefix(':').is_some_and(|port|
        !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok())
}

fn trusted_origin(raw: &str) -> bool {
    let origin = raw.to_ascii_lowercase();
    if matches!(origin.as_str(),
        "tauri://localhost" | "http://tauri.localhost" | "https://tauri.localhost") {
        return true;
    }
    let Some(authority) = origin.strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://")) else {
        return false;
    };
    loopback_authority(authority)
}

/// 本地 HTTP 入口拒绝陌生浏览器 Origin/Host，读写同样需要内部凭条。
/// 桌面 native proxy 与 MCP 对 Git 全部请求已有内部凭条注入；只有无业务数据的探活不要求凭条。
/// 不再因凭条文件丢失而放行。单机开发/测试请显式配置合成凭条。
async fn require_internal_token(
    State(st): State<GitState>,
    req: Request,
    next: Next,
) -> Response {
    let headers = req.headers();
    let mut hosts = headers.get_all("host").iter();
    let host_valid = match hosts.next() {
        Some(host) => host.to_str().ok().is_some_and(loopback_authority) && hosts.next().is_none(),
        None => req.uri().authority().is_some_and(|host| loopback_authority(host.as_str())),
    };
    let mut origins = headers.get_all("origin").iter();
    let origin_valid = match origins.next() {
        Some(origin) => origin.to_str().ok().is_some_and(trusted_origin) && origins.next().is_none(),
        None => true,
    };
    let valid_fetch_site = headers.get_all("sec-fetch-site").iter()
        .all(|v| v.to_str().ok().is_some_and(|s| matches!(s, "same-origin" | "same-site" | "none")));
    let uri_host_valid = req.uri().authority().map_or(true, |host| loopback_authority(host.as_str()));
    if !host_valid || !uri_host_valid || !origin_valid || !valid_fetch_site {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({
                "ok": false,
                "code": "forbidden-origin",
                "error": "拒绝非本机 Host、Origin 或跨站浏览器请求。",
            })),
        ).into_response();
    }
    if req.uri().path() == "/health" && matches!(*req.method(), Method::GET | Method::HEAD) {
        return next.run(req).await;
    }
    let token = read_internal_token(&st.data_root);
    let mut supplied_values = headers.get_all(HeaderName::from_static(INTERNAL_HEADER)).iter();
    let supplied = supplied_values.next()
        .and_then(|raw| raw.to_str().ok()).unwrap_or("");
    if token.is_empty() || supplied_values.next().is_some() || !constant_time_eq(&token, supplied) {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({
                "ok": false,
                "code": "need-internal",
                "error": "这个接口只接受本机 UC（桌面端 / MCP）的请求：缺有效 x-console-internal 凭条。",
            })),
        )
            .into_response();
    }
    next.run(req).await
}

pub fn build_router(state: GitState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/version", get(api_version))
        .route("/api/repos", get(api_repos))
        .route("/api/repos/add", post(api_repos_add))
        .route("/api/repos/init", post(api_repos_init))
        .route("/api/repos/clone", post(api_repos_clone))
        .route("/api/repos/scan", post(api_repos_scan))
        .route("/canvas", get(api_canvas))
        .route("/api/graph", get(api_graph))
        .route("/api/tag/create", post(api_create_tag))
        .route("/api/status", get(api_status))
        .route("/api/show", get(api_show))
        .route("/api/diff", get(api_diff))
        .route("/api/file", get(api_file))
        .route("/api/attribution", get(api_attribution))
        .route("/api/commit", post(api_commit))
        .route("/api/discard", post(api_discard))
        .route("/api/stash/push", post(api_stash_push))
        .route("/api/stash/pop", post(api_stash_pop))
        .route("/api/rollback", post(api_rollback))
        .route("/api/branch/create", post(api_branch_create))
        .route("/api/branch/checkout", post(api_branch_checkout))
        .route("/api/merge/preview", post(api_merge_preview))
        .route("/api/merge", post(api_merge))
        .route("/api/merge/resolve", post(api_merge_resolve))
        .route("/api/merge/finish", post(api_merge_finish))
        .route("/api/merge/state", get(api_merge_state))
        .route("/api/merge/into-commit", post(api_merge_into_commit))
        .route("/api/branch/upstream", get(api_branch_upstream))
        .route("/api/branch/status", get(api_branch_status))
        // ---- Worktree（Office v2）----
        .route("/api/worktree/list", get(api_worktree_list))
        .route("/api/worktree/add", post(api_worktree_add))
        .route("/api/worktree/remove", post(api_worktree_remove))
        .route("/api/diff-between", get(api_diff_between))
        .route("/api/cherry-pick", post(api_cherry_pick))
        .route("/api/merge/abort", post(api_merge_abort))
        .route("/api/fetch", post(api_fetch))
        .route("/api/pull", post(api_pull))
        .route("/api/push", post(api_push))
        // ---- GitHub 侧（全部经 gh CLI）----
        .route("/api/github/status", get(api_github_status))
        .route("/api/github/login/start", post(api_github_login_start))
        .route("/api/github/login/status", get(api_github_login_status))
        .route("/api/github/login/cancel", post(api_github_login_cancel))
        .route("/api/github/logout", post(api_github_logout))
        .route("/api/github/links", get(api_github_links))
        .route("/api/github/repos", get(api_github_repos))
        .route("/api/github/search", get(api_github_search))
        .route("/api/github/repo", get(api_github_repo))
        .route("/api/github/repo/graph", get(api_github_repo_graph))
        .route("/api/github/repo/commit", get(api_github_repo_commit))
        .route("/api/github/repo/prs", get(api_github_prs))
        .route("/api/github/repo/pr", get(api_github_pr))
        .route("/api/github/repo/issues", get(api_github_issues))
        .route("/api/github/repo/issue", get(api_github_issue))
        .route("/api/github/repo/release-tags", get(api_github_release_tags))
        .route("/api/github/repo/release", get(api_github_release_view).post(api_github_release_create))
        .route("/api/github/repo/star", post(api_github_star))
        .route("/api/github/repo/fork", post(api_github_fork))
        // 读写及浏览器来源统一过凭条闸门（探活例外）
        .layer(middleware::from_fn_with_state(state.clone(), require_internal_token))
        .with_state(state)
}

async fn health(State(st): State<GitState>) -> Response {
    // ⚠️ supervisor 的 identify 要看 HTTP 2xx + ok != false + service + dataRoot
    let _ = read_internal_token(&st.data_root);
    Json(json!({
        "ok": true,
        "service": "git",
        "dataRoot": st.data_root.to_string_lossy(),
        "pid": std::process::id(),
    }))
    .into_response()
}

async fn api_version(State(_st): State<GitState>) -> Response {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    match git::git_version(&cwd) {
        Ok(v) => ok(json!({
            "version": v,
            "bin": git::resolve_git_bin(),
            // 能力位：占位符支持按版本分支（设计说明第 2.3 节）
            "supportsIsoStrictDate": git::version_at_least(&v, 2, 0),
        })),
        Err(e) => err("git-unavailable", format!("git 不可用：{e}")),
    }
}

async fn api_repos(State(st): State<GitState>) -> Response {
    let list = st.registry.lock().unwrap().clone();
    let res = tokio::task::spawn_blocking(move || {
        list.iter()
            .map(|p| {
                let path = PathBuf::from(p);
                let exists = path.exists();
                let is_repo = exists && git::is_repo(&path);
                let r = if is_repo {
                    repos::remotes(&path)
                } else {
                    json!({ "origin": Value::Null, "originNormalized": Value::Null })
                };
                json!({
                    "path": p,
                    "name": path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                    "isRepo": is_repo,
                    "origin": r["origin"],
                    "originNormalized": r["originNormalized"],
                })
            })
            .collect::<Vec<Value>>()
    })
    .await;
    match res {
        Ok(items) => ok(json!({ "repos": items, "count": items.len() })),
        Err(e) => err("git-failed", format!("读取本地仓库列表中断：{e}")),
    }
}

async fn api_repos_add(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let Some(raw) = body.get("path").and_then(|v| v.as_str()) else {
        return err("bad-args", "要 path（仓库目录）");
    };
    let path = PathBuf::from(raw.trim());
    if !path.exists() {
        return err("not-found", format!("目录不存在：{}", path.display()));
    }
    // 传的是子目录就解析到顶层，别登记一半
    let top = match tokio::task::spawn_blocking(move || git::repo_root(&path)).await {
        Ok(Ok(t)) => t,
        Ok(Err(e)) => return err("not-a-repo", format!("不是 git 仓库：{e}")),
        Err(e) => return err("git-failed", format!("校验仓库中断：{e}")),
    };
    let key = top.to_string_lossy().to_string();
    let norm = normalize_path_key(&key);
    {
        let mut list = st.registry.lock().unwrap();
        if !list.iter().any(|r| normalize_path_key(r) == norm) {
            list.push(key.clone());
            list.sort();
        }
    }
    st.save();
    ok(json!({ "path": key, "added": true }))
}

/// `POST /api/repos/init {path}` —— 在**用户选定的空目录**里新建仓库并登记。
///
/// dot #4712 口径（2026-12-10）：
///   · 只在已存在且为空的目录里执行，不替用户建目录、不覆盖文件；
///   · 目录非空 / 已有仓库 → 提示走「添加已有仓库」；
///   · 落在任何 git 仓库里的路径（含宿主检出）→ 拒；
///   · 不许建在 UC 自己的数据目录里（data_root / git_dir）；
///   · **不做首提、不接远端**。
///
/// 登记跟 clone 一个口径：建完直接进登记表，省得用户再手填一遍。
async fn api_repos_init(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let raw = body_str(&body, "path");
    if raw.trim().is_empty() {
        return err("bad-args", "要 path（新建到哪个目录）");
    }
    let dest = PathBuf::from(raw.trim());
    if !dest.is_absolute() {
        return err("bad-args", "path 要是绝对路径");
    }
    // UC 自己的数据目录里不许建用户仓库
    for guard in [&st.data_root, &st.git_dir] {
        if crate::validate::path_within(&dest, guard) {
            return err(
                "forbidden-path",
                format!("不能建在 UC 自己的数据目录里：{}", guard.display()),
            );
        }
    }

    let key = dest.to_string_lossy().to_string();
    let norm = normalize_path_key(&key);
    match run_git_blocking(move || ops::init_repo(&dest)).await {
        Ok(v) => {
            {
                let mut list = st.registry.lock().unwrap();
                if !list.iter().any(|r| normalize_path_key(r) == norm) {
                    list.push(key.clone());
                    list.sort();
                }
            }
            st.save();
            ok(v)
        }
        Err(e) => err("git-failed", e),
    }
}

/// `GET /canvas` —— 把画布原型页面（`<data>/git/canvas.html`）原样发出去。
///
/// ⚠️ 2026-12-09：页面要实时读这个服务的接口，浏览器**同源**才读得到
/// （本地服务没开 CORS，也不该给任意网页开）。所以页面由服务自己发，不另开跨域。
async fn api_canvas(State(st): State<GitState>) -> Response {
    let p = st.git_dir.join("canvas.html");
    match std::fs::read_to_string(&p) {
        Ok(html) => (
            [(axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8")],
            html,
        )
            .into_response(),
        Err(_) => (
            axum::http::StatusCode::NOT_FOUND,
            "canvas.html 不在 <data>/git/ 下",
        )
            .into_response(),
    }
}

/// `POST /api/repos/clone {url, dest}` —— 克隆远端仓库到本机，克隆完直接登记。
///
/// ⚠️ 2026-12-09 补：原来只有 `/api/repos/add`，它要求目录已经存在且已经是 git 仓库，
/// 所以想把远端仓库弄进 UC 只能自己先在命令行 clone 再手填路径。
async fn api_repos_clone(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let url = body_str(&body, "url").to_string();
    let dest_raw = body_str(&body, "dest").to_string();
    if url.trim().is_empty() || dest_raw.trim().is_empty() {
        return err("bad-args", "要 url（远端地址）和 dest（克隆到哪个目录）");
    }
    let dest = PathBuf::from(dest_raw.trim());
    if !dest.is_absolute() {
        return err("bad-args", "dest 要是绝对路径");
    }
    for guard in [&st.data_root, &st.git_dir] {
        if crate::validate::path_within(&dest, guard) {
            return err(
                "forbidden-path",
                format!("不能克隆到 UC 自己的数据目录里：{}", guard.display()),
            );
        }
    }
    let cloned = run_git_blocking(move || {
        let v = ops::clone_repo(&url, &dest)?;
        // 克隆完直接登记，省得用户再手填一遍路径（跟 /api/repos/add 一个口径）
        let key = git::repo_root(&dest)
            .map(|t| t.to_string_lossy().to_string())
            .unwrap_or_else(|_| dest.to_string_lossy().to_string());
        Ok((v, key))
    })
    .await;
    match cloned {
        Ok((v, key)) => {
            {
                let mut list = st.registry.lock().unwrap_or_else(|e| e.into_inner());
                let norm = normalize_path_key(&key);
                if !list.iter().any(|r| normalize_path_key(r) == norm) {
                    list.push(key.clone());
                    list.sort();
                }
            }
            st.save();
            ok(v)
        }
        Err(e) => err("git-failed", e),
    }
}

/// `POST /api/repos/scan {root, maxRepos?}`
async fn api_repos_scan(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    // ⚠️ 默认限定范围；全盘扫描必须显式传 root（设计说明第 5 节）
    let root = body
        .get("root")
        .and_then(|v| v.as_str())
        .map(|s| PathBuf::from(s.trim()))
        .filter(|p| !p.as_os_str().is_empty());
    let Some(root) = root else {
        return err(
            "bad-args",
            "要 root（扫描起点）。全盘扫描是显式操作 —— 默认不扫，避免踩 node_modules 和系统目录。",
        );
    };
    if !root.is_absolute() {
        return err("bad-args", "root 要是绝对路径");
    }
    if !root.exists() {
        return err("not-found", format!("目录不存在：{}", root.display()));
    }
    for guard in [&st.data_root, &st.git_dir] {
        if crate::validate::path_within(&root, guard) {
            return err(
                "forbidden-path",
                format!("不能扫描 UC 自己的数据目录：{}", guard.display()),
            );
        }
    }
    let max = body
        .get("maxRepos")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(500);
    let out = match run_git_blocking(move || Ok::<Value, String>(repos::scan(&root, max))).await {
        Ok(v) => v,
        Err(e) => return err("git-failed", e),
    };

    // 扫到的**不自动登记** —— 用户可能扫到一堆不想管的库。
    // 返回列表让前端问用户要不要加。
    ok(out)
}

async fn api_graph(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo（已登记的仓库路径）");
    };
    let Some(path) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    // 默认 0 = 全量返回所有节点（不截断历史）；显式传 limit>0 时仍按上限截
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(0);
    let res = tokio::task::spawn_blocking(move || {
        let v = git::log_graph(&path, limit)?;
        let mut commits = v["commits"].as_array().cloned().unwrap_or_default();
        let mut branches = v["branches"].as_array().cloned().unwrap_or_default();
        // ⚠️ 远端状态：没查过远端（refs/remotes 为空）时一律 local，
        // 不标「仅本地」—— 那会暗示「远端没有」，而实际只是我们不知道。
        let has_remote = ops::augment_commit_states(&path, &mut commits);
        ops::augment_branches(&path, &mut branches);
        let r = repos::remotes(&path);
        if let Ok(tags) = ops::commit_tags(&path) {
            for commit in &mut commits {
                let names = commit["sha"].as_str().and_then(|sha| tags.get(sha));
                if let Some(names) = names {
                    commit["tags"] = json!(names);
                }
            }
        }
        Ok::<Value, String>(json!({
            "repo": path.to_string_lossy(),
            "commits": commits,
            "branches": branches,
            "origin": r["origin"],
            "originNormalized": r["originNormalized"],
            // 前端据此决定要不要显示「仅本地」图例
            "hasRemoteRefs": has_remote,
            "canCreateTag": true,
        }))
    })
    .await;
    match res {
        Ok(Ok(payload)) => ok(payload),
        Ok(Err(e)) => err("git-failed", e),
        Err(e) => err("git-failed", format!("读取提交图中断：{e}")),
    }
}

async fn api_create_tag(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    if let Err(response) = require_actor(&body) {
        return response;
    }
    let root = match resolve_body_repo(&st, &body) {
        Ok(path) => path,
        Err(response) => return response,
    };
    let name = body_str(&body, "name").to_string();
    let sha = body_str(&body, "sha").to_string();
    match run_repo_write(root, move |root| ops::create_tag(&root, &name, &sha)).await {
        Ok(result) => ok(result),
        Err(error) => map_op_err(error),
    }
}

async fn api_status(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo（已登记的仓库路径）");
    };
    let Some(path) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    let res = tokio::task::spawn_blocking(move || {
        let v = git::status(&path)?;
        Ok::<Value, String>(json!({ "repo": path.to_string_lossy(), "status": v }))
    })
    .await;
    match res {
        Ok(Ok(v)) => ok(v),
        Ok(Err(e)) => err("git-failed", e),
        Err(e) => err("git-failed", format!("读取工作区状态中断：{e}")),
    }
}

async fn api_show(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(sha) = q.get("sha") else {
        return err("bad-args", "要 sha");
    };
    let Some(path) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    // SHA 要像 SHA：避免把任意字符串塞进 git 参数
    if !sha.chars().all(|c| c.is_ascii_hexdigit()) || sha.len() < 4 || sha.len() > 40 {
        return err("bad-args", format!("sha 不是合法的提交号：{sha}"));
    }
    let max_bytes = q
        .get("maxBytes")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(512 * 1024);
    // 合并提交看哪一边（1 = 目标分支那边，2 = 带进来的那边）；不给就由后端按合并提交默认
    let parent = q.get("parent").and_then(|v| v.parse::<usize>().ok());
    let sha_owned = sha.to_string();
    match tokio::task::spawn_blocking(move || git::show(&path, &sha_owned, max_bytes, parent)).await {
        Ok(Ok(v)) => ok(v),
        Ok(Err(e)) => err("git-failed", e),
        Err(e) => err("git-failed", format!("读取提交详情中断：{e}")),
    }
}

/// 给 MCP / 测试用：不走 HTTP 直接调。
pub fn layout_from_env() -> (LocalLayout, PathBuf) {
    let layout = LocalLayout::from_env();
    let git_dir = layout.data_root.join("git");
    (layout, git_dir)
}

// ================================================================ 写接口的公共部分

/// 写接口的公共前置：从 body 取 repo → 过登记表。
///
/// 分开写是因为**每个写接口都必须过这一关**；散在十个 handler 里迟早漏一个，
/// 漏一个就是「任意路径可写」。
fn resolve_body_repo(st: &GitState, body: &Value) -> Result<PathBuf, Response> {
    let Some(repo) = body.get("repo").and_then(|v| v.as_str()) else {
        return Err(err("bad-args", "要 repo（已登记的仓库路径）"));
    };
    resolve_registered(st, repo.trim())
        .ok_or_else(|| err("not-registered", format!("这个仓库没登记过：{repo}")))
}

fn body_str<'a>(body: &'a Value, key: &str) -> &'a str {
    body.get(key).and_then(|v| v.as_str()).unwrap_or("")
}

/// 写操作的身份：谁在 UC 里干的这件事。
///
/// ⚠️ 老大 2026-12-09 定案：**UC 里提交必须带署名，没成员卡就提交不了**
/// —— 跟记忆库那条 `x-mem3-agent` 身份头一个口径（不带直接 `no-identity`）。
/// 署名只存 UC 本地，Git 本身的 author 和 GitHub 上显示的仍是用户自己的账号。
///
/// 「操作者未知」**只留给走 UC 外面跑的 git** —— 那些操作我们无从知道是谁，
/// 不拿 GitHub 署名硬猜。UC 内部发起的写操作不允许落到这一档。
pub struct Actor {
    pub id: String,
    pub name: String,
}

/// 从请求体取身份；缺 `agentId` 或 `agentName` 就拒。
///
/// ⚠️ 两个都要：光有 id 没有名字快照，成员卡删了/改名后历史记录会变空；
/// 光有名字没有 id 就没法跟成员卡对上。空串也算缺（前端传 `""` 同样拒）。
pub fn require_actor(body: &Value) -> Result<Actor, Response> {
    let id = body_str(body, "agentId").trim().to_string();
    let name = body_str(body, "agentName").trim().to_string();
    if id.is_empty() || name.is_empty() {
        return Err(err(
            "no-identity",
            "UC 里提交/推送要带成员身份（agentId + agentName）—— 没成员卡就提交不了。\
             署名只记在 UC 本地，不会改 Git 和 GitHub 上的署名。",
        ));
    }
    Ok(Actor { id, name })
}

/// 归因文件路径（跟 `repos.json` 同目录）。
/// 归因目录（每库一份 JSON 放在它下面的 `attribution/` 里，见 #4695）。
fn attr_dir(st: &GitState) -> PathBuf {
    st.git_dir.clone()
}

/// 把 ops 层的错误翻成错误码。
///
/// `ops` 用 `\x1f` 前缀标记需要特殊错误码的失败（`dirty-worktree`），
/// 其余一律 `git-failed` —— 认不出来就老实说 git 失败了，不硬套分类。
fn map_op_err(e: String) -> Response {
    if let Some((code, msg)) = e.split_once('\u{1f}') {
        return err(code, msg.to_string());
    }
    let low = e.to_lowercase();
    if low.contains("不合法") || low.contains("不是合法的提交号") || low.contains("不能为空")
        || low.contains("至少要勾一个") || low.contains("路径") || low.contains("要 paths")
        || low.contains("worktree 路径必须是绝对路径")
    {
        return err("bad-args", e);
    }
    err("git-failed", e)
}

// ================================================================ 只读增强

/// `GET /api/diff?repo=&path=` —— 某文件的工作区改动。
///
/// 给画布上「未提交虚化节点」双击打开用：那里没有提交号可 `show`，
/// 只有一份还没进版本库的改动。
async fn api_diff(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(path) = q.get("path") else {
        return err("bad-args", "要 path（仓库内的相对路径）");
    };
    let Some(root) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    let max_bytes = q
        .get("maxBytes")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(512 * 1024);
    let staged_only = q
        .get("stagedOnly")
        .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
        .unwrap_or(false);
    let path = path.to_string();
    match run_git_blocking(move || ops::worktree_diff(&root, &path, max_bytes, staged_only)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `GET /api/file?repo=&path=&maxBytes=` —— 读工作区文件全文（**只读**）。
///
/// 给冲突「自己改」用：按原文件范围替换、保留未冲突行，必须拿到完整底稿。
/// ⚠️ 跟 `/api/diff` 一样要过登记表闸门 —— 否则就是任意文件读取。
async fn api_file(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(path) = q.get("path") else {
        return err("bad-args", "要 path（仓库内的相对路径）");
    };
    let Some(root) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    let max_bytes = q
        .get("maxBytes")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(2 * 1024 * 1024)
        .min(10 * 1024 * 1024);
    let path = path.to_string();
    match run_git_blocking(move || ops::read_working_file(&root, &path, max_bytes)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `GET /api/attribution?repo=` —— 该仓库的归因记录。
///
/// 返回两种视图：
///   · `records`：原始记录（谁提交/谁推送/何时/哪些 SHA），前端画时间线用
///   · `bySha`：按提交号索引，画布上每个节点直接查
async fn api_attribution(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(root) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    let key = repo.trim();
    let (records, skipped) = attribution::read_for_repo_merged(&st.git_dir, key);
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(5000);
    let by_sha = attribution::by_sha(&records, limit);
    ok(json!({
        "repo": root.to_string_lossy(),
        "records": records,
        "bySha": by_sha,
        // 坏行数如实报：丢了记录就要让人看见，不能静默
        "skippedLines": skipped,
        "unknownOperator": attribution::UNKNOWN_OPERATOR,
    }))
}

// ================================================================ 提交

/// `POST /api/commit {repo, paths:[...], message, agentId, agentName}`
///
/// ⚠️ 只提交 `paths` 里勾选的文件，**不默认全选**；每个 path 都要在仓库内。
async fn api_commit(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    // ⚠️ 身份校验放最前面：没成员卡就提交不了（老大 2026-12-09 定案）
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let message = body_str(&body, "message").to_string();
    let Some(paths_val) = body.get("paths").and_then(|v| v.as_array()) else {
        return err("bad-args", "要 paths（数组，至少勾一个文件）—— 不默认全选");
    };
    let paths: Vec<String> = paths_val
        .iter()
        .filter_map(|v| v.as_str())
        .map(|s| s.to_string())
        .collect();
    if paths.is_empty() {
        return err("bad-args", "paths 是空的 —— 不默认全选，至少要勾一个文件");
    }
    let staged_only = body
        .get("stagedOnly")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let snapshot = body.get("snapshot").and_then(|s| s.as_object()).map(|obj| {
        let branch = obj
            .get("branch")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let head = obj
            .get("head")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let entries = obj
            .get("entries")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| {
                        let o = item.as_object()?;
                        Some(ops::StagedEntryExpectation {
                            path: o.get("path")?.as_str()?.to_string(),
                            status: o.get("status").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            old_path: o.get("oldPath").and_then(|v| v.as_str()).map(|s| s.to_string()),
                            mode: o.get("mode").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                            blob: o.get("blob").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        ops::StagedCommitSnapshot {
            branch,
            head,
            entries,
        }
    });
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| {
        if staged_only {
            ops::commit_staged_paths_checked(
                &root,
                &paths,
                &message,
                &actor.id,
                &actor.name,
                &attr,
                snapshot.as_ref(),
            )
        } else {
            ops::commit_paths(&root, &paths, &message, &actor.id, &actor.name, &attr)
        }
    })
    .await
    {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

// ================================================================ 分支

/// `POST /api/branch/create {repo, fromSha, name, checkout, agentId, agentName}`
async fn api_branch_create(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let from_sha = body_str(&body, "fromSha").to_string();
    let name = body_str(&body, "name").to_string();
    if from_sha.is_empty() {
        return err("bad-args", "要 fromSha（从哪个提交建分支）");
    }
    if name.trim().is_empty() {
        return err("bad-args", "要 name（新分支名）");
    }
    let checkout = body.get("checkout").and_then(|v| v.as_bool()).unwrap_or(false);
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| {
        ops::branch_create(&root, &from_sha, &name, checkout, &actor.id, &actor.name, &attr)
    })
    .await
    {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/branch/checkout {repo, name, agentId, agentName}`
///
/// ⚠️ 有未提交改动挡住切换时返回 `code:"dirty-worktree"`，**不替用户丢改动**。
async fn api_branch_checkout(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let name = body_str(&body, "name").to_string();
    if name.trim().is_empty() {
        return err("bad-args", "要 name（分支名）");
    }
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| ops::branch_checkout(&root, &name, &actor.id, &actor.name, &attr))
        .await
    {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

// ================================================================ 合并

/// `POST /api/merge/preview {repo, source, target}` —— 只读，不执行合并。
async fn api_merge_preview(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let source = body_str(&body, "source").to_string();
    let target = body_str(&body, "target").to_string();
    if source.trim().is_empty() || target.trim().is_empty() {
        return err("bad-args", "要 source 和 target（分支名）");
    }
    match run_git_blocking(move || ops::merge_preview(&root, &source, &target)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/merge {repo, source, target, agentId, agentName}`
///
/// `target` 是接收方（会被更新），`source` 不动。保留 Git 默认行为：
/// 能快进就只挪 target 标签，**不硬造 merge commit**。
async fn api_merge(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let source = body_str(&body, "source").to_string();
    let target = body_str(&body, "target").to_string();
    if source.trim().is_empty() || target.trim().is_empty() {
        return err("bad-args", "要 source 和 target（分支名）");
    }
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| {
        ops::merge(&root, &source, &target, &actor.id, &actor.name, &attr)
    })
    .await
    {
        Ok(ops::MergeOutcome::Done(v)) => ok(v),
        Ok(ops::MergeOutcome::Conflict(v)) => {
            // ⚠️ 冲突时**没有回滚**：工作区留着冲突标记，等 resolve / abort
            let mut out = v;
            if let Some(o) = out.as_object_mut() {
                o.insert("ok".to_string(), json!(false));
                o.insert("code".to_string(), json!("merge-conflict"));
                o.insert("error".to_string(), json!("合并有冲突，逐个文件解，或调 /api/merge/abort 放弃"));
            }
            Json(out).into_response()
        }
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/merge/resolve {repo, file, choice:"ours"|"theirs"|"manual", content?}`
///
/// ⚠️ **不默认整份文件全选** ours 或 theirs —— `choice` 必须显式给。
async fn api_merge_resolve(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let file = body_str(&body, "file").to_string();
    if file.trim().is_empty() {
        return err("bad-args", "要 file（冲突文件，仓库内相对路径）");
    }
    let choice = body_str(&body, "choice").to_string();
    if choice.trim().is_empty() {
        return err("bad-args", "要 choice：ours / theirs / manual —— 不默认全选一边");
    }
    let content = body.get("content").and_then(|v| v.as_str()).map(|s| s.to_string());
    match run_repo_write(root, move |root| {
        ops::merge_resolve(&root, &file, choice.trim(), content.as_deref())
    })
    .await
    {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/discard {repo, paths:[...], confirm:true}` —— 按文件丢弃未提交改动。
async fn api_discard(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    if let Err(r) = require_confirm(&body) {
        return r;
    }
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let paths: Vec<String> = body
        .get("paths")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    match run_repo_write(root, move |root| ops::discard_paths(&root, &paths)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/stash/push {repo, message?}` —— 临时搁置当前工作区改动。
async fn api_stash_push(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let message = body.get("message").and_then(|v| v.as_str()).map(|s| s.to_string());
    match run_repo_write(root, move |root| ops::stash_push(&root, message.as_deref())).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/stash/pop {repo, stashRef?}` —— 恢复临时搁置改动。
async fn api_stash_pop(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let stash_ref = body.get("stashRef").and_then(|v| v.as_str()).map(|s| s.to_string());
    match run_repo_write(root, move |root| ops::stash_pop(&root, stash_ref.as_deref())).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/rollback {repo, sha, mode:"revert"|"reset", confirm:true, agentId, agentName}`
async fn api_rollback(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    if let Err(r) = require_confirm(&body) {
        return r;
    }
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let sha = body_str(&body, "sha").trim().to_string();
    let mode = body_str(&body, "mode").trim().to_string();
    if sha.is_empty() || mode.is_empty() {
        return err("bad-args", "要 sha 和 mode（revert 或 reset）");
    }
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| {
        ops::rollback_to_commit(&root, &sha, &mode, &actor.id, &actor.name, &attr)
    })
    .await
    {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/cherry-pick {repo, targetSha, commitSha, agentId, agentName}`
///
/// 只复制**选中的那一个提交**（真 `git cherry-pick`，不是合并整条分支，定案 #4752）。
/// 以 targetSha 为起点另建本地分支再 pick，原分支不动；冲突回 merge-conflict 并停在 cherry-pick 中。
async fn api_cherry_pick(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let target = body_str(&body, "targetSha").trim().to_string();
    let commit = body_str(&body, "commitSha").trim().to_string();
    if target.is_empty() || commit.is_empty() {
        return err("bad-args", "要 targetSha（复制到哪个提交上）和 commitSha（复制哪一个）");
    }
    let branch = body
        .get("targetBranch")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string());
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| {
        ops::cherry_pick(&root, &target, &commit, &actor.id, &actor.name, &attr, branch.as_deref())
    })
    .await
    {
        Ok(ops::MergeOutcome::Done(v)) => ok(v),
        Ok(ops::MergeOutcome::Conflict(v)) => {
            let mut out = v;
            if let Some(o) = out.as_object_mut() {
                o.insert("ok".to_string(), json!(false));
                o.insert("code".to_string(), json!("merge-conflict"));
                o.insert("error".to_string(), json!("复制改动有冲突，逐个文件解，或取消"));
            }
            Json(out).into_response()
        }
        Err(e) => map_op_err(e),
    }
}
/// `GET /api/diff-between?repo=&from=&to=` —— 两个提交之间的差异（只读）。
async fn api_diff_between(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(root) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    let from = q_str(&q, "from");
    let to = q_str(&q, "to");
    if from.is_empty() || to.is_empty() {
        return err("bad-args", "要 from 和 to（提交号或分支名）");
    }
    let max_bytes = q
        .get("maxBytes")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(512 * 1024);
    let from = from.to_string();
    let to = to.to_string();
    match run_git_blocking(move || ops::diff_between(&root, &from, &to, max_bytes)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}
/// `GET /api/branch/status?repo=&branch=` —— **某条分支自己**的同步状态（只读）。
///
/// ⚠️ 定案 #4767①：同步面板不能拿页面当前分支的 status 冒充所选分支的 ——
/// 那会让「其实可推的分支被误禁用」，也会按错误基线算笔数。
async fn api_branch_status(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(root) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    let branch = q_str(&q, "branch").to_string();
    match run_git_blocking(move || ops::branch_status(&root, &branch)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `GET /api/branch/upstream?repo=&branch=` —— 某条分支的上游（没有就是 null）。
async fn api_branch_upstream(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(root) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    let branch = q_str(&q, "branch").to_string();
    let branch_for_task = branch.clone();
    match run_git_blocking(move || Ok(ops::branch_upstream(&root, &branch_for_task))).await {
        Ok(upstream) => ok(json!({ "branch": branch, "upstream": upstream })),
        Err(e) => map_op_err(e),
    }
}

// ================================================================ Worktree（Office v2）

/// `GET /api/worktree/list?repo=` —— 列出仓库全部 worktree（只读）。
async fn api_worktree_list(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(root) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    match run_git_blocking(move || ops::worktree_list(&root)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/worktree/add {repo, path, branch, fromSha?, confirm, agentId, agentName}`
///
/// 新建一个 worktree（`git worktree add -b <branch> <path> <base>`）。
/// 需要成员身份与二次确认；7 条安全校验在 `ops::worktree_add`。
async fn api_worktree_add(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if let Err(r) = require_confirm(&body) {
        return r;
    }
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let path_raw = body_str(&body, "path").trim().to_string();
    let branch = body_str(&body, "branch").trim().to_string();
    if path_raw.is_empty() || branch.is_empty() {
        return err("bad-args", "要 path（绝对路径）和 branch（新分支名）");
    }
    let from_sha = match body.get("fromSha") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() { None } else { Some(t.to_string()) }
        }
        Some(_) => return err("bad-args", "fromSha 必须是字符串"),
    };
    let attr = attr_dir(&st);
    let data_root = st.data_root.clone();
    let git_dir = st.git_dir.clone();
    match run_repo_write(root, move |root| {
        ops::worktree_add(
            &root,
            Path::new(&path_raw),
            &branch,
            from_sha.as_deref(),
            &[&data_root, &git_dir],
            &actor.id,
            &actor.name,
            &attr,
        )
    })
    .await
    {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/worktree/remove {repo, path, confirm, force?, agentId, agentName}`
///
/// 移除一个 worktree（不删分支、不动主工作树）。dirty 默认拒；只有显式 `force:true` 才强删。
async fn api_worktree_remove(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    if let Err(r) = require_confirm(&body) {
        return r;
    }
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let path_raw = body_str(&body, "path").trim().to_string();
    if path_raw.is_empty() {
        return err("bad-args", "要 path（要移除的 worktree 路径）");
    }
    let force = match body.get("force") {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(_) => return err("bad-args", "force 必须是布尔值"),
    };
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| {
        ops::worktree_remove(&root, Path::new(&path_raw), force, &actor.id, &actor.name, &attr)
    })
    .await
    {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}
/// `POST /api/merge/into-commit {repo, targetSha, source, agentId, agentName}`
///
/// 历史中间点合并（定案 #4750）：以 targetSha 为起点**另建一条新的本地分支**再合并。
/// 原分支与其后续提交不动；冲突时返回 merge-conflict 并留 MERGING，
/// 取消合并（/api/merge/abort）会删掉这条临时分支、切回原分支。
async fn api_merge_into_commit(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let target = body_str(&body, "targetSha").trim().to_string();
    let source = body_str(&body, "source").trim().to_string();
    if target.is_empty() || source.is_empty() {
        return err("bad-args", "要 targetSha（当作起点的历史提交）和 source（要合进来的分支）");
    }
    // 多条分支同指这个提交时必须指定一条（#4777③），空着就让 ops 报 ambiguous-target
    let target_branch = {
        let b = body_str(&body, "targetBranch").trim().to_string();
        if b.is_empty() { None } else { Some(b) }
    };
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| {
        ops::merge_into_commit(
            &root,
            &target,
            &source,
            &actor.id,
            &actor.name,
            &attr,
            target_branch.as_deref(),
        )
    })
    .await
    {
        Ok(ops::MergeOutcome::Done(v)) => ok(v),
        Ok(ops::MergeOutcome::Conflict(v)) => {
            let mut out = v;
            if let Some(o) = out.as_object_mut() {
                o.insert("ok".to_string(), json!(false));
                o.insert("code".to_string(), json!("merge-conflict"));
                o.insert("error".to_string(), json!("合并有冲突，逐个文件解，或取消合并"));
            }
            Json(out).into_response()
        }
        Err(e) => map_op_err(e),
    }
}

/// `GET /api/merge/state?repo=` —— 还在合并中吗、哪些文件没解、源和目标分别是哪条分支。
///
/// 给前端「关掉弹窗后重进页面能恢复合并态」用：关窗不等于放弃合并，
/// 但也不能让用户以为一切正常（仓库其实还停在 MERGING）。
async fn api_merge_state(
    State(st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let Some(repo) = q.get("repo") else {
        return err("bad-args", "要 repo");
    };
    let Some(root) = resolve_registered(&st, repo) else {
        return err("not-registered", format!("这个仓库没登记过：{repo}"));
    };
    ok(json!({ "repo": root.to_string_lossy(), "state": ops::merge_state(&root) }))
}

/// `POST /api/merge/abort {repo}` —— 取消合并，工作区回到合并前。
async fn api_merge_abort(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    // 用带「临时分支感知」的版本：中间点合并的临时分支要在这里删掉并切回原分支
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| ops::merge_abort_full(&root, &attr)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/merge/finish {repo, agentId, agentName}` —— 冲突全解完后真正完成合并。
///
/// ⚠️ 2026-12-09 补：没有这一步，仓库会一直停在 MERGING —— 逐文件 resolve 只是暂存。
async fn api_merge_finish(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| ops::merge_finish(&root, &actor.id, &actor.name, &attr)).await {
        Ok(v) => ok(v),
        Err(e) => map_op_err(e),
    }
}

// ================================================================ 远端

/// `POST /api/fetch {repo, remote?}` —— 只更新远端引用，不碰工作区。
async fn api_fetch(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let remote = {
        let r = body_str(&body, "remote");
        if r.trim().is_empty() {
            "origin".to_string()
        } else {
            r.trim().to_string()
        }
    };
    match run_repo_write(root, move |root| ops::fetch(&root, &remote)).await {
        Ok(v) => ok(v),
        Err(e) => err("git-failed", e),
    }
}

/// `POST /api/pull {repo, remote?, agentId, agentName}`
///
/// ⚠️ 分叉时返回 `code:"diverged"` + 两侧信息，**不偷偷改历史**（不 merge、不 rebase、不 reset）。
async fn api_pull(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let remote = {
        let r = body_str(&body, "remote");
        if r.trim().is_empty() {
            "origin".to_string()
        } else {
            r.trim().to_string()
        }
    };
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| ops::pull(&root, &remote, &actor.id, &actor.name, &attr)).await {
        Ok(ops::PullOutcome::Done(v)) => ok(v),
        Ok(ops::PullOutcome::NoUpstream(v)) => ok(v),
        Ok(ops::PullOutcome::Diverged(v)) => {
            let mut out = v;
            if let Some(o) = out.as_object_mut() {
                o.insert("ok".to_string(), json!(false));
                o.insert("code".to_string(), json!("diverged"));
                o.insert(
                    "error".to_string(),
                    json!("本地和远端分叉了，不替你改历史：先决定合并还是变基"),
                );
            }
            Json(out).into_response()
        }
        Err(e) => map_op_err(e),
    }
}

/// `POST /api/push {repo, remote?, branch?, agentId, agentName, confirm:true}`
///
/// ⚠️ 三条硬规矩（#4720）：
///   1. **写操作要二次确认** —— 缺 `confirm:true` 直接拒；
///   2. **未登录不许推** —— 远端凭据走 gh，没登录就没有票；
///   3. **只推已提交的内容** —— `git push` 推的是提交，工作区未提交的改动不会被带走；
///      响应里如实带 `uncommitted`，让前端说清「未提交的没推上去」。
///
/// 被拒（远端有新提交）就说明原因，**不自动强推**。
async fn api_push(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    // ⚠️ 闸门顺序不能乱（routes_check 实测钉死的）：未登记仓库 → 缺身份 → 预览(dryRun) → 二次确认 → 登录。
    // 登记表是访问控制，必须排最前：谁能碰哪个路径还没定之前，别的检查都不该先跑。
    let root = match resolve_body_repo(&st, &body) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let actor = match require_actor(&body) {
        Ok(a) => a,
        Err(r) => return r,
    };
    // 预览：只算「要推什么」，**不发任何写请求**（定案 #4759 的两段式第一步）
    if body.get("dryRun").and_then(|v| v.as_bool()).unwrap_or(false) {
        // ⚠️ 远端不填就交给 ops 按「这条分支自己的上游」推（#4767①），别在这里写死 origin
        let remote = body_str(&body, "remote").trim().to_string();
        let branch = body
            .get("branch")
            .and_then(|v| v.as_str())
            .filter(|s| !s.trim().is_empty())
            .map(|s| s.to_string());
        return match run_git_blocking(move || {
            ops::push_preview(&root, &remote, branch.as_deref())
        })
        .await
        {
            Ok(v) => ok(v),
            Err(e) => map_op_err(e),
        };
    }
    // 二次确认：预览之外的真推必须带 confirm:true（定案 #4759）
    if let Err(r) = require_confirm(&body) {
        return r;
    }
    // ⚠️ #4777①：先把「预览基线」验完，**再**去看 gh 登录态 ——
    //    没有基线（或基线过期）的请求不该走到鉴权和写远端那一步。
    //    远端与分支先解出来（空值交给 ops 按上游/当前分支推）。
    let remote = body_str(&body, "remote").trim().to_string();
    let branch = body
        .get("branch")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.to_string());
    let expect = ops::PushExpectation {
        head: body_str(&body, "expectHead").trim().to_string(),
        branch: body_str(&body, "expectBranch").trim().to_string(),
        remote: body_str(&body, "expectRemote").trim().to_string(),
        target_branch: body_str(&body, "expectTarget").trim().to_string(),
    };
    {
        let root = root.clone();
        let remote = remote.clone();
        let branch = branch.clone();
        let expect = expect.clone();
        if let Err(msg) = run_git_blocking(move || {
            ops::check_push_expectation(&root, &remote, branch.as_deref(), &expect)
        })
        .await
        {
            return map_op_err(msg);
        }
    }
    // 未登录就没有凭据：先拦下来，别让 git 卡在认证上。
    match run_gh_blocking(gh::auth_status).await {
        Ok(v) if v.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false) => {}
        Ok(_) => {
            return err(
                "gh-not-logged-in",
                "还没登录 GitHub，推送要凭据。先登录再推。",
            )
        }
        Err(e) => return gh_err(e),
    }
    // 工作区有没有未提交改动：只是如实告知，不阻塞（推的是已提交内容）。
    let uncommitted = {
        let root = root.clone();
        run_git_blocking(move || Ok::<bool, String>(ops::is_dirty(&root).unwrap_or(false)))
            .await
            .unwrap_or(false)
    };
    let attr = attr_dir(&st);
    match run_repo_write(root, move |root| {
        ops::push(&root, &remote, branch.as_deref(), &actor.id, &actor.name, &attr, &expect)
    })
    .await
    {
        Ok(ops::PushOutcome::Done(v)) => {
            let mut out = v;
            if let Some(o) = out.as_object_mut() {
                o.insert("uncommitted".to_string(), json!(uncommitted));
            }
            ok(out)
        }
        Ok(ops::PushOutcome::Rejected(v)) => {
            let mut out = v;
            if let Some(o) = out.as_object_mut() {
                o.insert("ok".to_string(), json!(false));
                o.insert("code".to_string(), json!("push-rejected"));
                o.insert("error".to_string(), json!("远端拒绝了推送（有新提交）。不自动强推。"));
                o.insert("uncommitted".to_string(), json!(uncommitted));
            }
            Json(out).into_response()
        }
        Err(e) => map_op_err(e),
    }
}

// ================================================================ GitHub

/// gh 的失败翻成错误码：前端按 `code` 分支（未登录去引导、断网隐藏远端层、无权限不显示）。
fn gh_err(e: gh::GhError) -> Response {
    err(e.code(), e.message())
}

/// 写操作的二次确认闸门：缺 `confirm:true` 就拒。
///
/// ⚠️ 前端必须弹确认框；后端也拦一道，免得前端漏掉就直接写出去。
fn require_confirm(body: &Value) -> Result<(), Response> {
    if body.get("confirm").and_then(|v| v.as_bool()).unwrap_or(false) {
        Ok(())
    } else {
        Err(err(
            "need-confirm",
            "这是写操作，要先二次确认（confirm:true）。",
        ))
    }
}

/// 在独立阻塞线程池执行 `gh` / 远端探测，避免阻塞 Axum/Tokio 异步工作线程导致并发读取或 `/health` 探活卡顿。
async fn run_gh_blocking<F>(f: F) -> Result<Value, gh::GhError>
where
    F: FnOnce() -> Result<Value, gh::GhError> + Send + 'static,
{
    match tokio::task::spawn_blocking(f).await {
        Ok(res) => res,
        Err(e) => Err(gh::GhError::Failed(format!("后台执行中断：{e}"))),
    }
}

fn q_str<'a>(q: &'a std::collections::HashMap<String, String>, k: &str) -> &'a str {
    q.get(k).map(|s| s.as_str()).unwrap_or("")
}

fn q_u32(q: &std::collections::HashMap<String, String>, k: &str, default: u32) -> u32 {
    q.get(k).and_then(|v| v.trim().parse::<u32>().ok()).unwrap_or(default)
}

fn q_u64(q: &std::collections::HashMap<String, String>, k: &str) -> u64 {
    q.get(k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0)
}

/// `GET /api/github/status` —— gh 装没装、联网没、登录没。
///
/// 远端层要不要显示 = `loggedIn && online`（#4690）。
/// 断网**不退出账号**：`loggedIn` 读的是本机 gh 配置，断网照样读得到。
async fn api_github_status(State(_st): State<GitState>) -> Response {
    let res = tokio::task::spawn_blocking(|| {
        let version = match gh::run(&["--version".to_string()]) {
            Ok(v) => v.lines().next().unwrap_or("").to_string(),
            Err(e) => {
                return json!({
                    "ghInstalled": false,
                    "ghVersion": "",
                    "online": false,
                    "loggedIn": false,
                    "login": "",
                    "scopes": "",
                    "gitProtocol": "",
                    "reason": e.message(),
                });
            }
        };
        let auth = gh::auth_status().unwrap_or_else(|_| {
            json!({ "loggedIn": false, "login": "", "scopes": "", "gitProtocol": "" })
        });
        let logged_in = auth.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false);
        let online = gh::probe_online(logged_in);
        json!({
            "ghInstalled": true,
            "ghVersion": version,
            "online": online,
            "loggedIn": logged_in,
            "login": auth.get("login").and_then(|v| v.as_str()).unwrap_or(""),
            "scopes": auth.get("scopes").and_then(|v| v.as_str()).unwrap_or(""),
            "gitProtocol": auth.get("gitProtocol").and_then(|v| v.as_str()).unwrap_or(""),
            // ⚠️ 令牌一律不外带：前端和署名都不需要凭据。
        })
    })
    .await;
    match res {
        Ok(v) => ok(v),
        Err(e) => err("gh-failed", format!("检测 GitHub 状态中断：{e}")),
    }
}

/// `POST /api/github/login/start` —— 发起 GitHub 登录（设备码流程）。
///
/// 返回一次性码和授权 URL；前端显示码、打开浏览器，然后轮询 `/api/github/login/status`。
///
/// ⚠️ 已知副作用：gh 会把一次性码复制到用户剪贴板（`--clipboard=false` 实测会让登录直接失败）。
async fn api_github_login_start(State(st): State<GitState>) -> Response {
    match gh::login_start(&st.login_slot, &st.login_child) {
        Ok(v) => ok(v),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/login/status` —— 登录会话现状。
async fn api_github_login_status(State(st): State<GitState>) -> Response {
    ok(gh::login_status(&st.login_slot))
}

/// `POST /api/github/login/cancel` —— 取消登录（杀掉 gh 进程）。
async fn api_github_login_cancel(State(st): State<GitState>) -> Response {
    ok(gh::login_cancel(&st.login_slot, &st.login_child))
}

/// `POST /api/github/logout` —— 退出本机 GitHub CLI 登录态。
async fn api_github_logout(State(st): State<GitState>) -> Response {
    let _ = gh::login_cancel(&st.login_slot, &st.login_child);
    match run_gh_blocking(gh::auth_logout).await {
        Ok(v) => ok(v),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/links` —— 本地仓库 ↔ 远端仓库的关联。
///
/// 按 remote URL 归一化认成同一库（不按路径）。只读 `git remote -v`，不联网。
async fn api_github_links(State(st): State<GitState>) -> Response {
    let list = st.registry.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let res = tokio::task::spawn_blocking(move || {
        let mut out: Vec<Value> = Vec::new();
        for p in list {
            let root = PathBuf::from(&p);
            if !root.exists() {
                continue;
            }
            out.push(json!({
                "repo": p,
                "remotes": gh::repo_remotes(&root),
            }));
        }
        out
    })
    .await;
    match res {
        Ok(out) => ok(json!({ "links": out })),
        Err(e) => err("git-failed", format!("读取远端关联中断：{e}")),
    }
}

/// `GET /api/github/repos?limit=` —— 本人账号下能看到的仓库。
async fn api_github_repos(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let limit = q_u32(&q, "limit", 50);
    match run_gh_blocking(move || gh::repo_list(limit)).await {
        Ok(v) => ok(json!({ "repos": v })),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/search?q=&limit=` —— GitHub 风格仓库搜索。
async fn api_github_search(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let query = q_str(&q, "q").to_string();
    let limit = q_u32(&q, "limit", 20);
    match run_gh_blocking(move || gh::search_repos(&query, limit)).await {
        Ok(v) => ok(json!({ "results": v })),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/repo?owner=&name=` —— 仓库详情（外部仓库也用它）。
async fn api_github_repo(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    match run_gh_blocking(move || gh::repo_view(&owner, &name)).await {
        Ok(mut value) => {
            if let Some(repo) = value.as_object_mut() {
                repo.insert("releaseSupported".into(), json!(true));
            }
            ok(json!({ "repo": value }))
        }
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/repo/graph?owner=&name=&limit=` —— 远端提交图（不克隆，默认 limit=0 分页拉全量）。
async fn api_github_repo_graph(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    let limit = q_u32(&q, "limit", 0);
    match run_gh_blocking(move || gh::repo_graph(&owner, &name, limit)).await {
        Ok(v) => ok(v),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/repo/commit?owner=&name=&sha=` —— 远端单笔提交详情与文件级红绿 Diff。
async fn api_github_repo_commit(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    let sha = q_str(&q, "sha").to_string();
    match run_gh_blocking(move || gh::repo_commit(&owner, &name, &sha)).await {
        Ok(v) => ok(json!({ "commit": v })),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/repo/prs?owner=&name=&state=&limit=` —— PR 列表。
///
/// 同仓分支还是 Fork 看 `isCrossRepository` + `headRepository.nameWithOwner`；
/// 源和目标是 `headRefName` / `baseRefName`。
async fn api_github_prs(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    let state = q_str(&q, "state").to_string();
    let limit = q_u32(&q, "limit", 30);
    match run_gh_blocking(move || gh::pr_list(&owner, &name, &state, limit)).await {
        Ok(v) => ok(json!({ "prs": v })),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/repo/pr?owner=&name=&number=` —— 单个 PR。
async fn api_github_pr(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    let number = q_u64(&q, "number");
    match run_gh_blocking(move || gh::pr_view(&owner, &name, number)).await {
        Ok(v) => ok(json!({ "pr": v })),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/repo/issues?owner=&name=&state=&limit=` —— Issue 列表。
async fn api_github_issues(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    let state = q_str(&q, "state").to_string();
    let limit = q_u32(&q, "limit", 30);
    match run_gh_blocking(move || gh::issue_list(&owner, &name, &state, limit)).await {
        Ok(v) => ok(json!({ "issues": v })),
        Err(e) => gh_err(e),
    }
}

/// `GET /api/github/repo/issue?owner=&name=&number=` —— 单个 Issue。
async fn api_github_issue(
    State(_st): State<GitState>,
    Query(q): Query<std::collections::HashMap<String, String>>,
) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    let number = q_u64(&q, "number");
    match run_gh_blocking(move || gh::issue_view(&owner, &name, number)).await {
        Ok(v) => ok(json!({ "issue": v })),
        Err(e) => gh_err(e),
    }
}

async fn api_github_release_tags(Query(q): Query<std::collections::HashMap<String, String>>) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    match run_gh_blocking(move || gh::release_tags(&owner, &name)).await {
        Ok(value) => ok(value),
        Err(error) => gh_err(error),
    }
}

async fn api_github_release_view(Query(q): Query<std::collections::HashMap<String, String>>) -> Response {
    let owner = q_str(&q, "owner").to_string();
    let name = q_str(&q, "name").to_string();
    let tag = q_str(&q, "tag").to_string();
    match run_gh_blocking(move || gh::release_view(&owner, &name, &tag)).await {
        Ok(value) => ok(value),
        Err(error) => gh_err(error),
    }
}

/// `POST /api/github/repo/release` —— 真的建一个 Release（发布是写远端，要 `confirm:true`）。
///
/// 中间件已对所有 Git 业务请求校验凭条；发布前再查凭条是否仍存在，
/// 防止凭条在进入 handler 后失效还发出对外发布命令。
async fn api_github_release_create(State(st): State<GitState>, Json(body): Json<Value>) -> Response {
    if read_internal_token(&st.data_root).trim().is_empty() {
        return err(
            "release-needs-internal-token",
            "发布 Release 需要本机 UC 的内部凭条，但没读到 control/internal.token。\
             这是对外发布动作，凭条缺失时一律拒绝。请先启动一次控制面让它生成凭条。",
        );
    }
    if let Err(response) = require_confirm(&body) {
        return response;
    }
    let Ok(request) = serde_json::from_value::<gh::ReleaseRequest>(body) else {
        return err("bad-args", "发布预览缺少仓库、标签、账号或附件信息");
    };
    match tokio::task::spawn_blocking(move || gh::release_create(&request)).await {
        Ok(Ok(value)) => ok(value),
        Ok(Err(error)) => gh_err(error),
        Err(_) => err("gh-failed", "发布结果未知，请检查 GitHub 发布列表"),
    }
}

/// `POST /api/github/repo/star {owner, name, on, confirm:true}` —— Star / 取消 Star。
async fn api_github_star(State(_st): State<GitState>, Json(body): Json<Value>) -> Response {
    if let Err(r) = require_confirm(&body) {
        return r;
    }
    let owner = body_str(&body, "owner").trim().to_string();
    let name = body_str(&body, "name").trim().to_string();
    let on = body.get("on").and_then(|v| v.as_bool()).unwrap_or(false);
    match run_gh_blocking(move || gh::set_star(&owner, &name, on)).await {
        Ok(v) => ok(v),
        Err(e) => gh_err(e),
    }
}

/// `POST /api/github/repo/fork {owner, name, confirm:true}` —— Fork 到本人账号。
///
/// 不自动克隆、不加 remote；Fork 完前端回到本人画布刷新。
async fn api_github_fork(State(_st): State<GitState>, Json(body): Json<Value>) -> Response {
    if let Err(r) = require_confirm(&body) {
        return r;
    }
    let owner = body_str(&body, "owner").trim().to_string();
    let name = body_str(&body, "name").trim().to_string();
    match run_gh_blocking(move || gh::fork(&owner, &name)).await {
        Ok(v) => ok(v),
        Err(e) => gh_err(e),
    }
}

#[cfg(test)]
mod repository_lock_tests {
    use super::*;
    use std::time::Duration;

    fn fixture_git(path: &Path, args: &[&str]) {
        let mut cmd = std::process::Command::new("git");
        git::hide_window(&mut cmd);
        let out = cmd.current_dir(path)
            .args(["-c","user.name=test","-c","user.email=test@invalid","-c","commit.gpgsign=false"])
            .args(args).output().unwrap();
        assert!(out.status.success(), "{:?}: {}",args,String::from_utf8_lossy(&out.stderr));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn running_repo_write_keeps_lock_after_waiter_cancel_and_shares_worktrees() {
        let fixture = tempfile::tempdir().unwrap();
        let main = fixture.path().join("main");
        let linked = fixture.path().join("linked");
        let other = fixture.path().join("other");
        std::fs::create_dir(&main).unwrap();
        std::fs::create_dir(&other).unwrap();
        fixture_git(&main, &["init"]);
        fixture_git(&main, &["commit","--allow-empty","-m","fixture"]);
        fixture_git(&main, &["worktree","add","-b","linked-fixture",linked.to_str().unwrap()]);
        fixture_git(&other, &["init"]);
        assert_eq!(repository_write_key(&main).unwrap(),repository_write_key(&linked).unwrap());
        assert_ne!(repository_write_key(&main).unwrap(),repository_write_key(&other).unwrap());

        let (started_tx,started_rx) = tokio::sync::oneshot::channel();
        let (release_tx,release_rx) = std::sync::mpsc::channel();
        let (completed_tx,completed_rx) = tokio::sync::oneshot::channel();
        let first = tokio::spawn(run_repo_write(main,move |_| {
            started_tx.send(()).unwrap();
            release_rx.recv_timeout(Duration::from_secs(15)).unwrap();
            completed_tx.send(()).unwrap();
            Ok(())
        }));
        started_rx.await.unwrap();
        first.abort(); // client/handler cancellation must not release a live blocking operation

        let (entered_tx,mut entered_rx) = tokio::sync::oneshot::channel();
        let next = tokio::spawn(run_repo_write(linked,move |_| {
            entered_tx.send(()).unwrap();
            Ok(())
        }));
        tokio::time::timeout(Duration::from_secs(5), run_repo_write(other, |_| Ok(())))
            .await.expect("unrelated repository may not be blocked").unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(150), &mut entered_rx).await.is_err(),
            "same common-dir must remain locked while first operation runs");
        release_tx.send(()).unwrap();
        completed_rx.await.unwrap();
        tokio::time::timeout(Duration::from_secs(5),entered_rx).await.unwrap().unwrap();
        next.await.unwrap().unwrap();
    }
}
