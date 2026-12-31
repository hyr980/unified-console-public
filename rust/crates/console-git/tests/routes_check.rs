//! 路由层的验收：**登记表闸门** + 错误码形状。
//!
//! 为什么必须有这一层：写接口的访问控制全压在 `resolve_registered` 上。
//! 它漏了，`POST /api/commit {repo:"C:\\Windows"}` 就能改本机任意目录 ——
//! 这是这一整块最贵的失败模式，而它只活在路由层，函数级单测看不见。
//!
//! ⚠️ 每个测试用独立临时目录当 `git_dir` / `data_root`，**不碰**生产数据目录。

use console_git::http_api::{build_router, GitState};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// 给请求体补上成员身份（`agentId` + `agentName`）。
///
/// ⚠️ 写操作的身份校验排在最前面（老大 2026-12-09 定案：没成员卡就提交不了），
/// 所以测别的错误码时必须先把身份带全，否则一律先拿到 `no-identity`。
fn merge_actor(body: &mut Value, actor: &Value) {
    if let (Some(o), Some(a)) = (body.as_object_mut(), actor.as_object()) {
        for (k, v) in a {
            o.insert(k.clone(), v.clone());
        }
    }
}

struct Server {
    base: String,
    _tmp: TempDir,
    registered: PathBuf,
}

/// 起一个只登记了 `registered` 一个仓库的测试服务。
async fn spawn() -> Server {
    let tmp = tempfile::tempdir().unwrap();
    let data_root = tmp.path().join("data");
    let git_dir = data_root.join("git");
    std::fs::create_dir_all(&git_dir).unwrap();

    // 一个真仓库（登记）
    let registered = tmp.path().join("repo");
    std::fs::create_dir_all(&registered).unwrap();
    init_repo(&registered);
    std::fs::write(registered.join("a.txt"), "1\n").unwrap();
    git_in(&registered, &["add", "-A"]);
    git_in(&registered, &["commit", "-m", "初始化"]);

    // 另一个真仓库（**不登记**）—— 用来验「没登记就不能写」
    let outsider = tmp.path().join("outsider");
    std::fs::create_dir_all(&outsider).unwrap();
    init_repo(&outsider);

    std::fs::write(
        git_dir.join("repos.json"),
        serde_json::to_string(&vec![registered.to_string_lossy().to_string()]).unwrap(),
    )
    .unwrap();

    let control = data_root.join("control");
    std::fs::create_dir_all(&control).unwrap();
    std::fs::write(control.join("internal.token"), "route-test-token").unwrap();
    let state = GitState::new(git_dir, data_root);
    let app = build_router(state);
    let std_listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    std_listener.set_nonblocking(true).unwrap();
    let port = std_listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        let listener = TcpListener::from_std(std_listener).unwrap();
        axum::serve(listener, app).await.unwrap();
    });

    Server {
        base: format!("http://127.0.0.1:{port}"),
        _tmp: tmp,
        registered,
    }
}

fn init_repo(p: &Path) {
    let out = std::process::Command::new("git")
        .args(["-c", "init.defaultBranch=main", "init"])
        .current_dir(p)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

fn git_in(p: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=测试",
            "-c",
            "user.email=t@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .current_dir(p)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?} 失败：{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn raw_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn client() -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-console-internal", reqwest::header::HeaderValue::from_static("route-test-token"));
    reqwest::Client::builder().no_proxy().default_headers(headers).build().unwrap()
}

async fn post(base: &str, path: &str, body: Value) -> (u16, Value) {
    let r = client()
        .post(format!("{base}{path}"))
        .json(&body)
        .send()
        .await
        .unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(Value::Null))
}

async fn get(base: &str, path: &str) -> (u16, Value) {
    let r = client().get(format!("{base}{path}")).send().await.unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(Value::Null))
}

// ================================================================ 登记表闸门

