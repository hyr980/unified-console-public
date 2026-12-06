//! 与 Node 对齐的「JS 语义」小工具。
//!
//! 为什么要单独一个文件：这几条只读路由的正本是 JS，返回体里有几处
//! **完全取决于 JS 语义**、而不是取决于业务的值：
//!
//!   · `new Date(ms).toLocaleString('zh-CN', { hour12: false })` —— 斜杠格式、月日不补零
//!   · `new Date(ms).toISOString()` —— UTC、带毫秒、以 `Z` 结尾
//!   · `String(n).padStart(2, '0')`
//!   · `Number(s)` —— 空串是 0、非数字是 NaN、`0x10` 是 16
//!
//! 散在各 handler 里写，迟早会各写一套、各错一处。集中在这里才谈得上「只有一个正本」。
//!
//! ⚠️ 这里的每一条都不是"我觉得应该是这样"，是对着本机 Node（v22）实测输出写的。

use chrono::{Datelike, Local, TimeZone, Timelike, Utc};

/// `String(s).padStart(width, '0')`
///
/// JS 的 padStart 按**字符数**算宽度，不按字节，所以这里也用 chars().count()。
pub fn pad_start_str(s: &str, width: usize) -> String {
    let n = s.chars().count();
    if n >= width {
        return s.to_string();
    }
    let mut out = String::with_capacity(width);
    for _ in 0..(width - n) {
        out.push('0');
    }
    out.push_str(s);
    out
}

/// `String(n).padStart(width, '0')` —— 数字先转字符串再补零
pub fn pad_start_i64(n: i64, width: usize) -> String {
    pad_start_str(&n.to_string(), width)
}

/// `new Date(ms).toLocaleString('zh-CN', { hour12: false })`
///
/// ⚠️ 输出形如 `2026/1/2 09:05:03`：**用斜杠、月和日不补零、时分秒补零、本地时区**。
///    听起来别扭，但这就是本机 Node 实测的真实输出，
///    而正本 `lib/items.mjs` 的 `itemTimeline()` / `staleInfo()` 是**原样交给调用方**的
///    （没有再做任何格式化），所以这里必须一模一样 —— 照抄奇怪行为，不是笔误。
///
/// 实测三条样本（Node v22，Asia/Shanghai）：
///   `2026-01-02 00:05:03` → `2026/1/2 00:05:03`
///   `2026-01-02 09:05:03` → `2026/1/2 09:05:03`
///   `2026-12-31 23:59:59` → `2026/12/31 23:59:59`
pub fn locale_zh_cn(ms: i64) -> String {
    match Local.timestamp_millis_opt(ms).single() {
        Some(dt) => format!(
            "{}/{}/{} {:02}:{:02}:{:02}",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second()
        ),
        // JS 里 `new Date(NaN).toLocaleString()` 返回字符串 "Invalid Date"
        None => "Invalid Date".to_string(),
    }
}

/// `new Date(ms).toISOString()`
///
/// ⚠️ 是 **UTC**（带 `Z`），和上面那个是本地时区的 `locale_zh_cn` 完全两回事。
///    正本 `/logs` 与 `/selfrecall` 用的是这个，所以界面上看到的时间会比本地早 8 小时 ——
///    这是正本如此（`index.mjs:978` 与 `:1051`），不是这里算错。
pub fn to_iso_string(ms: i64) -> String {
    match Utc.timestamp_millis_opt(ms).single() {
        Some(dt) => format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}Z",
            dt.year(),
            dt.month(),
            dt.day(),
            dt.hour(),
            dt.minute(),
            dt.second(),
            dt.timestamp_subsec_millis()
        ),
        None => "Invalid Date".to_string(),
    }
}

/// `new Date(ms).toISOString().replace('T', ' ').slice(0, 19)`
///
/// 正本 `/logs` 的 `time` 字段就是这么来的（`index.mjs:978`）。
/// 注意它**只截到秒**、丢掉毫秒、保留 UTC。
pub fn to_iso_string_seconds(ms: i64) -> String {
    let s = to_iso_string(ms);
    let mut out = s.replace('T', " ");
    out.truncate(19);
    out
}

