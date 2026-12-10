//! `/cloudsync/status` `/cloudsync/push` —— 记忆库 → GitHub 私库的同步口。
//!
//! 正本＝`index.mjs:365-373`（路由）＋ `lib/cloudsync.mjs`（全部逻辑）。
//!
//! ⚠️⚠️ 闸门语义（2026-12-06 **实测 Node 正本**后确认，这条最容易搞反）：
//!
//!    `cloudSyncEnabled()` = `syncHoursFromEnv(env) !== null`，而
//!    `syncHoursFromEnv(undefined) === 6`（走 fallback）
//!    ⇒ **环境变量没设时开关是「开」的**。实测（node 直接 import 正本模块）：
//!        env 未设      → cloudSyncEnabled() === **true**
//!        env = ''      → **true**
//!        env = '0'     → false
//!        env = '-3'    → false
//!
//!    ⚠️ 也就是说"没配就等于开着、每 6 小时推一次"是**正本的设计**，
//!    不是漏洞。所以这里**只能照抄**：为了"安全"把它默认成关，会让
//!    `/cloudsync/status` 回 `enabled:false`、`/cloudsync/push` 回 `disabled`
//!    —— 那就与 Node 不等价了（正本这时的行为是真去推）。
//!
//!    ⇒ 判断"这么做安不安全"不在本模块的职权内（那是用户的决定，正本已经那样跑着）。
//!      本模块的职责是**让 Rust 版与 Node 版行为一致**，并且把这件事写清楚。
//!      ⚠️ 测试里**绝不设置** `MEM3_CLOUDSYNC_H`，也绝不调用会走网络的 `push_once`
//!      （见 `mod tests` 头注）；要真推必须由人显式设 `MEM3_CLOUDSYNC_H=6` 之类。
//!
//!    凭据红线：正本每次推之前 `gh auth token` 现取票塞进环境变量，由 askpass 读出来，
//!    **不写 .gitconfig、不写磁盘、不出现在命令行参数里**。这里照做 ——
//!    票只在子进程环境里活一次，本进程不落盘、不打日志。

use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

/// `CLOUDSYNC_DEFAULT_H`
pub const CLOUDSYNC_DEFAULT_H: f64 = 6.0;

/// `SQUASH_EVERY` —— 每推这么多次就把历史压成一条
const SQUASH_EVERY: i64 = 24;

/// 进程内的同步状态（正本 `state` 对象）。
///
/// ⚠️ 这是**进程级**状态，不是库里的：/cloudsync/status 报的就是"这个进程自己推了几次"，
///    重启归零。照抄 —— 别自作聪明存进库，那会变成"上一辈子的推送次数"。
#[derive(Default)]
pub struct SyncState {
    pub last_run_at: Option<i64>,
    pub last_push_at: Option<i64>,
    pub last_commit: Option<String>,
    pub last_error: Option<String>,
    pub pushes: i64,
    pub skipped: i64,
    pub running: bool,
    /// 上次成功推送时的源库指纹（正本模块级 `lastSig`）
    pub last_sig: Option<String>,
}

static STATE: Mutex<Option<SyncState>> = Mutex::new(None);

fn with_state<R>(f: impl FnOnce(&mut SyncState) -> R) -> R {
    let mut g = STATE.lock().unwrap();
    let s = g.get_or_insert_with(SyncState::default);
    f(s)
}

