//! 2026-12-17 新增：动作重定向链路验收（SOMA77 BVH → rot-track v1 → PlayMotion → 资产可下载）。
//!
//! 守的是真缺口：
//! - 以前 console-garden 生成完动作直接把 **BVH 源包** 当目标轨道下发，Unity 的
//!   `RotTrackClip.Parse` 只认 rot-track v1（JSON 头 + float32 四元数），动作根本播不出来。
//! - 现在生成/复用都要按角色规格重定向成 `MotionTarget`，`PlayMotion.motionAssetId`
//!   指向那个目标资产，且 `/v1/assets/{id}` 能下到合法 rot-track。
//!
//! 用真实 `retarget.json`（三角色规格）+ 一段最小合法 BVH 走内存路由全链路。

mod common;

use axum::http::StatusCode;
use console_garden::http::{test_state_with_retarget, AppState};
use console_garden::retarget::RetargetConfig;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

use common::*;

/// 最小合法 BVH：Root → Hips → Spine1 / LeftArm，通道 ZYX。
const MINI_BVH: &str = "\
HIERARCHY
ROOT Root
{
  OFFSET 0.0 0.0 0.0
  CHANNELS 6 Xposition Yposition Zposition Zrotation Yrotation Xrotation
  JOINT Hips
  {
    OFFSET 0.0 100.0 0.0
    CHANNELS 3 Zrotation Yrotation Xrotation
    JOINT Spine1
    {
      OFFSET -0.01 5.0 -0.05
      CHANNELS 3 Zrotation Yrotation Xrotation
      End Site
      {
        OFFSET 0.0 10.0 0.0
      }
    }
    JOINT LeftArm
    {
      OFFSET 15.0 0.0 0.0
      CHANNELS 3 Zrotation Yrotation Xrotation
      End Site
      {
        OFFSET 20.0 0.0 0.0
      }
    }
  }
}
MOTION
Frames: 4
Frame Time: 0.03333333333333333
0 0 0 0 0 0   0 0 0   0 0 0   0 0 0
0 0 0 0 0 0   0 0 0   0 0 0   30 0 0
0 0 0 0 0 0   0 45 0   0 0 0   0 10 0
0 0 0 0 0 0   0 0 0   0 0 0   0 0 0
";

/// 测试用规格：只用 MINI_BVH 里有的三根源关节；targetRest/basis 用非恒等值，
/// 确保重定向真的按规格算（而不是把源旋转原样拷过去）。
fn mini_spec() -> RetargetConfig {
    let json = r#"{
      "characters": {
        "fish": {
          "targetSkeleton": "vrm:test",
          "targetSkeletonVersion": 1,
          "mappingVersion": 1,
          "rootMotion": "in_place",
          "jointMap": [["Hips","Hips"],["Spine1","Spine"],["LeftArm","LeftUpperArm"]],
          "sourceRest": [[0,0,0,1],[0,0,0,1],[0,0,0,1]],
          "targetRest": [[0.022997,0,0,0.999736],[-0.037049,0,0,0.999314],[0.141271,0.039909,-0.010844,0.989107]],
          "basis": [[0,0,0,1],[0,0,0,1],[0,0,0,1]]
        }
      }
    }"#;
    RetargetConfig::from_json(json).expect("mini 规格应合法")
}

fn state_with_mini(adapter: Arc<dyn console_garden::models::ModelAdapter>) -> (Arc<AppState>, tempfile::TempDir) {
    let d = tempfile::TempDir::new().unwrap();
    let st = test_state_with_retarget(d.path(), test_limits(), Some(adapter), mini_spec());
    (st, d)
}

/// 轮询场景指令直到出现指定 kind（或超时）。
async fn wait_command(st: &Arc<AppState>, run: &str, kind: &str, ms: u64) -> Option<Value> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        let (s, v) = get_uri(st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
        if s == StatusCode::OK {
            if let Some(arr) = v["commands"].as_array() {
                for c in arr {
                    if c["body"]["kind"] == kind {
                        return Some(c.clone());
                    }
                }
            }
        }
        if std::time::Instant::now() > deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
}

