//! Modular Remote MCP Hub Engine.
//!
//! Provides:
//! - Structured built-in UC module catalog (`uc.console`, `uc.memory`, `uc.office`, `uc.maint`,
//!   `uc.git`, `uc.bili`, `uc.douyin`, and dynamically detected `uc.garden`) with per-tool toggle
//!   and optional read-only op filtering.
//! - External custom MCP module configuration & validation (`stdio` child process or loopback `http`).
//! - Managed external MCP client runtime (`ExternalModuleManager`) with Windows Job Object teardown,
//!   protocol handshake (`initialize` -> `notifications/initialized` -> `tools/list`), prefixing,
//!   on-demand probe, and hot-reload reconciliation.

use crate::garden::GardenCtx;
use crate::tools::{
    extended_memory_tool_def, maint_profile_tools_list, visible_tools_with_garden,
    CATALOG_CONSOLE_BRIEFS, CATALOG_MEMORY_BRIEFS, CATALOG_OFFICE_BRIEFS, GARDEN_PRESENCE,
    GARDEN_READ, GARDEN_WRITE, PROTOCOL_VERSION, SERVER_VERSION,
};
use reqwest::Client;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::sync::Mutex as AsyncMutex;

pub const MOD_CONSOLE: &str = "uc.console";
pub const MOD_MEMORY: &str = "uc.memory";
pub const MOD_OFFICE: &str = "uc.office";
pub const MOD_MAINT: &str = "uc.maint";
pub const MOD_GIT: &str = "uc.git";
pub const MOD_BILI: &str = "uc.bili";
pub const MOD_DOUYIN: &str = "uc.douyin";
pub const MOD_GARDEN: &str = "uc.garden";
pub const HUB_TOOLS_NAME: &str = "hub_tools";

pub const MAX_CUSTOM_MODULES: usize = 32;
const DEFAULT_EXTERNAL_TIMEOUT_MS: u64 = 30_000;
const MIN_EXTERNAL_TIMEOUT_MS: u64 = 2_000;
const MAX_EXTERNAL_TIMEOUT_MS: u64 = 120_000;
const MAX_TOOLS_PAGES: usize = 10;
const MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const MAX_HEADER_LINE_BYTES: usize = 16 * 1024;
const MAX_HEADER_LINES: usize = 64;

const STRIPPED_GATEWAY_ENV_VARS: &[&str] = &[
    "CONSOLE_MAINTENANCE_TOKEN",
    "CONSOLE_GATEWAY_ADMIN_TOKEN",
    "CONSOLE_TRUSTED_PROXY_SECRET",
    "CONSOLE_INTERNAL_TOKEN",
    "CONSOLE_REMOTE_MCP_TOKEN",
    "CONSOLE_REMOTE_MCP_MAINT_TOKEN",
    "CONSOLE_GIT_ASKPASS",
    "CONSOLE_OFFICE_UI_TOKEN",
    "UC_TSNET_CONTROL_TOKEN",
];

fn is_sensitive_env_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    if STRIPPED_GATEWAY_ENV_VARS.iter().any(|k| *k == upper) {
        return true;
    }
    (upper.starts_with("CONSOLE_") || upper.starts_with("UC_"))
        && (upper.ends_with("_TOKEN")
            || upper.ends_with("_SECRET")
            || upper.ends_with("_KEY")
            || upper.ends_with("_PASSWORD"))
}

fn is_dangerous_loader_env_key(key: &str) -> bool {
    let upper = key.trim().to_ascii_uppercase();
    matches!(upper.as_str(), "PATH" | "LD_PRELOAD" | "LD_LIBRARY_PATH") || upper.starts_with("DYLD_")
}

fn is_blocked_custom_env_key(key: &str) -> bool {
    is_sensitive_env_key(key) || is_dangerous_loader_env_key(key)
}

pub const CONSOLE_DEFAULT_TOOLS: &[&str] = &["now", "console_status", "console_whoami"];
pub const CONSOLE_ALL_TOOLS: &[&str] = &[
    "now",
    "console_status",
    "console_whoami",
    "console_list_agents",
    "console_list_sessions",
    "console_ensure",
    "open_account",
    "console_register_session",
    "console_bind_session",
    "console_unbind_session",
    "console_switch_session",
    "console_remove_agent",
];

pub const MEMORY_DEFAULT_TOOLS: &[&str] = &[
    "memory_search",
    "memory_get",
    "memory_list",
    "memory_write",
    "memory_edit",
    "pool_search",
    "pool_write",
    "memory_call",
];
pub const MEMORY_ALL_TOOLS: &[&str] = &[
    "memory_search",
    "memory_get",
    "memory_list",
    "memory_write",
    "memory_edit",
    "pool_search",
    "pool_write",
    "memory_call",
    "transcript_search",
    "transcript_context",
    "episodic_draft",
    "memory_budget",
    "feel",
];

pub const OFFICE_DEFAULT_TOOLS: &[&str] = &[
    "office_call",
    "office_members",
    "office_send",
    "office_tools",
];
pub const OFFICE_ALL_TOOLS: &[&str] = &[
    "office_call",
    "office_members",
    "office_send",
    "office_tools",
    "office_send_image",
];

pub const MAINT_ALL_TOOLS: &[&str] = &[
    "maint_status",
    "maint_claim",
    "maint_apply",
    "maint_category_register",
    "maint_static_reclassify",
    "maint_static_merge",
    "transcript_search",
    "transcript_context",
    "memory_get",
    "memory_search",
];

pub const GIT_ALL_TOOLS: &[&str] = &["git_ops", "git_call"];
pub const BILI_ALL_TOOLS: &[&str] = &["bili_ops", "bili_call"];
pub const DOUYIN_ALL_TOOLS: &[&str] = &["douyin_ops", "douyin_call"];
pub const GARDEN_ALL_TOOLS: &[&str] = &[GARDEN_READ, GARDEN_WRITE, GARDEN_PRESENCE];

/// Read-only ops allowed when `uc.git` has `readOnly = true`.
pub const GIT_READ_ONLY_OPS: &[&str] = &[
    "version",
    "repos",
    "graph",
    "status",
    "show",
    "merge_preview",
    "merge_state",
    "diff_between",
    "branch_upstream",
    "branch_status",
    "fetch",
];

/// Read-only ops allowed when `uc.bili` has `readOnly = true`.
pub const BILI_READ_ONLY_OPS: &[&str] = &[
    "video",
    "subtitle",
    "subtitle_has",
    "search",
    "recommend",
    "comments",
    "danmaku",
    "frames",
    "im_sessions",
    "im_messages",
    "im_unread",
    "im_inbox",
    "seen_list",
    "seen_has",
    "profile_get",
    "digest_list",
    "pick",
    "status",
    "config_get",
];

