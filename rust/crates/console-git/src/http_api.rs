//! Git 板块的 HTTP 接口（第一版**只读**）。
//!
//! | 路由 | 用途 |
//! | --- | --- |
//! | `GET /health` | 探活（supervisor 的 `identify` 要看 `service` / `dataRoot` / `ok`） |
//! | `GET /api/version` | git 版本与能力（占位符支持按版本分支） |
//! | `GET /api/repos` | 已登记的仓库列表 |
//! | `POST /api/repos/add` | 手动添加一个本地仓库 |
//! | `POST /api/repos/scan` | 扫描发现仓库（**显式操作**，默认范围有限） |
//! | `GET /api/graph` | 读提交图（`?repo=<path>&limit=N`） |
//! | `GET /api/status` | 工作区状态 |
//! | `GET /api/show` | 某次提交的改动内容 |

use crate::{git, repos};
use axum::{
    extract::{Query, State},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use console_shared::env::{read_internal_token, LocalLayout};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct GitState {
    pub data_root: PathBuf,
    pub git_dir: PathBuf,
    /// 已登记的仓库路径（去重后）。
    pub registry: Arc<Mutex<Vec<String>>>,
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

/// 仓库路径必须是**已登记**的，否则谁都能读本机任意目录。
///
/// ⚠️ 第一版靠登记表做访问控制；没有登记表的话 `/api/graph?repo=C:\Users\...`
/// 就成了任意路径读取。
fn resolve_registered(state: &GitState, repo: &str) -> Option<PathBuf> {
    let p = PathBuf::from(repo);
    let list = state.registry.lock().unwrap();
    list.iter()
        .find(|r| {
            let rp = PathBuf::from(r);
            rp == p || rp.to_string_lossy().eq_ignore_ascii_case(&p.to_string_lossy())
        })
        .map(|r| PathBuf::from(r))
}

pub fn build_router(state: GitState) -> Router {
    Router::new()
        .route("/health", get(health))
        .route("/api/version", get(api_version))
        .route("/api/repos", get(api_repos))
        .route("/api/repos/add", post(api_repos_add))
        .route("/api/repos/scan", post(api_repos_scan))
        .route("/api/graph", get(api_graph))
        .route("/api/status", get(api_status))
        .route("/api/show", get(api_show))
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
    let items: Vec<Value> = list
        .iter()
        .map(|p| {
            let path = PathBuf::from(p);
            let r = repos::remotes(&path);
            json!({
                "path": p,
                "name": path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
                "isRepo": git::is_repo(&path),
                "origin": r["origin"],
                "originNormalized": r["originNormalized"],
            })
        })
        .collect();
    ok(json!({ "repos": items, "count": items.len() }))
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
    let top = match git::repo_root(&path) {
        Ok(t) => t,
        Err(e) => return err("not-a-repo", format!("不是 git 仓库：{e}")),
    };
    let key = top.to_string_lossy().to_string();
    {
        let mut list = st.registry.lock().unwrap();
        if !list.iter().any(|r| r.eq_ignore_ascii_case(&key)) {
            list.push(key.clone());
            list.sort();
        }
    }
    st.save();
    ok(json!({ "path": key, "added": true }))
}

async fn api_repos_scan(State(_st): State<GitState>, Json(body): Json<Value>) -> Response {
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
    if !root.exists() {
        return err("not-found", format!("目录不存在：{}", root.display()));
    }
    let max = body
        .get("maxRepos")
        .and_then(|v| v.as_u64())
        .map(|n| n as usize)
        .unwrap_or(500);
    let out = repos::scan(&root, max);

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
    let limit = q
        .get("limit")
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(200);
    match git::log_graph(&path, limit) {
        Ok(v) => {
            let r = repos::remotes(&path);
            ok(json!({
                "repo": path.to_string_lossy(),
                "commits": v["commits"],
                "branches": v["branches"],
                "origin": r["origin"],
                "originNormalized": r["originNormalized"],
            }))
        }
        Err(e) => err("git-failed", e),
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
    match git::status(&path) {
        Ok(v) => ok(json!({ "repo": path.to_string_lossy(), "status": v })),
        Err(e) => err("git-failed", e),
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
    match git::show(&path, sha, max_bytes) {
        Ok(v) => ok(v),
        Err(e) => err("git-failed", e),
    }
}

/// 给 MCP / 测试用：不走 HTTP 直接调。
pub fn layout_from_env() -> (LocalLayout, PathBuf) {
    let layout = LocalLayout::from_env();
    let git_dir = layout.data_root.join("git");
    (layout, git_dir)
}