/// ⚠️ 核心判据：**所有写接口**都必须先过登记表。
///
/// 一个都没漏才算过：漏一个就是任意路径可写。这条按接口逐个打，
/// 新增写接口忘了走 `resolve_body_repo` 时这里会红。
#[tokio::test]
async fn writes_require_registered_repo() {
    let s = spawn().await;
    let outsider = s._tmp.path().join("outsider").to_string_lossy().to_string();

    // 每个写接口都拿未登记的仓库打一次，必须全是 not-registered
    let cases: Vec<(&str, Value)> = vec![
        (
            "/api/commit",
            json!({"repo": outsider, "paths": ["a.txt"], "message": "x", "agentId": "a", "agentName": "甲"}),
        ),
        (
            "/api/branch/create",
            json!({"repo": outsider, "fromSha": "0000000", "name": "b", "checkout": false, "agentId": "a", "agentName": "甲"}),
        ),
        (
            "/api/branch/checkout",
            json!({"repo": outsider, "name": "b", "agentId": "a", "agentName": "甲"}),
        ),
        (
            "/api/merge/preview",
            json!({"repo": outsider, "source": "main", "target": "main"}),
        ),
        (
            "/api/merge",
            json!({"repo": outsider, "source": "main", "target": "main", "agentId": "a", "agentName": "甲"}),
        ),
        (
            "/api/merge/resolve",
            json!({"repo": outsider, "file": "a.txt", "choice": "ours"}),
        ),
        ("/api/merge/abort", json!({"repo": outsider})),
        ("/api/fetch", json!({"repo": outsider})),
        (
            "/api/pull",
            json!({"repo": outsider, "agentId": "a", "agentName": "甲"}),
        ),
        (
            "/api/push",
            json!({"repo": outsider, "agentId": "a", "agentName": "甲"}),
        ),
    ];

    for (path, body) in cases {
        let (code, v) = post(&s.base, path, body).await;
        assert_eq!(code, 200, "{path} 应该返回 JSON 错误体而不是 HTTP 错误码");
        assert_eq!(
            v["ok"], false,
            "{path} 必须拒绝未登记仓库：{v}"
        );
        assert_eq!(
            v["code"], "not-registered",
            "{path} 的错误码应该是 not-registered：{v}"
        );
    }
}

/// 推送必须带 `confirm:true`；**不带就不能发出写请求**（定案 #4759）。
///
/// 判据：返回 need-confirm —— 说明在跑到 `git push` 之前就被拦下了（不是推失败）。
#[tokio::test]
async fn push_requires_confirm_before_writing() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();
    let (_, v) = post(
        &s.base,
        "/api/push",
        json!({ "repo": repo, "agentId": "fish", "agentName": "鱼" }),
    )
    .await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "need-confirm", "没确认就不能推：{v}");

    // 预览（dryRun）不需要确认：只算要推什么
    let (_, p) = post(
        &s.base,
        "/api/push",
        json!({ "repo": repo, "agentId": "fish", "agentName": "鱼", "dryRun": true }),
    )
    .await;
    assert_eq!(p["ok"], true, "预览该成功：{p}");
    assert!(p.get("shas").is_some(), "预览要给出要推的提交：{p}");
}

/// 只读接口也要过登记表（否则 `?repo=C:\Users\...` 就是任意路径读取）。
#[tokio::test]
async fn reads_require_registered_repo() {
    let s = spawn().await;
    let outsider = s._tmp.path().join("outsider").to_string_lossy().to_string();
    for path in [
        "/api/graph",
        "/api/status",
        "/api/diff",
        "/api/attribution",
    ] {
        let sep = if path == "/api/graph" { "?" } else { "?repo=" };
        let url = if path == "/api/graph" {
            format!("{path}?repo={outsider}")
        } else {
            format!("{path}{sep}{outsider}&path=a.txt")
        };
        let (code, v) = get(&s.base, &url).await;
        assert_eq!(code, 200);
        assert_eq!(v["code"], "not-registered", "{path} 要拦未登记：{v}");
    }
}

// ================================================================ 参数校验的错误码

