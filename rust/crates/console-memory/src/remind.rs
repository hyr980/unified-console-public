//! `/remind` —— 维护提醒。
//!
//! 正本＝`index.mjs:1930-1940`（路由）＋ `lib/remind.mjs`（规则与记录）。
//!
//! ⭐ 设计意图（用户 2026-10-07 定，3.0 照搬）：
//!    把「该维护记忆了」这件事**挂到接口输出上** —— 我在调记忆库 ⇒ 说明我在干活
//!    ⇒ 这时提醒才有意义。不用改提示词、不破前缀缓存，提醒只在干活时冒出来，天然不吵。
//!
//! ⏱ 阈值按**小时**算（用户 2026-10-07 改：按天算等于永不触发）。
//! 🔄 **提醒过就重置倒计时**：所以每项记两个时间 ——「最后X」（我真做过）
//!    ＋「最后X·提醒」（提醒过我）。判断用两者中**较新的**那个
//!    ⇒ 不吵，但"真做过"的时间不丢。
//!
//! ⚠️ 顺序有语义（正本注释点名"我踩过"）：
//!    **先取 due，再生成文本** —— `remindText` 会重置倒计时，顺序反了 due 就变空。
//!
//! ⚠️ 记录文件路径**不跟着 `MEM3_DATA_DIR` 走**：正本写的是 `DSH_DATA_HOME` 派生的
//!    `<DSH_DATA_HOME>/记忆库3.0/data/.维护记录.json`。这是 3.0 时代留下的固定位置，
//!    跟库文件放哪无关 —— 照抄，别"顺手统一"到 memory_dir 下，那会让现有记录读不到。

use serde_json::{json, Value};
use std::path::PathBuf;

use crate::jscompat::js_len;

const HOUR_MS: i64 = 3_600_000;

/// `Date.now()`
fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// 到期规则（单位＝小时）
///
/// ⚠️ 字段顺序是 `key, label, how, hours`（正本 RULES 的字面量顺序），
///    它决定了 `dueList` 里 `{...r}` 展开后回执的字段集合与内容。
pub struct Rule {
    pub key: &'static str,
    pub label: &'static str,
    pub how: &'static str,
    pub hours: i64,
}

pub const RULES: [Rule; 3] = [
    Rule {
        key: "最后体检",
        label: "体检",
        how: "跑一次 /checkup",
        hours: 12,
    },
    Rule {
        key: "最后投递",
        label: "投递",
        how: "有没有该记下来的东西？投一次",
        hours: 8,
    },
    Rule {
        key: "最后整理",
        label: "整理",
        how: "合并同类／清理过期条目",
        hours: 72,
    },
];

fn alert_key(k: &str) -> String {
    format!("{k}·提醒")
}

