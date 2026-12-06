const MAX_ID_LEN: usize = 48;

/// Normalize host executable name or path into canonical agent id.
/// Exact rules from shared/identity.mjs:
///   basename -> lowercase -> strip trailing `.exe` -> non [a-z0-9_-] to `-` -> collapse `--+` -> trim `-` -> truncate 48.
pub fn normalize_agent_id(host_name: &str) -> String {
    let raw = host_name.trim();
    if raw.is_empty() {
        return String::new();
    }
    let base = if raw.contains('\\') || raw.contains('/') {
        raw.rsplit(|c| c == '\\' || c == '/').next().unwrap_or(raw)
    } else {
        raw
    };
    let lower = base.to_ascii_lowercase();
    let stripped = lower.strip_suffix(".exe").unwrap_or(&lower);

    let mut out = String::with_capacity(stripped.len());
    let mut prev_dash = false;
    for ch in stripped.chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '_' {
            out.push(ch);
            prev_dash = false;
        } else if ch == '-' {
            if !prev_dash {
                out.push('-');
                prev_dash = true;
            }
        } else if !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    trimmed.chars().take(MAX_ID_LEN).collect()
}

/// Must start with `[a-z]`, followed by 0..=47 chars of `[a-z0-9_-]`.
pub fn is_valid_agent_id(id: &str) -> bool {
    if id.is_empty() || id.len() > MAX_ID_LEN {
        return false;
    }
    let mut chars = id.chars();
    let first = match chars.next() {
        Some(c) => c,
        None => return false,
    };
    if !first.is_ascii_lowercase() {
        return false;
    }
    chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IdentityCheck {
    Ok(String),
    Err(String),
}

/// Assert claimed agent id matches hostName (both normalized).
pub fn assert_id_matches_host(claimed: Option<&str>, host_name: &str) -> IdentityCheck {
    let derived = normalize_agent_id(host_name);
    if derived.is_empty() {
        return IdentityCheck::Err("拿不到宿主进程名，无法确定你是谁".to_string());
    }
    let raw = claimed.unwrap_or("").trim();
    if raw.is_empty() {
        return IdentityCheck::Ok(derived);
    }
    let c = normalize_agent_id(raw);
    if c.is_empty() {
        return IdentityCheck::Err(format!(
            "id 算不出合法形状：{:?}（要求小写字母开头，含小写字母/数字/短横/下划线）",
            raw
        ));
    }
    if c != derived {
        return IdentityCheck::Err(format!(
            "身份对不上：你报的是 {}（归一化 {}），但你所在宿主的进程名推导出来是 {}（id 由宿主决定，不能自选）",
            raw, c, derived
        ));
    }
    IdentityCheck::Ok(derived)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_and_validate_match_js() {
        assert_eq!(normalize_agent_id("the coding assistant.exe"), "the-coding-assistant");
        assert_eq!(normalize_agent_id(r"C:\Apps\Codex.EXE"), "codex");
        assert_eq!(normalize_agent_id("Review Mixed Host.exe"), "review-mixed-host");
        assert_eq!(normalize_agent_id("!!!"), "");
        assert!(is_valid_agent_id("fish"));
        assert!(is_valid_agent_id("the-coding-assistant"));
        assert!(!is_valid_agent_id("the coding assistant"));
        assert!(!is_valid_agent_id("123abc"));
        assert!(!is_valid_agent_id(""));

        assert_eq!(
            assert_id_matches_host(Some("review-mixed-host"), "Review Mixed Host.exe"),
            IdentityCheck::Ok("review-mixed-host".to_string())
        );
        assert!(matches!(
            assert_id_matches_host(Some("fish"), "codex.exe"),
            IdentityCheck::Err(_)
        ));
    }
}