/// `syncHoursFromEnv(raw, fallback)`（`cloudsync.mjs:258`）
///
/// 口径：**空、`0`、负数、非数字 ⇒ 关掉（返回 None）**；其余按小时数。
///
/// ⚠️ 为什么单独一个函数（正本 2026-11-17 实撞）：
///    开发实例设的是 `MEM3_CLOUDSYNC_H=0`（＝关掉），而原来的写法是
///    `Number(process.env.MEM3_CLOUDSYNC_H || 默认值)` —— `'0'` 是**非空字符串**，
///    `||` 根本不会走默认值，于是 `Number('0') = 0` 一路进到 `Math.max(0.1, 0)`，
///    **0.1 小时 = 6 分钟**。配置没错，是代码把"关掉"读成了"每 6 分钟"。
///    线上代价：开发实例点了关，日志里仍在每 6 分钟往 GitHub 推一次。
///
/// ⚠️ `fallback` 只在 `raw` 是 `None`（＝环境变量**没设**）或空/空白串时生效。
///    注意正本对 `undefined` 与 `''` 都走 fallback —— 所以"没设"＝按 6 小时。
pub fn sync_hours_from_env(raw: Option<&str>, fallback: f64) -> Option<f64> {
    let s = raw.map(|v| v.trim()).unwrap_or("");
    if s.is_empty() {
        return Some(fallback);
    }
    let n = crate::jscompat::js_number(s)?;
    if !n.is_finite() || n <= 0.0 {
        return None;
    }
    Some(n)
}

/// `cloudSyncEnabled()` —— **唯一判据**：`MEM3_CLOUDSYNC_H` 非空且为正数才算开。
pub fn cloud_sync_enabled() -> bool {
    let raw = std::env::var("MEM3_CLOUDSYNC_H").ok();
    sync_hours_from_env(raw.as_deref(), CLOUDSYNC_DEFAULT_H).is_some()
}

/// 数据根：`DSH_DATA_HOME` 优先，否则 `%USERPROFILE%/dsh-data`
fn data_home() -> PathBuf {
    crate::remind::dsh_data_home()
}

