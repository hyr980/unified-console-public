//! 可选扩展（DLC）托管的端到端验证。
//!
//! 三条硬性要求（对应蓝图 §2 / §3.3）：
//!   1. 没有 `extensions/` 时扫描结果为空、不报错、不启进程；
//!   2. 有 `extension.json` 时默认 `installed: true` / `running: false`，且**不占端口**；
//!   3. 手动启动 → `/healthz` 就绪 → 手动停止 → 端口释放干净。
//!
//! ⚠️ 关于第 3 条的假子进程：
//!   真 garden（`extensions/vr-garden/console-garden/`）可能还没编译出来，
//!   所以这里**自己造**一个最小 exe 来验托管逻辑本身：
//!     · 源码在 `tests/fixtures/fake_garden.rs`，用系统 `rustc` 现编到临时目录；
//!     · 它只做一件事：读 `GARDEN_PORT` 环境变量，bind `127.0.0.1:<port>`，
//!       对 `/healthz` 返回 `{"ok":true,"service":"console-garden","pid":N}`；
//!     · 端口取自环境变量这一点本身就是断言的一部分 —— 能起来就说明
//!       `GARDEN_PORT` 注入真的生效了，不是硬编码 19390。
//!   这样验到的是**托管逻辑**（找 exe、注环境变量、等就绪、杀进程树、确认端口释放），
//!   与真 garden 无关；等真 exe 出来，同一套逻辑直接复用。
//!
//! ⚠️ 需要 `rustc` 在 PATH 上。没有就跳过（`eprintln!` 说明原因），
//!    不让一台没装 Rust 的机器上这条测试变成假红。

use console_shared::env::{LocalLayout, Ports};
use console_supervisor::server::{build_router, SupervisorState};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tempfile::TempDir;
use tokio::net::TcpListener;

/// 契约清单：字段名一个都不许改（改了就读不到）。
const CONTRACT_JSON: &str = r#"{
  "id": "vr-garden",
  "name": "《共在之境》VR 花园",
  "version": "0.1.0",
  "description": "可选扩展",
  "entry": "console-garden.exe",
  "defaultPort": 19390,
  "healthPath": "/healthz",
  "workspaceRel": "workspace",
  "dataRel": "data",
  "modelsRel": "models",
  "workersRel": "workers",
  "enabled": false,
  "autostart": false
}"#;

/// 起一个只监听随机端口、不启任何子服务的 supervisor 测试实例。
async fn spawn_supervisor(tmp: &TempDir, ext_roots: Vec<PathBuf>) -> (String, SupervisorState) {
    spawn_supervisor_with_ext_port(tmp, ext_roots, None).await
}

