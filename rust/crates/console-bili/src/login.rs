//! B 站扫码登录：拉二维码 → 轮询 → 落凭据。
//!
//! ⚠️⚠️ 2026-12-06 新增（复审未实现项）。Rust 版原来这两个接口是**空壳**，
//!    回 `{"ok":false,"error":"隔离/离线模式下不自动发起真实 B 站扫码请求"}` ——
//!    也就是说切换过去之后，**没有任何办法登录 B 站**，而所有需要登录的能力
//!    （推荐流、私信、个人资料）全都要登录。
//!
//! 正本＝旧 Node `backend/bili/lib/login.mjs`（135 行）。三个必须照抄的点：
//!
//! ① **凭据在 Set-Cookie 里，不在 body 里**。
//!    这是最容易踩的坑：body 里那个 `url` 参数**有时候**也带 `SESSDATA`，
//!    但 `Set-Cookie` 才是主路。旧 Node 两处都收（先 Cookie，没有才解析 url）。
//!    只读 body 会在某些情况下拿到空 cookie，然后"登录成功但什么都没存"。
//!
//! ② **状态码是 `data.code`，不是外层 `code`**。外层 `code=0` 只表示"接口通了"，
//!    真正表达"扫了没"的是内层那几个：86101 未扫码 / 86090 已扫码待确认 / 86038 失效。
//!    把外层 0 当成功，会在还没扫码时就宣布"登录成功"。
//!
//! ③ **轮询不能太勤**。二维码约 3 分钟有效，旧 Node 实测 2 秒一次没问题，
//!    `200ms` 会被限。这里不加自己的定时器（由调用方控制节奏），只在文档里写清楚。

use serde_json::{json, Value};
use std::path::Path;

/// 扫码状态
#[derive(Debug, Clone, PartialEq)]
pub enum QrStatus {
    /// 还没扫
    Waiting,
    /// 扫了，等确认
    Scanned,
    /// 二维码失效
    Expired,
    /// 成功，带 cookie
    Success { cookie: String, mid: Option<i64>, uname: Option<String> },
}

/// 从 `Set-Cookie` 头列表里挑出登录态并拼成 Cookie 串。
///
/// ⚠️ 只要 `SESSDATA` 那一条为主，其余（`bili_jct` / `DedeUserID` / `DedeUserID__ckMd5` / `sid`）
///    一并带上 —— 少一个会让某些写操作要重新验身。
pub fn cookie_from_set_cookie(headers: &[String]) -> Option<String> {
    let want = [
        "SESSDATA",
        "bili_jct",
        "DedeUserID",
        "DedeUserID__ckMd5",
        "sid",
    ];
    let mut picked: Vec<String> = Vec::new();
    for raw in headers {
        // 一条 Set-Cookie 形如 `SESSDATA=xxx; Path=/; Domain=.bilibili.com; ...`
        // ⚠️ 取第一个 `;` 之前那段才是 `k=v`，后面全是属性
        let first = raw.split(';').next().unwrap_or("").trim();
        if first.is_empty() {
            continue;
        }
        let Some((k, v)) = first.split_once('=') else {
            continue;
        };
        let k = k.trim();
        if !want.contains(&k) {
            continue;
        }
        // 同名只留第一次出现的（后出现的通常是清除指令，值为空）
        if picked.iter().any(|p| p.starts_with(&format!("{k}="))) {
            continue;
        }
        if v.trim().is_empty() {
            continue;
        }
        picked.push(format!("{k}={}", v.trim()));
    }
    if !picked.iter().any(|p| p.starts_with("SESSDATA=")) {
        return None;
    }
    Some(picked.join("; "))
}

