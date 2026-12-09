//! 仓库发现与登记。
//!
//! 第一版口径（设计说明第 5 节）：
//!   · **默认限定范围**，全盘扫描是显式操作 —— 扫 `C:\` 会踩 `node_modules`、
//!     嵌套 `.git`、系统目录，几十秒起步还可能撞权限错。
//!   · 本地与远端认成同一库按 **remote URL 归一化**，不按路径。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};

/// 扫描时跳过的目录名。
///
/// `node_modules` / `target` 之类里面常有几百个嵌套 `.git`（子模块、vendor），
/// 扫进去既慢又全是噪音。
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    ".git",
    "dist",
    "build",
    "out",
    ".venv",
    "venv",
    "__pycache__",
    ".cargo",
    ".rustup",
    "AppData",
    "Windows",
    "Program Files",
    "Program Files (x86)",
    "$Recycle.Bin",
    "System Volume Information",
];

/// 扫描的最大深度。防止符号链接成环、以及误入超深目录树。
const MAX_DEPTH: usize = 8;

/// 一次扫描最多报告多少个仓库（防止误扫全盘时爆内存）。
const MAX_REPOS: usize = 2000;

/// 归一化 remote URL，用来判断「本地库」和「远端库」是不是同一个。
///
/// 处理：`git@github.com:foo/bar.git` / `https://github.com/foo/bar.git` /
/// `ssh://git@github.com/foo/bar` 三种写法要认成同一个。
///
/// ⚠️ 不做大小写归一化的 host 之外处理：GitHub 用户名/仓库名是**大小写不敏感**的，
/// 但路径大小写在别的托管上可能有意义，所以只把 host 小写。
pub fn normalize_remote_url(url: &str) -> String {
    let mut s = url.trim().to_string();
    if s.is_empty() {
        return s;
    }
    // ssh 简写：git@host:path
    if let Some(rest) = s.strip_prefix("git@") {
        if let Some((host, path)) = rest.split_once(':') {
            s = format!("https://{}/{}", host.to_ascii_lowercase(), path);
        }
    }
    // ssh://git@host/path → https://host/path
    for p in ["ssh://git@", "ssh://", "git://"] {
        if let Some(rest) = s.strip_prefix(p) {
            s = format!("https://{rest}");
            break;
        }
    }
    // 去掉可能的 user:token@
    if let Some(at) = s.find('@') {
        if s.starts_with("https://") && at > 8 {
            s = format!("https://{}", &s[at + 1..]);
        }
    }
    // 去 .git 后缀 和结尾斜杠
    let lower = s.to_ascii_lowercase();
    if lower.ends_with(".git") {
        s.truncate(s.len() - 4);
    }
    while s.ends_with('/') {
        s.pop();
    }
    // host 部分小写
    if let Some(rest) = s.strip_prefix("https://") {
        if let Some(slash) = rest.find('/') {
            return format!("https://{}{}", rest[..slash].to_ascii_lowercase(), &rest[slash..]);
        }
        return format!("https://{}", rest.to_ascii_lowercase());
    }
    s
}

/// 在 `root` 下找 git 仓库（深度优先，跳过 SKIP_DIRS）。
///
/// 返回每个仓库的**顶层目录**（不是 `.git` 目录本身）。
/// 命中上限时 `truncated` 为 true —— 如实告知，不假装扫完了。
pub fn scan(root: &Path, max_repos: usize) -> Value {
    let mut found: Vec<PathBuf> = Vec::new();
    let mut truncated = false;
    let cap = max_repos.min(MAX_REPOS);
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];

    while let Some((dir, depth)) = stack.pop() {
        if found.len() >= cap {
            truncated = true;
            break;
        }
        if depth > MAX_DEPTH {
            continue;
        }
        // 这个目录本身是仓库 → 记下来，不再往里找（嵌套仓库靠子模块，不算独立库）
        if dir.join(".git").exists() {
            found.push(dir.clone());
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue; // 没权限读的目录直接跳过，不算错误
        };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            if SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            // 只进真目录：符号链接可能成环
            if ft.is_dir() {
                stack.push((e.path(), depth + 1));
            }
        }
    }

    found.sort();
    let repos: Vec<Value> = found
        .iter()
        .map(|p| {
            json!({
                "path": p.to_string_lossy().to_string(),
                "name": p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            })
        })
        .collect();

    json!({
        "repos": repos,
        "count": repos.len(),
        "truncated": truncated,
        "root": root.to_string_lossy().to_string(),
    })
}

