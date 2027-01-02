use console_memory_v2::{compat::HttpResponse, MemoryStore};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::Instant,
};

const MAX_BEAT_DELTA_MS: u64 = 300_000;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct LegacyBaseline {
    legacy_total_ms: u64,
    legacy_effective_hours: i64,
    last_legacy_beat_ms: i64,
    exclude_effective_through_ms: i64,
    source_sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Persisted {
    schema_version: u32,
    total_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    legacy_baseline: Option<LegacyBaseline>,
}

impl Persisted {
    fn parse(raw: &str) -> io::Result<Self> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidData);
        // The interrupted prior implementation wrote a plain decimal number.
        // Preserve its exact accumulated value; no inferred historical offset.
        let value = if let Ok(total_ms) = raw.trim().parse::<u64>() {
            Self { schema_version: 1, total_ms, legacy_baseline: None }
        } else {
            serde_json::from_str::<Self>(raw).map_err(|_| invalid())?
        };
        if value.schema_version != 1 || value.legacy_baseline.as_ref().is_some_and(|b| {
            b.legacy_total_ms > value.total_ms
                || b.legacy_effective_hours < 0
                || b.last_legacy_beat_ms < 0
                || b.exclude_effective_through_ms < 0
                || b.source_sha256.len() != 64
                || !b.source_sha256.bytes().all(|x| x.is_ascii_hexdigit())
        }) {
            return Err(invalid());
        }
        Ok(value)
    }
}

#[derive(Debug)]
pub(crate) struct Mileage {
    path: PathBuf,
    start: Instant,
    last: Instant,
    saved: Persisted,
}

impl Mileage {
    pub fn open(dir: &Path) -> io::Result<Self> {
        let path = dir.join("runtime-total-ms");
        let saved = match fs::read_to_string(&path) {
            Ok(raw) => Persisted::parse(&raw)?,
            Err(e) if e.kind() == io::ErrorKind::NotFound => Persisted {
                schema_version: 1, total_ms: 0, legacy_baseline: None,
            },
            Err(e) => return Err(e),
        };
        let start = Instant::now();
        Ok(Self { path, start, last: start, saved })
    }

    fn millis_since(now: Instant, before: Instant) -> u64 {
        u64::try_from(now.saturating_duration_since(before).as_millis()).unwrap_or(u64::MAX)
    }

    fn total(&self, now: Instant) -> u64 {
        self.saved.total_ms.saturating_add(Self::millis_since(now, self.last).min(MAX_BEAT_DELTA_MS))
    }

    fn snapshot_at(&self, now: Instant) -> (u64, u64) {
        (self.total(now), Self::millis_since(now, self.start))
    }

    pub fn snapshot(&self) -> (u64, u64) {
        self.snapshot_at(Instant::now())
    }

    fn effective_hours(&self, store: &MemoryStore) -> console_memory_v2::Result<i64> {
        // The migrated historical count is display-only.  The core/transcript
        // union remains the authoritative live effective-hour clock; the
        // known migration-only bucket (and any earlier marks) is not displayed
        // twice.  We deliberately do not write any activity or heat metadata.
        let (legacy, cutoff) = self.saved.legacy_baseline.as_ref()
            .map(|b| (b.legacy_effective_hours, b.exclude_effective_through_ms))
            .unwrap_or((0, 0));
        Ok(legacy.saturating_add(store.effective_hours_since(cutoff)?))
    }

    pub fn beat(&mut self, now: Instant) -> io::Result<()> {
        // Repeated or out-of-order ticks cannot move the last-accounted point
        // backwards. Restart uses a new Instant, so offline time is never added.
        if now <= self.last {
            return Ok(());
        }
        let mut next = self.saved.clone();
        next.total_ms = self.total(now);
        let tmp = self.path.with_extension("tmp");
        let mut file = fs::File::create(&tmp)?;
        serde_json::to_writer(&mut file, &next).map_err(io::Error::other)?;
        file.write_all(b"\n")?;
        file.sync_all()?;
        drop(file);
        fs::rename(tmp, &self.path)?;
        self.saved = next;
        self.last = now;
        Ok(())
    }
}

fn response(status: u16, value: serde_json::Value) -> HttpResponse {
    HttpResponse {
        status, content_type: "application/json; charset=utf-8", body: value.to_string(), allow: None,
    }
}

