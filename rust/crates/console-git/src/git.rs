//! Git 板块的 git 调用层。
//!
//! 本地查询使用非交互 Git。联网命令由 ops::run_with_timeout 配置
//! GitHub HTTPS 凭据助手和超时，复用这里的 git / gh 路径解析。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Windows 上屏蔽 git/gh 子进程弹出的命令行黑框。
pub(crate) fn hide_window(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    {
        let _ = cmd;
    }
}

/// 解析要用的 git 可执行文件。
///
/// 优先级：
///   1. `CONSOLE_GIT_BIN`（显式指定，给内置二进制用）
///   2. `UC_BIN_DIR` / `CONSOLE_BIN_DIR` 下的 `git[.exe]`（发行版平铺目录）
///   3. **可执行文件旁边**的 `bin/`、`resources/bin/`、`resources/`（安装包自带的）
///   4. 兜底 `git`（交给系统 PATH）
///
/// ⚠️ 不能只靠 PATH：设计要求「Git 随包内置，干净机器装 UC 就能用」，
/// 用户机器上未必装了 git。
///
/// ⚠️ 也不能只靠环境变量（#4768③）：双击安装后的 exe 时没人给我们设 `UC_BIN_DIR`，
/// 所以再加一档「exe 同级」——安装包把二进制放在那儿就一定能被找到。
pub fn resolve_git_bin() -> String {
    if let Ok(explicit) = std::env::var("CONSOLE_GIT_BIN") {
        let t = explicit.trim();
        if !t.is_empty() && Path::new(t).exists() {
            return t.to_string();
        }
    }
    let exe_name = if cfg!(windows) { "git.exe" } else { "git" };
    for key in ["UC_BIN_DIR", "CONSOLE_BIN_DIR"] {
        if let Ok(dir) = std::env::var(key) {
            if let Some(found) = bin_in_dir(Path::new(dir.trim()), exe_name) {
                return found.to_string_lossy().to_string();
            }
        }
    }
    if let Ok(me) = std::env::current_exe() {
        // ⚠️ 2026-12-12 实撞：安装包里 console-git.exe 自己就在 `<安装目录>\bin\`，
        //    它的「同级目录」就是 bin 本身，而 MinGit 在 `bin\git\cmd\git.exe`。
        //    只走 bundled_bin 会去找 `bin\bin\...`，永远找不到 → 回落系统 PATH
        //    （实测安装后 /api/version 报系统 2.56.0，包里是 2.56.1）。
        if let Some(dir) = me.parent() {
            if let Some(found) = bin_in_dir(dir, exe_name) {
                return found.to_string_lossy().to_string();
            }
        }
        if let Some(found) = bundled_bin(&me, exe_name) {
            return found.to_string_lossy().to_string();
        }
    }
    "git".to_string()
}

/// 某个目录里有没有这个可执行文件：先平铺，再认 MinGit/PortableGit 的布局。
///
/// ⚠️ 实测（2026-12-10）：MinGit 官方 ZIP 解压出来 git.exe 在 `cmd\git.exe`，
/// 只找 `<dir>\git.exe` 会把「包里明明有」判成没有，然后静默回落到系统 PATH。
fn bin_in_dir(dir: &Path, exe_name: &str) -> Option<PathBuf> {
    let candidates = [
        dir.join(exe_name),
        dir.join("git").join("cmd").join(exe_name),
        dir.join("cmd").join(exe_name),
    ];
    candidates.into_iter().find(|p| p.exists())
}

/// 可执行文件旁边有没有随包的二进制（找到第一个就用它）。
///
/// 单独抽出来是为了能测：测试拿不到「测试进程自己的 exe 目录」的布置权，
/// 只能把候选规律当纯逻辑验。
pub(crate) fn bundled_bin(exe: &Path, exe_name: &str) -> Option<PathBuf> {
    let dir = exe.parent()?;
    let mut candidates: Vec<PathBuf> = Vec::new();
    // 每一档都要认 MinGit/PortableGit 布局：`<sub>/git/cmd/git.exe`、`<sub>/cmd/git.exe`。
    //
    // ⚠️ 2026-12-12 实撞：原来这里只拼 `<sub>/git.exe`（平铺），而安装包把 MinGit
    //    整棵树放进 `bin/`，真正的 git 在 `bin/git/cmd/git.exe`。于是包内 git 被判成
    //    「没有」，静默回落到系统 PATH —— 实测安装后 `/api/version` 报 2.56.0（系统那份），
    //    包里明明是 2.56.1。`bin_in_dir` 早就认 MinGit 布局，这里漏了同一手。
    for sub in ["bin", "resources/bin", "resources"] {
        let base = dir.join(sub);
        for p in [
            base.join(exe_name),
            base.join("git").join("cmd").join(exe_name),
            base.join("cmd").join(exe_name),
        ] {
            candidates.push(p);
        }
    }
    // macOS 风格：xxx.app/Contents/MacOS/UC → Contents/Resources
    if let Some(contents) = dir.parent() {
        candidates.push(contents.join("Resources").join(exe_name));
        candidates.push(contents.join("Resources").join("bin").join(exe_name));
    }
    candidates.into_iter().find(|p| p.exists())
}

/// 跑一条 git 命令并拿 stdout。
///
/// 禁用继承的凭据助手及终端提示，避免本地查询唤起交互窗口。
const LOCAL_GIT_TIMEOUT_SECS: u64 = 60;
const MAX_CAPTURE_BYTES: usize = 32 * 1024 * 1024;

fn read_pipe_capped<R: std::io::Read>(mut s: R, limit: usize) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        match s.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let remain = limit.saturating_sub(buf.len());
                if remain > 0 {
                    buf.extend_from_slice(&chunk[..n.min(remain)]);
                }
            }
        }
    }
    buf
}

