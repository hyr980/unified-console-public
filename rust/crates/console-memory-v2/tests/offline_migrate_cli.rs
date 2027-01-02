//! Real offline CLI process tests: all sources/datasets synthetic and isolated.
use rusqlite::Connection;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::PathBuf,
    process::{Command, Output},
};
use tempfile::TempDir;
const TX: &str = include_str!("fixtures/legacy_migration/tracked_transcripts.sql");
fn hex(v: &[u8]) -> String {
    v.iter().map(|b| format!("{b:02x}")).collect()
}
fn sh(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}
struct Rig {
    _tmp: TempDir,
    source: PathBuf,
    plan: PathBuf,
    dest: PathBuf,
    anchor: PathBuf,
    source_file: PathBuf,
    original: Vec<u8>,
    manifest: Value,
}
impl Rig {
    fn new() -> Self {
        let tmp = TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let path = tmp.path().to_path_buf();
        let source = path.join("source-copy");
        fs::create_dir(&source).unwrap();
        let f = source.join("transcript.sqlite");
        let c = Connection::open(&f).unwrap();
        c.execute_batch(TX).unwrap();
        drop(c);
        let original = fs::read(&f).unwrap();
        let c = Connection::open(&f).unwrap();
        let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
        let names = q
            .query_map([], |r| r.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let counts = names
            .iter()
            .map(|name| {
                let n: i64 = c
                    .query_row(&format!("SELECT count(*) FROM {name}"), [], |r| r.get(0))
                    .unwrap();
                json!({"table":name,"rows":n})
            })
            .collect::<Vec<_>>();
        drop(q);
        let mut q = c
            .prepare(
                "SELECT CAST(id AS TEXT),msg_uid,body_sha256 FROM transcript_messages ORDER BY id",
            )
            .unwrap();
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                ))
            })
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        let mut unknown = Vec::new();
        let mut origins = Vec::new();
        for (id, uid, hash) in rows {
            if id == "103" {
                origins.push(json!({"source_db":"tx","old_id":id,"source_uid":uid,"body_sha256":hash,"origin":"machine_injection","evidence_ref":"synthetic-explicit-origin","host_source_version":"synthetic-host-version","source_offset":77,"raw_only":false}));
            } else {
                unknown.push(
                    json!({"source_db":"tx","old_id":id,"source_uid":uid,"body_sha256":hash}),
                );
            }
        }
        drop(q);
        drop(c);
        let manifest = json!({"schema_version":1,"plan_id":"synthetic-r2-test","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":null,"batch_size":2,
         "sources":[{"label":"tx","relative_path":"transcript.sqlite","bytes":original.len(),"sha256":sh(&original),"expected_tables":counts}],
         "origins":origins,"approved_unknown_origins":unknown,
         "approved_read_gaps":[{"source_db":"tx","source_table":"transcript_messages","old_id":"104","projection_kind":"formal_capture"}],
        });
        let mut h = Self {
            _tmp: tmp,
            source: source.clone(),
            plan: source.join("plan.json"),
            dest: path.join("dest"),
            anchor: path.join("anchor"),
            source_file: f,
            original,
            manifest,
        };
        h.write_plan();
        h
    }
    fn write_plan(&mut self) {
        let b = serde_json::to_vec_pretty(&self.manifest).unwrap();
        fs::write(&self.plan, &b).unwrap();
        fs::write(self.source.join(".uc-r2-source-copy.json"),serde_json::to_vec(&json!({"schema_version":1,"plan_id":"synthetic-r2-test","manifest_sha256":sh(&b),"source_copy":true})).unwrap()).unwrap();
    }
    fn run(&self, mode: &str) -> Output {
        Command::new(env!("CARGO_BIN_EXE_console-memory-v2-migrate"))
            .arg("--mode")
            .arg(mode)
            .arg("--plan")
            .arg(&self.plan)
            .arg("--source-root")
            .arg(&self.source)
            .arg("--dest-root")
            .arg(&self.dest)
            .arg("--anchor")
            .arg(&self.anchor)
            .output()
            .unwrap()
    }
    fn ok(&self, mode: &str) -> Value {
        let o = self.run(mode);
        assert!(
            o.status.success(),
            "{} {}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        serde_json::from_slice(&o.stdout).unwrap()
    }
    fn fail(&self, mode: &str) -> Value {
        let o = self.run(mode);
        assert!(
            !o.status.success(),
            "unexpected success {}",
            String::from_utf8_lossy(&o.stdout)
        );
        serde_json::from_slice(&o.stderr).unwrap()
    }
}
#[test]
fn validate_apply_resume_reconcile_real_cli_preserve_inputs_and_receipt() {
    let r = Rig::new();
    assert_eq!(r.ok("validate")["status"], "validated");
    assert!(!r.dest.exists() && !r.anchor.exists());
    let before: Vec<_> = fs::read_dir(&r.source)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    let res = r.ok("apply");
    assert_eq!(res["status"], "consistent");
    assert_eq!(res["cutoverReady"], false);
    assert_eq!(res["sources"][0]["rows"], 4);
    assert_eq!(res["approvedUnknownOrigins"], 3);
    let receipt = fs::read(r.dest.join("migration-receipt.json")).unwrap();
    assert_eq!(res["receiptSha256"], sh(&receipt));
    assert_eq!(r.ok("resume")["receiptSha256"], res["receiptSha256"]);
    assert_eq!(r.ok("reconcile")["receiptSha256"], res["receiptSha256"]);
    assert_eq!(
        fs::read(r.dest.join("migration-receipt.json")).unwrap(),
        receipt
    );
    let after: Vec<_> = fs::read_dir(&r.source)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(before, after);
    assert_eq!(fs::read(&r.source_file).unwrap(), r.original);
    let c = Connection::open(r.dest.join("data/transcript.db")).unwrap();
    let (role,version,offset):(String,String,i64)=c.query_row("SELECT role,source_version,source_offset FROM formal_capture_sources WHERE source_uid='synthetic-msg-103'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(
        (role.as_str(), version.as_str(), offset),
        ("machine", "synthetic-host-version", 77)
    );
    let wrong_minute:i64=c.query_row("SELECT count(*) FROM transcript_entries WHERE substr(display_id,4,12)<>strftime('%Y%m%d%H%M',event_time_ms/1000,'unixepoch','+8 hours')",[],|r|r.get(0)).unwrap();
    assert_eq!(wrong_minute, 0);
    let core = Connection::open(r.dest.join("data/core.db")).unwrap();
    let wrong_issue: i64 = core
        .query_row(
            "SELECT count(*) FROM issued_ids WHERE prefix='TX' AND issued_at_ms<>1798790000000",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(wrong_issue, 0);
    assert!(r.fail("apply")["status"].as_str() == Some("failed"));
}
#[test]
fn invalid_hash_traversal_count_marker_or_destination_fail_before_creation() {
    for failure in ["hash", "traversal", "count", "marker", "overlap", "sealed"] {
        let mut r = Rig::new();
        match failure {
            "hash" => {
                r.manifest["sources"][0]["sha256"] = json!("00".repeat(32));
                r.write_plan();
            }
            "traversal" => {
                r.manifest["sources"][0]["relative_path"] = json!("../transcript.sqlite");
                r.write_plan();
            }
            "count" => {
                r.manifest["sources"][0]["expected_tables"][0]["rows"] = json!(999);
                r.write_plan();
            }
            "marker" => {
                fs::write(r.source.join(".uc-r2-source-copy.json"), b"{}").unwrap();
            }
            "overlap" => {
                r.dest = r.source.join("new-dest");
            }
            _ => {
                fs::write(r.source.join("A-SEALED"), b"synthetic-seal").unwrap();
            }
        };
        r.fail("apply");
        assert!(!r.dest.exists() && !r.anchor.exists(), "{failure}");
    }
}
#[test]
fn unknown_gap_fails_without_receipt_and_tampered_resume_is_refused() {
    let mut r = Rig::new();
    r.manifest["approved_unknown_origins"] = json!([]);
    r.write_plan();
    let e = r.fail("apply");
    assert!(e["error"].as_str().unwrap().contains("unverified origin"));
    assert!(!r.dest.join("migration-receipt.json").exists());
    r.fail("resume");
    let mut r = Rig::new();
    r.ok("apply");
    // changed plan with freshly matching source copy marker is still a different run.
    r.manifest["batch_size"] = json!(5);
    r.write_plan();
    let e = r.fail("resume");
    assert!(e["error"].as_str().unwrap().contains("marker mismatch"));
}

#[test]
#[ignore = "explicit expensive synthetic migration benchmark; never uses A or live data"]
fn synthetic_tx_scale_offline_cli() {
    use console_memory_v2::lane1_transcript_search::{transcript_search, TranscriptSearchRequest};
    use console_memory_v2::{MemoryStore, SystemClock};
    use std::{sync::Arc, time::Instant};
    let n: usize = std::env::var("UC_R2_SCALE_ROWS")
        .ok()
        .and_then(|x| x.parse().ok())
        .unwrap_or(100_000);
    assert!((1..=100_000).contains(&n));
    let tmp = TempDir::new_in(env!("CARGO_MANIFEST_DIR")).unwrap();
    let root = tmp.path().to_path_buf();
    let source = root.join("source-copy");
    fs::create_dir(&source).unwrap();
    let f = source.join("transcript.sqlite");
    let started = Instant::now();
    let mut c = Connection::open(&f).unwrap();
    c.execute_batch(TX).unwrap();
    c.execute_batch("DELETE FROM transcript_messages;DELETE FROM transcript_sessions;")
        .unwrap();
    let mut origins = Vec::with_capacity(n);
    let sessions = (n + 999) / 1000;
    {
        let tx = c.transaction().unwrap();
        {
            let mut st=tx.prepare("INSERT INTO transcript_sessions(session_key,host,agent_id,session_id,workspace_key,msg_count,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?7)").unwrap();
            for k in 0..sessions {
                st.execute(rusqlite::params![
                    format!("sk-{k}"),
                    format!("host-{}", k % 4),
                    format!("member-{}", k % 8),
                    format!("session-{k}"),
                    format!("scope-{}", k % 10),
                    (n - k * 1000).min(1000) as i64,
                    1797970087252i64
                ])
                .unwrap();
            }
        }
        {
            let mut st=tx.prepare("INSERT INTO transcript_messages(id,session_key,host,agent_id,session_id,workspace_key,msg_seq,msg_uid,role,body,body_sha256,ts_ms,status,ingested_at) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,'active',?12)").unwrap();
            for i in 1..=n {
                let k = (i - 1) / 1000;
                let uid = format!("uid-{i:06}");
                let body = format!("synthetic scale raw row {i:06} exact-needle-{i:06} body");
                let hash = sh(body.as_bytes());
                st.execute(rusqlite::params![
                    i as i64,
                    format!("sk-{k}"),
                    format!("host-{}", k % 4),
                    format!("member-{}", k % 8),
                    format!("session-{k}"),
                    format!("scope-{}", k % 10),
                    ((i - 1) % 1000 + 1) as i64,
                    uid,
                    if i % 2 == 0 { "assistant" } else { "user" },
                    body,
                    hash,
                    1797970087252i64 + i as i64
                ])
                .unwrap();
                origins.push(json!({"source_db":"tx","old_id":i.to_string(),"source_uid":uid,"body_sha256":hash,"origin":"actual_speech","evidence_ref":format!("synthetic-origin-proof-{i:06}"),"host_source_version":"synthetic-v1","source_offset":i*32,"raw_only":true}));
            }
        }
        tx.commit().unwrap();
    }
    drop(c);
    let hash = sh(&fs::read(&f).unwrap());
    let bytes = fs::metadata(&f).unwrap().len();
    let manifest = json!({"schema_version":1,"plan_id":"synthetic-r2-scale","migration_now_ms":1798790000000i64,"batch_size":1000,
   "sources":[{"label":"tx","relative_path":"transcript.sqlite","bytes":bytes,"sha256":hash,"expected_tables":[{"table":"transcript_messages","rows":n},{"table":"transcript_sessions","rows":sessions}]}],"origins":origins});
    let manifest_bytes = serde_json::to_vec(&manifest).unwrap();
    drop(manifest);
    let manifest_path = source.join("plan.json");
    fs::write(&manifest_path, &manifest_bytes).unwrap();
    let marker = json!({"schema_version":1,"plan_id":"synthetic-r2-scale","manifest_sha256":sh(&manifest_bytes),"source_copy":true});
    fs::write(
        source.join(".uc-r2-source-copy.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    drop(manifest_bytes);
    let dest = root.join("dest");
    let anchor = root.join("anchor");
    println!(
        "scale generated rows={n} source_bytes={bytes} generation_ms={}",
        started.elapsed().as_millis()
    );
    let t = Instant::now();
    let out = Command::new(env!("CARGO_BIN_EXE_console-memory-v2-migrate"))
        .args(["--mode", "apply", "--plan"])
        .arg(&manifest_path)
        .arg("--source-root")
        .arg(&source)
        .arg("--dest-root")
        .arg(&dest)
        .arg("--anchor")
        .arg(&anchor)
        .output()
        .unwrap();
    let apply_ms = t.elapsed().as_millis();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let result: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(result["sources"][0]["rows"], n);
    assert_eq!(result["sources"][0]["accounted"], n);
    assert_eq!(hash, sh(&fs::read(&f).unwrap()));
    assert_eq!(result["approvedUnknownOrigins"], 0);
    let t = Instant::now();
    let store =
        MemoryStore::open_with_anchor(dest.join("data"), &anchor, Arc::new(SystemClock)).unwrap();
    let raw_count: i64 = store
        .transcript()
        .query_row(
            "SELECT count(*) FROM transcript_entries WHERE capture_mode='raw' AND forgotten=0",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let source_count:i64=store.transcript().query_row("SELECT count(*) FROM formal_capture_sources WHERE source_status='active' AND source_version='synthetic-v1'",[],|r|r.get(0)).unwrap();
    assert_eq!(raw_count, n as i64);
    assert_eq!(source_count, n as i64);
    let mapped: i64 = store
        .core()
        .query_row(
            "SELECT count(DISTINCT new_internal_id) FROM offline_id_map",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(mapped, n as i64);
    let wrong_minute:i64=store.transcript().query_row("SELECT count(*) FROM transcript_entries WHERE substr(display_id,4,12)<>strftime('%Y%m%d%H%M',event_time_ms/1000,'unixepoch','+8 hours')",[],|r|r.get(0)).unwrap();
    assert_eq!(wrong_minute, 0);
    if n >= 1000 {
        let max_seq: i64 = store
            .core()
            .query_row(
                "SELECT max(seq) FROM issued_ids WHERE prefix='TX'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert!(max_seq >= 1000);
    }
    let k = (n - 1) / 1000;
    let mut q = TranscriptSearchRequest::new(format!("member-{}", k % 8));
    q.allowed_workspaces = vec![format!("scope-{}", k % 10)];
    q.workspace = Some(format!("scope-{}", k % 10));
    q.session_id = Some(format!("session-{k}"));
    q.keywords = vec![format!("exact-needle-{n:06}")];
    q.timeout_ms = 30_000;
    q.limit = 1;
    let read_start = Instant::now();
    let found = transcript_search(&store, &q).unwrap();
    let search_ms = read_start.elapsed().as_millis();
    assert!(!found.timed_out);
    assert_eq!(found.hits.len(), 1);
    assert!(found.hits[0].body.contains(&format!("exact-needle-{n:06}")));
    println!("scale passed rows={n} source_bytes={bytes} apply_ms={apply_ms} reopen_verify_ms={} search_ms={search_ms} scanned_rows={} receipt_sha={}",t.elapsed().as_millis(),found.scanned_rows,result["receiptSha256"]);
}

#[test]
fn unmapped_table_requires_exact_acknowledgement_and_missing_anchor_fails() {
    let mut r = Rig::new();
    let c = Connection::open(&r.source_file).unwrap();
    c.execute_batch("CREATE TABLE unsupported_synthetic(id INTEGER PRIMARY KEY);INSERT INTO unsupported_synthetic VALUES(1);").unwrap();
    drop(c);
    r.original = fs::read(&r.source_file).unwrap();
    r.manifest["sources"][0]["bytes"] = json!(r.original.len());
    r.manifest["sources"][0]["sha256"] = json!(sh(&r.original));
    r.manifest["sources"][0]["expected_tables"]
        .as_array_mut()
        .unwrap()
        .push(json!({"table":"unsupported_synthetic","rows":1}));
    r.write_plan();
    assert!(r.fail("apply")["error"]
        .as_str()
        .unwrap()
        .contains("unmapped source table"));
    assert!(!r.dest.exists() && !r.anchor.exists());
    r.manifest["sources"][0]["acknowledged_unmapped_tables"] = json!([{"table":"unsupported_synthetic","rows":1,"reason":"synthetic unsupported schema","evidence_ref":"synthetic manifest record"}]);
    r.write_plan();
    let result = r.ok("apply");
    assert_eq!(
        result["sources"][0]["acknowledged_unmapped_tables"][0]["rows"],
        1
    );
    let anchor = fs::read_dir(&r.anchor)
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| {
            p.file_name()
                .unwrap()
                .to_string_lossy()
                .ends_with(".anchor.db")
        })
        .unwrap();
    fs::rename(&anchor, anchor.with_extension("missing")).unwrap();
    assert!(r.fail("reconcile")["error"]
        .as_str()
        .unwrap()
        .contains("blocked"));
    assert!(r.fail("resume")["error"]
        .as_str()
        .unwrap()
        .contains("blocked"));
    assert!(!anchor.exists());
}

#[test]
fn explicit_st_maintenance_registration_only_after_verified_active_scope() {
    use sha1::{Digest as _, Sha1};
    let mut r = Rig::new();
    fs::remove_file(&r.source_file).unwrap();
    let c = Connection::open(&r.source_file).unwrap();
    let ddl = include_str!("fixtures/legacy_migration/tracked_main.sql")
        .split("INSERT INTO items")
        .next()
        .unwrap();
    c.execute_batch(ddl).unwrap();
    c.execute_batch("INSERT INTO items (id,rel,title,category,body,indexed_at,workspace_key,agent_key,tier,status)
      VALUES (1,'synthetic/1','synthetic candidate','rule','verified ST',1790000004000,'old-ws','member','short_term','active'),
      (2,'synthetic/2','synthetic archived','rule','archived ST',1790000004000,'old-ws','member','short_term','archived'),
      (3,'synthetic/3','synthetic no evidence','rule','unknown ST',1790000004000,'old-ws','member','short_term','active'),
      (4,'synthetic/4','LT cold','rule','heat4',1790000004000,'old-ws','member','long_term','active'),
      (5,'synthetic/5','LT border','rule','heat5',1790000004000,'old-ws','member','long_term','active'),
      (6,'synthetic/6','LT held cold','rule','heat19',1790000004000,'old-ws','member','long_term','active'),
      (7,'synthetic/7','LT reheat','rule','heat20',1790000004000,'old-ws','member','long_term','active'),
      (8,'synthetic/8','LT important','rule','heat0',1790000004000,'old-ws','member','long_term','active'),
      (10,'synthetic/10','ST exact threshold','rule','heat30',1790000004000,'old-ws','member','short_term','active'),
      (11,'synthetic/11','LT cap','rule','heat110',1790000004000,'old-ws','member','long_term','active');
      INSERT INTO episodic_items(id,owner_agent_id,workspace_key,title,body,created_at,updated_at) VALUES(9,'member','old-ws','EP thermal','EP body',1790000000000,1790000000000);").unwrap();
    let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
    let names = q
        .query_map([], |x| x.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let counts = names
        .iter()
        .map(|name| {
            let n: i64 = c
                .query_row(&format!("SELECT count(*) FROM {name}"), [], |x| x.get(0))
                .unwrap();
            json!({"table":name,"rows":n})
        })
        .collect::<Vec<_>>();
    drop(q);
    drop(c);
    r.original = fs::read(&r.source_file).unwrap();
    let wp = r.source.parent().unwrap().join("synthetic-project");
    let mut thermal = Vec::new();
    for (id, title, body, heat, importance, cold) in [
        (1, "synthetic candidate", "verified ST", 58.0, Some(3), None),
        (4, "LT cold", "heat4", 4.0, Some(1), Some(false)),
        (5, "LT border", "heat5", 5.0, Some(2), Some(false)),
        (6, "LT held cold", "heat19", 19.0, Some(3), Some(true)),
        (7, "LT reheat", "heat20", 20.0, Some(3), Some(true)),
        (8, "LT important", "heat0", 0.0, Some(5), Some(true)),
        (10, "ST exact threshold", "heat30", 30.0, Some(3), None),
        (11, "LT cap", "heat110", 110.0, Some(3), Some(false)),
    ] {
        let is_st = id == 1 || id == 10;
        let decay_st = id == 1;
        thermal.push(json!({"source_db":"mem","source_table":"items","old_id":id.to_string(),"source_body_sha1":hex(&Sha1::digest(format!("# {title}\n{body}").as_bytes())),"member":"member","workspace_key":"ws","layer":if is_st{"short_term"}else{"long_term"},"old_heat":heat,"old_max_heat":110.0,"old_full_heat_base":100.0,"old_importance":importance,"old_cold":cold,"last_effective_anchor_ms":1798466000000i64,"freeze_cutoff_ms":1798790000000i64,"already_at_freeze":!decay_st,"effective_elapsed_hours":if decay_st{90.0}else{0.0},"old_half_life_effective_hours":if decay_st{Some(90.0)}else{None},"access_count":null,"last_access_ms":null,"source_policy_ref":"synthetic policy evidence","evidence_ref":"synthetic thermal sidecar"}));
    }
    thermal.push(json!({"source_db":"mem","source_table":"episodic_items","old_id":"9","source_body_sha1":hex(&Sha1::digest(b"# EP thermal\nEP body")),"member":"member","workspace_key":"ws","layer":"episodic","old_heat":70.0,"old_max_heat":110.0,"old_full_heat_base":100.0,"old_importance":null,"old_cold":null,"last_effective_anchor_ms":1798466000000i64,"freeze_cutoff_ms":1798790000000i64,"already_at_freeze":false,"effective_elapsed_hours":90.0,"old_half_life_effective_hours":null,"access_count":null,"last_access_ms":null,"source_policy_ref":"synthetic EP no-decay policy","evidence_ref":"synthetic verified episode"}));
    fs::create_dir(&wp).unwrap();
    let thermal_bytes = serde_json::to_vec(&thermal).unwrap();
    fs::write(r.source.join("thermal-evidence.json"), &thermal_bytes).unwrap();
    r.manifest = json!({"schema_version":1,"plan_id":"synthetic-r2-test","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"batch_size":2,
     "sources":[{"label":"mem","relative_path":"transcript.sqlite","bytes":r.original.len(),"sha256":sh(&r.original),"expected_tables":counts}],
     "workspaces":[{"key":"ws","abs_path":wp.to_string_lossy(),"display_name":"synthetic workspace","owner":"member","members":[],"evidence_ref":"synthetic verified workspace"}],
     "workspace_bindings":[{"source_db":"mem","legacy_workspace":"old-ws","workspace_key":"ws","evidence_ref":"synthetic verified binding"}],
     "thermal_proofs":thermal,"thermal_evidence_file":{"relative_path":"thermal-evidence.json","sha256":sh(&thermal_bytes),"bytes":thermal_bytes.len()},
     "maintenance_registrations":[{"source_db":"mem","source_table":"items","old_id":"1","source_body_sha1":hex(&Sha1::digest(b"# synthetic candidate\nverified ST")),"member":"member","workspace_key":"ws","layer":"short_term","eligibility":"consolidation_candidate","evidence_ref":"synthetic ST threshold evidence"}]
    });
    r.write_plan();
    fs::write(r.source.join("thermal-evidence.json"), b"[]").unwrap();
    assert!(r.fail("apply")["error"]
        .as_str()
        .unwrap()
        .contains("thermal evidence file"));
    assert!(!r.dest.exists() && !r.anchor.exists());
    fs::write(r.source.join("thermal-evidence.json"), &thermal_bytes).unwrap();
    let out = r.ok("apply");
    assert_eq!(out["maintenanceRegistrationCount"], 1);
    assert_eq!(out["thermalVerifiedCount"], 9);
    assert_eq!(out["thermalUnknownCount"], 1);
    assert_eq!(r.ok("resume")["receiptSha256"], out["receiptSha256"]);
    assert_eq!(r.ok("reconcile")["receiptSha256"], out["receiptSha256"]);
    let c = Connection::open(r.dest.join("data/core.db")).unwrap();
    let planned:i64=c.query_row("SELECT count(*) FROM lane2_memory_review_state r JOIN lane4_migration_dispositions d ON d.new_internal_id=r.memory_internal_id WHERE d.old_id='1' AND r.member='member' AND r.consolidation_eligible=1 AND r.review_count=0 AND r.last_reviewed_at_ms IS NULL",[],|x|x.get(0)).unwrap();
    assert_eq!(planned, 1);
    let total: i64 = c
        .query_row("SELECT count(*) FROM lane2_memory_review_state", [], |x| {
            x.get(0)
        })
        .unwrap();
    assert_eq!(total, 1);
    let tasks: i64 = c
        .query_row("SELECT count(*) FROM lane2_maint_batches", [], |x| x.get(0))
        .unwrap();
    assert_eq!(tasks, 0);
    let evidence:i64=c.query_row("SELECT count(*) FROM lane2_maint_registration_evidence WHERE origin='verified_migration'",[],|x|x.get(0)).unwrap();
    assert_eq!(evidence, 1);
    let mut q=c.prepare("SELECT old_id,heat_ratio,is_cold,state FROM lane4_migration_thermal_ledger ORDER BY old_id").unwrap();
    let got = q
        .query_map([], |x| {
            Ok((
                x.get::<_, String>(0)?,
                x.get::<_, Option<f64>>(1)?,
                x.get::<_, Option<i64>>(2)?,
                x.get::<_, String>(3)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(
        got,
        vec![
            ("1".into(), Some(0.29), None, "verified".into()),
            ("10".into(), Some(0.30), None, "verified".into()),
            ("11".into(), Some(1.0), Some(0), "verified".into()),
            ("3".into(), None, None, "unknown".into()),
            ("4".into(), Some(0.04), Some(1), "verified".into()),
            ("5".into(), Some(0.05), Some(0), "verified".into()),
            ("6".into(), Some(0.19), Some(1), "verified".into()),
            ("7".into(), Some(0.20), Some(0), "verified".into()),
            ("8".into(), Some(0.0), Some(0), "verified".into()),
            ("9".into(), Some(0.70), None, "verified".into())
        ]
    );
    let unknown_heat:i64=c.query_row("SELECT count(*) FROM lane1_heat h JOIN lane4_migration_thermal_ledger t ON h.object_internal_id=t.target_internal_id WHERE t.state='unknown'",[],|x|x.get(0)).unwrap();
    assert_eq!(unknown_heat, 0);
    let old_proof: String = c
        .query_row(
            "SELECT proof_json FROM lane4_migration_thermal_ledger WHERE old_id='11'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    let original: Value = serde_json::from_str(&old_proof).unwrap();
    assert_eq!(original["old_heat"], 110.0);
    assert_eq!(original["old_max_heat"], 110.0);
    assert_eq!(original["old_full_heat_base"], 100.0);
    let clock_boundary: i64 = c
        .query_row(
            "SELECT count(*) FROM effective_activity_hours WHERE hour_start_ms>1798790000000",
            [],
            |x| x.get(0),
        )
        .unwrap();
    assert_eq!(clock_boundary, 0);
    let anchors_correct: i64 = c
        .query_row(
            "SELECT count(*) FROM lane1_heat WHERE updated_at_ms=1798790000000",
            [],
            |x| x.get(0),
        )
        .unwrap();
    assert_eq!(anchors_correct, 9);
    drop(q);
    c.execute("UPDATE lane1_heat SET last_heat=0.99 WHERE object_internal_id=(SELECT target_internal_id FROM lane4_migration_thermal_ledger WHERE source_table='items' AND old_id='1')",[]).unwrap();
    drop(c);
    assert!(r.fail("reconcile")["error"]
        .as_str()
        .unwrap()
        .contains("thermal actual target differs"));
}

#[test]
fn final_receipt_binds_target_anchor_and_verified_batch_identities() {
    let mut r = Rig::new();
    let first = r.ok("apply");
    let c = Connection::open(r.dest.join("data/core.db")).unwrap();
    let store_id: String = c
        .query_row("SELECT store_id FROM allocator_state WHERE id=1", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(first["targetStoreId"], store_id);
    let mut q=c.prepare("SELECT batch_id,receipt_sha1 FROM lane4_migration_batches WHERE source_db='tx' AND status='committed' ORDER BY batch_id").unwrap();
    let mut h = Sha256::new();
    h.update(b"uc-r2-verified-source-batch-receipts-v1");
    for row in q
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .unwrap()
    {
        let (id, receipt) = row.unwrap();
        h.update(id.to_be_bytes());
        h.update(receipt.as_bytes());
    }
    assert_eq!(
        first["sources"][0]["batch_receipts_sha256"],
        hex(&h.finalize())
    );
    drop(q);
    drop(c);
    assert_eq!(r.ok("resume")["receiptSha256"], first["receiptSha256"]);
    r.dest = r.dest.with_file_name("dest2");
    r.anchor = r.anchor.with_file_name("anchor2");
    let second = r.ok("apply");
    assert_ne!(first["targetStoreId"], second["targetStoreId"]);
    assert_ne!(first["receiptSha256"], second["receiptSha256"]);
}

#[test]
fn verified_legacy_item_scope_preserves_global_workspace_shared_and_private() {
    use sha1::{Digest as _, Sha1};
    let mut r = Rig::new();
    fs::remove_file(&r.source_file).unwrap();
    let c = Connection::open(&r.source_file).unwrap();
    let ddl = include_str!("fixtures/legacy_migration/tracked_main.sql")
        .split("INSERT INTO items")
        .next()
        .unwrap();
    c.execute_batch(ddl).unwrap();
    c.execute_batch("INSERT INTO items(id,rel,title,category,body,indexed_at,scope,workspace_key,agent_key,author_id,author_name,status) VALUES
    (1,'s/1','global1','rule','global written',1790000000000,'user-global',NULL,'','writer1','Writer One','active'),
    (2,'s/2','global2','rule','global owner',1790000000000,'user-global','old-ws','route-agent','writer2','Writer Two','active'),
    (3,'s/3','workspace shared','rule','ws shared',1790000000000,'workspace','old-ws','','writer3','Writer Three','active'),
    (4,'s/4','private workspace','rule','private own',1790000000000,'workspace','old-ws','member',NULL,NULL,'active'),
    (5,'s/5','private global','rule','private own global',1790000000000,'agent-private',NULL,'member',NULL,NULL,'active'),
    (6,'s/6','unknown workspace','rule','unbound',1790000000000,'workspace','missing-ws','',NULL,NULL,'active'),
    (7,'s/7','unknown private','rule','unowned',1790000000000,'agent-private',NULL,'',NULL,NULL,'active'),
    (8,'s/8','archived global','rule','archived',1790000000000,'user-global',NULL,'',NULL,NULL,'archived');
    INSERT INTO episodic_items(id,owner_agent_id,workspace_key,title,body,created_at,updated_at) VALUES (9,'member','old-ws','private EP','private ep content',1790000000000,1790000000000);
    INSERT INTO entries(id,track,scope,workspace_key,agent_key,text,created_at,updated_at) VALUES
    ('resident-shared','shared','global',NULL,NULL,'shared static resident',1790000000000,1790000000000),
    ('resident-private','agent','global',NULL,'member','private static resident',1790000000000,1790000000000),
    ('resident-shared-ws','shared','workspace','old-ws',NULL,'shared project resident',1790000000000,1790000000000);").unwrap();
    let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
    let names = q
        .query_map([], |x| x.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let counts = names
        .iter()
        .map(|n| {
            let rows: i64 = c
                .query_row(&format!("SELECT count(*) FROM {n}"), [], |x| x.get(0))
                .unwrap();
            json!({"table":n,"rows":rows})
        })
        .collect::<Vec<_>>();
    drop(q);
    drop(c);
    r.original = fs::read(&r.source_file).unwrap();
    let wp = r.source.parent().unwrap().join("shared-project");
    fs::create_dir(&wp).unwrap();
    let thermal = vec![
        json!({"source_db":"mem","source_table":"items","old_id":"1","source_body_sha1":hex(&Sha1::digest(b"# global1\nglobal written")),"member":"shared","workspace_key":"__user_global__","layer":"long_term","old_heat":5.0,"old_max_heat":110.0,"old_full_heat_base":100.0,"old_importance":3,"old_cold":false,"last_effective_anchor_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"already_at_freeze":true,"effective_elapsed_hours":0.0,"old_half_life_effective_hours":90.0,"access_count":null,"last_access_ms":null,"source_policy_ref":"synthetic legacy policy","evidence_ref":"synthetic shared heat proof"}),
    ];
    let tb = serde_json::to_vec(&thermal).unwrap();
    fs::write(r.source.join("thermal-evidence.json"), &tb).unwrap();
    r.manifest = json!({"schema_version":1,"plan_id":"synthetic-r2-test","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"batch_size":3,
     "sources":[{"label":"mem","relative_path":"transcript.sqlite","bytes":r.original.len(),"sha256":sh(&r.original),"expected_tables":counts,"shared_scope_evidence_ref":"synthetic tracked old item_visible_to policy"}],
     "workspaces":[{"key":"ws","abs_path":wp.to_string_lossy(),"display_name":"shared project","owner":"member","members":[],"evidence_ref":"synthetic registry"}],
     "workspace_bindings":[{"source_db":"mem","legacy_workspace":"old-ws","workspace_key":"ws","evidence_ref":"synthetic exact join"}],
     "approved_read_gaps":[{"source_db":"mem","source_table":"items","old_id":"6","projection_kind":"scope"},{"source_db":"mem","source_table":"items","old_id":"7","projection_kind":"scope"}],
     "thermal_proofs":thermal,"thermal_evidence_file":{"relative_path":"thermal-evidence.json","sha256":sh(&tb),"bytes":tb.len()}
    });
    r.write_plan();
    let out = r.ok("apply");
    assert_eq!(out["thermalVerifiedCount"], 1);
    assert_eq!(out["maintenanceRegistrationCount"], 0);
    assert_eq!(r.ok("resume")["receiptSha256"], out["receiptSha256"]);
    assert_eq!(r.ok("reconcile")["receiptSha256"], out["receiptSha256"]);
    let c = Connection::open(r.dest.join("data/core.db")).unwrap();
    let rows_of = |old: &str| -> (String, String, Option<String>, Option<String>) {
        c.query_row("SELECT s.member,s.workspace,m.visibility,m.source_author FROM lane4_migration_dispositions d JOIN memory_layer_scope s ON s.object_internal_id=d.new_internal_id LEFT JOIN memory_shared_scope m ON m.object_internal_id=d.new_internal_id WHERE d.old_id=?1 AND d.active=1",[old],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?))).unwrap()
    };
    assert_eq!(
        rows_of("1"),
        (
            "shared".into(),
            "".into(),
            Some("user-global".into()),
            Some("writer1".into())
        )
    );
    assert_eq!(
        rows_of("2"),
        (
            "shared".into(),
            "".into(),
            Some("user-global".into()),
            Some("writer2".into())
        )
    );
    let ws = rows_of("3");
    assert_eq!(ws.0, "shared");
    assert!(!ws.1.is_empty());
    assert_eq!(ws.2.as_deref(), Some("workspace"));
    assert_eq!(rows_of("4"), ("member".into(), ws.1.clone(), None, None));
    assert_eq!(rows_of("5"), ("member".into(), "".into(), None, None));
    assert_eq!(
        rows_of("8"),
        (
            "shared".into(),
            "".into(),
            Some("user-global".into()),
            Some("".into())
        )
    );
    assert_eq!(rows_of("9"), ("member".into(), ws.1.clone(), None, None));
    assert_eq!(
        rows_of("resident-shared"),
        (
            "shared".into(),
            "".into(),
            Some("user-global".into()),
            Some("".into())
        )
    );
    assert_eq!(
        rows_of("resident-shared-ws"),
        (
            "shared".into(),
            ws.1.clone(),
            Some("workspace".into()),
            Some("".into())
        )
    );
    assert_eq!(
        rows_of("resident-private"),
        ("member".into(), "".into(), None, None)
    );
    let private_marker:i64=c.query_row("SELECT count(*) FROM lane4_resident_scope_evidence d JOIN memory_member_global_scope g ON g.object_internal_id=d.target_internal_id WHERE d.old_id='resident-private' AND g.source_author=''",[],|x|x.get(0)).unwrap();
    assert_eq!(private_marker, 1);
    let withheld:i64=c.query_row("SELECT count(*) FROM lane4_migration_dispositions d JOIN memory_layer_scope s ON s.object_internal_id=d.new_internal_id WHERE d.old_id IN ('6','7')",[],|x|x.get(0)).unwrap();
    assert_eq!(withheld, 0);
    let author:(Option<String>,Option<String>,Option<String>)=c.query_row("SELECT old_agent_key,old_author_id,old_author_name FROM lane4_shared_scope_evidence WHERE old_id='2'",[],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?))).unwrap();
    assert_eq!(
        author,
        (
            Some("route-agent".into()),
            Some("writer2".into()),
            Some("Writer Two".into())
        )
    );
    let archive:i64=c.query_row("SELECT count(*) FROM lane4_shared_scope_evidence t JOIN lane1_object_archive_state a ON a.object_internal_id=t.target_internal_id WHERE t.old_id='8' AND a.archived=1",[],|x|x.get(0)).unwrap();
    assert_eq!(archive, 1);
    let heat: f64 = c
        .query_row(
            "SELECT heat_ratio FROM lane4_migration_thermal_ledger WHERE old_id='1'",
            [],
            |x| x.get(0),
        )
        .unwrap();
    assert_eq!(heat, 0.05);
    c.execute("UPDATE memory_shared_scope SET source_author='changed' WHERE object_internal_id=(SELECT target_internal_id FROM lane4_shared_scope_evidence WHERE old_id='1')",[]).unwrap();
    drop(c);
    assert!(r.fail("reconcile")["error"]
        .as_str()
        .unwrap()
        .contains("reconciliation"));
}

#[test]
fn explicit_memo_bucket_namespace_imports_static_pm_and_preserves_visibility_history() {
    let mut r = Rig::new();
    fs::remove_file(&r.source_file).unwrap();
    let ddl = include_str!("fixtures/legacy_migration/tracked_main.sql")
        .split("INSERT INTO items")
        .next()
        .unwrap();
    let agent_file = r.source.join("agent.sqlite");
    let user = Connection::open(&r.source_file).unwrap();
    user.execute_batch(ddl).unwrap();
    user.execute_batch("INSERT INTO memos(id,topic,content,created_at,status,owner_agent,shared) VALUES
      (1,'global','shared memo',1790000000000,'active','writer',1),
      (2,'private','fish own memo',1790000000000,'active','fish',0),
      (3,'unknown','unowned private',1790000000000,'active','',0),
      (4,'shared unknown author','shared no author',1790000000000,'active','',1),
      (5,'archived shared','archive memo',1790000000000,'superseded','writer',1);
      UPDATE memos SET version=3 WHERE id=1; INSERT INTO memos_history(memo_id,version,topic,content,detail,keywords,status,archived_at,reason) VALUES(1,1,'global','historical shared wording','original detail','[x]','superseded',1790000001000,'synthetic history'); INSERT INTO memos_history(memo_id,version,topic,content,detail,keywords,status,archived_at,reason) VALUES(1,2,'old topic','second revision',NULL,NULL,'active',1790000002000,'synthetic history'); INSERT INTO memos_history(memo_id,version,topic,content,detail,keywords,status,archived_at,reason) VALUES(5,1,'archived shared','archive memo',NULL,NULL,'active',1790000003000,'same version status snapshot');").unwrap();
    drop(user);
    let agent = Connection::open(&agent_file).unwrap();
    agent.execute_batch(ddl).unwrap();
    agent
        .execute_batch(
            "INSERT INTO memos(id,topic,content,created_at,status,owner_agent,shared) VALUES
      (1,'agent private','namespace-owned memo',1790000000000,'active','',0),
      (2,'agent flagged','old flag not global',1790000000000,'active','other-old-owner',1),
      (3,'agent archive','archived own memo',1790000000000,'archived','',0);",
        )
        .unwrap();
    drop(agent);
    let inventory = |path: &std::path::Path| {
        let c = Connection::open(path).unwrap();
        let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
        let names = q
            .query_map([], |x| x.get::<_, String>(0))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap();
        names
            .iter()
            .map(|n| {
                let rows: i64 = c
                    .query_row(&format!("SELECT count(*) FROM {n}"), [], |x| x.get(0))
                    .unwrap();
                json!({"table":n,"rows":rows})
            })
            .collect::<Vec<_>>()
    };
    r.original = fs::read(&r.source_file).unwrap();
    let agent_bytes = fs::read(&agent_file).unwrap();
    r.manifest = json!({"schema_version":1,"plan_id":"synthetic-r2-test","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":null,"batch_size":3,
      "sources":[
       {"label":"user-bucket","relative_path":"transcript.sqlite","bytes":r.original.len(),"sha256":sh(&r.original),"expected_tables":inventory(&r.source_file),"memo_scope_policy":{"kind":"user","source_owner_member":null,"evidence_ref":"synthetic user bucket shared OR owner"},"native_history_evidence_ref":"synthetic verified historical schema"},
       {"label":"agent-bucket","relative_path":"agent.sqlite","bytes":agent_bytes.len(),"sha256":sh(&agent_bytes),"expected_tables":inventory(&agent_file),"memo_scope_policy":{"kind":"agent","source_owner_member":"agent-verified","evidence_ref":"synthetic verified file namespace"}}
      ],
      "approved_read_gaps":[{"source_db":"user-bucket","source_table":"memos","old_id":"3","projection_kind":"scope"}]
    });
    r.write_plan();
    let out = r.ok("apply");
    assert_eq!(out["thermalVerifiedCount"], 0);
    assert_eq!(out["thermalUnknownCount"], 0);
    assert_eq!(out["maintenanceRegistrationCount"], 0);
    assert_eq!(r.ok("resume")["receiptSha256"], out["receiptSha256"]);
    assert_eq!(r.ok("reconcile")["receiptSha256"], out["receiptSha256"]);
    let c = Connection::open(r.dest.join("data/core.db")).unwrap();
    let read = |db: &str,
                old: &str|
     -> (
        String,
        String,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    ) {
        c.query_row("SELECT o.prefix,s.member,s.workspace,m.visibility,m.source_author,g.source_author FROM lane4_migration_dispositions d JOIN content_objects o ON o.internal_id=d.new_internal_id JOIN memory_layer_scope s ON s.object_internal_id=o.internal_id LEFT JOIN memory_shared_scope m ON m.object_internal_id=o.internal_id LEFT JOIN memory_member_global_scope g ON g.object_internal_id=o.internal_id WHERE d.source_db=?1 AND d.old_id=?2 AND d.active=1",rusqlite::params![db,old],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?,x.get(4)?,x.get(5)?))).unwrap()
    };
    assert_eq!(
        read("user-bucket", "1"),
        (
            "PM".into(),
            "shared".into(),
            "".into(),
            Some("user-global".into()),
            Some("writer".into()),
            None
        )
    );
    assert_eq!(
        read("user-bucket", "2"),
        (
            "PM".into(),
            "fish".into(),
            "".into(),
            None,
            None,
            Some("fish".into())
        )
    );
    assert_eq!(
        read("user-bucket", "4"),
        (
            "PM".into(),
            "shared".into(),
            "".into(),
            Some("user-global".into()),
            Some("".into()),
            None
        )
    );
    assert_eq!(
        read("agent-bucket", "1"),
        (
            "PM".into(),
            "agent-verified".into(),
            "".into(),
            None,
            None,
            Some("".into())
        )
    );
    assert_eq!(
        read("agent-bucket", "2"),
        (
            "PM".into(),
            "agent-verified".into(),
            "".into(),
            None,
            None,
            Some("other-old-owner".into())
        )
    );
    let absent:i64=c.query_row("SELECT count(*) FROM lane4_migration_dispositions d JOIN memory_layer_scope s ON s.object_internal_id=d.new_internal_id WHERE d.source_db='user-bucket' AND d.old_id='3'",[],|x|x.get(0)).unwrap();
    assert_eq!(absent, 0);
    let archived:i64=c.query_row("SELECT count(*) FROM lane4_memo_scope_evidence d JOIN lane1_object_archive_state a ON a.object_internal_id=d.target_internal_id WHERE a.archived=1",[],|x|x.get(0)).unwrap();
    assert_eq!(archived, 2);
    let history:String=c.query_row("SELECT body FROM lane4_migration_versions WHERE source_db='user-bucket' AND source_table='memos_history' AND old_parent_id='1' AND legacy_version=1",[],|x|x.get(0)).unwrap();
    assert_eq!(history, "historical shared wording");
    let native:Vec<(i64,String)>= {
        let mut q=c.prepare("SELECT v.version_no,v.body FROM versions v JOIN lane4_migration_dispositions d ON d.new_internal_id=v.object_internal_id WHERE d.source_db='user-bucket' AND d.source_table='memos' AND d.old_id='1' ORDER BY v.version_no").unwrap();
        q.query_map([],|r|Ok((r.get(0)?,r.get(1)?))).unwrap().collect::<Result<Vec<_>,_>>().unwrap()
    };
    assert_eq!(native,vec![(1,"[global] historical shared wording\noriginal detail".into()),(2,"[old topic] second revision".into()),(3,"[global] shared memo".into())]);
    let status_snapshot:(i64,String,String,i64)=c.query_row("SELECT s.source_version,s.old_status,s.current_status,length(s.source_json_sha256) FROM lane4_native_history_status_snapshots s JOIN lane4_migration_dispositions d ON d.new_internal_id=s.object_internal_id WHERE d.source_db='user-bucket' AND d.old_id='5'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(status_snapshot,(1,"active".into(),"superseded".into(),64));
    let vcount:i64=c.query_row("SELECT count(*) FROM versions v JOIN lane4_migration_dispositions d ON d.new_internal_id=v.object_internal_id WHERE d.source_db='user-bucket' AND d.old_id='5'",[],|r|r.get(0)).unwrap();assert_eq!(vcount,1);
    let provenance:(String,Option<String>,Option<String>,i64)=c.query_row("SELECT source_kind,verified_source_owner,old_owner_agent,old_shared FROM lane4_memo_scope_evidence WHERE source_db='agent-bucket' AND old_id='2'",[],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?))).unwrap();
    assert_eq!(
        provenance,
        (
            "agent".into(),
            Some("agent-verified".into()),
            Some("other-old-owner".into()),
            1
        )
    );
    drop(c);
    let store = console_memory_v2::MemoryStore::open_with_anchor(
        r.dest.join("data"),
        &r.anchor,
        std::sync::Arc::new(console_memory_v2::SystemClock),
    )
    .unwrap();
    let obj=store.core().query_row("SELECT new_internal_id FROM lane4_migration_dispositions WHERE source_db='agent-bucket' AND old_id='1'",[],|x|x.get::<_,i64>(0)).unwrap();
    assert_eq!(
        store.get_object(obj).unwrap().unwrap().prefix,
        console_memory_v2::Prefix::Pm
    );
}

#[test]
fn legacy_branch_status_and_typed_machine_are_raw_exact_and_nonactive() {
    let mut r = Rig::new();
    // Explicit derived source permits original machine role; old tracked schema did not.
    fs::remove_file(&r.source_file).unwrap();
    let c = Connection::open(&r.source_file).unwrap();
    c.execute_batch(&TX.replace(
        "CHECK (role IN ('user', 'assistant'))",
        "CHECK (role IN ('user', 'assistant', 'machine'))",
    ))
    .unwrap();
    c.execute_batch("UPDATE transcript_messages SET status='superseded_branch' WHERE id=101;UPDATE transcript_messages SET status='deleted' WHERE id=102;UPDATE transcript_messages SET role='machine' WHERE id=103;").unwrap();
    let mut proofs = Vec::new();
    for id in [101, 102] {
        let (uid, hash): (String, String) = c
            .query_row(
                "SELECT msg_uid,body_sha256 FROM transcript_messages WHERE id=?1",
                [id],
                |x| Ok((x.get(0)?, x.get(1)?)),
            )
            .unwrap();
        proofs.push(json!({"source_db":"tx","old_id":id.to_string(),"source_uid":uid,"body_sha256":hash,"origin":"actual_speech","evidence_ref":"synthetic old branch/deletion provenance","host_source_version":"synthetic-branch-v1","source_offset":id,"raw_only":false}));
    }
    drop(c);
    r.original = fs::read(&r.source_file).unwrap();
    r.manifest["sources"][0]["bytes"] = json!(r.original.len());
    r.manifest["sources"][0]["sha256"] = json!(sh(&r.original));
    r.manifest["origins"][0]["raw_only"] = json!(true);
    r.manifest["origins"].as_array_mut().unwrap().extend(proofs);
    r.manifest["approved_unknown_origins"]
        .as_array_mut()
        .unwrap()
        .retain(|x| x["old_id"] == "104");
    r.write_plan();
    let out = r.ok("apply");
    assert_eq!(out["sources"][0]["rows"], 4);
    assert_eq!(r.ok("resume")["receiptSha256"], out["receiptSha256"]);
    assert_eq!(r.ok("reconcile")["receiptSha256"], out["receiptSha256"]);
    let c = Connection::open(r.dest.join("data/transcript.db")).unwrap();
    let mut q=c.prepare("SELECT f.source_uid,f.role,f.source_status,t.capture_mode,t.body FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id ORDER BY f.source_uid").unwrap();
    let rows = q
        .query_map([], |x| {
            Ok((
                x.get::<_, String>(0)?,
                x.get::<_, String>(1)?,
                x.get::<_, String>(2)?,
                x.get::<_, String>(3)?,
                x.get::<_, String>(4)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert!(rows
        .iter()
        .any(|x| x.0 == "synthetic-msg-101" && x.2 == "superseded" && x.3 == "raw"));
    assert!(rows
        .iter()
        .any(|x| x.0 == "synthetic-msg-102" && x.2 == "deleted" && x.3 == "raw"));
    assert!(rows
        .iter()
        .any(|x| x.0 == "synthetic-msg-103" && x.1 == "machine" && x.3 == "raw"));
    let original = Connection::open(&r.source_file).unwrap();
    for row in rows {
        let body: String = original
            .query_row(
                "SELECT body FROM transcript_messages WHERE msg_uid=?1",
                [row.0],
                |x| x.get(0),
            )
            .unwrap();
        assert_eq!(row.4, body);
    }
    let core = Connection::open(r.dest.join("data/core.db")).unwrap();
    let old:(String,String)=core.query_row("SELECT legacy_status,target_status FROM lane4_migration_dispositions WHERE old_id='101'",[],|x|Ok((x.get(0)?,x.get(1)?))).unwrap();
    assert_eq!(old, ("superseded_branch".into(), "superseded".into()));
}

#[test]
fn explicit_revision_source_same_uid_preserves_active_and_historical_versions_meta() {
    let mut r = Rig::new();
    let original = Connection::open(&r.source_file).unwrap();
    let active:(String,String,String,String,String,String,i64,i64,String)=original.query_row("SELECT session_key,host,agent_id,session_id,workspace_key,msg_uid,msg_seq,ts_ms,body_sha256 FROM transcript_messages WHERE id=102",[],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?,x.get(4)?,x.get(5)?,x.get(6)?,x.get(7)?,x.get(8)?))).unwrap();
    let active_body: String = original
        .query_row(
            "SELECT body FROM transcript_messages WHERE id=102",
            [],
            |x| x.get(0),
        )
        .unwrap();
    drop(original);
    let derived_path = r.source.join("revision.sqlite");
    let d = Connection::open(&derived_path).unwrap();
    d.execute_batch(TX.split("INSERT INTO transcript_sessions").next().unwrap())
        .unwrap();
    d.execute("INSERT INTO transcript_sessions(session_key,host,agent_id,session_id,workspace_key,msg_count,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,1,?6,?6)",rusqlite::params![active.0,active.1,active.2,active.3,active.4,active.7]).unwrap();
    let old_body = "synthetic historical revision with distinct body";
    let old_hash = sh(old_body.as_bytes());
    let meta = r#"{"ingested_at_origin":"synthetic A observation, not original ingest","source_revision":true}"#;
    let observed = 1798790000000i64;
    d.execute("INSERT INTO transcript_messages(id,session_key,host,agent_id,session_id,workspace_key,msg_seq,msg_uid,role,body,body_sha256,ts_ms,status,meta_json,ingested_at) VALUES(1,?1,?2,?3,?4,?5,?6,?7,'assistant',?8,?9,?10,'superseded_branch',?11,?12)",rusqlite::params![active.0,active.1,active.2,active.3,active.4,active.6,active.5,old_body,old_hash,active.7,meta,observed]).unwrap();
    drop(d);
    let bytes = fs::read(&derived_path).unwrap();
    r.manifest["sources"].as_array_mut().unwrap().push(json!({"label":"revision","relative_path":"revision.sqlite","bytes":bytes.len(),"sha256":sh(&bytes),"expected_tables":[{"table":"transcript_messages","rows":1},{"table":"transcript_sessions","rows":1}]}));
    r.manifest["origins"].as_array_mut().unwrap().extend([
      json!({"source_db":"tx","old_id":"102","source_uid":active.5,"body_sha256":active.8,"origin":"actual_speech","evidence_ref":"synthetic active source exact","host_source_version":"active-v2","source_offset":102,"raw_only":false}),
      json!({"source_db":"revision","old_id":"1","source_uid":active.5,"body_sha256":old_hash,"origin":"explicit_source","evidence_ref":"synthetic historical revision source exact; ingest observed only","host_source_version":"revision-v1","source_offset":1,"raw_only":true})
    ]);
    r.manifest["approved_unknown_origins"]
        .as_array_mut()
        .unwrap()
        .retain(|x| x["old_id"] != "102");
    r.write_plan();
    let out = r.ok("apply");
    assert_eq!(r.ok("resume")["receiptSha256"], out["receiptSha256"]);
    assert_eq!(r.ok("reconcile")["receiptSha256"], out["receiptSha256"]);
    let c = Connection::open(r.dest.join("data/transcript.db")).unwrap();
    let mut q=c.prepare("SELECT f.source_version,f.source_status,t.capture_mode,t.body FROM formal_capture_sources f JOIN transcript_entries t ON t.internal_id=f.transcript_internal_id WHERE f.source_uid=?1 ORDER BY f.source_version").unwrap();
    let rows = q
        .query_map([&active.5], |x| {
            Ok((
                x.get::<_, String>(0)?,
                x.get::<_, String>(1)?,
                x.get::<_, String>(2)?,
                x.get::<_, String>(3)?,
            ))
        })
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, "active-v2");
    assert_eq!(rows[0].1, "active");
    assert_eq!(rows[0].3, active_body);
    assert_eq!(
        rows[1],
        (
            "revision-v1".into(),
            "superseded".into(),
            "raw".into(),
            old_body.into()
        )
    );
    let core = Connection::open(r.dest.join("data/core.db")).unwrap();
    let proof:(String,String,i64,i64)=core.query_row("SELECT legacy_status,meta_json,legacy_ingested_at,legacy_event_time FROM lane4_tx_source_metadata WHERE source_db='revision' AND old_id='1'",[],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?))).unwrap();
    assert_eq!(
        proof,
        ("superseded_branch".into(), meta.into(), observed, active.7)
    );
}

#[test]
fn verified_shared_event_workspace_and_same_scope_parent_projection() {
    let mut r = Rig::new();
    fs::remove_file(&r.source_file).unwrap();
    let c = Connection::open(&r.source_file).unwrap();
    c.execute_batch(
        include_str!("fixtures/legacy_migration/tracked_main.sql")
            .split("INSERT INTO items")
            .next()
            .unwrap(),
    )
    .unwrap();
    c.execute_batch("INSERT INTO event_anchors(id,title,scope,owner_agent_id,workspace_key,parent_event_id,last_active_at,first_ts,last_ts,created_at,updated_at) VALUES
       ('root','shared root','shared','','old-ws',NULL,1790000000000,1790000000000,1790000000000,1790000000000,1790000000000),
       ('child','shared child','shared','','old-ws','root',1790000000001,1790000000001,1790000000001,1790000000001,1790000000001),
       ('private','private child','private','member','old-ws','root',1790000000002,1790000000002,1790000000002,1790000000002,1790000000002),
       ('unbound','unbound shared','shared','','missing-ws',NULL,1790000000003,1790000000003,1790000000003,1790000000003,1790000000003);").unwrap();
    let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
    let names = q
        .query_map([], |x| x.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let counts = names
        .iter()
        .map(|n| {
            let rows: i64 = c
                .query_row(&format!("SELECT count(*) FROM {n}"), [], |x| x.get(0))
                .unwrap();
            json!({"table":n,"rows":rows})
        })
        .collect::<Vec<_>>();
    drop(q);
    drop(c);
    r.original = fs::read(&r.source_file).unwrap();
    let wp = r.source.parent().unwrap().join("events-project");
    fs::create_dir(&wp).unwrap();
    r.manifest = json!({"schema_version":1,"plan_id":"synthetic-r2-test","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":null,"batch_size":3,
      "sources":[{"label":"events","relative_path":"transcript.sqlite","bytes":r.original.len(),"sha256":sh(&r.original),"expected_tables":counts,"shared_event_scope_evidence_ref":"synthetic tracked explicit shared event workspace"}],
      "workspaces":[{"key":"ws","abs_path":wp.to_string_lossy(),"display_name":"events project","owner":"member","members":[],"evidence_ref":"synthetic registry"}],
      "workspace_bindings":[{"source_db":"events","legacy_workspace":"old-ws","workspace_key":"ws","evidence_ref":"synthetic exact link"}],
      "approved_read_gaps":[{"source_db":"events","source_table":"event_anchors","old_id":"unbound","projection_kind":"scope"}],
      "approved_relation_gaps":[{"source_db":"events","source_table":"event_anchors","src_kind":"event","src_old_id":"private","dst_kind":"event","dst_old_id":"root","rel_kind":"parent_event"}]
    });
    r.write_plan();
    let out = r.ok("apply");
    assert_eq!(r.ok("resume")["receiptSha256"], out["receiptSha256"]);
    assert_eq!(r.ok("reconcile")["receiptSha256"], out["receiptSha256"]);
    let c = Connection::open(r.dest.join("data/core.db")).unwrap();
    let (child,parent):(String,String)=c.query_row("SELECT c.title,p.title FROM lane1_event_parents l JOIN lane1_event_anchors c ON c.event_id=l.child_event_id JOIN lane1_event_anchors p ON p.event_id=l.parent_event_id",[],|x|Ok((x.get(0)?,x.get(1)?))).unwrap();
    assert_eq!(
        (child, parent),
        ("shared child".into(), "shared root".into())
    );
    let count:i64=c.query_row("SELECT count(*) FROM memory_shared_event_scope m JOIN lane1_event_anchors e ON e.event_id=m.event_id WHERE e.created_by='shared' AND m.visibility='workspace'",[],|x|x.get(0)).unwrap();
    assert_eq!(count, 2);
    let private: String = c
        .query_row(
            "SELECT created_by FROM lane1_event_anchors WHERE title='private child'",
            [],
            |x| x.get(0),
        )
        .unwrap();
    assert_eq!(private, "member");
    let unbound: i64 = c
        .query_row(
            "SELECT count(*) FROM lane1_event_anchors WHERE title='unbound shared'",
            [],
            |x| x.get(0),
        )
        .unwrap();
    assert_eq!(unbound, 0);
}

#[test]
fn verified_old_event_kind_maps_competition_st_and_approved_sentence_without_truncation() {
    use sha1::{Digest as _, Sha1};
    let mut r = Rig::new();
    fs::remove_file(&r.source_file).unwrap();
    let c = Connection::open(&r.source_file).unwrap();
    c.execute_batch(
        include_str!("fixtures/legacy_migration/tracked_main.sql")
            .split("INSERT INTO items")
            .next()
            .unwrap(),
    )
    .unwrap();
    c.execute_batch("ALTER TABLE items ADD COLUMN created_at INTEGER;
    INSERT INTO items(id,rel,title,category,body,indexed_at,scope,workspace_key,agent_key,domain,tier,event_kind,status,created_at) VALUES
      (1,'life/1','','rule','first sentence. second sentence.',1790000000000,'workspace','old-ws','member','memory','dynamic','competition','active',1790000000000),
      (2,'life/2','long title','rule','digested long',1790000000000,'workspace','old-ws','member','memory','dynamic',NULL,'active',1790000000000),
      (3,'life/3','buffer history','rule','old competition',1790000000000,'workspace','old-ws','member','memory','buffer','competition','superseded',1790000000000),
      (4,'life/4','handover','handover','handover priority',1790000000000,'workspace','old-ws','member','handover','dynamic','competition','active',1790000000000),
      (5,'life/5','','rule','single exact sentence.',1790000000000,'workspace','old-ws','member','memory','dynamic','competition','active',1790000000000);").unwrap();
    let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();
    let names = q
        .query_map([], |x| x.get::<_, String>(0))
        .unwrap()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let counts = names
        .iter()
        .map(|n| {
            let rows: i64 = c
                .query_row(&format!("SELECT count(*) FROM {n}"), [], |x| x.get(0))
                .unwrap();
            json!({"table":n,"rows":rows})
        })
        .collect::<Vec<_>>();
    drop(q);
    drop(c);
    r.original = fs::read(&r.source_file).unwrap();
    let wp = r.source.parent().unwrap().join("lifecycle-project");
    fs::create_dir(&wp).unwrap();
    let raw_pending = "# 
first sentence. second sentence.";
    let raw_single = "# 
single exact sentence.";
    let mut thermal = Vec::new();
    for (id, body, heat) in [(1, raw_pending, 10.0), (5, raw_single, 20.0)] {
        thermal.push(json!({"source_db":"mem","source_table":"items","old_id":id.to_string(),"source_body_sha1":hex(&Sha1::digest(body.as_bytes())),"member":"member","workspace_key":"ws","layer":"short_term","old_heat":heat,"old_max_heat":110.0,"old_full_heat_base":100.0,"old_importance":3,"old_cold":null,"last_effective_anchor_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"already_at_freeze":true,"effective_elapsed_hours":0.0,"old_half_life_effective_hours":90.0,"access_count":null,"last_access_ms":null,"source_policy_ref":"synthetic legacy event lifecycle","evidence_ref":"synthetic source heat"}));
    }
    let tb = serde_json::to_vec(&thermal).unwrap();
    fs::write(r.source.join("thermal-evidence.json"), &tb).unwrap();
    r.manifest = json!({"schema_version":1,"plan_id":"synthetic-r2-test","migration_now_ms":1798790000000i64,"freeze_cutoff_ms":1798790000000i64,"batch_size":3,
      "sources":[{"label":"mem","relative_path":"transcript.sqlite","bytes":r.original.len(),"sha256":sh(&r.original),"expected_tables":counts,"shared_scope_evidence_ref":"synthetic exact visible scope","legacy_item_lifecycle_evidence_ref":"synthetic old event_kind semantics", "corrections":[{"source_table":"items","old_id":"5","corrected_body":"single exact sentence.","reason":"remove only generated empty title wrapper","evidence_ref":"synthetic approved exact old body"}]}],
      "workspaces":[{"key":"ws","abs_path":wp.to_string_lossy(),"display_name":"lifecycle project","owner":"member","members":[],"evidence_ref":"synthetic registry"}],
      "workspace_bindings":[{"source_db":"mem","legacy_workspace":"old-ws","workspace_key":"ws","evidence_ref":"synthetic exact link"}],
      "thermal_proofs":thermal,"thermal_evidence_file":{"relative_path":"thermal-evidence.json","sha256":sh(&tb),"bytes":tb.len()},
      "maintenance_registrations":[{"source_db":"mem","source_table":"items","old_id":"5","source_body_sha1":hex(&Sha1::digest(raw_single.as_bytes())),"member":"member","workspace_key":"ws","layer":"short_term","eligibility":"consolidation_candidate","evidence_ref":"synthetic approved corrected ST heat"}]
    });
    r.write_plan();
    let result = r.ok("apply");
    assert_eq!(result["thermalVerifiedCount"], 2);
    assert_eq!(result["maintenanceRegistrationCount"], 1);
    assert_eq!(r.ok("resume")["receiptSha256"], result["receiptSha256"]);
    assert_eq!(r.ok("reconcile")["receiptSha256"], result["receiptSha256"]);
    let c = Connection::open(r.dest.join("data/core.db")).unwrap();
    let read = |old: &str| -> (String, String, String, String) {
        c.query_row("SELECT o.prefix,p.new_layer,p.semantic_state,o.body FROM lane4_item_lifecycle_projection p JOIN content_objects o ON o.internal_id=p.target_internal_id WHERE p.old_id=?1",[old],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap()
    };
    assert_eq!(
        read("1"),
        (
            "ST".into(),
            "short_term".into(),
            "pending_semantic_review".into(),
            raw_pending.into()
        )
    );
    assert_eq!(read("2").0, "LT");
    assert_eq!(read("2").2, "not_applicable");
    assert_eq!(read("3").0, "ST");
    assert_eq!(read("3").2, "pending_semantic_review");
    assert_eq!(read("4").0, "HO");
    assert_eq!(
        read("5"),
        (
            "ST".into(),
            "short_term".into(),
            "verified_corrected".into(),
            "single exact sentence.".into()
        )
    );
    let original: String = c
        .query_row(
            "SELECT old_body FROM lane4_item_lifecycle_projection WHERE old_id='5'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(original, "single exact sentence.");
    let pending_eligible:i64=c.query_row("SELECT count(*) FROM lane2_memory_review_state r JOIN lane4_item_lifecycle_projection p ON p.target_internal_id=r.memory_internal_id WHERE p.semantic_state='pending_semantic_review'",[],|r|r.get(0)).unwrap();
    assert_eq!(pending_eligible, 0);
    let archived:i64=c.query_row("SELECT count(*) FROM lane1_object_archive_state a JOIN lane4_item_lifecycle_projection p ON p.target_internal_id=a.object_internal_id WHERE p.old_id='3' AND a.archived=1",[],|r|r.get(0)).unwrap();
    assert_eq!(archived, 1);
    let heat: f64 = c
        .query_row(
            "SELECT heat_ratio FROM lane4_migration_thermal_ledger WHERE old_id='5'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(heat, 0.20);
}

#[test]
fn sealed_cli_resume_and_reconcile_refuse_forgotten_source_without_rebuilding(){
    use console_memory_v2::{MemoryStore,SystemClock,ForgetAuthorization};
    use std::sync::Arc;
    let r=Rig::new(); r.ok("apply");r.ok("resume");r.ok("reconcile");
    let mut s=MemoryStore::open_with_anchor(r.dest.join("data"),&r.anchor,Arc::new(SystemClock)).unwrap();
    let id:i64=s.core().query_row("SELECT new_internal_id FROM lane4_migration_dispositions WHERE source_db='tx' AND source_table='transcript_messages' AND old_id='102' AND active=1",[],|r|r.get(0)).unwrap();
    s.forget_transcript_permanently(id,&ForgetAuthorization{explicit:true,authorized_by:"synthetic owner".into()}).unwrap();
    drop(s);
    for mode in ["resume","reconcile"] {
        let result=r.fail(mode);assert!(result["error"].as_str().unwrap().contains("permanent forget"),"unexpected {mode} failure: {result}");
    }
    // Apply to existing protected destination also fails, not a reset/new store.
    let result=r.fail("apply");assert!(result["error"].is_string());
    assert_eq!(fs::read(&r.source_file).unwrap(),r.original);
    let s=MemoryStore::open_with_anchor(r.dest.join("data"),&r.anchor,Arc::new(SystemClock)).unwrap();
    assert!(s.get_transcript(id).unwrap().unwrap().body.is_none());
}

fn add_native_time_proof(r:&mut Rig){
    r.manifest["freeze_cutoff_ms"]=json!(1798790000000i64);
    let o=&mut r.manifest["origins"][0];
    o["legacy_event_time_ms"]=json!(1797970087253i64);
    o["verified_event_time_ms"]=json!(1797970187253i64);
    o["time_evidence_ref"]=json!("synthetic explicit native record evidence");
    o["source_time_source"]=json!("agy_transcript.created_at");
    o["verified_source_role"]=json!("user");o["verified_source_sequence"]=json!(3);
    r.write_plan();
}
#[test]
fn exact_native_time_repair_binds_raw_formal_id_legacy_metadata_and_receipt(){
    let mut r=Rig::new();add_native_time_proof(&mut r);
    let result=r.ok("apply");assert_eq!(r.ok("resume")["receiptSha256"],result["receiptSha256"]);assert_eq!(r.ok("reconcile")["receiptSha256"],result["receiptSha256"]);
    let c=Connection::open(r.dest.join("data/core.db")).unwrap();let t=Connection::open(r.dest.join("data/transcript.db")).unwrap();
    let (id,display,sort,source):(i64,String,i64,String)=c.query_row("SELECT new_internal_id,new_display_id,sort_time_ms,sort_time_source FROM lane4_migration_dispositions WHERE source_db='tx' AND old_id='103'",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!(sort,1797970187253);assert_eq!(source,"verified_native:agy_transcript.created_at");
    let expected=chrono::DateTime::from_timestamp_millis(sort).unwrap().with_timezone(&chrono::FixedOffset::east_opt(8*3600).unwrap()).format("%Y%m%d%H%M").to_string();assert_eq!(console_memory_v2::parse_display_id(&display).unwrap().1,expected);
    let (raw,formal,source,role):(i64,i64,String,String)=t.query_row("SELECT t.event_time_ms,f.event_time_ms,f.time_source,f.role FROM transcript_entries t JOIN formal_capture_sources f ON f.transcript_internal_id=t.internal_id WHERE t.internal_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?,r.get(3)?))).unwrap();
    assert_eq!((raw,formal,source,role),(sort,sort,"agy_transcript.created_at".into(),"machine".into()));
    let (legacy,oldrole):(i64,String)=c.query_row("SELECT legacy_event_time,legacy_role FROM lane4_tx_source_metadata WHERE transcript_internal_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();assert_eq!((legacy,oldrole),(1797970087253,"user".into()));
    let proof:(i64,i64,String)=c.query_row("SELECT legacy_event_time_ms,verified_event_time_ms,time_evidence_ref FROM lane4_tx_time_evidence WHERE transcript_internal_id=?1",[id],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();assert_eq!(proof,(legacy,sort,"synthetic explicit native record evidence".into()));
    drop(t);c.execute("UPDATE lane4_tx_time_evidence SET time_evidence_ref='changed proof' WHERE transcript_internal_id=?1",[id]).unwrap();drop(c);
    assert!(r.fail("reconcile")["error"].as_str().unwrap().contains("time evidence differs"));
    assert_eq!(fs::read(&r.source_file).unwrap(),r.original);
}
#[test]
fn exact_native_time_repair_rejects_partial_identity_unknown_origin_and_freeze(){
    for (field,value) in [
      ("legacy_event_time_ms",json!(1797970087254i64)),
      ("verified_source_role",json!("assistant")),
      ("verified_source_sequence",json!(4)),
      ("source_uid",json!("bad-uid")),
      ("body_sha256",json!("0000000000000000000000000000000000000000000000000000000000000000")),
      ("verified_event_time_ms",json!(1798790000001i64)),
      ("origin",json!("unknown_purpose")),
      ("time_evidence_ref",Value::Null),
    ]{
        let mut r=Rig::new();add_native_time_proof(&mut r);r.manifest["origins"][0][field]=value;r.write_plan();
        let fail=r.fail("apply");assert!(fail["error"].is_string(),"{field}: {fail}");
        assert!(!r.dest.join("migration-receipt.json").exists());
        assert_eq!(fs::read(&r.source_file).unwrap(),r.original);
    }
}

#[test]
fn verified_native_personal_event_scope_and_private_episode_without_parent_widening() {
    use console_memory_v2::{MemoryStore,SystemClock};
    use console_memory_v2::lane1_topic_event::{query_event_links_for_actor,visible_event_parent};
    use console_memory_v2::recall_service_scope::{event_visible,ServiceScope};
    use console_memory_v2::lane4_category_projection::unprojected_lineage;
    use std::sync::Arc;
    let mut r=Rig::new();fs::remove_file(&r.source_file).unwrap();let c=Connection::open(&r.source_file).unwrap();
    c.execute_batch(include_str!("fixtures/legacy_migration/tracked_main.sql").split("INSERT INTO items").next().unwrap()).unwrap();
    c.execute_batch("INSERT INTO event_anchors(id,title,scope,owner_agent_id,workspace_key,parent_event_id,last_active_at,first_ts,last_ts,created_at,updated_at) VALUES
      ('shared-root','shared parent','shared','','old-ws',NULL,1790000000000,1790000000000,1790000000000,1790000000000,1790000000000),
      ('personal','personal native','personal','member','old-ws','shared-root',1790000000001,1790000000001,1790000000001,1790000000001,1790000000001),
      ('no-owner','invalid owner','personal','','old-ws',NULL,1790000000002,1790000000002,1790000000002,1790000000002,1790000000002),
      ('unbound','invalid workspace','personal','member','missing-ws',NULL,1790000000003,1790000000003,1790000000003,1790000000003,1790000000003),
      ('ungranted','invalid member grant','personal','outsider','old-ws',NULL,1790000000004,1790000000004,1790000000004,1790000000004,1790000000004),
      ('unknown-scope','invalid scope','unknown','member','old-ws',NULL,1790000000005,1790000000005,1790000000005,1790000000005,1790000000005);
      INSERT INTO episodic_items(id,owner_agent_id,visibility,workspace_key,event_id,title,body,created_at,updated_at) VALUES
      (11,'member','private_only','old-ws','personal','own episode','synthetic own private episode',1790000000006,1790000000006),
      (12,'bob','private_only','old-ws','personal','foreign episode','synthetic foreign private episode',1790000000007,1790000000007);").unwrap();
    let counts={let mut q=c.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").unwrap();let names=q.query_map([],|x|x.get::<_,String>(0)).unwrap().collect::<Result<Vec<_>,_>>().unwrap();names.iter().map(|n|{let rows:i64=c.query_row(&format!("SELECT count(*) FROM {n}"),[],|x|x.get(0)).unwrap();json!({"table":n,"rows":rows})}).collect::<Vec<_>>()};drop(c);
    r.original=fs::read(&r.source_file).unwrap();let wp=r.source.parent().unwrap().join("personal-event-project");fs::create_dir(&wp).unwrap();
    r.manifest=json!({"schema_version":1,"plan_id":"synthetic-r2-test","migration_now_ms":1798790000000i64,"batch_size":3,
     "sources":[{"label":"events","relative_path":"transcript.sqlite","bytes":r.original.len(),"sha256":sh(&r.original),"expected_tables":counts,"shared_event_scope_evidence_ref":"tracked personal/shared explicit native scope"}],
     "workspaces":[{"key":"ws","abs_path":wp.to_string_lossy(),"display_name":"events project","owner":"member","members":["bob"],"evidence_ref":"synthetic registry"}],
     "workspace_bindings":[{"source_db":"events","legacy_workspace":"old-ws","workspace_key":"ws","evidence_ref":"synthetic exact link"}],
     "approved_read_gaps":[{"source_db":"events","source_table":"event_anchors","old_id":"no-owner","projection_kind":"scope"},{"source_db":"events","source_table":"event_anchors","old_id":"unbound","projection_kind":"scope"},{"source_db":"events","source_table":"event_anchors","old_id":"ungranted","projection_kind":"scope"},{"source_db":"events","source_table":"event_anchors","old_id":"unknown-scope","projection_kind":"scope"}],
     "approved_relation_gaps":[{"source_db":"events","source_table":"event_anchors","src_kind":"event","src_old_id":"personal","dst_kind":"event","dst_old_id":"shared-root","rel_kind":"parent_event"},{"source_db":"events","source_table":"episodic_items","src_kind":"episodic","src_old_id":"12","dst_kind":"event","dst_old_id":"personal","rel_kind":"belongs_to_event"}]
    });r.write_plan();let applied=r.ok("apply");assert_eq!(r.ok("resume")["receiptSha256"],applied["receiptSha256"]);assert_eq!(r.ok("reconcile")["receiptSha256"],applied["receiptSha256"]);
    let s=MemoryStore::open_with_anchor(r.dest.join("data"),&r.anchor,Arc::new(SystemClock)).unwrap();
    let (event,workspace,owner,evidence_scope,evidence_owner):(i64,String,String,String,String)=s.core().query_row("SELECT e.event_id,e.workspace,e.created_by,p.old_scope,p.old_owner_agent_id FROM lane1_event_anchors e JOIN lane4_event_scope_evidence p ON p.event_id=e.event_id WHERE p.old_id='personal'",[],|x|Ok((x.get(0)?,x.get(1)?,x.get(2)?,x.get(3)?,x.get(4)?))).unwrap();assert_eq!((owner.as_str(),evidence_scope.as_str(),evidence_owner.as_str()),("member","personal","member"));
    let native_marker:i64=s.core().query_row("SELECT COUNT(*) FROM memory_shared_event_scope WHERE event_id=?1",[event],|x|x.get(0)).unwrap();assert_eq!(native_marker,0);let unknown:i64=s.core().query_row("SELECT COUNT(*) FROM lane1_event_anchors WHERE title LIKE 'invalid %'",[],|x|x.get(0)).unwrap();assert_eq!(unknown,0);
    let shared:i64=s.core().query_row("SELECT event_id FROM lane1_event_anchors WHERE title='shared parent'",[],|x|x.get(0)).unwrap();let scope=|m:&str|ServiceScope{member:m.into(),workspace:workspace.clone()};assert!(event_visible(&s,shared,&scope("bob")).unwrap());assert!(event_visible(&s,event,&scope("member")).unwrap());assert!(!event_visible(&s,event,&scope("bob")).unwrap());assert!(!event_visible(&s,event,&scope("outsider")).unwrap());
    let own=query_event_links_for_actor(&s,event,"member",&[workspace.as_str()]).unwrap();let own_ep:i64=s.core().query_row("SELECT new_internal_id FROM lane4_migration_dispositions WHERE source_db='events' AND source_table='episodic_items' AND old_id='11'",[],|x|x.get(0)).unwrap();assert_eq!(own.len(),1);assert_eq!(own[0].target_id,own_ep);assert_eq!(own[0].target_kind,"EP");assert_eq!(own[0].owner_member,"member");assert_eq!(own[0].visibility,"private");assert!(query_event_links_for_actor(&s,event,"bob",&[workspace.as_str()]).unwrap().is_empty());
    assert!(visible_event_parent(&s,event,"member",&[workspace.as_str()]).unwrap().is_none());let parents:i64=s.core().query_row("SELECT COUNT(*) FROM lane1_event_parents WHERE child_event_id=?1",[event],|x|x.get(0)).unwrap();assert_eq!(parents,0);let gaps=unprojected_lineage(&s,"events").unwrap();let parent=gaps.iter().find(|g|g.relation_kind=="parent_event").unwrap();assert_eq!((&parent.src_old_id[..],&parent.dst_old_id[..]),("personal","shared-root"));assert!(parent.src_display_id.is_some()&&parent.dst_display_id.is_some());
}
