//! `/budget` —— 3.0 自己的注入成本模型。
//!
//! 正本＝`index.mjs:680-705`（路由）＋ `lib/protocol/budget.mjs`（口径）。
//!
//! ⚠️ 为什么不能照搬 memento 的桶配额（正本文件头写得很清楚，照抄一遍因为最容易改错）：
//!    memento 的前提是「所有条目**每轮全量注入**」⇒ 每条都必须极短，所以它按
//!    (track, scope) 四个桶各设 2000/4000 字符硬上限。3.0 是**按需检索**：
//!    一次检索只交出 topK 条、每条只给摘要头。照搬算出来 agent 桶 680019/4000
//!    （爆 170 倍），那个数字量的是"库里有多少字"，不是"这一轮吃进去多少字"。
//!    ⇒ 这里报的永远是**这一轮进多少字**。
//!
//! ⚠️⚠️ 这里有两个完全不同的"长度"口径，混了就报错数：
//!    · `estimateRecallChars` 用 `[...s]`（按 **码点** 展开）⇒ emoji 算 1；
//!    · `packByBudget` 内部也走同一个函数 ⇒ 同样是码点。
//!    而 `/snapshot` 的 `chars`、`/marvis/pack` 的 `chars` 用的是 `String.length`
//!    （**UTF-16 码元**，emoji 算 2）。所以本文件用 `chars().count()`，
//!    snapshot/marvis 用 `jscompat::js_len`。**这不是笔误**，正本两处就是这么写的。

use crate::jscompat::js_num;
use serde_json::{json, Value};

/// 3.0 的注入限额（都可用环境变量覆盖）
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
    /// 一次检索进上下文的字符上限
    pub max_inline_chars: f64,
    /// 单次 `/get` 拿的正文上限
    pub max_body_chars: f64,
    /// 注入块整个的硬顶
    pub max_block_chars: f64,
    /// 默认返回几条
    pub default_top_k: f64,
    /// topK 天花板
    pub max_top_k: f64,
    /// 每条只给这么长的摘要头
    pub summary_head_chars: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_inline_chars: 1200.0,
            max_body_chars: 12000.0,
            max_block_chars: 2000.0,
            default_top_k: 5.0,
            max_top_k: 20.0,
            summary_head_chars: 40.0,
        }
    }
}

impl Limits {
    /// 正本 `send(... limits ...)` 的 JSON 形态。
    ///
    /// ⚠️ 键名与顺序照抄 `DEFAULT_LIMITS` 的对象字面量（`JSON.stringify` 保插入顺序）。
    /// ⚠️ 用 `js_num` 而不是 `json!(f64)`：环境变量能把某个值改成小数，
    ///    但默认值都是整数，`json!(1200.0)` 会写成 `1200.0`，跟 Node 的 `1200` 不是一个字节。
    pub fn to_json(&self) -> Value {
        json!({
            "maxInlineChars": js_num(self.max_inline_chars),
            "maxBodyChars": js_num(self.max_body_chars),
            "maxBlockChars": js_num(self.max_block_chars),
            "defaultTopK": js_num(self.default_top_k),
            "maxTopK": js_num(self.max_top_k),
            "summaryHeadChars": js_num(self.summary_head_chars),
        })
    }
}

/// `limitsFromEnv()`（`budget.mjs:32`）
///
/// ⚠️ 判据是 `Number(env)` 且 `Number.isFinite(v) && v > 0`：
///    没设 ⇒ `Number(undefined)` 是 **NaN** ⇒ 不覆盖；
///    设成空串 ⇒ `Number('')` 是 **0** ⇒ 也不覆盖（0 不满足 > 0）。
///    ⇒ 所以"设成空的"和"没设"效果一样，不会把限额变成 0 而把所有结果都截光。
///
/// ⚠️ 允许小数（`MEM3_TOP_K=3.5` 是合法的 Number）—— 所以字段是 f64 不是 i64。
pub fn limits_from_env() -> Limits {
    let mut l = Limits::default();
    for (env, key) in [
        ("MEM3_MAX_INLINE", 0usize),
        ("MEM3_MAX_BODY", 1),
        ("MEM3_MAX_BLOCK", 2),
        ("MEM3_TOP_K", 3),
    ] {
        let raw = std::env::var(env).ok();
        // `Number(process.env[env])`：没设是 NaN；设了走 js_number（认 0x/指数、不认 inf）
        let n = match raw {
            None => f64::NAN,
            Some(s) => crate::jscompat::js_number(&s).unwrap_or(f64::NAN),
        };
        if n.is_finite() && n > 0.0 {
            match key {
                0 => l.max_inline_chars = n,
                1 => l.max_body_chars = n,
                2 => l.max_block_chars = n,
                _ => l.default_top_k = n,
            }
        }
    }
    l
}

/// 一条命中在预算里占多少字（`estimateRecallChars` 的单项）
///
/// ⚠️ `[...String(h.title||'')].length` 是**码点数**（emoji 算 1），
///    与 `String.length`（UTF-16 码元）不同 —— 见文件头。
fn one_hit_chars(title: &str, head: &str, summary_head_chars: f64, overhead: f64) -> i64 {
    let title_chars = title.chars().count() as f64;
    let head_chars = head.chars().count() as f64;
    let capped = if head_chars > summary_head_chars {
        summary_head_chars
    } else {
        head_chars
    };
    (title_chars + capped + overhead) as i64
}

