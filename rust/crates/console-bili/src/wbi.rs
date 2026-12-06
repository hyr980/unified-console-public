//! B 站接口的两个前置：`buvid3` 与 WBI 签名。
//!
//! ⚠️⚠️ 2026-12-06 新增（复审发现，阻断 B10）：
//!    Rust 版原来**两个都没有**。后果不是报错，而是**大部分接口静默失败**：
//!      · 不带 buvid3 ⇒ 风控把请求当成"没头没脸的脚本"，返回网页而不是 JSON；
//!      · 推荐流 `/x/web-interface/wbi/index/top/feed/rcmd` **必须**带 `wts`/`w_rid`
//!        （代码里那个 URL 已经写了 `wbi` 字样，却没签名 ⇒ 拿回来的永远是空）。
//!    这类失败在调用方看来就是"没数据"，很难归因。
//!
//! 算法是社区逆向出来的（官方无文档），**一位都不能改**：
//!   · `MIXIN_KEY_ENC_TAB` 那 64 个下标，少一个或换序 ⇒ 签名全错；
//!   · 参数过滤 `!'()*` 四个字符是签名规则的一部分，不是清理数据；
//!   · 排序后按 `k=v` 用 `&` 拼，末尾接 mixinKey 做 md5 ⇒ 那个 `w_rid`。
//!
//! 缓存：WBI key 30 分钟、buvid3 落盘。⚠️ 这两个都要缓存 —— 每次请求都去领的话，
//! 光是握手就把风控额度用光了。

use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// WBI 的混淆表（64 个下标，**一位都不能少、不能换序**）
const MIXIN_KEY_ENC_TAB: [usize; 64] = [
    46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49, 33, 9, 42, 19,
    29, 28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40, 61, 26, 17, 0, 1, 60, 51, 30, 4,
    22, 25, 54, 21, 56, 59, 6, 63, 57, 62, 11, 36, 20, 34, 44, 52,
];

/// WBI key 的缓存时长（与旧 Node `WBI_TTL_MS` 同量级）
const WBI_TTL: Duration = Duration::from_secs(30 * 60);

static WBI_CACHE: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// 缓存：`(key, 取到的时刻)`
///
/// ⚠️ 用 `Mutex<Option<...>>` 而不是 lazy_static + Once：key 会过期，必须能重取。
pub fn cached_wbi_key() -> Option<String> {
    let g = WBI_CACHE.lock().ok()?;
    let (key, at) = g.as_ref()?;
    if at.elapsed() < WBI_TTL {
        Some(key.clone())
    } else {
        None
    }
}

pub fn store_wbi_key(key: &str) {
    if let Ok(mut g) = WBI_CACHE.lock() {
        *g = Some((key.to_string(), Instant::now()));
    }
}

/// 从 `nav` 响应里的两个图片地址算出 mixinKey。
///
/// 规则（社区口径）：
///   ① 两个 URL 各取最后一段、去掉扩展名；
///   ② 拼成一个 64 字符的串；
///   ③ 按 `MIXIN_KEY_ENC_TAB` 重排后取**前 32 位**。
///
/// ⚠️ 是"重排后取前 32"，不是"取前 32 再重排" —— 顺序错了算出来的 key 完全不同，
///    而错 key 的表现是 `-352 风控`，看不出是签名的问题。
pub fn mixin_key_from_urls(img_url: &str, sub_url: &str) -> Option<String> {
    let pick = |u: &str| -> String {
        u.rsplit('/')
            .next()
            .unwrap_or("")
            .split('.')
            .next()
            .unwrap_or("")
            .to_string()
    };
    let orig = format!("{}{}", pick(img_url), pick(sub_url));
    if orig.len() < 64 {
        return None;
    }
    let chars: Vec<char> = orig.chars().collect();
    let key: String = MIXIN_KEY_ENC_TAB
        .iter()
        .filter_map(|&i| chars.get(i).copied())
        .collect();
    Some(key.chars().take(32).collect())
}

