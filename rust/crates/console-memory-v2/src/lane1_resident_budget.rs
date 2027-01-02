//! Lane 1 (RC-04): Resident opening budget management.
//!
//! #160 §4 contract:
//! - "原话是入口，常驻是开场出口。系统内置只读开场词独立计算，模板不写死身份。
//!    共享/个人常驻默认软上限 1500/2000 字符，80% 提醒，超限由维护者整理，不静默截断，兼顾已有用户配置。"

use console_memory_v2::{MemoryError, Result};

pub const DEFAULT_SHARED_RESIDENT_SOFT_LIMIT: usize = 1500;
pub const DEFAULT_PERSONAL_RESIDENT_SOFT_LIMIT: usize = 2000;
pub const DEFAULT_WARN_RATIO: f64 = 0.80;

/// Built-in read-only system opening template.
/// Uses placeholders rather than hardcoded member identities.
pub const DEFAULT_SYSTEM_OPENING_TEMPLATE: &str =
    "当前会话成员：{{member_name}}（角色：{{role}}），工作区：{{workspace_name}}。请遵守记忆可见范围与真实性约束。";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpeningIdentityContext {
    pub member_name: String,
    pub role: String,
    pub workspace_name: String,
}

/// Read-only system opening template wrapper.
/// - Validated not to hardcode specific identities.
/// - Character count is tracked independently and NEVER charged against shared/personal resident budgets.
#[derive(Debug, Clone)]
pub struct SystemOpeningTemplate {
    template: String,
    read_only: bool,
}

impl SystemOpeningTemplate {
    pub fn builtin() -> Self {
        Self {
            template: DEFAULT_SYSTEM_OPENING_TEMPLATE.to_string(),
            read_only: true,
        }
    }