/// `Number(s)` —— 算不出来（JS 的 NaN）返回 `None`。
///
/// 覆盖正本实际会碰到的形态：十进制、指数、`0x`/`0b`/`0o` 前缀、`Infinity`、空白串。
///
/// ⚠️ 显式挡掉 Rust `f64::from_str` 认、而 JS **不认**的写法（`inf` / `nan` / `1_000`）：
///    不挡的话 `/logs?limit=inf` 在 Rust 会变成「取全部」，在 Node 是 500 —— 那就不是等价了。
pub fn js_number(s: &str) -> Option<f64> {
    let t = s.trim();
    // JS: Number("") === 0，Number("   ") === 0
    if t.is_empty() {
        return Some(0.0);
    }
    match t {
        // ⚠️ 大小写是敏感的：`Number("Infinity")` 是 Infinity，`Number("infinity")` 是 NaN
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    // 进制前缀只在**不带正负号**时合法（`Number("-0x10")` 是 NaN）
    let lower = t.to_ascii_lowercase();
    for (prefix, radix) in [("0x", 16u32), ("0b", 2), ("0o", 8)] {
        if let Some(rest) = lower.strip_prefix(prefix) {
            return u128::from_str_radix(rest, radix).ok().map(|v| v as f64);
        }
    }
    // JS 不认下划线分隔符，Rust 的 parse 认 —— 先挡
    if t.contains('_') {
        return None;
    }
    // Rust 认 "nan"/"inf"/"infinity"（大小写不敏感），JS 不认
    let bare = lower.trim_start_matches(['+', '-']);
    if matches!(bare, "nan" | "inf" | "infinity") {
        return None;
    }
    t.parse::<f64>().ok()
}

/// `Math.min(Number(x), cap)` 之后的 LIMIT。
///
/// 三种结果要分开：
///   · `Ok(Some(n))` —— 正常数值，直接绑进 `LIMIT ?`
///   · `Err(())`     —— JS 那边会得到 NaN，绑进 SQLite 就是 `datatype mismatch` ⇒ 正本走 500
///   · 非整数的浮点同理（SQLite 的 `LIMIT 1.5` 也是 `datatype mismatch`）
///
/// ⚠️ 为什么不"顺手修好"（把 NaN 当成默认值）：正本 `/logs?limit=abc` 现在就是
///    500 `{"error":"datatype mismatch"}`。改掉它 = 行为不等价，而且会让调用方
///    误以为"参数写错也没关系"。要改是另一个决定，不是补接口时顺手做的事。
pub fn limit_arg(raw: Option<&f64>, default: f64, cap: Option<f64>) -> Result<i64, ()> {
    let mut n = raw.copied().unwrap_or(default);
    if let Some(c) = cap {
        // ⚠️⚠️ 这里**不能**写 `n.min(c)`：
        //    Rust 的 `f64::min` 是 IEEE 754-2019 的 `minimumNumber`，
        //    `NaN.min(500.0)` 返回 **500.0**（把 NaN 当不存在）；
        //    JS 的 `Math.min(NaN, 500)` 是 **NaN**。
        //    写成 `.min()` 的话 `/logs?limit=abc` 会静默变成"取 500 条"，
        //    而正本是 500 datatype mismatch —— 报错被吞掉，调用方以为参数没问题。
        //    （这条 2026-12-06 实测踩到过：先写了 .min()，测试里 500 变成了 200。）
        if n.is_nan() || c.is_nan() {
            n = f64::NAN;
        } else {
            n = n.min(c);
        }
    }
    if !n.is_finite() || n.fract() != 0.0 {
        return Err(());
    }
    Ok(n as i64)
}

/// `String(s).length` —— **UTF-16 码元数**，不是字符数也不是字节数。
///
/// ⚠️ 为什么必须区分：正本里好几处拿 `.length` 当"字符数"用（`/snapshot` 的
///    `chars: text.length`、`/marvis/pack` 的 `chars: body.length`、
///    `/remember/classify` 的 `t.slice(0,60)`），而 JS 的 `.length` 数的是
///    **UTF-16 码元**：中文 1 个、emoji 2 个。
///    Rust 的 `chars().count()` 数的是 Unicode 标量（emoji 也是 1），
///    对纯中文等价，**对 emoji 会少算** ⇒ 报出去的字数跟 Node 对不上。
pub fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `String(s).slice(0, n)` —— 按 **UTF-16 码元**截断。
///
/// ⚠️ 照 JS 的语义：截断点落在代理对中间时，JS 会留下**半个代理**
///    （JSON 里表现为一个孤立的 `\ud83d`）。这里也照做 —— 用
///    `String::from_utf16_lossy` 会把半个代理换成 U+FFFD，那是**不同的字节**。
///    所以这里返回 `Vec<u16>` 而不是 `String`，由调用方决定怎么落。
///
///    实际影响：只有"标题/正文里恰好有 emoji 且正好被截在 emoji 中间"才会碰到，
///    但这正是"字段名一个字都不能改"之外还要对齐**值**的那一类差异。
pub fn js_slice_utf16(s: &str, n: usize) -> Vec<u16> {
    s.encode_utf16().take(n).collect()
}

/// 能安全转成 `String` 的那部分截断（截断点不在代理对中间时无损）。
///
/// 用于只取前 N 个码元、且**结果里不会有孤立代理**的场合（绝大多数中文文本）。
pub fn js_slice_lossy(s: &str, n: usize) -> String {
    let units = js_slice_utf16(s, n);
    String::from_utf16_lossy(&units)
}

/// `String(n)` —— 数字的 JS 文本形态（拼进文案用）。
///
/// ⚠️ 与 `js_num` 的区别：`js_num` 造的是 **JSON 值**（整数不带 `.0`），
///    这个造的是**字符串**（拼进 `verdict` 这类文案里）。
///    两者规则相同：JS 的 `String(1200)` 是 `"1200"` 不是 `"1200.0"`。
pub fn js_num_text(v: f64) -> String {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    }
}