/// 按 WBI 规则签名，返回**完整的查询串**（含 `wts` 与 `w_rid`）。
///
/// `params` 里的值一律按字符串处理（B 站自己也是这么算的）。
/// 返回的串直接拼在 URL 后面，调用方不要再排序或再编码一次。
pub fn sign_wbi(params: &[(&str, String)], mixin_key: &str) -> String {
    let wts = chrono::Utc::now().timestamp();
    // ① 加上 wts，② 过滤 `!'()*`（规则的一部分），③ 键排序
    let mut all: Vec<(String, String)> = params
        .iter()
        .map(|(k, v)| (k.to_string(), v.clone()))
        .collect();
    all.push(("wts".to_string(), wts.to_string()));
    for (_, v) in all.iter_mut() {
        *v = v
            .chars()
            .filter(|c| !matches!(c, '!' | '\'' | '(' | ')' | '*'))
            .collect();
    }
    all.sort_by(|a, b| a.0.cmp(&b.0));

    // ④ 拼查询串（**值与键都要编码**，空格按 %20 而不是 +）
    let query = all
        .iter()
        .map(|(k, v)| format!("{}={}", urlencode(k), urlencode(v)))
        .collect::<Vec<_>>()
        .join("&");

    // ⑤ md5(query + mixinKey)
    // ⚠️ 用本 crate 自带的 MD5（`md5.rs`，有 RFC 1321 官方测试向量盯着），
    //    不为这一个函数引新依赖。
    let w_rid = crate::md5::md5_hex(format!("{query}{mixin_key}").as_bytes());

    format!("{query}&w_rid={w_rid}")
}

