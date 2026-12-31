//! GitHub 路由的端到端验收 —— **全程用假 gh（模拟响应）**。
//!
//! 为什么用假 gh（#4720 的验证口径）：
//!   · 写操作（Star / Fork）**不许对真账号发**，只能用模拟响应验我们「怎么调、怎么解」；
//!   · 真账号的私有仓库名不该进测试输出。
//!
//! 假 gh 是一个 `.cmd`，按第一个参数返回固定 JSON。它只在本测试进程里通过
//! `CONSOLE_GH_BIN` 生效，不碰用户机器上真正的 gh 配置。

use console_git::http_api::{build_router, GitState};
use std::sync::{Mutex, MutexGuard};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use tempfile::TempDir;
use tokio::net::TcpListener;

/// 假 gh：按 `%1` 分派，未知参数一律失败（这样「本该被校验拦下的调用」一旦漏拦就会显形）。
const FAKE_GH: &str = r#"@echo off
if "%1"=="--version" goto ver
if "%1"=="auth" goto auth
if "%1"=="api" goto api
if "%1"=="search" goto search
if "%1"=="repo" goto repo
if "%1"=="pr" goto pr
if "%1"=="issue" goto issue
if "%1"=="release" goto release
echo unexpected-args 1>&2
exit /b 1
:ver
echo gh version 9.9.9-fake
exit /b 0
:auth
echo {"hosts":{"github.com":[{"state":"success","active":true,"host":"github.com","login":"tester","tokenSource":"keyring","scopes":"repo","gitProtocol":"https"}]}}
exit /b 0
:api
if "%~2"=="repos/tester/release-demo/tags?per_page" goto release-tags
if "%~2"=="repos/tester/release-demo/tags?per_page=100" goto release-tags
echo {"ok":true}
exit /b 0
:search
echo [{"fullName":"cli/cli","description":"d","stargazersCount":1,"forksCount":2,"language":"Go","updatedAt":"2026-01-01T00:00:00Z","isPrivate":false,"isFork":false,"owner":{"login":"cli"},"url":"https://github.com/cli/cli","license":null,"openIssuesCount":0,"visibility":"public","pushedAt":"2026-01-01T00:00:00Z","defaultBranch":"trunk"}]
exit /b 0
:repo
if "%3"=="tester/release-demo" goto release-repo
echo {"nameWithOwner":"cli/cli","name":"cli","owner":{"login":"cli"},"isPrivate":false,"isFork":false,"parent":null,"stargazerCount":1,"forkCount":2,"description":"d","url":"https://github.com/cli/cli","defaultBranchRef":{"name":"trunk"},"pushedAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-01T00:00:00Z","isArchived":false,"viewerPermission":"READ","viewerHasStarred":false,"hasIssuesEnabled":true,"primaryLanguage":{"name":"Go"},"licenseInfo":null,"visibility":"PUBLIC"}
exit /b 0
:release-tags
echo [{"name":"v0.1.0"}]
exit /b 0
:release-repo
echo {"nameWithOwner":"tester/release-demo","viewerPermission":"WRITE","isArchived":false}
exit /b 0
:release
if "%2"=="view" goto release-view
if not "%2"=="create" exit /b 1
if not "%4"=="github.com/tester/release-demo" exit /b 1
if not "%5"=="--verify-tag" exit /b 1
:find-tag
if "%~1"=="" exit /b 1
if "%~1"=="v0.1.0" goto release-success
shift
goto find-tag
:release-success
if not "%~nx2"=="UC-win.zip" exit /b 1
echo https://github.com/tester/release-demo/releases/tag/v0.1.0
exit /b 0
:release-view
echo {"url":"https://github.com/tester/release-demo/releases/tag/v0.1.0","isDraft":false}
exit /b 0
:pr
echo [{"number":1,"title":"t","author":{"login":"a"},"headRefName":"feat","headRepository":{"nameWithOwner":"forker/cli"},"headRepositoryOwner":{"login":"forker"},"baseRefName":"trunk","isCrossRepository":true,"state":"OPEN","isDraft":false,"createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-01T00:00:00Z","url":"u","mergeable":"MERGEABLE","reviewDecision":"REVIEW_REQUIRED"}]
exit /b 0
:issue
echo [{"number":2,"title":"i","author":{"login":"a"},"state":"OPEN","createdAt":"2026-01-01T00:00:00Z","updatedAt":"2026-01-01T00:00:00Z","url":"u","labels":[]}]
exit /b 0
"#;

/// ⚠️ 这组测试必须**串行**：CONSOLE_GH_BIN 是进程级环境变量，
/// 而每个测试的临时目录在测试结束时会被删 —— 并行时别的测试会读到已经没了的假 gh，
/// 或者读到别的测试换上去的「未登录」版。
static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

