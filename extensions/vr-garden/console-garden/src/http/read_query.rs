//! 合并单查询（`ReadQuery::Query`）的实现（2026-12-16）。
//!
//! 一次调用按 `fields` 取回多项现场；不传 `fields` 返回默认全套**文本**现场。
//! 图片项 `view`/`map`/`board` 放进 `fields` 时，组合图统一放 `payload.images`
//! （`{ "view": {data,mimeType}, "map": {…}, "board": {…} }`），MCP 侧抽成多块标准
//! image content。规则正本（听觉范围、发牌、渲染）都在各自模块，这里只做汇总。

use serde_json::{json, Value};

use crate::protocol::{QueryPayload, ReadPayload, ReadResponse};
use crate::store::Store;
use super::state::AppState;

/// 默认全套文本现场（不传 fields 时）。
pub const DEFAULT_FIELDS: &[&str] = &[
    "nearby",
    "places",
    "seats",
    "interactables",
    "history",
    "motion_index",
    "board",
    "cards",
];

/// 全部可选 fields（顺序即报错文案里的清单）。
pub const ALL_FIELDS: &[&str] = &[
    "nearby",
    "places",
    "seats",
    "interactables",
    "history",
    "motion_index",
    "view",
    "board",
    "map",
    "cards",
];

/// `ReadQuery::Query` 的参数（与 protocol 对齐）。
#[derive(Debug, Clone, Default)]
pub struct QueryArgs {
    pub fields: Option<Vec<String>>,
    pub radius_m: Option<f64>,
    pub limit: Option<u32>,
    pub history_limit: Option<u32>,
    pub since_seq: Option<u64>,
    pub query: Option<String>,
    pub view_request_id: Option<String>,
}