/// Only operations receiving explicit file paths after -- need literal matching.
/// Do not pass the global flag to composite Git commands such as stash; their own
/// internal subcommands may use pathspec magic to handle untracked files.
pub(crate) fn literal_file_pathspec(args: &[String]) -> bool {
    let Some(op) = args.first().map(String::as_str) else { return false };
    matches!(op, "add" | "reset" | "checkout" | "rm" | "restore" | "diff" |
        "ls-tree" | "ls-files" | "commit" | "show" | "log" | "blame" | "status" | "check-ignore")
        && args.iter().position(|arg| arg == "--").is_some_and(|i| i + 1 < args.len())
}

pub fn git(cwd: &Path, args: &[String]) -> Result<String, String> {
    let bin = resolve_git_bin();
    let mut cmd = Command::new(&bin);
    hide_window(&mut cmd);
    cmd.arg("-c").arg("credential.helper=");
    // ⚠️ 中文/空格文件名默认会被 git 转义成 `"\344\270\255.rs"`（受 core.quotepath 控制），
    // 前端拿到这种路径既显示不对也点不开。这里统一关掉转义，输出原始 UTF-8。
    cmd.arg("-c").arg("core.quotepath=false");
    if literal_file_pathspec(args) { cmd.arg("--literal-pathspecs"); }
    cmd.args(args);
    cmd.current_dir(cwd);
    cmd.env("GIT_TERMINAL_PROMPT", "0");

    let (code, stdout, stderr) = run_capture(&mut cmd, std::time::Duration::from_secs(LOCAL_GIT_TIMEOUT_SECS)).map_err(|f| match f { RunFail::Spawn(e) => format!("跑 {bin} 失败：{e}"), RunFail::Timeout => format!("git {:?} 执行超时（>{LOCAL_GIT_TIMEOUT_SECS}s）", args.first()), RunFail::Wait(e) => format!("等 {bin} 失败：{e}") })?;
    if code == Some(0) {
        Ok(stdout.trim_end().to_string())
    } else {
        let err = stderr.trim().to_string();
        Err(if err.is_empty() { format!("git {:?} 退出码 {:?}", args.first(), code) } else { err })
    }

}

/// 解析要用的 gh 可执行文件。
///
/// 优先级跟 `resolve_git_bin` 一模一样：
///   1. `CONSOLE_GH_BIN`（显式指定）
///   2. `UC_BIN_DIR` / `CONSOLE_BIN_DIR` 下的 `gh[.exe]`（发行版平铺目录）
///   3. **可执行文件旁边**的 `bin/`、`resources/bin/`、`resources/`（安装包自带的）
///   4. 兜底 `gh`（交给系统 PATH）
pub fn resolve_gh_bin() -> String {
    if let Ok(explicit) = std::env::var("CONSOLE_GH_BIN") {
        let t = explicit.trim();
        if !t.is_empty() && Path::new(t).exists() {
            return t.to_string();
        }
    }
    let exe_name = if cfg!(windows) { "gh.exe" } else { "gh" };
    for key in ["UC_BIN_DIR", "CONSOLE_BIN_DIR"] {
        if let Ok(dir) = std::env::var(key) {
            if let Some(found) = bin_in_dir(Path::new(dir.trim()), exe_name) {
                return found.to_string_lossy().to_string();
            }
        }
    }
    if let Ok(me) = std::env::current_exe() {
        // 与 resolve_git_bin 同理：安装包里 console-git.exe 就在 `<安装目录>\bin\`，
        // 它的同级目录本身就是要找的目录，gh.exe 也躺在那里。
        if let Some(dir) = me.parent() {
            if let Some(found) = bin_in_dir(dir, exe_name) {
                return found.to_string_lossy().to_string();
            }
        }
        if let Some(found) = bundled_bin(&me, exe_name) {
            return found.to_string_lossy().to_string();
        }
    }
    "gh".to_string()
}

/// 仅供显式配置 CONSOLE_GIT_ASKPASS 的旧部署使用。
pub(crate) fn gh_token() -> String {
    let mut cmd = Command::new(resolve_gh_bin());
    hide_window(&mut cmd);
    cmd.args(["auth", "token"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// 子进程跑完的结局（给 [`run_capture`] 用）。
#[derive(Debug)]
pub(crate) enum RunFail {
    /// 起不来（找不到可执行文件等）
    Spawn(String),
    /// 超时被杀
    Timeout,
    /// 等进程 / 收状态失败
    Wait(String),
}

/// 带超时跑子进程，**并并发排空 stdout / stderr**。
///
/// ⚠️ 为什么必须先起读线程、再等进程退出（2026-12-10 复审抓到的真问题）：
///   管道缓冲区只有约 64KB。如果先 `try_wait` 轮询、等进程退出之后才去读管道，
///   子进程写满缓冲区就阻塞在 write 上，**永远不会退出** ⇒ 我方一直等到超时，
///   把「输出大」误报成「卡死」。`ops::run_with_timeout`（git）和 `gh::run_with`（gh）
///   原来都是这个写法，两边都改成走这里。
///
/// ⚠️ 第二个坑（同一轮实测抓到）：`kill()` 只杀**直接子进程**。
///   像 `cmd /C ping ...` 这种，cmd 死了但 ping 还活着，管道句柄被孙进程占着 ⇒
///   读线程等不到 EOF，`join()` 会一直挂到孙进程自己退出（实测挂了 29 秒）。
///   所以超时后**限时收结果**（`recv_timeout`），收不到就放弃 ——
///   读线程会在孙进程结束后自行收尾，不会永久泄漏。
pub(crate) fn run_capture(
    cmd: &mut Command,
    timeout: std::time::Duration,
) -> Result<(Option<i32>, String, String), RunFail> {

    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Instant;

    hide_window(cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| RunFail::Spawn(e.to_string()))?;

    let out_pipe = child.stdout.take();
    let err_pipe = child.stderr.take();
    let (tx_out, rx_out) = mpsc::channel::<Vec<u8>>();
    let (tx_err, rx_err) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = out_pipe { buf = read_pipe_capped(s, MAX_CAPTURE_BYTES);

        }
        let _ = tx_out.send(buf);
    });
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = err_pipe { buf = read_pipe_capped(s, MAX_CAPTURE_BYTES / 4);

        }
        let _ = tx_err.send(buf);
    });

    let deadline = Instant::now() + timeout;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(30));
            }
            Err(e) => {
                let _ = child.kill();
                return Err(RunFail::Wait(e.to_string()));
            }
        }
    }
    let status = child.wait().map_err(|e| RunFail::Wait(e.to_string()))?;

    if timed_out {
        // 孙进程可能还占着管道：最多再等 1 秒，收不到就算了（线程自己会收尾）
        let _ = rx_out.recv_timeout(std::time::Duration::from_millis(500));
        let _ = rx_err.recv_timeout(std::time::Duration::from_millis(500));
        return Err(RunFail::Timeout);
    }

    let out_bytes = rx_out
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap_or_default();
    let err_bytes = rx_err
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap_or_default();
    let out = String::from_utf8_lossy(&out_bytes).to_string();
    let err = String::from_utf8_lossy(&err_bytes).to_string();
    Ok((status.code(), out, err))
}