struct Server {
    base: String,
    _tmp: TempDir,
    registered: PathBuf,
}

async fn spawn() -> Server {
    let tmp = tempfile::tempdir().unwrap();
    let data_root = tmp.path().join("data");
    let git_dir = data_root.join("git");
    std::fs::create_dir_all(&git_dir).unwrap();

    // 假 gh 放临时目录，**不碰用户真正的 gh 配置**
    let fake = tmp.path().join("fake-gh.cmd");
    std::fs::write(&fake, FAKE_GH).unwrap();
    std::env::set_var("CONSOLE_GH_BIN", &fake);

    let registered = tmp.path().join("repo");
    std::fs::create_dir_all(&registered).unwrap();
    git_in(&registered, &["-c", "init.defaultBranch=main", "init"]);
    git_in(
        &registered,
        &["remote", "add", "origin", "https://github.com/cli/cli.git"],
    );

    std::fs::write(
        git_dir.join("repos.json"),
        serde_json::to_string(&vec![registered.to_string_lossy().to_string()]).unwrap(),
    )
    .unwrap();

    let control = data_root.join("control");
    std::fs::create_dir_all(&control).unwrap();
    std::fs::write(control.join("internal.token"), "release-test-token").unwrap();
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

fn client() -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert("x-console-internal", reqwest::header::HeaderValue::from_static("release-test-token"));
    reqwest::Client::builder().no_proxy().default_headers(headers).build().unwrap()
}

async fn get(base: &str, path: &str) -> (u16, Value) {
    let r = client().get(format!("{base}{path}")).send().await.unwrap();
    let code = r.status().as_u16();
    (code, r.json().await.unwrap_or(Value::Null))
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

/// 登录状态：假 gh 说登录了就读得到账号，**且一个令牌字段都不许外带**。
#[tokio::test]
async fn status_reads_login_and_hides_token() {
    let _guard = serial();
    let s = spawn().await;
    let (code, v) = get(&s.base, "/api/github/status").await;
    assert_eq!(code, 200);
    assert_eq!(v["ok"], true);
    assert_eq!(v["ghInstalled"], true);
    assert!(v["ghVersion"].as_str().unwrap().contains("fake"), "版本来自假 gh：{v}");
    assert_eq!(v["loggedIn"], true);
    assert_eq!(v["login"], "tester");
    // 整个响应里不许出现令牌相关字段
    let raw = v.to_string();
    assert!(!raw.contains("tokenSource"), "令牌来源都不许外带：{raw}");
    assert!(!raw.contains("keyring"), "凭据存放方式也不外带：{raw}");
}

/// 仓库详情与搜索：gh 的 JSON 原样透传，前端拿得到关键字段。
#[tokio::test]
async fn repo_view_and_search_pass_through() {
    let _guard = serial();
    let s = spawn().await;
    let (_, v) = get(&s.base, "/api/github/repo?owner=cli&name=cli").await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["repo"]["nameWithOwner"], "cli/cli");
    assert_eq!(v["repo"]["viewerPermission"], "READ");

    let (_, sv) = get(&s.base, "/api/github/search?q=cli&limit=5").await;
    assert_eq!(sv["ok"], true);
    assert_eq!(sv["results"][0]["fullName"], "cli/cli");
}

/// PR 列表：同仓分支 vs Fork 要能区分（`isCrossRepository` + 源仓库 + 目标分支）。
///
/// 反判据：如果实现把 `headRepository` / `baseRefName` 丢了，前端就没法说清「源和目标」。
#[tokio::test]
async fn prs_expose_source_and_target() {
    let _guard = serial();
    let s = spawn().await;
    let (_, v) = get(&s.base, "/api/github/repo/prs?owner=cli&name=cli&state=open").await;
    assert_eq!(v["ok"], true);
    let pr = &v["prs"][0];
    assert_eq!(pr["isCrossRepository"], true, "这条是 Fork 来的 PR");
    assert_eq!(pr["headRepository"]["nameWithOwner"], "forker/cli", "源仓库要给出");
    assert_eq!(pr["headRefName"], "feat", "源分支");
    assert_eq!(pr["baseRefName"], "trunk", "目标分支");
}

/// Issue 列表：列表页不带评论正文（实测 `comments` 会把整段评论全拉回来）。
#[tokio::test]
async fn issues_list_has_no_comment_bodies() {
    let _guard = serial();
    let s = spawn().await;
    let (_, v) = get(&s.base, "/api/github/repo/issues?owner=cli&name=cli").await;
    assert_eq!(v["ok"], true);
    assert_eq!(v["issues"][0]["number"], 2);
    assert!(
        v["issues"][0].get("comments").is_none(),
        "列表不该带评论正文：{v}"
    );
}

