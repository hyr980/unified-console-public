use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};

pub const DEFAULT_TERM: &str = "用户";
pub const MAX_TERM_LEN: usize = 16;

pub fn normalize_term(raw: &str) -> Option<String> {
    let t = raw.trim();
    if t.is_empty() || t.chars().count() > MAX_TERM_LEN {
        return None;
    }
    if t.contains('\r') || t.contains('\n') || t.contains('\t') {
        return None;
    }
    Some(t.to_string())
}

/// Read user address label from `OFFICE_ADDRESS_CONFIG` or `<data_root>/office/address.json`.
/// Per docs/rust-local-layout.md, does NOT fall back to legacy `运行/数据/address.json`.
pub fn address_label(data_root: &Path) -> String {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(explicit) = std::env::var("OFFICE_ADDRESS_CONFIG") {
        let s = explicit.trim();
        if !s.is_empty() {
            candidates.push(PathBuf::from(s));
        }
    }
    candidates.push(data_root.join("office").join("address.json"));
    if let Ok(office_dir) = std::env::var("OFFICE_DATA_DIR") {
        let s = office_dir.trim();
        if !s.is_empty() {
            candidates.push(PathBuf::from(s).join("address.json"));
        }
    }

    for p in candidates {
        if let Ok(raw) = fs::read_to_string(&p) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                if let Some(term) = val.get("term").and_then(|v| v.as_str()).and_then(normalize_term) {
                    return term;
                }
            }
        }
    }
    DEFAULT_TERM.to_string()
}

pub fn address_template(data_root: &Path, text: &str) -> String {
    text.replace("{user}", &address_label(data_root))
}