/// Read-only ops allowed when `uc.douyin` has `readOnly = true`.
pub const DOUYIN_READ_ONLY_OPS: &[&str] = &[
    "auth_status",
    "search_all",
    "search_video",
    "search_image_text",
    "search_users",
    "video_list",
    "video_get",
    "video_text",
    "comment_list",
    "comment_reply_list",
    "user_profile",
    "user_follower_count",
    "user_likes",
    "user_favorites",
    "user_following",
    "user_mutuals",
    "history_video",
    "history_live",
    "history_comment",
    "history_search",
    "status",
    "config_get",
    "cli_version",
    "cli_check_update",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinModuleConfig {
    pub enabled: bool,
    #[serde(default)]
    pub enabled_tools: Vec<String>,
    #[serde(default)]
    pub read_only: bool,
    /// 为 true 时该模块工具折叠进 `hub_tools` 按需发现，不直接占 `tools/list` 上下文
    #[serde(default)]
    pub lazy: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum CustomTransport {
    Stdio,
    Http,
}

fn default_true() -> bool {
    true
}

fn default_timeout_ms() -> u64 {
    DEFAULT_EXTERNAL_TIMEOUT_MS
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CustomModuleConfig {
    pub id: String,
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    pub transport: CustomTransport,
    #[serde(default)]
    pub command: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub tool_prefix: Option<String>,
    #[serde(default)]
    pub disabled_tools: Vec<String>,
    #[serde(default = "default_timeout_ms")]
    pub timeout_ms: u64,
    /// 为 true 时该外部模块折叠进 `hub_tools` 按需发现，避免大量外部工具撑爆上下文
    #[serde(default)]
    pub lazy: bool,
}

impl CustomModuleConfig {
    pub fn effective_prefix(&self) -> String {
        match self.tool_prefix.as_deref().map(str::trim) {
            Some(p) if !p.is_empty() => p.to_string(),
            _ => format!("{}__", self.id),
        }
    }

    pub fn effective_timeout(&self) -> Duration {
        let clamped = self
            .timeout_ms
            .clamp(MIN_EXTERNAL_TIMEOUT_MS, MAX_EXTERNAL_TIMEOUT_MS);
        Duration::from_millis(clamped)
    }

    pub fn is_tool_enabled(&self, raw_tool_name: &str) -> bool {
        !self.disabled_tools.iter().any(|t| t == raw_tool_name)
    }

    /// Connection fingerprint: changes only when transport/process/endpoint config changes.
    /// Toggling `disabled_tools` or `name` does NOT need to restart the child process.
    fn runtime_fingerprint(&self) -> String {
        serde_json::to_string(&json!({
            "transport": self.transport,
            "command": self.command,
            "args": self.args,
            "env": self.env,
            "cwd": self.cwd,
            "url": self.url,
            "headers": self.headers,
            "timeoutMs": self.timeout_ms,
        }))
        .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct HubModulesConfig {
    #[serde(default)]
    pub builtins: BTreeMap<String, BuiltinModuleConfig>,
    #[serde(default)]
    pub custom: Vec<CustomModuleConfig>,
}

impl Default for HubModulesConfig {
    fn default() -> Self {
        Self::default_with_legacy(true, false)
    }
}

impl HubModulesConfig {
    pub fn default_with_legacy(enable_standard: bool, enable_maint: bool) -> Self {
        let mut builtins = BTreeMap::new();
        builtins.insert(
            MOD_CONSOLE.to_string(),
            BuiltinModuleConfig {
                enabled: enable_standard,
                enabled_tools: CONSOLE_DEFAULT_TOOLS.iter().map(|s| s.to_string()).collect(),
                read_only: false,
                lazy: false,
            },
        );
        builtins.insert(
            MOD_MEMORY.to_string(),
            BuiltinModuleConfig {
                enabled: enable_standard,
                enabled_tools: MEMORY_DEFAULT_TOOLS.iter().map(|s| s.to_string()).collect(),
                read_only: false,
                lazy: false,
            },
        );
        builtins.insert(
            MOD_OFFICE.to_string(),
            BuiltinModuleConfig {
                enabled: enable_standard,
                enabled_tools: OFFICE_DEFAULT_TOOLS.iter().map(|s| s.to_string()).collect(),
                read_only: false,
                lazy: false,
            },
        );
        builtins.insert(
            MOD_MAINT.to_string(),
            BuiltinModuleConfig {
                enabled: enable_maint,
                enabled_tools: MAINT_ALL_TOOLS.iter().map(|s| s.to_string()).collect(),
                read_only: false,
                lazy: false,
            },
        );
        builtins.insert(
            MOD_GIT.to_string(),
            BuiltinModuleConfig {
                enabled: false,
                enabled_tools: GIT_ALL_TOOLS.iter().map(|s| s.to_string()).collect(),
                read_only: true,
                lazy: true,
            },
        );
        builtins.insert(
            MOD_BILI.to_string(),
            BuiltinModuleConfig {
                enabled: false,
                enabled_tools: BILI_ALL_TOOLS.iter().map(|s| s.to_string()).collect(),
                read_only: true,
                lazy: true,
            },
        );
        builtins.insert(
            MOD_DOUYIN.to_string(),
            BuiltinModuleConfig {
                enabled: false,
                enabled_tools: DOUYIN_ALL_TOOLS.iter().map(|s| s.to_string()).collect(),
                read_only: true,
                lazy: true,
            },
        );
        builtins.insert(
            MOD_GARDEN.to_string(),
            BuiltinModuleConfig {
                enabled: false,
                enabled_tools: GARDEN_ALL_TOOLS.iter().map(|s| s.to_string()).collect(),
                read_only: false,
                lazy: true,
            },
        );
        Self {
            builtins,
            custom: Vec::new(),
        }
    }

    /// Ensure all known built-in modules exist and strip unknown/invalid tool names.
    pub fn normalize(&mut self) {
        let defaults = Self::default();
        for (mod_id, def_cfg) in defaults.builtins {
            let allowed = builtin_all_tools(&mod_id);
            let entry = self
                .builtins
                .entry(mod_id.clone())
                .or_insert_with(|| def_cfg.clone());
            // Keep only valid tools for this module, deduplicated in catalog order.
            let set: HashSet<&str> = entry.enabled_tools.iter().map(String::as_str).collect();
            entry.enabled_tools = allowed
                .iter()
                .filter(|t| set.contains(**t))
                .map(|t| t.to_string())
                .collect();
        }
        // Remove unknown built-in keys
        self.builtins.retain(|k, _| is_known_builtin_module(k));
    }

    pub fn builtin(&self, id: &str) -> Option<&BuiltinModuleConfig> {
        self.builtins.get(id)
    }

    pub fn is_maint_enabled(&self) -> bool {
        self.builtins
            .get(MOD_MAINT)
            .map(|m| m.enabled)
            .unwrap_or(false)
    }

    /// True if ANY non-maintenance built-in module or custom module is enabled.
    pub fn has_any_non_maint_enabled(&self) -> bool {
        let builtin_any = self
            .builtins
            .iter()
            .any(|(k, m)| k != MOD_MAINT && m.enabled && !m.enabled_tools.is_empty());
        let custom_any = self.custom.iter().any(|c| c.enabled);
        builtin_any || custom_any
    }

    /// Check if a built-in non-maintenance tool is enabled in a specific module.
    pub fn is_builtin_tool_enabled(&self, module_id: &str, tool_name: &str) -> bool {
        self.builtins
            .get(module_id)
            .map(|m| m.enabled && m.enabled_tools.iter().any(|t| t == tool_name))
            .unwrap_or(false)
    }

    /// Find which non-maintenance built-in module owns `tool_name` and is currently enabled.
    pub fn resolve_enabled_builtin_owner(
        &self,
        tool_name: &str,
        garden_installed: bool,
    ) -> Option<&'static str> {
        let candidates: &[&str] = &[
            MOD_CONSOLE,
            MOD_MEMORY,
            MOD_OFFICE,
            MOD_GIT,
            MOD_BILI,
            MOD_DOUYIN,
            MOD_GARDEN,
        ];
        for &mod_id in candidates {
            if mod_id == MOD_GARDEN && !garden_installed {
                continue;
            }
            if builtin_all_tools(mod_id).contains(&tool_name)
                && self.is_builtin_tool_enabled(mod_id, tool_name)
            {
                return Some(mod_id);
            }
        }
        None
    }

    /// Check read-only op enforcement for `git_call`, `bili_call`, `douyin_call`.
    pub fn check_builtin_op_allowed(&self, module_id: &str, op: &str) -> Result<(), String> {
        let Some(cfg) = self.builtins.get(module_id) else {
            return Err(format!("未知内置模块：{module_id}"));
        };
        if !cfg.read_only {
            return Ok(());
        }
        let allowed = match module_id {
            MOD_GIT => GIT_READ_ONLY_OPS,
            MOD_BILI => BILI_READ_ONLY_OPS,
            MOD_DOUYIN => DOUYIN_READ_ONLY_OPS,
            _ => return Ok(()),
        };
        if allowed.contains(&op) {
            Ok(())
        } else {
            Err(format!(
                "模块 `{module_id}` 当前处于只读模式，不允许执行写/管理操作 `{op}`"
            ))
        }
    }
}

pub fn is_known_builtin_module(id: &str) -> bool {
    matches!(
        id,
        MOD_CONSOLE
            | MOD_MEMORY
            | MOD_OFFICE
            | MOD_MAINT
            | MOD_GIT
            | MOD_BILI
            | MOD_DOUYIN
            | MOD_GARDEN
    )
}

pub fn builtin_module_display_name(id: &str) -> &'static str {
    match id {
        MOD_CONSOLE => "控制台与身份",
        MOD_MEMORY => "记忆库",
        MOD_OFFICE => "办公室",
        MOD_MAINT => "记忆维护（专用）",
        MOD_GIT => "Git 仓库",
        MOD_BILI => "B 站",
        MOD_DOUYIN => "抖音",
        MOD_GARDEN => "场景扩展",
        _ => "内置模块",
    }
}

/// Definition of the lazy-loading meta-tool exposed when one or more enabled modules are folded.
pub fn hub_tools_def(folded_summary: &[(String, String, usize)]) -> Value {
    let mod_hints: Vec<String> = folded_summary
        .iter()
        .map(|(id, name, cnt)| format!("{id}({name},{cnt})"))
        .collect();
    let desc = if mod_hints.is_empty() {
        "按需发现并调用已折叠模块工具：list 查目录，schema 查参数，call 按 name/args 调用。".to_string()
    } else {
        format!(
            "按需发现并调用已折叠模块工具：list 查目录（可按 module/query 过滤），schema 查参数，call 按 name/args 调用。已折叠模块：{}",
            mod_hints.join("、")
        )
    };
    json!({
        "name": HUB_TOOLS_NAME,
        "description": desc,
        "inputSchema": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "schema", "call"],
                    "description": "list=列已折叠工具目录；schema=取单个工具完整 inputSchema；call=调用指定工具"
                },
                "module": {
                    "type": "string",
                    "description": "action=list 时可选：按模块 ID 过滤，例如 uc.git 或 blender"
                },
                "query": {
                    "type": "string",
                    "description": "action=list 时可选：按工具名或描述关键词过滤"
                },
                "name": {
                    "type": "string",
                    "description": "action=schema 或 call 时必填：完整工具名（如 git_call 或 blender__look）"
                },
                "args": {
                    "type": "object",
                    "description": "action=call 时传给目标工具的参数对象"
                }
            },
            "required": ["action"]
        }
    })
}

