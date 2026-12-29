//! GitHub 侧能力 —— **全部经 gh CLI**，不直连 GitHub API、不自己存令牌。
//!
//! 口径（2026-12-10 定案 #4698 / #4690 / #4720）：
//!   · 首次使用 Git 板块须先登录 GitHub；登录由 `gh` 自己管（keyring），
//!     UC **只读账号标识**，不存登录凭据、不把令牌写进任何 UC 文件。
//!   · 远端是**叠加层**：联网且登录才显示；断网或未登录就隐藏远端层和纯远端仓库，
//!     **不删仓库、不退出账号**，本地 Git 照常。
//!   · 写操作（Star / Fork / 推送）只在被显式调用时跑，前端必须先二次确认。
//!
//! ⚠️ 三条实撞出来的规矩（2026-12-10 实测，gh 2.103.3）：
//!   1. **未登录不能靠退出码判**：`gh auth status --json hosts` 未登录时退出码是 0，
//!      stdout 是 `{"hosts":{}}`；而 `gh repo list` 未登录退出码是 4。
//!      ⇒ 判「登没登录」只看 `hosts` 里有没有 github.com 那一条。
//!   2. **登录提示走 stderr**：`gh auth login --web` 在非终端下不等回车，
//!      直接往 stderr 打「One-time code (XXXX-XXXX)」和设备授权 URL，然后阻塞等授权。
//!   3. **`--clipboard=false` 会让登录直接失败**（实测报 `failed to authenticate via web browser`），
//!      所以只能吃默认行为 —— 它会把一次性码**复制到用户剪贴板**，这是已知副作用。

use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::git::resolve_gh_bin;

/// 只认 github.com（定案里没有自建实例）。
pub const HOST: &str = "github.com";

/// 一条 gh 命令的硬超时（秒）。
///
/// 联网动作可能挂很久（代理、GitHub 抽风），不能无限等。
pub const NET_TIMEOUT_SECS: u64 = 60;

/// 登录等授权的上限（秒）：用户要开浏览器输码，给足时间。
pub const LOGIN_TIMEOUT_SECS: u64 = 600;

/// gh 侧失败的分类。
///
/// 前端按 `code` 分支：未登录去引导登录、断网隐藏远端层、无权限不显示那些数据。
#[derive(Debug, Clone)]
pub enum GhError {
    /// 机器上找不到 gh（内置二进制没装 / PATH 里也没有）。
    NotInstalled(String),
    /// 没登录 GitHub。
    NotLoggedIn(String),
    /// 网络不通（不是「远端没有」）。
    Offline(String),
    /// 登录了但没权限（私库、没授权）或仓库不存在 —— 两者 gh 都报同一类错。
    Forbidden(String),
    /// 触发限流。
    RateLimited(String),
    /// 其他失败，原样报。
    Failed(String),
}

impl GhError {
    pub fn code(&self) -> &'static str {
        match self {
            GhError::NotInstalled(_) => "gh-not-installed",
            GhError::NotLoggedIn(_) => "gh-not-logged-in",
            GhError::Offline(_) => "gh-offline",
            GhError::Forbidden(_) => "gh-forbidden",
            GhError::RateLimited(_) => "gh-rate-limited",
            GhError::Failed(_) => "gh-failed",
        }
    }

    pub fn message(&self) -> String {
        match self {
            GhError::NotInstalled(m)
            | GhError::NotLoggedIn(m)
            | GhError::Offline(m)
            | GhError::Forbidden(m)
            | GhError::RateLimited(m)
            | GhError::Failed(m) => m.clone(),
        }
    }
}

/// 把「退出码 + stderr」归类。
///
/// ⚠️ 只归**认得出来**的；认不出来就是 `Failed`，不硬套分类。
/// 判据都来自实测文本（2026-12-10）：
///   · 未登录：`To get started with GitHub CLI` / `gh auth login` / `not logged into` / 退出码 4
///   · 断网：`dial tcp` / `no such host` / `connection refused` / `i/o timeout` / `proxyconnect`
///   · 无权限或不存在：`Could not resolve to a Repository` / `HTTP 403` / `HTTP 404`
pub fn classify(exit: Option<i32>, stderr: &str) -> GhError {
    let low = stderr.to_lowercase();
    let text = stderr.trim().to_string();

    if low.contains("to get started with github cli")
        || low.contains("gh auth login")
        || low.contains("not logged into")
        || low.contains("authentication required")
        || low.contains("http 401")
        || exit == Some(4)
    {
        return GhError::NotLoggedIn(if text.is_empty() {
            "还没登录 GitHub".to_string()
        } else {
            text
        });
    }

    if low.contains("dial tcp")
        || low.contains("no such host")
        || low.contains("connection refused")
        || low.contains("connection reset")
        || low.contains("forcibly closed")
        || low.contains("wsarecv")
        || low.contains("network is unreachable")
        || low.contains("no route to host")
        || low.contains("i/o timeout")
        || low.contains("tls handshake timeout")
        || low.contains("proxyconnect")
        || low.contains("context deadline exceeded")
        || low.contains("unexpected eof")
        || low.trim() == "eof"
    {
        return GhError::Offline(if text.is_empty() {
            "连不上 GitHub".to_string()
        } else {
            text
        });
    }

    if low.contains("rate limit") || low.contains("http 429") || low.contains("secondary rate") {
        return GhError::RateLimited(text);
    }

    if low.contains("could not resolve to a repository")
        || low.contains("http 403")
        || low.contains("http 404")
        || low.contains("not found")
        || low.contains("resource not accessible")
    {
        return GhError::Forbidden(text);
    }

    GhError::Failed(if text.is_empty() {
        format!("gh 失败（退出码 {exit:?}）")
    } else {
        text
    })
}

/// 用指定二进制跑一条 gh 命令（超时杀掉）。
///
/// 单独收 `bin` 参数是为了**测试能注假 gh**（#4720：写操作只能用模拟响应验），
/// 生产路径走 [`run`]。
///
/// ⚠️ 并发排空管道交给 `git::run_capture`：这里**不能**自己「先等退出再读管道」，
/// 输出超 64KB 会互相卡死（2026-12-10 复审抓到的真问题，原来这里就是这么写的）。
pub fn run_with(bin: &str, args: &[String], timeout_secs: u64) -> Result<String, GhError> {
    let mut cmd = Command::new(bin);
    cmd.args(args);

    match crate::git::run_capture(&mut cmd, Duration::from_secs(timeout_secs)) {
        Ok((Some(0), out, _)) => Ok(out.trim_end().to_string()),
        Ok((code, out, err)) => {
            let detail = if err.trim().is_empty() { &out } else { &err };
            Err(classify(code, detail))
        }
        Err(crate::git::RunFail::Spawn(e)) => Err(GhError::NotInstalled(format!(
            "跑 {bin} 失败（机器上可能没有 gh）：{e}"
        ))),
        Err(crate::git::RunFail::Timeout) => Err(GhError::Offline(format!(
            "gh 超时（{timeout_secs}s）：{:?}",
            args.first()
        ))),
        Err(crate::git::RunFail::Wait(e)) => {
            Err(GhError::Failed(format!("等 {bin} 结束失败：{e}")))
        }
    }
}

/// 用解析出来的 gh 二进制跑一条命令。
pub fn run(args: &[String]) -> Result<String, GhError> {
    run_with(&resolve_gh_bin(), args, NET_TIMEOUT_SECS)
}

/// 跑一条返回 JSON 的 gh 命令并解析。
fn run_json(args: &[String]) -> Result<Value, GhError> {
    let raw = run(args)?;
    if raw.trim().is_empty() {
        return Ok(Value::Null);
    }
    serde_json::from_str::<Value>(&raw)
        .map_err(|e| GhError::Failed(format!("gh 输出不是合法 JSON（{e}）：{}", truncate(&raw, 300))))
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    s.chars().take(max).collect::<String>() + "…"
}

