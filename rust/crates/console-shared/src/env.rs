use rand::RngCore;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

pub const HOST: &str = "127.0.0.1";

#[derive(Debug, Clone, Copy)]
pub struct Ports {
    pub control: u16,
    pub office: u16,
    pub memory: u16,
    pub bili: u16,
    pub douyin: u16,
    /// Git 板块（2026-12-09 新增）。默认 19398，跟 bili 19394 / douyin 19396 同一段。
    pub git: u16,
}

impl Ports {
    pub fn from_env() -> Self {
        Self {
            control: env_u16("CONSOLE_PORT", 19395),
            office: env_u16("OFFICE_PORT", 8787),
            memory: env_u16("MEM3_PORT", 19391),
            bili: env_u16("BILI_PORT", 19394),
            douyin: env_u16("DOUYIN_PORT", 19396),
            git: env_u16("GIT_PORT", 19398),
        }
    }

    pub fn for_service(&self, service: &str) -> Option<u16> {
        match service {
            "control" => Some(self.control),
            "office" => Some(self.office),
            "memory" => Some(self.memory),
            "bili" => Some(self.bili),
            "douyin" => Some(self.douyin),
            "git" => Some(self.git),
            _ => None,
        }
    }

    pub fn base_url(&self, service: &str) -> Option<String> {
        self.for_service(service)
            .map(|p| format!("http://{HOST}:{p}"))
    }
}

pub fn service_id(service: &str) -> Option<&'static str> {
    match service {
        "office" => Some("office-bridge"),
        "memory" => Some("memory3"),
        "bili" => Some("bili"),
        "douyin" => Some("douyin"),
        "git" => Some("git"),
        "control" => Some("console-supervisor"),
        _ => None,
    }
}

fn env_u16(key: &str, default: u16) -> u16 {
    std::env::var(key)
        .ok()
        .and_then(|v| v.trim().parse::<u16>().ok())
        .unwrap_or(default)
}

/// Discover the repository checkout root if running inside a source checkout.
pub fn try_find_repo_root() -> Option<PathBuf> {
    if let Ok(explicit) = std::env::var("CONSOLE_REPO_ROOT") {
        let p = PathBuf::from(explicit.trim());
        if !p.as_os_str().is_empty() && p.exists() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(root) = walk_up_for_root(&exe) {
            return Some(root);
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        if let Some(root) = walk_up_for_root(&cwd) {
            return Some(root);
        }
    }
    None
}

/// Discover the repository root independent of process current working directory.
/// Follows docs/rust-local-layout.md: locate `local/` under project root, never fall back to legacy `data/`.
pub fn find_repo_root() -> PathBuf {
    if let Some(root) = try_find_repo_root() {
        return root;
    }
    // Compile-time fallback for cargo test / dev runs inside rust/crates/*
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    if let Some(root) = walk_up_for_root(&manifest) {
        return root;
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// Standard per-user app data directory when running as an installed release outside a repo checkout.
pub fn default_app_data_root() -> PathBuf {
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("UnifiedConsole");
            }
        }
        if let Ok(profile) = std::env::var("USERPROFILE") {
            let trimmed = profile.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join("AppData")
                    .join("Local")
                    .join("UnifiedConsole");
            }
        }
    }
    #[cfg(not(windows))]
    {
        if let Ok(xdg) = std::env::var("XDG_DATA_HOME") {
            let trimmed = xdg.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("unified-console");
            }
        }
        if let Ok(home) = std::env::var("HOME") {
            let trimmed = home.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed)
                    .join(".local")
                    .join("share")
                    .join("unified-console");
            }
        }
    }
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("local")
}

