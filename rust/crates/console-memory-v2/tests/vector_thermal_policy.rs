//! Strict synthetic thermal-evidence checks; no production data.
use console_memory_v2::lane1_vector_model::{check_vector_eligibility,init_vector_model_tables,VectorEligibility};
use console_memory_v2::{MemoryStore,Prefix,SystemClock,WriteContext};
use rusqlite::params;
use std::sync::Arc;

fn reason(s:&MemoryStore,id:i64)->&'static str {
    match check_vector_eligibility(s,id).unwrap() {
        VectorEligibility::Eligible{..} => "eligible",
        VectorEligibility::Ineligible{reason} => reason,
    }
}
#[test]
fn migrated_high_importance_without_exact_thermal_evidence_is_not_hot() {
    let dir=tempfile::tempdir().unwrap();
    let mut s=MemoryStore::open_with_anchor(dir.path().join("data"),dir.path().join("anchor"),Arc::new(SystemClock)).unwrap();
    let obj=s.create_object_in_scope(Prefix::Lt,"synthetic migrated thermal","alice","ws-a",&WriteContext::default()).unwrap().objects.remove(0);
    let id=obj.internal_id;
    init_vector_model_tables(&s).unwrap();
    // Emulate a pre-projection legacy import, not a new normal scoped write: the
    // latter now correctly creates authoritative heat/state witnesses.
    s.core().execute("DELETE FROM lane1_heat WHERE object_internal_id=?1",[id]).unwrap();
    s.core().execute("DELETE FROM lane1_importance WHERE object_internal_id=?1",[id]).unwrap();
    s.core().execute("DELETE FROM lane1_cold_state WHERE object_internal_id=?1",[id]).unwrap();
    s.core().execute("UPDATE content_objects SET heat=0 WHERE internal_id=?1",[id]).unwrap();
    // Exact synthetic legacy source mapping; zero current heat represents unknown import.
    s.core().execute("INSERT INTO offline_id_map(source_db,item_type,member,workspace,old_id,new_internal_id,new_display_id)
        VALUES('fixture','LT','alice','ws-a','synthetic-old',?1,?2)",params![id,obj.display_id]).unwrap();
    s.core().execute("INSERT INTO lane1_importance(object_internal_id,importance) VALUES(?1,5)",[id]).unwrap();
    assert_eq!(reason(&s,id),"unknown_thermal_state");
    s.core().execute("INSERT INTO lane1_heat(object_internal_id,updated_at_ms,last_heat) VALUES(?1,1000,0.0)",[id]).unwrap();
    assert_eq!(reason(&s,id),"unknown_thermal_state");
    s.core().execute("INSERT INTO lane1_cold_state(object_internal_id,is_cold) VALUES(?1,1)",[id]).unwrap();
    assert_eq!(reason(&s,id),"inconsistent_thermal_state");
    s.core().execute("UPDATE lane1_cold_state SET is_cold=0 WHERE object_internal_id=?1",[id]).unwrap();
    // Known 5, even heat=0, is not auto-cold.
    assert_eq!(reason(&s,id),"eligible");
    s.core().execute("UPDATE lane1_heat SET last_heat=0.5 WHERE object_internal_id=?1",[id]).unwrap();
    assert_eq!(reason(&s,id),"inconsistent_thermal_state");
    s.core().execute("UPDATE lane1_heat SET last_heat=0.0 WHERE object_internal_id=?1",[id]).unwrap();
    s.core().execute("UPDATE lane1_importance SET importance=3 WHERE object_internal_id=?1",[id]).unwrap();
    assert_eq!(reason(&s,id),"long_term_cold");
    s.set_heat(id,0.1).unwrap();
    assert_eq!(reason(&s,id),"long_term_cold","a cold memory must reach 20% before reheating");
    s.core().execute("UPDATE lane1_cold_state SET is_cold=1 WHERE object_internal_id=?1",[id]).unwrap();
    assert_eq!(reason(&s,id),"long_term_cold");
    s.set_heat(id,0.3).unwrap();
    // Explicitly inject contradictory persisted marker after authoritative reheat.
    s.core().execute("UPDATE lane1_cold_state SET is_cold=1 WHERE object_internal_id=?1",[id]).unwrap();
    s.core().execute("UPDATE lane1_heat SET last_heat=0.3 WHERE object_internal_id=?1",[id]).unwrap();
    assert_eq!(reason(&s,id),"inconsistent_thermal_state");
    s.core().execute("UPDATE lane1_cold_state SET is_cold=0 WHERE object_internal_id=?1",[id]).unwrap();
    assert_eq!(reason(&s,id),"eligible");
    let unproven=s.create_object_in_scope(Prefix::Lt,"synthetic new low heat","alice","ws-a",&WriteContext::default()).unwrap().objects.remove(0).internal_id;
    assert_eq!(reason(&s,unproven),"eligible","fresh scoped write is positively initialized");
    s.set_heat(unproven,0.01).unwrap();
    assert_eq!(reason(&s,unproven),"long_term_cold");
    s.core().execute("DELETE FROM lane1_heat WHERE object_internal_id=?1",[unproven]).unwrap();
    assert_eq!(reason(&s,unproven),"unknown_thermal_state");
}

#[test]
fn verified_user_global_shared_hot_lt_eligible_but_unproven_global_is_not() {
    let dir=tempfile::tempdir().unwrap();
    let mut s=MemoryStore::open_with_anchor(dir.path().join("data"),dir.path().join("anchor"),Arc::new(SystemClock)).unwrap();
    let id=s.create_object_in_scope(Prefix::Lt,"synthetic global shared LT","shared","",&WriteContext::default()).unwrap().objects.remove(0).internal_id;
    init_vector_model_tables(&s).unwrap();
    assert_eq!(reason(&s,id),"unresolved_scope");
    console_memory_v2::recall_service_scope::register_legacy_shared_scope(&s,id,"","user-global","alice","exact synthetic shared visibility proof").unwrap();
    assert_eq!(reason(&s,id),"eligible");
    s.set_heat(id,0.01).unwrap();
    assert_eq!(reason(&s,id),"long_term_cold");
    s.set_heat(id,0.3).unwrap();
    assert_eq!(reason(&s,id),"eligible");
    s.core().execute("UPDATE memory_shared_scope SET evidence_ref='' WHERE object_internal_id=?1",[id]).unwrap();
    assert_eq!(reason(&s,id),"unresolved_scope");
}
