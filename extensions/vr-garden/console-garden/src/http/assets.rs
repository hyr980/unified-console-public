//! 资源上传与读取。

use std::sync::Arc;

use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use std::collections::HashMap;

use crate::protocol::{AssetKind, AssetMeta, ErrorCode};

use super::state::{active_scene_key, fail, uuid_like, AppState};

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

    // ⚠️ 2026-12-15 评审 M3 修：注意把 MutexGuard 包在块作用域里（而不是函数级 let + drop）。
    //    async fn 里函数级的 `let scenes = lock(); drop(scenes);` 跨越后续 await 时，
    //    编译器仍判定 future 不是 Send（axum Handler 约束不满足），必须块作用域自然结束。
    let scene_run_id = {
        let scenes = st.scenes.lock().expect("scenes 锁");
        match headers.get("x-scene-id") {
            Some(id) => match id.to_str() {
                Ok(id) if scenes.contains_key(id) => id.to_owned(),
                _ => return fail(StatusCode::NOT_FOUND, ErrorCode::NotFound, "上传资源的花园实例未连接"),
            },
            None => active_scene_key(&scenes).unwrap_or_else(|| "service".to_string()),
        }
    };

    let meta = AssetMeta {
        asset_id: asset_id.clone(),
        kind,
        bytes: body.len() as u64,
        scene_run_id,
        allowed_characters: vec![],
        created_at: crate::protocol::now_rfc3339(),
    };
    // ⚠️ 2026-12-15 评审 M3 修：不在持 `st.store` 全局锁时做同步磁盘 IO。
    //    先短持锁拿路径，释放锁后异步写文件，再短持锁登记元数据。
    let path = {
        let store = st.store.lock().expect("store 锁");
        store.asset_path(&meta.asset_id, meta.kind)
    };
    if let Some(dir) = path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(dir).await {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                format!("资源落盘失败：{e}"),
            );
        }
    }
    // 先写唯一临时文件；若目标已存在则先暂存为备份，数据库失败时回滚旧文件避免双丢。
    let tag = uuid_like();
    let tmp = path.with_extension(format!("{tag}.part"));
    let backup = path.with_extension(format!("{tag}.bak"));
    if let Err(e) = tokio::fs::write(&tmp, &body).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            format!("资源落盘失败：{e}"),
        );
    }
    let had_existing = match tokio::fs::rename(&path, &backup).await {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(e) => {
            let _ = tokio::fs::remove_file(&tmp).await;
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                format!("资源落盘失败：{e}"),
            );
        }
    };
    if let Err(e) = tokio::fs::rename(&tmp, &path).await {
        let _ = tokio::fs::remove_file(&tmp).await;
        if had_existing {
            let _ = tokio::fs::rename(&backup, &path).await;
        }
        return fail(
            StatusCode::INTERNAL_SERVER_ERROR,
            ErrorCode::Internal,
            format!("资源落盘失败：{e}"),
        );
    }
    let record_err: Option<String> = {
        let store = st.store.lock().expect("store 锁");
        store.record_asset(&meta).err().map(|e| e.to_string())
    };
    match record_err {
        None => {
            if had_existing {
                let _ = tokio::fs::remove_file(&backup).await;
            }
            json_ok(&asset_id)
        }
        Some(e) => {
            // 元数据登记失败：有旧资源则恢复旧文件，新资源才删掉刚落盘的文件。
            if had_existing {
                let _ = tokio::fs::rename(&backup, &path).await;
            } else {
                let _ = tokio::fs::remove_file(&path).await;
            }
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                format!("资源落盘失败：{e}"),
            )
        }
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
    // `as` 参数是读取者身份；缺省或空串按匿名处理，不能绕过 `allowed_characters` 白名单。
    let reader = q.get("as").map(|s| s.as_str()).unwrap_or("");
    // ⚠️ 2026-12-15 评审 M3 修：查完元数据即释放 `st.store` 锁，再用 tokio::fs 异步读文件；
    //    原实现持全局 store 锁同步 read，会阻塞 Tokio worker 与所有并发访问 store 的路径。
    let meta_and_path = {
        let store = st.store.lock().expect("store 锁");
        match store.get_asset_meta(&asset_id, Some(reader)) {
            Ok(meta) => {
                let path = store.asset_path(&meta.asset_id, meta.kind);
                Ok((meta, path))
            }
            Err(e) => Err(e),
        }
    };
    match meta_and_path {
        Ok((meta, path)) => match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let ct = match meta.kind {
                    AssetKind::Image => "image/png",
                    AssetKind::Audio | AssetKind::Speech => "audio/wav",
                    _ => "application/octet-stream",
                };
                ([(header::CONTENT_TYPE, ct)], bytes).into_response()
            }
            Err(e) => fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                format!("读资源失败：{e}"),
            ),
        },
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
