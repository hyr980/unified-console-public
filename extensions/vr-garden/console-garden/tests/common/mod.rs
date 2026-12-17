//! 集成测试共用件：假插件（照真实收端规则验凭条）+ 内存路由调用器。
//!
//! `tests/` 下每个测试文件都会单独编译这个模块，所以某个二进制没用到的
//! 辅助函数在别的二进制里会报 dead_code，这里统一放行。
#![allow(dead_code)]

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::routing::post;
use axum::{Json, Router};
use console_garden::http::{router, AppState};
use console_garden::Limits;
use serde_json::Value;
use tower::util::ServiceExt;

/// 测试用配置：关掉长轮询。
///
/// 为什么必须关：长轮询的默认值是 25 秒，而大多数测试打的是
/// 「拉一次就该有结果」的路径。不关的话，每个走这里的用例都会真等满
/// 25 秒——测试照样过，但整套从 0.2 秒涨到 25 秒，跑一次就没人愿意再跑。
///
/// ⚠️ 改造前这个函数还带着宿主事件流的容量参数，现在那条流已删，
/// 只剩 Unity 指令这一条消费点。
pub fn test_limits() -> Limits {
    Limits {
        long_poll_ms: 0,
        ..Limits::default()
    }
}

/// 假宿主插件。
///
/// **照真实收端规则验凭条**（与 `host/antigravity/lib/core.mjs` 的全局闸门同判据）：
/// - 缺 `x-console-internal` → 401
/// - 凭条不对 → 403
/// - 对 → 记账并回 `{ok:true, sessionId}`
///
/// 为什么假端点也要这么严：如果假端点什么都收，那么「凭条忘了带」这个
/// 2026-12-07 真出过的故障在测试里永远不会暴露，而测试会一直是绿的。
///
/// `Clone` 是 axum 0.8 的 `Router::with_state` 硬要求（state 要能复制到每个
/// 连接上）。这里字段全是 `Arc` / `String`，clone 是廉价的引用复制。
#[derive(Clone)]
pub struct FakePlugin {
    pub hits: Arc<Mutex<Vec<Value>>>,
    pub token: String,
}

/// 起一个假插件，返回 `host:port` 与收到的请求体清单。
pub async fn spawn_fake_plugin(token: &str) -> (String, Arc<Mutex<Vec<Value>>>) {
    let hits: Arc<Mutex<Vec<Value>>> = Arc::new(Mutex::new(Vec::new()));
    let st = FakePlugin {
        hits: hits.clone(),
        token: token.to_string(),
    };

    async fn wake(
        State(st): State<FakePlugin>,
        headers: axum::http::HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let got = headers
            .get("x-console-internal")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .trim()
            .to_string();
        if got.is_empty() {
            return (
                StatusCode::UNAUTHORIZED,
                Json(serde_json::json!({ "ok": false, "code": "internal-token-required" })),
            );
        }
        if got != st.token {
            return (
                StatusCode::FORBIDDEN,
                Json(serde_json::json!({ "ok": false, "code": "invalid-internal-token" })),
            );
        }
        st.hits.lock().unwrap().push(body.clone());
        // 真实插件回的是**它实际绑定的那个会话**（`wake()` 的 `target.sessionId`），
        // 所以这里回显请求体带来的 sessionId —— 写成固定串会让
        // 「投对会话」这条判据失效（假端点比真端点宽松，正是要避免的坑）。
        let sid = body
            .get("sessionId")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        (
            StatusCode::OK,
            Json(serde_json::json!({ "ok": true, "sessionId": sid })),
        )
    }

    let app = Router::new()
        .route("/console/wake", post(wake))
        .with_state(st);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("127.0.0.1:{}", addr.port()), hits)
}

/// 造一个状态，并把它指向给定的控制面数据根（`bindings.json` 读这里）。
pub fn state_at(dir: &std::path::Path, limits: Limits) -> Arc<AppState> {
    let mut st = console_garden::http::test_state(dir, limits);
    // `test_state` 已经把 control 指到同一个 dir；这里再显式包一层，
    // 提醒读代码的人「绑定的正本在 dir/control/bindings.json」。
    let _ = &st.control;
    Arc::get_mut(&mut st).unwrap().internal_token = "test-token".to_string();
    st
}

