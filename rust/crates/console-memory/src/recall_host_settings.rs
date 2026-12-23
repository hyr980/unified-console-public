//! Runtime-only, member-scoped passive-recall overrides.
use console_shared::store::{write_json_atomic, StoreLock};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fs, io, path::{Path, PathBuf}};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecallHostSettings {
    pub version: u32,
    pub members: BTreeMap<String, bool>,
}

impl Default for RecallHostSettings {
    fn default() -> Self {
        Self { version: 1, members: BTreeMap::new() }
    }
}

pub fn supported_member(id: &str) -> bool {
    matches!(id, "codex" | "fish" | "antigravity")
}

fn file(root: &Path) -> PathBuf {
    root.join("memory").join("recall-host-settings.json")
}

pub fn load(root: &Path) -> io::Result<RecallHostSettings> {
    let raw = match fs::read_to_string(file(root)) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(RecallHostSettings::default()),
        Err(e) => return Err(e),
    };
    let doc: RecallHostSettings = serde_json::from_str(&raw)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    if doc.version != 1 || doc.members.keys().any(|id| !supported_member(id)) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "invalid recall host settings"));
    }
    Ok(doc)
}

pub fn set(root: &Path, member: &str, enabled: bool) -> io::Result<RecallHostSettings> {
    if !supported_member(member) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "unsupported member"));
    }
    let path = file(root);
    let _lock = StoreLock::acquire_for(&path)?;
    let mut doc = load(root)?;
    doc.members.insert(member.to_owned(), enabled);
    write_json_atomic(&path, &doc)?;
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_member_changes_preserve_other_members_and_reject_unknown_ids() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        assert!(load(root).unwrap().members.is_empty());
        set(root, "antigravity", true).unwrap();
        set(root, "codex", false).unwrap();
        let doc = set(root, "fish", true).unwrap();
        assert_eq!(doc.members.get("antigravity"), Some(&true));
        assert_eq!(doc.members.get("codex"), Some(&false));
        assert_eq!(doc.members.get("fish"), Some(&true));
        assert!(set(root, "dot", true).is_err());
        assert_eq!(load(root).unwrap().members, doc.members);
    }

    #[test]
    fn invalid_file_is_not_overwritten() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        fs::create_dir_all(root.join("memory")).unwrap();
        fs::write(file(root), "{").unwrap();
        assert!(load(root).is_err());
        assert!(set(root, "codex", true).is_err());
        assert_eq!(fs::read_to_string(file(root)).unwrap(), "{");
    }
}