pub fn builtin_all_tools(id: &str) -> &'static [&'static str] {
    match id {
        MOD_CONSOLE => CONSOLE_ALL_TOOLS,
        MOD_MEMORY => MEMORY_ALL_TOOLS,
        MOD_OFFICE => OFFICE_ALL_TOOLS,
        MOD_MAINT => MAINT_ALL_TOOLS,
        MOD_GIT => GIT_ALL_TOOLS,
        MOD_BILI => BILI_ALL_TOOLS,
        MOD_DOUYIN => DOUYIN_ALL_TOOLS,
        MOD_GARDEN => GARDEN_ALL_TOOLS,
        _ => &[],
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinToolMeta {
    pub name: String,
    pub default_enabled: bool,
    pub high_risk: bool,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BuiltinModuleMeta {
    pub id: String,
    pub name: String,
    pub requires_maint_auth: bool,
    pub supports_read_only: bool,
    pub tools: Vec<BuiltinToolMeta>,
}

fn tool_brief_summary(name: &str) -> &'static str {
    match name {
        "now" => "当前时间",
        "console_status" => "控制台与子服务状态",
        "console_whoami" => "当前成员身份与绑定",
        "console_list_agents" => "列出已注册成员",
        "console_list_sessions" => "列出已登记会话",
        "console_ensure" => "拉起控制台后端服务",
        "open_account" => "创建新成员账号与记忆层",
        "console_register_session" => "登记宿主会话",
        "console_bind_session" => "绑定会话到办公室/扩展",
        "console_unbind_session" => "解除会话绑定",
        "console_switch_session" => "请求宿主切换会话",
        "console_remove_agent" => "删除成员身份卡与绑定",
        "memory_search" => "语义与关键词检索记忆",
        "memory_get" => "读取单条记忆全文",
        "memory_list" => "列举类目或记忆清单",
        "memory_write" => "写入新记忆条目",
        "memory_edit" => "编辑已有记忆条目",
        "pool_search" => "检索短期竞争档",
        "pool_write" => "写入短期竞争档",
        "memory_call" => "记忆快捷操作（白名单）",
        "transcript_search" => "检索对话原话记录",
        "transcript_context" => "读取原话前后文",
        "episodic_draft" => "写入私有情景草稿",
        "memory_budget" => "查看或调整注入预算",
        "feel" => "上报成员情绪事件",
        "office_call" => "办公室快捷操作（白名单）",
        "office_members" => "列办公室成员与状态",
        "office_send" => "发送办公室消息",
        "office_tools" => "查办公室支持的工具",
        "office_send_image" => "发送图片附件到办公室",
        "maint_status" => "巡检维护队列与闸门",
        "maint_claim" => "领取维护任务租约",
        "maint_apply" => "提交维护整理结果",
        "maint_category_register" => "登记正式静态记忆类目",
        "maint_static_reclassify" => "批量调整静态记忆分类",
        "maint_static_merge" => "同范围原子合并静态记忆",
        "git_ops" => "查看 Git 支持的操作表",
        "git_call" => "执行 Git 查询或提交推送",
        "bili_ops" => "查看 B 站支持的操作表",
        "bili_call" => "执行 B 站查询或互动",
        "douyin_ops" => "查看抖音支持的操作表",
        "douyin_call" => "执行抖音查询或互动",
        "garden_read" => "读取场景状态",
        "garden_write" => "执行场景动作",
        "garden_presence" => "进入或离开场景",
        _ => "",
    }
}

fn is_high_risk_builtin_tool(name: &str) -> bool {
    matches!(
        name,
        "open_account"
            | "console_ensure"
            | "console_register_session"
            | "console_bind_session"
            | "console_unbind_session"
            | "console_switch_session"
            | "console_remove_agent"
            | "transcript_search"
            | "transcript_context"
            | "office_send_image"
            | "maint_claim"
            | "maint_apply"
            | "maint_category_register"
            | "maint_static_reclassify"
            | "maint_static_merge"
            | "git_call"
            | "bili_call"
            | "douyin_call"
    )
}

/// Build the full metadata catalog of built-in UC modules for UI display.
pub fn builtin_module_catalog(_data_root: &Path) -> Vec<BuiltinModuleMeta> {
    let garden_installed = crate::garden::scan_cached().installed;
    let defs: &[(&str, &str, &[&str], &[&str], bool, bool)] = &[
        (
            MOD_CONSOLE,
            "控制台与身份",
            CONSOLE_ALL_TOOLS,
            CONSOLE_DEFAULT_TOOLS,
            false,
            false,
        ),
        (
            MOD_MEMORY,
            "记忆库",
            MEMORY_ALL_TOOLS,
            MEMORY_DEFAULT_TOOLS,
            false,
            false,
        ),
        (
            MOD_OFFICE,
            "办公室",
            OFFICE_ALL_TOOLS,
            OFFICE_DEFAULT_TOOLS,
            false,
            false,
        ),
        (
            MOD_MAINT,
            "记忆维护（专用）",
            MAINT_ALL_TOOLS,
            MAINT_ALL_TOOLS,
            true,
            false,
        ),
        (
            MOD_GIT,
            "Git 仓库",
            GIT_ALL_TOOLS,
            GIT_ALL_TOOLS,
            false,
            true,
        ),
        (
            MOD_BILI,
            "B 站",
            BILI_ALL_TOOLS,
            BILI_ALL_TOOLS,
            false,
            true,
        ),
        (
            MOD_DOUYIN,
            "抖音",
            DOUYIN_ALL_TOOLS,
            DOUYIN_ALL_TOOLS,
            false,
            true,
        ),
        (
            MOD_GARDEN,
            "场景扩展",
            GARDEN_ALL_TOOLS,
            GARDEN_ALL_TOOLS,
            false,
            false,
        ),
    ];

    let mut out = Vec::new();
    for &(id, name, all, defaults, requires_maint_auth, supports_read_only) in defs {
        if id == MOD_GARDEN && !garden_installed {
            continue;
        }
        let tools = all
            .iter()
            .map(|&t| BuiltinToolMeta {
                name: t.to_string(),
                default_enabled: defaults.contains(&t),
                high_risk: is_high_risk_builtin_tool(t),
                summary: tool_brief_summary(t).to_string(),
            })
            .collect();
        out.push(BuiltinModuleMeta {
            id: id.to_string(),
            name: name.to_string(),
            requires_maint_auth,
            supports_read_only,
            tools,
        });
    }
    out
}

/// Resolve the JSON tool definition for a built-in tool name.
pub fn resolve_builtin_tool_def(
    agent_id: &str,
    data_root: &Path,
    name: &str,
    garden: &GardenCtx,
) -> Option<Value> {
    let visible = visible_tools_with_garden(agent_id, data_root, garden);
    if let Some(d) = visible
        .into_iter()
        .find(|d| d.get("name").and_then(Value::as_str) == Some(name))
    {
        return Some(d);
    }
    if let Some(d) = extended_memory_tool_def(name) {
        return Some(d);
    }
    if let Some(d) = catalog_explicit_tool_def(name) {
        return Some(d);
    }
    if let Some(b) = CATALOG_MEMORY_BRIEFS
        .iter()
        .chain(CATALOG_OFFICE_BRIEFS.iter())
        .chain(CATALOG_CONSOLE_BRIEFS.iter())
        .find(|b| b.name == name)
    {
        let desc = if b.args.is_empty() {
            b.what.to_string()
        } else {
            format!("{}（参数：{}）", b.what, b.args)
        };
        return Some(json!({
            "name": b.name,
            "description": desc,
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": true }
        }));
    }
    maint_profile_tools_list(agent_id, data_root, true)
        .into_iter()
        .find(|d| d.get("name").and_then(Value::as_str) == Some(name))
}

fn catalog_explicit_tool_def(name: &str) -> Option<Value> {
    match name {
        "memory_list" => Some(json!({
            "name": "memory_list",
            "description": "列记忆库类目或条目清单（查本人交接：domain=handover + mine=true + workspace）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "categories": { "type": "boolean" },
                    "category": { "type": "string" },
                    "domain": { "type": "string" },
                    "mine": { "type": "boolean" },
                    "workspace": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }
        })),
        "memory_edit" => Some(json!({
            "name": "memory_edit",
            "description": "改一条已有记忆（追加、片段替换或改标题/摘要/类目），支持 expectedVersion 乐观锁。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "id": { "type": "integer" },
                    "append": { "type": "string" },
                    "replace": { "type": "object" },
                    "body": { "type": "string" },
                    "newTitle": { "type": "string" },
                    "summary": { "type": "string" },
                    "category": { "type": "string" },
                    "status": { "type": "string" },
                    "expectedVersion": { "type": "integer" },
                    "note": { "type": "string" }
                },
                "required": ["id"]
            }
        })),
        "pool_search" => Some(json!({
            "name": "pool_search",
            "description": "检索竞争档（短期记忆池）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string" },
                    "kind": { "type": "string" },
                    "q": { "type": "string" },
                    "limit": { "type": "integer" }
                }
            }
        })),
        "pool_write" => Some(json!({
            "name": "pool_write",
            "description": "往竞争档（短期记忆池）记一条：工作区 + 事件类别 + 正文。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "workspace": { "type": "string" },
                    "kind": { "type": "string" },
                    "body": { "type": "string" },
                    "dryRun": { "type": "boolean" }
                },
                "required": ["workspace", "kind", "body"]
            }
        })),
        "office_send" => Some(json!({
            "name": "office_send",
            "description": "向办公室发送一条信封消息（入账 + 定向唤醒）。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "description": "收件人 ID 或 ID 数组" },
                    "type": { "type": "string" },
                    "data": { "type": "object" },
                    "inreplyto": { "type": "string" }
                },
                "required": ["to", "type", "data"]
            }
        })),
        "office_members" => Some(json!({
            "name": "office_members",
            "description": "列办公室全体成员卡与在线/忙闲状态。",
            "inputSchema": { "type": "object", "properties": {} }
        })),
        "office_send_image" => Some(json!({
            "name": "office_send_image",
            "description": "把本地图片/base64/图片链接存成办公室附件并发送消息。",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "to": { "description": "收件人 ID 或 ID 数组" },
                    "filePath": { "type": "string" },
                    "base64": { "type": "string" },
                    "imageUrl": { "type": "string" },
                    "text": { "type": "string" },
                    "type": { "type": "string" }
                },
                "required": ["to"]
            }
        })),
        _ => None,
    }
}

