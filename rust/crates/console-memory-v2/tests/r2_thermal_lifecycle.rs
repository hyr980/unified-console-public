
use std::sync::{Arc,atomic::{AtomicI64,Ordering}};
use console_memory_v2::{Clock,MemoryStore,Prefix,WriteContext,Temperature,RecallQuery};
use console_memory_v2::recall_ext::{RecallExt,RecallScope,RecallPolicy,ExtendedRecallQuery,CustomVector};
use console_memory_v2::compat::{CompatAdapter,CompatCaller,HttpRequest};
use console_memory_v2::compat::json::{self,Json};
use tempfile::TempDir;

const NOW: i64=1_798_770_907_000;
const MEMBER:&str="alice";
const WORKSPACE:&str="synthetic-thermal";
struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self)->i64 { self.0.load(Ordering::Relaxed) }
}
struct Fixture { store: MemoryStore, _d: TempDir, _a: TempDir, clock: Arc<TestClock> }
impl Fixture {
    fn new()->Self {
        let d=TempDir::new().unwrap(); let a=TempDir::new().unwrap();
        let clock=Arc::new(TestClock(AtomicI64::new(NOW)));
        let store=MemoryStore::open_with_anchor(d.path(),a.path(),clock.clone()).unwrap();
        Self{store,_d:d,_a:a,clock}
    }
    fn fresh(&mut self, p:Prefix, body:&str)->i64 {
        self.store.create_object_in_scope(p,body,MEMBER,WORKSPACE,&WriteContext::default()).unwrap().objects[0].internal_id
    }
    fn unknown(&mut self,body:&str)->i64{
        let id=self.store.create_object(Prefix::Lt,body,&WriteContext::default()).unwrap().objects[0].internal_id;
        self.store.register_layer_scope(id,MEMBER,WORKSPACE).unwrap(); id
    }
    fn temp(&self,id:i64)->Temperature {self.store.long_term_temperature(id).unwrap().unwrap()}
    fn hits(&self, include_cold: bool)->Vec<i64> {
        self.store.recall(&RecallQuery{member:MEMBER.into(),workspace:Some(WORKSPACE.into()),text:Some("thermal".into()),include_cold,limit:20}).unwrap().into_iter().map(|x|x.internal_id).collect()
    }
    fn http(&mut self,target:&str)->Json {
        let caller=CompatCaller::read_only(MEMBER, WORKSPACE).unwrap();
        let res=CompatAdapter::new(&mut self.store,caller).handle_http(HttpRequest{method:"GET",target,body:""});
        assert_eq!(res.status,200,"{}",res.body); json::parse(&res.body).unwrap()
    }
}
#[test]
fn hysteresis_new_thermal_evidence_and_compat_labels_match() {
    let mut f=Fixture::new();
    let id=f.fresh(Prefix::Lt,"thermal known");
    let versions=f.store.version_count(id).unwrap();
    assert_eq!(f.temp(id),Temperature::Hot);
    for (heat, expected) in [(0.05,Temperature::Hot),(0.049,Temperature::Cold),(0.199,Temperature::Cold),(0.20,Temperature::Hot),(0.06,Temperature::Hot)] {
        f.store.set_heat(id,heat).unwrap();
        assert_eq!(f.temp(id),expected);
        assert_eq!(f.hits(false).contains(&id),expected==Temperature::Hot);
        assert!(f.hits(true).contains(&id));
    }
    let scope=RecallScope::new(MEMBER,Some(WORKSPACE));
    f.store.set_memory_importance(&scope,id,4).unwrap();
    f.store.set_heat(id,0.01).unwrap();
    assert_eq!(f.temp(id),Temperature::Hot);
    assert_eq!(f.store.version_count(id).unwrap(),versions);
    let disp=f.store.get_object(id).unwrap().unwrap().display_id;
    let j=f.http(&format!("/get?id={disp}"));
    assert_eq!(j.at("temperature").as_str(),Some("hot"));
}
#[test]
fn unknown_migration_placeholder_cannot_become_hot_cold_or_vector_evidence() {
    let mut f=Fixture::new(); let id=f.unknown("thermal unknown");
    let scope=RecallScope::new(MEMBER,Some(WORKSPACE));
    f.store.set_memory_importance(&scope,id,5).unwrap();
    assert_eq!(f.temp(id),Temperature::Unknown);
    assert!(!f.hits(false).contains(&id));
    assert!(f.hits(true).contains(&id));
    let disp=f.store.get_object(id).unwrap().unwrap().display_id;
    let j=f.http(&format!("/get?id={disp}"));
    assert_eq!(j.at("temperature").as_str(),Some("unknown"));
    assert!(matches!(j.at("heat"),Json::Null));
    let p=RecallPolicy::default();
    f.store.maintain_recall(&scope,NOW,&p).unwrap();
    assert_eq!(f.temp(id),Temperature::Unknown);
    assert!(f.store.set_recall_vector(&scope,id,&CustomVector{space:"thermal-test".into(),values:vec![1.0]}).is_err());
    let hits=f.store.recall_extended(&ExtendedRecallQuery::new(scope.clone(),Some("thermal")),NOW,&p).unwrap();
    assert!(!hits.iter().any(|x| x.hit.internal_id==id));
    f.store.set_heat(id,0.12).unwrap(); // deliberate operator value -> evidence
    assert_eq!(f.temp(id),Temperature::Hot);
    f.store.core().execute("UPDATE content_objects SET heat=.01 WHERE internal_id=?1",[id]).unwrap();
    assert_eq!(f.temp(id),Temperature::Unknown);
}
#[test]
fn short_term_active_hours_decay_only_verified_fresh_state() {
    let mut f=Fixture::new();
    let id=f.fresh(Prefix::St,"thermal short");
    let ep=f.fresh(Prefix::Ep,"thermal episode");
    let scope=RecallScope::new(MEMBER,Some(WORKSPACE)); let p=RecallPolicy::default();
    assert_eq!(f.store.get_object(id).unwrap().unwrap().heat,1.);
    assert_eq!(f.store.long_term_temperature(ep).unwrap(),None);
    // 180 active local hour starts; no activity for the initial wall interval.
    let hour=3_600_000i64;
    f.clock.0.store(NOW+10*hour,Ordering::Relaxed);
    let r=f.store.maintain_recall(&scope,NOW+10*hour,&p).unwrap();
    assert!(r.pending_consolidation.is_empty());
    assert_eq!(f.store.get_object(id).unwrap().unwrap().heat,1.);
    for n in 11..=190 {
        f.clock.0.store(NOW+n*hour,Ordering::Relaxed);
        f.store.record_memory_activity().unwrap();
    }
    let r=f.store.maintain_recall(&scope,NOW+190*hour,&p).unwrap();
    assert!(r.pending_consolidation.contains(&id));
    assert!((f.store.get_object(id).unwrap().unwrap().heat-0.25).abs()<1e-9);
    assert_eq!(f.store.get_object(ep).unwrap().unwrap().heat,0.);
}


