use std::ffi::OsStr;
use std::path::{Path, PathBuf};

const CLI: &str = "douyin-open-cli";

/// Use the same lookup for setup, the media toggle and the actual CLI subprocess.
pub fn resolve_douyin_cli(data_root: &Path) -> Option<PathBuf> {
    let configured = std::env::var_os("DOUYIN_CLI_BIN");
    let path = std::env::var_os("PATH");
    find_douyin_cli(data_root, configured.as_deref(), path.as_deref())
}

/// Explicit absolute path > this UC instance's data directory > PATH.
/// A broken explicit override is not silently replaced by a different executable.
pub fn find_douyin_cli(
    data_root: &Path,
    configured: Option<&OsStr>,
    path: Option<&OsStr>,
) -> Option<PathBuf> {
    if let Some(value) = configured {
        let value = value.to_string_lossy();
        let value = value.trim();
        if !value.is_empty() {
            let candidate = Path::new(value);
            return (candidate.is_absolute() && candidate.is_file())
                .then(|| candidate.to_path_buf());
        }
    }

    let name = if cfg!(windows) {
        "douyin-open-cli.exe"
    } else {
        CLI
    };
    let bundled = data_root.join("douyin").join("bin").join(name);
    if bundled.is_file() {
        return std::path::absolute(bundled).ok();
    }

    std::env::split_paths(path?)
        .filter(|dir| !dir.as_os_str().is_empty())
        .find_map(|dir| {
            let candidate = dir.join(CLI);
            #[cfg(windows)]
            let candidate = ["exe", "cmd", "bat", "com"]
                .into_iter()
                .map(|ext| candidate.with_extension(ext))
                .find(|file| file.is_file())?;
            candidate
                .is_file()
                .then(|| std::path::absolute(candidate).ok())
                .flatten()
        })
}