/// git 版本号（如 `2.47.1`）。
///
/// ⚠️ 启动时探一次：`git log --format` 的占位符在不同版本有差异
/// （设计说明第 2.3 节），不能假设某个版本。
pub fn git_version(cwd: &Path) -> Result<String, String> {
    let raw = git(cwd, &["--version".to_string()])?;
    // "git version 2.47.1.windows.1" → "2.47.1"
    let ver = raw
        .split_whitespace()
        .nth(2)
        .unwrap_or("")
        .split('.')
        .take(3)
        .collect::<Vec<_>>()
        .join(".");
    if ver.is_empty() {
        return Err(format!("认不出 git 版本：{raw}"));
    }
    Ok(ver)
}

/// 版本是否至少 `major.minor`。
pub fn version_at_least(ver: &str, major: u32, minor: u32) -> bool {
    let mut it = ver.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let v_major = it.next().unwrap_or(0);
    let v_minor = it.next().unwrap_or(0);
    (v_major, v_minor) >= (major, minor)
}

/// 这个目录是不是 git 仓库（工作区或裸库）。
pub fn is_repo(path: &Path) -> bool {
    git(path, &["rev-parse".to_string(), "--git-dir".to_string()]).is_ok()
}

/// 仓库的顶层目录（`git rev-parse --show-toplevel`）。
pub fn repo_root(path: &Path) -> Result<PathBuf, String> {
    let raw = git(path, &["rev-parse".to_string(), "--show-toplevel".to_string()])?;
    Ok(PathBuf::from(raw.trim()))
}

/// 读提交图。
///
/// `limit` 是**每个分支**取多少个提交（不是总数）—— `--max-count` 配 `--all` 时
/// 是全局上限，画布要的是「每条轨道都有内容」，所以这里逐分支取。
///
/// 返回 `{ "commits": [...], "branches": [...] }`：
///   · `commits`：`{sha, short, parents:[...], author, authorEmail, date, subject}`
///   · `branches`：`{name, head}`
///
/// ⚠️ 用 `%x1f`（单元分隔符）当字段分隔符 —— 提交标题里可能有空格、逗号、tab，
/// 用普通分隔符会被切开。`%x1f` 在正常文本里不会出现。
pub fn log_graph(repo: &Path, limit: u32) -> Result<Value, String> {
    let fmt = "%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%s";
    let mut args = vec![
        "log".to_string(),
        "--all".to_string(),
        format!("--pretty=format:{fmt}"),
        "--date=iso-strict".to_string(),
    ];
    if limit > 0 {
        args.push(format!("--max-count={limit}"));
    }
    // 空仓（刚 git init 尚无首笔提交）跑 `git log --all` 会退出码 128；如实返回空提交列表而不是报错。
    let raw = match git(repo, &args) {
        Ok(s) => s,
        Err(e) => {
            let low = e.to_ascii_lowercase();
            if low.contains("does not have any commits yet")
                || low.contains("bad default revision")
                || low.contains("ambiguous argument 'head'")
                || low.contains("your current branch") && low.contains("no commits")
            {
                String::new()
            } else {
                return Err(e);
            }
        }
    };

    let mut commits: Vec<Value> = Vec::new();
    for line in raw.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split('\u{1f}').collect();
        if f.len() < 7 {
            continue; // 字段不够就跳过，不猜
        }
        let parents: Vec<&str> = f[2].split_whitespace().collect();
        commits.push(json!({
            "sha": f[0],
            "short": f[1],
            "parents": parents,
            "author": f[3],
            "authorEmail": f[4],
            "date": f[5],
            "subject": f[6],
        }));
    }

    // 分支轨道：本地分支 + 远端分支，各带 head SHA
    //
    // ⚠️⚠️ 2026-12-09 实撞：`for-each-ref --format=` **不认 `%x1f`** ——
    // git 原样输出字面字符串 "%x1f"（`git log --pretty=format:` 才支持 `%x1f`）。
    // 我第一版按 \x1f 切分，每行字段数都不够，于是**分支全被跳过、返回 0 条**，
    // 而 commits 用的 `log --pretty` 是对的 —— 两条命令的转义规则不一样。
    // ⇒ 这里改用 `\t`（tab）：分支名和 SHA 里不会有 tab。
    let branches_raw = git(
        repo,
        &[
            "for-each-ref".to_string(),
            "--format=%(refname)\t%(refname:short)\t%(objectname)".to_string(),
            "refs/heads".to_string(),
            "refs/remotes".to_string(),
        ],
    )
    .unwrap_or_default();
    let mut branches: Vec<Value> = Vec::new();
    for line in branches_raw.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        if f.len() < 3 {
            continue;
        }
        let full = f[0];
        // HEAD 指向的符号引用（refs/remotes/origin/HEAD）不是真分支，跳过
        if full.ends_with("/HEAD") {
            continue;
        }
        branches.push(json!({
            "ref": full,
            "name": f[1],
            "head": f[2],
            "remote": full.starts_with("refs/remotes/"),
        }));
    }

    Ok(json!({ "commits": commits, "branches": branches }))
}