#[test]
fn fresh_scope_maintenance_queue_reacts_to_heat_and_promotion_atomically() {
    let mut f=Fixture::new();
    let st=f.fresh(Prefix::St,"thermal fresh");
    let id=f.unknown("thermal imported unknown");
    use console_memory_v2::lane2_maint::get_memory_review_state;
    let before=get_memory_review_state(&f.store,st).unwrap().unwrap();
    assert_eq!(before.member,MEMBER);
    assert_eq!(before.workspace,WORKSPACE);
    assert!(!before.consolidation_eligible);
    assert_eq!(before.last_reviewed_at_ms,None);
    assert!(get_memory_review_state(&f.store,id).unwrap().is_none());
    f.store.set_heat(st,0.20).unwrap();
    let queued=get_memory_review_state(&f.store,st).unwrap().unwrap();
    assert!(queued.consolidation_eligible);
    assert_eq!(queued.consolidation_queued_at_ms,Some(NOW));
    assert!(f.store.set_heat(st,f64::NAN).is_err());
    assert_eq!(f.store.get_object(st).unwrap().unwrap().heat,0.20);
    let scope=RecallScope::new(MEMBER,Some(WORKSPACE));
    f.store.access_memory(&scope,st,NOW,&RecallPolicy::default()).unwrap();
    assert!(!get_memory_review_state(&f.store,st).unwrap().unwrap().consolidation_eligible);
    f.store.set_heat(st,0.20).unwrap();
    let old=f.store.get_object(st).unwrap().unwrap().display_id;
    let new=f.store.promote(st,Prefix::Lt).unwrap();
    assert_eq!(f.store.resolve_display_id(&old).unwrap(),Some(st));
    assert_eq!(f.store.resolve_display_id(&new).unwrap(),Some(st));
    assert_eq!(f.temp(st),Temperature::Hot);
    let state=get_memory_review_state(&f.store,st).unwrap().unwrap();
    assert!(!state.consolidation_eligible);
    assert_eq!(state.consolidation_queued_at_ms,None);
    let layer:String=f.store.core().query_row(
        "SELECT layer FROM memory_layer_scope WHERE object_internal_id=?1",[st],|r|r.get(0)
    ).unwrap();
    assert_eq!(layer,"long_term");
}