/// 照旧写法造一个 `AppState`：可注入适配器与「已配置的模块」。
///
/// ⚠️ 这是**从原 `pc-console` 的测试脚手架搬过来的兼容层**。
/// 原测试直接在 `tests/*.rs` 里写 `Arc::new(AppState { .. })` 字面量，
/// 而改造后 `AppState` 多了 `switches` / `control` / `internal_token` /
/// `workspace_path` / `god` / `http` 六个字段。与其在六个测试文件里各抄一份
/// 初始化，不如在这里收口——将来再加字段只改这一处。
///
/// ⚠️ 注意 `configured_roles` 与 `settings::Switches` 是**两层独立判据**：
/// 这里传进来的 `roles` 表示「配置里配了 program」，默认 `Switches` 三个开关
/// 全关，所以 `has_role` 仍然是 false。想让它真的可用，测试还得调
/// `POST /v1/config/switches` 或者直接改 `switches`。
/// 原测试的语义是「配了就可用」，所以这里顺手把对应开关也打开——
/// 否则搬过来的每一条都会变成「未接通」，测的东西就跑偏了。
pub fn state_with_roles(
    dir: &std::path::Path,
    limits: Limits,
    adapter: Option<console_garden::http::SharedAdapter>,
    roles: Vec<console_garden::models::ModelRole>,
) -> Arc<AppState> {
    use console_garden::models::ModelRole;
    let st = state_at(dir, limits);
    // 把对应的模型开关打开，保持原测试「配了即可用」的语义。
    // 没有 roles 就不动开关：那种测试本来就在验「未接通」。
    if !roles.is_empty() {
        let mut sw = st.switch_store();
        sw.patch(&console_garden::settings::SwitchPatch {
            speech_input: Some(roles.contains(&ModelRole::SpeechInput)),
            speech_output: Some(roles.contains(&ModelRole::SpeechOutput)),
            motion: Some(roles.contains(&ModelRole::Motion)),
            // ⚠️ 刻意**不碰** vrMode：这里只是想「单独打开某几个模型」，
            //    走 vrMode 会连带锁住 hearingRouting，把听觉相关的老测试全带偏。
            ..Default::default()
        })
        .expect("打开测试用开关");
    }
    // `adapter` / `configured_roles` 是 `AppState` 的 pub 字段，
    // 但 `Arc` 里的内容要独占才能改。上面没别处持有引用，`get_mut` 一定成功。
    let mut owned = st;
    {
        let inner = Arc::get_mut(&mut owned).expect("刚建好，没人共享");
        inner.adapter = adapter;
        inner.configured_roles = roles;
    }
    owned
}

/// 给某个 agent 绑一条 `purpose` 会话。
pub fn bind(st: &Arc<AppState>, agent: &str, purpose: &str, session: &str, host: &str) {    st.control
        .set_binding(
            agent,
            purpose,
            session,
            console_shared::store::FieldPatch::Set(host.to_string()),
            console_shared::store::FieldPatch::Set(st.workspace_path.clone()),
            None,
        )
        .expect("写绑定")
        .expect("没有版本冲突");
}

/// 打开/关掉听觉距离路由。
///
/// # 为什么测试需要这个显式开关
///
/// 2026-12-14（二审 P0-1）修好接线之前，`hearingRouting` 是个假开关：听觉**永远**
/// 按 5m/15m 衰减。那批老测试（`proximity_routing_*`、`mid_distance_nudge_*`）
/// 验的正是衰减规则，所以在"接线修好、默认 false = 全场可闻"之后，它们会红。
///
/// 正确做法**不是**把默认值改成 true（那会让 2D 沙盘默认行为被动），
/// 而是让这些测试**显式声明**自己要验哪一支 —— 测试本来就该说清它验的是什么。
pub fn set_hearing_routing(st: &Arc<AppState>, on: bool) {
    if let Err(e) = st.switch_store().patch(&console_garden::settings::SwitchPatch {
        hearing_routing: Some(on),
        ..Default::default()
    }) {
        // ⚠️ `vrMode` 为 true 时会拒绝关掉它。测试里不该出现那个状态，
        //    真撞上了要立刻看见，不能静默跳过（否则"以为打开了其实没打开"）。
        panic!("设置 hearingRouting 失败：{e}");
    }
}

