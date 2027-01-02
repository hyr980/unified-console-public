// SPDX-License-Identifier: GPL-3.0-only
use console_memory_v2::{MemoryStore,Prefix,SystemClock,WriteContext};
use console_memory_v2::compat::{desktop_request,CompatAdapter,CompatCaller,HttpRequest,json::{self,Json}};
use tempfile::TempDir;
use std::sync::Arc;
fn get(s:&mut MemoryStore,id:&str)->Json{
    let r=desktop_request(s,HttpRequest{method:"GET",target:&format!("/v2/get?id={id}"),body:""});
    assert_eq!(r.status,200,"{}",r.body);json::parse(&r.body).unwrap()
}
fn create(s:&mut MemoryStore,p:Prefix,body:&str)->(i64,String){
 let o=s.create_object(p,body,&WriteContext::default()).unwrap().objects.remove(0);
 s.register_layer_scope(o.internal_id,"alice","synthetic").unwrap();(o.internal_id,o.display_id)
}
#[test]
fn desktop_event_episode_metadata_is_native_and_scoped(){
 let d=TempDir::new().unwrap();let a=TempDir::new().unwrap();
 let mut s=MemoryStore::open_with_anchor(d.path(),a.path(),Arc::new(SystemClock)).unwrap();
 console_memory_v2::lane1_topic_event::init_topic_event_tables(&s).unwrap();
 let (_,parent)=create(&mut s,Prefix::Ev,"parent body");
 let (_,event)=create(&mut s,Prefix::Ev,"body line, not true title");
 s.core().execute("INSERT INTO lane1_event_anchors(display_id,title,summary,event_time_ms,workspace,created_by,created_at_ms) VALUES(?1,'Parent','parent summary',100,'synthetic','alice',101)",[&parent]).unwrap();
 let pid=s.core().last_insert_rowid();
 s.core().execute("INSERT INTO lane1_event_anchors(display_id,title,summary,event_time_ms,workspace,created_by,created_at_ms) VALUES(?1,'True title','Native summary',102,'synthetic','alice',103)",[&event]).unwrap();
 let eid=s.core().last_insert_rowid();
 s.core().execute("INSERT INTO lane1_event_parents(child_event_id,parent_event_id,linked_at_ms,source_evidence_ref) VALUES(?1,?2,104,'synthetic')",rusqlite::params![eid,pid]).unwrap();
 let row=get(&mut s,&event);
 assert_eq!(row.at("title").as_str(),Some("True title"));
 assert_eq!(row.at("eventSummary").as_str(),Some("Native summary"));
 assert_eq!(row.at("eventTimeMs").as_i64(),Some(102));
 assert_eq!(row.at("parentEventId").as_str(),Some(parent.as_str()));
 assert!(row.get("cues").is_none());
 let (epid,ep)=create(&mut s,Prefix::Ep,"episode body");
 s.core().execute("INSERT INTO lane1_episodic_meta(object_internal_id,owner_member,title,cues,source_refs,emotion_snapshot,is_formal,created_at_ms) VALUES(?1,'alice','Episode title','one'||char(10)||'two','legacy references','{\"label\":\"calm\"}',1,105)",[epid]).unwrap();
 let ep_row=get(&mut s,&ep);
 assert_eq!(ep_row.at("title").as_str(),Some("Episode title"));
 assert_eq!(ep_row.at("cues").as_array().unwrap(),&vec![Json::from("one"),Json::from("two")]);
 assert_eq!(ep_row.at("emotionSnapshot.label").as_str(),Some("calm"));
 assert!(ep_row.get("sourceRefs").is_none());
 let original=CompatAdapter::new(&mut s,CompatCaller::read_only("alice","synthetic").unwrap()).handle_http(HttpRequest{method:"GET",target:&format!("/v2/get?id={ep}"),body:""});
 assert_eq!(original.status,200);let original=json::parse(&original.body).unwrap();assert!(original.get("emotionSnapshot").is_none());assert!(original.get("cues").is_none());

 // Legacy event summary is cues_json only when an exact migration projection
 // exists; a JSON-looking native summary remains ordinary prose.
 let (mid,mig)=create(&mut s,Prefix::Ev,"migrated body");
 s.core().execute_batch("CREATE TABLE IF NOT EXISTS lane4_read_projection(source_db TEXT NOT NULL,source_table TEXT NOT NULL,old_id TEXT NOT NULL,projection_kind TEXT NOT NULL,target_internal_id INTEGER NOT NULL,state TEXT NOT NULL,detail TEXT NOT NULL,PRIMARY KEY(source_db,source_table,old_id,projection_kind,target_internal_id))").unwrap();
 s.core().execute("INSERT INTO lane1_event_anchors(display_id,title,summary,event_time_ms,workspace,created_by,created_at_ms) VALUES(?1,'Migrated title','[\"cue-1\",\"cue-2\"]',106,'synthetic','alice',107)",[&mig]).unwrap();
 let native=get(&mut s,&mig);
 assert_eq!(native.at("eventSummary").as_str(),Some("[\"cue-1\",\"cue-2\"]"));
 assert!(native.get("cues").is_none());
 s.core().execute("INSERT INTO lane4_read_projection VALUES('mem','event_anchors','legacy-ev','event',?1,'materialized','synthetic')",[mid]).unwrap();
 let legacy=get(&mut s,&mig);
 assert_eq!(legacy.at("cues").as_array().unwrap(),&vec![Json::from("cue-1"),Json::from("cue-2")]);
 assert!(legacy.get("eventSummary").is_none());
 s.core().execute("UPDATE lane1_episodic_meta SET cues='[\"legacy-cue\"]' WHERE object_internal_id=?1",[epid]).unwrap();
 s.core().execute("INSERT INTO lane4_read_projection VALUES('mem','episodic_items','legacy-ep','episodic',?1,'materialized','synthetic')",[epid]).unwrap();
 assert_eq!(get(&mut s,&ep).at("cues").as_array().unwrap(),&vec![Json::from("legacy-cue")]);
 s.core().execute("UPDATE lane1_event_anchors SET workspace='wrong' WHERE event_id=?1",[pid]).unwrap();
 assert!(get(&mut s,&event).get("parentEventId").is_none());
}