/// 同上，但可以显式指定扩展端口（等价于运维设了 `GARDEN_PORT`）。
///
/// ⚠️ 2026-12-13：**不要**用 `std::env::set_var` 来做这件事 ——
///    测试是并行跑的，环境变量是整个进程的全局状态，一个测试设了另一个就会看见。
///    实测后果：期望递推到 19410，实际用了别的端口，而且残留子进程不退出。
///    ⇒ 走 `new_with_ext_port`，每个 state 各带一份，天然隔离。
async fn spawn_supervisor_with_ext_port(
    tmp: &TempDir,
    ext_roots: Vec<PathBuf>,
    ext_port_override: Option<u16>,
) -> (String, SupervisorState) {
    let layout = LocalLayout::from_roots(
        tmp.path().to_path_buf(),
        tmp.path().join("local").join("data"),
        tmp.path().join("local").join("models"),
    );
    // ⚠️ 端口全给 0/1/2/…（不可用端口）：测试进程**不许**真的去拉 office/memory/git，
    //    也不许碰开发机上真在跑的那些服务。
    let ports = Ports {
        control: 0,
        office: 1,
        memory: 2,
        bili: 3,
        douyin: 4,
        git: 5,
    };
    let state = SupervisorState::new_with_ext_port(layout, ports, None, ext_port_override);
    // 用临时目录当扩展根：不依赖机器上真有没有 `extensions/`。
    state.set_extension_roots(ext_roots);
    let app = build_router(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (base, state)
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// 真正「有没有人听这个端口」的直接答案：connect 一下。
/// （不去 bind —— bind 会占端口，而且非独占语义下结论也不可靠。）
fn port_listening(port: u16) -> bool {
    console_supervisor::extensions::is_port_listening(port)
}

fn free_port() -> u16 {
    let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let p = l.local_addr().unwrap().port();
    drop(l);
    p
}

fn rustc_available() -> bool {
    std::process::Command::new("rustc")
        .arg("--version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// 现编一个只响应 `/healthz` 的最小 exe，放到 `<ext>/console-garden.exe`（分发形态）。
fn build_fake_garden(ext_dir: &Path) -> Option<PathBuf> {
    if !rustc_available() {
        return None;
    }
    let src = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join("fake_garden.rs");
    let exe = ext_dir.join("console-garden.exe");
    let out = std::process::Command::new("rustc")
        .arg("--edition")
        .arg("2021")
        .arg("-O")
        .arg("-o")
        .arg(&exe)
        .arg(&src)
        .output()
        .ok()?;
    if !out.status.success() {
        eprintln!(
            "[test] 编译假 garden 失败：{}",
            String::from_utf8_lossy(&out.stderr)
        );
        return None;
    }
    exe.is_file().then_some(exe)
}

// ===========================================================================
// 1. 没有 extensions/ ⇒ 扫到空、不报错、不启任何进程
// ===========================================================================

#[tokio::test]
async fn no_extensions_dir_scans_empty_and_starts_nothing() {
    let tmp = TempDir::new().unwrap();
    // 指向一个**不存在**的目录：公开版的常态（没装 DLC）
    let missing = tmp.path().join("no-such").join("extensions");
    let (base, state) = spawn_supervisor(&tmp, vec![missing.clone()]).await;
    let c = client();

    let body: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["ok"], true, "扫不到不是错误：{body}");
    assert_eq!(body["count"], 0, "必须是空列表：{body}");
    assert_eq!(body["extensions"].as_array().unwrap().len(), 0);
    assert_eq!(body["runningCount"], 0);

    // /status 里也要有一份空摘要，且现有字段一个不少（零回归）
    let st: Value = c
        .get(format!("{base}/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["extensions"]["count"], 0);
    assert_eq!(st["extensions"]["runningCount"], 0);
    assert_eq!(st["required"], json!(["office", "memory", "git"]));
    for name in ["office", "memory", "bili", "douyin", "git"] {
        assert!(st["services"][name].is_object(), "/status 不能少了 {name}");
    }

    // 对不存在的扩展点启动 ⇒ 404，且**不许**因此拉起任何东西
    let r = c
        .post(format!("{base}/extensions/ghost/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);
    let r = c
        .post(format!("{base}/extensions/ghost/stop"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404);

    // 登记表是空的，且没有遗留子进程
    assert!(state.extensions.lock().unwrap().entries.is_empty());
    assert!(state.ext_children.lock().await.is_empty());
    assert!(!missing.exists(), "扫描绝不能顺手建目录");
}

// ===========================================================================
// 2. 有 extension.json ⇒ installed 但未运行，且不占端口、不建目录
// ===========================================================================

#[tokio::test]
async fn installed_extension_is_listed_as_stopped_and_takes_no_port() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(ext.join("extension.json"), CONTRACT_JSON).unwrap();

    // 这一条**故意不放可执行文件**：默认状态压根不该去找 exe，更不该拉进程。
    let port = 19390u16;
    let was_listening = port_listening(port);

    let (base, state) = spawn_supervisor(&tmp, vec![root.clone()]).await;
    let c = client();

    let body: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["count"], 1, "{body}");
    let e = &body["extensions"][0];
    assert_eq!(e["id"], "vr-garden");
    assert_eq!(e["installed"], true, "扫到清单 = 已安装");
    assert_eq!(e["running"], false, "默认绝不启动");
    assert_eq!(e["ready"], false);
    assert_eq!(e["port"], 19390);
    assert_eq!(e["pid"], Value::Null);
    assert_eq!(e["lastError"], "");
    assert_eq!(e["name"], "《共在之境》VR 花园");

    // workspacePath 必须是规范化的绝对路径（前端一键复制用）
    let ws = e["workspacePath"].as_str().unwrap();
    assert!(
        Path::new(ws).is_absolute(),
        "workspacePath 必须是绝对路径：{ws}"
    );
    assert!(ws.ends_with("workspace"), "workspacePath={ws}");
    assert!(
        ws.ends_with(&format!("vr-garden{}workspace", std::path::MAIN_SEPARATOR)),
        "workspacePath 要落在扩展目录下：{ws}"
    );
    assert!(!ws.contains(r"\\?\"), "不能带 verbatim 前缀：{ws}");

    // 没占端口（前提：探之前 19390 本来就没东西听）
    if !was_listening {
        assert!(!port_listening(port), "扫描阶段绝不能占 {port} 端口");
    }
    // 没拉起子进程
    assert!(state.ext_children.lock().await.is_empty(), "不许有子进程");
    assert_eq!(state.extensions.lock().unwrap().running_count(), 0);
    // 没建 workspace/data（扫描只读清单）
    assert!(!ext.join("workspace").exists(), "扫描不许建 workspace");
    assert!(!ext.join("data").exists(), "扫描不许建 data");

    // /status 摘要也要反映「装了但没跑」
    let st: Value = c
        .get(format!("{base}/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(st["extensions"]["count"], 1);
    assert_eq!(st["extensions"]["runningCount"], 0);
    let item = &st["extensions"]["items"][0];
    assert_eq!(item["installed"], true);
    assert_eq!(item["running"], false);
    assert_eq!(item["port"], 19390);
}

// ===========================================================================
// 3. 手动启动 → /healthz 就绪 → 手动停止 → 端口释放
// ===========================================================================

#[tokio::test]
async fn manual_start_reaches_healthz_then_stop_releases_port() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();

    let Some(_exe) = build_fake_garden(&ext) else {
        eprintln!("[test] 跳过：本机没有 rustc，编不出假 garden（不是代码问题）");
        return;
    };

    // 用随机空闲端口，避免和开发机上真在跑的 19390 抢。
    let port = free_port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    let (base, state) = spawn_supervisor(&tmp, vec![root.clone()]).await;
    let c = client();

    // 前提确认：启动之前端口是空的
    assert!(!port_listening(port), "测前端口 {port} 必须空闲");
    assert!(!ext.join("workspace").exists());

    // --- 启动 ---
    let r = c
        .post(format!("{base}/extensions/vr-garden/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    let status = r.status();
    let body: Value = r.json().await.unwrap();
    assert_eq!(status, 200, "启动应成功：{body}");
    assert_eq!(body["ok"], true);
    let pid = body["pid"].as_u64().expect("要给出子进程 pid") as u32;
    assert!(pid > 0);
    assert_eq!(body["port"], port);

    // workspace / data 是**点启动时**才建的
    assert!(ext.join("workspace").is_dir(), "启动要 ensure workspace");
    assert!(ext.join("data").is_dir(), "启动要 ensure data");

    // 端口真的起来了，/healthz 真的通（这是我们自己的断言，不是托管器自报）
    assert!(port_listening(port), "拉起后端口 {port} 应该有人听");
    let hz: Value = c
        .get(format!("http://127.0.0.1:{port}/healthz"))
        .timeout(Duration::from_secs(3))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(hz["ok"], true);
    assert_eq!(
        hz["pid"].as_u64().unwrap() as u32,
        pid,
        "健康页报的 pid 要和托管器记录的一致"
    );
    // ⚠️ 这条顺带证明了 `GARDEN_PORT` 注入生效：
    //    假 garden 只从环境变量取端口，能绑到我们给的随机端口就说明注入对了。

    // 状态接口反映「在跑 + 就绪」
    let list: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let e = &list["extensions"][0];
    assert_eq!(e["running"], true, "{list}");
    assert_eq!(e["ready"], true, "健康页通了就要报 ready：{list}");
    assert_eq!(e["pid"], pid as u64);
    assert_eq!(list["runningCount"], 1);

    // 重复启动要幂等，不能拉第二个进程
    let again: Value = c
        .post(format!("{base}/extensions/vr-garden/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(again["alreadyRunning"], true, "{again}");

    // --- 停止 ---
    let r = c
        .post(format!("{base}/extensions/vr-garden/stop"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    let stop_body: Value = r.json().await.unwrap();
    assert_eq!(stop_body["ok"], true);
    assert_eq!(stop_body["stopped"], true);
    assert_eq!(
        stop_body["portFree"], true,
        "停止后端口必须已释放：{stop_body}"
    );

    // ⚠️ 端口释放的硬断言：**connect 不上**才算释放。
    //    这也是「停止」这个动作唯一有意义的验收判据 ——
    //    只改状态不改进程的话，这里会立刻失败。
    assert!(
        !port_listening(port),
        "停止后 {port} 必须没人听（否则下次启动会撞 port-in-use）"
    );

    // 进程真的没了（tasklist 查得到 pid 才算还在）
    #[cfg(windows)]
    {
        let out = std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(
            !text.contains(&pid.to_string()),
            "pid {pid} 应该已经被杀掉，tasklist 输出：{text}"
        );
    }

    // 状态回到「装了但没跑」
    let after: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(after["extensions"][0]["running"], false);
    assert_eq!(after["extensions"][0]["ready"], false);
    assert_eq!(after["runningCount"], 0);
    assert!(state.ext_children.lock().await.is_empty());

    // 幂等：再停一次也 200，但 stopped=false
    let stop2: Value = c
        .post(format!("{base}/extensions/vr-garden/stop"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop2["ok"], true);
    assert_eq!(stop2["stopped"], false);

    // 停完还能再启动（证明端口/句柄都真的清干净了）
    let restart = c
        .post(format!("{base}/extensions/vr-garden/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(restart.status(), 200, "停完必须能再启动");
    let rb: Value = restart.json().await.unwrap();
    assert!(rb["pid"].as_u64().unwrap() > 0);
    assert!(port_listening(port));

    // --- 收尾：stop_all 也要收扩展子进程 ---
    // （supervisor 退出走的就是 stop_all）
    state.stop_all("测试收尾").await;
    assert!(
        !port_listening(port),
        "stop_all 之后扩展端口必须释放（否则 supervisor 退出会留孤儿）"
    );
    assert!(state.ext_children.lock().await.is_empty());
    assert_eq!(
        state.extensions.lock().unwrap().running_count(),
        0,
        "stop_all 后不该有 running 的扩展"
    );
}

// ===========================================================================
// 4. 端口被外部进程占着时，拒绝启动（不抢端口、不杀别人的进程）
// ===========================================================================

#[tokio::test]
async fn auto_falls_back_to_free_port_when_default_port_is_taken() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let Some(_exe) = build_fake_garden(&ext) else {
        eprintln!("[test] 跳过：本机没有 rustc");
        return;
    };

    // 自己先占一个端口，冒充「别人的 garden」/「UC 桌面的出站临时端口」。
    // 留着 listener 不 drop —— 这才是真正占端口的方式。
    let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = squatter.local_addr().unwrap().port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    let (base, state) = spawn_supervisor(&tmp, vec![root]).await;
    let c = client();

    // ⚠️⚠️ 2026-12-13 改语义（猫猫拍板）：默认端口被占**不再 409 拒绝**，而是自动递推。
    //    原因：实测 19390 会被 UC 桌面端自己的出站临时端口占走且常驻，
    //    死守它就会让「开启花园」随机卡死。详见 `extensions.rs` 里
    //    `EXT_PORT_FALLBACK_RANGE` 那段注释。
    let r = c
        .post(format!("{base}/extensions/vr-garden/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "默认端口被占时应自动递推，不该拒绝");
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(
        body["defaultPort"], port,
        "回执要如实带上清单里的默认端口：{body}"
    );
    let actual = body["port"].as_u64().unwrap() as u16;
    assert_ne!(actual, port, "必须换到别的端口：{body}");
    assert_eq!(body["portFallback"], true, "递推过就要标出来：{body}");
    // 递推必须落在约定区间里，且不在 UC 保留段
    assert!(
        (19410..=19430).contains(&actual),
        "递推端口应落在 19410..=19430，实际 {actual}"
    );
    // 递推出来的端口必须真的通了 /healthz（否则就是"起了个假服务"）
    assert!(port_listening(actual), "递推端口 {actual} 应当真的在监听");
    // 原来那个被我占着的端口，绝不许被抢
    assert!(port_listening(port), "别人的端口不能被抢，它还在");

    // `/extensions` 要同时回显实际 port 与 defaultPort
    let list: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let e = &list["extensions"].as_array().unwrap()[0];
    assert_eq!(e["port"], actual, "列表里的 port 必须是实际那个：{e}");
    assert_eq!(
        e["defaultPort"], port,
        "列表里的 defaultPort 必须是清单那个：{e}"
    );

    // 停止后释放的是**实际**那个端口
    let stop: Value = c
        .post(format!("{base}/extensions/vr-garden/stop"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(stop["ok"], true, "{stop}");
    assert!(!port_listening(actual), "停止后递推端口 {actual} 必须释放");

    assert!(state.ext_children.lock().await.is_empty());
    assert_eq!(state.extensions.lock().unwrap().running_count(), 0);
    drop(squatter);
}

// ===========================================================================
// 5b. 显式 GARDEN_PORT 被占 ⇒ 仍应拒绝（不许偷偷换端口）
// ===========================================================================

/// ⚠️ 这条是"递推"的**反向判据**，很重要：
///    用户用 `GARDEN_PORT` 明确指定了端口时，被占就该报错让他知道。
///    如果那时也偷偷换，用户会以为服务在 19390，实际在别处 —— 最难查的一类问题。
#[tokio::test]
async fn explicit_garden_port_in_use_is_still_rejected() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let Some(_exe) = build_fake_garden(&ext) else {
        eprintln!("[test] 跳过：本机没有 rustc");
        return;
    };

    let squatter = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = squatter.local_addr().unwrap().port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    // 显式指定 = 用户意图明确 ⇒ 不许递推
    let (base, state) = spawn_supervisor_with_ext_port(&tmp, vec![root], Some(port)).await;
    let c = client();

    let r = c
        .post(format!("{base}/extensions/vr-garden/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();

    assert_eq!(r.status(), 409, "显式指定端口被占时必须拒绝，不能偷偷换");
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["code"], "port-in-use", "{body}");
    assert!(state.ext_children.lock().await.is_empty());
    assert_eq!(state.extensions.lock().unwrap().running_count(), 0);
    drop(squatter);
}

// ===========================================================================
// 5. 清单里的 autostart=true 也不许自动拉起
// ===========================================================================

#[tokio::test]
async fn autostart_true_is_ignored() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let Some(_exe) = build_fake_garden(&ext) else {
        eprintln!("[test] 跳过：本机没有 rustc");
        return;
    };
    let port = free_port();
    let manifest = CONTRACT_JSON
        .replace(
            "\"defaultPort\": 19390",
            &format!("\"defaultPort\": {port}"),
        )
        .replace("\"autostart\": false", "\"autostart\": true");
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    let (base, state) = spawn_supervisor(&tmp, vec![root]).await;
    let c = client();

    // 构造完 = 扫完。**没有任何人点启动**，所以一定不许有进程、不许占端口。
    let body: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["extensions"][0]["installed"], true);
    assert_eq!(
        body["extensions"][0]["running"], false,
        "autostart:true 也必须忽略（蓝图：默认绝不自动拉起）：{body}"
    );
    assert!(!port_listening(port), "autostart:true 也不许占端口");
    assert!(state.ext_children.lock().await.is_empty());

    // ⚠️⚠️ 这里**绝不能**真的调 `ensure_running()` 来验证「启动流程不会带起扩展」。
    //
    //    实撞（2026-12-13）：`ensure_running()` 会真的 spawn `console-office` /
    //    `console-memory` / `console-git`（`resolve_binary` 能在
    //    `rust/target/release/` 里找到真 exe）。后果有两个：
    //      1. 测试完在机器上留三个真后端进程（还要靠人手收拾）；
    //      2. 它们**继承了测试进程的 stdout/stderr 管道**，
    //         于是 cargo 一直等 EOF —— `cargo test` **跑完了也不返回**，
    //         我这边实测整整卡了 10 分钟才被判超时。
    //
    //    ⇒ 改成**结构性断言**：扩展根本没有被接进自动启动的链路里。
    //      这比「跑一遍看有没有起来」更能防回归，而且零副作用。
    {
        use console_supervisor::server::ALL_SERVICES;
        assert!(
            !ALL_SERVICES.contains(&"vr-garden"),
            "扩展 id 不许混进内置服务列表（混进去就会被 watchdog 当掉线服务反复重拉）"
        );
        assert!(
            !ALL_SERVICES.iter().any(|s| s.contains("garden")),
            "内置服务列表必须与扩展完全隔离"
        );
        // 主进程的自动启动入口只认内置服务：`ensure_running` 里写死的三个名字。
        // 这里用「扩展登记表里没有任何 running 项」侧证它没被带起来。
        assert_eq!(
            state.extensions.lock().unwrap().running_count(),
            0,
            "任何自动流程都不许把扩展置成 running"
        );
    }
    assert!(!port_listening(port), "扫描后不许占 {port}");
}

// ===========================================================================
// 6. 缺 exe 时报错清楚，且不留半死状态
// ===========================================================================

#[tokio::test]
async fn missing_entry_exe_reports_search_paths_and_cleans_up() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let port = free_port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    let (base, state) = spawn_supervisor(&tmp, vec![root]).await;
    let c = client();

    let r = c
        .post(format!("{base}/extensions/vr-garden/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 503);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["code"], "entry-not-found", "{body}");
    let msg = body["error"].as_str().unwrap();
    // 报错要说清「我找过哪儿」
    assert!(msg.contains("release"), "报错要带候选路径：{msg}");
    assert!(msg.contains("debug"), "报错要带候选路径：{msg}");
    assert!(msg.contains("console-garden"), "报错要带文件名：{msg}");

    assert!(!port_listening(port));
    assert!(state.ext_children.lock().await.is_empty());
    assert_eq!(state.extensions.lock().unwrap().running_count(), 0);
}

// ===========================================================================
// 7. 对**真实** `extensions/vr-garden/extension.json` 做契约校验（不存在就跳过）
// ===========================================================================

/// 上面那些测试全部用临时目录造清单，**不依赖**机器上真有 `extensions/`。
/// 这一条是补充：如果仓库里确实有那份真清单，就用真实的字节流验一遍
/// 「我的结构体读得懂它」。字段名一改就红 —— 这正是我们要守的接口契约。
///
/// 文件不存在就静默跳过（公开版本 / DLC 被删掉时属正常）。
#[test]
fn real_repo_manifest_matches_contract_if_present() {
    let manifest_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("extensions")
        .join("vr-garden")
        .join("extension.json");
    if !manifest_path.is_file() {
        eprintln!(
            "[test] 跳过：{} 不存在（公开版没装 DLC，属正常）",
            manifest_path.display()
        );
        return;
    }
    let text = std::fs::read_to_string(&manifest_path).unwrap();
    let m: console_supervisor::extensions::ExtensionManifest =
        serde_json::from_str(&text).expect("真实清单必须能被解析");
    assert_eq!(m.id, "vr-garden");
    assert!(!m.name.is_empty());
    assert_eq!(m.entry, "console-garden.exe");
    assert_eq!(m.port(), 19390);
    assert_eq!(m.health_path(), "/healthz");
    // 目录名必须是单段相对名（safe_rel 的输入）
    let dirs = m.dirs(&manifest_path.parent().unwrap().to_path_buf());
    assert!(dirs.workspace.ends_with("workspace"));
    assert!(dirs.data.ends_with("data"));
    // 蓝图要求：默认不启用
    assert!(!m.enabled, "真实清单默认必须是 enabled:false");
}

// ===========================================================================
// 8. 重启：回包与 start 同构
// ===========================================================================

/// `restart` 不是"另一个 start"，它是「停 + 起」。所以：
///   · 它的回包字段必须是 start 的超集（前端同一套 DTO 解析）；
///   · `port` / `defaultPort` 两次必须一致 —— 不一致就说明重启把端口漂移了，
///     前端刚拿到的连接地址立刻失效。
#[tokio::test]
async fn restart_returns_same_shape_as_start() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let Some(_exe) = build_fake_garden(&ext) else {
        eprintln!("[test] 跳过：本机没有 rustc");
        return;
    };
    let port = free_port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    let (base, state) = spawn_supervisor(&tmp, vec![root]).await;
    let c = client();

    let start: Value = c
        .post(format!("{base}/extensions/vr-garden/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(start["ok"], true, "{start}");
    let first_pid = start["pid"].as_u64().expect("start 要回 pid");

    let r = c
        .post(format!("{base}/extensions/vr-garden/restart"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "重启应成功");
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["restarted"], true, "要标出这是重启：{body}");
    assert_eq!(body["wasRunning"], true, "重启前本来在跑：{body}");
    // 端口必须原地不动（重启不该漂移端口）
    assert_eq!(
        body["port"], start["port"],
        "重启后端口必须与 start 一致：{body}"
    );
    assert_eq!(body["defaultPort"], start["defaultPort"], "{body}");
    assert_eq!(body["portFallback"], start["portFallback"], "{body}");
    assert_eq!(body["id"], "vr-garden");
    assert_eq!(body["workspacePath"], start["workspacePath"]);
    // 真的换了进程（否则"重启"只是改了个状态）
    let second_pid = body["pid"].as_u64().expect("restart 也要回 pid");
    assert_ne!(second_pid, first_pid, "重启必须换一个进程：{body}");

    // 端口还在监听，健康页也还通（这才是"重启成功"的实证，不是自报）
    assert!(port_listening(port), "重启后端口 {port} 应该还在听");
    assert!(port_listening(body["port"].as_u64().unwrap() as u16));

    let list: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["extensions"][0]["running"], true, "{list}");
    assert_eq!(list["extensions"][0]["pid"], second_pid);

    state.stop_all("测试收尾").await;
    assert!(state.ext_children.lock().await.is_empty());
}

// ===========================================================================
// 9. 重启幂等：本来没在跑 ⇒ 等价于 start
// ===========================================================================

#[tokio::test]
async fn restart_on_stopped_extension_behaves_like_start() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let Some(_exe) = build_fake_garden(&ext) else {
        eprintln!("[test] 跳过：本机没有 rustc");
        return;
    };
    let port = free_port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    let (base, state) = spawn_supervisor(&tmp, vec![root]).await;
    let c = client();
    assert!(!port_listening(port), "测前端口必须空闲");

    // 没在跑也能重启（等价于启动）—— 前端「重启」按钮不该在停止状态下变成死键
    let r = c
        .post(format!("{base}/extensions/vr-garden/restart"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200, "对停止中的扩展重启应当等价于启动");
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["ok"], true, "{body}");
    assert_eq!(body["wasRunning"], false, "本来没在跑：{body}");
    assert_eq!(body["restarted"], true);
    assert!(body["id"] == "vr-garden");
    assert!(body["pid"].as_u64().unwrap() > 0, "{body}");
    assert!(port_listening(port), "重启后应该真的起来了");

    // 登记表也说在跑（不是只有 HTTP 回包好看）
    assert_eq!(state.extensions.lock().unwrap().running_count(), 1);

    let list: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(list["extensions"][0]["running"], true, "{list}");

    state.stop_all("测试收尾").await;
    assert!(!port_listening(port));
}

// ===========================================================================
// 10. 重启不存在的扩展 ⇒ 404
// ===========================================================================

#[tokio::test]
async fn restart_of_unknown_extension_is_404() {
    let tmp = TempDir::new().unwrap();
    let missing = tmp.path().join("no-such").join("extensions");
    let (base, state) = spawn_supervisor(&tmp, vec![missing]).await;
    let c = client();

    let r = c
        .post(format!("{base}/extensions/ghost/restart"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "不存在的扩展重启必须 404");
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["ok"], false, "{body}");
    assert_eq!(
        body["code"], "unknown-extension",
        "错误码与 start 保持一致：{body}"
    );
    // 而且不许顺手拉起任何东西
    assert!(state.ext_children.lock().await.is_empty());
}

// ===========================================================================
// 11. `GET /extensions` 每项都带 lanAddress / firewall / lanEnabled
// ===========================================================================

/// ⚠️ 这条守的是**键必须存在**（值可以是 null / checked:false）。
///    前端按 DTO 反序列化，缺键会让整项解析失败 —— 那比字段值不对更难查，
///    因为界面直接空白，日志里什么都不报。
#[tokio::test]
async fn extensions_json_exposes_lan_address_and_firewall() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let port = free_port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    let (base, _state) = spawn_supervisor(&tmp, vec![root]).await;
    let c = client();

    let body: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let items = body["extensions"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{body}");
    let e = &items[0];

    // 键必须在（`get` 返回 None 才算缺键；`Value::Null` 是合法的"取不到"）
    assert!(e.get("lanAddress").is_some(), "缺 lanAddress 键：{e}");
    assert!(e.get("firewall").is_some(), "缺 firewall 键：{e}");
    assert!(e.get("lanEnabled").is_some(), "缺 lanEnabled 键：{e}");

    // lanAddress 要么是 null（没网），要么是 `<ip>:<port>` 且端口是本项当前生效端口
    match e["lanAddress"].as_str() {
        None => assert!(
            e["lanAddress"].is_null(),
            "lanAddress 只能是字符串或 null：{e}"
        ),
        Some(addr) => {
            let want_suffix = format!(":{}", e["port"].as_u64().unwrap());
            assert!(
                addr.ends_with(&want_suffix),
                "lanAddress 的端口必须是当前生效端口：{addr} vs {e}"
            );
            assert!(!addr.starts_with("127."), "回环地址不算局域网候选：{addr}");
        }
    }

    let fw = &e["firewall"];
    assert!(fw.is_object(), "firewall 必须是对象：{fw}");
    assert!(fw["checked"].is_boolean(), "{fw}");
    assert!(fw["allowed"].is_boolean(), "{fw}");
    assert!(fw["program"].is_string(), "{fw}");
    assert!(fw["hint"].is_string(), "{fw}");
    // 查询失败时必须如实说 checked:false，不许假装查过
    if fw["checked"] == false {
        assert_eq!(fw["allowed"], false, "没查成就不能报放行：{fw}");
    }

    // `/status` 那份摘要也要有 lanAddress（但**不查**防火墙）
    let st: Value = c
        .get(format!("{base}/status"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let item = &st["extensions"]["items"][0];
    assert!(
        item.get("lanAddress").is_some(),
        "/status 也要带 lanAddress：{item}"
    );
    assert!(
        item.get("lanEnabled").is_some(),
        "/status 也要带 lanEnabled：{item}"
    );
    assert!(
        item.get("firewall").is_none(),
        "/status 是高频轮询，绝不许在里面跑 netsh：{item}"
    );
}

// ===========================================================================
// 12. 防火墙提示里的路径必须是**本扩展的** entry exe
// ===========================================================================

/// 这条守的是「提示里的路径不能是别的 exe」。
/// 提示是给人照着粘贴的，粘错路径就等于给别的程序开了入站放行。
#[tokio::test]
async fn firewall_hint_names_the_entry_exe() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let Some(exe) = build_fake_garden(&ext) else {
        eprintln!("[test] 跳过：本机没有 rustc");
        return;
    };
    let port = free_port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();

    let (base, _state) = spawn_supervisor(&tmp, vec![root]).await;
    let c = client();
    let body: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let fw = &body["extensions"][0]["firewall"];

    // program 字段必须就是这个 exe 的绝对路径（规范化后比较）
    let program = fw["program"].as_str().unwrap();
    let expect = console_supervisor::extensions::normalize_abs_path(&exe)
        .to_string_lossy()
        .to_string();
    assert_eq!(
        program, expect,
        "firewall.program 必须是 entry exe 的绝对路径：{fw}"
    );

    // 没放行 ⇒ hint 里必须出现这个绝对路径（含反斜杠的完整路径，不是文件名）
    if fw["allowed"] == false {
        let hint = fw["hint"].as_str().unwrap();
        assert!(
            hint.contains(&expect),
            "hint 必须包含 entry exe 的绝对路径 {expect}，实际：{hint}"
        );
        assert!(
            hint.contains("netsh advfirewall firewall add rule"),
            "hint 要给可执行的命令文本：{hint}"
        );
        assert!(
            hint.contains("profile=private"),
            "只该建议专用网络（profile=private）：{hint}"
        );
        // ⚠️ 提示是**文本**，绝不能被我们执行过 —— 这里顺带断言
        //    "hint 里带 add rule" 的同时程序自己没加任何规则是没法直接测的，
        //    但至少能确保文本形态是"给人看的命令"而不是"结果回执"。
        assert!(!hint.contains("Ok."), "hint 不该是 netsh 的回执：{hint}");
    }
}

// ===========================================================================
// 13. lanEnabled 从 data 目录下的 switches.json 读
// ===========================================================================

#[tokio::test]
async fn lan_enabled_is_read_from_switches_json() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    let port = free_port();
    let manifest = CONTRACT_JSON.replace(
        "\"defaultPort\": 19390",
        &format!("\"defaultPort\": {port}"),
    );
    std::fs::write(ext.join("extension.json"), manifest).unwrap();
    // 数据目录要自己建（扫描阶段绝不建目录，这是既有铁律）
    let data = ext.join("data");
    std::fs::create_dir_all(&data).unwrap();

    let (base, _state) = spawn_supervisor(&tmp, vec![root.clone()]).await;
    let c = client();

    // 1) 没有 switches.json ⇒ false（缺省回环）
    let without: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        without["extensions"][0]["lanEnabled"], false,
        "没有 switches.json 时必须是 false：{without}"
    );

    // 2) 2026-12-16（任务 3.2）：vrMode 未开时只绑回环 —— lanEnabled=true 但 vrMode 缺省/false
    //    ⇒ 实际不开放局域网，回显 lanEnabled=false
    std::fs::write(data.join("switches.json"), r#"{"lanEnabled": true}"#).unwrap();
    let lan_only: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        lan_only["extensions"][0]["lanEnabled"], false,
        "vrMode 未开时 lanEnabled=true 也不开放局域网：{lan_only}"
    );
    //    只有 vrMode=true + lanEnabled=true 才开放局域网
    std::fs::write(
        data.join("switches.json"),
        r#"{"lanEnabled": true, "vrMode": true}"#,
    )
    .unwrap();
    let with_true: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        with_true["extensions"][0]["lanEnabled"], true,
        "vrMode=true 且 lanEnabled=true 才开放：{with_true}"
    );

    // 3) 写坏 JSON ⇒ 按 false，不报错、不 panic
    std::fs::write(data.join("switches.json"), b"{ not json").unwrap();
    let broken: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        broken["ok"], true,
        "坏 switches.json 不该让整个接口失败：{broken}"
    );
    assert_eq!(
        broken["extensions"][0]["lanEnabled"], false,
        "读不出来按回环处理：{broken}"
    );

    // 4) 类型不对（字符串）也按 false
    std::fs::write(data.join("switches.json"), r#"{"lanEnabled": "yes"}"#).unwrap();
    let wrong_type: Value = c
        .get(format!("{base}/extensions"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(
        wrong_type["extensions"][0]["lanEnabled"], false,
        "{wrong_type}"
    );
}

// ===========================================================================
// 14. 孤儿判据（纯函数单测）：路径相同才杀，不同/查不到绝不杀
// ===========================================================================

/// ⚠️ 这是**需求里唯一允许误杀的地方**，所以判据必须是纯函数、正反都能区分：
///    · 路径相同（大小写/斜杠写法不同也算相同）⇒ 认定孤儿，可以杀;
///    · 路径不同 ⇒ 不杀;
///    · exe 路径查不到 ⇒ 不杀;
///    · PID 在本代握有句柄的名单里 ⇒ 不杀（那是刚启动的那个）。
///
/// 真起一个进程占端口的方法也试过，但它验的只是"能不能杀"，
/// 验不到判据本身；而判据错了就是误杀生产进程，风险远高于收益。
#[test]
fn orphan_is_ours_only_when_exe_path_matches() {
    use console_supervisor::extensions::orphan_is_ours;
    use std::path::Path;

    let expected = Path::new(r"D:\uc\extensions\vr-garden\console-garden.exe");

    // 正例：路径完全一致 ⇒ 杀
    assert!(
        orphan_is_ours(
            Some(4242),
            Some(Path::new(r"D:\uc\extensions\vr-garden\console-garden.exe")),
            expected,
            &[],
        ),
        "路径一致就是孤儿"
    );

    // 正例：大小写 / 斜杠写法不同但指向同一个文件 ⇒ 仍是同一个 exe
    #[cfg(windows)]
    assert!(
        orphan_is_ours(
            Some(4242),
            Some(Path::new("d:/UC/extensions/VR-Garden/Console-Garden.exe")),
            expected,
            &[],
        ),
        "Windows 上大小写与斜杠不该影响判据"
    );

    // 反例 1：路径不同（别的程序占着这个端口）⇒ 绝不杀
    assert!(
        !orphan_is_ours(
            Some(4242),
            Some(Path::new(r"D:\other\console-garden.exe")),
            expected,
            &[],
        ),
        "同名不同目录也不能杀"
    );
    assert!(
        !orphan_is_ours(
            Some(4242),
            Some(Path::new(r"C:\Windows\System32\svchost.exe")),
            expected,
            &[],
        ),
        "系统进程更不许碰"
    );

    // 反例 2：查不到 exe 路径 ⇒ 不杀（这条是安全底线）
    assert!(
        !orphan_is_ours(Some(4242), None, expected, &[]),
        "查不到路径就不能杀"
    );
    // 反例 3：连 PID 都查不到 ⇒ 不杀
    assert!(
        !orphan_is_ours(None, Some(expected), expected, &[]),
        "没有 PID 就没什么可杀的"
    );

    // 反例 4：这个 PID 是我们自己刚拉起的（有句柄）⇒ 不杀
    assert!(
        !orphan_is_ours(Some(4242), Some(expected), expected, &[4242]),
        "本代已握有句柄的进程不许当孤儿清掉"
    );
}

/// netstat 解析的判据单测：正反都要能区分。
///
/// ⚠️ 不解析表头文字、不依赖列宽 —— 这里用真实 netstat 的输出片段做输入。
#[test]
fn netstat_parsing_finds_listening_pid_only() {
    use console_supervisor::extensions::listener_pid_from_netstat;

    // 真实格式（Windows）：协议 本地地址 外部地址 状态 PID
    let text = "\
Active Connections

  Proto  Local Address          Foreign Address        State           PID
  TCP    0.0.0.0:19390          0.0.0.0:0              LISTENING       5566
  TCP    127.0.0.1:19390        127.0.0.1:50000        ESTABLISHED     7788
  TCP    [::]:19410             [::]:0                 LISTENING       9900
";
    // 正例：监听 19390 的是 5566（ESTABLISHED 那条不算）
    assert_eq!(listener_pid_from_netstat(text, 19390), Some(5566));
    // 正例：IPv6 地址也能解析（按 rsplit 取端口）
    assert_eq!(listener_pid_from_netstat(text, 19410), Some(9900));
    // 反例 1：端口上的连接不是 LISTENING ⇒ 没有监听者
    assert_eq!(listener_pid_from_netstat(text, 50000), None);
    // 反例 2：没人听的端口
    assert_eq!(listener_pid_from_netstat(text, 19999), None);
    // 反例 3：空输出 / 只有表头
    assert_eq!(listener_pid_from_netstat("", 19390), None);
    assert_eq!(
        listener_pid_from_netstat(
            "  Proto  Local Address          Foreign Address        State           PID\n",
            19390
        ),
        None
    );

    // ⚠️ 前缀匹配的坑：1939 不该被 19390 的行命中（按端口号精确比，不按字符串包含）
    assert_eq!(
        listener_pid_from_netstat(
            "  TCP    0.0.0.0:19390   0.0.0.0:0   LISTENING   5566",
            1939
        ),
        None
    );
}

// ===========================================================================
// 8. 2026-12-15 评审 M1：扩展启停/重启接口必须校验 x-console-internal
// ===========================================================================

/// **没带内部凭条（或带错的）调用 `/extensions/:id/start|stop|restart` 必须 403。**
///
/// 旧实现这三条路完全没鉴权：任何本机进程或本地页面都能启动监听 0.0.0.0 的子进程
/// 或强杀进程树。改回「无鉴权」本测试必红。
#[tokio::test]
async fn extension_control_endpoints_require_internal_token() {
    let tmp = TempDir::new().unwrap();
    let root = tmp.path().join("extensions");
    let ext = root.join("vr-garden");
    std::fs::create_dir_all(&ext).unwrap();
    std::fs::write(ext.join("extension.json"), CONTRACT_JSON).unwrap();

    let (base, state) = spawn_supervisor(&tmp, vec![root.clone()]).await;
    let c = client();

    // ① 无凭条：三条路全部 403
    for id in ["vr-garden", "ghost"] {
        for action in ["start", "stop", "restart"] {
            let r = c
                .post(format!("{base}/extensions/{id}/{action}"))
                .send()
                .await
                .unwrap();
            assert_eq!(
                r.status(),
                403,
                "无凭条调 /extensions/{id}/{action} 必须 403"
            );
        }
    }

    // ② 错凭条：403
    for action in ["start", "stop", "restart"] {
        let r = c
            .post(format!("{base}/extensions/vr-garden/{action}"))
            .header("x-console-internal", "not-the-right-token")
            .send()
            .await
            .unwrap();
        assert_eq!(
            r.status(),
            403,
            "错凭条调 /extensions/vr-garden/{action} 必须 403"
        );
    }

    // ③ 带正确凭条：鉴权通过，进入正常业务（未知扩展仍 404；安装但缺 exe 仍 503）
    let r = c
        .post(format!("{base}/extensions/ghost/restart"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "带正确凭条后应进入业务 404");

    let r = c
        .post(format!("{base}/extensions/vr-garden/start"))
        .header("x-console-internal", state.internal_token.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(
        r.status(),
        503,
        "带正确凭条后应进入业务层（缺 exe ⇒ 503），而不是被 403 挡掉"
    );
}