/// 数据根：`DSH_DATA_HOME` 优先，否则 `%USERPROFILE%/dsh-data`（不写死盘符）
///
/// ⚠️ 这是 `remind` 与 `marvis` **共用**的那一个数据根（正本两边都写
///    `process.env.DSH_DATA_HOME || join(USERPROFILE||HOME||'.', 'dsh-data')`）。
///    所以放在这里公开，`marvis.rs` 复用它 —— 两处各写一份迟早分岔。
pub fn dsh_data_home() -> PathBuf {
    if let Ok(v) = std::env::var("DSH_DATA_HOME") {
        let v = v.trim();
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    let profile = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .unwrap_or_else(|_| ".".to_string());
    PathBuf::from(profile).join("dsh-data")
}

/// `REC` —— `MEM3_REMIND_REC` 优先，否则 `<DSH_DATA_HOME>/记忆库3.0/data/.维护记录.json`
pub fn record_path() -> PathBuf {
    if let Ok(v) = std::env::var("MEM3_REMIND_REC") {
        let v = v.trim();
        if !v.is_empty() {
            return PathBuf::from(v);
        }
    }
    dsh_data_home().join("记忆库3.0").join("data").join(".维护记录.json")
}

/// 有序的扁平 JSON 对象。
///
/// ⚠️ 为什么要自己排一遍序（而不是直接用 `serde_json::Value`）：
///    1. 这份文件是**用户数据**，每次提醒都会原地重写。`serde_json::Value` 默认是
///       `BTreeMap`，写回去会把键名按字典序重排 —— 文件内容变了，虽然语义一样，
///       但那是"我们顺手改了用户的数据"，不该发生。
///    2. 正本是 `JSON.stringify(rec, null, 2)`：保插入顺序、缩进 2 空格、末尾一个换行。
///       这里逐项对齐，读写的字节形态与 Node 一致。
#[derive(Default)]
pub struct Rec {
    pub pairs: Vec<(String, Value)>,
}

impl Rec {
    pub fn get(&self, key: &str) -> Option<&Value> {
        self.pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// `rec[key] = value` —— 已存在就原地替换（**不改变位置**），否则追加到末尾
    pub fn set(&mut self, key: &str, value: Value) {
        if let Some(slot) = self.pairs.iter_mut().find(|(k, _)| k == key) {
            slot.1 = value;
        } else {
            self.pairs.push((key.to_string(), value));
        }
    }

    /// `JSON.stringify(rec, null, 2) + '\n'`
    pub fn to_pretty_json(&self) -> String {
        if self.pairs.is_empty() {
            // `JSON.stringify({}, null, 2)` 是 `"{}"`
            return "{}\n".to_string();
        }
        let mut out = String::from("{\n");
        for (i, (k, v)) in self.pairs.iter().enumerate() {
            out.push_str("  ");
            out.push_str(&serde_json::to_string(k).unwrap_or_else(|_| "\"\"".into()));
            out.push_str(": ");
            out.push_str(&serde_json::to_string(v).unwrap_or_else(|_| "null".into()));
            if i + 1 < self.pairs.len() {
                out.push(',');
            }
            out.push('\n');
        }
        out.push_str("}\n");
        out
    }
}

/// `readRec()` —— 读不到/坏档一律回 `{}`（正本 `try { JSON.parse } catch { return {} }`）
pub fn read_rec() -> Rec {
    read_rec_at(&record_path())
}

/// `readRec()` 的显式路径版
pub fn read_rec_at(path: &std::path::Path) -> Rec {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Rec::default();
    };
    parse_ordered(&raw).unwrap_or_default()
}

/// 解析顶层对象并**保留键序**；不是对象/解析失败回 `None`（＝正本的 catch 分支）
fn parse_ordered(raw: &str) -> Option<Rec> {
    // 先整体过一遍 serde_json，保证合法（嵌套值也由它解析）
    let v: Value = serde_json::from_str(raw).ok()?;
    let Value::Object(_) = v else { return None };

    // 再按源码顺序扫一遍顶层键值对。
    //
    // ⚠️ 只处理**扁平对象**：这份文件本来就是 `{ "键": "ISO 时间" }`。
    //    遇到嵌套值不会误判 —— 下面用括号深度跟踪，深度回到 1 才认键。
    let bytes: Vec<char> = raw.chars().collect();
    let mut pairs: Vec<(String, Value)> = Vec::new();
    let mut i = 0usize;
    // 跳过开头的空白与 '{'
    while i < bytes.len() && bytes[i] != '{' {
        i += 1;
    }
    i += 1;
    let mut depth = 1i32;
    while i < bytes.len() {
        // 找本层的字符串键
        while i < bytes.len() && (bytes[i].is_whitespace() || bytes[i] == ',') {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != '"' {
            break;
        }
        // 读键（带转义）
        let (key, next) = read_json_string(&bytes, i)?;
        i = next;
        while i < bytes.len() && bytes[i].is_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != ':' {
            break;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_whitespace() {
            i += 1;
        }
        // 读值：一直吃到本层的 ',' 或 '}'（跟踪嵌套深度与字符串）
        let start = i;
        let mut in_str = false;
        let mut esc = false;
        while i < bytes.len() {
            let c = bytes[i];
            if in_str {
                if esc {
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    in_str = false;
                }
            } else if c == '"' {
                in_str = true;
            } else if c == '{' || c == '[' {
                depth += 1;
            } else if c == '}' || c == ']' {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            } else if c == ',' && depth == 1 {
                break;
            }
            i += 1;
        }
        let val_raw: String = bytes[start..i].iter().collect();
        let val: Value = serde_json::from_str(val_raw.trim()).ok()?;
        pairs.push((key, val));
        if i >= bytes.len() || bytes[i] == '}' {
            break;
        }
        i += 1; // 跳过 ','
    }
    Some(Rec { pairs })
}

/// 从 `i`（指向开头的 `"`）读一个 JSON 字符串，返回 (内容, 结束后下标)
fn read_json_string(chars: &[char], mut i: usize) -> Option<(String, usize)> {
    if chars.get(i) != Some(&'"') {
        return None;
    }
    i += 1;
    let mut buf = String::new();
    while i < chars.len() {
        let c = chars[i];
        if c == '\\' {
            i += 1;
            let e = *chars.get(i)?;
            match e {
                '"' => buf.push('"'),
                '\\' => buf.push('\\'),
                '/' => buf.push('/'),
                'b' => buf.push('\u{8}'),
                'f' => buf.push('\u{c}'),
                'n' => buf.push('\n'),
                'r' => buf.push('\r'),
                't' => buf.push('\t'),
                'u' => {
                    let hex: String = chars.get(i + 1..i + 5)?.iter().collect();
                    let code = u32::from_str_radix(&hex, 16).ok()?;
                    i += 4;
                    if let Some(ch) = char::from_u32(code) {
                        buf.push(ch);
                    }
                }
                other => buf.push(other),
            }
            i += 1;
            continue;
        }
        if c == '"' {
            return Some((buf, i + 1));
        }
        buf.push(c);
        i += 1;
    }
    None
}

/// 写回（`touch` 的落盘那一步）：先建目录，再写临时文件并原子替换
fn write_rec_at(path: &std::path::Path, rec: &Rec) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "tmp.{}",
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    std::fs::write(&tmp, rec.to_pretty_json())?;
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// `touch(key, when)` —— 记一笔（key 用 RULES 里的 key）
pub fn touch(key: &str, when: Option<String>) -> String {
    touch_at(&record_path(), key, when)
}

/// `touch` 的显式路径版。
///
/// ⚠️ 为什么要单独开一个：`record_path()` 读的是**进程级**环境变量，
///    而 `cargo test` 默认多线程并行 —— 测试里用 `set_var` 改它会让别的测试读到
///    同一个路径，互相踩（实测红过一次）。测试改用这个版本，就不必碰环境变量。
pub fn touch_at(path: &std::path::Path, key: &str, when: Option<String>) -> String {
    let mut rec = read_rec_at(path);
    let value = when.unwrap_or_else(now_iso);
    rec.set(key, Value::String(value.clone()));
    if let Err(e) = write_rec_at(path, &rec) {
        eprintln!("[console-memory] remind::touch_at 写回失败 ({}): {e}", path.display());
    }
    value
}

/// `new Date().toISOString()` —— UTC、带毫秒、以 `Z` 结尾
fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// `toTime(s)` —— 解析成毫秒；空/坏档回 `None`
///
/// ⚠️ 两档口径照抄正本：
///   · `s.length === 10`（`YYYY-MM-DD`）⇒ `new Date(s + 'T00:00:00')`，**本地时间**；
///   · 其余 ⇒ `new Date(s)`；带 `Z` 的按 UTC、不带时区的按本地。
fn to_time(v: Option<&Value>) -> Option<i64> {
    let v = v?;
    // JS 的 `if (!s) return null`：null / '' / 0 / false 都是假
    let s = match v {
        Value::String(s) => {
            if s.is_empty() {
                return None;
            }
            s.clone()
        }
        Value::Number(n) => return Some(n.as_f64()? as i64),
        Value::Null | Value::Bool(false) => return None,
        _ => return None,
    };
    if js_len(&s) == 10 {
        if let Ok(d) = chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d") {
            let local = d.and_hms_opt(0, 0, 0)?;
            return local
                .and_local_timezone(chrono::Local)
                .single()
                .map(|dt| dt.timestamp_millis());
        }
        return None;
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(&s) {
        return Some(dt.timestamp_millis());
    }
    for fmt in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%d %H:%M:%S%.f", "%Y/%m/%d %H:%M:%S"] {
        if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(&s, fmt) {
            return naive
                .and_local_timezone(chrono::Local)
                .single()
                .map(|dt| dt.timestamp_millis());
        }
    }
    if let Ok(d) = chrono::NaiveDate::parse_from_str(&s, "%Y-%m-%d") {
        return d
            .and_hms_opt(0, 0, 0)?
            .and_local_timezone(chrono::Local)
            .single()
            .map(|dt| dt.timestamp_millis());
    }
    None
}

/// `showTime(s)` —— 给人看的时间
///
/// ⚠️ `s.length === 10` 就**原样输出**（不补时分），其余取前 16 位并把 `T` 换成空格
///    ⇒ `2026-12-03T08:06:40.853Z` 显示成 `2026-12-03 08:06`（**UTC**，比本地早 8 小时）。
///    这是正本如此，不是这里算错。
fn show_time(v: Option<&Value>) -> String {
    let Some(v) = v else { return "从没记过".to_string() };
    let s = match v {
        Value::String(s) => s.clone(),
        Value::Null => return "从没记过".to_string(),
        other => other.to_string(),
    };
    if s.is_empty() {
        return "从没记过".to_string();
    }
    if js_len(&s) == 10 {
        return s;
    }
    let cut = crate::jscompat::js_slice_lossy(&s, 16);
    cut.replace('T', " ")
}

/// `/remind` 的 `reset` 判据 —— 正本 `url.searchParams.get('reset') !== '0'`
///
/// ⚠️ **不传也算 true**（会重置倒计时），只有显式 `?reset=0` 才不打扰。
///    这个"默认真值"很容易手滑写反（写成 unwrap_or(false)），所以单独抽出来钉住。
pub fn reset_from_query(raw: Option<&str>) -> bool {
    raw.map(|s| s != "0").unwrap_or(true)
}

/// `dueList(now)` —— 到期的项
///
/// ⚠️ 判断基准＝「真做过」与「提醒过」中**较新的**那个。
/// ⚠️ 从没记过（base 为 0）也算到期，且 `last` / `over` 都是 **null**（不是 0）。
/// ⚠️ 边界是 `over > hours`（**严格大于**）：正好等于阈值时**不算**到期。
pub fn due_list(now_ms: i64) -> Vec<Value> {
    due_list_at(&record_path(), now_ms)
}

/// `dueList(now)` 的显式路径版（测试用，避免碰进程级环境变量）
pub fn due_list_at(record_file: &std::path::Path, now_ms: i64) -> Vec<Value> {
    let rec = read_rec_at(record_file);
    let mut out = Vec::new();
    for r in RULES.iter() {
        let t_do = to_time(rec.get(r.key)).unwrap_or(0);
        let t_alert = to_time(rec.get(&alert_key(r.key))).unwrap_or(0);
        let base = t_do.max(t_alert);
        if base == 0 {
            out.push(json!({
                "key": r.key,
                "label": r.label,
                "how": r.how,
                "hours": r.hours,
                "last": null,
                "over": null,
            }));
            continue;
        }
        // `Math.floor((now - base) / HOUR)`
        let over = (now_ms - base).div_euclid(HOUR_MS);
        if over > r.hours {
            out.push(json!({
                "key": r.key,
                "label": r.label,
                "how": r.how,
                "hours": r.hours,
                "last": rec.get(r.key).cloned().unwrap_or(Value::Null),
                "alertAt": rec.get(&alert_key(r.key)).cloned().unwrap_or(Value::Null),
                "over": over,
            }));
        }
    }
    out
}

/// `remindText(scriptName, {reset})` —— 返回 `None` 表示"没有到期的维护项"
pub fn remind_text(script_name: &str, reset: bool) -> Option<String> {
    let due = due_list(now_ms());
    if due.is_empty() {
        return None;
    }
    let mut lines = vec![format!("⏰ 记忆维护提醒（来自 {script_name}）")];
    for d in due.iter() {
        let last = d.get("last").filter(|v| !v.is_null());
        let when = match last {
            Some(l) => format!(
                "上次做过 {}{}（已过 {} 小时，线 {} 小时）",
                show_time(Some(l)),
                "",
                d.get("over").and_then(|v| v.as_i64()).unwrap_or(0),
                d.get("hours").and_then(|v| v.as_i64()).unwrap_or(0)
            ),
            None => format!(
                "从没记过（线 {} 小时）",
                d.get("hours").and_then(|v| v.as_i64()).unwrap_or(0)
            ),
        };
        // ⚠️ `d.alertAt ? ... : ''` —— 空串 / null 都不追加
        let alert_at = d.get("alertAt").filter(|v| !v.is_null() && v.as_str() != Some(""));
        let again = match alert_at {
            Some(a) => format!("；上次提醒 {}", show_time(Some(a))),
            None => String::new(),
        };
        lines.push(format!(
            "  · {}：{}{} ⇒ {}",
            d.get("label").and_then(|v| v.as_str()).unwrap_or(""),
            when,
            again,
            d.get("how").and_then(|v| v.as_str()).unwrap_or("")
        ));
    }
    lines.push("  （提醒过就重新计时；不在干活时不会打扰）".to_string());
    if reset {
        for d in due.iter() {
            if let Some(k) = d.get("key").and_then(|v| v.as_str()) {
                touch(&alert_key(k), None);
            }
        }
    }
    Some(lines.join("\n"))
}

/// `/remind` 的完整回执（`index.mjs:1930-1940`）
///
/// ⚠️ `note` 是 `text ? null : '没有到期的维护项'` —— **有提醒时是 null**。
pub fn remind_payload(reset: bool) -> Value {
    // ⚠️ 顺序有语义：先取 due（按调用前的记录算），再生成文本（会改记录）
    let due = due_list(now_ms());
    let text = remind_text("API", reset);
    let rules: Vec<Value> = RULES
        .iter()
        .map(|r| {
            json!({
                "key": r.key,
                "label": r.label,
                "hours": r.hours,
                "how": r.how,
            })
        })
        .collect();
    json!({
        "ok": true,
        "due": due,
        "text": text,
        "rules": rules,
        "note": if text.is_some() { Value::Null } else { json!("没有到期的维护项") },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[test]
    fn 记录文件的读写保键序且格式与_node_一致() {
        let mut rec = Rec::default();
        // ⚠️ 插入顺序必须**故意与字典序相反**，否则排序型的错误实现也能过。
        //    "最后整理"(整 U+6574) 排在 "最后体检"(体 U+4F53) **之后**，
        //    所以先插整理、后插体检：插入序 ≠ 字典序，排序的实现会在这里露馅。
        rec.set("最后整理", json!("2026-12-03T08:06:40.853Z"));
        rec.set("最后体检", json!("2026-10-30T13:34:24.742Z"));
        // 原地替换不改变位置
        rec.set("最后整理", json!("2026-12-04T00:00:00.000Z"));
        let text = rec.to_pretty_json();
        assert_eq!(
            text,
            "{\n  \"最后整理\": \"2026-12-04T00:00:00.000Z\",\n  \"最后体检\": \"2026-10-30T13:34:24.742Z\"\n}\n",
            "键序必须保持插入序（正本是 JSON.stringify 的保序语义）"
        );
        // 回读：键序要跟写出去的一样（按字典序重排的实现会在这里翻车）
        let back = parse_ordered(&text).unwrap();
        assert_eq!(back.pairs[0].0, "最后整理");
        assert_eq!(back.pairs[1].0, "最后体检");
        // 再写一遍：字节必须完全一致（幂等，不许因为重排而漂移）
        assert_eq!(back.to_pretty_json(), text);
    }

    #[test]
    fn 记录文件真落盘时键序也不漂() {
        // ⚠️ 上一条测的是内存里的 Rec；这条守的是"整份重写不重排用户数据"这条规矩 ——
        //    直接对着**文件**做，不经过环境变量。
        //
        // ⚠️⚠️ 不能用 `std::env::set_var("MEM3_REMIND_REC", …)` 来做：环境变量是**进程级**的，
        //    cargo test 默认多线程并行 ⇒ 别的测试（比如到期判据那条）会同时读到
        //    这里设的路径，互相踩。实测就这么红过一次。⇒ 改成显式传路径的 `_at` 版本。
        let dir = TempDir::new().unwrap();
        let p = dir.path().join("维护记录.json");
        std::fs::write(
            &p,
            "{\n  \"最后整理\": \"2026-12-03T08:06:40.853Z\",\n  \"最后体检\": \"2026-10-30T13:34:24.742Z\"\n}\n",
        )
        .unwrap();
        // touch 一个新键：已有的两个位置不许动
        touch_at(&p, "最后投递", Some("2026-12-05T00:00:00.000Z".to_string()));
        let raw = std::fs::read_to_string(&p).unwrap();
        assert_eq!(
            raw,
            "{\n  \"最后整理\": \"2026-12-03T08:06:40.853Z\",\n  \"最后体检\": \"2026-10-30T13:34:24.742Z\",\n  \"最后投递\": \"2026-12-05T00:00:00.000Z\"\n}\n",
            "已有的键必须原地不动，新键追加到末尾：{raw}"
        );
    }

    #[test]
    fn 空对象写成花括号() {
        assert_eq!(Rec::default().to_pretty_json(), "{}\n");
    }

    #[test]
    fn 坏档读成空对象不报错() {
        assert!(parse_ordered("not json").is_none());
        // JSON 数组不是对象 ⇒ 正本 `Object.keys` 上也能跑，但写回会变成 {}；这里按"坏档"处理
        assert!(parse_ordered("[1,2]").is_none());
    }

    #[test]
    fn 到期判据是严格大于不是大于等于() {
        // ⚠️ 这条是给 M6 那类改法设的护栏：`over > hours` 写成 `>=` 时，
        //    "刚好到线"会被错判成到期，提醒会提前一小时冒出来。
        //    构造：最后做过 12 小时 00 分整 ⇒ over 正好等于 12（体检那条的线）
        //
        // ⚠️ 用 `due_list_at`（显式路径）而不是改环境变量：后者是进程级的，
        //    cargo test 并行时会踩到别的测试。
        let now = 1_800_000_000_000i64;
        let exactly = chrono::DateTime::from_timestamp_millis(now - 12 * HOUR_MS)
            .unwrap()
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let dir = TempDir::new().unwrap();
        let rec_path = dir.path().join("维护记录.json");
        std::fs::write(
            &rec_path,
            format!(
                "{{\n  \"最后体检\": {},\n  \"最后投递\": {},\n  \"最后整理\": {}\n}}\n",
                serde_json::to_string(&exactly).unwrap(),
                serde_json::to_string(&exactly).unwrap(),
                serde_json::to_string(&exactly).unwrap(),
            ),
        )
        .unwrap();
        let due = due_list_at(&rec_path, now);
        let keys: Vec<String> = due
            .iter()
            .filter_map(|d| d.get("key").and_then(|v| v.as_str()).map(String::from))
            .collect();
        // 体检线 12 小时、投递线 8 小时：都"正好等于" ⇒ 只有 8 小时那条**超过**了线
        assert!(
            !keys.contains(&"最后体检".to_string()),
            "正好 12 小时不算到期（判据是 >，不是 >=）：{keys:?}"
        );
        assert!(
            keys.contains(&"最后投递".to_string()),
            "12 小时 > 投递的 8 小时线，该到期：{keys:?}"
        );
        let _ = std::fs::remove_file(&rec_path);
    }

    #[test]
    fn reset_参数默认真值() {
        // 正本 `get('reset') !== '0'`：不传 = 重置；只有显式 '0' 才不重置
        assert_eq!(reset_from_query(None), true);
        assert_eq!(reset_from_query(Some("0")), false);
        assert_eq!(reset_from_query(Some("1")), true);
        assert_eq!(reset_from_query(Some("")), true, "空串 !== '0'，仍然重置");
        assert_eq!(reset_from_query(Some("false")), true, "字符串 'false' 不是 '0'");
    }

    #[test]
    fn 时长解析两档口径() {
        // 带 Z ⇒ UTC（这个数是 Node `new Date('2026-10-30T13:34:24.742Z').getTime()` 实算值）
        let v = json!("2026-10-30T13:34:24.742Z");
        let ms = to_time(Some(&v)).unwrap();
        assert_eq!(ms, 1_793_367_264_742);
        // 10 位日期 ⇒ 本地零点
        let d = json!("2026-10-30");
        let ms2 = to_time(Some(&d)).unwrap();
        let local = chrono::NaiveDate::parse_from_str("2026-10-30", "%Y-%m-%d")
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_local_timezone(chrono::Local)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(ms2, local);
        // 空值 / null ⇒ None
        assert_eq!(to_time(Some(&json!(""))), None);
        assert_eq!(to_time(Some(&Value::Null)), None);
        assert_eq!(to_time(None), None);
    }

    #[test]
    fn 显示时间照抄正本的截断() {
        assert_eq!(show_time(None), "从没记过");
        assert_eq!(show_time(Some(&json!(""))), "从没记过");
        // 10 位原样
        assert_eq!(show_time(Some(&json!("2026-10-30"))), "2026-10-30");
        // 其余取 16 位、T 变空格（保持 UTC，不换算）
        assert_eq!(
            show_time(Some(&json!("2026-12-03T08:06:40.853Z"))),
            "2026-12-03 08:06"
        );
    }
}