fn s(v: &str) -> String {
    v.to_string()
}

// ------------------------------------------------------------------ 参数校验

/// owner / 仓库名只允许 GitHub 合法字符，且**不能以 `-` 开头**（否则会被 gh 当成选项）。
///
/// ⚠️ 这条是安全边界：owner/name 会被拼进 `gh api` 的路径和命令行参数里，
/// 不校验就等于允许 `../../` 或 `--flag` 注入。
pub fn valid_slug(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 100
        && !v.starts_with('-')
        && !v.starts_with('.')
        && v.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.')
}

fn check_slug(kind: &str, v: &str) -> Result<(), GhError> {
    if valid_slug(v) {
        Ok(())
    } else {
        Err(GhError::Failed(format!("{kind} 不合法：{v:?}")))
    }
}

// ------------------------------------------------------------------ 登录状态

/// 登录状态（**不返回任何令牌字段**）。
///
/// 返回 `{ loggedIn, host, login, scopes, gitProtocol }`。
/// 判据：`gh auth status --json hosts` 的 `hosts.github.com` 里有条目才算登录
/// （实测未登录时退出码是 0、hosts 是空对象 —— 不能靠退出码判）。
pub fn auth_status() -> Result<Value, GhError> {
    let v = run_json(&[
        s("auth"),
        s("status"),
        s("--json"),
        s("hosts"),
        s("--hostname"),
        s(HOST),
    ])?;
    Ok(auth_status_from_value(&v))
}

/// 把 `gh auth status --json hosts` 的输出翻成 UC 的登录状态。
///
/// 单独抽出来是为了让单测验的**就是生产用的同一份解析**（用假 gh 的输出喂进来）。
pub fn auth_status_from_value(v: &Value) -> Value {
    let entries = v
        .get("hosts")
        .and_then(|h| h.get(HOST))
        .and_then(|a| a.as_array())
        .cloned()
        .unwrap_or_default();
    // 有多条时取 active 的那条；都没有 active 就取第一条。
    let pick = entries
        .iter()
        .find(|e| e.get("active").and_then(|b| b.as_bool()).unwrap_or(false))
        .or_else(|| entries.first())
        .cloned();
    match pick {
        None => json!({
            "loggedIn": false,
            "host": HOST,
            "login": "",
            "scopes": "",
            "gitProtocol": "",
        }),
        Some(e) => json!({
            "loggedIn": true,
            "host": HOST,
            "login": e.get("login").and_then(|x| x.as_str()).unwrap_or(""),
            "scopes": e.get("scopes").and_then(|x| x.as_str()).unwrap_or(""),
            "gitProtocol": e.get("gitProtocol").and_then(|x| x.as_str()).unwrap_or(""),
            // ⚠️ tokenSource / token 一律不往外带：署名与前端都不需要凭据。
        }),
    }
}

/// 退出本机 GitHub CLI 登录态（`gh auth logout --hostname github.com`）。
///
/// 非交互式执行：通过 piped stdin 传入 `Y\n` 自动确认，超时 15 秒。
/// 若旧版 `gh`（< 2.40）不支持 `--user` 参数，自动回退为不带 `--user` 重试一次。
pub fn auth_logout() -> Result<Value, GhError> {
    let bin = resolve_gh_bin();
    let cur = auth_status().unwrap_or_else(|_| json!({ "loggedIn": false, "login": "" }));
    let logged_in = cur.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false);
    let login = cur.get("login").and_then(|s| s.as_str()).unwrap_or("").trim().to_string();
    if !logged_in {
        return Ok(json!({ "loggedOut": true, "alreadyLoggedOut": true }));
    }

    let user_arg = if !login.is_empty() && valid_slug(&login) {
        Some(login.as_str())
    } else {
        None
    };

    let mut result = run_logout_cmd(&bin, user_arg)?;
    if !result.0 && user_arg.is_some() && result.1.to_ascii_lowercase().contains("unknown flag") {
        result = run_logout_cmd(&bin, None)?;
    }

    if !result.0 {
        // 若实际已经退出登录，按成功处理
        let after = auth_status().unwrap_or_else(|_| json!({ "loggedIn": false }));
        if !after.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false) {
            return Ok(json!({ "loggedOut": true }));
        }
        return Err(GhError::Failed(if result.1.is_empty() {
            "退出 GitHub 登录失败".to_string()
        } else {
            result.1
        }));
    }

    Ok(json!({ "loggedOut": true }))
}

fn run_logout_cmd(bin: &str, user: Option<&str>) -> Result<(bool, String), GhError> {
    use std::io::Write;
    let mut cmd = Command::new(bin);
    cmd.args(["auth", "logout", "--hostname", HOST]);
    if let Some(u) = user {
        cmd.args(["--user", u]);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }

    let mut child = cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            GhError::NotInstalled(format!("找不到 gh 可执行文件（{bin}）"))
        } else {
            GhError::Failed(format!("启动 gh auth logout 失败：{e}"))
        }
    })?;

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"Y\n");
    }

    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(GhError::Failed("退出 GitHub 登录超时".to_string()));
                }
                std::thread::sleep(Duration::from_millis(30));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(GhError::Failed(format!("等待 gh auth logout 失败：{e}")));
            }
        }
    }

    let out = child
        .wait_with_output()
        .map_err(|e| GhError::Failed(format!("读取 gh auth logout 输出失败：{e}")))?;
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let detail = if !stderr.is_empty() { stderr } else { stdout };
    Ok((out.status.success(), detail))
}

// ------------------------------------------------------------------ 仓库

const REPO_FIELDS: &str = "nameWithOwner,name,owner,isPrivate,isFork,parent,stargazerCount,forkCount,description,url,defaultBranchRef,pushedAt,updatedAt,isArchived,viewerPermission,viewerHasStarred,hasIssuesEnabled,primaryLanguage,licenseInfo,visibility";

const SEARCH_FIELDS: &str = "fullName,description,stargazersCount,forksCount,language,updatedAt,isPrivate,isFork,owner,url,license,openIssuesCount,visibility,pushedAt,defaultBranch";

/// 本人账号下能看到的仓库（联网且登录时才有）。
pub fn repo_list(limit: u32) -> Result<Value, GhError> {
    let limit = limit.clamp(1, 100);
    run_json(&[
        s("repo"),
        s("list"),
        format!("--limit={limit}"),
        s("--json"),
        s(REPO_FIELDS),
    ])
}

/// 代理感知的 GitHub 连通性探测（零外部依赖）。
///
/// 1. 先尝试直连 `api.github.com:443`（2 秒）；
/// 2. 若配置了 `HTTPS_PROXY`/`HTTP_PROXY`/`ALL_PROXY` 且代理端口可达，或已登录时走 `gh api zen`
///    轻量探活（6 秒，自动遵循 Windows 系统代理与环境变量代理），避免代理环境下被裸 TCP 误判离线。
pub fn probe_online(logged_in: bool) -> bool {
    if tcp_probe("api.github.com", 443, Duration::from_secs(2)) {
        return true;
    }
    if let Some((host, port)) = env_proxy_addr() {
        if tcp_probe(&host, port, Duration::from_millis(1500)) {
            return true;
        }
    }
    if logged_in {
        // gh 会自动走系统代理 / 环境变量代理；只要不是断网错误（哪怕限流或 403），网络就是通的
        match run_with(&resolve_gh_bin(), &[s("api"), s("zen")], 6) {
            Ok(_) => return true,
            Err(GhError::Offline(_) | GhError::NotInstalled(_)) => return false,
            Err(_) => return true,
        }
    }
    false
}

