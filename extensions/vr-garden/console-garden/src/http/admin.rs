//! 成员卡 ↔ Unity 模型名 动态绑定的 HTTP 读写（2026-12-16，任务 3.3）。
//!
//! - `GET  /v1/config/members` → `{ ok, members: { agentId: unityModel, … }, file }`
//! - `POST /v1/config/members` 体为 `{ "members": { … } }`（整体替换）或
//!   `{ "patch": { "fish": "deepseek", "codex": "" } }`（局部；空串=删除该键）
//!   → 落盘 `GARDEN_DATA_DIR/members.json` 并回新表。
//!
//! 鉴权沿用默认 `LoopbackOrVr`（与 `/v1/config/switches`、`/v1/config/voices` 同级）。

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    Json,
};
use serde::Deserialize;

use super::state::{bad_request, fail, AppState};
use crate::protocol::ErrorCode;

/// `POST /v1/config/members` 请求体。
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MembersPatch {
    #[serde(default)]
    pub members: Option<BTreeMap<String, String>>,
    #[serde(default)]
    pub patch: Option<BTreeMap<String, String>>,
}

pub async fn get_members(State(st): State<Arc<AppState>>) -> Response {
    let store = st.members.lock().unwrap_or_else(|p| p.into_inner());
    Json(serde_json::json!({
        "ok": true,
        "members": store.all(),
        "file": store.path().to_string_lossy(),
        "note": "agentId → Unity 模型名。Unity 在 /v1/scene/connect 回包、/v1/status 与 /v1/scene/commands 回包里都能拿到 modelNames。",
    }))
    .into_response()
}

pub async fn set_members(
    State(st): State<Arc<AppState>>,
    Json(body): Json<MembersPatch>,
) -> Response {
    if body.members.is_none() && body.patch.is_none() {
        return bad_request("要改成员模型映射请给 members（整体替换）或 patch（局部，空串=删除）");
    }
    let mut store = st.members.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(m) = body.members {
        if let Err(e) = store.replace(m) {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                format!("写成员模型映射失败：{e}"),
            );
        }
    }
    if let Some(p) = body.patch {
        if let Err(e) = store.patch(p) {
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                ErrorCode::Internal,
                format!("写成员模型映射失败：{e}"),
            );
        }
    }
    let all = store.all();
    drop(store);

    // 2026-12-16：映射更新后立即清理各实例里「旧兜底模型名」幽灵（gemini/deepseek/chatgpt 等
    // 由当前映射的值推导，零硬编码）。否则 Unity 下一轮 State 上报前，2D 沙盘仍会与
    // 新 agentId 叠出两套头像。`require_canonical_present=false`：映射刚改，旧模型名
    // 已不属于任何 agentId 的规范身份，直接移除；Unity 热同步后会重新上报新 agentId。
    let mut pruned_total: Vec<String> = Vec::new();
    {
        let mut scenes = st.scenes.lock().expect("scenes 锁");
        let store = st.store.lock().expect("store 锁");
        for (run_id, rt) in scenes.iter_mut() {
            let pruned = rt.scene.prune_stale_model_aliases(&all, false);
            if !pruned.is_empty() {
                // 落盘清理后的快照：否则服务重启从旧存档恢复又会出现旧兜底幽灵。
                if let Err(e) = store.save_snapshot(run_id, &rt.scene.snapshot) {
                    tracing::warn!("清理旧别名后回写快照失败（内存中生效）：{e}");
                }
            }
            for id in &pruned {
                rt.calling.remove(id);
                // 旧别名若占着座位，一并释放，避免座位永久被幽灵锁住。
                if let Err(e) = store.release_all_seats_of(run_id, id) {
                    tracing::warn!("清理旧别名 {id} 时释放座位失败：{e}");
                }
            }
            for id in pruned {
                if !pruned_total.contains(&id) {
                    pruned_total.push(id);
                }
            }
        }
    }
    if !pruned_total.is_empty() {
        pruned_total.sort();
        st.god.push(
            "config",
            format!("已清理旧兜底模型名残留：{}", pruned_total.join(", ")),
            serde_json::json!({ "removedCharacterIds": pruned_total }),
        );
    }
    st.god.push(
        "config",
        format!("成员模型映射已更新（{} 条）", all.len()),
        serde_json::json!({ "members": all }),
    );
    Json(serde_json::json!({
        "ok": true,
        "members": all,
    }))
    .into_response()
}