/// 带本机来源（回环）下载资产原始字节，返回 (状态码, 字节)。
async fn fetch_asset(st: &Arc<AppState>, asset_id: &str) -> (StatusCode, Vec<u8>) {
    let mut req = axum::http::Request::builder()
        .uri(format!("/v1/assets/{asset_id}"))
        .body(axum::body::Body::empty())
        .unwrap();
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
            [127, 0, 0, 1],
            0,
        ))));
    let res = console_garden::http::router(st.clone())
        .oneshot(req)
        .await
        .unwrap();
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap()
        .to_vec();
    (status, bytes)
}

#[tokio::test]
async fn generated_motion_is_retargeted_to_rot_track_target_asset() {
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter.clone());
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "mr-1", "motion": { "prompt": "wave right hand" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "动作受理应成功：{body}");

    // 生成完成后会下发 PlayMotion：motionAssetId 必须是目标轨道资产（不是源 BVH id）。
    let cmd = wait_command(&st, &run, "play_motion", 4000)
        .await
        .expect("应下发 play_motion 指令");
    let asset_id = cmd["body"]["motionAssetId"].as_str().expect("有 motionAssetId").to_string();
    assert!(
        asset_id.contains("@fish@rtv1-m1"),
        "动作应指向按角色重定向后的目标资产，实得 {asset_id}"
    );
    assert_eq!(cmd["body"]["characterId"], "fish");

    // 目标资产可下载，且是合法 rot-track v1（JSON 头 + 帧优先 float32 四元数）。
    let (status, bytes) = fetch_asset(&st, &asset_id).await;
    assert_eq!(status, StatusCode::OK, "目标资产应可下载");
    let clip = console_garden::retarget::read_bvh_meta(MINI_BVH.as_bytes()).unwrap();
    assert_eq!(clip.frames, 4, "源 4 帧");
    // 头是 JSON
    let nl = bytes.iter().position(|&b| b == b'\n').expect("rot-track 头以 LF 结尾");
    let head: Value = serde_json::from_slice(&bytes[..nl]).expect("头是合法 JSON");
    assert_eq!(head["format"], "rot-track");
    assert_eq!(head["formatVersion"], 1);
    assert_eq!(head["jointOrderSemantics"], "HumanBodyBones");
    assert_eq!(head["rootMotion"], "in_place");
    assert_eq!(head["bytesPerJoint"], 16);
    assert_eq!(head["frameCount"], 4);
    assert_eq!(head["jointOrder"], json!(["Hips", "Spine", "LeftUpperArm"]));
    assert_eq!(head["dataOffset"].as_u64().unwrap() as usize, nl + 1, "dataOffset 必须等于首行 LF 后");
    // 数据区长度 = frames * joints * 16
    assert_eq!(bytes.len(), nl + 1 + 4 * 3 * 16);

    // 逐四元数范数有效（不是零/NaN）
    let off = nl + 1;
    for q in 0..(4 * 3) {
        let o = off + q * 16;
        let n2: f32 = (0..4)
            .map(|i| {
                let v = f32::from_le_bytes(bytes[o + i * 4..o + i * 4 + 4].try_into().unwrap());
                v * v
            })
            .sum();
        assert!((n2 - 1.0).abs() < 1e-4, "四元数 #{q} 范数应≈1，实得 {n2}");
    }

    // 源 BVH 也仍以 MotionSource 落盘（索引复用靠它）
    let (src_status, src_bytes) = fetch_asset(&st, "motion-1").await;
    assert_eq!(src_status, StatusCode::OK, "源包 MotionSource 也应可下载");
    assert!(src_bytes.starts_with(b"HIERARCHY"), "源包应保持 BVH 原样");
}