#[test]
fn formal_episode_review_transaction_failure_never_orphans_memory_or_eligibility() {
    use console_memory_v2::lane1_topic_event::{
        create_episodic_draft,get_episodic_draft,review_episodic_draft,EpisodicDraftInput,DraftReviewDecision,DraftStatus,
    };
    use console_memory_v2::lane2_maint::get_memory_review_state;
    let mut f=Fixture::new();
    f.fresh(Prefix::Lt,"thermal sentinel");
    let draft=create_episodic_draft(&f.store,&EpisodicDraftInput{
        owner_member:MEMBER.into(),workspace:WORKSPACE.into(),title:"synthetic episode".into(),
        body:"synthetic actual approval".into(),cues:vec!["thermal".into()],
        source_refs:vec![],emotion_snapshot:None,
    },NOW).unwrap();
    let tables=["content_objects","versions","commits","memory_layer_scope","lane1_episodic_meta","lane2_memory_review_state"];
    let count=|s:&MemoryStore,table:&str|->i64 {
        s.core().query_row(&format!("SELECT COUNT(*) FROM {table}"),[],|r|r.get(0)).unwrap()
    };
    let before:Vec<_>=tables.iter().map(|t|count(&f.store,t)).collect();
    f.store.core().execute_batch("CREATE TRIGGER inject_ep_approval_failure BEFORE UPDATE ON lane1_episodic_drafts
        WHEN NEW.status='approved' BEGIN SELECT RAISE(ABORT,'synthetic fault'); END;").unwrap();
    assert!(review_episodic_draft(&mut f.store,draft.draft_id,"maintainer",DraftReviewDecision::Approve{note:None},
        &WriteContext::default(),NOW).is_err());
    let after:Vec<_>=tables.iter().map(|t|count(&f.store,t)).collect();
    assert_eq!(before,after);
    let pending=get_episodic_draft(&f.store,draft.draft_id).unwrap().unwrap();
    assert_eq!(pending.status,DraftStatus::Draft);assert_eq!(pending.formal_object_id,None);
    f.store.core().execute_batch("DROP TRIGGER inject_ep_approval_failure;").unwrap();
    // A second later-stage fault also rolls back review status. No draft
    // status commit, object, metadata, version or receipt can survive alone.
    f.store.core().execute_batch("CREATE TRIGGER inject_ep_registration_failure BEFORE INSERT ON lane2_memory_review_state
        WHEN EXISTS(SELECT 1 FROM content_objects WHERE internal_id=NEW.memory_internal_id AND prefix='EP')
        BEGIN SELECT RAISE(ABORT,'synthetic registration fault'); END;").unwrap();
    assert!(review_episodic_draft(&mut f.store,draft.draft_id,"maintainer",DraftReviewDecision::Approve{note:None},
        &WriteContext::default(),NOW).is_err());
    assert_eq!(before,tables.iter().map(|t|count(&f.store,t)).collect::<Vec<_>>());
    assert_eq!(get_episodic_draft(&f.store,draft.draft_id).unwrap().unwrap().status,DraftStatus::Draft);
    f.store.core().execute_batch("DROP TRIGGER inject_ep_registration_failure;").unwrap();
    let approved=review_episodic_draft(&mut f.store,draft.draft_id,"maintainer",DraftReviewDecision::Approve{note:None},
        &WriteContext::default(),NOW).unwrap();
    assert_eq!(approved.status,DraftStatus::Approved);
    let id=approved.formal_object_id.unwrap();
    let state=get_memory_review_state(&f.store,id).unwrap().unwrap();
    assert_eq!(state.member,MEMBER);assert_eq!(state.workspace,WORKSPACE);
    assert!(!state.consolidation_eligible);assert_eq!(state.last_reviewed_at_ms,None);
    assert_eq!(count(&f.store,"lane1_episodic_meta"),before[4]+1);
    assert!(review_episodic_draft(&mut f.store,draft.draft_id,"maintainer",DraftReviewDecision::Approve{note:None},
        &WriteContext::default(),NOW).is_err());
}