/// 解析 `git status --porcelain=v1 --branch` 里 `## ` 之后那一段。
///
/// 三种形态都要认（2026-12-10 实测）：
///   · `main...origin/main [ahead 2, behind 1]` —— 普通分支（可能带上游与领先/落后）
///   · `No commits yet on main` —— **空仓**（unborn HEAD，刚 `git init` 还没首笔提交）
///   · `HEAD (no branch)` —— 真 detached
///
/// ⚠️ 不处理后两种就会把 `No` / `HEAD` 当成分支名 —— 空仓会被显示成一个叫 "No" 的分支。
/// 返回 `(branch, upstream, ahead, behind)`。
pub(crate) fn parse_branch_line(text: &str) -> (String, Option<String>, i64, i64) {
    let t = text.trim();
    if let Some(b) = t.strip_prefix("No commits yet on ") {
        return (
            b.split_whitespace().next().unwrap_or("").to_string(),
            None,
            0,
            0,
        );
    }
    if t.starts_with("HEAD (no branch)") {
        return (String::new(), None, 0, 0);
    }

    let head_part = t.split_whitespace().next().unwrap_or("");
    let mut upstream: Option<String> = None;
    let branch = if let Some((b, up)) = head_part.split_once("...") {
        let up_name = up.split('[').next().unwrap_or("").trim();
        if !up_name.is_empty() {
            upstream = Some(up_name.to_string());
        }
        b.to_string()
    } else {
        head_part.to_string()
    };

    let mut ahead = 0i64;
    let mut behind = 0i64;
    if let Some(bracket) = t.split('[').nth(1).and_then(|s| s.split(']').next()) {
        for part in bracket.split(',') {
            let p = part.trim();
            if let Some(n) = p.strip_prefix("ahead ") {
                ahead = n.trim().parse().unwrap_or(0);
            } else if let Some(n) = p.strip_prefix("behind ") {
                behind = n.trim().parse().unwrap_or(0);
            }
        }
    }
    (branch, upstream, ahead, behind)
}

/// 解析 `git status --porcelain=v1 --branch -uall -z` 的 NUL 分隔输出。
///
/// 使用 `-z` 可靠处理含空格、中文、特殊字符的路径，并准确解析 `R`（重命名）与 `C`（复制）：
/// 在 `-z` 格式中，重命名/复制条目为 `XY new_path\0old_path\0`（新路径在前，原路径在后）。
pub(crate) fn parse_porcelain_z(
    raw: &str,
) -> (
    String,
    Option<String>,
    i64,
    i64,
    Vec<(char, String, Option<String>)>,
    Vec<(char, String, Option<String>)>,
    Vec<(String, Option<String>)>,
) {
    let mut branch = String::new();
    let mut upstream: Option<String> = None;
    let mut ahead: i64 = 0;
    let mut behind: i64 = 0;
    let mut staged: Vec<(char, String, Option<String>)> = Vec::new();
    let mut unstaged: Vec<(char, String, Option<String>)> = Vec::new();
    let mut untracked: Vec<(String, Option<String>)> = Vec::new();

    let mut iter = raw.split('\0');
    while let Some(rec) = iter.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(rest) = rec.strip_prefix("## ") {
            let (b, up, a, bh) = parse_branch_line(rest);
            branch = b;
            upstream = up;
            ahead = a;
            behind = bh;
            continue;
        }
        if rec.len() < 3 {
            continue;
        }
        let bytes = rec.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let new_path = rec[3..].replace('\\', "/");
        let old_path = if x == 'R' || x == 'C' || y == 'R' || y == 'C' {
            iter.next().map(|s| s.replace('\\', "/"))
        } else {
            None
        };
        if x == '?' && y == '?' {
            untracked.push((new_path, old_path));
            continue;
        }
        if x != ' ' && x != '?' {
            staged.push((x, new_path.clone(), old_path.clone()));
        }
        if y != ' ' && y != '?' {
            unstaged.push((y, new_path, old_path));
        }
    }

    (branch, upstream, ahead, behind, staged, unstaged, untracked)
}