#[tokio::test]
async fn retarget_actually_changes_rotation_by_target_rest() {
    // 第 1 帧 LeftArm Zrotation=30°：目标轨道的 LeftUpperArm 应是 targetRest * (B*δ*B⁻¹)，
    // 不是 30° 原样（targetRest 的 LeftUpperArm 不是恒等）。
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter);
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, _) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "mr-2", "motion": { "prompt": "raise left arm" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    let cmd = wait_command(&st, &run, "play_motion", 4000).await.expect("应下发 play_motion");
    let asset_id = cmd["body"]["motionAssetId"].as_str().unwrap().to_string();
    let (status, bytes) = fetch_asset(&st, &asset_id).await;
    assert_eq!(status, StatusCode::OK, "目标资产应可下载");
    let nl = bytes.iter().position(|&b| b == b'\n').unwrap();
    let off = nl + 1;
    // 帧 1、骨 2（LeftUpperArm）
    let o = off + (1 * 3 + 2) * 16;
    let q: Vec<f32> = (0..4)
        .map(|i| f32::from_le_bytes(bytes[o + i * 4..o + i * 4 + 4].try_into().unwrap()))
        .collect();
    // 若原样拷贝，四元数应是 (0,0,sin15°,cos15°)=(0,0,0.2588,0.9659)。实际必须不同。
    assert!(
        (q[0].abs() + q[1].abs() + q[2].abs()) > 0.3,
        "目标四元数应被 targetRest 改变（不是源旋转原样拷贝），实得 {q:?}"
    );
}

#[tokio::test]
async fn missing_character_spec_fails_motion_instead_of_shipping_bvh() {
    // 角色 "stranger" 没有规格：作业应 Failed，且不下发 play_motion。
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter);
    let run = connect(&st).await;
    presence(&st, "stranger", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, _) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "stranger", "requestId": "mr-3", "motion": { "prompt": "wave" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);
    // 等一会儿：不应出现 play_motion（重定向失败 ⇒ 不下发源 BVH）
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let (_, v) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    let has_motion = v["commands"]
        .as_array()
        .map(|a| a.iter().any(|c| c["body"]["kind"] == "play_motion"))
        .unwrap_or(false);
    assert!(!has_motion, "没有规格的角色不该收到 play_motion（不能把 BVH 当轨道）：{v}");
}

