//! 资源上传与读取。

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use std::collections::HashMap;

use crate::protocol::{AssetKind, AssetMeta, ErrorCode};

use super::state::{AppState, active_scene_key, fail};

pub(super) async fn put_asset(
    State(st): State<Arc<AppState>>,
    Path(asset_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let kind = headers
        .get("x-asset-kind")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_asset_kind_header)
        .unwrap_or(AssetKind::Audio);

    let scenes = st.scenes.lock().expect("scenes 锁");
    let scene_run_id = active_scene_key(&scenes).unwrap_or_else(|| "service".to_string());
    drop(scenes);

    let meta = AssetMeta {
        asset_id: asset_id.clone(),
        kind,
        bytes: body.len() as u64,
        scene_run_id,
        allowed_characters: vec![],
        created_at: crate::protocol::now_rfc3339(),
    };
    let store = st.store.lock().expect("store 锁");
    match store.put_asset(&meta, &body) {
        Ok(_) => json_ok(&asset_id),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            format!("资源落盘失败：{e}"),
        ),
    }
}

fn json_ok(asset_id: &str) -> Response {
    axum::Json(serde_json::json!({ "ok": true, "assetId": asset_id })).into_response()
}

pub(super) async fn get_asset(
    State(st): State<Arc<AppState>>,
    Path(asset_id): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    // `as` 参数是读取者身份；资源有白名单时按它校验。
    let reader = q.get("as").map(|s| s.as_str());
    let store = st.store.lock().expect("store 锁");
    match store.get_asset(&asset_id, reader) {
        Ok((meta, bytes)) => {
            let ct = match meta.kind {
                AssetKind::Image => "image/png",
                AssetKind::Audio | AssetKind::Speech => "audio/wav",
                _ => "application/octet-stream",
            };
            ([(header::CONTENT_TYPE, ct)], bytes).into_response()
        }
        Err(crate::store::StoreError::AssetNotFound(id)) => fail(
            StatusCode::NOT_FOUND,
            ErrorCode::AssetDenied,
            format!("资源 {id} 不存在或无权读取"),
        ),
        Err(e) => fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            format!("读资源失败：{e}"),
        ),
    }
}

fn parse_asset_kind_header(s: &str) -> Option<AssetKind> {
    Some(match s {
        "audio" => AssetKind::Audio,
        "speech" => AssetKind::Speech,
        "image" => AssetKind::Image,
        "motion_source" => AssetKind::MotionSource,
        "motion_target" => AssetKind::MotionTarget,
        _ => return None,
    })
}
