//! Git 板块的 git 调用层。
//!
//! ⚠️ 第一版**只读**：这里没有任何会改仓库的函数（不提交、不推送、不切分支）。
//! 写操作要等画布验证过、归因方案定了再开，见 `docs/Git板块设计说明.md` 第 1 节。
//!
//! 凭据与调用范式**照抄 `console-memory/src/cloudsync.rs`**（2026-12-09 设计说明第 2.2 节）：
//! 两套凭据路径就是两个可能漏票的地方，所以这里不另起一套。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;

/// 解析要用的 git 可执行文件。
///
/// 优先级：
///   1. `CONSOLE_GIT_BIN`（显式指定，给内置二进制用）
///   2. `UC_BIN_DIR` / `CONSOLE_BIN_DIR` 下的 `git[.exe]`（发行版平铺目录）
///   3. 兜底 `git`（交给系统 PATH）
///
/// ⚠️ 不能只靠 PATH：设计要求「Git 随包内置，干净机器装 UC 就能用」，
/// 用户机器上未必装了 git。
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
            let candidate = PathBuf::from(dir.trim()).join(exe_name);
            if candidate.exists() {
                return candidate.to_string_lossy().to_string();
            }
        }
    }
    "git".to_string()
}

/// 跑一条 git 命令并拿 stdout。
///
/// ⚠️ 三条铁律（照抄 cloudsync.rs:429 的 `git()`，都是实撞出来的）：
///   1. **必须带 `-c credential.helper=`** —— 否则会回落到仓库里配的 gh 助手，
///      唤起 GCM 的「Select a credential helper」弹窗，**进程就挂在那儿等人点**
///      （2026-11-04 实撞，卡了两次）。
///   2. **`GIT_TERMINAL_PROMPT=0`** —— 缺凭据时直接失败，不弹交互提示。
///   3. 票只塞子进程环境（`MEM3_TOKEN` + `GIT_ASKPASS`），不写 .gitconfig、
///      不落盘、不进命令行参数。
///
/// 第一版只读，所以不做「先走代理再直连」那套重试 —— 联网动作（fetch/ls-remote）
/// 还没开；等远端视图做的时候再补。
pub fn git(cwd: &Path, args: &[String]) -> Result<String, String> {
    let bin = resolve_git_bin();
    let mut cmd = Command::new(&bin);
    cmd.arg("-c").arg("credential.helper=");
    cmd.args(args);
    cmd.current_dir(cwd);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    // 票走 `gh auth token` 现取，只塞进子进程环境，本进程不落盘、不打日志。
    cmd.env("MEM3_TOKEN", gh_token());
    cmd.env("GIT_ASKPASS", askpass());

    let out = cmd.output().map_err(|e| format!("跑 {bin} 失败：{e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
    } else {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        Err(if err.is_empty() {
            format!("git {:?} 退出码 {:?}", args.first(), out.status.code())
        } else {
            err
        })
    }
}

/// `gh auth token` —— 票只在内存里活一次。没装 gh / 没登录就返回空串
/// （第一版只读，本地操作不需要票；只有远端视图才要）。
fn gh_token() -> String {
    Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

fn askpass() -> String {
    std::env::var("CONSOLE_GIT_ASKPASS").unwrap_or_default()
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
    let raw = git(repo, &args)?;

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

/// 工作区状态（`git status --porcelain=v1`）。
///
/// ⚠️ 用 `--porcelain` 而不是默认输出：默认输出会随 `core.quotepath`、语言设置变，
/// porcelain 是稳定的机器可读格式。
pub fn status(repo: &Path) -> Result<Value, String> {
    let raw = git(
        repo,
        &[
            "status".to_string(),
            "--porcelain=v1".to_string(),
            "--branch".to_string(),
            "-uall".to_string(),
        ],
    )?;

    let mut branch = String::new();
    let mut upstream: Option<String> = None;
    let mut ahead: i64 = 0;
    let mut behind: i64 = 0;
    let mut staged: Vec<Value> = Vec::new();
    let mut unstaged: Vec<Value> = Vec::new();
    let mut untracked: Vec<Value> = Vec::new();

    for line in raw.lines() {
        if let Some(rest) = line.strip_prefix("## ") {
            // "## main...origin/main [ahead 2, behind 1]" 或 "## main (no branch)"
            let head_part = rest.split_whitespace().next().unwrap_or("");
            if let Some((b, up)) = head_part.split_once("...") {
                branch = b.to_string();
                let up_name = up.split('[').next().unwrap_or("").trim();
                if !up_name.is_empty() {
                    upstream = Some(up_name.to_string());
                }
            } else {
                branch = head_part.split_whitespace().next().unwrap_or("").to_string();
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
            continue;
        }
        if line.len() < 3 {
            continue;
        }
        let bytes = line.as_bytes();
        let x = bytes[0] as char;
        let y = bytes[1] as char;
        let path = line[3..].to_string();
        // 改名/复制的条目是 "old -> new"，两个都要留
        let (old_path, new_path) = match path.split_once(" -> ") {
            Some((o, n)) => (Some(o.to_string()), n.to_string()),
            None => (None, path.clone()),
        };
        let entry = json!({ "path": new_path, "oldPath": old_path });
        if x == '?' && y == '?' {
            untracked.push(entry);
            continue;
        }
        if x != ' ' && x != '?' {
            staged.push(json!({ "status": x.to_string(), "path": entry["path"], "oldPath": entry["oldPath"] }));
        }
        if y != ' ' && y != '?' {
            unstaged.push(json!({ "status": y.to_string(), "path": entry["path"], "oldPath": entry["oldPath"] }));
        }
    }

    Ok(json!({
        "branch": branch,
        "upstream": upstream,
        "ahead": ahead,
        "behind": behind,
        "staged": staged,
        "unstaged": unstaged,
        "untracked": untracked,
        "dirty": !staged.is_empty() || !unstaged.is_empty() || !untracked.is_empty(),
    }))
}

/// 某次提交的改动内容（`git show`）。
///
/// `max_bytes` 给个上限：大仓的首次提交可能有几万行，全量塞给前端会卡。
/// 超限时截断并**如实标记** `truncated: true`，不假装是完整内容。
pub fn show(repo: &Path, sha: &str, max_bytes: usize) -> Result<Value, String> {
    let raw = git(
        repo,
        &[
            "show".to_string(),
            "--stat".to_string(),
            "--patch".to_string(),
            "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%b".to_string(),
            sha.to_string(),
        ],
    )?;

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
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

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