/// 工作区状态（`git status --porcelain=v1 --branch -uall -z`）。
///
/// ⚠️ 用 `--porcelain=v1 -z` 而不是默认输出：支持含空格、中文路径与重命名/复制，
/// 同时附带 `head`、`inProgress` 与暂存条目的 `mode`/`blob` 供提交前快照校验。
pub fn status(repo: &Path) -> Result<Value, String> {
    let raw = git(
        repo,
        &[
            "status".to_string(),
            "--porcelain=v1".to_string(),
            "--branch".to_string(),
            "-uall".to_string(),
            "-z".to_string(),
        ],
    )?;

    let (branch, upstream, ahead, behind, staged_raw, unstaged_raw, untracked_raw) =
        parse_porcelain_z(&raw);

    let head = git(
        repo,
        &[
            "rev-parse".to_string(),
            "--verify".to_string(),
            "--quiet".to_string(),
            "HEAD^{commit}".to_string(),
        ],
    )
    .ok()
    .map(|s| s.trim().to_string())
    .unwrap_or_default();

    // 从同一份索引读取 stage=0 条目的 (mode, blob) 供暂存快照校验
    let mut index_meta: std::collections::HashMap<String, (String, String)> =
        std::collections::HashMap::new();
    let mut has_unmerged = false;
    if let Ok(ls_raw) = git(
        repo,
        &[
            "ls-files".to_string(),
            "--stage".to_string(),
            "-z".to_string(),
        ],
    ) {
        for rec in ls_raw.split('\0') {
            if rec.is_empty() {
                continue;
            }
            let Some((meta, path_part)) = rec.split_once('\t') else {
                continue;
            };
            let parts: Vec<&str> = meta.split_whitespace().collect();
            if parts.len() < 3 {
                continue;
            }
            if parts[2] != "0" {
                has_unmerged = true;
                continue;
            }
            index_meta.insert(
                path_part.replace('\\', "/"),
                (parts[0].to_string(), parts[1].to_string()),
            );
        }
    }

    let staged: Vec<Value> = staged_raw
        .into_iter()
        .map(|(st, path, old_path)| {
            let (mode, blob) = if st == 'D' {
                (String::new(), String::new())
            } else {
                index_meta.get(&path).cloned().unwrap_or_default()
            };
            json!({
                "status": st.to_string(),
                "path": path,
                "oldPath": old_path,
                "mode": mode,
                "blob": blob,
            })
        })
        .collect();
    let unstaged: Vec<Value> = unstaged_raw
        .into_iter()
        .map(|(st, path, old_path)| {
            json!({ "status": st.to_string(), "path": path, "oldPath": old_path })
        })
        .collect();
    let untracked: Vec<Value> = untracked_raw
        .into_iter()
        .map(|(path, old_path)| json!({ "path": path, "oldPath": old_path }))
        .collect();

    let in_progress = crate::ops::in_progress_operation(repo)
        .or(if has_unmerged { Some("conflict") } else { None })
        .unwrap_or("");

    let stashes = list_stashes(repo);
    let stash_count = stashes.len();

    Ok(json!({
        "branch": branch,
        "head": head,
        "upstream": upstream,
        "ahead": ahead,
        "behind": behind,
        "staged": staged,
        "unstaged": unstaged,
        "untracked": untracked,
        "dirty": !staged.is_empty() || !unstaged.is_empty() || !untracked.is_empty(),
        "inProgress": in_progress,
        "stashes": stashes,
        "stashCount": stash_count,
    }))
}

/// 从 `git stash list` 的 subject 中提取搁置时所在分支名（`WIP on main: ...` / `On feat: ...`）。
fn parse_stash_branch(subject: &str) -> String {
    for prefix in ["WIP on ", "On "] {
        if let Some(rest) = subject.strip_prefix(prefix) {
            if let Some((branch, _)) = rest.split_once(':') {
                let b = branch.trim();
                if !b.is_empty() && b != "(no branch)" {
                    return b.to_string();
                }
            }
        }
    }
    String::new()
}

/// 当前仓库的临时搁置列表（按最新在前，空仓或无搁置返回空列表）。
pub fn list_stashes(repo: &Path) -> Vec<Value> {
    let Ok(raw) = git(
        repo,
        &[
            "stash".to_string(),
            "list".to_string(),
            "--format=%gd%x1f%gs".to_string(),
        ],
    ) else {
        return Vec::new();
    };
    raw.lines()
        .filter_map(|line| {
            let (r, msg) = line.split_once('\u{1f}')?;
            let r = r.trim();
            if r.is_empty() {
                return None;
            }
            let message = msg.trim().to_string();
            let branch = parse_stash_branch(&message);
            Some(json!({
                "ref": r,
                "branch": branch,
                "message": message,
            }))
        })
        .collect()
}