/// Validate a custom module configuration (strict loopback HTTP, safe ID & prefix).
pub fn validate_custom_module(
    cfg: &mut CustomModuleConfig,
    self_port: Option<u16>,
) -> Result<(), String> {
    cfg.id = cfg.id.trim().to_ascii_lowercase();
    if cfg.id.is_empty() || cfg.id.len() > 32 {
        return Err("自定义模块 ID 长度必须在 1~32 字符之间".into());
    }
    if cfg.id.starts_with("uc.") || cfg.id == "uc" {
        return Err("自定义模块 ID 不能与内置模块前缀 `uc` 冲突".into());
    }
    let mut chars = cfg.id.bytes();
    let first_ok = chars
        .next()
        .map(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        .unwrap_or(false);
    let rest_ok = chars.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    if !first_ok || !rest_ok {
        return Err(format!(
            "自定义模块 ID `{}` 仅允许小写字母、数字、`-` 和 `_`，且须以字母或数字开头",
            cfg.id
        ));
    }

    cfg.name = cfg.name.trim().to_string();
    if cfg.name.is_empty() {
        cfg.name = cfg.id.clone();
    }

    if let Some(ref prefix) = cfg.tool_prefix {
        let p = prefix.trim().to_string();
        if p.is_empty() {
            cfg.tool_prefix = None;
        } else if p.len() > 40
            || !p
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
        {
            return Err(format!("工具前缀 `{p}` 包含非法字符或过长"));
        } else {
            cfg.tool_prefix = Some(p);
        }
    }

    cfg.timeout_ms = cfg
        .timeout_ms
        .clamp(MIN_EXTERNAL_TIMEOUT_MS, MAX_EXTERNAL_TIMEOUT_MS);

    for k in cfg.env.keys() {
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        if is_blocked_custom_env_key(key) {
            return Err(format!(
                "安全限制：自定义模块 `{}` 禁止覆盖环境变量 `{key}`",
                cfg.id
            ));
        }
    }

    match cfg.transport {
        CustomTransport::Stdio => {
            let cmd = cfg
                .command
                .as_deref()
                .map(str::trim)
                .unwrap_or("");
            if cmd.is_empty() {
                return Err(format!("Stdio 模块 `{}` 必须填写启动命令（command）", cfg.id));
            }
            cfg.command = Some(cmd.to_string());
            cfg.url = None;
        }
        CustomTransport::Http => {
            let raw_url = cfg.url.as_deref().map(str::trim).unwrap_or("");
            let parsed = reqwest::Url::parse(raw_url)
                .map_err(|e| format!("HTTP 模块 `{}` URL 无效：{e}", cfg.id))?;
            if parsed.scheme() != "http" && parsed.scheme() != "https" {
                return Err(format!("HTTP 模块 `{}` 仅支持 http/https 协议", cfg.id));
            }
            let host = parsed.host_str().unwrap_or("");
            let is_loopback = host.eq_ignore_ascii_case("localhost")
                || host == "127.0.0.1"
                || host == "[::1]"
                || host == "::1";
            if !is_loopback {
                return Err(format!(
                    "安全限制：HTTP 外部模块 `{}` 仅允许连接本机回环地址（127.0.0.1 / localhost / ::1），拒绝 `{host}`",
                    cfg.id
                ));
            }
            if let Some(sp) = self_port {
                let target_port = parsed.port_or_known_default().unwrap_or(80);
                if sp != 0 && target_port == sp {
                    return Err(format!(
                        "HTTP 外部模块 `{}` 不能指向网关自身端口 `{sp}`（会造成递归环路）",
                        cfg.id
                    ));
                }
            }
            cfg.url = Some(raw_url.to_string());
            cfg.command = None;
        }
    }

    Ok(())
}

pub fn validate_hub_modules(
    modules: &mut HubModulesConfig,
    self_port: Option<u16>,
) -> Result<(), String> {
    modules.normalize();
    if modules.custom.len() > MAX_CUSTOM_MODULES {
        return Err(format!(
            "自定义外部模块数量超出上限（最多 {MAX_CUSTOM_MODULES} 个）"
        ));
    }
    let mut seen_ids = HashSet::new();
    let mut seen_prefixes = HashSet::new();
    for m in &mut modules.custom {
        validate_custom_module(m, self_port)?;
        if !seen_ids.insert(m.id.clone()) {
            return Err(format!("存在重复的自定义模块 ID：`{}`", m.id));
        }
        let prefix = m.effective_prefix();
        if !seen_prefixes.insert(prefix.clone()) {
            return Err(format!("自定义模块工具前缀 `{prefix}` 重复，请修改避免冲突"));
        }
    }
    Ok(())
}

// ===========================================================================
// Windows Job Object (kill child tree when gateway exits)
// ===========================================================================

#[cfg(target_os = "windows")]
struct KillOnCloseJob(isize);

#[cfg(target_os = "windows")]
impl KillOnCloseJob {
    fn new() -> Option<Self> {
        const JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS: u32 = 9;
        const JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE: u32 = 0x0000_2000;

        #[repr(C)]
        #[derive(Default)]
        struct IoCounters {
            read_operation_count: u64,
            write_operation_count: u64,
            other_operation_count: u64,
            read_transfer_count: u64,
            write_transfer_count: u64,
            other_transfer_count: u64,
        }

        #[repr(C)]
        #[derive(Default)]
        struct JobObjectBasicLimitInformation {
            per_process_user_time_limit: i64,
            per_job_user_time_limit: i64,
            limit_flags: u32,
            minimum_working_set_size: usize,
            maximum_working_set_size: usize,
            active_process_limit: u32,
            affinity: usize,
            priority_class: u32,
            scheduling_class: u32,
        }

        #[repr(C)]
        #[derive(Default)]
        struct JobObjectExtendedLimitInformation {
            basic_limit_information: JobObjectBasicLimitInformation,
            io_info: IoCounters,
            process_memory_limit: usize,
            job_memory_limit: usize,
            peak_process_memory_used: usize,
            peak_job_memory_used: usize,
        }

        #[link(name = "kernel32")]
        extern "system" {
            fn CreateJobObjectW(attrs: *mut std::ffi::c_void, name: *const u16) -> isize;
            fn SetInformationJobObject(
                job: isize,
                class: u32,
                info: *const std::ffi::c_void,
                len: u32,
            ) -> i32;
            fn CloseHandle(handle: isize) -> i32;
        }

        unsafe {
            let h = CreateJobObjectW(std::ptr::null_mut(), std::ptr::null());
            if h == 0 {
                return None;
            }
            let mut info = JobObjectExtendedLimitInformation::default();
            info.basic_limit_information.limit_flags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let ok = SetInformationJobObject(
                h,
                JOB_OBJECT_EXTENDED_LIMIT_INFORMATION_CLASS,
                (&info as *const JobObjectExtendedLimitInformation).cast(),
                std::mem::size_of::<JobObjectExtendedLimitInformation>() as u32,
            );
            if ok == 0 {
                let _ = CloseHandle(h);
                return None;
            }
            Some(Self(h))
        }
    }

    fn assign_raw_handle(&self, raw_handle: isize) -> Result<(), String> {
        #[link(name = "kernel32")]
        extern "system" {
            fn AssignProcessToJobObject(job: isize, process: isize) -> i32;
        }
        if self.0 == 0 || raw_handle == 0 {
            return Err("Job Object 或子进程句柄无效".to_string());
        }
        let ok = unsafe { AssignProcessToJobObject(self.0, raw_handle) };
        if ok == 0 {
            return Err("AssignProcessToJobObject 失败".to_string());
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
impl Drop for KillOnCloseJob {
    fn drop(&mut self) {
        #[link(name = "kernel32")]
        extern "system" {
            fn CloseHandle(handle: isize) -> i32;
        }
        if self.0 != 0 {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = 0;
        }
    }
}

// ===========================================================================
// External MCP Client Runtime (Stdio & Streamable HTTP)
// ===========================================================================

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredExternalTool {
    pub raw_name: String,
    pub exposed_name: String,
    pub description: String,
    pub input_schema: Value,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalModuleStatus {
    pub id: String,
    pub name: String,
    pub enabled: bool,
    pub transport: CustomTransport,
    pub status: String, // "running" | "stopped" | "error"
    pub error: Option<String>,
    pub tool_prefix: String,
    pub total_tools: usize,
    pub enabled_tools: usize,
    pub tools: Vec<DiscoveredExternalTool>,
    pub last_sync_ms: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeModuleResult {
    pub ok: bool,
    pub latency_ms: u64,
    pub error: Option<String>,
    pub tools: Vec<DiscoveredExternalTool>,
}

struct StdioConn {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
    next_id: u64,
}

impl StdioConn {
    async fn spawn(
        cfg: &CustomModuleConfig,
        #[cfg(target_os = "windows")] job: Option<&KillOnCloseJob>,
    ) -> Result<Self, String> {
        let cmd_name = cfg
            .command
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "缺少启动命令".to_string())?;
        let mut cmd = Command::new(cmd_name);
        cmd.args(&cfg.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(cwd) = cfg.cwd.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            cmd.current_dir(cwd);
        }
        for var in STRIPPED_GATEWAY_ENV_VARS {
            cmd.env_remove(var);
        }
        for (k, _) in std::env::vars_os() {
            if let Some(ks) = k.to_str() {
                if is_sensitive_env_key(ks) {
                    cmd.env_remove(ks);
                }
            }
        }
        for (k, v) in &cfg.env {
            let key = k.trim();
            if !key.is_empty() && !is_blocked_custom_env_key(key) {
                cmd.env(key, v);
            }
        }
        #[cfg(target_os = "windows")]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = cmd
            .spawn()
            .map_err(|e| format!("启动子进程 `{cmd_name}` 失败：{e}"))?;

        #[cfg(target_os = "windows")]
        if let Some(j) = job {
            if let Some(h) = child.raw_handle() {
                if let Err(e) = j.assign_raw_handle(h as isize) {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return Err(format!("将子进程 `{cmd_name}` 绑定到 Job Object 失败：{e}"));
                }
            }
        }

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "无法获取子进程 stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "无法获取子进程 stdout".to_string())?;

        Ok(Self {
            child,
            stdin,
            stdout: BufReader::new(stdout),
            next_id: 1,
        })
    }

    async fn send_raw(&mut self, msg: &Value) -> Result<(), String> {
        let line = format!("{msg}\n");
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("写入子进程 stdin 失败：{e}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("刷新子进程 stdin 失败：{e}"))?;
        Ok(())
    }

    async fn read_next_json(&mut self) -> Result<Value, String> {
        read_next_json_from_reader(&mut self.stdout).await
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        tokio::time::timeout(timeout, async {
            self.send_raw(&req).await?;
            loop {
                let msg = self.read_next_json().await?;
                let resp_id = msg.get("id").and_then(Value::as_u64);
                if resp_id == Some(id) {
                    if let Some(err) = msg.get("error") {
                        let emsg = err
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("上游 MCP 返回错误");
                        return Err(emsg.to_string());
                    }
                    return Ok(msg.get("result").cloned().unwrap_or(Value::Null));
                }
                // Skip server-initiated notifications while waiting for our response
            }
        })
        .await
        .map_err(|_| format!("调用 `{method}` 超时（{}ms）", timeout.as_millis()))?
    }

    async fn notify(&mut self, method: &str, params: Value) -> Result<(), String> {
        let msg = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        self.send_raw(&msg).await
    }

    async fn kill(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
    }
}

struct HttpConn {
    client: Client,
    url: String,
    headers: BTreeMap<String, String>,
    session_id: Option<String>,
    next_id: AtomicU64,
}

impl HttpConn {
    fn new(cfg: &CustomModuleConfig) -> Result<Self, String> {
        let url = cfg
            .url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "缺少 HTTP URL".to_string())?
            .to_string();
        let client = Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(cfg.effective_timeout())
            .build()
            .map_err(|e| format!("初始化 HTTP 客户端失败：{e}"))?;
        Ok(Self {
            client,
            url,
            headers: cfg.headers.clone(),
            session_id: None,
            next_id: AtomicU64::new(1),
        })
    }

    async fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        let mut req = self
            .client
            .post(&self.url)
            .timeout(timeout)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        if let Some(ref sid) = self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        for (k, v) in &self.headers {
            let key = k.trim();
            if !key.is_empty() {
                req = req.header(key, v);
            }
        }
        let resp = req
            .json(&body)
            .send()
            .await
            .map_err(|e| format!("请求 `{}` 失败：{e}", self.url))?;
        if let Some(sid) = resp
            .headers()
            .get("mcp-session-id")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.session_id = Some(sid.to_string());
        }
        let status = resp.status();
        let ct = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let text = resp
            .text()
            .await
            .map_err(|e| format!("读取 HTTP 响应体失败：{e}"))?;
        if !status.is_success() {
            let snippet: String = text.chars().take(240).collect();
            return Err(format!("HTTP {}：{snippet}", status.as_u16()));
        }
        let msg = if ct.contains("text/event-stream") {
            parse_sse_jsonrpc_response(&text, id)?
        } else {
            serde_json::from_str::<Value>(&text)
                .map_err(|e| format!("解析上游 MCP JSON 响应失败：{e}"))?
        };
        if let Some(err) = msg.get("error") {
            let emsg = err
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("上游 MCP 返回错误");
            return Err(emsg.to_string());
        }
        Ok(msg.get("result").cloned().unwrap_or(Value::Null))
    }

    async fn notify(&mut self, method: &str, params: Value, timeout: Duration) {
        let body = json!({
            "jsonrpc": "2.0",
            "method": method,
            "params": params,
        });
        let mut req = self
            .client
            .post(&self.url)
            .timeout(timeout)
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json");
        if let Some(ref sid) = self.session_id {
            req = req.header("Mcp-Session-Id", sid);
        }
        for (k, v) in &self.headers {
            let key = k.trim();
            if !key.is_empty() {
                req = req.header(key, v);
            }
        }
        let _ = req.json(&body).send().await;
    }
}

async fn read_line_bounded<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
    max_bytes: usize,
) -> Result<Option<String>, String> {
    let mut buf = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| format!("读取子进程 stdout 失败：{e}"))?;
        if available.is_empty() {
            if buf.is_empty() {
                return Ok(None);
            }
            break;
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            if buf.len().saturating_add(take) > max_bytes {
                return Err(format!("子进程单行输出超过上限（{max_bytes} bytes）"));
            }
            buf.extend_from_slice(&available[..take]);
            reader.consume(take);
            break;
        }
        let len = available.len();
        if buf.len().saturating_add(len) > max_bytes {
            return Err(format!("子进程单行输出超过上限（{max_bytes} bytes）"));
        }
        buf.extend_from_slice(available);
        reader.consume(len);
    }
    String::from_utf8(buf)
        .map(Some)
        .map_err(|e| format!("子进程 stdout 不是合法 UTF-8：{e}"))
}