/// Resolve a sibling UC binary (`console-supervisor`, `console-office`, etc.) across:
///   1. `UC_BIN_DIR` / `CONSOLE_BIN_DIR`
///   2. Same directory as current executable (release bundle / installed layout)
///   3. Source checkout `rust/target/release` -> `rust/target/debug`
pub fn resolve_binary(bin_base_name: &str) -> Option<PathBuf> {
    let exe_name = if cfg!(windows) && !bin_base_name.ends_with(".exe") {
        format!("{bin_base_name}.exe")
    } else {
        bin_base_name.to_string()
    };

    for var in ["UC_BIN_DIR", "CONSOLE_BIN_DIR"] {
        if let Ok(dir) = std::env::var(var) {
            let trimmed = dir.trim();
            if !trimmed.is_empty() {
                let p = PathBuf::from(trimmed).join(&exe_name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }

    if let Ok(cur) = std::env::current_exe() {
        if let Some(dir) = cur.parent() {
            let p = dir.join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    if let Some(repo) = try_find_repo_root() {
        for profile in ["release", "debug"] {
            let p = repo.join("rust").join("target").join(profile).join(&exe_name);
            if p.is_file() {
                return Some(p);
            }
        }
    }

    None
}

fn walk_up_for_root(start: &Path) -> Option<PathBuf> {
    let mut cur = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start.to_path_buf()
    };
    for _ in 0..10 {
        if cur.join("docs").join("rust-local-layout.md").exists()
            || (cur.join("package.json").exists() && cur.join("rust").join("Cargo.toml").exists())
        {
            return Some(cur);
        }
        if !cur.pop() {
            break;
        }
    }
    None
}

/// Unified local directory layout per docs/rust-local-layout.md:
///   <repo_root>/local/data/   (or CONSOLE_DATA_ROOT for isolated tests)
///   <repo_root>/local/models/ (or CONSOLE_MODELS_ROOT / MEM3_MODELS_ROOT)
/// Never falls back to legacy Node.js `data/` or `运行/数据/`.
#[derive(Debug, Clone)]
pub struct LocalLayout {
    pub repo_root: PathBuf,
    pub data_root: PathBuf,
    pub models_root: PathBuf,
}

impl LocalLayout {
    pub fn from_env() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let portable_root = exe_dir
            .as_ref()
            .filter(|d| d.join("local").join("data").exists() || d.join(".uc-portable").exists())
            .map(|d| d.join("local"));

        let checkout_root = try_find_repo_root();
        let default_base = if let Some(ref repo) = checkout_root {
            repo.join("local")
        } else if let Some(portable) = portable_root {
            portable
        } else {
            default_app_data_root()
        };

        let repo_root = checkout_root
            .or(exe_dir)
            .unwrap_or_else(find_repo_root);

        let data_root = std::env::var("CONSOLE_DATA_ROOT")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_base.join("data"));
        let models_root = std::env::var("CONSOLE_MODELS_ROOT")
            .or_else(|_| std::env::var("MEM3_MODELS_ROOT"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| default_base.join("models"));
        Self {
            repo_root,
            data_root,
            models_root,
        }
    }

    pub fn from_roots(repo_root: PathBuf, data_root: PathBuf, models_root: PathBuf) -> Self {
        Self {
            repo_root,
            data_root,
            models_root,
        }
    }

    /// Create `local/data` and `local/models` on first run per docs/rust-local-layout.md.
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.data_root)?;
        fs::create_dir_all(&self.models_root)?;
        Ok(())
    }

    pub fn control_dir(&self) -> PathBuf {
        self.data_root.join("control")
    }

    pub fn office_dir(&self) -> PathBuf {
        std::env::var("OFFICE_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_root.join("office"))
    }

    pub fn memory_dir(&self) -> PathBuf {
        std::env::var("MEM3_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_root.join("memory"))
    }

    pub fn bili_dir(&self) -> PathBuf {
        std::env::var("BILI_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_root.join("bili"))
    }

    pub fn douyin_dir(&self) -> PathBuf {
        std::env::var("DOUYIN_DATA_DIR")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.data_root.join("douyin"))
    }

    pub fn internal_token_file(&self) -> PathBuf {
        self.control_dir().join("internal.token")
    }

    pub fn memory_model_dir(&self) -> PathBuf {
        std::env::var("MEM3_MODEL")
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| self.models_root.join("bge-small-zh-v1.5"))
    }
}

pub fn read_internal_token(data_root: &Path) -> String {
    let path = data_root.join("control").join("internal.token");
    fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

/// Reuse existing internal token if present; otherwise atomically create a new 32-byte hex token
/// using O_EXCL (`create_new(true)`). Never deleted on exit (matches shared/env.mjs contract).
pub fn mint_internal_token(data_root: &Path) -> String {
    let existing = read_internal_token(data_root);
    if !existing.is_empty() {
        return existing;
    }
    let dir = data_root.join("control");
    if let Err(e) = fs::create_dir_all(&dir) {
        eprintln!("[env] 无法创建控制面目录 {}: {}", dir.display(), e);
        return String::new();
    }
    let file_path = dir.join("internal.token");
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut bytes);
    let token = hex::encode(bytes);

    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }

    match opts.open(&file_path) {
        Ok(mut f) => {
            if let Err(e) = writeln!(f, "{token}") {
                eprintln!("[env] 内部凭条写不进 {}: {}", file_path.display(), e);
                return String::new();
            }
            let _ = f.sync_all();
            token
        }
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => read_internal_token(data_root),
        Err(e) => {
            eprintln!("[env] 内部凭条写不进 {}: {}", file_path.display(), e);
            String::new()
        }
    }
}

/// Constant-time string comparison to avoid timing leaks on internal tokens.
pub fn constant_time_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff: u8 = 0;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn normalize_path_for_compare(p: &str) -> String {
    let mut s = p.trim().replace('\\', "/");
    while s.ends_with('/') && s.len() > 1 {
        s.pop();
    }
    #[cfg(windows)]
    {
        s = s.to_lowercase();
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn layout_creates_local_dirs_and_mints_idempotent_token() {
        let tmp = TempDir::new().unwrap();
        let data = tmp.path().join("local").join("data");
        let models = tmp.path().join("local").join("models");
        let layout = LocalLayout::from_roots(tmp.path().to_path_buf(), data.clone(), models.clone());
        layout.ensure_dirs().unwrap();
        assert!(data.is_dir());
        assert!(models.is_dir());

        let t1 = mint_internal_token(&data);
        assert_eq!(t1.len(), 64);
        let t2 = mint_internal_token(&data);
        assert_eq!(t1, t2, "must reuse existing internal.token");
        assert!(constant_time_eq(&t1, &t2));
        assert!(!constant_time_eq(&t1, "wrong"));
    }
}