    pub fn from_template(template: impl Into<String>, forbidden_hardcoded_identities: &[&str]) -> Result<Self> {
        let tpl = template.into();
        if tpl.trim().is_empty() {
            return Err(MemoryError::InvalidArgument(
                "system opening template must not be empty".into(),
            ));
        }
        validate_template_no_hardcoded_identity(&tpl, forbidden_hardcoded_identities)?;
        Ok(Self {
            template: tpl,
            read_only: true,
        })
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    pub fn raw_template(&self) -> &str {
        &self.template
    }

    /// Rejects runtime mutation attempts by non-system callers.
    pub fn try_mutate(&mut self, _new_template: &str) -> Result<()> {
        Err(MemoryError::Forbidden(
            "system built-in opening prompt is read-only".into(),
        ))
    }

    pub fn render(&self, ctx: &OpeningIdentityContext) -> String {
        self.template
            .replace("{{member_name}}", ctx.member_name.trim())
            .replace("{{role}}", ctx.role.trim())
            .replace("{{workspace_name}}", ctx.workspace_name.trim())
    }
}

/// Validates that the system opening template uses dynamic placeholders and does not hardcode specific identities.
pub fn validate_template_no_hardcoded_identity(
    template: &str,
    forbidden_hardcoded_identities: &[&str],
) -> Result<()> {
    if !template.contains("{{member_name}}") {
        return Err(MemoryError::InvalidArgument(
            "opening template must use {{member_name}} placeholder instead of hardcoding identity"
                .into(),
        ));
    }
    let lower = template.to_lowercase();
    for ident in forbidden_hardcoded_identities {
        let needle = ident.trim().to_lowercase();
        if !needle.is_empty() && lower.contains(&needle) {
            return Err(MemoryError::InvalidArgument(format!(
                "opening template must not hardcode identity '{ident}'"
            )));
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ResidentBudgetConfig {
    pub shared_soft_limit_chars: usize,
    pub personal_soft_limit_chars: usize,
    pub warn_ratio: f64,
}

impl Default for ResidentBudgetConfig {
    fn default() -> Self {
        Self {
            shared_soft_limit_chars: DEFAULT_SHARED_RESIDENT_SOFT_LIMIT,
            personal_soft_limit_chars: DEFAULT_PERSONAL_RESIDENT_SOFT_LIMIT,
            warn_ratio: DEFAULT_WARN_RATIO,
        }
    }
}

impl ResidentBudgetConfig {
    /// Respects existing user configuration overrides while validating bounds.
    pub fn with_user_overrides(
        shared_soft_limit_chars: Option<usize>,
        personal_soft_limit_chars: Option<usize>,
        warn_ratio: Option<f64>,
    ) -> Result<Self> {
        let cfg = Self {
            shared_soft_limit_chars: shared_soft_limit_chars
                .unwrap_or(DEFAULT_SHARED_RESIDENT_SOFT_LIMIT),
            personal_soft_limit_chars: personal_soft_limit_chars
                .unwrap_or(DEFAULT_PERSONAL_RESIDENT_SOFT_LIMIT),
            warn_ratio: warn_ratio.unwrap_or(DEFAULT_WARN_RATIO),
        };
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.shared_soft_limit_chars == 0 || self.personal_soft_limit_chars == 0 {
            return Err(MemoryError::InvalidArgument(
                "resident soft limits must be positive".into(),
            ));
        }
        if !self.warn_ratio.is_finite() || self.warn_ratio <= 0.0 || self.warn_ratio >= 1.0 {
            return Err(MemoryError::InvalidArgument(
                "warn_ratio must be strictly within (0, 1)".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum ResidentBudgetStatus {
    Ok {
        used_chars: usize,
        soft_limit_chars: usize,
    },
    Warning80 {
        used_chars: usize,
        soft_limit_chars: usize,
        usage_ratio: f64,
    },
    OverLimitNeedsMaintainer {
        used_chars: usize,
        soft_limit_chars: usize,
        overflow_chars: usize,
    },
}

#[derive(Debug, Clone)]
pub struct ResidentEntry {
    pub display_id: String,
    pub body: String,
}

#[derive(Debug, Clone)]
pub struct OpeningBudgetReport {
    /// Counted strictly independently from shared/personal resident budgets.
    pub system_opening_text: String,
    pub system_opening_chars: usize,
    pub shared_text: String,
    pub shared_status: ResidentBudgetStatus,
    pub personal_text: String,
    pub personal_status: ResidentBudgetStatus,
    /// Explicitly false: over-limit resident memories are NEVER silently truncated.
    pub truncated: bool,
    pub maintainer_alerts: Vec<String>,
}

fn evaluate_bucket(used_chars: usize, soft_limit_chars: usize, warn_ratio: f64) -> ResidentBudgetStatus {
    if used_chars > soft_limit_chars {
        ResidentBudgetStatus::OverLimitNeedsMaintainer {
            used_chars,
            soft_limit_chars,
            overflow_chars: used_chars - soft_limit_chars,
        }
    } else {
        let ratio = used_chars as f64 / soft_limit_chars as f64;
        if ratio >= warn_ratio {
            ResidentBudgetStatus::Warning80 {
                used_chars,
                soft_limit_chars,
                usage_ratio: ratio,
            }
        } else {
            ResidentBudgetStatus::Ok {
                used_chars,
                soft_limit_chars,
            }
        }
    }
}

/// Assemble the full opening context and evaluate shared/personal resident soft budgets.
/// - System built-in opening prompt is counted independently.
/// - Shared (default 1500) and personal (default 2000) emit 80% warnings and over-limit maintainer alerts.
/// - NEVER silently truncates shared or personal resident content.
pub fn assemble_opening_context(
    system_template: &SystemOpeningTemplate,
    identity: &OpeningIdentityContext,
    shared_entries: &[ResidentEntry],
    personal_entries: &[ResidentEntry],
    config: &ResidentBudgetConfig,
) -> Result<OpeningBudgetReport> {
    config.validate()?;

    let system_opening_text = system_template.render(identity);
    let system_opening_chars = system_opening_text.chars().count();

    let shared_text = shared_entries
        .iter()
        .map(|e| e.body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let shared_chars = shared_text.chars().count();
    let shared_status =
        evaluate_bucket(shared_chars, config.shared_soft_limit_chars, config.warn_ratio);

    let personal_text = personal_entries
        .iter()
        .map(|e| e.body.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let personal_chars = personal_text.chars().count();
    let personal_status = evaluate_bucket(
        personal_chars,
        config.personal_soft_limit_chars,
        config.warn_ratio,
    );

    let mut maintainer_alerts = Vec::new();
    match &shared_status {
        ResidentBudgetStatus::Warning80 {
            used_chars,
            soft_limit_chars,
            usage_ratio,
        } => {
            maintainer_alerts.push(format!(
                "shared_resident_warning_80: {used_chars}/{soft_limit_chars} chars ({:.1}%)",
                usage_ratio * 100.0
            ));
        }
        ResidentBudgetStatus::OverLimitNeedsMaintainer {
            used_chars,
            soft_limit_chars,
            overflow_chars,
        } => {
            maintainer_alerts.push(format!(
                "shared_resident_over_limit: {used_chars}/{soft_limit_chars} chars (+{overflow_chars}), needs maintainer consolidation (not truncated)"
            ));
        }
        ResidentBudgetStatus::Ok { .. } => {}
    }

    match &personal_status {
        ResidentBudgetStatus::Warning80 {
            used_chars,
            soft_limit_chars,
            usage_ratio,
        } => {
            maintainer_alerts.push(format!(
                "personal_resident_warning_80: {used_chars}/{soft_limit_chars} chars ({:.1}%)",
                usage_ratio * 100.0
            ));
        }
        ResidentBudgetStatus::OverLimitNeedsMaintainer {
            used_chars,
            soft_limit_chars,
            overflow_chars,
        } => {
            maintainer_alerts.push(format!(
                "personal_resident_over_limit: {used_chars}/{soft_limit_chars} chars (+{overflow_chars}), needs maintainer consolidation (not truncated)"
            ));
        }
        ResidentBudgetStatus::Ok { .. } => {}
    }

    Ok(OpeningBudgetReport {
        system_opening_text,
        system_opening_chars,
        shared_text,
        shared_status,
        personal_text,
        personal_status,
        truncated: false,
        maintainer_alerts,
    })
}
