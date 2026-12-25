use crate::data::OfficeDataLayer;
use chrono::Utc;
use console_shared::store::{read_json_value, write_json_atomic};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

const MAX_USAGE_AGENTS: usize = 64;
const MAX_PER_DAY_ENTRIES: usize = 400;
const MAX_CONTEXT_SNAPSHOTS: usize = 512;
const CONTEXT_RETENTION_MS: i64 = 7 * 24 * 60 * 60 * 1000;
const MAX_FUTURE_SKEW_MS: i64 = 60 * 1000;

fn usage_write_lock() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

/// Daily token aggregate entry (`YYYY-MM-DD`, local timezone `Asia/Shanghai`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageDay {
    pub date: String,
    pub tokens: u64,
}

/// Slim per-agent usage report reported by host plugins (offline native logs only).
///
/// Explicitly excludes quotas, cost, peak, streaks, and longest task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageReport {
    pub agent_id: String,
    pub total_tokens: u64,
    #[serde(default)]
    pub per_day: Vec<UsageDay>,
    #[serde(default)]
    pub updated_at_ms: i64,
}

/// Latest context-window snapshot for a single host session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSnapshot {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    pub used: u64,
    pub window: u64,
    /// Used ratio in `[0.0, 1.0]` (`used / window`).
    pub ratio: f64,
    pub timestamp_ms: i64,
}

/// Persisted on-disk store under `<control_data_root>/usage/`.
#[derive(Debug, Clone)]
pub struct UsageStore {
    usage_dir: PathBuf,
}

impl UsageStore {
    pub fn from_control_root(control_data_root: &Path) -> Self {
        Self {
            usage_dir: control_data_root.join("usage"),
        }
    }

    pub fn from_data_layer(dl: &OfficeDataLayer) -> Self {
        Self::from_control_root(&dl.control_data_root)
    }

    pub fn reports_file(&self) -> PathBuf {
        self.usage_dir.join("usage_reports.json")
    }

    pub fn context_file(&self) -> PathBuf {
        self.usage_dir.join("context_snapshots.json")
    }

    fn ensure_dir(&self) -> io::Result<()> {
        fs::create_dir_all(&self.usage_dir)
    }

    pub fn list_reports(&self) -> Vec<UsageReport> {
        let map = self.load_reports_map();
        map.into_values().collect()
    }

    pub fn get_report(&self, agent_id: &str) -> Option<UsageReport> {
        let key = agent_id.trim().to_ascii_lowercase();
        self.load_reports_map().remove(&key)
    }