/// Desktop-only read response, invoked after registry's independent desktop
/// credential check. Missing/corrupt meter or unavailable clock is explicit,
/// never a fabricated zero.
pub(crate) fn runtime_response(store: &MemoryStore, reg: &crate::principal_registry::PrincipalRegistry) -> HttpResponse {
    let unavailable = || response(503, json!({"ok":false,"code":"runtime-unavailable","error":"runtime mileage unavailable"}));
    let Ok(guard) = reg.mileage.lock() else { return unavailable(); };
    let Some(meter) = guard.as_ref() else { return unavailable(); };
    let Ok(effective_hours) = meter.effective_hours(store) else { return unavailable(); };
    let (total_ms, session_ms) = meter.snapshot();
    response(200, json!({"ok":true,"totalMs":total_ms,"sessionMs":session_ms,"effectiveHours":effective_hours}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use console_memory_v2::SystemClock;
    use std::{sync::Arc, time::Duration};

    fn baseline(cutoff: i64) -> Persisted {
        Persisted {
            schema_version: 1, total_ms: 500_000,
            legacy_baseline: Some(LegacyBaseline {
                legacy_total_ms: 500_000, legacy_effective_hours: 12,
                last_legacy_beat_ms: cutoff - 3_600_000,
                exclude_effective_through_ms: cutoff, source_sha256: "a".repeat(64),
            }),
        }
    }

    #[test]
    fn heartbeat_resumes_without_offline_gap() {
        let dir = tempfile::tempdir().unwrap();
        let mut m = Mileage::open(dir.path()).unwrap();
        m.beat(m.start + Duration::from_secs(60)).unwrap();
        m.beat(m.start + Duration::from_secs(660)).unwrap();
        m.beat(m.start + Duration::from_secs(500)).unwrap();
        assert_eq!(Mileage::open(dir.path()).unwrap().saved.total_ms, 360_000);
    }

    #[test]
    fn exact_baseline_is_preserved_through_atomic_checkpoint_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runtime-total-ms");
        let expected = baseline(10_800_000);
        fs::write(&path, serde_json::to_vec(&expected).unwrap()).unwrap();
        let mut m = Mileage::open(dir.path()).unwrap();
        assert_eq!(m.snapshot_at(m.start), (500_000, 0));
        m.beat(m.start + Duration::from_secs(60)).unwrap();
        let mut restarted = Mileage::open(dir.path()).unwrap();
        assert_eq!(restarted.snapshot_at(restarted.start), (560_000, 0));
        assert_eq!(restarted.saved.legacy_baseline, expected.legacy_baseline);
        restarted.beat(restarted.start + Duration::from_secs(60)).unwrap();
        assert_eq!(Mileage::open(dir.path()).unwrap().saved.total_ms, 620_000);
        assert!(!path.with_extension("tmp").exists());
    }

    #[test]
    fn plain_prior_counter_and_corruption_are_not_silently_reset() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("runtime-total-ms");
        fs::write(&path, "1234").unwrap();
        let mut m = Mileage::open(dir.path()).unwrap();
        m.beat(m.start + Duration::from_millis(100)).unwrap();
        assert_eq!(Mileage::open(dir.path()).unwrap().saved.total_ms, 1334);
        fs::write(&path, "broken").unwrap();
        assert_eq!(Mileage::open(dir.path()).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let mut invalid = baseline(10_800_000);
        invalid.total_ms = 1;
        fs::write(&path, serde_json::to_vec(&invalid).unwrap()).unwrap();
        assert!(Mileage::open(dir.path()).is_err());
    }

    #[test]
    fn effective_display_excludes_migration_bucket_and_deduplicates_without_writes() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let store = MemoryStore::open_with_anchor(&data, dir.path().join("anchor"), Arc::new(SystemClock)).unwrap();
        let cutoff = 1_700_000_000_000_i64;
        for t in [cutoff, cutoff + 3_600_000] {
            store.core().execute("INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms) VALUES (?1)",[t]).unwrap();
        }
        for t in [cutoff, cutoff + 3_600_000, cutoff + 7_200_000] {
            store.transcript().execute("INSERT OR IGNORE INTO effective_activity_hours(hour_start_ms) VALUES (?1)",[t]).unwrap();
        }
        let core_count = || store.core().query_row("SELECT count(*) FROM effective_activity_hours",[],|r|r.get::<_,i64>(0)).unwrap();
        let tx_count = || store.transcript().query_row("SELECT count(*) FROM effective_activity_hours",[],|r|r.get::<_,i64>(0)).unwrap();
        let before = (core_count(), tx_count());
        fs::write(data.join("runtime-total-ms"), serde_json::to_vec(&baseline(cutoff)).unwrap()).unwrap();
        let meter = Mileage::open(&data).unwrap();
        assert_eq!(meter.effective_hours(&store).unwrap(), 14);
        assert_eq!((core_count(),tx_count()),before);
        // The live heat clock is unchanged and does not inherit the display offset.
        assert_eq!(store.effective_hours_since(cutoff).unwrap(),2);
    }
}