#[tokio::test]
async fn reused_motion_entry_is_also_retargeted() {
    // 预置索引里一条「源 BVH 已存在」的复用条目：走 Reuse 分支也要重定向。
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter.clone());
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    // 先写源包资产 + 索引（模拟上一次生成留下的）。
    {
        let store = st.store.lock().unwrap();
        let meta = console_garden::protocol::AssetMeta {
            asset_id: "src-wave".into(),
            kind: console_garden::protocol::AssetKind::MotionSource,
            bytes: MINI_BVH.len() as u64,
            scene_run_id: run.clone(),
            allowed_characters: vec![],
            created_at: console_garden::protocol::now_rfc3339(),
        };
        store.put_asset(&meta, MINI_BVH.as_bytes()).unwrap();
        store
            .insert_motion(&console_garden::protocol::MotionIndexEntry {
                motion_asset_id: "src-wave".into(),
                prompt: "wave hand".into(),
                tags: vec!["wave".into(), "hand".into()],
                posture: console_garden::protocol::Posture::Standing,
                source_skeleton: "soma77".into(),
                duration_ms: 2000,
                model_config: None,
                created_at: console_garden::protocol::now_rfc3339(),
            })
            .unwrap();
    }

    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "mr-4", "motion": { "prompt": "wave hand", "durationSec": 2 } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let cmd = wait_command(&st, &run, "play_motion", 4000).await.expect("复用也应下发 play_motion");
    let asset_id = cmd["body"]["motionAssetId"].as_str().unwrap().to_string();
    assert_eq!(asset_id, "src-wave@fish@rtv1-m1", "复用也要指向按角色重定向后的目标包");
    assert_eq!(adapter.motion_calls.load(std::sync::atomic::Ordering::SeqCst), 0, "复用不应再调模型");

    // A reused action in a mixed step must wait even after PlaySpeech is queued.
    st.switch_store().patch(&console_garden::settings::SwitchPatch {
        speech_output: Some(true),
        ..Default::default()
    }).unwrap();
    let (status, body) = post_json(&st, "/v1/write", json!({
        "characterId": "fish", "requestId": "motion-with-speech",
        "steps": [{"speech": {"text": "Let's wave."}, "motion": {"prompt": "wave hand", "durationSec": 2}}]
    })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let speech = wait_command(&st, &run, "play_speech", 4_000).await.expect("speech command");
    let speech_id = speech["body"]["replyId"].as_str().unwrap();
    let command_id = cmd["id"].as_str().unwrap();
    let cutoff = std::time::Instant::now() + std::time::Duration::from_millis(150);
    while std::time::Instant::now() < cutoff {
        let scenes = st.scenes.lock().unwrap();
        assert!(!scenes[&run].pending_commands.iter().any(|next| {
            next.id != command_id && matches!(next.body, console_garden::protocol::CommandBody::PlayMotion { .. })
        }), "motion appeared before playback started");
        drop(scenes);
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
    let (status, body) = post_json(&st, "/v1/scene/events", json!({
        "sceneRunId": run, "sceneSeq": 0,
        "events": [{"id": "speech-started", "time": "2026-12-29T00:00:00Z", "body": {
            "kind": "speech_progress", "replyId": speech_id, "chunkIndex": 0, "state": "started"
        }}]
    })).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if st.store.lock().unwrap().pending_commands(&run).unwrap().iter().any(|(_, reply, json)| {
                reply.as_deref() == Some("motion-with-speech") && json.contains("play_motion")
            }) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    }).await.expect("motion must be persisted after audio start");

    // 同一提示词不填秒数应走 4 秒生成，不能命中刚才的 2 秒缓存。
    let (code, body) = post_json(&st, "/v1/write", json!({
        "characterId":"fish", "requestId":"mr-default", "steps":[{"motion":{"prompt":"wave hand"}}]
    })).await;
    assert_eq!(code, StatusCode::OK, "{body}");
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while adapter.motion_calls.load(std::sync::atomic::Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
    }).await.expect("4 秒不能复用 2 秒动作");
}


#[tokio::test]
async fn step_gesture_starts_with_generated_motion() {
    let (st, _d) = state_with_mini(FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec()));
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, v) = post_json(&st, "/v1/write", json!({
        "characterId":"fish", "requestId":"gen-hand",
        "steps":[{"gesture":{"right":"peace"},"motion":{"prompt":"wave"}}]
    })).await;
    assert_eq!(code,StatusCode::OK,"{v}");
    let cmd = wait_command(&st, &run, "play_motion", 4000).await.unwrap();
    assert_eq!(cmd["body"]["gesture"]["right"],"peace");
}