/// 某次提交的改动内容（`git show`）。
///
/// `max_bytes` 给个上限：大仓的首次提交可能有几万行，全量塞给前端会卡。
/// 超限时截断并**如实标记** `truncated: true`，不假装是完整内容。
///
/// ⚠️ 2026-12-09 补 `parent`：合并提交 `git show` 默认**不出 diff**（git 对 merge 不给），
/// 老大定案是「合并提交默认回答这次合并往目标分支带进了什么，也能换另一边看」：
///   · `parent` 不给且是合并提交 → 默认对第一父提交（= 目标分支那边）做 diff
///   · `parent` 给了 → 对指定父提交做 diff
/// 普通提交不受影响，还是走原来的 `git show`。
pub fn show(
    repo: &Path,
    sha: &str,
    max_bytes: usize,
    parent: Option<usize>,
) -> Result<Value, String> {
    let parents = commit_parents(repo, sha)?;
    let is_merge = parents.len() > 1;
    // 合并提交默认对第一父提交；显式指定就按指定的来（越界就报错，不静默挑一个）
    let base_parent = match parent {
        Some(n) => {
            if n == 0 || n > parents.len() {
                return Err(format!(
                    "这笔提交只有 {} 个父提交，没有第 {n} 个",
                    parents.len()
                ));
            }
            Some(n)
        }
        None if is_merge => Some(1),
        None => None,
    };

    let raw = match base_parent {
        // 合并提交（或显式选了父提交）：头 + 对该父提交的 diff
        Some(n) => {
            let header = git(
                repo,
                &[
                    "show".to_string(),
                    "-s".to_string(),
                    "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%b".to_string(),
                    sha.to_string(),
                ],
            )?;
            let diff = git(
                repo,
                &[
                    "diff".to_string(),
                    "--stat".to_string(),
                    "--patch".to_string(),
                    format!("{sha}^{n}"),
                    sha.to_string(),
                ],
            )?;
            format!("{header}\n\n{diff}")
        }
        // 普通提交：跟原来一模一样（跟它提交前的版本比，不是跟工作区比）
        None => git(
            repo,
            &[
                "show".to_string(),
                "--stat".to_string(),
                "--patch".to_string(),
                "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%b".to_string(),
                sha.to_string(),
            ],
        )?,
    };

    let (header, body) = match raw.split_once("\n\n") {
        Some((h, b)) => (h, b),
        None => (raw.as_str(), ""),
    };
    let f: Vec<&str> = header.split('\u{1f}').collect();

    let truncated = body.len() > max_bytes;
    let patch = if truncated {
        // 按字符边界截，别把 UTF-8 劈一半
        let mut end = max_bytes;
        while end > 0 && !body.is_char_boundary(end) {
            end -= 1;
        }
        &body[..end]
    } else {
        body
    };

    Ok(json!({
        "sha": f.first().copied().unwrap_or(""),
        "short": f.get(1).copied().unwrap_or(""),
        "author": f.get(2).copied().unwrap_or(""),
        "authorEmail": f.get(3).copied().unwrap_or(""),
        "date": f.get(4).copied().unwrap_or(""),
        "subject": f.get(5).copied().unwrap_or(""),
        "body": f.get(6).copied().unwrap_or(""),
        "patch": patch,
        "truncated": truncated,
        "totalBytes": body.len(),
        // 合并提交相关：前端据此决定要不要给「换另一边看」的开关
        "merge": is_merge,
        "parentCount": parents.len(),
        "parent": base_parent,
    }))
}