async fn read_next_json_from_reader<R: tokio::io::AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<Value, String> {
    loop {
        let Some(line) = read_line_bounded(reader, MAX_BODY_BYTES).await? else {
            return Err("子进程已关闭 stdout".into());
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        // Support LSP-style Content-Length framing if a server uses it
        if let Some(rest) = trimmed
            .strip_prefix("Content-Length:")
            .or_else(|| trimmed.strip_prefix("content-length:"))
        {
            let content_len: usize = rest
                .trim()
                .parse()
                .map_err(|_| format!("非法 Content-Length 头：{trimmed}"))?;
            if content_len > MAX_BODY_BYTES {
                return Err(format!(
                    "子进程 Content-Length ({content_len}) 超过上限（{MAX_BODY_BYTES} bytes）"
                ));
            }
            // Consume remaining headers until empty line (bounded)
            let mut header_count = 0usize;
            loop {
                header_count += 1;
                if header_count > MAX_HEADER_LINES {
                    return Err("子进程消息头行数超过上限".into());
                }
                let Some(hdr) = read_line_bounded(reader, MAX_HEADER_LINE_BYTES).await? else {
                    break;
                };
                if hdr.trim().is_empty() {
                    break;
                }
            }
            let mut buf = vec![0u8; content_len];
            reader
                .read_exact(&mut buf)
                .await
                .map_err(|e| format!("读取子进程消息体失败：{e}"))?;
            if let Ok(v) = serde_json::from_slice::<Value>(&buf) {
                return Ok(v);
            }
            continue;
        }
        if let Ok(v) = serde_json::from_str::<Value>(trimmed) {
            return Ok(v);
        }
        // Ignore non-JSON log lines printed to stdout by noisy MCP servers
    }
}

fn parse_sse_jsonrpc_response(text: &str, expected_id: u64) -> Result<Value, String> {
    let mut last_valid: Option<Value> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if let Some(data) = trimmed.strip_prefix("data:") {
            let payload = data.trim();
            if payload.is_empty() || payload == "[DONE]" {
                continue;
            }
            if let Ok(v) = serde_json::from_str::<Value>(payload) {
                if v.get("id").and_then(Value::as_u64) == Some(expected_id) {
                    return Ok(v);
                }
                last_valid = Some(v);
            }
        }
    }
    last_valid.ok_or_else(|| "SSE 响应中未找到有效 JSON-RPC 消息".to_string())
}