#[tokio::test]
async fn step_gesture_survives_motion_reuse() {
    // 预置索引里一条「源 BVH 已存在」的复用条目：走 Reuse 分支也要重定向。
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter.clone());
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;

    // 先写源包资产 + 索引（模拟上一次生成留下的）。
    {
        let store = st.store.lock().unwrap();
        let meta = console_garden::protocol::AssetMeta {
            asset_id: "src-wave".into(),
            kind: console_garden::protocol::AssetKind::MotionSource,
            bytes: MINI_BVH.len() as u64,
            scene_run_id: run.clone(),
            allowed_characters: vec![],
            created_at: console_garden::protocol::now_rfc3339(),
        };
        store.put_asset(&meta, MINI_BVH.as_bytes()).unwrap();
        store
            .insert_motion(&console_garden::protocol::MotionIndexEntry {
                motion_asset_id: "src-wave".into(),
                prompt: "wave hand".into(),
                tags: vec!["wave".into(), "hand".into()],
                posture: console_garden::protocol::Posture::Standing,
                source_skeleton: "soma77".into(),
                duration_ms: 2000,
                model_config: None,
                created_at: console_garden::protocol::now_rfc3339(),
            })
            .unwrap();
    }

    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "mr-4", "steps":[{"gesture":{"left":"point"},"motion":{"prompt":"wave hand","durationSec":2}}] }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let cmd = wait_command(&st, &run, "play_motion", 4000).await.expect("复用也应下发 play_motion");
    assert_eq!(cmd["body"]["gesture"]["left"],"point");
    let asset_id = cmd["body"]["motionAssetId"].as_str().unwrap().to_string();
    assert_eq!(asset_id, "src-wave@fish@rtv1-m1", "复用也要指向按角色重定向后的目标包");
    assert_eq!(adapter.motion_calls.load(std::sync::atomic::Ordering::SeqCst), 0, "复用不应再调模型");
}

// ---------------------------------------------------------------------------
// 2026-12-18 审查 M2 针对性测试：新动作生成后的重定向移进 spawn_blocking，
// 成功路径仍要下发目标 rot-track；失败路径仍要「作业 Failed + 不下发 BVH + steps 后续步骤中止」。
// ---------------------------------------------------------------------------

/// 轮询某角色 steps 上下文里的中止原因（`/v1/status` 的 stepSequences）。
async fn wait_step_abort(st: &Arc<AppState>, character: &str, ms: u64) -> Option<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
    loop {
        let (s, v) = get_uri(st, "/v1/status").await;
        if s == StatusCode::OK {
            let seq = &v["stepSequences"][character];
            if seq["aborted"] == true {
                return seq["abortReason"].as_str().map(|x| x.to_string());
            }
        }
        if std::time::Instant::now() > deadline {
            return None;
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
}

/// 轮询动作作业状态（`SceneRuntime.motion.get`）。
fn poll_job_state(st: &Arc<AppState>, run: &str, request_id: &str) -> Option<(String, Option<String>)> {
    let scenes = st.scenes.lock().expect("scenes 锁");
    let rt = scenes.get(run)?;
    let job = rt.motion.get(request_id)?;
    Some((format!("{:?}", job.state), job.error.clone()))
}

#[tokio::test]
async fn steps_generated_motion_success_path_still_delivers_target() {
    // 生成路（dispatch_step_motion）在 spawn_blocking 之后仍要正常出 play_motion 目标轨道。
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter.clone());
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, v) = post_json(&st, "/v1/write", json!({
        "characterId": "fish", "requestId": "m2-step-ok",
        "steps": [{ "motion": { "prompt": "wave right hand" } }]
    }))
    .await;
    assert_eq!(code, StatusCode::OK, "{v}");
    let cmd = wait_command(&st, &run, "play_motion", 4000).await.expect("steps 生成路应下发 play_motion");
    let asset_id = cmd["body"]["motionAssetId"].as_str().unwrap().to_string();
    assert!(asset_id.ends_with("@fish@rtv1-m1"), "steps 生成路也应指向目标轨道：{asset_id}");
    assert!(st.store.lock().unwrap().pending_commands(&run).unwrap()
        .iter().any(|(id, _, body)| cmd["id"] == id.as_str() && body.contains("play_motion")),
        "首次生成的动作必须落库，供重连补拉");
    let (status, _bytes) = fetch_asset(&st, &asset_id).await;
    assert_eq!(status, StatusCode::OK, "目标资产应可下载");
}

