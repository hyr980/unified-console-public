//! 写操作前的参数校验（纯函数为主，方便钉测试）。
//!
//! 为什么单独一层：写接口一旦收错参数，轻则提交错文件，重则**把仓库外的文件塞进提交**
//! 或把任意字符串拼进 git 参数。校验集中在能单测的地方，路由里只管回错误码。

use std::path::{Component, Path, PathBuf};

/// 提交号校验：只许 ASCII 十六进制，4–40 位。
///
/// ⚠️ 这个字符串会直接进 git 参数。形如 `--upload-pack=...` 的 `-` 开头串
/// 会被 git 当成选项解析，所以只放 hexdigit 是最稳的闸门。
pub fn is_sha(s: &str) -> bool {
    let t = s.trim();
    t.len() >= 4 && t.len() <= 40 && t.chars().all(|c| c.is_ascii_hexdigit())
}

/// 分支名的**语法**预检（不连 git 也能跑的那部分）。
///
/// 完整判据还是交给 `git check-ref-format --branch`：它认的规则比这里细得多
/// （连续点、结尾 `.lock`、`@{`、Unicode 边界等）。这里只挡最明显的一类，
/// 好处是纯函数、能单测；真跑 git 的那道闸在 `check_branch_name`。
pub fn branch_name_shape_ok(name: &str) -> bool {
    let t = name.trim();
    if t.is_empty() || t.len() > 255 {
        return false;
    }
    if t.starts_with('-') || t.starts_with('/') || t.ends_with('/') || t.ends_with('.') {
        return false;
    }
    if t.contains("..") || t.contains("//") || t.contains("@{") {
        return false;
    }
    // 空格、控制字符、这些标点 git 都不许出现在 ref 名里
    !t.chars().any(|c| {
        c.is_whitespace() || c.is_control() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    })
}

/// 交给 git 判：`git check-ref-format --branch <name>` 退出码 0 才算合法。
///
/// ⚠️ 顺带挡住 `-` 开头的名字：`check-ref-format --branch` 对 `-x` 会报
/// 「unknown switch」，那也算不合法，正是我们要的结果。
pub fn check_branch_name(repo: &Path, name: &str) -> Result<(), String> {
    let t = name.trim();
    if !branch_name_shape_ok(t) {
        return Err(format!("分支名不合法：{name}"));
    }
    crate::git::git(
        repo,
        &[
            "check-ref-format".to_string(),
            "--branch".to_string(),
            t.to_string(),
        ],
    )
    .map(|_| ())
    .map_err(|e| format!("分支名不合法：{name}（{e}）"))
}

