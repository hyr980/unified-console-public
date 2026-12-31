//! Codex host configuration (mirrors `host/codex/lib/codex-config.mjs`).

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct CodexConfig {
    pub agent_id: String,
    pub nick: String,
    pub model: String,
    pub console_host: String,
    pub console_port: u16,
    pub console_url: String,
    pub office_port: u16,
    pub memory_port: u16,
    pub memory_url: String,
    pub media_port: u16,
    pub data_root: PathBuf,
    pub callback_host: String,
    pub callback_port: u16,
    pub codex_exe: PathBuf,
    pub codex_home: PathBuf,
    pub history_db: PathBuf,
    pub queue_db: PathBuf,
    pub state_dir: PathBuf,
    pub verify_wait_ms: u64,
    pub queue_timeout_ms: u64,
    pub bili_auto_handover: bool,
    pub bili_auto_threshold_percent: f64,
    pub bili_auto_switch: bool,
    pub subagent_prompt_filter: bool,
    pub transcript_ingest_enabled: bool,
    pub unified_recall_enabled: bool,
}

impl CodexConfig {
    pub fn load() -> Self {
        Self::load_with_overrides(None)
    }

    pub fn load_with_overrides(explicit_config: Option<&Path>) -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        let install_root = infer_install_root(&exe_dir);
        let default_host_root = install_root.join("host").join("codex");
        let default_data_root = install_root.join("local").join("data");

        let cfg_path = explicit_config
            .map(Path::to_path_buf)
            .or_else(|| std::env::var_os("CONSOLE_CODEX_CONFIG").map(PathBuf::from))
            .unwrap_or_else(|| default_host_root.join("config.json"));
        let file_cfg = read_json_object(&cfg_path).unwrap_or(Value::Object(Default::default()));

        let env_str = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let str_cfg = |key: &str| file_cfg.get(key).and_then(Value::as_str).map(String::from);
        let u16_env = |k: &str| env_str(k).and_then(|v| v.parse::<u16>().ok());
        let u16_cfg = |key: &str| {
            file_cfg
                .get(key)
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
        };
        let u64_env = |k: &str| env_str(k).and_then(|v| v.parse::<u64>().ok());
        let u64_cfg = |key: &str| file_cfg.get(key).and_then(Value::as_u64);

        let agent_id = env_str("CONSOLE_AGENT_ID")
            .or_else(|| str_cfg("agentId"))
            .unwrap_or_else(|| "codex".to_string());
        let nick = str_cfg("nick").unwrap_or_else(|| "Codex".to_string());
        let console_host = env_str("CONSOLE_HOST")
            .or_else(|| str_cfg("consoleHost"))
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let console_port = u16_env("CONSOLE_PORT")
            .or_else(|| u16_cfg("consolePort"))
            .unwrap_or(19395);
        let office_port = u16_env("OFFICE_PORT")
            .or_else(|| u16_cfg("officePort"))
            .unwrap_or(8787);
        let memory_port = u16_env("MEM3_PORT")
            .or_else(|| u16_cfg("memoryPort"))
            .unwrap_or(19391);
        let media_port = u16_env("MEDIA_PORT")
            .or_else(|| u16_cfg("mediaPort"))
            .unwrap_or(19394);
        let callback_host = env_str("CONSOLE_CALLBACK_HOST")
            .or_else(|| str_cfg("callbackHost"))
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let callback_port = u16_env("CONSOLE_CALLBACK_PORT")
            .or_else(|| u16_cfg("callbackPort"))
            .unwrap_or(19393);

        let data_root = env_str("CONSOLE_DATA_ROOT")
            .or_else(|| str_cfg("dataRoot"))
            .map(PathBuf::from)
            .unwrap_or(default_data_root);