enum LiveTransport {
    Stdio(StdioConn),
    Http(HttpConn),
}

struct ManagedModuleEntry {
    config: CustomModuleConfig,
    fingerprint: String,
    transport: Option<LiveTransport>,
    status: String,
    error: Option<String>,
    raw_tools: Vec<Value>,
    last_sync_ms: i64,
}

impl ManagedModuleEntry {
    fn to_status(&self) -> ExternalModuleStatus {
        let prefix = self.config.effective_prefix();
        let mut tools = Vec::with_capacity(self.raw_tools.len());
        let mut enabled_cnt = 0usize;
        for t in &self.raw_tools {
            let raw_name = t
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if raw_name.is_empty() {
                continue;
            }
            let enabled = self.config.is_tool_enabled(&raw_name);
            if enabled {
                enabled_cnt += 1;
            }
            tools.push(DiscoveredExternalTool {
                exposed_name: format!("{prefix}{raw_name}"),
                raw_name,
                description: t
                    .get("description")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                input_schema: t
                    .get("inputSchema")
                    .cloned()
                    .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
                enabled,
            });
        }
        ExternalModuleStatus {
            id: self.config.id.clone(),
            name: self.config.name.clone(),
            enabled: self.config.enabled,
            transport: self.config.transport,
            status: self.status.clone(),
            error: self.error.clone(),
            tool_prefix: prefix,
            total_tools: tools.len(),
            enabled_tools: enabled_cnt,
            tools,
            last_sync_ms: self.last_sync_ms,
        }
    }
}

async fn handshake_and_list_tools(
    transport: &mut LiveTransport,
    timeout: Duration,
) -> Result<Vec<Value>, String> {
    let init_params = json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {},
        "clientInfo": {
            "name": "unified-console-mcp-hub",
            "version": SERVER_VERSION,
        }
    });
    match transport {
        LiveTransport::Stdio(c) => {
            c.request("initialize", init_params, timeout).await?;
            let _ = c.notify("notifications/initialized", json!({})).await;
            let mut all_tools = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..MAX_TOOLS_PAGES {
                let params = match cursor {
                    Some(ref cur) => json!({ "cursor": cur }),
                    None => json!({}),
                };
                let res = c.request("tools/list", params, timeout).await?;
                if let Some(arr) = res.get("tools").and_then(Value::as_array) {
                    all_tools.extend(arr.iter().cloned());
                }
                cursor = res
                    .get("nextCursor")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if cursor.is_none() {
                    break;
                }
            }
            Ok(all_tools)
        }
        LiveTransport::Http(c) => {
            c.request("initialize", init_params, timeout).await?;
            c.notify("notifications/initialized", json!({}), timeout).await;
            let mut all_tools = Vec::new();
            let mut cursor: Option<String> = None;
            for _ in 0..MAX_TOOLS_PAGES {
                let params = match cursor {
                    Some(ref cur) => json!({ "cursor": cur }),
                    None => json!({}),
                };
                let res = c.request("tools/list", params, timeout).await?;
                if let Some(arr) = res.get("tools").and_then(Value::as_array) {
                    all_tools.extend(arr.iter().cloned());
                }
                cursor = res
                    .get("nextCursor")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
                if cursor.is_none() {
                    break;
                }
            }
            Ok(all_tools)
        }
    }
}

pub struct ExternalModuleManager {
    modules: AsyncMutex<HashMap<String, Arc<AsyncMutex<ManagedModuleEntry>>>>,
    #[cfg(target_os = "windows")]
    job: Option<KillOnCloseJob>,
}

impl Default for ExternalModuleManager {
    fn default() -> Self {
        Self::new()
    }
}

impl ExternalModuleManager {
    pub fn new() -> Self {
        Self {
            modules: AsyncMutex::new(HashMap::new()),
            #[cfg(target_os = "windows")]
            job: KillOnCloseJob::new(),
        }
    }

