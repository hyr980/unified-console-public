// SPDX-License-Identifier: GPL-3.0-only
//! 阶段 5 兼容适配器合成测试。仅使用合成数据和隔离临时目录。

use std::sync::Arc;

use console_memory_v2::compat::json::{self, Json};
use console_memory_v2::compat::{CompatAdapter, CompatCaller, HttpRequest};
use console_memory_v2::{
    BatchOp, Clock, FormalCaptureInput, MemoryStore, PayloadExclusionKind, Prefix, SourceStatus,
    TranscriptCaptureInput, UtteranceOrigin, WriteContext, FORMAL_ACTIVATION_BEIJING_MS,
};
use tempfile::TempDir;

#[derive(Debug)]
struct FixedClock;
impl Clock for FixedClock {
    fn now_ms(&self) -> i64 {
        1_798_770_907_000
    }
}

struct Fixture {
    // Store 先于目录释放。
    s: Option<MemoryStore>,
    d: TempDir,
    a: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let d = TempDir::new().unwrap();
        let a = TempDir::new().unwrap();
        let s = MemoryStore::open_with_anchor(d.path(), a.path(), Arc::new(FixedClock)).unwrap();
        Self { s: Some(s), d, a }
    }
    fn s(&mut self) -> &mut MemoryStore {
        self.s.as_mut().unwrap()
    }

    fn create(&mut self, p: Prefix, body: &str, member: &str, ws: &str) -> String {
        let o = self
            .s()
            .create_object(p, body, &WriteContext::default())
            .unwrap()
            .objects
            .remove(0);
        self.s()
            .register_layer_scope(o.internal_id, member, ws)
            .unwrap();
        o.display_id
    }
    fn internal(&mut self, id: &str) -> i64 {
        self.s().resolve_display_id(id).unwrap().unwrap()
    }
    fn http(&mut self, method: &str, target: &str, body: &str) -> (u16, Json) {
        self.http_as(full(), method, target, body)
    }
    fn http_as(
        &mut self,
        caller: CompatCaller,
        method: &str,
        target: &str,
        body: &str,
    ) -> (u16, Json) {
        let mut ad = CompatAdapter::new(self.s(), caller);
        let r = ad.handle_http(HttpRequest {
            method,
            target,
            body,
        });
        let v = if r.body.is_empty() {
            Json::Null
        } else {
            json::parse(&r.body).unwrap()
        };
        (r.status, v)
    }
    fn get(&mut self, target: &str) -> (u16, Json) {
        self.http("GET", target, "")
    }
    fn post(&mut self, target: &str, body: &str) -> (u16, Json) {
        self.http("POST", target, body)
    }
    fn mcp(&mut self, caller: CompatCaller, name: &str, args: &str) -> (bool, Json) {
        let req = format!(
            r#"{{"jsonrpc":"2.0","id":"req-1","method":"tools/call","params":{{"name":"{name}","arguments":{args}}}}}"#
        );
        let out = CompatAdapter::new(self.s(), caller)
            .handle_mcp(&req)
            .unwrap();
        let v = json::parse(&out).unwrap();
        assert_eq!(v.at("id"), &Json::from("req-1"));
        let result = v.at("result");
        let failed = match result.at("isError") {
            Json::Bool(b) => *b,
            _ => panic!("unexpected MCP response: {out}"),
        };
        let text = result.at("content").as_array().unwrap()[0]
            .at("text")
            .as_str()
            .unwrap();
        assert_eq!(&json::parse(text).unwrap(), result.at("structuredContent"));
        (failed, result.at("structuredContent").clone())
    }
    fn capture(
        &mut self,
        uid: &str,
        member: &str,
        ws: &str,
        origin: UtteranceOrigin,
        status: SourceStatus,
    ) -> String {
        let input = FormalCaptureInput {
            body: format!("synthetic transcript {uid}"),
            host: "synthetic-host".into(),
            member: member.into(),
            workspace: ws.into(),
            session_id: "synthetic-session".into(),
            source_uid: uid.into(),
            role: "user".into(),
            sequence: Some(1),
            source_offset: Some(1),
            source_version: "1".into(),
            source_status: status,
            event_time_ms: Some(FORMAL_ACTIVATION_BEIJING_MS + 10),
            time_source: Some("synthetic-clock".into()),
            origin,
            freeze_cutoff_ms: None,
            payload_kind: PayloadExclusionKind::Allowed,
        };
        let r = self.s().capture_formal_synthetic(&input).unwrap();
        self.s()
            .get_transcript(r.transcript_internal_id)
            .unwrap()
            .unwrap()
            .display_id
    }
}

