//! 启动：解析配置、打开数据库、建四个开关、启动监听和关闭。
//!
//! # 与改造前的差别
//!
//! 1. **配置来源改成「环境变量优先」**。原来的 `main` 只吃一个 TOML 路径，
//!    而 `console-supervisor` 拉起这个进程时是一个配置文件都不给的——
//!    全靠 `GARDEN_PORT` / `GARDEN_DATA_DIR` / `CONSOLE_DATA_ROOT` 注入。
//!    照搬原来的读法，supervisor 拉起后端口会跑到默认值、数据跑到别处。
//! 2. **多了一整套「开关 → 配置」的联动**：三个模型开关关着时，
//!    `configured_roles` 里就不该有那三个角色，于是 `/v1/write` 的动作、
//!    语音合成、语音转写都会明确回「未接通」。这道闸在这里收口，
//!    不散到三个 handler 里。
//! 3. `tracing` 初始化保留（诊断要靠它），但默认级别降到 `info`，
//!    并且把 `listen` 与四个开关值打出来——一启动就能确认注入对不对。

use std::path::Path;
use std::sync::{Arc, Mutex};

use console_garden::protocol::ENVELOPE_VERSION;
use console_garden::settings::SwitchStore;
use console_garden::{http, load_file_config, models, store::Store, Config};