#[tokio::test]
async fn steps_generated_motion_retarget_failure_marks_failed_and_aborts_rest() {
    // 生成路（dispatch_step_motion）：角色没有重定向规格 → spawn_blocking 内返回 Err，
    // 失败语义必须保持：作业 Failed（带原因）、不下发 BVH、后续 step 被中止。
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter);
    let run = connect(&st).await;
    presence(&st, "stranger", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, v) = post_json(&st, "/v1/write", json!({
        "characterId": "stranger", "requestId": "m2-step-fail",
        "steps": [
            { "motion": { "prompt": "wave" } },
            { "expression": "开心" }
        ]
    }))
    .await;
    assert_eq!(code, StatusCode::OK, "首步已受理：{v}");

    // 等作业状态变成 Failed。
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(4000);
    let mut state = None;
    while std::time::Instant::now() < deadline {
        state = poll_job_state(&st, &run, "m2-step-fail");
        if let Some((s, _)) = &state {
            if s == "Failed" {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    let (s, err) = state.expect("应有动作作业");
    assert_eq!(s, "Failed", "重定向失败应把作业标 Failed");
    assert!(
        err.as_deref().unwrap_or("").contains("没有动作重定向规格"),
        "失败原因要说清缺规格：{err:?}"
    );

    // 后续步骤被中止（abortReason 带「动作生成失败」）。
    let reason = wait_step_abort(&st, "stranger", 4000).await.expect("应见到 steps 中止");
    assert!(reason.contains("动作生成失败"), "中止原因应归因到动作失败：{reason}");

    // 绝不下发 play_motion，也没有把源 BVH 当轨道。
    let (_, v) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    let has_motion = v["commands"]
        .as_array()
        .map(|a| a.iter().any(|c| c["body"]["kind"] == "play_motion"))
        .unwrap_or(false);
    assert!(!has_motion, "重定向失败不该下发 play_motion：{v}");
}

#[tokio::test]
async fn write_generated_motion_retarget_failure_marks_failed_and_never_ships_bvh() {
    // /v1/write 单条动作（dispatch_motion）：同样在 spawn_blocking 内失败 → 作业 Failed、无 play_motion。
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter);
    let run = connect(&st).await;
    presence(&st, "stranger", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, _) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "stranger", "requestId": "m2-write-fail", "motion": { "prompt": "wave" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK);

    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(4000);
    let mut state = None;
    while std::time::Instant::now() < deadline {
        state = poll_job_state(&st, &run, "m2-write-fail");
        if let Some((s, _)) = &state {
            if s == "Failed" {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    }
    let (s, err) = state.expect("应有动作作业");
    assert_eq!(s, "Failed", "失败语义：作业必须 Failed");
    assert!(
        err.as_deref().unwrap_or("").contains("没有动作重定向规格"),
        "失败原因要写清：{err:?}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let (_, v) = get_uri(&st, &format!("/v1/scene/commands?scene_run_id={run}")).await;
    let has_motion = v["commands"]
        .as_array()
        .map(|a| a.iter().any(|c| c["body"]["kind"] == "play_motion"))
        .unwrap_or(false);
    assert!(!has_motion, "重定向失败不该下发 play_motion：{v}");
}

#[tokio::test]
async fn write_generated_motion_success_path_still_delivers_target() {
    // /v1/write 单条动作生成成功路径：spawn_blocking 后仍正常下发目标 rot-track。
    let adapter = FakeAdapter::with_motion_bvh(MINI_BVH.as_bytes().to_vec());
    let (st, _d) = state_with_mini(adapter);
    let run = connect(&st).await;
    presence(&st, "fish", true, 2.0, 0.0, (0.0, 0.0)).await;
    let (code, body) = post_json(
        &st,
        "/v1/write",
        json!({ "characterId": "fish", "requestId": "m2-write-ok", "motion": { "prompt": "wave right hand" } }),
    )
    .await;
    assert_eq!(code, StatusCode::OK, "{body}");
    let cmd = wait_command(&st, &run, "play_motion", 4000).await.expect("应下发 play_motion");
    let asset_id = cmd["body"]["motionAssetId"].as_str().unwrap().to_string();
    assert!(asset_id.ends_with("@fish@rtv1-m1"), "write 生成路也应指向目标轨道：{asset_id}");
}