fn tcp_probe(host: &str, port: u16, timeout: Duration) -> bool {
    use std::net::ToSocketAddrs;
    let Ok(addrs) = (host, port).to_socket_addrs() else {
        return false;
    };
    for a in addrs.take(4) {
        if std::net::TcpStream::connect_timeout(&a, timeout).is_ok() {
            return true;
        }
    }
    false
}

fn env_proxy_addr() -> Option<(String, u16)> {
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"] {
        let Ok(raw) = std::env::var(key) else { continue };
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let rest = trimmed.split("://").nth(1).unwrap_or(trimmed);
        let authority = rest.split('/').next().unwrap_or(rest);
        let host_port = authority.rsplit('@').next().unwrap_or(authority);
        if let Some((h, p)) = host_port.rsplit_once(':') {
            if let Ok(port) = p.parse::<u16>() {
                let host = h.trim_matches(['[', ']']);
                if !host.is_empty() {
                    return Some((host.to_string(), port));
                }
            }
        }
    }
    None
}

/// GitHub 风格仓库搜索。
pub fn search_repos(query: &str, limit: u32) -> Result<Value, GhError> {
    let q = query.trim();
    if q.is_empty() {
        return Err(GhError::Failed("搜索词不能为空".to_string()));
    }
    let limit = limit.clamp(1, 50);
    run_json(&[
        s("search"),
        s("repos"),
        format!("--limit={limit}"),
        s("--json"),
        s(SEARCH_FIELDS),
        s("--"),
        q.to_string(),
    ])
}

/// 某个仓库的详情（外部仓库也用它）。
pub fn repo_view(owner: &str, name: &str) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    run_json(&[
        s("repo"),
        s("view"),
        format!("{owner}/{name}"),
        s("--json"),
        s(REPO_FIELDS),
    ])
}

pub fn release_tags(owner: &str, name: &str) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    let all = run_json(&[s("api"), format!("repos/{owner}/{name}/tags?per_page=100")])?;
    let tags: Vec<_> = all.as_array().into_iter().flatten()
        .filter_map(|tag| tag.get("name").and_then(Value::as_str)).collect();
    Ok(json!({ "tags": tags }))
}

pub fn release_view(owner: &str, name: &str, tag: &str) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    validate_release_tag(tag)?;
    run_json(&[
        s("release"), s("view"), s("--repo"), format!("{HOST}/{owner}/{name}"),
        s("--json"), s("url,isDraft"), s("--"), s(tag),
    ])
}

fn validate_release_tag(tag: &str) -> Result<(), GhError> {
    if tag.is_empty() || tag.len() > 255 || tag.starts_with('-')
        || tag.chars().any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(GhError::Failed("远端标签无效".into()));
    }
    Ok(())
}

#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseRequest {
    pub owner: String,
    pub name: String,
    pub login: String,
    pub tag: String,
    pub title: String,
    pub notes: String,
    pub assets: Vec<String>,
}

pub fn release_create(input: &ReleaseRequest) -> Result<Value, GhError> {
    let ReleaseRequest { owner, name, tag, login, title, notes, assets } = input;
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    validate_release_tag(tag)?;
    if title.is_empty() || title.len() > 1024 || notes.len() > 16000 || assets.len() > 20 {
        return Err(GhError::Failed("标题、说明或附件数量超出支持范围".into()));
    }
    let mut names = std::collections::HashSet::new();
    for asset in assets {
        let path = std::path::Path::new(asset);
        if !path.is_absolute() || asset.chars().any(|ch| ch.is_control() || "#*?[]".contains(ch))
            || !std::fs::metadata(path).is_ok_and(|meta| meta.is_file())
        {
            return Err(GhError::Failed("有附件路径无效或文件已不存在，请重新选择".into()));
        }
        let filename = path.file_name().map(|name| name.to_string_lossy().to_lowercase());
        if filename.is_none() || !names.insert(filename) {
            return Err(GhError::Failed("有同名附件，请重命名后重新选择".into()));
        }
    }
    let repo = repo_view(owner, name)?;
    if repo.get("isArchived").and_then(Value::as_bool) == Some(true)
        || !matches!(repo.get("viewerPermission").and_then(Value::as_str), Some("ADMIN" | "MAINTAIN" | "WRITE"))
    {
        return Err(GhError::Forbidden("当前账号在此仓库没有发布权限".into()));
    }
    let auth = auth_status()?;
    if login.is_empty() || auth.get("login").and_then(Value::as_str) != Some(login) {
        return Err(GhError::NotLoggedIn("GitHub 账号已变化，请重新打开发布预览".into()));
    }
    let mut args = vec![
        s("release"), s("create"), s("--repo"), format!("{HOST}/{owner}/{name}"),
        s("--verify-tag"), format!("--title={title}"), format!("--notes={notes}"), s("--"), tag.clone(),
    ];
    args.extend(assets.iter().cloned());
    let url = run_with(&resolve_gh_bin(), &args, 240)?;
    let url = url.trim();
    let expected_prefix = format!("https://github.com/{owner}/{name}/releases/tag/").to_ascii_lowercase();
    if !url.to_ascii_lowercase().starts_with(&expected_prefix) {
        return Err(GhError::Failed("没有收到可确认的发布地址，请先检查 GitHub 发布列表".into()));
    }
    Ok(json!({ "url": url }))
}

/// 远端仓库的提交图（**不克隆**，外部仓库独立画布用）。
///
/// 返回形状跟 `git::log_graph` 对齐：`{ commits:[{sha,short,parents,author,authorEmail,date,subject}], branches:[{name,head}], truncated }`，
/// 这样前端能直接复用同一套分支模型与布局。
///
/// - `limit == 0`：分页拉取全量提交（安全上限 20 页 = 2000 笔），只有真正触顶时才标 `truncated: true`；
/// - `limit > 0`：按上限截断并如实标记 `truncated`。
pub fn repo_graph(owner: &str, name: &str, limit: u32) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    const FULL_CAP: usize = 2000;
    const PER_PAGE: usize = 100;
    let target_cap: usize = if limit == 0 {
        FULL_CAP
    } else {
        (limit as usize).min(FULL_CAP)
    };

    // 1. 分页拉全部分支（最多 5 页 = 500 条分支）
    let mut out_branches: Vec<Value> = Vec::new();
    for page in 1..=5u32 {
        let branches = run_json(&[
            s("api"),
            format!("repos/{owner}/{name}/branches?per_page={PER_PAGE}&page={page}"),
        ])?;
        let Some(arr) = branches.as_array() else { break };
        for b in arr {
            let bname = b.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let head = b
                .get("commit")
                .and_then(|c| c.get("sha"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if bname.is_empty() {
                continue;
            }
            out_branches.push(json!({ "name": bname, "head": head }));
        }
        if arr.len() < PER_PAGE {
            break;
        }
    }

    // 2. 分页拉默认分支完整提交历史
    let mut out_commits: Vec<Value> = Vec::new();
    let mut known: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut truncated = false;
    let max_pages = ((target_cap + PER_PAGE - 1) / PER_PAGE).max(1) as u32;
    for page in 1..=max_pages {
        let commits = match run_json(&[
            s("api"),
            format!("repos/{owner}/{name}/commits?per_page={PER_PAGE}&page={page}"),
        ]) {
            Ok(v) => v,
            Err(e) if is_empty_repo_error(&e) => json!([]),
            Err(e) => return Err(e),
        };
        let Some(arr) = commits.as_array() else { break };
        let page_len = arr.len();
        for c in arr {
            if out_commits.len() >= target_cap {
                truncated = true;
                break;
            }
            if let Some(item) = push_commit_item(c) {
                if let Some(sha) = item.get("sha").and_then(|v| v.as_str()) {
                    if known.insert(sha.to_string()) {
                        out_commits.push(item);
                    }
                }
            }
        }
        if page_len < PER_PAGE {
            break;
        }
        if out_commits.len() >= target_cap {
            truncated = true;
            break;
        }
    }

    // 3. 补拉非默认分支的独有提交（最多 12 条分支、每分支最多 3 页，一旦连回 known 立刻停止）
    let mut extra_branches = 0usize;
    'branches: for b in &out_branches {
        if extra_branches >= 12 {
            break;
        }
        let Some(head) = b.get("head").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
            continue;
        };
        if known.contains(head) {
            continue;
        }
        extra_branches += 1;
        for page in 1..=3u32 {
            match run_json(&[
                s("api"),
                format!("repos/{owner}/{name}/commits?sha={head}&per_page={PER_PAGE}&page={page}"),
            ]) {
                Ok(v) => {
                    let Some(arr) = v.as_array() else { break };
                    let mut hit_known = false;
                    for c in arr {
                        if let Some(item) = push_commit_item(c) {
                            if let Some(sha) = item.get("sha").and_then(|x| x.as_str()) {
                                if known.contains(sha) {
                                    hit_known = true;
                                    break;
                                }
                                known.insert(sha.to_string());
                                out_commits.push(item);
                            }
                        }
                    }
                    if hit_known || arr.len() < PER_PAGE {
                        break;
                    }
                }
                Err(GhError::Offline(_) | GhError::RateLimited(_)) => {
                    truncated = true;
                    break 'branches;
                }
                Err(_) => {
                    truncated = true;
                    break;
                }
            }
        }
    }

    Ok(json!({
        "owner": owner,
        "name": name,
        "commits": out_commits,
        "branches": out_branches,
        "truncated": truncated,
        "limit": if limit == 0 { out_commits.len() as u32 } else { limit },
    }))
}