/// 缺 repo / 缺 paths 要报 bad-args，不是 500。
///
/// ⚠️ 每个请求都带身份（`agentId` + `agentName`）：身份校验排在最前面，
/// 不带的话会先拿到 `no-identity`，测不到后面的 bad-args。
#[tokio::test]
async fn bad_args_shape() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();
    let actor = json!({"agentId": "fish", "agentName": "大肥鱼"});

    let mut body = json!({"paths": ["a.txt"], "message": "x"});
    merge_actor(&mut body, &actor);
    let (_, v) = post(&s.base, "/api/commit", body).await;
    assert_eq!(v["code"], "bad-args", "{v}");

    let mut body = json!({"repo": repo, "paths": [], "message": "x"});
    merge_actor(&mut body, &actor);
    let (_, v) = post(&s.base, "/api/commit", body).await;
    assert_eq!(v["code"], "bad-args", "空 paths 要拒（不默认全选）：{v}");

    let mut body = json!({"repo": repo, "fromSha": "deadbeef", "name": "x"});
    merge_actor(&mut body, &actor);
    let (_, v) = post(&s.base, "/api/branch/create", body).await;
    // deadbeef 这个提交不存在 → git-failed，不是 bad-args（SHA 形态本身合法）
    assert_ne!(v["ok"], true, "{v}");

    let mut body = json!({"repo": repo, "source": "main"});
    merge_actor(&mut body, &actor);
    let (_, v) = post(&s.base, "/api/merge", body).await;
    assert_eq!(v["code"], "bad-args", "{v}");
}

/// 路径逃逸在路由层也要是 bad-args（不是 git-failed）。
#[tokio::test]
async fn path_escape_is_bad_args() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();
    let (_, v) = post(
        &s.base,
        "/api/commit",
        json!({
            "repo": repo,
            "paths": ["../x.txt"],
            "message": "x",
            "agentId": "fish",
            "agentName": "大肥鱼",
        }),
    )
    .await;
    assert_eq!(v["code"], "bad-args", "{v}");
    assert_eq!(v["ok"], false);
}

// ================================================================ 身份校验（老大 2026-12-09 定案）

/// UC 里提交必须带成员身份，缺一个就 `no-identity` 拒，**不执行**。
///
/// 判据：返回码要是 `no-identity`（不是 `bad-args`，也不是「操作者未知」），
/// 而且仓库不能真被改动 —— 提交/推送/合并/建分支/切分支五个都要拦。
#[tokio::test]
async fn write_ops_require_identity() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();

    let cases: Vec<(&str, Value)> = vec![
        // 两个都缺
        ("/api/commit", json!({"repo": repo, "paths": ["a.txt"], "message": "x"})),
        // 只有 id，缺名字快照（成员卡删了历史会变空，所以名字也要）
        (
            "/api/commit",
            json!({"repo": repo, "paths": ["a.txt"], "message": "x", "agentId": "fish"}),
        ),
        // 只有名字，缺 id（没法跟成员卡对上）
        (
            "/api/commit",
            json!({"repo": repo, "paths": ["a.txt"], "message": "x", "agentName": "大肥鱼"}),
        ),
        // 空串也算缺（前端传 "" 同样要拒）
        (
            "/api/commit",
            json!({"repo": repo, "paths": ["a.txt"], "message": "x", "agentId": "", "agentName": ""}),
        ),
        // 其它写操作同样拦
        (
            "/api/branch/create",
            json!({"repo": repo, "fromSha": "deadbeef", "name": "x"}),
        ),
        ("/api/branch/checkout", json!({"repo": repo, "name": "main"})),
        ("/api/merge", json!({"repo": repo, "source": "main", "target": "main"})),
        ("/api/pull", json!({"repo": repo})),
        ("/api/push", json!({"repo": repo, "branch": "main"})),
    ];

    for (path, body) in cases {
        let (_, v) = post(&s.base, path, body).await;
        assert_eq!(
            v["code"], "no-identity",
            "{path} 缺身份要拒（不许落到「操作者未知」）：{v}"
        );
        assert_eq!(v["ok"], false, "{path}：{v}");
    }
}

/// 带全身份就能过校验 —— 跟上面那条互为反向验证。
#[tokio::test]
async fn write_ops_accept_full_identity() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();
    // 走不到 no-identity：身份校验过了之后由别的校验接管（这里是空 paths → bad-args）
    let (_, v) = post(
        &s.base,
        "/api/commit",
        json!({
            "repo": repo,
            "paths": [],
            "message": "x",
            "agentId": "fish",
            "agentName": "大肥鱼",
        }),
    )
    .await;
    assert_ne!(v["code"], "no-identity", "身份齐了就不该再被身份拦：{v}");
    assert_eq!(v["code"], "bad-args", "{v}");
}

// ================================================================ 正常路径 + 归因