#[tokio::main]
async fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    // ① 配置文件：第一个参数可选。给不给都能跑。
    let cfg_path = std::env::args().nth(1);
    let ext_root = console_garden::find_extension_root();
    let file_cfg = match cfg_path.as_deref().map(Path::new) {
        Some(p) => match load_file_config(p) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("配置读取失败：{e}");
                return std::process::ExitCode::FAILURE;
            }
        },
        None => {
            // 没给就试扩展根下的 config.toml；再没有就是 None。
            match load_file_config(&ext_root.join("config.toml")) {
                Ok(c) => c,
                Err(e) => {
                    eprintln!("{} 读取失败：{e}", ext_root.join("config.toml").display());
                    return std::process::ExitCode::FAILURE;
                }
            }
        }
    };
    let mut cfg = Config::resolve(file_cfg, &ext_root);

    // ①b 自动发现 worker 入口 + 权重 + Python 运行时（2026-12-17）。
    //    手写 program 优先；这里只补 program 为空的角色。发现成功只代表「配置就绪」，
    //    运行时开关默认仍是三个模型全关（见下面 has_role / 闸门），关着绝不拉起。
    let discovery_notes = models::discovery::discover_workers(&mut cfg.models, &cfg.workers_dir, &cfg.models_dir);
    for n in &discovery_notes {
        if n.ready {
            tracing::info!(
                "模型 {}：{}（python={}，入口={}）",
                n.role.as_str(), n.reason,
                n.python.as_deref().unwrap_or("-"),
                n.entry.as_deref().unwrap_or("-")
            );
        } else {
            tracing::warn!("模型 {} 未就绪：{}", n.role.as_str(), n.reason);
        }
    }

    // ② 目录：数据与工作区必须存在，否则第一次跑就到处 ENOENT。
    for d in [&cfg.data_dir, &cfg.workspace_dir] {
        if let Err(e) = std::fs::create_dir_all(d) {
            eprintln!("建目录失败（{}）：{e}", d.display());
            return std::process::ExitCode::FAILURE;
        }
    }

    // ②b 动作重定向规格（2026-12-17）：`<data_dir>/retarget.json` 优先，其次扩展根下的
    //     retarget.json。两份都没有 → 空表（动作生成后明确失败，不把 BVH 当 rot-track 下发）。
    //     规格文件损坏时直接拒绝启动：带着坏规格跑，每一帧动作都是错的姿势。
    let retarget_path = if cfg.data_dir.join("retarget.json").exists() {
        cfg.data_dir.join("retarget.json")
    } else {
        ext_root.join("retarget.json")
    };
    let retarget = match console_garden::retarget::RetargetConfig::load(&retarget_path) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("重定向规格读取失败（{}）：{e}", retarget_path.display());
            return std::process::ExitCode::FAILURE;
        }
    };
    if retarget.is_empty() {
        tracing::warn!(
            "没有动作重定向规格（{} 不存在或为空）：动作生成后会明确失败，不会把 BVH 当轨道下发",
            retarget_path.display()
        );
    } else {
        tracing::info!(
            "动作重定向规格：{} 个角色（{}）",
            retarget.characters.len(),
            retarget_path.display()
        );
    }

    // ③ 库。
    let store = match Store::open(&cfg.data_dir) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("数据目录打不开（{}）：{e}", cfg.data_dir.display());
            return std::process::ExitCode::FAILURE;
        }
    };

    // ④ 八个开关：从 GARDEN_DATA_DIR 读，缺省「三模型关、并发开」。
    //    等值包在 Arc<Mutex<..>> 里，既给 AppState 用，也给 SubprocessAdapter 的
    //    运行期闸门共享（热开关靠它即时生效）。
    let switches = Arc::new(Mutex::new(SwitchStore::open(&cfg.data_dir)));
    let sw = switches.lock().unwrap_or_else(|p| p.into_inner()).get();

    // ⑤ 只把「配置层启用且配了 program」的模块算进 configured_roles。
    //
    //    ⚠️ 这里**不再**看运行期开关（2026-12-17 改）。configured_roles 的语义是
    //    「配置就绪」——`/v1/status` 的 `models[].configured` 要如实反映自动发现结果，
    //    不能因为开关默认关着就报 false。真正「现在能不能用」由 `has_role` / `require_adapter`
    //    在每次调用时读实时开关判定；`SubprocessAdapter` 还有一道闸门兜底。
    let configured_roles: Vec<models::ModelRole> = models::ModelRole::all()
        .into_iter()
        .filter(|r| {
            let w = cfg.models.get(*r);
            w.enabled && w.program.is_some()
        })
        .collect();

    if configured_roles.is_empty() {
        tracing::warn!(
            "没有任何模型模块可用（开关默认全关、且没配 program）：\
             转写/合成/动作会明确回报未接通，不会伪造结果"
        );
    } else {
        tracing::info!("已配置的模型模块：{:?}（运行期开关默认仍全关，需打开才拉起）", configured_roles);
    }

    // ⑥ 适配器。**即使一个模块都没配也建一个**：
    //    它内部会按角色回可诊断的错误（「未接通」/「已停用」），
    //    比自己判空后回一条笼统的 503 更有用。
    //    闸门：每次请求都实时读开关——关着立刻 Disabled，绝不拉起。
    let gate_switches = switches.clone();
    let gate: Arc<dyn Fn(models::ModelRole) -> bool + Send + Sync> = Arc::new(move |role| {
        gate_switches
            .lock()
            .map(|g| g.model_enabled(role))
            .unwrap_or(false)
    });
    let adapter: Option<http::SharedAdapter> = Some(Arc::new(
        models::subprocess::SubprocessAdapter::new(
            cfg.models.clone(),
            cfg.limits.max_restarts,
            std::time::Duration::from_millis(cfg.limits.model_timeout_ms),
        )
        .with_gate(gate),
    ));

    // ⑦ 控制面：`bindings.json` 的读取入口 + 内部凭条。
    let control = console_shared::store::ControlStore::new(&cfg.console_data_root);
    let internal_token = cfg.internal_token();
    if internal_token.trim().is_empty() {
        tracing::warn!(
            "读不到内部凭条（{}）：花园唤醒会全部记 silent，不会假装送达",
            cfg.control_dir().join("internal.token").display()
        );
    }

    let workspace_path = cfg.workspace_dir.to_string_lossy().to_string();

    let state = Arc::new(http::AppState {
        limits: cfg.limits.clone(),
        store: Mutex::new(store),
        scenes: Mutex::new(Default::default()),
        scene_create_times: Mutex::new(Default::default()),
        dialogues: Mutex::new(Default::default()),
        adapter,
        configured_roles,
        switches,
        control,
        internal_token,
        workspace_path: workspace_path.clone(),
        god: console_garden::god_view::GodView::new(cfg.limits.god_view_capacity),
        http: reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build console-garden http client"),
        auth: console_garden::auth::LanAuth::new(),
        voices: Mutex::new(console_garden::voices::VoiceStore::open(&cfg.data_dir)),
        cards: Mutex::new(Default::default()),
        data_dir: cfg.data_dir.clone(),
        members: Mutex::new(console_garden::members::MemberStore::open(&cfg.data_dir)),
        step_ctx: Mutex::new(Default::default()),
        audio_dedup: Arc::new(console_garden::audio_dedup::AudioDedup::new()),
        retarget,
        ops: {
            let o = console_garden::ops::OpsState::new(&cfg.data_dir);
            o.opt.lock().unwrap_or_else(|p| p.into_inner()).steer_busy = true;
            o
        },
        debug_agents: Mutex::new(None),
    });

    tracing::info!(
        "console-garden 启动，协议 v{ENVELOPE_VERSION}，监听 {}，数据 {}，工作区 {}",
        cfg.listen,
        cfg.data_dir.display(),
        workspace_path
    );
    tracing::info!(
        "开关：vrMode={} speech_input={} speech_output={} motion={} \
         hearing_routing={} random_wake={} lan_enabled={} concurrency_mode={}",
        sw.vr_mode,
        sw.speech_input,
        sw.speech_output,
        sw.motion,
        sw.hearing_routing,
        sw.random_wake,
        sw.lan_enabled,
        sw.concurrency_mode
    );
    // 启动时就提示一次「VR 开着但模型没起来」——
    // 这个组合是**允许**的（用户可以单独关掉某个模型），但极可能是误操作，
    // 而它的表现是"角色听不见也不说话"，没有任何报错。
    if sw.vr_mode && !(sw.speech_input && sw.speech_output && sw.motion) {
        tracing::warn!(
            "vrMode 已开，但模型开关没有全开（speech_input={} speech_output={} motion={}）：\
             这是允许的，但如果是误操作，角色会听不见或不说话",
            sw.speech_input,
            sw.speech_output,
            sw.motion
        );
    }
    if sw.lan_enabled {
        tracing::info!(
            "lanEnabled=true：局域网接入需要先 POST /v1/scene/connect 握手取令牌，\
             未握手只能访问 /healthz"
        );
    }

    // 启动时如果 VR 模式已开启，后台异步预热所有已启用且已配置的模型 worker。
    if sw.vr_mode {
        if let Some(adapter) = state.adapter.as_ref() {
            for role in &state.configured_roles {
                if sw.model_enabled(*role) {
                    let a = adapter.clone();
                    let r = *role;
                    tokio::task::spawn_blocking(move || a.prewarm_role(r));
                }
            }
        }
    }

    // 定期清旧数据。不跑的话 seen_event 与 host_history 只增不删，
    // 一场几小时的会话就能把库撑到几百 MB。
    spawn_pruner(state.clone());

    // 随机唤醒（seq=2162 第 2 项）：5–15 分钟均匀抽样，全花园滚动 1 小时上限 3 次。
    console_garden::random_wake::spawn_random_waker(state.clone());

    if let Err(e) = http::serve(state, &cfg.listen).await {
        eprintln!("监听失败：{e}");
        return std::process::ExitCode::FAILURE;
    }
    std::process::ExitCode::SUCCESS
}

/// 起一个后台任务定期清旧数据。
///
/// 间隔为 0 表示不清（测试与调试用）。清理失败只记日志、不退出：
/// 库涨大是慢性病，不该让服务当场挂掉。
fn spawn_pruner(state: Arc<http::AppState>) {
    let interval = state.limits.prune_interval_secs;
    if interval == 0 {
        tracing::info!("pruneIntervalSecs = 0，不启用旧数据清理");
        return;
    }
    let keep_events = state.limits.event_retention;
    let keep_history = state.limits.history_retention;
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(interval));
        // 第一次 tick 会立刻触发；跳过它，让启动阶段先干净地服务。
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let result = {
                let store = state.store.lock().expect("store 锁");
                store.prune(keep_events, keep_history)
            };
            match result {
                Ok((0, 0)) => tracing::debug!("旧数据清理：没有需要删除的行"),
                Ok((events, history)) => {
                    tracing::info!("旧数据清理：删掉 {events} 条去重记录、{history} 条已回执历史")
                }
                Err(e) => tracing::warn!("旧数据清理失败（不影响服务）：{e}"),
            }
        }
    });
}