/// owner / name 是安全边界：以 `-` 开头或带路径的必须在**调用 gh 之前**就拒。
///
/// 反判据：假 gh 对未知参数会回 `unexpected-args`；如果校验漏了，错误文本就不是「不合法」。
#[tokio::test]
async fn bad_slug_rejected_before_calling_gh() {
    let _guard = serial();
    let s = spawn().await;
    for q in [
        "/api/github/repo?owner=--limit&name=cli",
        "/api/github/repo?owner=cli&name=../../etc",
        "/api/github/repo/prs?owner=cli&name=a/b",
    ] {
        let (_, v) = get(&s.base, q).await;
        assert_eq!(v["ok"], false, "{q} 要拒：{v}");
        assert!(
            v["error"].as_str().unwrap().contains("不合法"),
            "{q} 应该在调 gh 之前被校验拦下：{v}"
        );
    }
}

/// 写操作要二次确认：缺 `confirm:true` 一律 `need-confirm`，**不调 gh**。
#[tokio::test]
async fn writes_need_confirm() {
    let _guard = serial();
    let s = spawn().await;
    let (_, v) = post(
        &s.base,
        "/api/github/repo/star",
        json!({"owner": "cli", "name": "cli", "on": true}),
    )
    .await;
    assert_eq!(v["ok"], false);
    assert_eq!(v["code"], "need-confirm", "Star 必须先确认：{v}");

    let (_, f) = post(
        &s.base,
        "/api/github/repo/fork",
        json!({"owner": "cli", "name": "cli"}),
    )
    .await;
    assert_eq!(f["ok"], false);
    assert_eq!(f["code"], "need-confirm", "Fork 必须先确认：{f}");
}

/// 带确认的 Star 才真调 gh（这里是假 gh）。
#[tokio::test]
async fn star_with_confirm_calls_gh() {
    let _guard = serial();
    let s = spawn().await;
    let (_, v) = post(
        &s.base,
        "/api/github/repo/star",
        json!({"owner": "cli", "name": "cli", "on": true, "confirm": true}),
    )
    .await;
    assert_eq!(v["ok"], true, "{v}");
    assert_eq!(v["starred"], true);
}

/// 本地仓库 ↔ 远端：按 remote URL 归一化认成同一库（不按路径）。
#[tokio::test]
async fn links_normalize_remote_url() {
    let _guard = serial();
    let s = spawn().await;
    let (_, v) = get(&s.base, "/api/github/links").await;
    assert_eq!(v["ok"], true);
    let links = v["links"].as_array().unwrap();
    assert_eq!(links.len(), 1, "只登记了一个仓库：{v}");
    assert_eq!(
        links[0]["repo"].as_str().unwrap(),
        s.registered.to_string_lossy()
    );
    let r = &links[0]["remotes"][0];
    assert_eq!(r["name"], "origin");
    assert_eq!(r["owner"], "cli");
    assert_eq!(r["repo"], "cli");
    assert_eq!(r["isGitHub"], true);
}

/// 推送：未登录不许推。
///
/// 假 gh 换成「未登录」版（`hosts` 为空对象），推送必须在**跑 git 之前**被拦。
#[tokio::test]
async fn push_requires_login() {
    let _guard = serial();
    let s = spawn().await;
    // 换一个「没登录」的假 gh
    let logged_out = s._tmp.path().join("fake-gh-logged-out.cmd");
    std::fs::write(
        &logged_out,
        FAKE_GH.replace(
            r#"{"hosts":{"github.com":[{"state":"success","active":true,"host":"github.com","login":"tester","tokenSource":"keyring","scopes":"repo","gitProtocol":"https"}]}}"#,
            r#"{"hosts":{}}"#,
        ),
    )
    .unwrap();
    std::env::set_var("CONSOLE_GH_BIN", &logged_out);

    // ⚠️ #4777①：真推必须先有预览基线，否则会先拿到 need-preview（排在校验登录之前）
    // 预览要算「推什么」，所以这个空仓库先得有一笔提交
    std::fs::write(s.registered.join("a.txt"), "1\n").unwrap();
    git_in(&s.registered, &["add", "-A"]);
    git_in(&s.registered, &["commit", "-m", "初始化"]);
    let (_, pv) = post(
        &s.base,
        "/api/push",
        json!({
            "repo": s.registered.to_string_lossy(),
            "remote": "origin",
            "branch": "main",
            "agentId": "fish",
            "agentName": "蓝色大肥鱼",
            "dryRun": true,
        }),
    )
    .await;
    assert_eq!(pv["ok"], true, "预览该成功：{pv}");

    let (_, v) = post(
        &s.base,
        "/api/push",
        json!({
            "repo": s.registered.to_string_lossy(),
            "remote": "origin",
            "branch": "main",
            "agentId": "fish",
            "agentName": "蓝色大肥鱼",
            "confirm": true,
            "expectHead": pv["head"],
            "expectBranch": pv["branch"],
            "expectRemote": pv["remote"],
            "expectTarget": pv["targetBranch"],
        }),
    )
    .await;
    assert_eq!(v["ok"], false, "未登录不许推：{v}");
    assert_eq!(v["code"], "gh-not-logged-in", "{v}");
}