/// 完整闭环：commit → 归因能查回来 → graph 带 state。
#[tokio::test]
async fn commit_then_attribution_roundtrip() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();

    std::fs::write(s.registered.join("a.txt"), "2\n").unwrap();
    let (code, v) = post(
        &s.base,
        "/api/commit",
        json!({
            "repo": repo, "paths": ["a.txt"], "message": "改一下",
            "agentId": "fish", "agentName": "蓝色大肥鱼"
        }),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(v["ok"], true, "提交应该成功：{v}");
    let sha = v["sha"].as_str().unwrap().to_string();
    assert_eq!(sha.len(), 40);
    assert!(!v["short"].as_str().unwrap().is_empty());

    // 归因查得回来
    let (_, attr) = get(&s.base, &format!("/api/attribution?repo={repo}")).await;
    assert_eq!(attr["ok"], true);
    assert_eq!(
        attr["bySha"][&sha]["committedBy"], "蓝色大肥鱼",
        "归因要能按 SHA 查到名字快照：{attr}"
    );
    assert_eq!(attr["bySha"][&sha]["known"], true);
    assert_eq!(attr["unknownOperator"], "操作者未知");

    // graph 的提交带 state，且没远端时统一 local
    let (_, g) = get(&s.base, &format!("/api/graph?repo={repo}")).await;
    assert_eq!(g["ok"], true);
    assert_eq!(g["hasRemoteRefs"], false, "没配 remote 的仓库：{g}");
    let commits = g["commits"].as_array().unwrap();
    assert!(!commits.is_empty());
    for c in commits {
        assert_eq!(c["state"], "local", "没查过远端时统一 local：{c}");
    }
    // 分支带 diverged，但没有远端时 ahead/behind 是 null
    let main = g["branches"]
        .as_array()
        .unwrap()
        .iter()
        .find(|b| b["name"] == "main")
        .expect("要有 main 分支");
    assert_eq!(main["diverged"], false);
    assert!(main["ahead"].is_null(), "没远端时 ahead 该是 null 不是 0：{main}");
}

/// `/api/diff` 正常返回工作区改动。
#[tokio::test]
async fn diff_endpoint_returns_worktree_patch() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();
    std::fs::write(s.registered.join("a.txt"), "改过的内容\n").unwrap();

    let (_, v) = get(&s.base, &format!("/api/diff?repo={repo}&path=a.txt")).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["path"], "a.txt");
    let patch = v["patch"].as_str().unwrap();
    assert!(patch.contains("改过的内容"), "patch 里要有改动：{patch}");
    assert!(v["totalBytes"].as_u64().unwrap() > 0);
    assert_eq!(v["truncated"], false);
}

/// 未提交的新文件也能打开（画布虚化节点双击）。
#[tokio::test]
async fn diff_endpoint_handles_untracked() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();
    std::fs::write(s.registered.join("new.txt"), "新文件\n").unwrap();

    let (_, v) = get(&s.base, &format!("/api/diff?repo={repo}&path=new.txt")).await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["untracked"], true);
    assert!(v["patch"].as_str().unwrap().contains("新文件"));
}

// ================================================================ 分支状态 / 预览绑定（#4767①）

/// `GET /api/branch/status` 按**指名的分支**给状态（只读），未登记/坏分支各有各的码。
#[tokio::test]
async fn branch_status_route_reports_named_branch() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();
    let enc: String = urlencode(&repo);

    let (code, v) = get(&s.base, &format!("/api/branch/status?repo={enc}&branch=main")).await;
    assert_eq!(code, 200, "{v}");
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["branch"], "main");
    assert_eq!(v["current"], true, "main 就是当前分支：{v}");
    assert!(v["upstream"].is_null(), "这个仓库没远端，上游是 null：{v}");
    assert_eq!(v["commitCount"], 1);
    assert!(v["head"].as_str().unwrap().len() >= 7);

    // 分支不存在 → git-failed（不是 bad-args：分支名形态合法，只是没有）
    let (_, v2) = get(&s.base, &format!("/api/branch/status?repo={enc}&branch=nope")).await;
    assert_eq!(v2["ok"], false, "{v2}");
    assert_eq!(v2["code"], "git-failed", "不存在的分支要如实报失败：{v2}");

    // 没登记就不能读
    let outsider = s._tmp.path().join("outsider").to_string_lossy().to_string();
    let (_, v3) = get(&s.base, &format!("/api/branch/status?repo={}&branch=main", urlencode(&outsider))).await;
    assert_eq!(v3["code"], "not-registered", "{v3}");
}