/// 把请求里的路径归一成**仓库内的相对路径**；跑出仓库就报错。
///
/// 校验三关（缺一条就能写出 `../` 逃逸）：
///   1. 绝对路径、盘符、`..` 组件一律拒（不靠「拼起来再看」）
///   2. 归一后的相对路径不能为空
///   3. 文件**存在时**再把两侧 canonicalize 比一遍 —— 挡符号链接/junction 指到外面；
///      文件已被删（未暂存的删除要能提交）时跳过这一关，只认前两关
pub fn safe_relpath(root: &Path, raw: &str) -> Result<String, String> {
    let t = raw.trim();
    if t.is_empty() {
        return Err("路径为空".to_string());
    }
    let p = Path::new(t);
    if p.is_absolute() {
        return Err(format!("只能是仓库内的相对路径：{t}"));
    }
    let mut rel = PathBuf::new();
    for c in p.components() {
        match c {
            Component::Normal(seg) => rel.push(seg),
            // . 忽略；.. / 根 / 前缀 全部拒
            Component::CurDir => {}
            Component::ParentDir => return Err(format!("路径不能跳出仓库：{t}")),
            Component::RootDir | Component::Prefix(_) => {
                return Err(format!("只能是仓库内的相对路径：{t}"))
            }
        }
    }
    if rel.as_os_str().is_empty() {
        return Err(format!("路径为空：{t}"));
    }
    // 词法已过，再拒一次显式的 Windows 分隔符逃逸写法（`..\\` 会被 Component 归一，
    // 但 `C:foo` 这种「相对到某个盘」的前缀会落到 Prefix 分支，上面已拒）
    let joined = root.join(&rel);
    let canon_root = root.canonicalize().map_err(|e| format!("仓库路径无效：{e}"))?;
    if joined.exists() {
        let canon_file = joined
            .canonicalize()
            .map_err(|e| format!("路径无效（{t}）：{e}"))?;
        if !starts_with_ci(&canon_file, &canon_root) || canon_file == canon_root {
            return Err(format!("路径跳出了仓库：{t}"));
        }
    } else {
        // 目标文件尚不存在时，向上找到最近存在的父目录并 canonicalize，
        // 防止通过已存在的 junction / 符号链接父目录逃逸出仓库。
        let mut ancestor = joined.as_path();
        while let Some(parent) = ancestor.parent() {
            ancestor = parent;
            if ancestor.exists() {
                let canon_anc = ancestor
                    .canonicalize()
                    .map_err(|e| format!("路径无效（{t}）：{e}"))?;
                if !starts_with_ci(&canon_anc, &canon_root) {
                    return Err(format!("路径跳出了仓库：{t}"));
                }
                break;
            }
        }
    }
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

/// 大小写不敏感的「是否以 base 开头」（Windows 路径大小写不敏感）。
///
/// 逐组件比，不用字符串前缀：`D:\repo2` 不该被判成在 `D:\repo` 里。
fn starts_with_ci(path: &Path, base: &Path) -> bool {
    let parts = |p: &Path| -> Vec<String> {
        p.components()
            .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
            .collect()
    };
    let p = parts(path);
    let b = parts(base);
    p.len() >= b.len() && b.iter().zip(p.iter()).all(|(x, y)| x == y)
}

/// `path` 是否等于 `base` 或落在 `base` 里（大小写不敏感，逐组件比）。
///
/// 2026-12-10 新建仓库用：拦「不许建在 UC 自己的数据目录里」。
/// ⚠️ 两侧都先 canonicalize（存在才做），挡 junction / 符号链接指到别处。
pub fn path_within(path: &Path, base: &Path) -> bool {
    let p = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let b = base.canonicalize().unwrap_or_else(|_| base.to_path_buf());
    starts_with_ci(&p, &b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha_validation_rejects_option_like_input() {
        assert!(is_sha("abcdef1"));
        assert!(is_sha("0123456789abcdef0123456789abcdef01234567"));
        // 短于 4 位、超 40 位、非 hex、带 `-` 前缀的全拒
        assert!(!is_sha("abc"));
        assert!(!is_sha(""));
        assert!(!is_sha(&"a".repeat(41)));
        assert!(!is_sha("--upload-pack=calc"));
        assert!(!is_sha("zzzz1111"));
        assert!(!is_sha("abc def1"));
    }

    /// 分支名：合法名要过、明显非法的要拒。
    ///
    /// 改坏这条最容易的实现方式：把 `..` / 空格 / `~` 的检查删掉。
    #[test]
    fn branch_name_shape() {
        for good in ["main", "feature/x", "fix-123", "a.b.c", "中文分支"] {
            assert!(branch_name_shape_ok(good), "应该合法：{good}");
        }
        for bad in [
            "",
            "-x",
            "/abs",
            "a..b",
            "a b",
            "a~1",
            "a^",
            "a:b",
            "a?b",
            "a*b",
            "a[b",
            "a\\b",
            "trailing/",
            "end.",
            "a@{1}",
        ] {
            assert!(!branch_name_shape_ok(bad), "应该不合法：{bad:?}");
        }
    }

    /// 路径逃逸：`../` 必须拦死。
    ///
    /// 这是写接口最贵的一关 —— 放过去就能把仓库外的文件加进提交。
    #[test]
    fn relpath_blocks_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        std::fs::create_dir_all(root.join("src")).unwrap();
        std::fs::write(root.join("src/a.rs"), "x").unwrap();

        // 正常相对路径要过（带 ./ 也归一）
        assert_eq!(safe_relpath(root, "src/a.rs").unwrap(), "src/a.rs");
        assert_eq!(safe_relpath(root, "./src/a.rs").unwrap(), "src/a.rs");
        // 已删除的文件也要能过（未暂存的删除要能提交）
        assert_eq!(safe_relpath(root, "src/gone.rs").unwrap(), "src/gone.rs");

        for bad in [
            "../outside.txt",
            "src/../../outside.txt",
            "..",
            "/etc/passwd",
            "",
            "   ",
        ] {
            assert!(safe_relpath(root, bad).is_err(), "应该拦下：{bad:?}");
        }
        // Windows 绝对路径（在别的平台上 Path::is_absolute 为 false，用前缀判据兜）
        assert!(safe_relpath(root, "C:\\Windows\\win.ini").is_err() || cfg!(not(windows)));
    }

    /// 符号链接指到仓库外要被第三关挡住。
    #[cfg(unix)]
    #[test]
    fn relpath_blocks_symlink_escape() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("repo");
        let outside = tmp.path().join("secret.txt");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(&outside, "secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link.txt")).unwrap();
        assert!(safe_relpath(&root, "link.txt").is_err(), "符号链接逃逸要拦下");
    }
}