    pub fn upsert_report(&self, mut report: UsageReport) -> io::Result<UsageReport> {
        let agent_id = report.agent_id.trim().to_string();
        if !OfficeDataLayer::valid_member_id(&agent_id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid agentId: {agent_id}"),
            ));
        }

        // Deduplicate & sort perDay chronologically by YYYY-MM-DD.
        let mut day_map: BTreeMap<String, u64> = BTreeMap::new();
        for day in report.per_day {
            let d = day.date.trim();
            if !is_valid_iso_date(d) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid perDay date (expected YYYY-MM-DD): {d}"),
                ));
            }
            *day_map.entry(d.to_string()).or_insert(0) = day.tokens;
        }

        let mut sorted_days: Vec<UsageDay> = day_map
            .into_iter()
            .map(|(date, tokens)| UsageDay { date, tokens })
            .collect();
        if sorted_days.len() > MAX_PER_DAY_ENTRIES {
            let keep_from = sorted_days.len() - MAX_PER_DAY_ENTRIES;
            sorted_days = sorted_days.split_off(keep_from);
        }
        report.agent_id = agent_id.clone();
        report.per_day = sorted_days;
        let now = Utc::now().timestamp_millis();
        if report.updated_at_ms <= 0 || report.updated_at_ms > now + MAX_FUTURE_SKEW_MS {
            report.updated_at_ms = now;
        }

        let _guard = usage_write_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_dir()?;
        let mut map = self.load_reports_map();
        let key = agent_id.to_ascii_lowercase();
        if !map.contains_key(&key) && map.len() >= MAX_USAGE_AGENTS {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "usage agent limit reached",
            ));
        }
        map.insert(key, report.clone());
        let val = serde_json::to_value(&map)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_json_atomic(&self.reports_file(), &val)?;
        Ok(report)
    }

    pub fn list_context_snapshots(&self) -> Vec<ContextSnapshot> {
        self.load_context_map().into_values().collect()
    }

    pub fn get_context_snapshot(&self, session_id: &str) -> Option<ContextSnapshot> {
        let key = session_id.trim();
        if key.is_empty() {
            return None;
        }
        self.load_context_map().remove(key)
    }

    /// Upsert latest context snapshot per `sessionId`.
    /// Rejects empty `sessionId` or zero `window`. Older timestamps do not overwrite newer ones.
    pub fn upsert_context_snapshot(&self, snap: ContextSnapshot) -> io::Result<ContextSnapshot> {
        self.upsert_context_snapshot_at(snap, Utc::now().timestamp_millis())
    }

    pub fn upsert_context_snapshot_at(
        &self,
        mut snap: ContextSnapshot,
        now: i64,
    ) -> io::Result<ContextSnapshot> {
        let session_id = snap.session_id.trim().to_string();
        if session_id.is_empty() || session_id.len() > 256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "invalid sessionId",
            ));
        }
        if snap.window == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "context window must be > 0",
            ));
        }
        if let Some(ref aid) = snap.agent_id {
            let trimmed = aid.trim();
            if !trimmed.is_empty() && !OfficeDataLayer::valid_member_id(trimmed) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid agentId: {trimmed}"),
                ));
            }
            snap.agent_id = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            };
        }

        snap.session_id = session_id.clone();
        snap.ratio = (snap.used as f64 / snap.window as f64).clamp(0.0, 1.0);
        // M18: Clamp non-positive or future timestamps to `now` so skewed/malicious writes cannot poison a session.
        if snap.timestamp_ms <= 0 || snap.timestamp_ms > now + MAX_FUTURE_SKEW_MS {
            snap.timestamp_ms = now;
        }

        let _guard = usage_write_lock().lock().unwrap_or_else(|e| e.into_inner());
        self.ensure_dir()?;
        let mut map = self.load_context_map();
        let before_len = map.len();
        // H11: Always prune invalid/expired snapshots (> 7 days) relative to `now`.
        let cutoff = now.saturating_sub(CONTEXT_RETENTION_MS);
        map.retain(|_, v| v.timestamp_ms > 0 && v.timestamp_ms >= cutoff);
        let pruned_any = map.len() != before_len;

        // If the incoming snapshot itself is already older than 7 days, do NOT insert it
        // (still persist if older entries were pruned so disk stays clean).
        if snap.timestamp_ms < cutoff {
            if pruned_any {
                let val = serde_json::to_value(&map)
                    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                write_json_atomic(&self.context_file(), &val)?;
            }
            if let Some(existing) = map.get(&session_id) {
                return Ok(existing.clone());
            }
            return Ok(snap);
        }

        if let Some(existing) = map.get(&session_id) {
            if snap.timestamp_ms < existing.timestamp_ms {
                if pruned_any {
                    let val = serde_json::to_value(&map)
                        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                    write_json_atomic(&self.context_file(), &val)?;
                }
                return Ok(existing.clone());
            }
        }

        map.insert(session_id.clone(), snap.clone());
        // H11/M18: Strictly enforce MAX_CONTEXT_SNAPSHOTS even when the newly inserted key is the oldest.
        if map.len() > MAX_CONTEXT_SNAPSHOTS {
            let mut entries: Vec<(i64, String)> = map
                .iter()
                .map(|(k, v)| (v.timestamp_ms, k.clone()))
                .collect();
            entries.sort_unstable();
            let excess = map.len() - MAX_CONTEXT_SNAPSHOTS;
            for (_, old_key) in entries.into_iter().take(excess) {
                map.remove(&old_key);
            }
        }
        let val = serde_json::to_value(&map)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        write_json_atomic(&self.context_file(), &val)?;
        Ok(snap)
    }

    fn load_reports_map(&self) -> BTreeMap<String, UsageReport> {
        read_json_value(&self.reports_file())
            .and_then(|raw| serde_json::from_value(raw).ok())
            .unwrap_or_default()
    }

    fn load_context_map(&self) -> BTreeMap<String, ContextSnapshot> {
        read_json_value(&self.context_file())
            .and_then(|raw| serde_json::from_value(raw).ok())
            .unwrap_or_default()
    }
}