/// 把 `f64` 变成 JSON 数字，且**整数不写成 `1.0`**。
///
/// 正本里 `limits` 这类对象是 JS Number，`JSON.stringify(1200)` 是 `1200` 不是 `1200.0`。
/// serde_json 对 `f64` 一律带小数点 ⇒ 直接 `json!(1200.0)` 会多出 `.0`，
/// 前端若用 `=== 1200` 比就失败（JS 里 1200.0 === 1200 但字符串拼接不同）。
pub fn js_num(v: f64) -> serde_json::Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9.007_199_254_740_992e15 {
        serde_json::json!(v as i64)
    } else {
        serde_json::json!(v)
    }
}

/// JS 的「真值」判断 —— `p?.who || '-'` 这类 `||` 兜底要用。
///
/// ⚠️ 注意 `[]` 和 `{}` 在 JS 里是 **truthy**（空数组也真），
///    别照着"空就是没有"的直觉写。
pub fn js_truthy(v: &serde_json::Value) -> bool {
    match v {
        serde_json::Value::Null => false,
        serde_json::Value::Bool(b) => *b,
        serde_json::Value::Number(n) => n.as_f64().map(|f| f != 0.0 && !f.is_nan()).unwrap_or(true),
        serde_json::Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn 补零与正本一致() {
        assert_eq!(pad_start_i64(7, 2), "07");
        assert_eq!(pad_start_i64(7, 4), "0007");
        assert_eq!(pad_start_i64(12345, 2), "12345"); // 超宽不截断
        assert_eq!(pad_start_str("", 2), "00");
    }

    #[test]
    fn 本地时间格式是斜杠且月日不补零() {
        // 2026-01-02 00:05:03 本地（Asia/Shanghai）
        let ms = Local
            .with_ymd_and_hms(2026, 1, 2, 0, 5, 3)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(locale_zh_cn(ms), "2026/1/2 00:05:03");
        // 两位数月份/日期不补零，但时分秒补
        let ms2 = Local
            .with_ymd_and_hms(2026, 12, 31, 23, 59, 59)
            .single()
            .unwrap()
            .timestamp_millis();
        assert_eq!(locale_zh_cn(ms2), "2026/12/31 23:59:59");
    }

    #[test]
    fn iso_是_utc_且带毫秒() {
        let ms = Utc
            .with_ymd_and_hms(2025, 12, 6, 5, 46, 40)
            .single()
            .unwrap()
            .timestamp_millis()
            + 123;
        assert_eq!(to_iso_string(ms), "2025-12-06T05:46:40.123Z");
        // /logs 那个字段只到秒、T 变空格
        assert_eq!(to_iso_string_seconds(ms), "2025-12-06 05:46:40");
    }

    #[test]
    fn number_语义与_js_一致() {
        assert_eq!(js_number(""), Some(0.0));
        assert_eq!(js_number("  "), Some(0.0));
        assert_eq!(js_number("50"), Some(50.0));
        assert_eq!(js_number(" 12 "), Some(12.0));
        assert_eq!(js_number("0x10"), Some(16.0));
        assert_eq!(js_number("0b101"), Some(5.0));
        assert_eq!(js_number("1e3"), Some(1000.0));
        assert_eq!(js_number("abc"), None);
        // Rust 认、JS 不认的三种写法必须挡掉
        assert_eq!(js_number("inf"), None);
        assert_eq!(js_number("nan"), None);
        assert_eq!(js_number("1_000"), None);
        assert_eq!(js_number("Infinity"), Some(f64::INFINITY));
    }

    #[test]
    fn limit_非数字要报错而不是吞掉() {
        // 正本 `/logs?limit=abc` 是 500 datatype mismatch，这里必须能区分出来
        assert_eq!(limit_arg(Some(&f64::NAN), 30.0, Some(500.0)), Err(()));
        assert_eq!(limit_arg(Some(&1.5), 30.0, Some(500.0)), Err(()));
        assert_eq!(limit_arg(None, 30.0, Some(500.0)), Ok(30));
        assert_eq!(limit_arg(Some(&1000.0), 30.0, Some(500.0)), Ok(500));
        // 负数在 SQLite 里是"不限"，绑定本身合法
        assert_eq!(limit_arg(Some(&-5.0), 30.0, Some(500.0)), Ok(-5));
        // ⚠️ 这条是回归护栏：Rust 的 f64::min 会把 NaN 吃掉（返回 cap），
        //    JS 的 Math.min 不会。写成 .min() 这里就会红。
        assert!(
            f64::NAN.min(500.0) == 500.0,
            "前提变了：Rust 的 f64::min 现在不再吞 NaN，那这条护栏要重写"
        );
    }

    #[test]
    fn js_真值判断() {
        assert!(!js_truthy(&json!(null)));
        assert!(!js_truthy(&json!(false)));
        assert!(!js_truthy(&json!(0)));
        assert!(!js_truthy(&json!("")));
        // 空数组/空对象在 JS 里是真 —— 这条最容易写反
        assert!(js_truthy(&json!([])));
        assert!(js_truthy(&json!({})));
        assert!(js_truthy(&json!("agent")));
    }
}