    /// Reconcile running external modules with the latest config.
    /// Stops removed/disabled modules, restarts changed modules, and starts newly enabled ones.
    pub async fn sync_with_config(&self, configs: &[CustomModuleConfig], force_reload: bool) {
        let mut desired: HashMap<String, CustomModuleConfig> = HashMap::new();
        for c in configs {
            desired.insert(c.id.clone(), c.clone());
        }

        // 1. Collect entries to stop/remove or update
        let mut to_stop: Vec<Arc<AsyncMutex<ManagedModuleEntry>>> = Vec::new();
        let mut to_start: Vec<(CustomModuleConfig, Arc<AsyncMutex<ManagedModuleEntry>>)> = Vec::new();

        {
            let mut map = self.modules.lock().await;
            // Remove entries no longer in config
            let stale_ids: Vec<String> = map
                .keys()
                .filter(|k| !desired.contains_key(*k))
                .cloned()
                .collect();
            for id in stale_ids {
                if let Some(entry) = map.remove(&id) {
                    to_stop.push(entry);
                }
            }

            // Reconcile desired configs
            for cfg in configs {
                let fp = cfg.runtime_fingerprint();
                if let Some(existing_arc) = map.get(&cfg.id).cloned() {
                    let mut existing = existing_arc.lock().await;
                    let same_fp = existing.fingerprint == fp;
                    existing.config = cfg.clone();
                    if !cfg.enabled {
                        if let Some(LiveTransport::Stdio(mut s)) = existing.transport.take() {
                            s.kill().await;
                        } else {
                            existing.transport = None;
                        }
                        existing.status = "stopped".to_string();
                        existing.error = None;
                        existing.last_sync_ms = now_ms();
                    } else if force_reload || !same_fp || existing.transport.is_none() {
                        if let Some(LiveTransport::Stdio(mut s)) = existing.transport.take() {
                            s.kill().await;
                        } else {
                            existing.transport = None;
                        }
                        existing.fingerprint = fp;
                        drop(existing);
                        to_start.push((cfg.clone(), existing_arc));
                    }
                } else {
                    let entry = Arc::new(AsyncMutex::new(ManagedModuleEntry {
                        config: cfg.clone(),
                        fingerprint: fp,
                        transport: None,
                        status: if cfg.enabled {
                            "starting".to_string()
                        } else {
                            "stopped".to_string()
                        },
                        error: None,
                        raw_tools: Vec::new(),
                        last_sync_ms: now_ms(),
                    }));
                    map.insert(cfg.id.clone(), entry.clone());
                    if cfg.enabled {
                        to_start.push((cfg.clone(), entry));
                    }
                }
            }
        }

        // Stop removed modules outside main map lock
        for arc in to_stop {
            let mut e = arc.lock().await;
            if let Some(LiveTransport::Stdio(mut s)) = e.transport.take() {
                s.kill().await;
            }
        }

        // Start & handshake new/changed modules
        for (cfg, arc) in to_start {
            let res = self.connect_module(&cfg).await;
            let mut e = arc.lock().await;
            e.last_sync_ms = now_ms();
            match res {
                Ok((transport, raw_tools)) => {
                    e.transport = Some(transport);
                    e.raw_tools = raw_tools;
                    e.status = "running".to_string();
                    e.error = None;
                }
                Err(err) => {
                    e.transport = None;
                    e.status = "error".to_string();
                    e.error = Some(err);
                }
            }
        }
    }

    async fn connect_module(
        &self,
        cfg: &CustomModuleConfig,
    ) -> Result<(LiveTransport, Vec<Value>), String> {
        let timeout = cfg.effective_timeout();
        let mut transport = match cfg.transport {
            CustomTransport::Stdio => {
                #[cfg(target_os = "windows")]
                let conn = StdioConn::spawn(cfg, self.job.as_ref()).await?;
                #[cfg(not(target_os = "windows"))]
                let conn = StdioConn::spawn(cfg).await?;
                LiveTransport::Stdio(conn)
            }
            CustomTransport::Http => LiveTransport::Http(HttpConn::new(cfg)?),
        };
        match handshake_and_list_tools(&mut transport, timeout).await {
            Ok(tools) => Ok((transport, tools)),
            Err(e) => {
                if let LiveTransport::Stdio(mut s) = transport {
                    s.kill().await;
                }
                Err(e)
            }
        }
    }

    /// One-shot probe for a custom module config without mutating running modules.
    pub async fn probe_module(&self, cfg: &CustomModuleConfig) -> ProbeModuleResult {
        let started = Instant::now();
        let mut cloned = cfg.clone();
        if let Err(e) = validate_custom_module(&mut cloned, None) {
            return ProbeModuleResult {
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(e),
                tools: Vec::new(),
            };
        }
        match self.connect_module(&cloned).await {
            Ok((transport, raw_tools)) => {
                if let LiveTransport::Stdio(mut s) = transport {
                    s.kill().await;
                }
                let prefix = cloned.effective_prefix();
                let tools = raw_tools
                    .into_iter()
                    .filter_map(|t| {
                        let raw_name = t.get("name").and_then(Value::as_str)?.to_string();
                        if raw_name.is_empty() {
                            return None;
                        }
                        Some(DiscoveredExternalTool {
                            exposed_name: format!("{prefix}{raw_name}"),
                            enabled: cloned.is_tool_enabled(&raw_name),
                            raw_name,
                            description: t
                                .get("description")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .to_string(),
                            input_schema: t
                                .get("inputSchema")
                                .cloned()
                                .unwrap_or_else(|| json!({ "type": "object", "properties": {} })),
                        })
                    })
                    .collect();
                ProbeModuleResult {
                    ok: true,
                    latency_ms: started.elapsed().as_millis() as u64,
                    error: None,
                    tools,
                }
            }
            Err(e) => ProbeModuleResult {
                ok: false,
                latency_ms: started.elapsed().as_millis() as u64,
                error: Some(e),
                tools: Vec::new(),
            },
        }
    }

    pub async fn statuses(&self, ordered_ids: &[String]) -> Vec<ExternalModuleStatus> {
        let map = self.modules.lock().await;
        let mut out = Vec::new();
        let mut visited = HashSet::new();
        for id in ordered_ids {
            if let Some(arc) = map.get(id) {
                visited.insert(id.clone());
                let entry = arc.lock().await;
                out.push(entry.to_status());
            }
        }
        for (id, arc) in map.iter() {
            if !visited.contains(id) {
                let entry = arc.lock().await;
                out.push(entry.to_status());
            }
        }
        out
    }

    /// Collect exposed MCP tool definitions along with module metadata for all enabled external modules
    /// permitted by `allowed_modules`.
    pub async fn exposed_tools_with_meta(
        &self,
        configs: &[CustomModuleConfig],
        allowed_modules: Option<&HashSet<String>>,
    ) -> Vec<(String, String, bool, Value)> {
        let map = self.modules.lock().await;
        let mut out = Vec::new();
        for cfg in configs {
            if !cfg.enabled {
                continue;
            }
            if let Some(allow) = allowed_modules {
                if !allow.contains(&cfg.id) {
                    continue;
                }
            }
            let Some(arc) = map.get(&cfg.id) else {
                continue;
            };
            let entry = arc.lock().await;
            if entry.status != "running" {
                continue;
            }
            let prefix = cfg.effective_prefix();
            for t in &entry.raw_tools {
                let Some(raw_name) = t.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if raw_name.is_empty() || !cfg.is_tool_enabled(raw_name) {
                    continue;
                }
                let mut cloned = t.clone();
                if let Some(obj) = cloned.as_object_mut() {
                    obj.insert("name".to_string(), json!(format!("{prefix}{raw_name}")));
                }
                out.push((cfg.id.clone(), cfg.name.clone(), cfg.lazy, cloned));
            }
        }
        out
    }

    /// Collect exposed MCP tool definitions for all enabled external modules permitted by `allowed_modules`.
    pub async fn exposed_tools(
        &self,
        configs: &[CustomModuleConfig],
        allowed_modules: Option<&HashSet<String>>,
    ) -> Vec<Value> {
        self.exposed_tools_with_meta(configs, allowed_modules)
            .await
            .into_iter()
            .map(|(_, _, _, def)| def)
            .collect()
    }

