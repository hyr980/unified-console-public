//! Provision the owner-only desktop credential locally before memory starts.
use console_shared::{env::mint_memory_v2_desktop_token, store::write_json_atomic};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn digest(token: &str) -> String { hex::encode(Sha256::digest(token.as_bytes())) }
fn valid_token(token: &str) -> bool { token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) }

pub fn ensure_desktop_identity(data_root: &Path, registry: &Path) -> Result<(), &'static str> {
    let bytes = fs::read(registry).map_err(|_| "desktop authorization registry unavailable")?;
    let mut doc: Value = serde_json::from_slice(&bytes).map_err(|_| "desktop authorization registry invalid")?;
    if doc.get("schemaVersion").and_then(Value::as_u64) != Some(1) || !doc.get("principals").is_some_and(Value::is_array) {
        return Err("desktop authorization registry unsupported");
    }
    let file = data_root.join("control").join("memory-v2-desktop.token");
    if let Some(existing) = doc.get("desktopTokenSha256") {
        let token = fs::read_to_string(&file).map_err(|_| "desktop credential missing; retaining existing identity")?;
        let token = token.trim();
        if !valid_token(token) || existing.as_str() != Some(digest(token).as_str()) {
            return Err("desktop credential mismatch; retaining existing identity");
        }
        return Ok(());
    }
    let token = mint_memory_v2_desktop_token(data_root);
    if !valid_token(&token) { return Err("desktop credential provisioning failed"); }
    // Before updating, do not overwrite a registry changed since this read.
    if fs::read(registry).map_err(|_| "desktop authorization registry unavailable")? != bytes {
        return Err("desktop authorization registry changed; retry on next start");
    }
    doc["desktopTokenSha256"] = Value::String(digest(&token));
    write_json_atomic(registry, &doc).map_err(|_| "desktop authorization registry write failed")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;
    #[test]
    fn owner_identity_is_separate_idempotent_and_preserves_registry() {
        let tmp = tempdir().unwrap();
        let dir = tmp.path().join("control"); fs::create_dir(&dir).unwrap();
        let registry = dir.join("memory-v2-principals.json");
        let original = serde_json::json!({"schemaVersion":1,"principals":[{"id":"synthetic","member":"alice","kind":"ordinary"}],"other":42});
        write_json_atomic(&registry, &original).unwrap();
        fs::write(dir.join("internal.token"), "synthetic-internal").unwrap();
        ensure_desktop_identity(tmp.path(), &registry).unwrap();
        let token=fs::read_to_string(dir.join("memory-v2-desktop.token")).unwrap();
        let saved:Value=serde_json::from_slice(&fs::read(&registry).unwrap()).unwrap();
        assert_eq!(saved["desktopTokenSha256"], digest(token.trim()));
        assert_eq!(saved["principals"],original["principals"]);assert_eq!(saved["other"],42);
        assert_ne!(token.trim(),"synthetic-internal");
        ensure_desktop_identity(tmp.path(), &registry).unwrap();
        assert_eq!(fs::read_to_string(dir.join("memory-v2-desktop.token")).unwrap(),token);
        assert_eq!(fs::read_to_string(dir.join("internal.token")).unwrap(),"synthetic-internal");
    }
    #[test]
    fn mismatched_existing_owner_identity_is_never_rotated() {
        let tmp = tempdir().unwrap();let dir=tmp.path().join("control");fs::create_dir(&dir).unwrap();
        let registry=dir.join("memory-v2-principals.json");
        let obj=serde_json::json!({"schemaVersion":1,"principals":[],"desktopTokenSha256":"wrong"});
        write_json_atomic(&registry,&obj).unwrap();
        let result=ensure_desktop_identity(tmp.path(),&registry);
        assert!(result.is_err());assert!(!dir.join("memory-v2-desktop.token").exists());
        assert_eq!(serde_json::from_slice::<Value>(&fs::read(&registry).unwrap()).unwrap(),obj);
    }
}
