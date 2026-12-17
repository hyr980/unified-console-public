//! 动作下发链路：源 BVH → 目标骨架 `rot-track` → `PlayMotion`。
//!
//! 2026-12-17 补上重定向这一环：此前 `dispatch_motion` / `dispatch_step_motion` 直接把
//! Kimodo 产出的 SOMA77 BVH 源包当成目标轨道资产下发，Unity 的 `RotTrackClip` 只认
//! rot-track v1（JSON 头 + float32 四元数），于是动作到不了角色身上。
//!
//! 这里集中两件事，供 `tools.rs`（单条 /v1/write）与 `steps.rs`（steps 有序序列）共用：
//! 1. [`store_source_asset`]：源 BVH 落盘为 `MotionSource` 并登记动作索引（复用命中靠它）；
//! 2. [`retarget_for_character`]：按角色规格把源 BVH 重定向成 `rot-track`，落盘为
//!    `MotionTarget` 并返回目标资产 id。同一 (源包, 角色, 规格版本) 已存在就直接复用，
//!    不重复算——动作索引允许跨角色复用，但每个角色的骨架不同，轨道必须各算一份。
//!
//! 失败语义：重定向失败（没有该角色规格 / BVH 缺关节 / 规格非法）⇒ 动作作业标 Failed
//! 并写清原因，**不把 BVH 当轨道下发**；语音照常播（架构稿那条）。

use std::sync::Arc;

use super::state::AppState;

/// 源包落盘 + 索引登记的结果。
#[derive(Debug, Clone)]
pub struct StoredSource {
    pub asset_id: String,
    pub duration_ms: u64,
    pub source_skeleton: String,
    pub bytes: usize,
}

/// 把生成出来的源 BVH 落盘为 `MotionSource` 并登记索引（幂等）。
///
/// 返回 `Err` 只在源包落盘失败时；索引登记失败只记警告（不影响这一次播放）。
pub fn store_source_asset(
    st: &AppState,
    run_id: &str,
    asset_id: &str,
    bytes: &[u8],
    source_skeleton: &str,
    duration_ms: u64,
    prompt: &str,
    tags: &[String],
    posture: crate::protocol::Posture,
) -> Result<StoredSource, String> {
    // 先在短锁里备好元数据，再落盘；落盘走 Store::put_asset（同步版，后台任务里可接受：
    // 源包 ~140KB，写盘是毫秒级）。
    let store = st.store.lock().expect("store 锁");
    let meta = crate::protocol::AssetMeta {
        asset_id: asset_id.to_string(),
        kind: crate::protocol::AssetKind::MotionSource,
        bytes: bytes.len() as u64,
        scene_run_id: run_id.to_string(),
        allowed_characters: vec![],
        created_at: crate::protocol::now_rfc3339(),
    };
    if let Err(e) = store.put_asset(&meta, bytes) {
        return Err(format!("源动作包 {asset_id} 落盘失败：{e}"));
    }
    let entry = crate::protocol::MotionIndexEntry {
        motion_asset_id: asset_id.to_string(),
        prompt: prompt.to_string(),
        tags: tags.to_vec(),
        posture,
        source_skeleton: source_skeleton.to_string(),
        duration_ms,
        model_config: Some(crate::models::ModelRole::Motion.as_str().into()),
        created_at: crate::protocol::now_rfc3339(),
    };
    if let Err(e) = store.insert_motion(&entry) {
        tracing::warn!("动作 {asset_id} 登记索引失败：{e}");
    }
    Ok(StoredSource {
        asset_id: asset_id.to_string(),
        duration_ms,
        source_skeleton: source_skeleton.to_string(),
        bytes: bytes.len(),
    })
}

/// 重定向目标资产 id：`<源 asset_id>@<角色>@rot-track-v<目标骨架版本>`
///
/// 用 `@` 分隔让源包与目标包一眼能分开；落盘文件名会被 `safe_file_name` 洗成 `_`。
pub fn target_asset_id_for(source_asset_id: &str, character_id: &str, skeleton_version: u32) -> String {
    format!("{source_asset_id}@{character_id}@rtv{skeleton_version}")
}

/// 按角色把源 BVH 重定向成 rot-track 并落盘为 `MotionTarget`；已存在则直接返回目标 id。
///
/// `st.retarget` 里没有该角色规格 ⇒ `Err("角色 X 没有动作重定向规格…")`。
pub fn retarget_for_character(
    st: &Arc<AppState>,
    run_id: &str,
    source_asset_id: &str,
    character_id: &str,
) -> Result<String, String> {
    let Some(spec) = st.retarget.for_character(character_id) else {
        return Err(format!(
            "角色 {character_id} 没有动作重定向规格（retarget.json 未配置该角色）；拒绝把源骨架 BVH 当目标轨道下发"
        ));
    };
    spec.validate().map_err(|e| format!("角色 {character_id} 的重定向规格非法：{}", e.0))?;

    let target_id = target_asset_id_for(source_asset_id, character_id, spec.target_skeleton_version);

    // 已有同 id 目标包 ⇒ 缓存命中，不重复算。
    {
        let store = st.store.lock().expect("store 锁");
        if store.get_asset_meta(&target_id, None).is_ok() {
            return Ok(target_id);
        }
    }

    // 读源包（同步读盘，~140KB）。
    let source_bytes = {
        let store = st.store.lock().expect("store 锁");
        match store.get_asset(source_asset_id, None) {
            Ok((_, bytes)) => bytes,
            Err(e) => return Err(format!("读取源动作包 {source_asset_id} 失败：{e}")),
        }
    };

    let track = crate::retarget::retarget_bvh_to_rot_track(&source_bytes, spec)
        .map_err(|e| format!("重定向失败（{source_asset_id} → {target_id}）：{}", e.0))?;

    let store = st.store.lock().expect("store 锁");
    let meta = crate::protocol::AssetMeta {
        asset_id: target_id.clone(),
        kind: crate::protocol::AssetKind::MotionTarget,
        bytes: track.bytes.len() as u64,
        scene_run_id: run_id.to_string(),
        allowed_characters: vec![],
        created_at: crate::protocol::now_rfc3339(),
    };
    if let Err(e) = store.put_asset(&meta, &track.bytes) {
        return Err(format!("目标轨道 {target_id} 落盘失败：{e}"));
    }
    tracing::info!(
        "动作重定向完成：{source_asset_id} → {target_id}（{} 帧 × {} 骨，{} 字节）",
        track.frame_count,
        track.joint_count,
        track.bytes.len()
    );
    Ok(target_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_id_encodes_source_character_and_skeleton_version() {
        let id = target_asset_id_for("kimodo-soma77-l0_motion_0", "fish", 1);
        assert_eq!(id, "kimodo-soma77-l0_motion_0@fish@rtv1");
        // 不同角色 / 不同骨架版本不撞 id
        assert_ne!(id, target_asset_id_for("kimodo-soma77-l0_motion_0", "codex", 1));
        assert_ne!(id, target_asset_id_for("kimodo-soma77-l0_motion_0", "fish", 2));
    }
}