/// `SRC` —— `MEM3_SRC` 或 `<DSH_DATA_HOME>/记忆库3.0`
pub fn sync_src() -> PathBuf {
    if let Ok(v) = std::env::var("MEM3_SRC") {
        let v = v.trim();
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    data_home().join("记忆库3.0")
}

/// `SYNC_DIR` —— `MEM3_SYNC_DIR` 或 `<DSH_DATA_HOME>/同步/记忆库云端`
pub fn sync_dir() -> PathBuf {
    if let Ok(v) = std::env::var("MEM3_SYNC_DIR") {
        let v = v.trim();
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    data_home().join("同步").join("记忆库云端")
}

fn proxy() -> String {
    std::env::var("MEM3_GIT_PROXY")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "http://127.0.0.1:7897".to_string())
}

fn askpass() -> PathBuf {
    if let Ok(v) = std::env::var("MEM3_ASKPASS") {
        let v = v.trim();
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    data_home().join("同步").join("askpass.cmd")
}

/// 要推的四个库（正本 `DBS`）：文件名 + 子目录
const DBS: [(&str, &str); 4] = [
    ("mem.db", "data"),
    ("handover.db", "data"),
    ("agent.db", "data"),
    ("user.db", "data"),
];

/// 要推的文档（正本 `DOCS`）
const DOCS: [&str; 6] = [
    "README.md",
    "架构说明书.md",
    "分层与三插件接管方案.md",
    "消化作业单.md",
    "启动记忆库.cmd",
    "models/模型清单.md",
];

/// 要推的代码目录（正本 `CODE`）
const CODE: [&str; 9] = [
    "service/index.mjs",
    "service/lib",
    "service/package.json",
    "plugin/lib",
    "plugin/index.js",
    "plugin/package.json",
    "plugin/test",
    "cli",
    "tools",
];

/// `cloudsyncStatus()`（`cloudsync.mjs:51`）
///
/// ⚠️ 字段顺序照抄 `{...state, dir, enabled}`：先是 state 的七个键，再 dir、enabled。
pub fn cloudsync_status() -> Value {
    let (st, dir, enabled) = with_state(|s| {
        (
            json!({
                "lastRunAt": s.last_run_at,
                "lastPushAt": s.last_push_at,
                "lastCommit": s.last_commit,
                "lastError": s.last_error,
                "pushes": s.pushes,
                "skipped": s.skipped,
                "running": s.running,
            }),
            sync_dir().to_string_lossy().to_string(),
            cloud_sync_enabled(),
        )
    });
    let mut m = st.as_object().cloned().unwrap_or_default();
    m.insert("dir".into(), json!(dir));
    m.insert("enabled".into(), json!(enabled));
    Value::Object(m)
}

/// `/cloudsync/status` 的完整回执（`index.mjs:368`）：`{ok:true, ...cloudsyncStatus(), everyH}`
///
/// ⚠️ `everyH` 是**常量** `CLOUDSYNC_DEFAULT_H`（6），不是"当前实际隔几小时"。
///    正本就是这么写的（`everyH: CLOUDSYNC_DEFAULT_H`）—— 照抄。
pub fn status_payload() -> Value {
    let st = cloudsync_status();
    let mut out = serde_json::Map::new();
    out.insert("ok".into(), json!(true));
    if let Value::Object(m) = st {
        for (k, v) in m {
            out.insert(k, v);
        }
    }
    out.insert("everyH".into(), crate::jscompat::js_num(CLOUDSYNC_DEFAULT_H));
    Value::Object(out)
}

/// `pushOnce({force})` 的返回
///
/// ⚠️ 永远不抛异常 —— 正本原话：「定时任务里抛出去只会让后端崩，
///    或者让错误悄悄消失」。所以这里全部回 `Value`。
pub fn push_once(force: bool) -> Value {
    // ① 闸（正本 `cloudsync.mjs:161`）
    if !cloud_sync_enabled() {
        return json!({ "ok": false, "reason": "disabled", "disabled": true });
    }
    // ② 已经在跑
    let already = with_state(|s| {
        if s.running {
            true
        } else {
            s.running = true;
            s.last_run_at = Some(chrono::Utc::now().timestamp_millis());
            false
        }
    });
    if already {
        return json!({ "ok": false, "reason": "already-running" });
    }

    let dir = sync_dir();
    let src = sync_src();
    let result = std::panic::catch_unwind(|| do_push(&dir, &src, force));
    let out = match result {
        Ok(v) => v,
        Err(_) => json!({ "ok": false, "reason": "internal panic" }),
    };
    with_state(|s| s.running = false);
    out
}

/// 真正干活的那段（对应正本 `pushOnce` 里 try 块内的 ①②③④⑤）
fn do_push(dir: &Path, src: &Path, force: bool) -> Value {
    if !dir.join(".git").exists() {
        let msg = format!("同步目录不是 git 仓库：{}", dir.display());
        with_state(|s| s.last_error = Some(msg.clone()));
        return json!({ "ok": false, "reason": msg });
    }

    // ① 源库没动过就直接跳过（不快照、不提交、不推）
    let sig = source_sig(src);
    let last_sig = with_state(|s| s.last_sig.clone());
    if last_sig.as_deref() == Some(sig.as_str()) && !force {
        return with_state(|s| {
            s.skipped += 1;
            s.last_error = None;
            json!({ "ok": true, "pushed": false, "reason": "源库无变化" })
        });
    }

    // ② 快照：VACUUM INTO 出一份干净副本 + 拷文档 + 拷代码
    if let Err(e) = std::fs::create_dir_all(dir.join("data")) {
        let msg = e.to_string();
        with_state(|s| s.last_error = Some(msg.clone()));
        return json!({ "ok": false, "reason": msg });
    }
    let mut before: Vec<String> = Vec::new();
    for (file, sub) in DBS.iter() {
        let s = src.join(sub).join(file);
        if !s.exists() {
            continue;
        }
        let dst = dir.join("data").join(file);
        if let Err(e) = vacuum_into(&s, &dst) {
            // ⚠️ 正本的 try 把整段包住 ⇒ 任何一步失败都只记 lastError、回 ok:false
            let msg = e.to_string();
            with_state(|s| s.last_error = Some(msg.clone()));
            return json!({ "ok": false, "reason": msg });
        }
        before.push(file.to_string());
    }
    for doc in DOCS.iter() {
        let s = src.join(doc);
        if s.exists() {
            let dst = dir.join(doc);
            if let Some(parent) = dst.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::copy(&s, &dst);
        }
    }
    for rel in CODE.iter() {
        copy_tree(&src.join(rel), &dir.join(rel));
    }

    // ③ 有变化才提交
    let status = match git(dir, &["status".into(), "--porcelain".into()]) {
        Ok(s) => s,
        Err(e) => {
            with_state(|st| st.last_error = Some(e.clone()));
            return json!({ "ok": false, "reason": e });
        }
    };
    if status.trim().is_empty() && !force {
        return with_state(|s| {
            s.skipped += 1;
            s.last_error = None;
            json!({ "ok": true, "pushed": false, "reason": "no-change" })
        });
    }

    let _ = git(dir, &["add".into(), "-A".into()]);
    // ⚠️ 提交信息里的时间是 **UTC** ISO 串把 T 换成空格、截到秒
    let stamp: String = {
        let iso = crate::jscompat::to_iso_string_seconds(chrono::Utc::now().timestamp_millis());
        iso
    };
    let msg = format!("同步 {stamp}（{}）", before.join(" / "));
    let _ = git(dir, &["commit".into(), "-m".into(), msg, "--allow-empty".into()]);
    let commit = git(dir, &["rev-parse".into(), "--short".into(), "HEAD".into()]).unwrap_or_default();

    // ④ 推（⚠️ 强推。这是不可逆动作，正本如此）
    if let Err(e) = git(
        dir,
        &[
            "push".into(),
            "-q".into(),
            "origin".into(),
            "HEAD:refs/heads/main".into(),
            "--force".into(),
        ],
    ) {
        with_state(|s| s.last_error = Some(e.chars().take(500).collect()));
        return json!({ "ok": false, "reason": e.chars().take(500).collect::<String>() });
    }

    let pushes = with_state(|s| {
        s.last_sig = Some(sig.clone());
        s.pushes += 1;
        s.last_push_at = Some(chrono::Utc::now().timestamp_millis());
        s.last_commit = Some(commit.clone());
        s.last_error = None;
        s.pushes
    });

    // ⑤ 定期压历史
    if pushes % SQUASH_EVERY == 0 {
        squash(dir);
    }

    json!({ "ok": true, "pushed": true, "commit": commit, "files": before })
}

/// `VACUUM INTO` —— 把正在用（带 WAL）的库压成一份干净副本，不会拿到半写状态
fn vacuum_into(src: &Path, dst: &Path) -> Result<(), String> {
    let _ = std::fs::remove_file(dst);
    // 用只读连接打开源库再 VACUUM INTO 到目标（与正本同一条 SQL）
    let conn = rusqlite::Connection::open_with_flags(
        src,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_URI,
    )
    .map_err(|e| e.to_string())?;
    let escaped = dst.to_string_lossy().replace('\'', "''");
    conn.execute_batch(&format!("VACUUM INTO '{escaped}'"))
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// 源库指纹：`mtime + size`（连 `-wal` 一起看）
///
/// ⚠️ 不能拿快照文件的 sha 比 —— `VACUUM INTO` 每次写出来的字节都不同（头里的变更计数），
///    那样会「每次都有变化」，天天推 19M，仓库白胀（2026-11-04 实测踩到）。
fn source_sig(src: &Path) -> String {
    let mut parts: Vec<String> = Vec::new();
    for (file, sub) in DBS.iter() {
        for suffix in ["", "-wal"] {
            let p = src.join(sub).join(format!("{file}{suffix}"));
            if let Ok(md) = std::fs::metadata(&p) {
                let mtime_ms = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis())
                    .unwrap_or(0);
                parts.push(format!("{file}{suffix}:{mtime_ms}:{}", md.len()));
            }
        }
    }
    parts.sort();
    parts.join("|")
}

/// 递归拷目录；跳过 `node_modules` / `.tmp` 之类的可重建物
fn copy_tree(src: &Path, dst: &Path) {
    let Ok(md) = std::fs::metadata(src) else { return };
    if md.is_file() {
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::copy(src, dst);
        return;
    }
    let _ = std::fs::create_dir_all(dst);
    let Ok(rd) = std::fs::read_dir(src) else { return };
    for ent in rd.flatten() {
        let name = ent.file_name().to_string_lossy().to_string();
        if ["node_modules", ".tmp", ".git", "__pycache__"].contains(&name.as_str()) {
            continue;
        }
        if name.ends_with(".bak") || name.contains(".bak-") {
            continue;
        }
        copy_tree(&src.join(&name), &dst.join(&name));
    }
}

/// `git(args, opts)`（`cloudsync.mjs:77`）
///
/// ⚠️ `-c credential.helper=` 必须带：否则会回落到仓库里配的 gh 助手 → 唤起 GCM 的
///    「Select a credential helper」弹窗，进程就挂在那儿等人点（2026-11-04 实撞，卡了两次）。
/// ⚠️ 联网动作先走代理、失败再退回直连：本机直连 github:443 时通时不通。
/// ⚠️ 票走 `gh auth token` 现取，只塞进子进程环境，不落盘、不进命令行参数。
fn git(cwd: &Path, args: &[String]) -> Result<String, String> {
    let is_net = matches!(
        args.first().map(|s| s.as_str()),
        Some("push") | Some("fetch") | Some("pull") | Some("ls-remote") | Some("clone")
    );
    let run = |use_proxy: bool| -> Result<String, String> {
        let mut cfg: Vec<String> = vec!["-c".into(), "credential.helper=".into()];
        if use_proxy {
            cfg.push("-c".into());
            cfg.push(format!("http.proxy={}", proxy()));
            cfg.push("-c".into());
            cfg.push(format!("https.proxy={}", proxy()));
        }
        let mut cmd = Command::new("git");
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        cmd.args(&cfg);
        cmd.args(args);
        cmd.current_dir(cwd);
        cmd.env("MEM3_TOKEN", gh_token());
        cmd.env("GIT_ASKPASS", askpass());
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        let out = cmd.output().map_err(|e| e.to_string())?;
        if out.status.success() {
            Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
        } else {
            let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
            Err(if err.is_empty() {
                format!("git {:?} 退出码 {:?}", args.first(), out.status.code())
            } else {
                err
            })
        }
    };
    if !is_net {
        return run(false);
    }
    run(true).or_else(|_| run(false))
}

/// `token()` —— `gh auth token`，票只在内存里活一次
fn gh_token() -> String {
    let mut cmd = Command::new("gh");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.args(["auth", "token"])
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// 把历史压成一条：孤儿分支 + 强推
fn squash(dir: &Path) {
    let stamp = chrono::Local::now().format("%Y-%m-%d").to_string();
    let _ = git(dir, &["checkout".into(), "--orphan".into(), format!("fresh-{stamp}")]);
    let _ = git(dir, &["add".into(), "-A".into()]);
    let _ = git(
        dir,
        &[
            "commit".into(),
            "-m".into(),
            format!("历史压缩 {stamp}：只保留当前状态"),
            "--allow-empty".into(),
        ],
    );
    let _ = git(dir, &["branch".into(), "-M".into(), "main".into()]);
    let _ = git(dir, &["push".into(), "-q".into(), "-f".into(), "origin".into(), "main".into()]);
    let _ = git(dir, &["reflog".into(), "expire".into(), "--expire=now".into(), "--all".into()]);
    let _ = git(dir, &["gc".into(), "--prune=now".into(), "-q".into()]);
    if let Ok(c) = git(dir, &["rev-parse".into(), "--short".into(), "HEAD".into()]) {
        with_state(|s| s.last_commit = Some(c));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ⚠️⚠️ 本模块测试的硬约束：**绝不调用 `push_once`**。
    //
    //    原因：正本的闸默认是开的（见文件头），`push_once` 一旦跑起来就会
    //    `VACUUM INTO` + 拷贝 + `git push --force` 到真实私库 —— 那是不可逆的生产动作。
    //    这里只测纯函数与状态对象的形状，网络那一段按"无法在测试里验证"如实标注。

    #[test]
    fn 小时解析把关掉读成关掉() {
        // ⚠️ 这条是正本那次线上事故的回归护栏：`'0'` 是非空字符串，
        //    写成 `Number(env || 默认)` 会得到 0 再被 Math.max(0.1,0) 变成 6 分钟。
        assert_eq!(sync_hours_from_env(Some("0"), CLOUDSYNC_DEFAULT_H), None);
        assert_eq!(sync_hours_from_env(Some("0.0"), CLOUDSYNC_DEFAULT_H), None);
        assert_eq!(sync_hours_from_env(Some("-3"), CLOUDSYNC_DEFAULT_H), None);
        assert_eq!(sync_hours_from_env(Some("abc"), CLOUDSYNC_DEFAULT_H), None);
        // 没设 / 空 / 空白 ⇒ 用默认（6 小时）
        assert_eq!(sync_hours_from_env(None, CLOUDSYNC_DEFAULT_H), Some(6.0));
        assert_eq!(sync_hours_from_env(Some(""), CLOUDSYNC_DEFAULT_H), Some(6.0));
        assert_eq!(sync_hours_from_env(Some("   "), CLOUDSYNC_DEFAULT_H), Some(6.0));
        // 正常值照用，允许小数
        assert_eq!(sync_hours_from_env(Some("6"), CLOUDSYNC_DEFAULT_H), Some(6.0));
        assert_eq!(sync_hours_from_env(Some("0.5"), CLOUDSYNC_DEFAULT_H), Some(0.5));
    }

    #[test]
    fn 没设环境变量时开关是开的() {
        // ⚠️ 这条钉住正本的"反直觉"行为：没配 = 开着（fallback 6 小时）。
        //    实测 Node：`delete process.env.MEM3_CLOUDSYNC_H; cloudSyncEnabled() === true`。
        assert_eq!(sync_hours_from_env(None, CLOUDSYNC_DEFAULT_H), Some(CLOUDSYNC_DEFAULT_H));
        // 若有人在测试环境里设了 '0'，enabled 就该是 false —— 两种都算对，
        // 所以这里只断言"结论由那个函数决定"，不把测试绑死在本机环境上。
        let expect = sync_hours_from_env(
            std::env::var("MEM3_CLOUDSYNC_H").ok().as_deref(),
            CLOUDSYNC_DEFAULT_H,
        )
        .is_some();
        assert_eq!(cloud_sync_enabled(), expect);
    }

    #[test]
    fn 状态回执形状与正本一致() {
        let v = status_payload();
        assert_eq!(v["ok"], true);
        // state 的七个键
        for k in [
            "lastRunAt",
            "lastPushAt",
            "lastCommit",
            "lastError",
            "pushes",
            "skipped",
            "running",
        ] {
            assert!(v.get(k).is_some(), "缺 state 字段 {k}：{v}");
        }
        assert!(v.get("dir").is_some());
        assert!(v.get("enabled").is_some());
        assert_eq!(v["everyH"], 6, "everyH 是常量 CLOUDSYNC_DEFAULT_H");
        // 初始态
        assert_eq!(v["running"], false);
        // ⚠️ **键的顺序不在这里断言**：本 crate 的 serde_json 没开 `preserve_order`，
        //    `serde_json::Map` 是 BTreeMap ⇒ 输出按键名字典序，而 Node 的
        //    `JSON.stringify` 按插入顺序。JSON 规范里对象是无序的，语义等价；
        //    真要逐字节一致得给全 workspace 打开 `preserve_order`，那是另一个决定
        //    （会影响其它 crate 的输出，不在这次补接口的范围内）。
        //    这里断言**键集合**与**值** —— 那才是"字段名一个字都不能改"的判据。
        let keys: Vec<&str> = v.as_object().unwrap().keys().map(|s| s.as_str()).collect();
        assert_eq!(keys.len(), 11, "顶层该有 11 个键：{keys:?}");
        for k in ["dir", "enabled", "everyH"] {
            assert!(keys.contains(&k), "缺 {k}：{keys:?}");
        }
    }
}