/// 从 body 里的 `url` 参数兜底解析 cookie（主路拿不到时用）。
///
/// ⚠️ 这是**后备**，不是主路。旧 Node 也是这么排的：
///    先看 `Set-Cookie`，里面没有 `SESSDATA` 才去解析 `url`。
pub fn cookie_from_url(url: &str) -> Option<String> {
    let want = [
        "SESSDATA",
        "bili_jct",
        "DedeUserID",
        "DedeUserID__ckMd5",
        "sid",
    ];
    let q = url.split('?').nth(1)?;
    let mut picked: Vec<String> = Vec::new();
    for pair in q.split('&') {
        let Some((k, v)) = pair.split_once('=') else {
            continue;
        };
        if !want.contains(&k) || v.trim().is_empty() {
            continue;
        }
        picked.push(format!("{k}={}", v.trim()));
    }
    if !picked.iter().any(|p| p.starts_with("SESSDATA=")) {
        return None;
    }
    Some(picked.join("; "))
}

/// 解析轮询响应。
///
/// ⚠️ 判据是**内层** `data.code`（见文件头第 ② 条）。
///    外层 `code != 0` 才是接口级错误。
pub fn parse_poll(resp: &Value, set_cookie: &[String]) -> QrStatus {
    let outer = resp.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    if outer != 0 {
        // 接口级错误交给调用方报，这里归到 Expired 之外得有个落点 ——
        // 用 Waiting 会让人一直等下去，所以这里当成 Expired 并要求重拉。
        return QrStatus::Expired;
    }
    let inner = resp.get("data").cloned().unwrap_or_else(|| json!({}));
    let code = inner.get("code").and_then(|v| v.as_i64()).unwrap_or(-1);
    match code {
        86101 => QrStatus::Waiting,
        86090 => QrStatus::Scanned,
        86038 => QrStatus::Expired,
        0 => {
            // 两条路都收：先 Set-Cookie，没有再解析 body 里的 url
            let cookie = cookie_from_set_cookie(set_cookie).or_else(|| {
                inner
                    .get("url")
                    .and_then(|v| v.as_str())
                    .and_then(cookie_from_url)
            });
            match cookie {
                Some(c) => QrStatus::Success {
                    cookie: c,
                    mid: inner.get("mid").and_then(|v| v.as_i64()),
                    uname: inner
                        .get("uname")
                        .and_then(|v| v.as_str())
                        .map(|s| s.to_string()),
                },
                // ⚠️ 登录成功却拿不到 cookie 是"不该发生"的 ——
                //    旧 Node 专门为它写了一条让人回报的错误。这里当成失效，
                //    调用方会看到"重拉一张"，而不是拿到一个空 cookie 假装登录了。
                None => QrStatus::Expired,
            }
        }
        _ => QrStatus::Expired,
    }
}