/// Validates strict calendar `YYYY-MM-DD` format (rejects invalid dates like `2026-02-30`).
pub fn is_valid_iso_date(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() != 10 {
        return false;
    }
    if !(bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes[..4].iter().all(|b| b.is_ascii_digit())
        && bytes[5..7].iter().all(|b| b.is_ascii_digit())
        && bytes[8..10].iter().all(|b| b.is_ascii_digit()))
    {
        return false;
    }
    chrono::NaiveDate::parse_from_str(s, "%Y-%m-%d").is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn valid_iso_date_checks_format_and_calendar() {
        assert!(is_valid_iso_date("2026-12-25"));
        assert!(is_valid_iso_date("2024-02-29"));
        assert!(!is_valid_iso_date("2026-02-29"));
        assert!(!is_valid_iso_date("2026-02-30"));
        assert!(!is_valid_iso_date("2026-13-01"));
        assert!(!is_valid_iso_date("20261225"));
        assert!(!is_valid_iso_date("2026-1-5"));
        assert!(!is_valid_iso_date(""));
    }

    #[test]
    fn upsert_report_sorts_dedups_and_persists() {
        let dir = tempdir().unwrap();
        let store = UsageStore::from_control_root(dir.path());
        let saved = store
            .upsert_report(UsageReport {
                agent_id: "fish".to_string(),
                total_tokens: 1500,
                per_day: vec![
                    UsageDay { date: "2026-12-25".to_string(), tokens: 1000 },
                    UsageDay { date: "2026-12-24".to_string(), tokens: 500 },
                    UsageDay { date: "2026-12-25".to_string(), tokens: 1200 },
                ],
                updated_at_ms: 1700000000000,
            })
            .unwrap();

        assert_eq!(saved.per_day.len(), 2);
        assert_eq!(saved.per_day[0].date, "2026-12-24");
        assert_eq!(saved.per_day[1].tokens, 1200);

        let loaded = store.get_report("FISH").unwrap();
        assert_eq!(loaded.total_tokens, 1500);
        assert_eq!(store.list_reports().len(), 1);
    }

    #[test]
    fn upsert_report_rejects_bad_agent_or_date() {
        let dir = tempdir().unwrap();
        let store = UsageStore::from_control_root(dir.path());
        assert!(store
            .upsert_report(UsageReport {
                agent_id: "../bad".to_string(),
                total_tokens: 10,
                per_day: vec![],
                updated_at_ms: 1,
            })
            .is_err());
        assert!(store
            .upsert_report(UsageReport {
                agent_id: "codex".to_string(),
                total_tokens: 10,
                per_day: vec![UsageDay { date: "bad-date".to_string(), tokens: 10 }],
                updated_at_ms: 1,
            })
            .is_err());
    }

    #[test]
    fn context_snapshot_clamps_ratio_and_ignores_stale() {
        let dir = tempdir().unwrap();
        let store = UsageStore::from_control_root(dir.path());
        let now = 1_800_000_000_000i64;
        let first = store
            .upsert_context_snapshot_at(
                ContextSnapshot {
                    session_id: "sess-1".to_string(),
                    agent_id: Some("codex".to_string()),
                    used: 150,
                    window: 100,
                    ratio: 0.0,
                    timestamp_ms: now - 2000,
                },
                now,
            )
            .unwrap();
        assert!((first.ratio - 1.0).abs() < f64::EPSILON);

        let stale = store
            .upsert_context_snapshot_at(
                ContextSnapshot {
                    session_id: "sess-1".to_string(),
                    agent_id: Some("codex".to_string()),
                    used: 10,
                    window: 100,
                    ratio: 0.0,
                    timestamp_ms: now - 3000,
                },
                now,
            )
            .unwrap();
        assert_eq!(stale.timestamp_ms, now - 2000);
        assert_eq!(stale.used, 150);

        let newer = store
            .upsert_context_snapshot_at(
                ContextSnapshot {
                    session_id: "sess-1".to_string(),
                    agent_id: Some("codex".to_string()),
                    used: 50,
                    window: 200,
                    ratio: 0.0,
                    timestamp_ms: now - 1000,
                },
                now,
            )
            .unwrap();
        assert!((newer.ratio - 0.25).abs() < f64::EPSILON);
    }

    #[test]
    fn context_snapshot_prunes_expired_and_enforces_cap_when_incoming_is_oldest() {
        let dir = tempdir().unwrap();
        let store = UsageStore::from_control_root(dir.path());
        let now = 1_800_000_000_000i64;

        // 1) Expired incoming snapshot (> 7 days old) is not stored and does NOT disable pruning.
        store
            .upsert_context_snapshot_at(
                ContextSnapshot {
                    session_id: "old-stored".into(),
                    agent_id: Some("codex".into()),
                    used: 10,
                    window: 100,
                    ratio: 0.0,
                    timestamp_ms: now - CONTEXT_RETENTION_MS - 5000,
                },
                now - CONTEXT_RETENTION_MS - 4000,
            )
            .unwrap();
        assert!(store.get_context_snapshot("old-stored").is_some());

        store
            .upsert_context_snapshot_at(
                ContextSnapshot {
                    session_id: "expired-incoming".into(),
                    agent_id: Some("codex".into()),
                    used: 20,
                    window: 100,
                    ratio: 0.0,
                    timestamp_ms: now - CONTEXT_RETENTION_MS - 1000,
                },
                now,
            )
            .unwrap();
        assert!(
            store.get_context_snapshot("old-stored").is_none(),
            "expired existing snapshot must be pruned"
        );
        assert!(
            store.get_context_snapshot("expired-incoming").is_none(),
            "expired incoming snapshot must not be persisted"
        );

        // 2) Future timestamp is clamped to `now` so it cannot permanently poison the session.
        let future = store
            .upsert_context_snapshot_at(
                ContextSnapshot {
                    session_id: "future-sess".into(),
                    agent_id: Some("codex".into()),
                    used: 50,
                    window: 100,
                    ratio: 0.0,
                    timestamp_ms: now + 999_999_999,
                },
                now,
            )
            .unwrap();
        assert_eq!(future.timestamp_ms, now);

        // 3) Fill to exact MAX_CONTEXT_SNAPSHOTS (512), then insert a 513th key that is OLDER than all 512.
        let dir2 = tempdir().unwrap();
        let store2 = UsageStore::from_control_root(dir2.path());
        for i in 0..MAX_CONTEXT_SNAPSHOTS {
            store2
                .upsert_context_snapshot_at(
                    ContextSnapshot {
                        session_id: format!("s-{i:04}"),
                        agent_id: Some("codex".into()),
                        used: 10,
                        window: 100,
                        ratio: 0.0,
                        timestamp_ms: now - 10_000 + (i as i64),
                    },
                    now,
                )
                .unwrap();
        }
        assert_eq!(store2.list_context_snapshots().len(), MAX_CONTEXT_SNAPSHOTS);

        // Incoming 513th key has timestamp older than all 512 active keys -> cap MUST stay 512 and newer keys preserved.
        store2
            .upsert_context_snapshot_at(
                ContextSnapshot {
                    session_id: "s-oldest-new".into(),
                    agent_id: Some("codex".into()),
                    used: 10,
                    window: 100,
                    ratio: 0.0,
                    timestamp_ms: now - 20_000,
                },
                now,
            )
            .unwrap();
        assert_eq!(
            store2.list_context_snapshots().len(),
            MAX_CONTEXT_SNAPSHOTS,
            "cap must stay strictly <= 512 even when incoming key is the oldest"
        );
        assert!(store2.get_context_snapshot("s-oldest-new").is_none());
        assert!(store2.get_context_snapshot("s-0000").is_some());

        // Incoming 513th key with NEWER timestamp evicts `s-0000` (oldest) and keeps cap == 512.
        store2
            .upsert_context_snapshot_at(
                ContextSnapshot {
                    session_id: "s-newest-new".into(),
                    agent_id: Some("codex".into()),
                    used: 30,
                    window: 100,
                    ratio: 0.0,
                    timestamp_ms: now,
                },
                now,
            )
            .unwrap();
        assert_eq!(store2.list_context_snapshots().len(), MAX_CONTEXT_SNAPSHOTS);
        assert!(store2.get_context_snapshot("s-0000").is_none());
        assert!(store2.get_context_snapshot("s-newest-new").is_some());
    }
}