    /// Route a `tools/call` to the matching enabled external module (stripping prefix).
    /// Returns `Ok(Some(result))` if handled by an external module, `Ok(None)` if not an external tool.
    pub async fn call_tool(
        &self,
        configs: &[CustomModuleConfig],
        exposed_name: &str,
        arguments: Value,
        allowed_modules: Option<&HashSet<String>>,
    ) -> Result<Option<Value>, String> {
        let mut matched: Option<(CustomModuleConfig, String)> = None;
        for cfg in configs {
            if !cfg.enabled {
                continue;
            }
            let prefix = cfg.effective_prefix();
            if let Some(raw_name) = exposed_name.strip_prefix(&prefix) {
                if !raw_name.is_empty() {
                    matched = Some((cfg.clone(), raw_name.to_string()));
                    break;
                }
            }
        }
        let Some((cfg, raw_name)) = matched else {
            return Ok(None);
        };
        if let Some(allow) = allowed_modules {
            if !allow.contains(&cfg.id) {
                return Err(format!("当前凭据无权调用外部模块 `{}`", cfg.id));
            }
        }
        if !cfg.is_tool_enabled(&raw_name) {
            return Err(format!("外部模块 `{}` 的工具 `{raw_name}` 已被禁用", cfg.id));
        }

        let arc = {
            let map = self.modules.lock().await;
            map.get(&cfg.id).cloned()
        }
        .ok_or_else(|| format!("外部模块 `{}` 未加载，请点击「应用并封装」", cfg.id))?;

        let mut entry = arc.lock().await;
        if entry.transport.is_none() {
            // Attempt lazy reconnect once
            match self.connect_module(&cfg).await {
                Ok((t, raw_tools)) => {
                    entry.transport = Some(t);
                    entry.raw_tools = raw_tools;
                    entry.status = "running".to_string();
                    entry.error = None;
                    entry.last_sync_ms = now_ms();
                }
                Err(e) => {
                    entry.status = "error".to_string();
                    entry.error = Some(e.clone());
                    entry.last_sync_ms = now_ms();
                    return Err(format!("外部模块 `{}` 连接失败：{e}", cfg.id));
                }
            }
        }
        if !entry
            .raw_tools
            .iter()
            .any(|t| t.get("name").and_then(Value::as_str) == Some(raw_name.as_str()))
        {
            return Err(format!("外部模块 `{}` 中不存在工具 `{raw_name}`", cfg.id));
        }

        let timeout = cfg.effective_timeout();
        let params = json!({
            "name": raw_name,
            "arguments": arguments,
        });
        let call_res = match entry.transport.as_mut() {
            Some(LiveTransport::Stdio(c)) => c.request("tools/call", params, timeout).await,
            Some(LiveTransport::Http(c)) => c.request("tools/call", params, timeout).await,
            None => Err(format!("外部模块 `{}` 未连接", cfg.id)),
        };

        match call_res {
            Ok(v) => Ok(Some(v)),
            Err(e) => {
                // If stdio crashed, drop transport so next call/reload can recover cleanly
                if matches!(entry.transport, Some(LiveTransport::Stdio(_)))
                    && (e.contains("关闭 stdout") || e.contains("stdin 失败"))
                {
                    if let Some(LiveTransport::Stdio(mut s)) = entry.transport.take() {
                        s.kill().await;
                    }
                    entry.status = "error".to_string();
                    entry.error = Some(e.clone());
                }
                Err(format!("外部模块 `{}` 调用 `{raw_name}` 失败：{e}", cfg.id))
            }
        }
    }

    pub async fn shutdown_all(&self) {
        let entries: Vec<Arc<AsyncMutex<ManagedModuleEntry>>> = {
            let mut map = self.modules.lock().await;
            map.drain().map(|(_, v)| v).collect()
        };
        for arc in entries {
            let mut e = arc.lock().await;
            if let Some(LiveTransport::Stdio(mut s)) = e.transport.take() {
                s.kill().await;
            }
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_modules_match_legacy_standard_and_maint_defaults() {
        let m = HubModulesConfig::default();
        assert!(m.is_builtin_tool_enabled(MOD_CONSOLE, "console_whoami"));
        assert!(!m.is_builtin_tool_enabled(MOD_CONSOLE, "console_remove_agent"));
        assert!(m.is_builtin_tool_enabled(MOD_MEMORY, "memory_search"));
        assert!(!m.is_builtin_tool_enabled(MOD_MEMORY, "transcript_search"));
        assert!(m.is_builtin_tool_enabled(MOD_OFFICE, "office_call"));
        assert!(!m.is_builtin_tool_enabled(MOD_OFFICE, "office_send_image"));
        assert!(!m.is_maint_enabled());
        assert!(!m.builtin(MOD_GIT).unwrap().enabled);
        assert!(m.builtin(MOD_GIT).unwrap().read_only);
        assert!(m.check_builtin_op_allowed(MOD_GIT, "status").is_ok());
        assert!(m.check_builtin_op_allowed(MOD_GIT, "push").is_err());
    }

    #[test]
    fn custom_http_module_rejects_non_loopback_and_self_port() {
        let mut bad = CustomModuleConfig {
            id: "unity".into(),
            name: "Unity".into(),
            enabled: true,
            transport: CustomTransport::Http,
            command: None,
            args: vec![],
            env: BTreeMap::new(),
            cwd: None,
            url: Some("http://192.168.1.10:8080/mcp".into()),
            headers: BTreeMap::new(),
            tool_prefix: None,
            disabled_tools: vec![],
            timeout_ms: 10000,
            lazy: true,
        };
        assert!(validate_custom_module(&mut bad, Some(19399)).is_err());

        let mut self_loop = bad.clone();
        self_loop.url = Some("http://127.0.0.1:19399/mcp".into());
        assert!(validate_custom_module(&mut self_loop, Some(19399)).is_err());

        let mut good = bad.clone();
        good.url = Some("http://127.0.0.1:8080/mcp".into());
        assert!(validate_custom_module(&mut good, Some(19399)).is_ok());
        assert_eq!(good.effective_prefix(), "unity__");
    }

    #[test]
    fn custom_module_rejects_reserved_uc_id_and_duplicate_prefix() {
        let mut modules = HubModulesConfig::default();
        modules.custom.push(CustomModuleConfig {
            id: "uc.fake".into(),
            name: "Fake".into(),
            enabled: true,
            transport: CustomTransport::Stdio,
            command: Some("node".into()),
            args: vec![],
            env: BTreeMap::new(),
            cwd: None,
            url: None,
            headers: BTreeMap::new(),
            tool_prefix: None,
            disabled_tools: vec![],
            timeout_ms: 10000,
            lazy: true,
        });
        assert!(validate_hub_modules(&mut modules, Some(19399)).is_err());

        modules.custom[0].id = "a".into();
        modules.custom[0].tool_prefix = Some("same__".into());
        let mut second = modules.custom[0].clone();
        second.id = "b".into();
        modules.custom.push(second);
        assert!(validate_hub_modules(&mut modules, Some(19399)).is_err());
    }

    #[test]
    fn every_builtin_catalog_tool_resolves_a_definition() {
        let tmp = tempfile::TempDir::new().unwrap();
        let garden = GardenCtx::absent();
        for mod_id in [
            MOD_CONSOLE,
            MOD_MEMORY,
            MOD_OFFICE,
            MOD_MAINT,
            MOD_GIT,
            MOD_BILI,
            MOD_DOUYIN,
        ] {
            for &tool_name in builtin_all_tools(mod_id) {
                let def = resolve_builtin_tool_def("gemini", tmp.path(), tool_name, &garden);
                assert!(
                    def.is_some(),
                    "built-in tool `{tool_name}` in module `{mod_id}` failed to resolve definition"
                );
            }
        }
    }

    #[test]
    fn custom_module_rejects_sensitive_and_loader_env_keys() {
        for key in [
            "CONSOLE_MAINTENANCE_TOKEN",
            "CONSOLE_GATEWAY_ADMIN_TOKEN",
            "CONSOLE_TRUSTED_PROXY_SECRET",
            "CONSOLE_INTERNAL_TOKEN",
            "UC_TSNET_CONTROL_TOKEN",
            "PATH",
            "LD_PRELOAD",
            "LD_LIBRARY_PATH",
            "DYLD_INSERT_LIBRARIES",
            "path",
        ] {
            let mut cfg = CustomModuleConfig {
                id: "demo".into(),
                name: "Demo".into(),
                enabled: true,
                transport: CustomTransport::Stdio,
                command: Some("node".into()),
                args: vec![],
                env: BTreeMap::from([(key.to_string(), "x".to_string())]),
                cwd: None,
                url: None,
                headers: BTreeMap::new(),
                tool_prefix: None,
                disabled_tools: vec![],
                timeout_ms: 10000,
                lazy: true,
            };
            assert!(
                validate_custom_module(&mut cfg, Some(19399)).is_err(),
                "expected key `{key}` to be rejected"
            );
        }
    }

    #[tokio::test]
    async fn stdio_reader_rejects_oversized_content_length() {
        let oversized = format!("Content-Length: {}\r\n\r\n{{}}", MAX_BODY_BYTES + 1);
        let mut reader = BufReader::new(std::io::Cursor::new(oversized.into_bytes()));
        let err = read_next_json_from_reader(&mut reader).await.unwrap_err();
        assert!(err.contains("超过上限"), "unexpected error: {err}");
    }
}