/// 远端单笔提交详情与文件级红绿 Diff（`GET /api/github/repo/commit`）。
pub fn repo_commit(owner: &str, name: &str, sha: &str) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    let sha = sha.trim();
    if sha.len() < 4 || sha.len() > 40 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(GhError::Failed(format!("sha 不是合法的提交号：{sha:?}")));
    }
    let c = run_json(&[s("api"), format!("repos/{owner}/{name}/commits/{sha}")])?;
    let full_sha = c.get("sha").and_then(|v| v.as_str()).unwrap_or(sha);
    let commit = c.get("commit");
    let author = commit
        .and_then(|x| x.get("author"))
        .and_then(|a| a.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let email = commit
        .and_then(|x| x.get("author"))
        .and_then(|a| a.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let date = commit
        .and_then(|x| x.get("author"))
        .and_then(|a| a.get("date"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let message = commit
        .and_then(|x| x.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let mut lines = message.lines();
    let subject = lines.next().unwrap_or("").to_string();
    let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    let parents: Vec<String> = c
        .get("parents")
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.get("sha").and_then(|x| x.as_str()).map(|x| x.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let stats = c.get("stats");
    let additions = stats.and_then(|s| s.get("additions")).and_then(|v| v.as_u64()).unwrap_or(0);
    let deletions = stats.and_then(|s| s.get("deletions")).and_then(|v| v.as_u64()).unwrap_or(0);
    let total = stats.and_then(|s| s.get("total")).and_then(|v| v.as_u64()).unwrap_or(additions + deletions);
    let files: Vec<Value> = c
        .get("files")
        .and_then(|f| f.as_array())
        .map(|arr| {
            arr.iter()
                .map(|f| {
                    json!({
                        "filename": f.get("filename").and_then(|v| v.as_str()).unwrap_or(""),
                        "previousFilename": f.get("previous_filename").and_then(|v| v.as_str()),
                        "status": f.get("status").and_then(|v| v.as_str()).unwrap_or("modified"),
                        "additions": f.get("additions").and_then(|v| v.as_u64()).unwrap_or(0),
                        "deletions": f.get("deletions").and_then(|v| v.as_u64()).unwrap_or(0),
                        "changes": f.get("changes").and_then(|v| v.as_u64()).unwrap_or(0),
                        "patch": f.get("patch").and_then(|v| v.as_str()).unwrap_or(""),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    Ok(json!({
        "sha": full_sha,
        "short": full_sha.chars().take(7).collect::<String>(),
        "author": author,
        "authorEmail": email,
        "date": date,
        "subject": subject,
        "body": body,
        "parents": parents,
        "htmlUrl": c.get("html_url").and_then(|v| v.as_str()).unwrap_or(""),
        "stats": {
            "additions": additions,
            "deletions": deletions,
            "total": total,
        },
        "files": files,
    }))
}

/// 空远端仓库调用 `/commits` 时 GitHub API 返回 HTTP 409 ("Git Repository is empty.")。
fn is_empty_repo_error(e: &GhError) -> bool {
    let low = e.message().to_lowercase();
    low.contains("git repository is empty") || low.contains("http 409")
}

/// 把 GitHub 的 commit 对象转成画布用的提交形状（`log_graph` 同款）。
fn push_commit_item(c: &Value) -> Option<Value> {
    let sha = c.get("sha").and_then(|v| v.as_str()).filter(|s| !s.is_empty())?;
    let parents: Vec<String> = c
        .get("parents")
        .and_then(|p| p.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|p| p.get("sha").and_then(|x| x.as_str()).map(|x| x.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let commit = c.get("commit");
    let author = commit
        .and_then(|x| x.get("author"))
        .and_then(|a| a.get("name"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let email = commit
        .and_then(|x| x.get("author"))
        .and_then(|a| a.get("email"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let date = commit
        .and_then(|x| x.get("author"))
        .and_then(|a| a.get("date"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let message = commit
        .and_then(|x| x.get("message"))
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let subject = message.lines().next().unwrap_or("").to_string();
    Some(json!({
        "sha": sha,
        "short": sha.chars().take(7).collect::<String>(),
        "parents": parents,
        "author": author,
        "authorEmail": email,
        "date": date,
        "subject": subject,
    }))
}

// ------------------------------------------------------------------ 本地仓库 ↔ 远端

/// 把 remote URL 归一化成 `(host, owner, name)`。
///
/// 口径（设计说明第 5 节）：**按 remote URL 认成同一库，不按路径** ——
/// 去 `.git` 后缀、协议差异（https / ssh / git / scp 形式）、大小写。
///
/// 认不出来就返回 `None`，不猜。
pub fn normalize_remote_url(url: &str) -> Option<(String, String, String)> {
    let u = url.trim();
    if u.is_empty() {
        return None;
    }

    let (host, path) = if let Some(rest) = u.strip_prefix("git@") {
        // scp 形式：git@github.com:owner/name.git
        let (h, p) = rest.split_once(':')?;
        (h.to_string(), p.to_string())
    } else if let Some(idx) = u.find("://") {
        let rest = &u[idx + 3..];
        let (authority, p) = rest.split_once('/')?;
        // authority 可能是 git@host 或 host:port
        let h = authority.rsplit('@').next().unwrap_or(authority);
        let h = h.split(':').next().unwrap_or(h);
        (h.to_string(), p.to_string())
    } else {
        return None;
    };

    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let path = path.trim_end_matches('/');
    let mut it = path.split('/');
    let owner = it.next()?.to_string();
    let name = it.next()?.to_string();
    if !valid_slug(&owner) || !valid_slug(&name) {
        return None;
    }
    Some((host.to_lowercase(), owner, name))
}

/// 一个本地仓库的 remote 列表（带归一化结果）。
///
/// 只读 `git remote -v`，不联网、不碰工作区。
pub fn repo_remotes(repo: &std::path::Path) -> Vec<Value> {
    let raw = match crate::git::git(repo, &["remote".to_string(), "-v".to_string()]) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };
    let mut seen: Vec<String> = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    for line in raw.lines() {
        // `origin\thttps://github.com/o/n.git (fetch)`
        let mut parts = line.split_whitespace();
        let Some(name) = parts.next() else { continue };
        let Some(url) = parts.next() else { continue };
        if seen.iter().any(|s| s == name) {
            continue; // fetch / push 两行只留一行
        }
        seen.push(name.to_string());
        let norm = normalize_remote_url(url);
        out.push(json!({
            "name": name,
            "url": url,
            "host": norm.as_ref().map(|n| n.0.clone()),
            "owner": norm.as_ref().map(|n| n.1.clone()),
            "repo": norm.as_ref().map(|n| n.2.clone()),
            "isGitHub": norm.as_ref().map(|n| n.0 == HOST).unwrap_or(false),
        }));
    }
    out
}

// ------------------------------------------------------------------ PR / Issue

const PR_LIST_FIELDS: &str = "number,title,author,headRefName,headRepository,headRepositoryOwner,baseRefName,isCrossRepository,state,isDraft,createdAt,updatedAt,url,mergeable,reviewDecision";

const PR_VIEW_FIELDS: &str = "number,title,author,headRefName,headRepository,headRepositoryOwner,baseRefName,isCrossRepository,state,isDraft,createdAt,updatedAt,url,mergeable,reviewDecision,body,additions,deletions,changedFiles,labels,headRefOid,baseRefOid,maintainerCanModify,closed,closedAt,mergedAt";

const ISSUE_LIST_FIELDS: &str = "number,title,author,state,createdAt,updatedAt,url,labels";

const ISSUE_VIEW_FIELDS: &str = "number,title,author,state,createdAt,updatedAt,url,labels,body,assignees,stateReason";

/// PR 列表。
///
/// `state`：`open` / `closed` / `all`。
/// 「同仓分支还是 Fork」靠返回里的 `isCrossRepository` + `headRepository.nameWithOwner` 区分，
/// 源和目标由 `headRefName` / `baseRefName` 给出（#4720：PR 要明确源和目标）。
pub fn pr_list(owner: &str, name: &str, state: &str, limit: u32) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    let st = match state {
        "closed" | "all" | "open" => state,
        _ => "open",
    };
    let limit = limit.clamp(1, 100);
    run_json(&[
        s("pr"),
        s("list"),
        s("-R"),
        format!("{owner}/{name}"),
        s("--state"),
        s(st),
        format!("--limit={limit}"),
        s("--json"),
        s(PR_LIST_FIELDS),
    ])
}

/// 单个 PR 的详情。
pub fn pr_view(owner: &str, name: &str, number: u64) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    if number == 0 {
        return Err(GhError::Failed("PR 编号要正整数".to_string()));
    }
    run_json(&[
        s("pr"),
        s("view"),
        number.to_string(),
        s("-R"),
        format!("{owner}/{name}"),
        s("--json"),
        s(PR_VIEW_FIELDS),
    ])
}

/// Issue 列表（**不带评论正文** —— 实测 `comments` 字段会把整段评论全拉回来，列表页不需要）。
pub fn issue_list(owner: &str, name: &str, state: &str, limit: u32) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    let st = match state {
        "closed" | "all" | "open" => state,
        _ => "open",
    };
    let limit = limit.clamp(1, 100);
    run_json(&[
        s("issue"),
        s("list"),
        s("-R"),
        format!("{owner}/{name}"),
        s("--state"),
        s(st),
        format!("--limit={limit}"),
        s("--json"),
        s(ISSUE_LIST_FIELDS),
    ])
}

/// 单个 Issue 的详情。
pub fn issue_view(owner: &str, name: &str, number: u64) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    if number == 0 {
        return Err(GhError::Failed("Issue 编号要正整数".to_string()));
    }
    run_json(&[
        s("issue"),
        s("view"),
        number.to_string(),
        s("-R"),
        format!("{owner}/{name}"),
        s("--json"),
        s(ISSUE_VIEW_FIELDS),
    ])
}

// ------------------------------------------------------------------ 写操作

/// Star / 取消 Star（**写操作**，前端必须先二次确认）。
///
/// GitHub 这两个接口成功时返回 204、没有正文，所以这里不解析 JSON。
pub fn set_star(owner: &str, name: &str, on: bool) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    let method = if on { "PUT" } else { "DELETE" };
    run(&[
        s("api"),
        s("-X"),
        s(method),
        format!("/user/starred/{owner}/{name}"),
    ])?;
    Ok(json!({ "owner": owner, "name": name, "starred": on }))
}

/// Fork 到本人账号（**写操作**，前端必须先二次确认）。
///
/// `clone=false`：不自动克隆、也不加 remote —— 克隆是用户自己的决定。
/// 返回 gh 的原始输出（里面有新仓库地址），结构化信息由前端再调 `repo_view` 拿。
pub fn fork(owner: &str, name: &str) -> Result<Value, GhError> {
    check_slug("owner", owner)?;
    check_slug("name", name)?;
    let raw = run(&[
        s("repo"),
        s("fork"),
        format!("{owner}/{name}"),
        s("--clone=false"),
    ])?;
    Ok(json!({ "owner": owner, "name": name, "output": raw }))
}

// ------------------------------------------------------------------ 登录会话

/// 一次登录会话。
#[derive(Debug, Clone)]
pub struct LoginSession {
    pub id: u64,
    /// `pending`（等浏览器授权）/ `done` / `failed` / `cancelled`
    pub state: String,
    pub code: String,
    pub url: String,
    pub message: String,
    pub login: String,
    pub started_at_ms: i64,
}

impl LoginSession {
    fn snapshot(&self) -> Value {
        json!({
            "id": self.id,
            "state": self.state,
            "code": self.code,
            "url": self.url,
            "message": self.message,
            "login": self.login,
            "startedAtMs": self.started_at_ms,
        })
    }
}

/// 全局只放一个登录会话：重复点「登录」不会起两个 gh 进程。
pub type LoginSlot = Arc<Mutex<Option<LoginSession>>>;

/// 正在跑的 gh 登录进程（取消时要 kill）。
pub type LoginChild = Arc<Mutex<Option<(u64, Child)>>>;

fn now_ms() -> i64 {
    chrono::Local::now().timestamp_millis()
}

/// 登录会话 id：以毫秒为底、单调整数兜底，**同毫秒内也不重号**。
///
/// ⚠️ 2026-12-11 复审（M4）：原来直接 `now_ms() as u64`，两个请求落在同一毫秒就拿
/// 同一个 id —— 后台线程按 `sess.id == my_id` 做的隔离会失效（旧线程认领新会话）。
fn next_session_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let mut prev = LAST.load(Ordering::Relaxed);
    loop {
        let next = (now_ms() as u64).max(prev.saturating_add(1));
        match LAST.compare_exchange_weak(prev, next, Ordering::SeqCst, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => prev = seen,
        }
    }
}

/// 起进程失败 / 占位期间被取消时，把还没推进的占位会话撤掉（只撤自己的）。
fn clear_pending_session(slot: &LoginSlot, id: u64) {
    let mut g = slot.lock().unwrap();
    let mine = g.as_ref().map(|s| s.id == id && s.state == "pending").unwrap_or(false);
    if mine {
        *g = None;
    }
}

/// 从一行里取一次性码：`! One-time code (B5AA-5D39) copied to clipboard`
fn parse_code(line: &str) -> Option<String> {
    let key = "One-time code (";
    let i = line.find(key)? + key.len();
    let rest = &line[i..];
    let j = rest.find(')')?;
    let code = rest[..j].trim().to_string();
    if code.is_empty() {
        None
    } else {
        Some(code)
    }
}

/// 从一行里取授权 URL（第一个 https:// 起到行尾）。
fn parse_url(line: &str) -> Option<String> {
    let i = line.find("https://")?;
    let u = line[i..].trim().to_string();
    if u.is_empty() {
        None
    } else {
        Some(u)
    }
}

/// 当前登录账号的缓存（值 + 写入时刻 + 当时 hosts.yml 的修改时间）。
///
/// ⚠️ 定案 #4768①：原来只有 5 分钟 TTL，换号/退出后最长 5 分钟里
/// 署名还会记着旧账号。现在除了 TTL，还盯 `hosts.yml` 的**修改时间**
/// （只 stat，不读内容、不碰凭据）—— 用户在外面换号，这里立刻失效。
static LOGIN_CACHE: Mutex<Option<(String, std::time::Instant, Option<std::time::SystemTime>)>> =
    Mutex::new(None);

/// 供本地缓存复用：把缓存作废，让下一次读真去问 gh。
///
/// 登录发起、取消、以及一次登录有结论之后都调它 —— 那三个时刻账号一定可能变。
pub fn invalidate_login_cache() {
    let mut g = LOGIN_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    *g = None;
}

/// gh 的 hosts.yml 路径（只看元数据；**不读内容**，凭据连读都不读）。
fn hosts_path() -> Option<std::path::PathBuf> {
    use std::path::Path;
    if let Ok(dir) = std::env::var("GH_CONFIG_DIR") {
        if !dir.trim().is_empty() {
            return Some(Path::new(dir.trim()).join("hosts.yml"));
        }
    }
    #[cfg(windows)]
    {
        std::env::var("APPDATA")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|d| Path::new(&d).join("GitHub CLI").join("hosts.yml"))
    }
    #[cfg(not(windows))]
    {
        if let Ok(x) = std::env::var("XDG_CONFIG_HOME") {
            if !x.trim().is_empty() {
                return Some(Path::new(&x).join("gh").join("hosts.yml"));
            }
        }
        std::env::var("HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|h| Path::new(&h).join(".config").join("gh").join("hosts.yml"))
    }
}

/// hosts.yml 的修改时间（拿不到就是 None，不猜）。
fn hosts_stamp() -> Option<std::time::SystemTime> {
    std::fs::metadata(hosts_path()?).ok()?.modified().ok()
}

/// 当前登录的 GitHub 账号（署名记录用），带缓存。
///
/// ⚠️ 定案 #4698：本人 Git 操作的署名由后端记录账号标识（**只存标识，不存凭据**）。
/// 写记录是低频操作，但每次都跑一遍 `gh auth status` 也没必要 —— 缓存 5 分钟；
/// 缓存失效条件（#4768①）：超过 5 分钟、或 `hosts.yml` 变过（换号/退出/重登）、
/// 或明确调了 `invalidate_login_cache()`（登录流程的三个时刻）。
/// 失败/未登录返回空串（记录里就不加这个字段，不编）。
pub fn current_login_cached() -> String {
    use std::time::{Duration, Instant};

    const TTL: Duration = Duration::from_secs(300);
    let stamp = hosts_stamp();
    {
        let g = LOGIN_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((val, at, seen)) = g.as_ref() {
            if at.elapsed() < TTL && *seen == stamp {
                return val.clone();
            }
        }
    }
    let login = auth_status()
        .ok()
        .and_then(|v| {
            if v.get("loggedIn").and_then(|b| b.as_bool()).unwrap_or(false) {
                v.get("login").and_then(|x| x.as_str()).map(|s| s.to_string())
            } else {
                None
            }
        })
        .unwrap_or_default();
    {
        let mut g = LOGIN_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        *g = Some((login.clone(), Instant::now(), stamp));
    }
    login
}

/// 发起登录：起 `gh auth login --web`，把一次性码和授权 URL 读出来给前端。
///
/// 已有一个 pending 会话就直接返回它（不重复起进程）；有新请求而旧进程还挂着，先杀掉。
///
/// ⚠️ 已知副作用：gh 会把一次性码**复制到用户剪贴板**（`--clipboard=false` 实测会让登录直接失败）。
///
/// ⚠️ 2026-12-10 R2 复审核查修的三处：
///   1. **锁只在自己读写会话时持有** —— 原来整个函数从开头到尾都握着 slot 锁，
///      期间 `/login/status` 会被堵住（前端轮询直接卡死）。
///   2. **等授权有上限**（`LOGIN_TIMEOUT_SECS`）—— 原来只定义了常量没用上，
///      用户永远不授权就永远是 pending，状态锁被长期占用。
///   3. **stderr 按字节读**（`read_until`）再 lossy 转字符串 —— 原来用 `lines()`，
///      遇到非 UTF-8 输出会直接退出循环、丢掉后面的码。
pub fn login_start(slot: &LoginSlot, child_slot: &LoginChild) -> Result<Value, GhError> {
    // 新一次登录：账号可能要变，署名缓存先作废
    invalidate_login_cache();

    // 短锁：看一眼有没有在跑的，没有就**当场占位**再放锁
    //
    // ⚠️ 2026-12-11 复审（M4）：原来"检查完就放锁、起完进程才写 pending"，
    //    两个并发请求会双双通过检查各起一个 `gh auth login`。占位和检查现在同一把锁。
    let session_id = next_session_id();
    {
        let mut g = slot.lock().unwrap();
        if let Some(existing) = g.as_ref() {
            if existing.state == "pending" {
                return Ok(existing.snapshot());
            }
        }
        *g = Some(LoginSession {
            id: session_id,
            state: "pending".to_string(),
            code: String::new(),
            url: String::new(),
            message: "正在唤起 gh 登录…".to_string(),
            login: String::new(),
            started_at_ms: now_ms(),
        });
    }

    let bin = resolve_gh_bin();
    let mut cmd = Command::new(&bin);
    crate::git::hide_window(&mut cmd);
    let mut child = match cmd
        .args([
            "auth",
            "login",
            "--hostname",
            HOST,
            "--git-protocol",
            "https",
            "--web",
        ])
        .stdin(Stdio::null())
        // stdout 用不到（实测提示全走 stderr），直接丢掉，免得管道写满卡住。
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            clear_pending_session(slot, session_id);
            return Err(GhError::NotInstalled(format!(
                "跑 {bin} 失败（机器上可能没有 gh）：{e}"
            )));
        }
    };

    let stderr = match child.stderr.take() {
        Some(s) => s,
        None => {
            clear_pending_session(slot, session_id);
            let _ = child.kill();
            let _ = child.wait();
            return Err(GhError::Failed("拿不到 gh 的 stderr".to_string()));
        }
    };

    // ⚠️ 2026-12-10 收口复审（#4749）：子进程槽要连**会话 id** 一起存 ——
    // 旧线程用 as_mut() 拿到的是「槽里当前那个 child」，新会话起来后会拿到**新的**
    // 并 try_wait/kill 它（旧任务把新任务的子进程取走）。按 id 认领才安全。
    // 旧的登录进程（如果有）先收掉，别留两个抢状态
    {
        let mut cg = child_slot.lock().unwrap();
        // A cancelled spawn may finish after a newer login has reserved its
        // slot. Validate under the child->session lock order before replacing.
        let g=slot.lock().unwrap();
        if !g.as_ref().is_some_and(|s|s.id==session_id && s.state=="pending") {
            let snapshot=g.as_ref().map(|s|s.snapshot()).unwrap_or(json!({"state":"none"}));
            drop(g);
            drop(cg);
            let _=child.kill();
            let _=child.wait();
            return Ok(snapshot);
        }
        if let Some((_, mut old)) = cg.take() {
            let _ = old.kill();
            let _ = old.wait();
        }
        *cg = Some((session_id, child));
    }

    let session = LoginSession {
        id: session_id,
        state: "pending".to_string(),
        code: String::new(),
        url: String::new(),
        message: String::new(),
        login: String::new(),
        started_at_ms: now_ms(),
    };
    {
        let mut g = slot.lock().unwrap();
        // 占位期间被取消 / 被新请求取代：别覆盖那个状态，也别把子进程留着
        let replaced = g
            .as_ref()
            .map(|s| s.id != session_id || s.state != "pending")
            .unwrap_or(false);
        if replaced {
            let nxt = g.as_ref().map(|s| s.snapshot()).unwrap_or(json!({ "state": "none" }));
            drop(g);
            let mut cg = child_slot.lock().unwrap();
            if let Some((id, mut c)) = cg.take() {
                if id == session_id {
                    let _ = c.kill();
                    let _ = c.wait();
                } else {
                    *cg = Some((id, c));
                }
            }
            return Ok(nxt);
        }
        *g = Some(session.clone());
    }

    // ⚠️ 2026-12-10 R3 复审：只允许一个有效登录流程 ——
    //    后台线程收尾时要认自己的会话 id，已被新会话取代就整段丢弃（旧回调不许覆盖新会话）。
    let my_id = session.id;
    let slot_bg = slot.clone();
    let child_bg = child_slot.clone();
    std::thread::spawn(move || {
        // 读 stderr：字节读 + lossy，非 UTF-8 不会中断；读到的尾巴单独留给失败提示
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        // 读线程只借用会话的一份克隆，外层后面还要用 slot_bg 定状态
        let slot_reader = slot_bg.clone();
        std::thread::spawn(move || {
            let mut rd = BufReader::new(stderr);
            let mut tail: Vec<u8> = Vec::new();
            let mut line: Vec<u8> = Vec::new();
            loop {
                line.clear();
                match rd.read_until(b'\n', &mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(&line).to_string();
                        let parsed_code = parse_code(&text);
                        let parsed_url = parse_url(&text);
                        if parsed_code.is_some() || parsed_url.is_some() {
                            if let Some(sess) = slot_reader.lock().unwrap().as_mut() {
                                if sess.id == my_id {
                                    if let Some(c) = parsed_code {
                                        sess.code = c;
                                    }
                                    if let Some(u) = parsed_url {
                                        sess.url = u;
                                    }
                                }
                            }
                        }
                        tail.extend_from_slice(&line);
                        // 只留尾部，别让长输出把内存吃满
                        if tail.len() > 4000 {
                            let cut = tail.len() - 2000;
                            tail = tail[cut..].to_vec();
                        }
                    }
                    Err(_) => break,
                }
            }
            let _ = tx.send(tail);
        });

        // 等进程结束或超时（每次只短暂拿锁，别把 /login/status 堵住）
        let deadline = Instant::now() + Duration::from_secs(LOGIN_TIMEOUT_SECS);
        let mut timed_out = false;
        let mut exited = false;
        loop {
            let running = {
                let mut cg = child_bg.lock().unwrap();
                match cg.as_mut() {
                    Some((id, c)) if *id == my_id => match c.try_wait() {
                        Ok(Some(_)) => false,
                        Ok(None) => true,
                        Err(_) => false,
                    },
                    // 槽里已经换成新会话的进程 → 本线程直接退出，不碰它
                    _ => false,
                }
            };
            if !running {
                exited = true;
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                // 只杀自己那一轮的子进程
                if let Some((id, c)) = child_bg.lock().unwrap().as_mut() {
                    if *id == my_id {
                        let _ = c.kill();
                    }
                }
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }

        // 收尾：拿残留输出（最多等 1 秒，孙进程可能还占着管道）
        let tail = String::from_utf8_lossy(&rx.recv_timeout(Duration::from_secs(1)).unwrap_or_default())
            .to_string();
        {
            let mut cg = child_bg.lock().unwrap_or_else(|e| e.into_inner());
            match cg.take() {
                Some((id, mut c)) if id == my_id => {
                    if timed_out {
                        let _ = c.kill();
                    }
                    let _ = c.wait();
                }
                // 已经是别人的子进程：放回槽里，别动它
                Some((id, c)) => {
                    *cg = Some((id, c));
                }
                None => {}
            }
        }

        // 判成功：**只查一次** auth_status，登录态和账号都用这一份结果
        // ⚠️ #4768①：原来查两次（判登录 + 取账号），两次之间换号/掉线就会得到
        // 「已登录但账号是空的」这种自相矛盾的结果。
        let status = auth_status().ok();
        let logged_in = status
            .as_ref()
            .and_then(|v| v.get("loggedIn").and_then(|b| b.as_bool()))
            .unwrap_or(false);
        let login = status
            .as_ref()
            .and_then(|v| v.get("login").and_then(|x| x.as_str()))
            .unwrap_or("")
            .to_string();
        // 账号可能刚变：署名缓存立刻作废（不管这次成功还是失败都作废，
        // 失败也可能是用户在别处换了号）
        invalidate_login_cache();

        let mut g = slot_bg.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(sess) = g.as_mut() {
            // 这个线程已经被新会话取代 —— 不要覆盖新会话的状态
            if sess.id != my_id {
                return;
            }
            // 取消优先：用户已经点了取消就别被后来的结果覆盖
            if sess.state == "cancelled" {
                return;
            }
            if timed_out {
                sess.state = "failed".to_string();
                sess.message = format!("等授权超时（{} 秒），已结束这次登录，可以重试。", LOGIN_TIMEOUT_SECS);
            } else if logged_in {
                sess.state = "done".to_string();
                sess.login = login;
            } else if exited {
                sess.state = "failed".to_string();
                sess.message = if tail.trim().is_empty() {
                    "登录没完成".to_string()
                } else {
                    truncate(tail.trim(), 500)
                };
            } else {
                sess.state = "failed".to_string();
                sess.message = "登录进程异常结束".to_string();
            }
        }
    });

    Ok(session.snapshot())
}

/// 登录会话现状。
pub fn login_status(slot: &LoginSlot) -> Value {
    let g = slot.lock().unwrap_or_else(|e| e.into_inner());
    match g.as_ref() {
        Some(sess) => sess.snapshot(),
        None => json!({ "state": "none" }),
    }
}

/// 取消登录：杀掉 gh 进程，会话标成 `cancelled`。
pub fn login_cancel(slot: &LoginSlot, child_slot: &LoginChild) -> Value {
    // 取消也算一次状态变动：别让署名缓存继续拿着旧账号
    invalidate_login_cache();

    let mut cg = child_slot.lock().unwrap_or_else(|e| e.into_inner());
    let mut g = slot.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sess) = g.as_mut() {
        if sess.state == "pending" {
            if let Some((id,c))=cg.as_mut() {
                if *id==sess.id {let _=c.kill();}
            }
            sess.state = "cancelled".to_string();
        }
        return sess.snapshot();
    }
    json!({ "state": "none" })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 一次性码解析：能认出来，且不会把括号外的东西带进来。
    #[test]
    fn parse_code_from_real_line() {
        let line = "! One-time code (B5AA-5D39) copied to clipboard";
        assert_eq!(parse_code(line).as_deref(), Some("B5AA-5D39"));
        assert_eq!(parse_code("Open this URL to continue"), None);
        assert_eq!(parse_code("One-time code ()"), None, "空码不算");
    }

    /// 授权 URL：从第一个 https:// 起到行尾。
    #[test]
    fn parse_url_from_real_line() {
        let line = "Open this URL to continue in your web browser: https://github.com/login/device";
        assert_eq!(
            parse_url(line).as_deref(),
            Some("https://github.com/login/device")
        );
        assert_eq!(parse_url("no url here"), None);
    }

    /// 未登录的判据来自实测文本和退出码 4。
    #[test]
    fn classify_not_logged_in() {
        let e = classify(Some(4), "To get started with GitHub CLI, please run:  gh auth login");
        assert!(matches!(e, GhError::NotLoggedIn(_)), "实测未登录文本要认出来");
        assert_eq!(e.code(), "gh-not-logged-in");
    }

    /// 断网不能被当成「远端没有」或「没登录」。
    #[test]
    fn classify_offline_and_forbidden() {
        let off = classify(Some(1), "dial tcp: lookup api.github.com: no such host");
        assert!(matches!(off, GhError::Offline(_)));
        assert_eq!(off.code(), "gh-offline");

        let forb = classify(Some(1), "GraphQL: Could not resolve to a Repository with the name 'x/y'.");
        assert!(matches!(forb, GhError::Forbidden(_)));

        let rate = classify(Some(1), "HTTP 429: API rate limit exceeded");
        assert!(matches!(rate, GhError::RateLimited(_)));

        let other = classify(Some(1), "something weird happened");
        assert!(matches!(other, GhError::Failed(_)), "认不出来就老实报失败");

        let rst = classify(Some(1), "read tcp 127.0.0.1:1234->127.0.0.1:7890: wsarecv: An existing connection was forcibly closed by the remote host.");
        assert!(matches!(rst, GhError::Offline(_)), "Windows 代理/连接重置应判离线");

        let empty = GhError::Failed("gh: Git Repository is empty. (HTTP 409)".into());
        assert!(is_empty_repo_error(&empty), "空仓库 409 应被识别");
    }

    /// slug 校验是安全边界：`--flag` 和 `../` 都要拒。
    #[test]
    fn slug_rejects_option_and_traversal() {
        assert!(valid_slug("cli"));
        assert!(valid_slug("octo-cat_1.0"));
        assert!(!valid_slug("--limit=999"), "以 - 开头会被 gh 当选项");
        assert!(!valid_slug("../etc"));
        assert!(!valid_slug("a/b"), "斜杠不能进单段");
        assert!(!valid_slug(""), "空串不行");
        assert!(!valid_slug(".hidden"));
    }

    /// 登录状态：未登录时 gh 退出码是 0、hosts 是空对象 —— 不能当登录。
    ///
    /// 用假 gh 验解析（#4720：验证用模拟响应，不碰真账号）。
    #[test]
    fn auth_status_reads_hosts_and_hides_token() {
        let dir = tempfile::tempdir().unwrap();
        let response = r#"{"hosts":{"github.com":[{"state":"success","active":true,"host":"github.com","login":"tester","tokenSource":"keyring","scopes":"repo","gitProtocol":"https"}]}}"#;
        #[cfg(windows)]
        let script = {
            let script = dir.path().join("fake-gh.cmd");
            std::fs::write(&script, format!("@echo off\r\necho {response}\r\n")).unwrap();
            script
        };
        #[cfg(unix)]
        let script = {
            use std::os::unix::fs::PermissionsExt;
            let script = dir.path().join("fake-gh");
            std::fs::write(&script, format!("#!/bin/sh\ncat <<'JSON'\n{response}\nJSON\n")).unwrap();
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700)).unwrap();
            script
        };
        let bin = script.to_string_lossy().to_string();

        // 直接验解析逻辑：hosts.github.com 有条目才算登录，且不外带 token 字段
        let raw = run_with(&bin, &["auth".into(), "status".into()], 10).unwrap();
        let v: Value = serde_json::from_str(&raw).unwrap();
        let entries = v["hosts"][HOST].as_array().cloned().unwrap_or_default();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["login"], "tester");
        // 真正的 auth_status 走 resolve_gh_bin；这里只断言「输出里带 tokenSource 但我们不外传」
        let out = auth_status_from_value(&v);
        assert_eq!(out["loggedIn"], true);
        assert_eq!(out["login"], "tester");
        assert!(out.get("tokenSource").is_none(), "令牌来源都不许外传");
        assert!(out.get("token").is_none(), "令牌不许外传");
    }

    /// 未登录：hosts 是空对象 ⇒ loggedIn=false。
    #[test]
    fn auth_status_empty_hosts_is_logged_out() {
        let v: Value = serde_json::from_str("{\"hosts\":{}}").unwrap();
        let out = auth_status_from_value(&v);
        assert_eq!(out["loggedIn"], false);
        assert_eq!(out["login"], "");
    }

    /// 大输出不能被当成卡死（gh 侧同样走并发排空）。
    ///
    /// 反判据：改回「先等进程退出再读管道」时，200KB 输出必超时变红。
    #[cfg(windows)]
    #[test]
    fn run_with_drains_large_output() {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("big-gh.cmd");
        std::fs::write(
            &script,
            "@echo off\r\nfor /L %%i in (1,1,20000) do @echo 0123456789\r\n",
        )
        .unwrap();
        let out = run_with(&script.to_string_lossy(), &[], 60).expect("大输出不该超时");
        assert!(out.len() > 200_000, "实际收到 {} 字节", out.len());
    }

    /// remote URL 归一化：同一个仓库的五种写法要认成同一个，认不出的不猜。
    #[test]
    fn normalize_remote_url_handles_all_forms() {
        let want = ("github.com".to_string(), "cli".to_string(), "cli".to_string());
        for u in [
            "https://github.com/cli/cli.git",
            "https://github.com/cli/cli",
            "https://github.com/cli/cli/",
            "https://github.com/cli/cli.git/",
            "http://GitHub.com/cli/cli.git",
            "git@github.com:cli/cli.git",
            "ssh://git@github.com/cli/cli.git",
            "ssh://git@github.com:22/cli/cli.git",
            "git://github.com/cli/cli.git",
        ] {
            assert_eq!(normalize_remote_url(u).as_ref(), Some(&want), "认不出：{u}");
        }
        // 认不出来就 None，不猜
        assert_eq!(normalize_remote_url(""), None);
        assert_eq!(normalize_remote_url("D:\\work\\repo"), None, "本地路径不是 remote");
        assert_eq!(normalize_remote_url("https://github.com/cli"), None, "只有一段不算仓库");
        // 非 github 的 host 照样能归一化（是不是 GitHub 由 isGitHub 判，不在这里丢信息）
        assert_eq!(
            normalize_remote_url("https://example.com/a/b"),
            Some(("example.com".to_string(), "a".to_string(), "b".to_string()))
        );
    }

    /// 非 github.com 的 remote 归一化得出 host，但 `isGitHub` 为 false。
    #[test]
    fn repo_remotes_marks_non_github() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let run = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(["-c", "init.defaultBranch=main"])
                .args(args)
                .current_dir(p)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?} 失败");
        };
        run(&["init"]);
        run(&["remote", "add", "origin", "https://github.com/cli/cli.git"]);
        run(&["remote", "add", "other", "git@gitlab.com:group/proj.git"]);

        let remotes = repo_remotes(p);
        assert_eq!(remotes.len(), 2, "fetch/push 两行只留一行");
        let origin = remotes.iter().find(|r| r["name"] == "origin").unwrap();
        assert_eq!(origin["owner"], "cli");
        assert_eq!(origin["repo"], "cli");
        assert_eq!(origin["isGitHub"], true);
        let other = remotes.iter().find(|r| r["name"] == "other").unwrap();
        assert_eq!(other["host"], "gitlab.com");
        assert_eq!(other["isGitHub"], false);
    }
}