        let codex_home = env_str("CODEX_HOME")
            .or_else(|| str_cfg("codexHome").filter(|s| !s.trim().is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(default_codex_home);

        let explicit_exe = env_str("CODEX_EXE")
            .or_else(|| env_str("CODEX_APP_RUNTIME_CLI_PATH"))
            .or_else(|| str_cfg("codexExe"))
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !is_proxy_launcher(s));
        let codex_exe = explicit_exe
            .map(PathBuf::from)
            .unwrap_or_else(find_codex_exe);

        let model_from_file = str_cfg("model").unwrap_or_default().trim().to_string();
        let model = if !model_from_file.is_empty() {
            model_from_file
        } else {
            read_codex_model_from_toml(&codex_home)
        };

        let history_db = str_cfg("historyDb")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| codex_home.join("thread_history_1.sqlite"));
        let queue_db = str_cfg("queueDb")
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| codex_home.join("queue_1.sqlite"));
        let state_dir = env_str("CONSOLE_CODEX_STATE_DIR")
            .or_else(|| str_cfg("stateDir").filter(|s| !s.trim().is_empty()))
            .map(PathBuf::from)
            .unwrap_or_else(|| codex_home.join("unified-console-state"));

        let verify_wait_ms = u64_env("CONSOLE_CODEX_VERIFY_WAIT_MS")
            .or_else(|| u64_cfg("verifyWaitMs"))
            .unwrap_or(6000);
        let queue_timeout_ms = u64_cfg("queueTimeoutMs").unwrap_or(20_000);
        let bili_auto_handover = file_cfg
            .get("biliAutoHandover")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let bili_auto_threshold_percent = file_cfg
            .get("biliAutoThresholdPercent")
            .and_then(Value::as_f64)
            .unwrap_or(70.0);
        let bili_auto_switch = file_cfg
            .get("biliAutoSwitch")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let subagent_prompt_filter = match env_str("CONSOLE_SUBAGENT_PROMPT_FILTER") {
            Some(v) => {
                let lower = v.trim().to_ascii_lowercase();
                !(lower == "0" || lower == "false" || lower == "no")
            }
            None => file_cfg
                .get("subagentPromptFilter")
                .and_then(Value::as_bool)
                .unwrap_or(true),
        };
        let transcript_ingest_enabled = file_cfg
            .get("transcriptIngestEnabled")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            || env_str("CONSOLE_CODEX_TRANSCRIPT_INGEST").as_deref() == Some("1");
        let legacy_recall = match env_str("CONSOLE_UNIFIED_RECALL") {
            Some(v) => {
                let lower = v.trim().to_ascii_lowercase();
                lower == "1" || lower == "true"
            }
            None => file_cfg
                .get("unifiedRecallEnabled")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        let unified_recall_enabled = member_recall_enabled(&data_root, &agent_id, legacy_recall);

        Self {
            console_url: format!("http://{console_host}:{console_port}"),
            memory_url: format!("http://{console_host}:{memory_port}"),
            agent_id,
            nick,
            model,
            console_host,
            console_port,
            office_port,
            memory_port,
            media_port,
            data_root,
            callback_host,
            callback_port,
            codex_exe,
            codex_home,
            history_db,
            queue_db,
            state_dir,
            verify_wait_ms,
            queue_timeout_ms,
            bili_auto_handover,
            bili_auto_threshold_percent,
            bili_auto_switch,
            subagent_prompt_filter,
            transcript_ingest_enabled,
            unified_recall_enabled,
        }
    }

    pub fn office_url(&self) -> String {
        format!("http://{}:{}", self.console_host, self.office_port)
    }

    pub fn state_dir_for_hook(&self) -> PathBuf {
        if let Some(dir) = std::env::var_os("CONSOLE_CODEX_STATE_DIR") {
            if !dir.is_empty() {
                return PathBuf::from(dir);
            }
        }
        if let Some(home) = std::env::var_os("CODEX_HOME") {
            if !home.is_empty() {
                return PathBuf::from(home).join("unified-console-state");
            }
        }
        self.state_dir.clone()
    }
}