/// **兼容层**：模拟原 `POST /v1/hosts/bind`。
///
/// ⚠️ 那条端点已删（宿主绑定归 UC 控制面 `bindings.json`）。
/// 但原测试里几十处都在用它表达一件事：「这个角色有个会话可以接活」。
/// 那件事在 UC 之后由 **garden 绑定** 表达，所以这个 helper 直接把绑定
/// 写进 `bindings.json`——语义等价，不用在几十处各写一遍
/// `st.control.set_binding(..)`。
///
/// `host` 传空串：这些用例大多不验真投递，而空 host 会让唤醒记 silent
/// 而不是去连一个不存在的端口（连端口失败会让测试变慢且不稳定）。
pub fn bind_host(st: &Arc<AppState>, character_id: &str, session_id: &str) {
    bind(st, character_id, "garden", session_id, "");
}

/// 打一次内存路由。
///
/// ⚠️ 必须**手动塞 `ConnectInfo`**：`/v1/scene/connect` 与 `POST /v1/config/switches`
///    用了 `ConnectInfo<SocketAddr>` 判「本机还是局域网」。真跑服务时 axum 从
///    TCP 连接里填它；走 `oneshot` 的内存路由没有连接，提取器会失败 ⇒ 500。
///
///    2026-12-14 实撞：加鉴权之后 `tests/board.rs` 十条全挂，报的是
///    「建实例失败：null」—— 看起来像业务逻辑坏了，其实只是测试夹具缺个扩展。
///
///    默认塞回环（`127.0.0.1`），因为绝大多数用例要的是"本机全放行"。
///    要测局域网行为请用 [`call_from`]。
pub async fn call(st: &Arc<AppState>, req: Request<Body>) -> (StatusCode, Value) {
    call_from(st, req, std::net::SocketAddr::from(([127, 0, 0, 1], 0))).await
}

/// 同 [`call`]，但指定来源地址。测局域网鉴权用这个。
pub async fn call_from(
    st: &Arc<AppState>,
    mut req: Request<Body>,
    peer: std::net::SocketAddr,
) -> (StatusCode, Value) {
    req.extensions_mut()
        .insert(axum::extract::ConnectInfo(peer));
    let res = router(st.clone()).oneshot(req).await.expect("路由");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 8 * 1024 * 1024)
        .await
        .expect("body");
    let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, v)
}

pub async fn post_json(st: &Arc<AppState>, path: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("POST")
        .uri(path)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    call(st, req).await
}

pub async fn get_uri(st: &Arc<AppState>, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method("GET")
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    call(st, req).await
}

/// 新建一个花园实例，返回 `sceneRunId`。
pub async fn connect(st: &Arc<AppState>) -> String {
    let (status, v) = post_json(st, "/v1/scene/connect", serde_json::json!({})).await;
    assert_eq!(status, StatusCode::OK, "建实例失败：{v}");
    v["sceneRunId"]
        .as_str()
        .expect("该有 sceneRunId")
        .to_string()
}

