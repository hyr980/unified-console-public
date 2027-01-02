use super::*;
use crate::lane1_vector_model as vm;

fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

// Deterministic power iteration on centered vectors, deflating each principal axis.
fn project(v: &[Vec<f32>]) -> Vec<[f32; 3]> {
    let n = v.len();
    let mut out = vec![[0.; 3]; n];
    if n < 2 {
        return out;
    }
    let mut residual = v.to_vec();
    let mut mean = vec![0.; v[0].len()];
    for r in v {
        for (x, y) in mean.iter_mut().zip(r) {
            *x += y / n as f32
        }
    }
    for r in &mut residual {
        for (x, y) in r.iter_mut().zip(&mean) {
            *x -= y
        }
    }
    for k in 0..3 {
        let mut axis = residual
            .iter()
            .max_by(|a, b| dot(a, a).total_cmp(&dot(b, b)))
            .unwrap()
            .clone();
        for _ in 0..10 {
            let mut next = vec![0.; axis.len()];
            for r in &residual {
                let w = dot(&axis, r);
                for (x, y) in next.iter_mut().zip(r) {
                    *x += w * y
                }
            }
            let norm = dot(&next, &next).sqrt();
            if norm < 1e-9 {
                return out;
            }
            for x in &mut next {
                *x /= norm
            }
            axis = next;
        }
        for (r, p) in residual.iter_mut().zip(&mut out) {
            p[k] = dot(r, &axis);
            for (x, y) in r.iter_mut().zip(&axis) {
                *x -= p[k] * y
            }
        }
    }
    out
}

pub(super) fn read(adapter: &CompatAdapter<'_>) -> A<Json> {
    layout(adapter.store, adapter.scoped_live_objects()?)
}

pub(super) fn desktop_graph(adapter:&CompatAdapter<'_>)->A<Json>{
    let mut objects=Vec::new();
    let mut items=Vec::new();
    let mut permanent=Vec::new();
    for o in adapter.scoped_live_objects()?{
        match o.prefix {
            Prefix::Pm=>permanent.push(adapter.object_json(&o)?),
            Prefix::Lt=>{items.push(adapter.object_json(&o)?);objects.push(o)},
            _=>{}
        }
    }
    let mut graph=match layout(adapter.store,objects){
        Ok(data)=>data,
        Err(e) if e.code=="index-unavailable" || e.code=="graph-limit"=>obj!{"ok"=>true,"points"=>Vec::<Json>::new(),"projectionError"=>e.message},
        Err(e)=>return Err(e),
    };
    graph.set("items",items);
    graph.set("permanent",permanent);
    Ok(graph)
}

fn layout(store: &MemoryStore, objects: Vec<ContentObject>) -> A<Json> {
    let index = if crate::recall_service_scope::table(store, "lane1_embedding_index_state")? {
        store.core().query_row("SELECT fingerprint FROM lane1_embedding_index_state WHERE id=1 AND provider='directml' AND dim=1024",[],|row|row.get::<_,String>(0)).optional()?
    } else {
        None
    };
    let Some(fingerprint) = index else {
        return Err(err(409, "index-unavailable", "暂无 DirectML 1024 维索引"));
    };
    let mut stmt=store.core().prepare("SELECT vector FROM lane1_unified_vectors WHERE object_internal_id=?1 AND prefix='LT' AND content_hash=?2 AND fingerprint=?3 AND dim=1024 AND length(vector)=4096")?;
    let mut ids = Vec::new();
    let mut vectors = Vec::new();
    for o in objects {
        if o.prefix != Prefix::Lt {
            continue;
        }
        if !matches!(
            vm::check_vector_eligibility_initialized(store, o.internal_id)?,
            vm::VectorEligibility::Eligible { .. }
        ) {
            continue;
        };
        let hash =
            vm::sha1_hex(format!("LT\0{}", o.body.as_deref().unwrap_or_default()).as_bytes());
        let blob: Option<Vec<u8>> = stmt
            .query_row(rusqlite::params![o.internal_id, hash, &fingerprint], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(blob) = blob else { continue };
        let mut v = vm::unpack_f32(&blob);
        let norm = dot(&v, &v).sqrt();
        if !norm.is_finite() || norm < 1e-6 {
            continue;
        }
        for x in &mut v {
            *x /= norm
        }
        if ids.len() >= 10000 {
            return Err(err(422, "graph-limit", "可投影记录超过一万条"));
        }
        ids.push(o.display_id);
        vectors.push(v);
    }
    let xyz = project(&vectors);
    let mut order: Vec<_> = (0..ids.len()).collect();
    order.sort_by(|&a, &b| xyz[a][0].total_cmp(&xyz[b][0]));
    let mut points = Vec::new();
    // Bound candidate cost for large libraries. Edge weights always use original cosine.
    for (pos, &i) in order.iter().enumerate() {
        let mut neighbors: Vec<_> = order[pos.saturating_sub(64)..pos]
            .iter()
            .map(|&j| (j, dot(&vectors[i], &vectors[j])))
            .filter(|(_, w)| *w >= 0.55)
            .collect();
        neighbors.sort_by(|a, b| b.1.total_cmp(&a.1));
        let links = neighbors
            .into_iter()
            .take(3)
            .map(|(j, w)| obj! {"id"=>&ids[j],"weight"=>w.min(1.) as f64})
            .collect::<Vec<_>>();
        points.push(
            obj! {"id"=>&ids[i],"xyz"=>xyz[i].map(|x|Json::from(x as f64)).to_vec(),"links"=>links},
        );
    }
    Ok(obj! {"ok"=>true,"points"=>points})
}

#[test]
fn centered_projection() {
    assert_eq!(project(&[vec![1., 0.]]), vec![[0.; 3]]);
    let p = project(&[vec![1., 0.], vec![1., 0.], vec![0., 1.]]);
    assert_eq!(p[0], p[1]);
    assert!((p[0][0] - p[2][0]).abs() > 1.4);
    assert!(p.iter().flatten().all(|x| x.is_finite()));
}