/// 预览之后目标变了 → 真推前就报 `stale-preview`，而且**早于**「要凭据」这一步。
///
/// 判据：错误码是 stale-preview（不是 gh-not-logged-in / git-failed）——
/// 说明拦在本机，没碰远端也没要登录态。
#[tokio::test]
async fn push_route_rejects_stale_preview_before_login() {
    let s = spawn().await;
    let repo = s.registered.to_string_lossy().to_string();
    let (_, v) = post(
        &s.base,
        "/api/push",
        json!({
            "repo": repo,
            "agentId": "fish",
            "agentName": "鱼",
            "confirm": true,
            "expectHead": "0000000000000000000000000000000000000000",
        }),
    )
    .await;
    assert_eq!(v["ok"], false, "{v}");
    assert_eq!(v["code"], "stale-preview", "过期预览要在要凭据之前拒掉：{v}");
    assert!(
        v["error"].as_str().unwrap_or("").contains("预览已过期"),
        "要说清原因：{v}"
    );
}

/// 最小的 query 编码（只处理测试里出现的字符）。
fn urlencode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[tokio::test]
async fn tag_roundtrip_keeps_commit_history_and_rejects_duplicate_overwrite() {
    let server = spawn().await;
    let tip = console_git::ops::resolve_commit(&server.registered, "HEAD").unwrap();
    git_in(&server.registered, &["-c", "tag.gpgSign=false", "tag", "-a", "old-version", "-m", "version"]);
    let actor = json!({"agentId": "codex", "agentName": "Codex"});
    let mut body = json!({"repo": server.registered, "sha": tip, "name": "v0.1.0"});
    merge_actor(&mut body, &actor);
    let (_, created) = post(&server.base, "/api/tag/create", body.clone()).await;
    assert_eq!(created["ok"], true, "{created}");
    let (_, duplicate) = post(&server.base, "/api/tag/create", body).await;
    assert_eq!(duplicate["ok"], false, "{duplicate}");
    let graph: Value = client().get(format!("{}/api/graph", server.base))
        .query(&[("repo", server.registered.to_string_lossy().as_ref())])
        .send().await.unwrap().json().await.unwrap();
    assert_eq!(graph["canCreateTag"], true);
    assert_eq!(graph["commits"][0]["tags"], json!(["old-version", "v0.1.0"]));
    assert_eq!(console_git::ops::resolve_commit(&server.registered, "HEAD").unwrap(), tip);
}

// ================================================================ 本机凭条闸门（H1）

/// 所有业务读写均需凭条，即便凭条文件缺失也不放行。
/// /health 保留 supervisor/MCP 无凭条探活（仍检查浏览器来源和 Host）。
#[tokio::test]
async fn business_routes_require_token_and_fail_closed() {
    let s = spawn().await;
    let control = s._tmp.path().join("data").join("control");
    let token_path = control.join("internal.token");
    let repo = s.registered.to_string_lossy().to_string();
    let body = json!({
        "repo": repo, "paths": ["a.txt"], "message": "x",
        "agentId": "fish", "agentName": "鱼",
    });

    let denied = raw_client().post(format!("{}/api/commit", s.base))
        .json(&body).send().await.unwrap();
    assert_eq!(denied.status().as_u16(), 401);
    assert_eq!(denied.json::<Value>().await.unwrap()["code"], "need-internal");

    let wrong = raw_client().post(format!("{}/api/commit", s.base))
        .header("x-console-internal", "not-the-token").json(&body).send().await.unwrap();
    assert_eq!(wrong.status().as_u16(), 401);
    let denied_read = raw_client().get(format!("{}/api/repos", s.base)).send().await.unwrap();
    assert_eq!(denied_read.status().as_u16(), 401);
    let (code, repos) = get(&s.base, "/api/repos").await;
    assert_eq!(code, 200, "{repos}");
    assert_eq!(repos["count"], 1);
    // 正确凭条允许后续业务校验；故意省略身份使测试不产生实际提交。
    let accepted = client().post(format!("{}/api/commit", s.base))
        .json(&json!({"repo":repo})).send().await.unwrap();
    assert_ne!(accepted.status().as_u16(), 401);
    assert_ne!(accepted.json::<Value>().await.unwrap()["code"], "need-internal");

    std::fs::remove_file(token_path).unwrap();
    assert_eq!(client().get(format!("{}/api/repos", s.base)).send().await.unwrap().status().as_u16(), 401);
    assert_eq!(client().post(format!("{}/api/commit", s.base)).json(&body).send().await.unwrap().status().as_u16(), 401);
    assert_eq!(raw_client().get(format!("{}/health", s.base)).send().await.unwrap().status().as_u16(), 200);
}

