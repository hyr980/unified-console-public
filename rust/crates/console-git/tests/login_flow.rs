//! 登录会话（设备码流程）的验收 —— **全程用假 gh（模拟响应）**。
//!
//! 跑法：`cargo test -p console-git --test login_flow`
//!
//! 为什么用假 gh：真登录要走浏览器授权、还会把码复制到用户剪贴板，
//! 不能进自动化测试。这里验的是「我们怎么起进程、怎么解析码、怎么定结局」。
//!
//! ⚠️ `CONSOLE_GH_BIN` 是进程级环境变量，所以这组测试**串行**跑。

use console_git::gh;
use serde_json::Value;
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// 假 gh：`auth status` 按环境变量决定登没登录；`auth login` 打码 + 按环境变量决定成败。
const FAKE_GH: &str = "@echo off\r\n\
if \"%1\"==\"--version\" goto ver\r\n\
if \"%1\"==\"auth\" goto auth\r\n\
goto unknown\r\n\
:ver\r\necho gh version 9.9.9-fake\r\nexit /b 0\r\n\
:auth\r\n\
if \"%2\"==\"status\" goto st\r\n\
if \"%2\"==\"login\" goto lg\r\n\
goto unknown\r\n\
:st\r\n\
if \"%FAKE_LOGGED_IN%\"==\"1\" goto st_in\r\n\
echo {\"hosts\":{}}\r\nexit /b 0\r\n\
:st_in\r\n\
if \"%FAKE_LOGIN_NAME%\"==\"\" goto st_default\r\n\
echo {\"hosts\":{\"github.com\":[{\"state\":\"success\",\"active\":true,\"host\":\"github.com\",\"login\":\"%FAKE_LOGIN_NAME%\",\"scopes\":\"repo\",\"gitProtocol\":\"https\"}]}}\r\nexit /b 0\r\n\
:st_default\r\necho {\"hosts\":{\"github.com\":[{\"state\":\"success\",\"active\":true,\"host\":\"github.com\",\"login\":\"tester\",\"scopes\":\"repo\",\"gitProtocol\":\"https\"}]}}\r\nexit /b 0\r\n\
:lg\r\n\
if \"%FAKE_SLOW%\"==\"1\" powershell.exe -NoLogo -NoProfile -NonInteractive -Command \"Start-Sleep -Milliseconds 1200\" >nul\r\n\
echo ! One-time code (AB12-CD34) copied to clipboard 1>&2\r\n\
echo Open this URL to continue in your web browser: https://github.com/login/device 1>&2\r\n\
if \"%FAKE_LOGIN_OK%\"==\"1\" exit /b 0\r\n\
exit /b 1\r\n\
:unknown\r\necho unexpected-args 1>&2\r\nexit /b 1\r\n";

static SERIAL: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    SERIAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// 起一个临时目录 + 假 gh，并把 `CONSOLE_GH_BIN` 指过去。
/// 返回的 TempDir 要一直活着（文件不能提前删）。
fn with_fake_gh(logged_in: bool) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("fake-gh.cmd");
    std::fs::write(&script, FAKE_GH).unwrap();
    std::env::set_var("CONSOLE_GH_BIN", &script);
    std::env::set_var("FAKE_LOGGED_IN", if logged_in { "1" } else { "0" });
    dir
}