#[tokio::test]
async fn release_needs_token_and_confirmation_and_uses_existing_tag() {
    let _serial = serial();
    let server = spawn().await;
    let token_dir = server._tmp.path().join("data").join("control");
    std::fs::create_dir_all(&token_dir).unwrap();
    std::fs::write(token_dir.join("internal.token"), "release-test-token").unwrap();
    let asset_path = server._tmp.path().join("UC-win.zip");
    std::fs::write(&asset_path, b"fixture").unwrap();

    let (_, tags) = get(&server.base, "/api/github/repo/release-tags?owner=tester&name=release-demo").await;
    assert_eq!(tags["tags"], json!(["v0.1.0"]), "{tags}");
    let mut request = json!({
        "owner": "tester", "name": "release-demo", "login": "tester", "tag": "v0.1.0",
        "title": "UC", "notes": "Release", "assets": [asset_path], "confirm": true,
    });
    let no_token = reqwest::Client::builder().no_proxy().build().unwrap()
        .post(format!("{}/api/github/repo/release", server.base))
        .json(&request).send().await.unwrap();
    assert_eq!(no_token.status().as_u16(), 401);
    assert_eq!(no_token.json::<Value>().await.unwrap()["code"], "need-internal");
    let call = |body: Value| {
        reqwest::Client::builder().no_proxy().build().unwrap()
            .post(format!("{}/api/github/repo/release", server.base))
            .header("x-console-internal", "release-test-token").json(&body).send()
    };
    request["confirm"] = json!(false);
    let refused: Value = call(request.clone()).await.unwrap().json().await.unwrap();
    assert_eq!(refused["code"], "need-confirm", "{refused}");
    request["confirm"] = json!(true);
    request["login"] = json!("old-account");
    let changed: Value = call(request.clone()).await.unwrap().json().await.unwrap();
    assert_eq!(changed["code"], "gh-not-logged-in", "{changed}");
    request["login"] = json!("tester");
    let mut missing_file = request.clone();
    missing_file["assets"] = json!([server._tmp.path().join("missing.zip")]);
    let invalid: Value = call(missing_file).await.unwrap().json().await.unwrap();
    assert_eq!(invalid["code"], "gh-failed", "{invalid}");
    let published: Value = call(request).await.unwrap().json().await.unwrap();
    assert_eq!(published["url"], "https://github.com/tester/release-demo/releases/tag/v0.1.0", "{published}");
    let (_, release) = get(&server.base, "/api/github/repo/release?owner=tester&name=release-demo&tag=v0.1.0").await;
    assert_eq!(release["isDraft"], false, "{release}");
}

/// 没有 internal.token 时必须拒绝发版（统一凭条检查现在也覆盖普通读写）。
#[tokio::test]
async fn release_without_internal_token_is_rejected() {
    let _serial = serial();
    let server = spawn().await;
    std::fs::remove_file(server._tmp.path().join("data").join("control").join("internal.token")).unwrap();
    let asset_path = server._tmp.path().join("UC-win.zip");
    std::fs::write(&asset_path, b"fixture").unwrap();

    let body = json!({
        "owner": "tester", "name": "release-demo", "login": "tester", "tag": "v0.1.0",
        "title": "UC", "notes": "Release", "assets": [asset_path], "confirm": true,
    });
    // 即使客户端带了旧凭条，也不能通过已缺失的服务端凭条检查。
    let (_, response) = post(&server.base, "/api/github/repo/release", body.clone()).await;
    assert_eq!(response["ok"], false, "{response}");
    assert_eq!(
        response["code"], "need-internal",
        "缺凭条时必须 fail-closed：{response}"
    );

    // 带了**错的**凭条也不能过（中间件 + 这里都该拒）
    let wrong = reqwest::Client::builder().no_proxy().build().unwrap()
        .post(format!("{}/api/github/repo/release", server.base))
        .header("x-console-internal", "not-the-token")
        .json(&body).send().await.unwrap()
        .json::<Value>().await.unwrap();
    assert_eq!(wrong["ok"], false, "{wrong}");
}