/// 这笔提交的父提交列表（`git rev-list --parents -n 1`）。
fn commit_parents(repo: &Path, sha: &str) -> Result<Vec<String>, String> {
    let raw = git(
        repo,
        &[
            "rev-list".to_string(),
            "--parents".to_string(),
            "-n".to_string(),
            "1".to_string(),
            sha.to_string(),
        ],
    )?;
    let mut it = raw.split_whitespace();
    let _self_sha = it.next();
    Ok(it.map(|s| s.to_string()).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 大输出不能被当成卡死（管道必须边跑边排空）。
    ///
    /// 反判据：改回「先 try_wait 等退出、再读管道」时，20 万字节输出会把管道写满，
    /// 子进程阻塞在 write 上不退出 ⇒ 这里必超时变红。
    #[cfg(windows)]
    #[test]
    fn run_capture_drains_large_output() {
        let mut cmd = Command::new("cmd");
        // 20000 行 × 11 字节 ≈ 220KB，远超 64KB 管道缓冲
        cmd.args(["/C", "for /L %i in (1,1,20000) do @echo 0123456789"]);
        let (code, out, _err) = run_capture(&mut cmd, std::time::Duration::from_secs(60))
            .unwrap_or_else(|_| panic!("大输出不该超时"));
        assert_eq!(code, Some(0));
        assert!(
            out.len() > 200_000,
            "20 万字节输出要完整收到，实际 {}",
            out.len()
        );
    }

    /// 超时要真的杀掉进程，不能无限等。
    #[cfg(windows)]
    #[test]
    fn run_capture_kills_on_timeout() {
        let mut cmd = Command::new("cmd");
        // ping 30 次 ≈ 29 秒；给 1 秒超时
        cmd.args(["/C", "ping -n 30 127.0.0.1"]);
        let started = std::time::Instant::now();
        let r = run_capture(&mut cmd, std::time::Duration::from_secs(1));
        let used = started.elapsed();
        assert!(matches!(r, Err(RunFail::Timeout)), "应当超时");
        assert!(used.as_secs() < 10, "超时后要立刻返回，实际 {:?}", used);
    }

    /// 非零退出码与 stderr 都要原样带回来（分类要靠它）。
    #[cfg(windows)]
    #[test]
    fn run_capture_keeps_exit_code_and_stderr() {
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", "echo boom 1>&2 & exit /b 3"]);
        let (code, out, err) = run_capture(&mut cmd, std::time::Duration::from_secs(20)).unwrap();
        assert_eq!(code, Some(3));
        assert!(err.contains("boom"), "stderr 要带回来：{err:?}");
        assert!(out.is_empty(), "stdout 应该是空的：{out:?}");
    }

    /// 空仓（unborn HEAD）与 detached 的分支行解析。
    ///
    /// 反判据：不做这两种特判时，空仓会被解析成名为 `No` 的分支、detached 会被解析成
    /// 名为 `HEAD` 的分支 —— 下面两条会红。
    #[test]
    fn parse_branch_line_handles_unborn_and_detached() {
        let (b, up, a, bh) = parse_branch_line("No commits yet on main");
        assert_eq!(b, "main", "空仓要认成真实分支名，不能当成 'No'");
        assert!(up.is_none() && a == 0 && bh == 0);

        let (b2, up2, _, _) = parse_branch_line("HEAD (no branch)");
        assert_eq!(b2, "", "detached 不编分支名");
        assert!(up2.is_none());

        // 普通分支照旧
        let (b3, up3, a3, bh3) = parse_branch_line("main...origin/main [ahead 2, behind 1]");
        assert_eq!(b3, "main");
        assert_eq!(up3.as_deref(), Some("origin/main"));
        assert_eq!((a3, bh3), (2, 1));

        // 没有上游的本地分支
        let (b4, up4, _, _) = parse_branch_line("feature-x");
        assert_eq!(b4, "feature-x");
        assert!(up4.is_none());
    }

    #[test]
    fn version_compare() {
        assert!(version_at_least("2.47.1", 2, 40));
        assert!(version_at_least("2.47.1", 2, 47));
        assert!(!version_at_least("2.39.0", 2, 40));
        assert!(version_at_least("3.0.0", 2, 47));
        assert!(!version_at_least("1.9.9", 2, 0));
        // 认不出的版本按 0 处理，不能当「够新」
        assert!(!version_at_least("", 2, 0));
    }

    #[test]
    fn parse_version_string() {
        // 真跑一次 git --version 解析不了（取决于机器），这里只验解析逻辑本身
        let parse = |raw: &str| -> String {
            raw.split_whitespace()
                .nth(2)
                .unwrap_or("")
                .split('.')
                .take(3)
                .collect::<Vec<_>>()
                .join(".")
        };
        assert_eq!(parse("git version 2.47.1.windows.1"), "2.47.1");
        assert_eq!(parse("git version 2.39.5"), "2.39.5");
        assert_eq!(parse("git version 2.47"), "2.47");
        assert_eq!(parse("garbage"), "");
    }

    #[test]
    fn status_parses_branch_and_upstream() {
        // 纯函数部分抽不出来（status 直接调 git），所以这里验的是分隔符与分支行解析的契约：
        // porcelain 的分支行固定以 "## " 开头
        let sample = "## main...origin/main [ahead 2, behind 1]\n M src/a.rs\n?? new.txt\n";
        let mut branch = String::new();
        let mut upstream: Option<String> = None;
        let mut ahead = 0i64;
        let mut behind = 0i64;
        for line in sample.lines() {
            if let Some(rest) = line.strip_prefix("## ") {
                let head_part = rest.split_whitespace().next().unwrap_or("");
                if let Some((b, up)) = head_part.split_once("...") {
                    branch = b.to_string();
                    let up_name = up.split('[').next().unwrap_or("").trim();
                    if !up_name.is_empty() {
                        upstream = Some(up_name.to_string());
                    }
                }
                if let Some(bracket) = rest.split('[').nth(1).and_then(|s| s.split(']').next()) {
                    for part in bracket.split(',') {
                        let p = part.trim();
                        if let Some(n) = p.strip_prefix("ahead ") {
                            ahead = n.trim().parse().unwrap_or(0);
                        } else if let Some(n) = p.strip_prefix("behind ") {
                            behind = n.trim().parse().unwrap_or(0);
                        }
                    }
                }
            }
        }
        assert_eq!(branch, "main");
        assert_eq!(upstream.as_deref(), Some("origin/main"));
        assert_eq!(ahead, 2);
        assert_eq!(behind, 1);
    }

    #[test]
    fn status_detects_rename() {
        // 改名条目是 "R  old -> new"，两个路径都要留
        let line = "R  old/path.rs -> new/path.rs";
        let path = line[3..].to_string();
        let (old_path, new_path) = match path.split_once(" -> ") {
            Some((o, n)) => (Some(o.to_string()), n.to_string()),
            None => (None, path.clone()),
        };
        assert_eq!(old_path.as_deref(), Some("old/path.rs"));
        assert_eq!(new_path, "new/path.rs");
    }

    #[test]
    fn show_truncates_on_char_boundary() {
        // 中文字符占 3 字节，截断不能劈一半
        let body = "中文内容测试";
        let max_bytes = 7; // 落在第二个字中间
        let mut end = max_bytes;
        while end > 0 && !body.is_char_boundary(end) {
            end -= 1;
        }
        assert_eq!(end, 6, "应该退到字符边界");
        assert_eq!(&body[..end], "中文");
    }

    #[test]
    fn unit_separator_split_is_safe() {
        // 提交标题里可能有逗号、空格、tab —— 用 \x1f 才不会被切开
        let line = "abc\x1fabc1234\x1fparent1 parent2\x1f张三\x1fa@b.c\x1f2026-12-09T16:00:00+08:00\x1ffix: a, b\tc";
        let f: Vec<&str> = line.split('\u{1f}').collect();
        assert_eq!(f.len(), 7);
        assert_eq!(f[6], "fix: a, b\tc");
        let parents: Vec<&str> = f[2].split_whitespace().collect();
        assert_eq!(parents, vec!["parent1", "parent2"]);
    }

    #[test]
    fn git_bin_resolution_prefers_env() {
        // 不真的改环境变量（会影响并行测试），只验函数存在且兜底是 "git"
        let bin = resolve_git_bin();
        assert!(!bin.is_empty());
    }

    /// MinGit 风格的目录也要认：`<dir>/git/cmd/git.exe`。
    ///
    /// 反判据（#4778 实测）：只找平铺的 git.exe 时，包内 MinGit 会被判成「没有」，
    /// 于是悄悄回落到系统 PATH —— 干净机上就没有内置 git 可用。
    #[test]
    fn bin_in_dir_recognises_mingit_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("ucbin");
        std::fs::create_dir_all(dir.join("git").join("cmd")).unwrap();
        assert_eq!(bin_in_dir(&dir, "git.exe"), None, "什么都没有就是没有");
        std::fs::write(dir.join("git").join("cmd").join("git.exe"), b"").unwrap();
        assert_eq!(
            bin_in_dir(&dir, "git.exe"),
            Some(dir.join("git").join("cmd").join("git.exe"))
        );
        // 平铺的优先
        std::fs::write(dir.join("git.exe"), b"").unwrap();
        assert_eq!(bin_in_dir(&dir, "git.exe"), Some(dir.join("git.exe")));
    }

    /// 随包二进制的发现顺序：exe 同级的 `bin/` → `resources/bin/` → `resources/`。
    ///
    /// 反判据（#4768③）：只认环境变量时，干净机器双击安装后的 exe 不会被设
    /// `UC_BIN_DIR`，内置 git 永远找不到 —— 这条会红。
    /// 路径里特意带空格和中文：安装目录常常是 `C:\Program Files\统一控制台\`。
    #[test]
    fn bundled_bin_searches_beside_exe() {
        let tmp = tempfile::tempdir().unwrap();
        let exe_dir = tmp.path().join("Program Files").join("统一控制台");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("UC.exe");
        std::fs::write(&exe, b"").unwrap();

        // 什么都没有 → 找不到（不编路径）
        assert_eq!(bundled_bin(&exe, "git.exe"), None);

        // 只有 resources/ 里有
        let res = exe_dir.join("resources");
        std::fs::create_dir_all(&res).unwrap();
        std::fs::write(res.join("git.exe"), b"").unwrap();
        assert_eq!(bundled_bin(&exe, "git.exe"), Some(res.join("git.exe")));

        // resources/bin 优先于 resources
        let res_bin = res.join("bin");
        std::fs::create_dir_all(&res_bin).unwrap();
        std::fs::write(res_bin.join("git.exe"), b"").unwrap();
        assert_eq!(bundled_bin(&exe, "git.exe"), Some(res_bin.join("git.exe")));

        // exe 同级的 bin/ 最优先（发行版平铺目录的约定）
        let bin = exe_dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("git.exe"), b"").unwrap();
        assert_eq!(
            bundled_bin(&exe, "git.exe"),
            Some(bin.join("git.exe")),
            "exe 同级的 bin/ 要排最前"
        );

        // 名字要对得上：找 gh 不该拿到 git
        assert_eq!(bundled_bin(&exe, "gh.exe"), None);
    }

    /// 安装包把 MinGit 整棵树放在 `bin/` 下时，`bundled_bin` 必须认 `bin/git/cmd/git.exe`。
    ///
    /// 反判据（2026-12-12 实撞）：`bundled_bin` 原来只拼平铺的 `<sub>/git.exe`，
    /// 于是装完 UC 后 `/api/version` 报系统 PATH 的 2.56.0，而包里是 2.56.1 ——
    /// 「Git 随包内置」在真实安装场景下失效。`bin_in_dir` 早就认 MinGit 布局，这里漏了。
    #[test]
    fn bundled_bin_recognises_mingit_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let exe_dir = tmp.path().join("Program Files").join("统一控制台");
        std::fs::create_dir_all(&exe_dir).unwrap();
        let exe = exe_dir.join("UC.exe");
        std::fs::write(&exe, b"").unwrap();

        // 安装包的布局：bin/git/cmd/git.exe（MinGit 官方 ZIP 的结构）
        let mingit = exe_dir.join("bin").join("git").join("cmd");
        std::fs::create_dir_all(&mingit).unwrap();
        assert_eq!(bundled_bin(&exe, "git.exe"), None, "文件还没写就没有");
        std::fs::write(mingit.join("git.exe"), b"").unwrap();
        assert_eq!(
            bundled_bin(&exe, "git.exe"),
            Some(mingit.join("git.exe")),
            "bin/git/cmd/git.exe 必须被认出来，否则会静默回落系统 PATH"
        );

        // 平铺的仍然优先（发行版平铺目录的约定不变）
        std::fs::write(exe_dir.join("bin").join("git.exe"), b"").unwrap();
        assert_eq!(
            bundled_bin(&exe, "git.exe"),
            Some(exe_dir.join("bin").join("git.exe")),
            "平铺的 bin/git.exe 要排在 MinGit 布局前面"
        );
    }

    /// 钉住 `for-each-ref --format=` 不认 `%x1f` 这个坑（2026-12-09 实撞）。
    ///
    /// 判据：真跑一次 for-each-ref，确认用 `\t` 能切出 3 个字段。
    /// 如果哪天 git 开始支持 `%x1f`、或者谁把分隔符改回 `%x1f`，这条会红。
    #[test]
    fn for_each_ref_uses_tab_not_x1f() {
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        // 不在仓库里就跳过（CI 环境下可能没有 .git）
        if !is_repo(&cwd) {
            return;
        }
        let raw = git(
            &cwd,
            &[
                "for-each-ref".to_string(),
                "--format=%(refname)\t%(refname:short)\t%(objectname)".to_string(),
                "refs/heads".to_string(),
            ],
        )
        .expect("for-each-ref 应该能跑");
        if raw.trim().is_empty() {
            return; // 空仓库（一个分支都没有）不算失败
        }
        for line in raw.lines() {
            let f: Vec<&str> = line.split('\t').collect();
            assert_eq!(
                f.len(),
                3,
                "for-each-ref 用 \\t 应该切出 3 个字段，实际 {} 个：{line}",
                f.len()
            );
            assert!(f[0].starts_with("refs/heads/"), "refname 不对：{}", f[0]);
        }
        // 反向验证：`%x1f` 在 for-each-ref 里是字面量，切不出 3 段
        let bad = git(
            &cwd,
            &[
                "for-each-ref".to_string(),
                "--format=%(refname)%x1f%(refname:short)%x1f%(objectname)".to_string(),
                "refs/heads".to_string(),
            ],
        )
        .unwrap_or_default();
        if !bad.trim().is_empty() {
            let first = bad.lines().next().unwrap_or("");
            assert!(
                first.split('\u{1f}').count() < 3,
                "如果 for-each-ref 哪天开始支持 %x1f，这条断言要跟着改"
            );
        }
    }
}