/// 读仓库的 remote 列表（`git remote -v` 的机器可读版）。
pub fn remotes(repo: &Path) -> Value {
    let raw = crate::git::git(
        repo,
        &[
            "remote".to_string(),
            "get-url".to_string(),
            "--all".to_string(),
            "origin".to_string(),
        ],
    );
    let origin = raw.ok().map(|s| s.trim().to_string()).filter(|s| !s.is_empty());

    let all = crate::git::git(repo, &["remote".to_string(), "-v".to_string()]).unwrap_or_default();
    let mut list: Vec<Value> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    for line in all.lines() {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(url)) = (parts.next(), parts.next()) else {
            continue;
        };
        let key = format!("{name}\u{1f}{url}");
        if seen.contains(&key) {
            continue; // -v 会把 fetch/push 各列一次
        }
        seen.push(key);
        list.push(json!({
            "name": name,
            "url": url,
            "normalized": normalize_remote_url(url),
        }));
    }

    json!({
        "origin": origin,
        "originNormalized": origin.as_deref().map(normalize_remote_url),
        "remotes": list,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_ssh_shorthand() {
        assert_eq!(
            normalize_remote_url("git@github.com:foo/bar.git"),
            "https://github.com/foo/bar"
        );
    }

    #[test]
    fn normalize_https_with_git_suffix() {
        assert_eq!(
            normalize_remote_url("https://github.com/foo/bar.git"),
            "https://github.com/foo/bar"
        );
    }

    #[test]
    fn normalize_ssh_url_form() {
        assert_eq!(
            normalize_remote_url("ssh://git@github.com/foo/bar"),
            "https://github.com/foo/bar"
        );
    }

    #[test]
    fn normalize_git_protocol() {
        assert_eq!(
            normalize_remote_url("git://github.com/foo/bar.git"),
            "https://github.com/foo/bar"
        );
    }

    #[test]
    fn normalize_strips_credentials() {
        assert_eq!(
            normalize_remote_url("https://user:token@github.com/foo/bar.git"),
            "https://github.com/foo/bar"
        );
    }

    #[test]
    fn normalize_lowercases_host_only() {
        // host 小写，路径原样（GitHub 路径大小写不敏感，但别的托管可能敏感）
        assert_eq!(
            normalize_remote_url("https://GitHub.COM/Foo/Bar.git"),
            "https://github.com/Foo/Bar"
        );
    }

    #[test]
    fn normalize_trailing_slash_and_empty() {
        assert_eq!(
            normalize_remote_url("https://github.com/foo/bar/"),
            "https://github.com/foo/bar"
        );
        assert_eq!(normalize_remote_url("   "), "");
    }

    #[test]
    fn normalize_makes_ssh_and_https_equal() {
        // 判据：三种写法必须归一成同一个字符串，否则「本地/远端是不是同一库」判错
        let a = normalize_remote_url("git@github.com:foo/bar.git");
        let b = normalize_remote_url("https://github.com/foo/bar.git");
        let c = normalize_remote_url("ssh://git@github.com/foo/bar");
        assert_eq!(a, b);
        assert_eq!(b, c);
    }

    #[test]
    fn scan_finds_repo_and_skips_noise() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        // 真仓库
        let repo = root.join("myrepo");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        // node_modules 里的假仓库不该被扫到
        let noise = root.join("node_modules").join("pkg");
        std::fs::create_dir_all(noise.join(".git")).unwrap();

        let out = scan(root, 100);
        assert_eq!(out["count"], 1, "只该找到 myrepo：{out}");
        assert_eq!(out["truncated"], false);
        assert_eq!(out["repos"][0]["name"], "myrepo");
    }

    #[test]
    fn scan_does_not_descend_into_repo() {
        // 仓库里的嵌套目录不该被当成独立仓库
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("outer");
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("inner").join(".git")).unwrap();

        let out = scan(tmp.path(), 100);
        assert_eq!(out["count"], 1, "嵌套仓库不该重复计：{out}");
        assert_eq!(out["repos"][0]["name"], "outer");
    }

    #[test]
    fn scan_reports_truncation_honestly() {
        let tmp = tempfile::tempdir().unwrap();
        for i in 0..5 {
            let r = tmp.path().join(format!("r{i}"));
            std::fs::create_dir_all(r.join(".git")).unwrap();
        }
        let out = scan(tmp.path(), 2);
        assert_eq!(out["count"], 2);
        assert_eq!(out["truncated"], true, "超上限必须如实标 truncated");
    }

    #[test]
    fn scan_handles_missing_root() {
        // 不存在的目录不该 panic
        let out = scan(Path::new("Z:\\definitely-not-here"), 10);
        assert_eq!(out["count"], 0);
        assert_eq!(out["truncated"], false);
    }
}
