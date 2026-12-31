//! Antigravity host configuration (mirrors `host/antigravity/lib/config.mjs`).

use crate::codex_host::config::{home_dir, member_recall_enabled};
use crate::codex_host::crypto::sha256_hex;
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct AgyConfig {
    pub config_path: PathBuf,
    pub plugin_data_dir: PathBuf,
    pub state_dir: PathBuf,
    pub scope_hash: String,
    pub agent_id: String,
    pub nick: String,
    pub model: String,
    pub console_host: String,
    pub console_port: u16,
    pub office_port: u16,
    pub memory_port: u16,
    pub media_port: u16,
    pub data_root: PathBuf,
    pub console_url: String,
    pub office_url: String,
    pub memory_url: String,
    pub callback_port: u16,
    pub conversations_dir: PathBuf,
    pub summaries_db_path: PathBuf,
    pub ls_exe: PathBuf,
    pub daemon_dir: PathBuf,
    pub nudge_enabled: bool,
    pub nudge_wait_ms: u64,
    pub garden_same_turn_hook: bool,
    pub subagent_prompt_filter: bool,
    pub transcript_ingest_enabled: bool,
    pub unified_recall_enabled: bool,
    pub bili_auto_handover: bool,
    pub bili_auto_threshold_percent: f64,
    pub bili_auto_switch: bool,
    pub inject_wait_ms: u64,
    pub mood_wait_ms: u64,
    pub inject_mood: bool,
    pub emotion_report: bool,
    pub max_queue_items: usize,
    pub dedupe_size: usize,
    pub emit_lease_ms: i64,
}

impl AgyConfig {
    pub fn load() -> Self {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| PathBuf::from("."));
        let install_root = infer_install_root(&exe_dir);
        let default_host_root = install_root.join("host").join("antigravity");
        let default_data_root = install_root.join("data");

        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Some(p) = std::env::var_os("CONSOLE_ANTIGRAVITY_CONFIG").filter(|s| !s.is_empty()) {
            candidates.push(PathBuf::from(p));
        }
        if let Some(p) = std::env::var_os("PLUGIN_ROOT").filter(|s| !s.is_empty()) {
            candidates.push(PathBuf::from(p).join("config.json"));
        }
        candidates.push(default_host_root.join("config.json"));

