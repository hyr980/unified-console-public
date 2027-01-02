//! Physical live-vector removal on soft delete, archived and cold; synthetic rows only.
//! Deliberately not an inference test. Clearing deleted in the fixture simulates a future
//! authorized restore transition and must not resurrect the former vector.
use console_memory_v2::lane1_vector_model::{self as vm,VectorEligibility};
use console_memory_v2::{MemoryStore,Prefix,SystemClock,WriteContext};
use rusqlite::params;
use std::sync::Arc;

fn n(s:&MemoryStore,id:i64)->i64 {
    s.core().query_row("SELECT COUNT(*) FROM lane1_unified_vectors WHERE object_internal_id=?1",[id],|r|r.get(0)).unwrap()
}
fn seed(s:&mut MemoryStore,body:&str)->i64 {
    let id=s.create_object_in_scope(Prefix::Lt,body,"alice","ws",&WriteContext::default()).unwrap().objects[0].internal_id;
    s.set_heat(id,1.0).unwrap();
    s.core().execute("INSERT INTO lane1_unified_vectors(object_internal_id,prefix,content_hash,fingerprint,dim,vector,updated_at_ms)
      VALUES(?1,'LT','synthetic-hash','synthetic-fingerprint',1,?2,10)",params![id,1.0f32.to_le_bytes().to_vec()]).unwrap();
    id
}
#[test]
fn soft_delete_releases_vector_without_forgetting_or_resurrecting() {
    let dir=tempfile::tempdir().unwrap();
    let mut s=MemoryStore::open_with_anchor(dir.path().join("data"),dir.path().join("anchor"),Arc::new(SystemClock)).unwrap();
    vm::init_vector_model_tables(&s).unwrap();
    let id=seed(&mut s,"synthetic reversible delete");
    let archived=seed(&mut s,"synthetic archived");
    let cold=seed(&mut s,"synthetic cold");
    let revision=seed(&mut s,"synthetic revision guarded delete");
    assert_eq!(n(&s,id),1);
    s.delete_object(id).unwrap();
    assert_eq!(n(&s,id),0,"soft delete must physically remove active vector");
    assert!(!s.is_forgotten(id).unwrap(),"soft delete must not create tombstone");
    assert!(s.get_object(id).unwrap().unwrap().body.is_some());
    assert_eq!(vm::check_vector_eligibility(&s,id).unwrap(),VectorEligibility::Ineligible{reason:"deleted"});
    s.delete_object_if_revision(revision,None,None).unwrap();
    assert_eq!(n(&s,revision),0);
    assert!(!s.is_forgotten(revision).unwrap());
    // Storage-level simulated restore transition; does not promise a public restore endpoint.
    s.core().execute("UPDATE content_objects SET deleted=0 WHERE internal_id=?1",[id]).unwrap();
    assert_eq!(n(&s,id),0,"restore must not resurrect vector");
    assert!(vm::query_unified_vector(&s,id).unwrap().is_none());
    assert!(matches!(vm::check_vector_eligibility(&s,id).unwrap(),VectorEligibility::Eligible{..}));
    vm::set_object_archived(&s,archived,true,100).unwrap();
    assert_eq!(n(&s,archived),0);
    assert_eq!(vm::check_vector_eligibility(&s,archived).unwrap(),VectorEligibility::Ineligible{reason:"archived"});
    assert!(!s.is_forgotten(archived).unwrap());
    s.set_heat(cold,0.01).unwrap();
    assert_eq!(n(&s,cold),0);
    assert_eq!(vm::check_vector_eligibility(&s,cold).unwrap(),VectorEligibility::Ineligible{reason:"long_term_cold"});
}