fn full() -> CompatCaller {
    CompatCaller::read_only("m1", "ws")
        .unwrap()
        .with_permanent_write()
        .with_forget()
}
fn text<'a>(v: &'a Json, path: &str) -> &'a str {
    v.at(path)
        .as_str()
        .unwrap_or_else(|| panic!("missing string {path} in {v}"))
}
fn ids(v: &Json, path: &str) -> Vec<String> {
    v.at(path)
        .as_array()
        .unwrap()
        .iter()
        .map(|x| text(x, "id").to_string())
        .collect()
}
fn assert_no_internal(v: &Json) {
    match v {
        Json::Object(m) => {
            for (k, x) in m {
                assert!(!k.to_lowercase().contains("internal"), "leaked field {k}");
                if matches!(
                    k.as_str(),
                    "id" | "key" | "versionId" | "commitId" | "historyId" | "objectId" | "sourceId"
                ) && x != &Json::Null
                {
                    let s = x
                        .as_str()
                        .unwrap_or_else(|| panic!("{k} is not a string: {x}"));
                    console_memory_v2::parse_display_id(s).unwrap();
                }
                assert_no_internal(x);
            }
        }
        Json::Array(a) => a.iter().for_each(assert_no_internal),
        _ => {}
    }
}

#[test]
fn legacy_numeric_and_malformed_ids_are_rejected_without_writes() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "synthetic alpha", "m1", "ws");
    for target in ["/get?id=1", "/get?id=tx:1", "/items/1/history"] {
        let (st, v) = f.get(target);
        assert_eq!(st, 400, "{target}: {v}");
        assert_eq!(text(&v, "code"), "legacy-id-rejected");
    }
    for body in [
        r#"{"id":1,"body":"changed"}"#,
        r#"{"id":"1","body":"changed"}"#,
        r#"{"id":-1,"body":"changed"}"#,
    ] {
        let (st, v) = f.post("/edit", body);
        assert_eq!((st, text(&v, "code")), (400, "legacy-id-rejected"));
    }
    for bad_id in [
        "",
        "LT-202713011035-001",
        "LT-202701011035-0001",
        "lt-202701011035-001",
        "../1",
    ] {
        let (st, _) = f.post("/edit", &format!(r#"{{"id":"{bad_id}","body":"changed"}}"#));
        assert_eq!(st, 400, "{bad_id}");
    }
    let (failed, v) = f.mcp(full(), "memory_get", r#"{"id":1}"#);
    assert!(failed);
    assert_eq!(text(&v, "code"), "legacy-id-rejected");
    let (st, v) = f.post(
        &format!("/items/{id}/history/restore"),
        r#"{"historyId":2}"#,
    );
    assert_eq!((st, text(&v, "code")), (400, "legacy-id-rejected"));

    let n = f.internal(&id);
    assert_eq!(f.s().version_count(n).unwrap(), 1);
}

#[test]
fn create_read_frontend_card_and_dry_run() {
    let mut f = Fixture::new();
    let (st, dry) = f.post("/remember", r#"{"body":"synthetic dry","dryRun":true}"#);
    assert_eq!(st, 200, "{dry}");
    assert_eq!(f.s().export_objects().unwrap().len(), 0);

    let (st, c) = f.post(
        "/remember",
        r#"{"text":"合成记忆 \"引号\"\n第二行 😀","eventTimeMs":12345}"#,
    );
    assert_eq!(st, 200, "{c}");
    let id = text(&c, "id").to_string();
    assert!(id.starts_with("ST-"));
    assert_no_internal(&c);

    let (st, got) = f.get(&format!("/v2/get?id={id}"));
    assert_eq!(st, 200, "{got}");
    assert_eq!(text(&got, "body"), "合成记忆 \"引号\"\n第二行 😀");
    assert_eq!(got.at("eventTimeMs").as_i64(), Some(12345));
    assert_eq!(text(&got, "href"), format!("/v2/get?id={id}"));

    let card = CompatAdapter::new(f.s(), full())
        .frontend_card(&id)
        .unwrap();
    assert_eq!(text(&card, "key"), id);
    assert_no_internal(&card);

    let (failed, m) = f.mcp(full(), "memory_get", &format!(r#"{{"id":"{id}"}}"#));
    assert!(!failed);
    assert_eq!(text(&m, "body"), text(&got, "body"));

    for body in [
        r#"{}"#,
        r#"{"body":" "}"#,
        r#"{"body":"a","text":"b"}"#,
        r#"{"body":"a","prefix":"VR"}"#,
        r#"{"body":"a","body":"b"}"#,
    ] {
        assert_eq!(f.post("/save", body).0, 400, "{body}");
    }
    assert_eq!(f.s().export_objects().unwrap().len(), 1);
}

#[test]
fn promotion_alias_resolves_to_current_string_id() {
    let mut f = Fixture::new();
    let st_id = f.create(Prefix::St, "synthetic promote", "m1", "ws");
    let before = f.internal(&st_id);
    let (st, p) = f.post("/promote", &format!(r#"{{"id":"{st_id}","prefix":"LT"}}"#));
    assert_eq!(st, 200, "{p}");
    let lt = text(&p, "id").to_string();
    assert!(lt.starts_with("LT-"));
    let (st, p2) = f.post("/promote", &format!(r#"{{"id":"{st_id}","prefix":"PM"}}"#));
    assert_eq!(st, 200, "{p2}");
    let pm = text(&p2, "id").to_string();
    assert!(pm.starts_with("PM-"));
    for old in [&st_id, &lt] {
        let (_, got) = f.get(&format!("/get?id={old}"));
        assert_eq!(text(&got, "id"), pm);
        assert_eq!(text(&got, "requestedId"), old);
    }
    assert_eq!(f.internal(&pm), before);
    assert_eq!(
        f.post("/promote", &format!(r#"{{"id":"{pm}","prefix":"ST"}}"#))
            .0,
        400
    );
    let (_, resident) = f.get("/resident");
    assert_eq!(ids(&resident, "items"), vec![pm]);
}

#[test]
fn member_workspace_and_unscoped_objects_are_isolated() {
    let mut f = Fixture::new();
    let mine = f.create(Prefix::Lt, "synthetic mine", "m1", "ws");
    let other = f.create(Prefix::Lt, "synthetic other member", "m2", "ws");
    let other_ws = f.create(Prefix::Lt, "synthetic other workspace", "m1", "ws2");
    let unscoped = f
        .s()
        .create_object(Prefix::Lt, "synthetic unscoped", &WriteContext::default())
        .unwrap()
        .objects
        .remove(0)
        .display_id;

    let (_, list) = f.get("/list");
    assert_eq!(ids(&list, "items"), vec![mine.clone()]);
    let (st, exported) = f.post("/export", "");
    assert_eq!(st, 200, "{exported}");
    assert_eq!(ids(&exported, "items"), vec![mine]);
    assert_eq!(f.get("/recall?includeCold=true").0, 200);
    assert_eq!(
        f.get("/recall?includeCold=true")
            .1
            .at("items")
            .as_array()
            .unwrap()
            .len(),
        1
    );

    for id in [&other, &other_ws, &unscoped] {
        assert_eq!(f.get(&format!("/get?id={id}")).0, 404);
        assert_eq!(f.get(&format!("/items/{id}/history")).0, 404);
        assert_eq!(
            f.post("/edit", &format!(r#"{{"id":"{id}","body":"changed"}}"#))
                .0,
            404
        );
        assert_eq!(f.post("/remove", &format!(r#"{{"id":"{id}"}}"#)).0, 404);
        assert_eq!(
            f.post("/forget", &format!(r#"{{"id":"{id}","explicit":true}}"#))
                .0,
            404
        );
        let internal = f.internal(id);
        let commit: String = {
            let v = f.s().list_versions(internal).unwrap().remove(0);
            f.s()
                .core()
                .query_row(
                    "SELECT display_id FROM commits WHERE internal_id = ?1",
                    rusqlite_params(v.commit_internal_id),
                    |r| r.get(0),
                )
                .unwrap()
        };
        assert_eq!(
            f.post("/commits/undo", &format!(r#"{{"commitId":"{commit}"}}"#))
                .0,
            404
        );
    }
    assert_eq!(f.get("/list?workspace=ws2").0, 403);
    assert_eq!(f.get("/list?agent=m2").0, 400);
    assert!(CompatCaller::read_only("", "ws").is_err());
    assert!(CompatCaller::read_only("m1", "").is_err());
}

// 测试通过公共 rusqlite 连接读取提交号；此辅助函数保持参数类型。
fn rusqlite_params(v: i64) -> [i64; 1] {
    [v]
}

#[test]
fn read_only_and_permanent_permissions_are_enforced() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::St, "synthetic short", "m1", "ws");
    let pm = f.create(Prefix::Pm, "synthetic permanent", "m1", "ws");
    let ro = || CompatCaller::read_only("m1", "ws").unwrap();

    assert_eq!(f.http_as(ro(), "GET", &format!("/get?id={id}"), "").0, 200);
    assert_eq!(
        f.http_as(ro(), "POST", "/remember", r#"{"body":"no"}"#).0,
        403
    );
    let (failed, _) = f.mcp(ro(), "memory_remove", &format!(r#"{{"id":"{id}"}}"#));
    assert!(failed);

    let writer = || CompatCaller::read_only("m1", "ws").unwrap().with_write();
    assert_eq!(
        f.http_as(writer(), "POST", "/save", r#"{"body":"no","prefix":"PM"}"#)
            .0,
        403
    );
    assert_eq!(
        f.http_as(
            writer(),
            "POST",
            "/edit",
            &format!(r#"{{"id":"{pm}","body":"no"}}"#)
        )
        .0,
        403
    );
    assert_eq!(
        f.http_as(
            writer(),
            "POST",
            "/promote",
            &format!(r#"{{"id":"{id}","prefix":"PM"}}"#)
        )
        .0,
        403
    );
    assert_eq!(
        f.http_as(
            writer(),
            "POST",
            "/forget",
            &format!(r#"{{"id":"{id}","explicit":true}}"#)
        )
        .0,
        403
    );
    assert_eq!(
        f.post("/forget", &format!(r#"{{"id":"{id}","explicit":false}}"#))
            .0,
        403
    );
    assert_eq!(f.get(&format!("/remove?id={id}")).0, 405);
    assert_eq!(f.get(&format!("/forget?id={id}&explicit=true")).0, 405);

    let list = CompatAdapter::new(f.s(), ro())
        .handle_mcp(r#"{"jsonrpc":"2.0","id":7,"method":"tools/list"}"#)
        .unwrap();
    let list = json::parse(&list).unwrap();
    let tools = list.at("result").at("tools").as_array().unwrap();
    assert!(tools.iter().any(|t| text(t, "name") == "memory_get"));
    assert!(!tools.iter().any(|t| text(t, "name") == "memory_edit"));
    let get = tools
        .iter()
        .find(|t| text(t, "name") == "memory_get")
        .unwrap();
    assert_eq!(text(get, "inputSchema.properties.id.type"), "string");
    assert_eq!(f.s().export_objects().unwrap().len(), 2);
}

#[test]
fn recall_preserves_existing_order_and_cold_boundary() {
    let mut f = Fixture::new();
    let st = f.create(Prefix::St, "synthetic short alpha", "m1", "ws");
    let hot = f.create(Prefix::Lt, "synthetic hot alpha", "m1", "ws");
    let cold = f.create(Prefix::Lt, "synthetic cold alpha-COLD", "m1", "ws");
    let pm = f.create(Prefix::Pm, "synthetic permanent", "m1", "ws");

    let (s, h) = f.post("/heat", &format!(r#"{{"id":"{hot}","heat":1}}"#));
    assert_eq!(s, 200, "{h}");
    assert_eq!(text(&h, "item.temperature"), "hot");
    assert_eq!(h.at("item.version").as_i64(), Some(1));

    let (_, r) = f.get("/recall?q=alpha");
    assert_eq!(ids(&r, "hits"), vec![pm.clone(), st.clone(), hot.clone()]);
    let (_, r) = f.post("/recall", r#"{"query":"alpha","includeCold":true}"#);
    assert_eq!(
        ids(&r, "hits"),
        vec![pm, st.clone(), hot.clone(), cold.clone()]
    );
    let (_, found) = f.get("/find?q=alpha");
    assert_eq!(ids(&found, "hits"), vec![st, hot, cold.clone()]);
    let (_, upper) = f.get("/find?q=ALPHA");
    assert!(ids(&upper, "hits").is_empty());

    assert_eq!(f.get("/find").0, 400);
    assert_eq!(f.get("/scoped-recall").0, 400);
    assert_eq!(f.get("/list?limit=0").0, 400);
    assert_eq!(f.get("/list?limit=101").0, 400);
    assert_eq!(f.get("/list?category=unsupported").0, 400);
    let (_, page) = f.get("/list?limit=1&offset=2");
    assert_eq!(ids(&page, "items"), vec![cold.clone()]);
    assert_eq!(page.at("total").as_i64(), Some(4));
    assert_eq!(
        f.post("/heat", &format!(r#"{{"id":"{cold}","heat":-1}}"#))
            .0,
        400
    );
}

#[test]
fn edit_history_restore_and_optimistic_conflicts() {
    let mut f = Fixture::new();
    let (_, c) = f.post("/remember", r#"{"body":"synthetic one"}"#);
    let id = text(&c, "id").to_string();
    let v1 = text(&c, "versionId").to_string();

    let (st, e) = f.post("/edit", &format!(
        r#"{{"id":"{id}","replace":{{"find":"one","with":"two"}},"expectedVersion":1,"expectedRevision":1}}"#
    ));
    assert_eq!(st, 200, "{e}");
    assert_eq!(text(&e, "item.body"), "synthetic two");

    let (st, conflict) = f.post(
        "/edit",
        &format!(r#"{{"id":"{id}","body":"stale write","expectedVersion":1}}"#),
    );
    assert_eq!((st, text(&conflict, "code")), (409, "version-conflict"));

    let (failed, appended) = f.mcp(
        full(),
        "memory_edit",
        &format!(r#"{{"id":"{id}","append":"three"}}"#),
    );
    assert!(!failed, "{appended}");
    assert_eq!(text(&appended, "item.body"), "synthetic two\n\nthree\n");

    let (st, restored) = f.post(
        &format!("/items/{id}/history/restore"),
        &format!(r#"{{"historyId":"{v1}","expectedRevision":3}}"#),
    );
    assert_eq!(st, 200, "{restored}");
    assert_eq!(text(&restored, "item.body"), "synthetic one");

    let (_, history) = f.get(&format!("/items/{id}/history"));
    assert_eq!(history.at("total").as_i64(), Some(4));
    assert_no_internal(&history);

    let other = f.create(Prefix::St, "synthetic other", "m1", "ws");
    assert_eq!(
        f.post(
            &format!("/items/{other}/history/restore"),
            &format!(r#"{{"historyId":"{v1}"}}"#)
        )
        .0,
        404
    );
    assert_eq!(
        f.post(
            &format!("/items/{other}/history/restore"),
            &format!(r#"{{"id":"{id}","historyId":"{v1}"}}"#)
        )
        .0,
        400
    );
}

#[test]
fn soft_delete_undo_and_forget_remain_distinct() {
    let mut f = Fixture::new();
    let (_, c) = f.post("/remember", r#"{"body":"synthetic-secret-marker"}"#);
    let id = text(&c, "id").to_string();
    let c1 = text(&c, "commitId").to_string();
    let v1 = text(&c, "versionId").to_string();

    let (_, e) = f.post(
        "/edit",
        &format!(r#"{{"id":"{id}","body":"synthetic-secret-marker two"}}"#),
    );
    let c2 = text(&e, "commitId").to_string();

    let (st, conflict) = f.post("/commits/undo", &format!(r#"{{"commitId":"{c1}"}}"#));
    assert_eq!((st, text(&conflict, "code")), (409, "undo-conflict"));
    assert_no_internal(&conflict);

    let (st, u) = f.post("/commits/undo", &format!(r#"{{"commitId":"{c2}"}}"#));
    assert_eq!(st, 200, "{u}");
    assert_eq!(
        text(&f.get(&format!("/get?id={id}")).1, "body"),
        "synthetic-secret-marker"
    );
    let (_, again) = f.post("/commits/undo", &format!(r#"{{"commitId":"{c2}"}}"#));
    assert_eq!(text(&again, "result"), "already-undone");

    let (_, soft) = f.post("/remember", r#"{"body":"synthetic soft"}"#);
    let soft_id = text(&soft, "id").to_string();
    let (st, removed) = f.post("/remove", &format!(r#"{{"id":"{soft_id}"}}"#));
    assert_eq!(st, 200);
    assert_eq!(removed.at("permanentlyForgotten"), &Json::Bool(false));
    assert_eq!(f.get(&format!("/get?id={soft_id}")).0, 404);
    let n = f.internal(&soft_id);
    assert!(!f.s().is_forgotten(n).unwrap());

    let (st, forgotten) = f.post("/forget", &format!(r#"{{"id":"{id}","explicit":true}}"#));
    assert_eq!(st, 200, "{forgotten}");
    assert_eq!(f.get(&format!("/get?id={id}")).0, 410);
    assert_eq!(f.get(&format!("/items/{id}/history")).0, 410);
    assert_eq!(
        f.post(
            &format!("/items/{id}/history/restore"),
            &format!(r#"{{"historyId":"{v1}"}}"#)
        )
        .0,
        410
    );

    let (st, u) = f.post("/commits/undo", &format!(r#"{{"commitId":"{c1}"}}"#));
    assert_eq!(st, 200, "{u}");
    assert_eq!(
        u.at("skippedForgotten").as_array().unwrap(),
        &vec![Json::from(id)]
    );
    for route in ["/list", "/recall?includeCold=true"] {
        assert!(!f
            .get(route)
            .1
            .to_string()
            .contains("synthetic-secret-marker"));
    }
    assert!(!f
        .post("/export", "{}")
        .1
        .to_string()
        .contains("synthetic-secret-marker"));
}

#[test]
fn mixed_scope_commit_cannot_be_undone() {
    let mut f = Fixture::new();
    let c = f
        .s()
        .commit_batch(
            &[
                BatchOp::Create {
                    prefix: Prefix::St,
                    body: "synthetic a".into(),
                },
                BatchOp::Create {
                    prefix: Prefix::St,
                    body: "synthetic b".into(),
                },
            ],
            &WriteContext::default(),
        )
        .unwrap();
    f.s()
        .register_layer_scope(c.objects[0].internal_id, "m1", "ws")
        .unwrap();
    f.s()
        .register_layer_scope(c.objects[1].internal_id, "m2", "ws")
        .unwrap();
    let (st, v) = f.post(
        "/commits/undo",
        &format!(r#"{{"commitId":"{}"}}"#, c.commit_display_id),
    );
    assert_eq!(st, 404, "{v}");
    assert!(
        !f.s()
            .get_object(c.objects[0].internal_id)
            .unwrap()
            .unwrap()
            .deleted
    );
}

#[test]
fn transcripts_evidence_topics_and_emotions_use_scoped_string_ids() {
    let mut f = Fixture::new();
    let tx = f.capture(
        "one",
        "m1",
        "ws",
        UtteranceOrigin::ActualSpeech,
        SourceStatus::Active,
    );
    let machine = f.capture(
        "machine",
        "m1",
        "ws",
        UtteranceOrigin::MachineInjection,
        SourceStatus::Active,
    );
    let other = f.capture(
        "other",
        "m2",
        "ws",
        UtteranceOrigin::ActualSpeech,
        SourceStatus::Active,
    );
    let deleted = f.capture(
        "deleted",
        "m1",
        "ws",
        UtteranceOrigin::ActualSpeech,
        SourceStatus::Deleted,
    );
    let raw = f
        .s()
        .capture_transcript(&TranscriptCaptureInput {
            body: "synthetic unknown raw".into(),
            event_time_ms: FORMAL_ACTIVATION_BEIJING_MS - 1,
            origin: UtteranceOrigin::UnknownPurpose,
            source_label: Some("synthetic".into()),
            freeze_cutoff_ms: None,
            payload_kind: PayloadExclusionKind::Allowed,
        })
        .unwrap();

    let (_, search) = f.get("/transcript/search?q=synthetic");
    assert_eq!(ids(&search, "items"), vec![tx.clone(), machine.clone()]);
    assert_eq!(
        text(&search.at("items").as_array().unwrap()[1], "role"),
        "machine"
    );
    assert_eq!(f.get(&format!("/transcript/get?id={other}")).0, 404);
    assert_eq!(
        f.get(&format!("/transcript/get?id={}", raw.display_id)).0,
        404
    );
    assert_eq!(
        text(
            &f.get(&format!("/transcript/get?id={deleted}")).1,
            "sourceStatus"
        ),
        "deleted"
    );

    let tx_internal = |f: &mut Fixture, id: &str| -> i64 {
        f.s()
            .export_transcripts()
            .unwrap()
            .into_iter()
            .find(|t| t.display_id == id)
            .unwrap()
            .internal_id
    };
    let t1 = tx_internal(&mut f, &tx);
    let t2 = tx_internal(&mut f, &other);
    let ep = f.create(Prefix::Ep, "synthetic episode", "m1", "ws");
    let epn = f.internal(&ep);
    f.s().link_episode_evidence(epn, t1).unwrap();
    f.s().link_episode_evidence(epn, t2).unwrap();
    f.s().link_episode_evidence(epn, raw.internal_id).unwrap();
    let (_, evidence) = f.get(&format!("/episodic/evidence?id={ep}"));
    assert_eq!(ids(&evidence, "items"), vec![tx.clone()]);

    let topic = f.create(Prefix::Tp, "synthetic topic", "m1", "ws");
    let ev = f.create(Prefix::Ev, "synthetic event", "m1", "ws");
    let foreign = f.create(Prefix::Ev, "synthetic foreign event", "m2", "ws");
    let tn = f.internal(&topic);
    let en = f.internal(&ev);
    let fnn = f.internal(&foreign);
    f.s().attach_event_to_topic(en, tn).unwrap();
    f.s().attach_event_to_topic(fnn, tn).unwrap();
    assert_eq!(
        ids(&f.get(&format!("/topic/events?id={topic}")).1, "items"),
        vec![ev]
    );

    f.s().record_emotion("m1", "calm", 0.4, Some(epn)).unwrap();
    f.s()
        .record_emotion("m1", "foreign", 0.4, Some(fnn))
        .unwrap();
    let (_, emotions) = f.get("/emotion");
    assert_eq!(emotions.at("items").as_array().unwrap().len(), 1);
    assert_no_internal(&emotions);

    let (st, v) = f.post("/forget", &format!(r#"{{"id":"{tx}","explicit":true}}"#));
    assert_eq!(st, 200, "{v}");
    assert_eq!(f.get(&format!("/transcript/get?id={tx}")).0, 410);
    assert!(ids(&f.get(&format!("/episodic/evidence?id={ep}")).1, "items").is_empty());
}

#[test]
fn offline_mapping_is_explicit_and_requires_permission() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "synthetic mapped", "m1", "ws");
    let n = f.internal(&id);
    // 仅在本测试的隔离库中写入合成对照。
    let inserted = f.s().core().execute(
        "INSERT INTO offline_id_map (source_db, item_type, member, workspace, old_id, new_internal_id, new_display_id)
         VALUES ('synthetic-db', 'item', 'm1', 'ws', '42', ?1, ?2)",
        (n, id.as_str()),
    );
    assert_eq!(inserted.unwrap(), 1);
    let body = r#"{"sourceDb":"synthetic-db","itemType":"item","oldId":"42"}"#;
    assert_eq!(f.post("/offline-id-map", body).0, 403);
    let caller = CompatCaller::read_only("m1", "ws")
        .unwrap()
        .with_offline_mapping();
    let (st, v) = f.http_as(caller.clone(), "POST", "/offline-id-map", body);
    assert_eq!(st, 200, "{v}");
    assert_eq!(text(&v, "id"), id);
    assert_eq!(f.get("/get?id=42").0, 400);
    let other = CompatCaller::read_only("m2", "ws")
        .unwrap()
        .with_offline_mapping();
    assert_eq!(f.http_as(other, "POST", "/offline-id-map", body).0, 404);
}

#[test]
fn json_rpc_and_http_protocol_errors() {
    let mut f = Fixture::new();
    {
        let mut ad = CompatAdapter::new(f.s(), full());
        let mut call = |s: &str| ad.handle_mcp(s).map(|r| json::parse(&r).unwrap());
        let init = call(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#).unwrap();
        assert_eq!(text(&init, "result.protocolVersion"), "2024-11-05");
        assert!(call(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#).is_none());
        assert!(call(r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"remember","arguments":{"body":"notification"}}}"#).is_none());
        for (req, code) in [
            ("{", -32700),
            ("[]", -32600),
            (r#"{"jsonrpc":"1.0","id":1,"method":"ping"}"#, -32600),
            (r#"{"jsonrpc":"2.0","id":1,"method":"unknown"}"#, -32601),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"resume"}}"#,
                -32602,
            ),
            (
                r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"memory_call","arguments":{"tool":"memory_call"}}}"#,
                -32602,
            ),
        ] {
            assert_eq!(
                call(req).unwrap().at("error.code").as_i64(),
                Some(code),
                "{req}"
            );
        }
    }
    assert!(f.s().export_objects().unwrap().is_empty());

    let (failed, _) = f.mcp(
        full(),
        "memory_call",
        r#"{"tool":"remember","args":{"body":"synthetic via wrapper"}}"#,
    );
    assert!(!failed);
    let (st, v) = f.post(
        "/mcp",
        r#"{"jsonrpc":"2.0","id":"x","method":"tools/call","params":{"name":"memory_list"}}"#,
    );
    assert_eq!(st, 200, "{v}");
    assert_eq!(v.at("result.structuredContent.total").as_i64(), Some(1));

    assert_eq!(f.get("/ensure").0, 404);
    assert_eq!(f.get("/list?q=%ZZ").0, 400);
    assert_eq!(f.get("/list?q=%FF").0, 400);
    assert_eq!(f.get("/list?q=a&query=b").0, 400);
    assert_eq!(f.get("/list?q=a&q=b").0, 400);
    assert_eq!(f.get("/list?q=+%E4%B8%AD").0, 200);
    assert_eq!(f.post("/remember", "[]").0, 400);
    assert_eq!(f.post("/remember", r#"{"body":"\uD800"}"#).0, 400);
    assert_eq!(json::parse(r#""\uD83D\uDE00""#).unwrap(), Json::from("😀"));
    let huge = "x".repeat(json::MAX_REQUEST_BYTES + 1);
    assert_eq!(f.post("/remember", &huge).0, 413);
}

#[test]
fn missing_anchor_blocks_content_over_http_and_mcp() {
    let mut f = Fixture::new();
    let id = f.create(Prefix::Lt, "synthetic blocked marker", "m1", "ws");
    let anchor = f.s().anchor_path().unwrap().to_owned();
    assert!(anchor.starts_with(f.a.path()));
    assert!(f.d.path().exists());
    // 仅移除本测试隔离目录中的锚点。关闭连接以避免 Windows 文件占用。
    f.s = None;
    std::fs::remove_file(&anchor).unwrap();
    match MemoryStore::open_with_anchor(f.d.path(), f.a.path(), Arc::new(FixedClock)) {
        Ok(s) => {
            f.s = Some(s);
            let (st, v) = f.get(&format!("/get?id={id}"));
            assert_eq!(st, 503, "{v}");
            assert!(!v.to_string().contains("synthetic blocked marker"));
            for route in ["/list", "/recall", "/transcript/search", "/emotion"] {
                assert_eq!(f.get(route).0, 503, "{route}");
            }
            assert_eq!(f.post("/export", "").0, 503);
            assert_eq!(f.get("/health").0, 503);
            let (failed, v) = f.mcp(full(), "memory_get", &format!(r#"{{"id":"{id}"}}"#));
            assert!(failed);
            assert!(!v.to_string().contains("synthetic blocked marker"));
        }
        Err(_) => panic!("existing core behavior reopens with blocked reads"),
    }
}


#[test]
fn atomic_create_in_scope_and_concurrent_revision_conflict_without_caller_serialization() {
    let root = tempfile::TempDir::new().unwrap();
    let anchor = tempfile::TempDir::new().unwrap();
    let mut s1 = console_memory_v2::MemoryStore::open_with_anchor(
        root.path(),
        anchor.path(),
        std::sync::Arc::new(console_memory_v2::SystemClock),
    )
    .unwrap();
    let mut s2 = console_memory_v2::MemoryStore::open_with_anchor(
        root.path(),
        anchor.path(),
        std::sync::Arc::new(console_memory_v2::SystemClock),
    )
    .unwrap();

    // 两个独立连接无需外部串行即可创建带归属的对象（单事务原子写入）
    let c1 = s1
        .create_object_in_scope(
            console_memory_v2::Prefix::Lt,
            "conn1 原子记忆",
            "alice",
            "D:\\work\\demo",
            &console_memory_v2::WriteContext::default(),
        )
        .unwrap();
    let c2 = s2
        .create_object_in_scope(
            console_memory_v2::Prefix::Lt,
            "conn2 原子记忆",
            "alice",
            "D:\\work\\demo",
            &console_memory_v2::WriteContext::default(),
        )
        .unwrap();
    assert_ne!(c1.objects[0].internal_id, c2.objects[0].internal_id);

    // 模拟并发修改：s1 与 s2 同时持有 revision=1，s1 先改到 revision=2，s2 持旧 revision=1 必须原子返回 Conflict
    let id = c1.objects[0].internal_id;
    let u1 = s1
        .update_body_if_revision(
            id,
            Some(1),
            Some(1),
            "conn1 更新正文",
            &console_memory_v2::WriteContext::default(),
        )
        .unwrap();
    assert_eq!(u1.objects[0].content_revision, 2);

    let err = s2
        .update_body_if_revision(
            id,
            Some(1),
            Some(1),
            "conn2 过期写入",
            &console_memory_v2::WriteContext::default(),
        )
        .unwrap_err();
    assert!(matches!(err, console_memory_v2::MemoryError::Conflict(_)));
}


#[test]
fn archived_objects_stay_explicitly_readable_but_leave_ordinary_lists_and_recall() {
    let mut f = Fixture::new();
    let live = f.create(Prefix::St, "synthetic live alpha", "m1", "ws");
    let archived = f.create(Prefix::St, "synthetic archived alpha", "m1", "ws");
    let trashed = f.create(Prefix::St, "synthetic trashed alpha", "m1", "ws");
    let archived_id = f.internal(&archived);
    let trashed_id = f.internal(&trashed);
    console_memory_v2::lane1_vector_model::set_object_archived(f.s(), archived_id, true, 2010).unwrap();
    f.s().delete_object(trashed_id).unwrap();

    let got = f.s().get_object(archived_id).unwrap().unwrap();
    assert_eq!(got.body.as_deref(), Some("synthetic archived alpha"));
    let (status, body) = f.get(&format!("/get?id={archived}"));
    assert_eq!(status, 200, "{body}");

    let hits = f
        .s()
        .recall(&console_memory_v2::RecallQuery {
            member: "m1".into(),
            workspace: Some("ws".into()),
            text: Some("alpha".into()),
            include_cold: true,
            limit: 20,
        })
        .unwrap();
    let recalled: Vec<String> = hits.into_iter().map(|h| h.display_id).collect();
    assert!(recalled.contains(&live), "{recalled:?}");
    assert!(!recalled.contains(&archived), "{recalled:?}");
    assert!(!recalled.contains(&trashed), "{recalled:?}");

    let (status, list) = f.get("/list");
    assert_eq!(status, 200, "{list}");
    let listed = ids(&list, "items");
    assert!(listed.contains(&live), "{listed:?}");
    assert!(!listed.contains(&archived), "{listed:?}");
    assert!(!listed.contains(&trashed), "{listed:?}");
}


#[test]
fn exact_title_get_is_unique_active_scoped_and_keeps_id_lookup() {
    let mut f=Fixture::new();
    let id=f.create(Prefix::St,"\n   synthetic exact title  \nbody", "m1","ws");
    let foreign=f.create(Prefix::St,"synthetic exact title\nprivate other", "m2","ws");
    let cross=f.create(Prefix::St,"synthetic exact title\nprivate workspace", "m1","ws-other");
    let archived=f.create(Prefix::St,"synthetic exact title\narchived body", "m1","ws");
    let inner=f.internal(&archived);
    console_memory_v2::lane1_vector_model::set_object_archived(f.s(),inner,true,2010).unwrap();
    let (status,value)=f.get("/v2/get?title=synthetic%20exact%20title");
    assert_eq!(status,200,"{value}");assert_eq!(value.at("id"),&Json::from(id.as_str()));
    assert_eq!(value.at("title"),&Json::from("synthetic exact title"));
    assert_eq!(f.get("/v2/get?title=synthetic%20exact").0,404);
    assert_eq!(f.get("/v2/get?title=Synthetic%20exact%20title").0,404);
    assert_eq!(f.get("/v2/get?title=%20synthetic%20exact%20title").0,404);
    assert_eq!(f.get("/v2/get").0,400);
    assert_eq!(f.get(&format!("/v2/get?id={id}&title=synthetic%20exact%20title")).0,400);
    assert_eq!(f.get("/v2/get?title=").0,400);
    assert_eq!(f.get(&format!("/v2/get?id={archived}")).0,200);
    assert_eq!(f.get(&format!("/v2/get?id={foreign}")).0,404);
    assert_eq!(f.get(&format!("/v2/get?id={cross}")).0,404);
    let (failed,v)=f.mcp(full(),"memory_get",r#"{"title":"synthetic exact title"}"#);
    assert!(!failed,"{v}");assert_eq!(v.at("id"),&Json::from(id.as_str()));
    let duplicate=f.create(Prefix::Lt,"synthetic exact title\ndifferent body", "m1","ws");
    let (status,v)=f.get("/v2/get?title=synthetic%20exact%20title");assert_eq!(status,409);assert_eq!(v.at("code"),&Json::from("ambiguous-title"));
    assert!(!v.to_string().contains(&id));assert!(!v.to_string().contains(&duplicate));
    let long="a".repeat(83);let short="a".repeat(80);
    let lid=f.create(Prefix::St,&long,"m1","ws");
    let (status,v)=f.get(&format!("/v2/get?title={short}"));assert_eq!(status,200);assert_eq!(v.at("id"),&Json::from(lid.as_str()));
    assert_eq!(f.get(&format!("/v2/get?title={long}")).0,400);
}