/// 等到登录会话离开 pending（最多 8 秒）。
fn wait_settled(slot: &gh::LoginSlot) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let v = gh::login_status(slot);
        let state = v.get("state").and_then(|s| s.as_str()).unwrap_or("");
        if state != "pending" && state != "none" {
            return v;
        }
        if Instant::now() >= deadline {
            panic!("登录会话一直没结束：{v}");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// 登录失败：要能拿到一次性码、并如实标 failed（不能永远 pending）。
#[test]
fn login_failure_settles_with_failed_state() {
    let _g = serial();
    let _dir = with_fake_gh(false);
    std::env::set_var("FAKE_LOGIN_OK", "0");

    let slot: gh::LoginSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let child: gh::LoginChild = std::sync::Arc::new(std::sync::Mutex::new(None));

    let started = gh::login_start(&slot, &child).expect("该能起进程");
    assert_eq!(started["state"], "pending");

    let settled = wait_settled(&slot);
    assert_eq!(settled["state"], "failed", "登录没成就要标失败：{settled}");
    assert_eq!(settled["code"], "AB12-CD34", "一次性码要解析出来：{settled}");
}

/// 登录成功：读到账号并标 done。
#[test]
fn login_success_settles_done_with_login() {
    let _g = serial();
    let _dir = with_fake_gh(true);
    std::env::set_var("FAKE_LOGIN_OK", "1");

    let slot: gh::LoginSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let child: gh::LoginChild = std::sync::Arc::new(std::sync::Mutex::new(None));

    gh::login_start(&slot, &child).expect("该能起进程");
    let settled = wait_settled(&slot);
    assert_eq!(settled["state"], "done", "登录成了要标 done：{settled}");
    assert_eq!(settled["login"], "tester");
}

/// 已经有 pending 会话时再点登录：不重复起进程，返回同一个会话。
#[test]
fn login_start_is_idempotent_while_pending() {
    let _g = serial();
    let _dir = with_fake_gh(false);
    // 让它永远不结束：login 分支一直阻塞（ping 模拟等待授权）
    let slot: gh::LoginSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let child: gh::LoginChild = std::sync::Arc::new(std::sync::Mutex::new(None));

    let first = gh::login_start(&slot, &child).expect("第一次该能起");
    let second = gh::login_start(&slot, &child).expect("第二次也该有回包");
    assert_eq!(first["id"], second["id"], "pending 时不该起第二个进程");
    assert_eq!(second["state"], "pending");

    // 收尾：取消掉，别把会话留给别的测试
    let cancelled = gh::login_cancel(&slot, &child);
    assert_eq!(cancelled["state"], "cancelled");
}

/// 旧会话的回调不许覆盖新会话（#4742 第 5 项）。
///
/// 反判据：没有会话 id 校验时，被取消的旧线程收尾会把新会话标成 failed/cancelled。
#[test]
fn stale_login_callback_does_not_override_new_session() {
    let _g = serial();
    let _dir = with_fake_gh(true);
    std::env::set_var("FAKE_LOGIN_OK", "1");
    std::env::set_var("FAKE_SLOW", "1"); // 固定延时，不依赖 ICMP，制造「旧的还没收尾」

    let slot: gh::LoginSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let child: gh::LoginChild = std::sync::Arc::new(std::sync::Mutex::new(None));

    gh::login_start(&slot, &child).expect("旧会话");
    gh::login_cancel(&slot, &child); // 旧会话取消（它的线程还会收尾）
    let fresh = gh::login_start(&slot, &child).expect("新会话");
    assert_eq!(fresh["state"], "pending");

    let settled = wait_settled(&slot);
    assert_eq!(settled["state"], "done", "新会话该成功，不能被旧回调覆盖：{settled}");
    assert_eq!(settled["login"], "tester");
    assert_eq!(settled["id"], fresh["id"], "状态必须属于新会话");
    std::env::set_var("FAKE_SLOW", "0");
}

/// 取消后再登能重新起（不长期占用状态）。
#[test]
fn can_login_again_after_cancel() {
    let _g = serial();
    let _dir = with_fake_gh(true);
    std::env::set_var("FAKE_LOGIN_OK", "1");

    let slot: gh::LoginSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
    let child: gh::LoginChild = std::sync::Arc::new(std::sync::Mutex::new(None));

    gh::login_start(&slot, &child).expect("第一次");
    gh::login_cancel(&slot, &child);

    gh::login_start(&slot, &child).expect("取消后要能重登");
    let settled = wait_settled(&slot);
    assert_eq!(settled["state"], "done", "重登能成：{settled}");
}

/// 署名账号缓存必须跟着「换号 / 退出 / hosts.yml 变过」失效（#4768①）。
///
/// 反判据：只有 5 分钟 TTL 时，换了号（或退出登录）后最长 5 分钟里
/// `current_login_cached()` 还在返回旧账号 —— 下面第 3、4 段会红。
#[test]
fn login_cache_follows_account_switch_and_logout() {
    let _g = serial();
    let _dir = with_fake_gh(true);
    // 让 hosts 文件落到临时目录，别碰真实 gh 配置（只看它的修改时间）
    let cfg = tempfile::tempdir().unwrap();
    std::env::set_var("GH_CONFIG_DIR", cfg.path());
    let hosts = cfg.path().join("hosts.yml");
    std::fs::write(&hosts, "stub\n").unwrap();

    std::env::set_var("FAKE_LOGGED_IN", "1");
    std::env::set_var("FAKE_LOGIN_NAME", "alice");
    gh::invalidate_login_cache();
    assert_eq!(gh::current_login_cached(), "alice", "第一次读要拿到 alice");

    // 1) 账号变了但 hosts 没动、也在 TTL 内 → 命中缓存（这是「缓存真的生效」的判据）
    std::env::set_var("FAKE_LOGIN_NAME", "bob");
    assert_eq!(
        gh::current_login_cached(),
        "alice",
        "TTL 内且 hosts 没变，应当命中缓存"
    );

    // 2) hosts.yml 变过 → 立刻失效，读到新号（换号/重登会改这个文件）
    std::fs::write(&hosts, "stub2\n").unwrap();
    let f = std::fs::File::options().write(true).open(&hosts).unwrap();
    f.set_modified(std::time::SystemTime::now() + Duration::from_secs(60))
        .unwrap();
    assert_eq!(
        gh::current_login_cached(),
        "bob",
        "hosts.yml 变过就要重新问 gh"
    );

    // 3) 退出登录 + hosts 又变 → 必须变成空串，不许还报旧账号
    std::env::set_var("FAKE_LOGGED_IN", "0");
    std::fs::write(&hosts, "stub3\n").unwrap();
    let f2 = std::fs::File::options().write(true).open(&hosts).unwrap();
    f2.set_modified(std::time::SystemTime::now() + Duration::from_secs(120))
        .unwrap();
    assert_eq!(
        gh::current_login_cached(),
        "",
        "退出登录后不能继续拿着旧账号署名"
    );

    // 4) 明确作废（登录发起/取消/有结论时会调）也要生效
    std::env::set_var("FAKE_LOGGED_IN", "1");
    std::env::set_var("FAKE_LOGIN_NAME", "carol");
    assert_eq!(gh::current_login_cached(), "", "hosts 没变应仍命中缓存");
    gh::invalidate_login_cache();
    assert_eq!(gh::current_login_cached(), "carol", "作废后要读到当前账号");

    std::env::remove_var("GH_CONFIG_DIR");
    std::env::remove_var("FAKE_LOGIN_NAME");
}