/// 把登录态落盘到 `<数据目录>/credential.json`。
///
/// ⚠️ 只记**能给人看**的字段（`uname` / `mid`）与 cookie；
///    不记密码、不记扫码 key。文件本身在 `data/` 下，不进仓库（`.gitignore` 有 `credential.json`）。
pub fn save_credential(
    data_dir: &Path,
    cookie: &str,
    mid: Option<i64>,
    uname: Option<&str>,
) -> std::io::Result<Value> {
    std::fs::create_dir_all(data_dir)?;
    let saved_at = chrono::Local::now().to_rfc3339();
    let body = json!({
        "cookie": cookie,
        "mid": mid,
        "uname": uname,
        "savedAt": saved_at,
    });
    console_shared::store::write_json_atomic(&data_dir.join("credential.json"), &body)
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(json!({ "savedAt": saved_at, "mid": mid, "uname": uname }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 从_setcookie_里挑出登录态() {
        // 真实形状：一条 Cookie 后面跟一堆属性
        let headers = vec![
            "SESSDATA=abc%2C123%2Cxyz; Path=/; Domain=.bilibili.com; Expires=Wed, 01 Jan 2027 00:00:00 GMT; HttpOnly".to_string(),
            "bili_jct=deadbeef; Path=/; Domain=.bilibili.com".to_string(),
            "DedeUserID=12345; Path=/; Domain=.bilibili.com".to_string(),
            "OTHER=不该出现; Path=/".to_string(),
        ];
        let c = cookie_from_set_cookie(&headers).expect("应当挑出 cookie");
        assert!(c.contains("SESSDATA=abc%2C123%2Cxyz"), "SESSDATA 没挑出来：{c}");
        assert!(c.contains("bili_jct=deadbeef"), "bili_jct 没挑出来：{c}");
        assert!(c.contains("DedeUserID=12345"), "DedeUserID 没挑出来：{c}");
        assert!(!c.contains("OTHER"), "无关的 cookie 被带进来了：{c}");
        assert!(!c.contains("Path="), "属性被当成值了：{c}");
    }

    #[test]
    fn 没有_sessdata_就返回_None() {
        // ⚠️ 这条防的是"随便一个 Set-Cookie 就当登录成功"
        let headers = vec!["buvid3=xxx; Path=/".to_string()];
        assert_eq!(cookie_from_set_cookie(&headers), None);
    }

    #[test]
    fn 同名只留第一个() {
        // 后出现的同名项通常是"清除指令"（值为空），不该盖掉真的
        let headers = vec![
            "SESSDATA=real; Path=/".to_string(),
            "SESSDATA=; Path=/; Max-Age=0".to_string(),
        ];
        let c = cookie_from_set_cookie(&headers).unwrap();
        assert_eq!(c, "SESSDATA=real", "被清空指令盖掉了：{c}");
    }

    #[test]
    fn 从_body_url_兜底() {
        let url = "https://passport.biligame.com/crossDomain?SESSDATA=abc&bili_jct=def&DedeUserID=999&gourl=x";
        let c = cookie_from_url(url).expect("应当能兜底解析");
        assert!(c.contains("SESSDATA=abc"));
        assert!(c.contains("bili_jct=def"));
        // 无关参数不该带
        assert!(!c.contains("gourl"), "无关参数带进来了：{c}");
    }

    #[test]
    fn 内层状态码才对() {
        // ① 外层 0、内层 86101 ⇒ 未扫码（**不能**判成成功）
        let waiting = json!({ "code": 0, "data": { "code": 86101 } });
        assert_eq!(parse_poll(&waiting, &[]), QrStatus::Waiting);

        // ② 已扫码待确认
        let scanned = json!({ "code": 0, "data": { "code": 86090 } });
        assert_eq!(parse_poll(&scanned, &[]), QrStatus::Scanned);

        // ③ 失效
        let expired = json!({ "code": 0, "data": { "code": 86038 } });
        assert_eq!(parse_poll(&expired, &[]), QrStatus::Expired);

        // ④ 外层错误
        let outer_err = json!({ "code": -400, "message": "请求错误" });
        assert_eq!(parse_poll(&outer_err, &[]), QrStatus::Expired);
    }

    #[test]
    fn 成功时带上_cookie() {
        let ok = json!({ "code": 0, "data": { "code": 0, "mid": 42, "uname": "某人" } });
        let headers = vec!["SESSDATA=gianthave; Path=/".to_string()];
        match parse_poll(&ok, &headers) {
            QrStatus::Success { cookie, mid, uname } => {
                assert!(cookie.contains("SESSDATA=gianthave"), "cookie 不对：{cookie}");
                assert_eq!(mid, Some(42));
                assert_eq!(uname.as_deref(), Some("某人"));
            }
            other => panic!("明明成功了却判成 {other:?}"),
        }
    }

    #[test]
    fn 成功但没cookie算失效() {
        // ⚠️ "登录成功却拿不到 cookie"不该被当成成功 —— 那会让调用方以为已经登录，
        //    后续所有请求都带着空 cookie 去撞 -403。
        let ok = json!({ "code": 0, "data": { "code": 0, "mid": 42 } });
        assert_eq!(parse_poll(&ok, &[]), QrStatus::Expired);
    }
}