/// 执行合并单查询，返回完整 `ReadResponse`（错误时返回 `(状态码类别, 文案)`）。
pub(super) fn run_query(
    st: &AppState,
    scenes: &mut std::collections::HashMap<String, super::state::SceneRuntime>,
    store: &mut Store,
    run_id: &str,
    character_id: &str,
    args: &QueryArgs,
) -> Result<ReadResponse, String> {
    let requested: Vec<String> = match &args.fields {
        Some(v) => {
            if v.is_empty() {
                return Err("fields 不能是空数组；要默认全套请不传 fields".into());
            }
            let mut out: Vec<String> = Vec::new();
            for f in v {
                let s = f.trim().to_ascii_lowercase();
                if s.is_empty() {
                    continue;
                }
                if !ALL_FIELDS.contains(&s.as_str()) {
                    return Err(format!(
                        "不认识的 fields 项：{s}（可用：{}）",
                        ALL_FIELDS.join(" / ")
                    ));
                }
                if !out.contains(&s) {
                    out.push(s);
                }
            }
            if out.is_empty() {
                return Err("fields 不能是空数组；要默认全套请不传 fields".into());
            }
            out
        }
        _ => DEFAULT_FIELDS.iter().map(|s| s.to_string()).collect(),
    };

    let radius = args
        .radius_m
        .filter(|r| r.is_finite() && *r > 0.0)
        .unwrap_or(30.0);
    let history_limit = args
        .history_limit
        .or(args.limit)
        .unwrap_or(10);
    let list_limit = args.limit;

    let map = crate::map_render::load_scene_map(&st.data_dir);
    let mut payload = QueryPayload::default();
    payload.fields = requested.clone();
    let mut images = serde_json::Map::new();
    let mut pending: Option<Value> = None;

    // ── nearby：自己与在场的人（位置/朝向/姿态/距离） ────────────────────
    if requested.iter().any(|f| f == "nearby") {
        let (player, chars, present): (crate::protocol::Vec3, Vec<crate::protocol::CharacterState>, Vec<String>) = {
            let rt = scenes.get(run_id).expect("run exists");
            let present = rt
                .scene
                .present
                .iter()
                .filter(|(_, p)| **p)
                .map(|(k, _)| k.clone())
                .collect();
            (rt.scene.player_position(), rt.scene.snapshot.characters.clone(), present)
        };
        let me = chars.iter().find(|c| c.character_id == character_id);
        let self_view = me.map(|c| {
            json!({
                "characterId": c.character_id,
                "position": { "x": c.transform.position.x, "y": c.transform.position.y, "z": c.transform.position.z },
                "yaw": c.transform.yaw,
                "posture": c.posture,
                "seatId": c.seat_id,
                "distanceToPlayerM": c.transform.position.horizontal_distance(&player),
                "present": present.contains(&c.character_id),
            })
        });
        let mut people: Vec<Value> = Vec::new();
        for c in &chars {
            if !present.contains(&c.character_id) {
                continue;
            }
            let d = c.transform.position.horizontal_distance(&player);
            if d > radius {
                continue;
            }
            people.push(json!({
                "characterId": c.character_id,
                "name": c.character_id,
                "distanceM": d,
                "posture": c.posture,
                "seatId": c.seat_id,
                "position": { "x": c.transform.position.x, "y": c.transform.position.y, "z": c.transform.position.z },
                "yaw": c.transform.yaw,
                "playingReplyId": c.playing_reply_id,
            }));
        }
        payload.nearby = Some(json!({
            "self": self_view,
            "player": { "x": player.x, "y": player.y, "z": player.z },
            "radiusM": radius,
            "presentIds": present,
            "people": people,
        }));
    }

    // ── places：建筑地点（scene-map 的 landmarks + zones） ──────────────
    if requested.iter().any(|f| f == "places") {
        let mut places: Vec<Value> = Vec::new();
        for l in &map.landmarks {
            let spots: Vec<Value> = map
                .spots
                .iter()
                .filter(|s| s.place == l.name || s.place_id == format!("landmark:{}", l.name))
                .map(|s| {
                    json!({
                        "spotId": s.spot_id,
                        "name": s.name,
                        "position": s.position,
                        "lookAt": s.look_at,
                        "yaw": s.yaw,
                    })
                })
                .collect();
            places.push(json!({
                "placeId": format!("landmark:{}", l.name),
                "name": l.name,
                "kind": "landmark",
                "position": { "x": l.position.x, "y": l.position.y, "z": l.position.z },
                "spots": spots,
            }));
        }
        for z in &map.zones {
            let cx = (z.rect.min_x + z.rect.max_x) / 2.0;
            let cz = (z.rect.min_z + z.rect.max_z) / 2.0;
            places.push(json!({
                "placeId": format!("zone:{}", z.id),
                "name": z.name,
                "kind": z.kind,
                "position": { "x": cx, "y": 0.0, "z": cz },
                "rect": z.rect,
            }));
        }
        if let Some(l) = list_limit {
            places.truncate(l as usize);
        }
        payload.places = Some(json!({
            "source": match map.source { crate::map_render::MapSource::File => "scene-map.json", crate::map_render::MapSource::Builtin => "builtin" },
            "bounds": map.bounds,
            "places": places,
        }));
    }

    // ── seats：30 个座位及占座状态 ─────────────────────────────────────
    let occ_rows = store.all_seats(run_id).unwrap_or_default();
    let occ_map: std::collections::HashMap<String, String> = occ_rows.iter().cloned().collect();
    let seats_json: Vec<Value> = {
        let mut v: Vec<Value> = map
            .seats
            .iter()
            .map(|s| {
                let occ = occ_map.get(&s.seat_id).cloned();
                json!({
                    "seatId": s.seat_id,
                    "name": s.name.clone().unwrap_or_else(|| s.seat_id.clone()),
                    "kind": s.kind,
                    "position": { "x": s.position.x, "y": s.position.y, "z": s.position.z },
                    "yaw": s.yaw,
                    "occupiedBy": occ,
                    "free": occ_map.get(&s.seat_id).map(|o| o.is_empty()).unwrap_or(true),
                })
            })
            .collect();
        if let Some(l) = list_limit {
            v.truncate(l as usize);
        }
        v
    };
    if requested.iter().any(|f| f == "seats") {
        let free_count = seats_json
            .iter()
            .filter(|s| s.get("free").and_then(Value::as_bool) == Some(true))
            .count();
        payload.seats = Some(json!({
            "total": map.seats.len(),
            "freeCount": free_count,
            "seats": seats_json,
        }));
    }

    // ── interactables：可交互点（座位 + 画板） ─────────────────────────
    if requested.iter().any(|f| f == "interactables") {
        let mut points: Vec<Value> = seats_json
            .iter()
            .map(|s| {
                json!({
                    "pointId": s.get("seatId").cloned().unwrap_or(Value::Null),
                    "name": s.get("name").cloned().unwrap_or(Value::Null),
                    "kind": s.get("kind").cloned().unwrap_or(Value::Null),
                    "position": s.get("position").cloned().unwrap_or(Value::Null),
                    "occupiedBy": s.get("occupiedBy").cloned().unwrap_or(Value::Null),
                })
            })
            .collect();
        if let Some(b) = map.board {
            points.push(json!({
                "pointId": "board",
                "name": "共享画板",
                "kind": "board",
                "position": { "x": (b.min_x + b.max_x) / 2.0, "y": 0.0, "z": (b.min_z + b.max_z) / 2.0 },
                "rect": b,
            }));
        }
        for s in &map.spots {
            let occupier = {
                let rt = scenes.get(run_id).expect("run exists");
                rt.scene
                    .snapshot
                    .characters
                    .iter()
                    .find(|c| c.transform.position.horizontal_distance(&s.position) < 0.75)
                    .map(|c| c.character_id.clone())
            };
            points.push(json!({
                "pointId": s.spot_id,
                "name": s.name,
                "kind": "spot",
                "place": s.place,
                "position": s.position,
                "lookAt": s.look_at,
                "yaw": s.yaw,
                "occupiedBy": occupier,
            }));
        }
        payload.interactables = Some(json!({ "points": points }));
    }

    // ── history：仅本角色可感知的历史 ──────────────────────────────────
    if requested.iter().any(|f| f == "history") {
        let rows = store
            .history(run_id, character_id, args.since_seq, history_limit as usize)
            .unwrap_or_default();
        let entries: Vec<Value> = rows
            .into_iter()
            .filter_map(|(seq, id, body_json)| match serde_json::from_str::<crate::protocol::HostEventBody>(&body_json) {
                Ok(body) => Some(json!({
                    "id": id, "seq": seq, "time": "", "body": body,
                })),
                Err(e) => {
                    tracing::warn!("角色 {character_id} 历史 seq={seq}（{id}）正文解析失败，本条跳过：{e}");
                    None
                }
            })
            .collect();
        payload.history = Some(json!({ "entries": entries, "limit": history_limit }));
    }

    // ── motion_index ───────────────────────────────────────────────────
    if requested.iter().any(|f| f == "motion_index") {
        let tags: Vec<String> = args
            .query
            .as_deref()
            .map(|q| vec![q.to_string()])
            .unwrap_or_default();
        let entries = store
            .find_motions(&tags, None, list_limit.unwrap_or(10) as usize)
            .unwrap_or_default();
        payload.motion_index = Some(json!({ "entries": entries }));
    }

    // ── board：摘要 + SVG（+ 预览图进 images.board） ───────────────────
    // 2026-12-19：区分两种「图」—— `hasPreviewImage` 是调用方给可选预览位图，
    // `hasTexture` 是服务端把 SVG 渲染成的 Unity 贴图；两者在同一次 store 锁内读，避免不一致。
    if requested.iter().any(|f| f == "board") {
        let texture = store.load_board_texture(run_id).ok().flatten();
        match store.load_board(run_id) {
            Ok(Some((summary, svg, image))) => {
                let has_preview = image.is_some();
                if let Some((data, mime)) = image {
                    images.insert("board".into(), json!({ "data": data, "mimeType": mime }));
                }
                payload.board = Some(json!({
                    "summary": summary,
                    "svg": svg,
                    "hasImage": has_preview,
                    "hasPreviewImage": has_preview,
                    "hasTexture": texture.is_some(),
                }));
            }
            Ok(None) => {
                payload.board = Some(json!({
                    "summary": "画板还是空的，还没有人往上画东西。",
                    "svg": "",
                    "hasImage": false,
                    "hasPreviewImage": false,
                    "hasTexture": false,
                }));
            }
            Err(e) => {
                tracing::error!("画板读取失败：{e}");
                payload.board = Some(json!({
                    "summary": format!("画板读取失败（{e}），暂时看不到内容。"),
                    "svg": "",
                    "hasImage": false,
                    "hasPreviewImage": false,
                    "hasTexture": false,
                }));
            }
        }
    }

    // ── cards：牌桌状态（按调用方隔离） ────────────────────────────────
    if requested.iter().any(|f| f == "cards") {
        let now = crate::http::call::now_ms();
        let mut cards = st.cards.lock().expect("cards 锁");
        let table = cards.entry(run_id.to_string()).or_insert_with(|| {
            store
                .load_card_table(run_id)
                .ok()
                .flatten()
                .unwrap_or_else(|| crate::cards::CardTable::new(run_id.to_string()))
        });
        let seat_rows: Vec<(String, Option<String>)> = crate::cards::SEAT_IDS
            .iter()
            .map(|seat_id| (seat_id.to_string(), store.seat_occupant(run_id, seat_id).ok().flatten()))
            .collect();
        if table.try_start(&seat_rows) {
            if let Err(e) = store.save_card_table(run_id, table) {
                tracing::error!("牌桌开局后落盘失败（内存中已生效）：{e}");
            }
        }
        payload.cards = Some(json!(table.view_for(character_id, now)));
    }

    // ── map：俯视网格 PNG（进 images.map） ─────────────────────────────
    if requested.iter().any(|f| f == "map") {
        let rt = scenes.get(run_id).expect("run exists");
        let presence: std::collections::HashMap<String, crate::protocol::PresenceState> = rt
            .scene
            .present
            .iter()
            .map(|(id, p)| {
                (
                    id.clone(),
                    if *p { crate::protocol::PresenceState::Present } else { crate::protocol::PresenceState::Absent },
                )
            })
            .collect();
        let input = crate::map_render::RenderInput {
            map: &map,
            snapshot: &rt.scene.snapshot,
            presence: &presence,
        };
        match crate::map_render::render_payload(&input) {
            Ok((summary, bounds, img)) => {
                images.insert("map".into(), json!({ "data": img.data, "mimeType": img.mime_type }));
                let mut p = pending.take().unwrap_or_else(|| json!({}));
                p["map"] = json!({ "summary": summary, "bounds": bounds });
                pending = Some(p);
            }
            Err(e) => {
                return Err(format!("俯视网格图渲染失败：{e}"));
            }
        }
    }

    // ── view：下发 CaptureFrame 取景指令（图异步回来走资源表） ───────────
    if let Some(request_id) = &args.view_request_id {
        match store.frame_result(run_id, character_id, request_id).map_err(|e| e.to_string())? {
            Some((_, Some((asset_id, mime_type)))) => {
                let (_, bytes) = store.get_asset(&asset_id, Some(character_id)).map_err(|e| e.to_string())?;
                images.insert("view".into(), json!({
                    "data": crate::map_render::to_base64(&bytes),
                    "mimeType": mime_type,
                }));
            }
            result => {
                let status = result.map(|(status, _)| status).unwrap_or_else(|| "not_found".into());
                let p = pending.get_or_insert_with(|| json!({}));
                p["view"] = json!({ "requestId": request_id, "status": status });
            }
        }
    } else if requested.iter().any(|f| f == "view") {
        // 需要 scenes 可变来追加指令；重新取。
        let id = super::tools::next_command_id(store, run_id);
        let request_id = format!("frame-{}", super::state::uuid_like());
        let cmd = crate::protocol::SceneCommand {
            id: id.clone(),
            reply_id: None,
            time: crate::protocol::now_rfc3339(),
            body: crate::protocol::CommandBody::CaptureFrame {
                request_id: request_id.clone(),
                character_id: character_id.to_string(),
                purpose: "self_view".to_string(),
            },
        };
        let cmd_json = serde_json::to_string(&cmd).unwrap_or_default();
        if let Err(e) = store.upsert_command(run_id, &id, None, &cmd_json) {
            tracing::error!("取景指令 {id} 落库失败：{e}");
        }
        if let Some(rt) = scenes.get_mut(run_id) {
            rt.append_command(cmd);
        }
        let mut p = pending.take().unwrap_or_else(|| json!({}));
        p["view"] = json!({ "requestId": request_id, "commandId": id, "note": "用 viewRequestId 读取这张照片" });
        pending = Some(p);
    }

    if !images.is_empty() {
        payload.images = Some(Value::Object(images));
    }
    payload.pending = pending;

    let seq = scenes.get(run_id).map(|rt| rt.scene.snapshot.scene_seq).unwrap_or(0);
    Ok(ReadResponse {
        scene_seq: seq,
        payload: ReadPayload::Query(payload),
    })
}