        let mut file_cfg = Value::Object(Default::default());
        let mut config_path = PathBuf::new();
        for p in candidates {
            if let Ok(raw) = std::fs::read_to_string(&p) {
                if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                    if val.is_object() {
                        file_cfg = val;
                        config_path = p;
                        break;
                    }
                }
            }
        }

        let env_str = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        let str_cfg = |k: &str| file_cfg.get(k).and_then(Value::as_str).map(String::from);
        let u16_env = |k: &str| env_str(k).and_then(|v| v.parse::<u16>().ok());
        let u16_cfg = |k: &str| {
            file_cfg
                .get(k)
                .and_then(Value::as_u64)
                .and_then(|n| u16::try_from(n).ok())
        };
        let u64_env = |k: &str| env_str(k).and_then(|v| v.parse::<u64>().ok());
        let u64_cfg = |k: &str| file_cfg.get(k).and_then(Value::as_u64);
        let bool_env = |k: &str| {
            env_str(k).and_then(|v| match v.trim().to_ascii_lowercase().as_str() {
                "1" | "true" | "yes" => Some(true),
                "0" | "false" | "no" => Some(false),
                _ => None,
            })
        };
        let bool_cfg = |k: &str| file_cfg.get(k).and_then(Value::as_bool);

        let agent_id = env_str("CONSOLE_AGENT_ID")
            .or_else(|| str_cfg("agentId"))
            .unwrap_or_else(|| "antigravity".into())
            .trim()
            .to_ascii_lowercase();
        let nick = env_str("CONSOLE_NICK")
            .or_else(|| str_cfg("nick"))
            .unwrap_or_else(|| "Antigravity".into());
        let model = env_str("CONSOLE_MODEL")
            .or_else(|| str_cfg("model"))
            .unwrap_or_else(|| "gemini".into());
        let console_host = env_str("CONSOLE_HOST")
            .or_else(|| str_cfg("consoleHost"))
            .unwrap_or_else(|| "127.0.0.1".into());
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
        let callback_port = u16_env("CONSOLE_CALLBACK_PORT")
            .or_else(|| u16_cfg("callbackPort"))
            .unwrap_or(19392);

        let data_root = env_str("CONSOLE_DATA_ROOT")
            .or_else(|| str_cfg("dataRoot"))
            .map(PathBuf::from)
            .unwrap_or(default_data_root);
        let resolved_data_root = std::fs::canonicalize(&data_root)
            .unwrap_or_else(|_| {
                if data_root.is_absolute() {
                    data_root.clone()
                } else {
                    std::env::current_dir().unwrap_or_default().join(&data_root)
                }
            });
        // Strip Windows verbatim prefix so scopeHash matches Node `path.resolve(dataRoot)`.
        let resolved_str = strip_verbatim(&resolved_data_root.to_string_lossy());

        let console_url = format!("http://{console_host}:{console_port}");
        let office_url = format!("http://{console_host}:{office_port}");
        let memory_url = format!("http://{console_host}:{memory_port}");

        let plugin_data_dir = env_str("CONSOLE_ANTIGRAVITY_DATA")
            .or_else(|| env_str("PLUGIN_DATA"))
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                home_dir()
                    .join(".gemini")
                    .join("antigravity")
                    .join("plugin_data")
                    .join("unified-console")
            });

        let scope_input = json!([console_url, agent_id, resolved_str]).to_string();
        let scope_hash = sha256_hex(scope_input.as_bytes())[..16].to_string();
        let state_dir = plugin_data_dir.join("scopes").join(&scope_hash);

        let default_conv_dir = home_dir()
            .join(".gemini")
            .join("antigravity")
            .join("conversations");
        let conversations_dir = env_str("CONSOLE_ANTIGRAVITY_CONVERSATIONS_DIR")
            .or_else(|| str_cfg("conversationsDir").filter(|s| !s.trim().is_empty()))
            .map(PathBuf::from)
            .unwrap_or(default_conv_dir);

        let default_summaries_db = home_dir()
            .join(".gemini")
            .join("antigravity")
            .join("conversation_summaries.db");
        let summaries_db_path = env_str("CONSOLE_ANTIGRAVITY_SUMMARIES_DB")
            .or_else(|| env_str("ANTIGRAVITY_SUMMARIES_DB"))
            .or_else(|| str_cfg("summariesDbPath").filter(|s| !s.trim().is_empty()))
            .map(PathBuf::from)
            .unwrap_or(default_summaries_db);

        let ls_exe = env_str("CONSOLE_ANTIGRAVITY_LS_EXE")
            .or_else(|| str_cfg("lsExe").filter(|s| !s.trim().is_empty()))
            .map(PathBuf::from)
            .unwrap_or_default();
        let daemon_dir = env_str("CONSOLE_ANTIGRAVITY_DAEMON_DIR")
            .or_else(|| str_cfg("daemonDir").filter(|s| !s.trim().is_empty()))
            .map(PathBuf::from)
            .unwrap_or_default();

        let legacy_recall = bool_env("CONSOLE_UNIFIED_RECALL")
            .or_else(|| bool_cfg("unifiedRecallEnabled"))
            .unwrap_or(false);
        let unified_recall_enabled = member_recall_enabled(&data_root, &agent_id, legacy_recall);

        Self {
            config_path,
            plugin_data_dir,
            state_dir,
            scope_hash,
            agent_id,
            nick,
            model,
            console_host,
            console_port,
            office_port,
            memory_port,
            media_port,
            data_root,
            console_url,
            office_url,
            memory_url,
            callback_port,
            conversations_dir,
            summaries_db_path,
            ls_exe,
            daemon_dir,
            nudge_enabled: bool_env("CONSOLE_ANTIGRAVITY_NUDGE")
                .or_else(|| bool_cfg("nudgeEnabled"))
                .unwrap_or(true),
            nudge_wait_ms: u64_env("CONSOLE_ANTIGRAVITY_NUDGE_WAIT_MS")
                .or_else(|| u64_cfg("nudgeWaitMs"))
                .unwrap_or(8000),
            garden_same_turn_hook: bool_env("CONSOLE_ANTIGRAVITY_GARDEN_SAME_TURN")
                .or_else(|| bool_cfg("gardenSameTurnHook"))
                .unwrap_or(false),
            subagent_prompt_filter: bool_env("CONSOLE_SUBAGENT_PROMPT_FILTER")
                .or_else(|| bool_cfg("subagentPromptFilter"))
                .unwrap_or(true),
            transcript_ingest_enabled: bool_env("CONSOLE_ANTIGRAVITY_TRANSCRIPT_INGEST")
                .or_else(|| bool_cfg("transcriptIngestEnabled"))
                .unwrap_or(false),
            unified_recall_enabled,
            bili_auto_handover: bool_env("CONSOLE_ANTIGRAVITY_BILI_AUTO")
                .or_else(|| bool_cfg("biliAutoHandover"))
                .unwrap_or(true),
            bili_auto_threshold_percent: u64_env("CONSOLE_ANTIGRAVITY_BILI_THRESHOLD")
                .or_else(|| u64_cfg("biliAutoThresholdPercent"))
                .unwrap_or(70) as f64,
            bili_auto_switch: bool_env("CONSOLE_ANTIGRAVITY_BILI_SWITCH")
                .or_else(|| bool_cfg("biliAutoSwitch"))
                .unwrap_or(true),
            inject_wait_ms: u64_env("CONSOLE_INJECT_WAIT_MS")
                .or_else(|| u64_cfg("injectWaitMs"))
                .unwrap_or(1500),
            mood_wait_ms: u64_env("CONSOLE_MOOD_WAIT_MS")
                .or_else(|| u64_cfg("moodWaitMs"))
                .unwrap_or(1200),
            inject_mood: bool_env("CONSOLE_INJECT_MOOD")
                .or_else(|| bool_cfg("injectMood"))
                .unwrap_or(true),
            emotion_report: bool_env("CONSOLE_EMOTION_REPORT")
                .or_else(|| bool_cfg("emotionReport"))
                .unwrap_or(true),
            max_queue_items: u64_env("CONSOLE_MAX_QUEUE_ITEMS")
                .or_else(|| u64_cfg("maxQueueItems"))
                .unwrap_or(100) as usize,
            dedupe_size: u64_cfg("dedupeSize").unwrap_or(200) as usize,
            emit_lease_ms: u64_env("CONSOLE_EMIT_LEASE_MS")
                .or_else(|| u64_cfg("emitLeaseMs"))
                .unwrap_or(15_000) as i64,
        }
    }

    pub fn wake_queue_file(&self) -> PathBuf {
        self.state_dir.join("wake-queue.json")
    }

    pub fn turns_file(&self) -> PathBuf {
        self.state_dir.join("turns.json")
    }

    pub fn runtime_file(&self) -> PathBuf {
        self.state_dir.join("runtime.json")
    }
}

fn strip_verbatim(s: &str) -> String {
    s.strip_prefix(r"\\?\").unwrap_or(s).to_string()
}

fn infer_install_root(exe_dir: &Path) -> PathBuf {
    if let Some(parent) = exe_dir.parent() {
        if parent.join("host").is_dir() {
            return parent.to_path_buf();
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_hash_is_16_hex_chars() {
        let cfg = AgyConfig::load();
        assert_eq!(cfg.scope_hash.len(), 16);
        assert!(cfg.scope_hash.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