fn infer_install_root(exe_dir: &Path) -> PathBuf {
    // Installed layout: <install>/bin/console-mcp.exe
    if let Some(parent) = exe_dir.parent() {
        if parent.join("host").is_dir() {
            return parent.to_path_buf();
        }
        // Repo dev layout: <repo>/rust/target/(debug|release)/console-mcp.exe
        if let Some(target) = parent.parent() {
            if let Some(repo) = target.parent() {
                if repo.join("host").is_dir() {
                    return repo.to_path_buf();
                }
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn default_codex_home() -> PathBuf {
    home_dir().join(".codex")
}

pub fn is_proxy_launcher(path: &str) -> bool {
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.to_ascii_lowercase().contains("uc-codex-proxy-launcher"))
}

fn read_json_object(path: &Path) -> Option<Value> {
    let raw = std::fs::read_to_string(path).ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.is_object().then_some(val)
}

/// Read top-level `model = "..."` from `$CODEX_HOME/config.toml` before the first `[section]`.
pub fn read_codex_model_from_toml(codex_home: &Path) -> String {
    let Ok(raw) = std::fs::read_to_string(codex_home.join("config.toml")) else {
        return String::new();
    };
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t.starts_with('[') {
            break;
        }
        if let Some(rest) = t.strip_prefix("model") {
            let rest = rest.trim_start();
            if let Some(val) = rest.strip_prefix('=') {
                let cleaned = val
                    .trim()
                    .trim_matches(|c| c == '"' || c == '\'')
                    .trim();
                if !cleaned.is_empty() {
                    return cleaned.to_string();
                }
            }
        }
    }
    String::new()
}

/// Runtime-only member override matching `shared/recall-host-settings.mjs`.
pub fn member_recall_enabled(data_root: &Path, agent_id: &str, legacy_enabled: bool) -> bool {
    if data_root.as_os_str().is_empty() || agent_id.trim().is_empty() {
        return legacy_enabled;
    }
    let path = data_root.join("memory").join("recall-host-settings.json");
    let raw = match std::fs::read_to_string(&path) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return legacy_enabled,
        Err(_) => return false,
    };
    let Ok(doc) = serde_json::from_str::<Value>(&raw) else {
        return false;
    };
    if doc.get("version").and_then(Value::as_i64) != Some(1) {
        return false;
    }
    let Some(members) = doc.get("members").and_then(Value::as_object) else {
        return false;
    };
    let key = agent_id.trim().to_ascii_lowercase();
    match members.get(&key) {
        Some(v) => v.as_bool() == Some(true),
        None => legacy_enabled,
    }
}

/// Locate the real official `codex` CLI executable, skipping the legacy proxy launcher.
pub fn find_codex_exe() -> PathBuf {
    #[cfg(windows)]
    if let Some(store) = find_windows_store_codex_exe() {
        return store;
    }

    #[cfg(windows)]
    {
        let bin_dir = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home_dir().join("AppData").join("Local"))
            .join("OpenAI")
            .join("Codex")
            .join("bin");
        if let Some(found) = find_newest_codex_in_dir(&bin_dir, "codex.exe") {
            return found;
        }
    }

    if let Some(found) = find_codex_in_path() {
        return found;
    }
    PathBuf::new()
}

#[cfg(windows)]
fn find_windows_store_codex_exe() -> Option<PathBuf> {
    use std::os::windows::process::CommandExt;
    let out = std::process::Command::new("powershell.exe")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            "(Get-AppxPackage -Name OpenAI.Codex -ErrorAction SilentlyContinue | Sort-Object Version -Descending | Select-Object -First 1).InstallLocation",
        ])
        .creation_flags(0x0800_0000)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let loc = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if loc.is_empty() {
        return None;
    }
    let exe = PathBuf::from(loc).join("app").join("resources").join("codex.exe");
    exe.is_file().then_some(exe)
}

#[cfg(windows)]
fn find_newest_codex_in_dir(dir: &Path, bin_name: &str) -> Option<PathBuf> {
    if !dir.is_dir() {
        return None;
    }
    let mut hits: Vec<(u128, PathBuf)> = Vec::new();
    let push_if = |p: PathBuf, hits: &mut Vec<(u128, PathBuf)>| {
        if p.is_file() && !is_proxy_launcher(&p.to_string_lossy()) {
            let mtime = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis())
                .unwrap_or(0);
            hits.push((mtime, p));
        }
    };
    push_if(dir.join(bin_name), &mut hits);
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let sub = entry.path();
            if sub.is_dir() {
                push_if(sub.join(bin_name), &mut hits);
            }
        }
    }
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    hits.into_iter().next().map(|(_, p)| p)
}

fn find_codex_in_path() -> Option<PathBuf> {
    let raw = std::env::var_os("PATH")?;
    let names: &[&str] = if cfg!(windows) {
        &["codex.exe", "codex.cmd"]
    } else {
        &["codex"]
    };
    for dir in std::env::split_paths(&raw) {
        for name in names {
            let full = dir.join(name);
            if full.is_file() && !is_proxy_launcher(&full.to_string_lossy()) {
                return Some(full);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_top_level_model_only() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(
            tmp.path().join("config.toml"),
            "# comment\nmodel = 'gpt-6.2-sol'\n[mcp_servers.x]\nmodel = \"wrong\"\n",
        )
        .unwrap();
        assert_eq!(read_codex_model_from_toml(tmp.path()), "gpt-6.2-sol");
    }

    #[test]
    fn member_recall_override_respects_version_and_case() {
        let tmp = tempfile::tempdir().unwrap();
        let mem = tmp.path().join("memory");
        std::fs::create_dir_all(&mem).unwrap();
        assert!(member_recall_enabled(tmp.path(), "codex", true));
        std::fs::write(
            mem.join("recall-host-settings.json"),
            r#"{"version":1,"members":{"codex":false}}"#,
        )
        .unwrap();
        assert!(!member_recall_enabled(tmp.path(), "Codex", true));
        assert!(member_recall_enabled(tmp.path(), "other", true));
    }
}