/// 摆一个角色进场（走调试接口，与真实路径同一套业务代码）。
pub async fn presence(
    st: &Arc<AppState>,
    who: &str,
    present: bool,
    x: f64,
    z: f64,
    player: (f64, f64),
) -> Value {
    let (status, v) = post_json(
        st,
        "/v1/debug/presence",
        serde_json::json!({
            "characterId": who,
            "present": present,
            "position": [x, z],
            "playerPosition": [player.0, player.1],
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "presence 失败：{v}");
    v
}

// ---------------------------------------------------------------------------
// 假模型适配器（从原 `_fixa/pc-console/tests/common/mod.rs` 原样搬过来）
// ---------------------------------------------------------------------------
//
// 搬过来的理由：这不是脚手架细节，而是**测试的判据来源**。
// `transcribe_calls` / `synthesize_calls` / `motion_calls` 这三个计数器
// 撑着「同一段录音只转写一次」「无 TTS 时发言不假装播」那几条关键断言。
// 重写一份会让那些断言悄悄换成另一套语义。

use console_garden::models::{
    GeneratedMotion, JobOutcome, ModelAdapter, Synthesis, SynthesizedChunk, Transcription,
};
use std::sync::atomic::{AtomicUsize, Ordering};

/// 一个可控的假适配器。
///
/// `text` 是要返回的转写；`fail` 控制返回失败；`delay_ms` 模拟推理耗时。
/// 调用次数记下来，验证「同一段录音只转写一次」。
pub struct FakeAdapter {
    pub text: String,
    pub fail: bool,
    pub delay_ms: u64,
    /// 2026-12-17：生成动作时返回的源载荷（BVH 文本）。`None` 用旧的占位字节
    /// （不是合法 BVH，重定向会失败——测「没有规格/坏源包」的路径用）。
    pub motion_bvh: Option<Vec<u8>>,
    pub transcribe_calls: Arc<AtomicUsize>,
    pub synthesize_calls: Arc<AtomicUsize>,
    pub motion_calls: Arc<AtomicUsize>,
}

impl FakeAdapter {
    pub fn ok(text: &str) -> Arc<Self> {
        Arc::new(Self {
            text: text.to_string(),
            fail: false,
            delay_ms: 0,
            motion_bvh: None,
            transcribe_calls: Arc::new(AtomicUsize::new(0)),
            synthesize_calls: Arc::new(AtomicUsize::new(0)),
            motion_calls: Arc::new(AtomicUsize::new(0)),
        })
    }

    /// 2026-12-17：生成动作时返回一段真实可解析的 BVH（重定向链路测试用）。
    pub fn with_motion_bvh(bvh: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            text: String::new(),
            fail: false,
            delay_ms: 0,
            motion_bvh: Some(bvh),
            transcribe_calls: Arc::new(AtomicUsize::new(0)),
            synthesize_calls: Arc::new(AtomicUsize::new(0)),
            motion_calls: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn slow(text: &str, delay_ms: u64) -> Arc<Self> {
        Arc::new(Self {
            text: text.to_string(),
            fail: false,
            delay_ms,
            motion_bvh: None,
            transcribe_calls: Arc::new(AtomicUsize::new(0)),
            synthesize_calls: Arc::new(AtomicUsize::new(0)),
            motion_calls: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub fn failing() -> Arc<Self> {
        Arc::new(Self {
            text: String::new(),
            fail: true,
            delay_ms: 0,
            motion_bvh: None,
            transcribe_calls: Arc::new(AtomicUsize::new(0)),
            synthesize_calls: Arc::new(AtomicUsize::new(0)),
            motion_calls: Arc::new(AtomicUsize::new(0)),
        })
    }
}

impl ModelAdapter for FakeAdapter {
    fn transcribe<'a>(
        &'a self,
        _wav: &'a [u8],
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Transcription>> + Send + 'a>>
    {
        Box::pin(async move {
            self.transcribe_calls.fetch_add(1, Ordering::SeqCst);
            if self.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            }
            if self.fail {
                return JobOutcome::WorkerFailed {
                    message: "假适配器：故意失败".into(),
                };
            }
            JobOutcome::Ok(Transcription {
                text: self.text.clone(),
                emotion: None,
                elapsed_ms: self.delay_ms,
                vad_skipped: false,
            })
        })
    }

    fn synthesize<'a>(
        &'a self,
        _text: &'a str,
        _voice_id: Option<&'a str>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<Synthesis>> + Send + 'a>>
    {
        Box::pin(async move {
            self.synthesize_calls.fetch_add(1, Ordering::SeqCst);
            JobOutcome::Ok(Synthesis {
                chunks: vec![SynthesizedChunk {
                    bytes: vec![0u8; 16],
                    duration_ms: 100,
                }],
                elapsed_ms: 1,
                voice_info: Default::default(),
            })
        })
    }

    fn generate_motion<'a>(
        &'a self,
        _prompt: &'a str,
        _posture: console_garden::protocol::Posture,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = JobOutcome<GeneratedMotion>> + Send + 'a>>
    {
        Box::pin(async move {
            self.motion_calls.fetch_add(1, Ordering::SeqCst);
            if self.delay_ms > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(self.delay_ms)).await;
            }
            if self.fail {
                return JobOutcome::WorkerFailed {
                    message: "假适配器：故意失败".into(),
                };
            }
            JobOutcome::Ok(GeneratedMotion {
                asset_id: format!("motion-{}", self.motion_calls.load(Ordering::SeqCst)),
                source_skeleton: "soma77".into(),
                duration_ms: 2000,
                elapsed_ms: 1,
                bytes: self.motion_bvh.clone().unwrap_or_else(|| {
                    b"HIERARCHY\nROOT Root\nMOTION\nFrames: 2\n".to_vec()
                }),
            })
        })
    }
}