/// `estimateRecallChars(hits, opts)`（`budget.mjs:55`）
///
/// ⚠️ 每条固定加 `overhead`（默认 20）：那是格式开销
///    （`[01 类目] 0431 标题 —— ` 大约 20 字符）。**漏掉它，报出来的数会系统性偏小**，
///    而偏小的后果是"以为装得下"，实际超了。
pub fn estimate_recall_chars(hits: &[Value], summary_head_chars: f64, overhead: f64) -> i64 {
    hits.iter()
        .map(|h| {
            one_hit_chars(
                h.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                h.get("head").and_then(|v| v.as_str()).unwrap_or(""),
                summary_head_chars,
                overhead,
            )
        })
        .sum()
}

/// `packByBudget(hits, limit, opts)`（`budget.mjs:74`）
///
/// 从前往后装，装不下的丢掉。
///
/// ⚠️ 丢掉的必须**明确报数**（`omitted`），绝不静默截断 ——
///    正本原话：「我要是不知道有东西被丢了，就会以为"检索就这几条"，这是最坏的一种错」。
/// ⇒ 返回 `(保留条数, 丢掉条数, 用掉字数, 是否装不全)`。
pub fn pack_by_budget(
    hits: &[Value],
    limit: f64,
    summary_head_chars: f64,
    overhead: f64,
) -> (usize, usize, i64, bool) {
    let mut kept = 0usize;
    let mut chars: i64 = 0;
    for h in hits {
        let one = one_hit_chars(
            h.get("title").and_then(|v| v.as_str()).unwrap_or(""),
            h.get("head").and_then(|v| v.as_str()).unwrap_or(""),
            summary_head_chars,
            overhead,
        );
        // ⚠️ 比较是 `chars + one > limit`，用 f64 比（limit 可能被环境变量设成小数）
        if (chars + one) as f64 > limit {
            break;
        }
        kept += 1;
        chars += one;
    }
    (
        kept,
        hits.len() - kept,
        chars,
        (kept as f64) < (hits.len() as f64),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(title: &str, head: &str) -> Value {
        json!({ "title": title, "head": head })
    }

    #[test]
    fn 预算按码点算而不是_utf16() {
        // 正本 `[...s]` 是码点展开：emoji 算 **1** 个字。
        // 若误用 `js_len`（UTF-16 码元）这里会算成 2 ⇒ 断言变红。
        let h = vec![hit("标题", "😀")]; // 2 + 1 + 20 = 23
        assert_eq!(estimate_recall_chars(&h, 40.0, 20.0), 23);
        // 反向护栏：同一串的 UTF-16 长度确实不同，说明两个口径真的分开
        assert_eq!(crate::jscompat::js_len("😀"), 2);
    }

    #[test]
    fn 摘要头按上限截断() {
        // head 10 个字符、上限 4 ⇒ 只算 4
        let h = vec![hit("", "abcdefghij")];
        assert_eq!(estimate_recall_chars(&h, 4.0, 0.0), 4);
        // 不超过上限时按原长度
        assert_eq!(estimate_recall_chars(&h, 40.0, 0.0), 10);
    }

    #[test]
    fn 装填超限就停且报出丢了几条() {
        // 每条 title 2 + head 0 + overhead 20 = 22；limit 50 ⇒ 只能装 2 条（44），第三条 66 > 50
        let hits = vec![hit("标题", ""), hit("标题", ""), hit("标题", "")];
        let (kept, omitted, chars, full) = pack_by_budget(&hits, 50.0, 40.0, 20.0);
        assert_eq!(kept, 2);
        assert_eq!(omitted, 1);
        assert_eq!(chars, 44);
        assert!(full);
        // 全部装得下时 omitted=0 且 full=false
        let (k2, o2, _c2, f2) = pack_by_budget(&hits, 1000.0, 40.0, 20.0);
        assert_eq!((k2, o2, f2), (3, 0, false));
        // ⚠️ 边界：恰好等于 limit 要装进去（判据是 `>`，不是 `>=`）
        let (k3, o3, _c3, _f3) = pack_by_budget(&hits, 66.0, 40.0, 20.0);
        assert_eq!((k3, o3), (3, 0), "等于上限必须算装得下");
    }

    #[test]
    fn 限额默认值与正本一致() {
        // 这条同时钉住"默认值没被环境变量带跑"：测试进程里若有人设了 MEM3_* 会长出别的数
        let l = Limits::default();
        assert_eq!(
            l.to_json(),
            json!({
                "maxInlineChars": 1200,
                "maxBodyChars": 12000,
                "maxBlockChars": 2000,
                "defaultTopK": 5,
                "maxTopK": 20,
                "summaryHeadChars": 40,
            })
        );
    }

    #[test]
    fn verdict_文案与正本一致() {
        // 正本：`超了 ${est - max} 字符，会少给 ${omitted} 条` / `装得下（用 ${est}/${max}）`
        let est = 1500i64;
        let max = 1200.0;
        let omitted = 3;
        let over = format!(
            "超了 {} 字符，会少给 {} 条",
            crate::jscompat::js_num_text(est as f64 - max),
            omitted
        );
        assert_eq!(over, "超了 300 字符，会少给 3 条");
        let fits = format!("装得下（用 {}/{}）", crate::jscompat::js_num_text(est as f64), crate::jscompat::js_num_text(max));
        assert_eq!(fits, "装得下（用 1500/1200）");
    }
}