/// RFC 3986 的百分号编码（`encodeURIComponent` 那一套）。
///
/// ⚠️ 不能用"空格变 `+`"的表单编码：B 站签名用的是 URL 编码，
///    两者对空格的处理不同，会直接导致 `w_rid` 对不上。
fn urlencode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.as_bytes() {
        match *b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

/// buvid3/buvid4 的落盘文件名
pub fn buvid_file(data_dir: &Path) -> PathBuf {
    data_dir.join("buvid.json")
}

/// 读盘上的 buvid（没有/坏了都当没有 —— 坏了就重新领，不该让服务起不来）
pub fn read_buvid(data_dir: &Path) -> Option<(String, String)> {
    let raw = std::fs::read_to_string(buvid_file(data_dir)).ok()?;
    let v: Value = serde_json::from_str(&raw).ok()?;
    let b3 = v.get("buvid3").and_then(|x| x.as_str())?.trim().to_string();
    if b3.is_empty() {
        return None;
    }
    let b4 = v
        .get("buvid4")
        .and_then(|x| x.as_str())
        .unwrap_or("")
        .to_string();
    Some((b3, b4))
}

/// 写 buvid 到盘
pub fn write_buvid(data_dir: &Path, buvid3: &str, buvid4: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(data_dir)?;
    let body = serde_json::json!({ "buvid3": buvid3, "buvid4": buvid4 });
    console_shared::store::write_json_atomic(&buvid_file(data_dir), &body)
        .map_err(|e| std::io::Error::other(e.to_string()))
}

/// 把 buvid3/buvid4 拼进 Cookie 头。已有同名项就替换，不重复加。
pub fn cookie_with_buvid(cookie: &str, buvid3: &str, buvid4: &str) -> String {
    let mut parts: Vec<String> = cookie
        .split(';')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .filter(|s| {
            !s.starts_with("buvid3=") && !s.starts_with("buvid4=")
        })
        .collect();
    if !buvid3.is_empty() {
        parts.push(format!("buvid3={buvid3}"));
    }
    if !buvid4.is_empty() {
        parts.push(format!("buvid4={buvid4}"));
    }
    parts.join("; ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 混淆表是六十四位且无重复() {
        // ⚠️ 这条不是形式主义：表少一位 ⇒ 算出来的 key 短一位 ⇒ 签名全错，
        //    而错 key 的表现是「-352 风控」，从现象看不出是表的问题。
        assert_eq!(MIXIN_KEY_ENC_TAB.len(), 64);
        let mut seen = std::collections::HashSet::new();
        for i in MIXIN_KEY_ENC_TAB {
            assert!(seen.insert(i), "下标 {i} 重复了");
            assert!(i < 64, "下标 {i} 越界");
        }
        assert_eq!(seen.len(), 64, "必须 0..63 全覆盖");
    }

    #[test]
    fn mixin_key取前32位() {
        // 造两个 32 字符的"文件名"
        let a = "0".repeat(32);
        let b = "1".repeat(32);
        let img = format!("https://i0.hdslb.com/bfs/wbi/{a}.png");
        let sub = format!("https://i0.hdslb.com/bfs/wbi/{b}.png");
        let key = mixin_key_from_urls(&img, &sub).unwrap();
        assert_eq!(key.len(), 32, "mixinKey 必须是 32 位");
        // 逐个核对：第 i 位应当来自 orig[ENC_TAB[i]]
        let orig: Vec<char> = format!("{a}{b}").chars().collect();
        for (i, &idx) in MIXIN_KEY_ENC_TAB.iter().take(32).enumerate() {
            assert_eq!(key.chars().nth(i).unwrap(), orig[idx], "第 {i} 位不对");
        }
    }

    #[test]
    fn 签名带wts和w_rid() {
        let q = sign_wbi(&[("foo", "bar".into()), ("ps", "12".into())], "0123456789abcdef0123456789abcdef");
        assert!(q.contains("wts="), "缺 wts：{q}");
        assert!(q.contains("w_rid="), "缺 w_rid：{q}");
        // 参数按**键**排序
        let foo_at = q.find("foo=").unwrap();
        let ps_at = q.find("ps=").unwrap();
        assert!(foo_at < ps_at, "参数没按 key 排序：{q}");
    }

    #[test]
    fn 签名过滤危险字符() {
        // `!'()*` 必须被去掉 —— 这是规则，不是清理数据
        let q = sign_wbi(&[("q", "a!b'c(d)e*f".into())], "k");
        assert!(q.contains("q=abcdef"), "危险字符没过滤：{q}");
    }

    #[test]
    fn 签名结构稳定() {
        // ⚠️ 参数按**键**排序 ⇒ `wts` 在 `x` 前面（'w' < 'x'）。
        //    第一版这里写成 `starts_with("x=1&wts=")`，是我想当然 —— 排序是字母序。
        let a = sign_wbi(&[("x", "1".into())], "key");
        assert!(a.starts_with("wts="), "排序不对：{a}");
        assert!(a.contains("&x=1"), "参数丢了：{a}");
        assert!(a.contains("&w_rid="), "缺签名：{a}");
        // w_rid 必须是 32 位十六进制
        let rid = a.rsplit("w_rid=").next().unwrap();
        assert_eq!(rid.len(), 32, "w_rid 长度不对：{rid}");
        assert!(rid.chars().all(|c| c.is_ascii_hexdigit()), "w_rid 不是十六进制：{rid}");
    }

    #[test]
    fn cookie合并不重复() {
        let c = cookie_with_buvid("SESSDATA=abc; buvid3=old", "new3", "new4");
        assert_eq!(c.matches("buvid3=").count(), 1, "buvid3 重复了：{c}");
        assert!(c.contains("buvid3=new3"), "没替换成新的：{c}");
        assert!(c.contains("SESSDATA=abc"), "别的 cookie 被弄丢了：{c}");
    }

    #[test]
    fn buvid落盘能读回() {
        let dir = std::env::temp_dir().join(format!("bili-buvid-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(read_buvid(&dir).is_none(), "空目录不该读出 buvid");
        write_buvid(&dir, "B3", "B4").unwrap();
        let got = read_buvid(&dir).unwrap();
        assert_eq!(got.0, "B3");
        assert_eq!(got.1, "B4");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