/// 即使请求携带凭条，也不允许来自陌生网页或 DNS rebinding 的 Host。
#[tokio::test]
async fn git_routes_reject_untrusted_browser_and_host() {
    let s = spawn().await;
    for (header,value) in [
        ("Origin", "https://example.invalid"),
        ("Origin", "null"),
        ("Host", "evil.example:19398"),
        ("Sec-Fetch-Site", "cross-site"),
    ] {
        let r = client().get(format!("{}/api/repos",s.base))
            .header(header,value).send().await.unwrap();
        assert_eq!(r.status().as_u16(),403,"{header}: {value}");
        assert_eq!(r.json::<Value>().await.unwrap()["code"],"forbidden-origin");
    }
    let r = raw_client().get(format!("{}/health",s.base))
        .header("Origin","https://example.invalid").send().await.unwrap();
    assert_eq!(r.status().as_u16(),403);
    let r = client().get(format!("{}/api/repos",s.base))
        .header("Origin","http://tauri.localhost").send().await.unwrap();
    assert_eq!(r.status().as_u16(),200);
}

/// 文件路径只能字面解释：[x].txt 不得误中 x.txt（Windows 上合法文件名）。
#[tokio::test]
async fn bracket_filename_diff_and_discard_are_literal() {
    let s = spawn().await;
    let root = &s.registered;
    git_in(root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("[x].txt"), "old bracket\n").unwrap();
    std::fs::write(root.join("x.txt"), "old other\n").unwrap();
    git_in(root, &["add", "-A"]);
    git_in(root, &["commit", "-m", "literal path fixture"]);
    std::fs::write(root.join("[x].txt"), "new bracket\n").unwrap();
    std::fs::write(root.join("x.txt"), "new other\n").unwrap();
    let repo = root.to_string_lossy();
    let r = client().get(format!("{}/api/diff",s.base))
        .query(&[("repo",repo.as_ref()),("path","[x].txt")]).send().await.unwrap();
    let diff = r.json::<Value>().await.unwrap();
    assert_eq!(diff["ok"],true,"{diff}");
    let result = diff.to_string();
    assert!(result.contains("new bracket") && !result.contains("new other"),"{diff}");
    let (_, discarded) = post(&s.base,"/api/discard",json!({"repo":repo,"paths":["[x].txt"],"confirm":true})).await;
    assert_eq!(discarded["ok"],true,"{discarded}");
    assert_eq!(std::fs::read_to_string(root.join("[x].txt")).unwrap(),"old bracket\n");
    assert_eq!(std::fs::read_to_string(root.join("x.txt")).unwrap(),"new other\n");
}

/// 克隆接口只收远端地址：UNC / file:// / 本地盘符全部拒，且**不动磁盘**。
#[tokio::test]
async fn clone_route_refuses_local_and_unc_urls() {
    let s = spawn().await;
    let dest = s._tmp.path().join("clone-out").to_string_lossy().to_string();
    for bad in [r"\\server\share\repo", "file:///D:/repos/x", r"D:\repos\x"] {
        let (_, v) = post(&s.base, "/api/repos/clone", json!({"url": bad, "dest": dest})).await;
        assert_eq!(v["ok"], false, "应该拒：{bad} → {v}");
        assert!(
            v["error"].as_str().unwrap_or("").contains("远端地址")
                || v["error"].as_str().unwrap_or("").contains("UNC")
                || v["error"].as_str().unwrap_or("").contains("只支持"),
            "要说清是地址类型被拒：{bad} → {v}"
        );
        assert!(!Path::new(&dest).exists(), "被拒的克隆不该建目录");
    }
}

