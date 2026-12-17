//! 玩家发言的本地地址解析（联调优化 2026-12-17）。
//!
//! 规则只做**本地确定性文本判断**，不调用额外模型：
//! - 分句后逐句找成员称呼（含昵称、并列名字）与群体词（你们仨/你们三个/你们/大家/全体…）；
//! - 过滤转述（「他说：」「转告我」类）、数量词（「三个猫猫」）、否定/排除（「不要猫猫」「除了猫猫」）、
//!   自我纠正（「不是猫猫，是大肥鱼」）；
//! - 明确点名/群呼优先于视线；未点名才用稳定注视对象与近期对话对象，再不明确由最近空闲角色先答；
//! - 区别「全员执行」与「只要一人回答」：群体词 + 祈使动作词 → 全员；群体词 + 谁/哪个/一个/有人 或
//!   普通问句 → 只要一人；
//! - 语音遵守听觉距离：最终 targets 只在 `heard`（5 米内可听清）名单里的角色。
//!
//! 输出给 `utterance::deliver_utterance` 决定唤醒谁；不在名单里的可听者只记旁听历史。

/// 成员称呼表（角色 ID → 可用称呼，大小写不敏感对 ASCII）。可继续往这里补昵称。
///
/// ⚠️ 静态兜底边界（2026-12-18 UC-L1 评估结论，保留硬编码、不接 address.json）：
///   · 没有任何 `address.json` 或同类称呼配置文件/接口存在（全仓 grep 过）；
///   · 这里的称呼是解析器的**内置词表**（和下面的 GROUP_WORDS / ACTION_VERBS 同性质），
///     不是运行期配置：改它要重新编译；`member_for_alias` 的返回类型是 `&'static str`；
///   · 与它可能漂移的只有 `members.json`（那是 agentId → Unity 模型名的映射，回答不了
///     「玩家叫人时怎么称呼」），两者语义不同，不需要对齐；
///   · 真要运行期可配，应新建独立配置（而非复用 members.json），并处理「最长优先、不重叠」
///     的排序缓存失效问题 —— 那超出本轮审查范围，留作后续需求时再设计。
pub const ALIASES: &[(&str, &[&str])] = &[
    ("fish", &["fish", "大肥鱼", "肥鱼", "大肥"]),
    ("codex", &["codex", "gpt", "chatgpt", "chat gpt", "gpt4", "gpt-4"]),
    ("antigravity", &["antigravity", "猫猫", "小猫猫"]),
];

/// 群体词（按长度降序匹配，避免「你们」先吃掉「你们仨」）。
pub const GROUP_WORDS: &[&str] = &[
    "你们三个都",
    "你们仨都",
    "你们三个",
    "你们仨",
    "你们两个",
    "你们俩",
    "你们几个",
    "你们这些",
    "你们",
    "大家伙",
    "大家",
    "全体",
    "所有人",
    "每一位",
    "各位",
];

/// 只要一人回答的提示词。
const ONE_ONLY_HINTS: &[&str] = &["谁来", "哪个来", "哪一个", "哪位", "谁回", "谁答", "一个人", "一个人来", "一人", "随便一个", "其中一个", "只要一个", "随便哪位", "有人来"];

/// 祈使动作词（群体词出现时用来判定「全员执行」）。
const ACTION_VERBS: &[&str] = &[
    "坐", "站", "走", "过来", "过去", "回去", "回来", "挥手", "挥一挥", "做动作", "做一下", "做个", "做个动作", "跳", "蹲",
    "转个", "转身", "看向", "看这", "跟上", "跟着", "去找", "去坐", "拿", "举", "拍", "唱", "打招呼", "起立", "起身", "跑",
    "停", "集合", "排队", "围", "靠", "来一", "来拍", "比个", "比耶", "竖", "握拳", "张开", "伸", "点头", "摇头", "背对", "面向",
    "面朝", "向左", "向右", "往前", "往后退", "出发", "散步", "晃", "摇", "蹲下", "站起来", "请坐", "坐下", "一起来", "都来", "都过来", "都过去", "一起过来", "一起过去", "一起走", "跟来", "跟上",
];

const NEG_BEFORE: &[&str] = &["不要", "别让", "别叫", "别喊", "除了", "除去", "不是", "并非", "不用", "不需要", "别给", "别去叫", "排除", "不叫", "别碰", "别理"];
const NEG_AFTER: &[&str] = &["别", "不要", "不用", "不需要", "不必", "闭嘴", "别来", "别过去", "别动", "不去", "停了"];

/// 解析结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// 最终要唤醒的角色（已按 `heard` 过滤）。
    pub targets: Vec<String>,
    /// 人话原因（进上帝视角/调试）。
    pub reason: String,
    /// 是否明确群呼。
    pub group: bool,
    /// 群呼是否全员执行（false = 只要一人回答）。
    pub all_execute: bool,
    /// 被明确排除/忽略的名字或数量词。
    pub ignored: Vec<String>,
}

/// 解析一段玩家发言，返回要唤醒谁。
///
/// - `text`：转写后的玩家发言；
/// - `present`：场景在场角色名单（解析“你们仨/大家”用）；
/// - `heard`：5 米内可听清的角色（最终 targets 只能在其内）；
/// - `gaze`：玩家头显/飞行相机稳定命中的可见角色（可空）；
/// - `recent`：近期对话对象（可空，已由调用方判过期）；
/// - `idle_order`：未点名时的兜底顺序（最近空闲先答；可空则按 `heard` 原顺序）。
pub fn resolve_targets(
    text: &str,
    present: &[String],
    heard: &[String],
    gaze: Option<&str>,
    recent: Option<&str>,
    idle_order: &[String],
) -> Decision {
    let clauses = split_clauses(text);
    let mut included: Vec<String> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    let mut ignored_note: Vec<String> = Vec::new();
    let mut group_seen = false;
    let mut action_seen = false;
    let mut one_only = false;
    let mut corrected_pairs: Vec<(usize, usize)> = Vec::new();

    // 先找「不是 X，是 Y」/「X 不对，是 Y」纠正：排除前者、只取后者。
    for i in 0..clauses.len() {
        let c = clauses[i];
        if c.starts_with("不是") || c.starts_with("并非") {
            excluded.extend(mentioned_members(c));
            ignored_note.push(format!("纠正排除：{}", c));
            // 下一分句若以「是」开头，视为纠正后的对象（正常匹配即可）。
            corrected_pairs.push((i, i.saturating_sub(1)));
        }
    }

    for (idx, clause) in clauses.iter().enumerate() {
        let c = clause.trim();
        if c.is_empty() {
            continue;
        }
        // 转述句：他说：/她说/说「/说“/转告我他说… → 不作为对 AI 的称呼。
        if is_reported(c) {
            ignored_note.push(format!("转述忽略：{c}"));
            continue;
        }
        // 群呼词
        let contains_group = GROUP_WORDS.iter().any(|w| c.contains(w))
            // 「除了猫猫都过来」「除猫猫以外全体」：排除式群呼
            || ((c.contains("除了") || c.contains("除去") || c.contains("除外") || c.contains("以外"))
                && (c.contains("都") || c.contains("其他") || c.contains("其余") || c.contains("全体") || c.contains("大家")));
        if contains_group {
            group_seen = true;
        }
        if ONE_ONLY_HINTS.iter().any(|w| c.contains(w)) {
            one_only = true;
        }
        if ACTION_VERBS.iter().any(|v| c.contains(v)) {
            action_seen = true;
        }
        // 数量词：三个猫猫 / 两只猫… → 不当作点名。
        let mentions = mentions_with_context(c);
        for m in mentions {
            match m.kind {
                MentionKind::Quantity => {
                    ignored_note.push(format!("数量词忽略：{}", m.alias));
                }
                MentionKind::Excluded => excluded.push(m.id.clone()),
                MentionKind::Included => {
                    // 纠正句「不是 X」已在上面排除；「是大肥鱼」正常包含。
                    let _ = idx;
                    if !included.contains(&m.id) {
                        included.push(m.id.clone());
                    }
                }
            }
        }
    }

    // 纠正：把排除里但同时在 included 的往前覆盖（「不是猫猫，是大肥鱼」→ 排除猫猫，留大肥鱼）。
    // included 里若仅有被「不是」直接修饰的名字而没有别的包含项，则清除它。
    let heard_set: Vec<String> = heard.to_vec();
    let in_heard = |id: &str| heard_set.iter().any(|h| h == id);

    if !included.is_empty() {
        let targets: Vec<String> = included
            .iter()
            .filter(|id| !excluded.contains(id) && in_heard(id))
            .cloned()
            .collect();
        if !targets.is_empty() {
            return Decision {
                targets,
                reason: format!("明确点名：{}", included.join("、")),
                group: false,
                all_execute: false,
                ignored: ignored_note,
            };
        }
        // 被点名者都不可听（>5m / 不在场）：语音遵守听觉距离 ⇒ 不唤醒。
        return Decision {
            targets: Vec::new(),
            reason: format!("点名对象不在 5 米听觉范围内：{}", included.join("、")),
            group: false,
            all_execute: false,
            ignored: ignored_note,
        };
    }

    if group_seen {
        // 在场名单（去掉被排除的），再按听觉范围过滤。
        let all_present: Vec<String> = present
            .iter()
            .filter(|id| !excluded.contains(id))
            .cloned()
            .collect();
        let audible: Vec<String> = all_present.iter().filter(|id| in_heard(id)).cloned().collect();
        if audible.is_empty() {
            return Decision {
                targets: Vec::new(),
                reason: "群呼但没有可听清的在场角色".into(),
                group: true,
                all_execute: false,
                ignored: ignored_note,
            };
        }
        if one_only {
            let pick = pick_one(&audible, gaze, recent, idle_order);
            return Decision {
                targets: pick.into_iter().collect(),
                reason: "群呼但要一人回答".into(),
                group: true,
                all_execute: false,
                ignored: ignored_note,
            };
        }
        if action_seen {
            return Decision {
                targets: audible,
                reason: "群呼+动作指令：全员执行".into(),
                group: true,
                all_execute: true,
                ignored: ignored_note,
            };
        }
        // 没有动作词的普通群呼问句：只要一人回答。
        let pick = pick_one(&audible, gaze, recent, idle_order);
        return Decision {
            targets: pick.into_iter().collect(),
            reason: "群呼普通问句：一人先答".into(),
            group: true,
            all_execute: false,
            ignored: ignored_note,
        };
    }

    // 未点名：视线 → 近期对话 → 最近空闲。
    if let Some(g) = gaze {
        if in_heard(g) && !excluded.iter().any(|x| x == g) {
            return Decision {
                targets: vec![g.to_string()],
                reason: "未点名：给稳定注视对象".into(),
                group: false,
                all_execute: false,
                ignored: ignored_note,
            };
        }
    }
    if let Some(r) = recent {
        if in_heard(r) && !excluded.iter().any(|x| x == r) {
            return Decision {
                targets: vec![r.to_string()],
                reason: "未点名：沿用近期对话对象".into(),
                group: false,
                all_execute: false,
                ignored: ignored_note,
            };
        }
    }
    if let Some(p) = pick_one(&heard_set, gaze, recent, idle_order) {
        return Decision {
            targets: vec![p],
            reason: "未点名：最近空闲角色先答".into(),
            group: false,
            all_execute: false,
            ignored: ignored_note,
        };
    }
    Decision {
        targets: Vec::new(),
        reason: "没有可唤醒对象".into(),
        group: false,
        all_execute: false,
        ignored: ignored_note,
    }
}

fn pick_one(audible: &[String], gaze: Option<&str>, recent: Option<&str>, idle_order: &[String]) -> Option<String> {
    if let Some(g) = gaze {
        if audible.iter().any(|x| x == g) {
            return Some(g.to_string());
        }
    }
    if let Some(r) = recent {
        if audible.iter().any(|x| x == r) {
            return Some(r.to_string());
        }
    }
    for id in idle_order {
        if audible.iter().any(|x| x == id) {
            return Some(id.clone());
        }
    }
    audible.first().cloned()
}

fn split_clauses(text: &str) -> Vec<&str> {
    text.split(|c: char| matches!(c, '，' | ',' | '。' | '！' | '!' | '？' | '?' | '；' | ';' | '\n'))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect()
}

fn is_reported(c: &str) -> bool {
    let t = c.trim_start_matches(|ch: char| ch == ' ' || ch == '“' || ch == '「');
    // 「他说：」「她说:」「它说」+冒号/引号 → 转述
    for p in ["他说", "她说", "它说", "他们说", "她们说", "刚说", "刚才说", "之前说"] {
        if t.starts_with(p) || c.contains(&format!("{p}：")) || c.contains(&format!("{p}:")) || c.contains(&format!("{p}「")) || c.contains(&format!("{p}“")) {
            return true;
        }
    }
    // 「说：」「说:」「说「」「说“」 → 引语转述
    if c.contains("说：") || c.contains("说:") || c.contains("说「") || c.contains("说“") || c.contains("说\"") {
        return true;
    }
    false
}

struct Mention {
    id: String,
    alias: String,
    kind: MentionKind,
}

enum MentionKind {
    Included,
    Excluded,
    Quantity,
}

fn mentioned_members(c: &str) -> Vec<String> {
    mentions_with_context(c)
        .into_iter()
        .filter(|m| !matches!(m.kind, MentionKind::Quantity))
        .map(|m| m.id)
        .collect()
}

fn id_for_alias(alias: &str) -> Option<&'static str> {
    for (id, names) in ALIASES {
        if names.iter().any(|n| n.eq_ignore_ascii_case(alias)) || names.iter().any(|n| n.to_lowercase() == alias.to_lowercase()) {
            return Some(id);
        }
    }
    None
}

/// 找出一句里所有成员称呼，带上下文判断包含/排除/数量词。
fn mentions_with_context(c: &str) -> Vec<Mention> {
    let chars: Vec<char> = c.chars().collect();
    let lower: Vec<char> = c.to_lowercase().chars().collect();
    let mut hits: Vec<(usize, usize, String, String)> = Vec::new(); // (start char idx, len, id, alias)
    let mut occupied = vec![false; chars.len()];

    // 收集所有称呼命中，最长优先、不重叠。
    let mut all_aliases: Vec<(String, &'static str)> = Vec::new();
    for (id, names) in ALIASES {
        for n in names.iter() {
            all_aliases.push((n.to_string(), *id));
        }
    }
    all_aliases.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));

    for (alias, id) in &all_aliases {
        let al: Vec<char> = alias.to_lowercase().chars().collect();
        if al.is_empty() || al.len() > lower.len() {
            continue;
        }
        for start in 0..=(lower.len() - al.len()) {
            if lower[start..start + al.len()] == al[..] {
                // ASCII 别名要求词边界（避免 gpt 命中其他英文单词片段；left/right 是中文不影响）
                if alias.is_ascii() && alias.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-' || ch == ' ') {
                    let before = if start == 0 { ' ' } else { lower[start - 1] };
                    let after = if start + al.len() >= lower.len() { ' ' } else { lower[start + al.len()] };
                    let word = |ch: char| ch.is_ascii_alphanumeric();
                    if word(before) || word(after) {
                        continue;
                    }
                }
                if occupied[start..start + al.len()].iter().any(|x| *x) {
                    continue;
                }
                for o in &mut occupied[start..start + al.len()] {
                    *o = true;
                }
                hits.push((start, al.len(), id.to_string(), alias.clone()));
            }
        }
    }
    hits.sort_by_key(|h| h.0);

    // 未被否定但后面紧跟「刚说/说」的名字，本引擎把它当转述主语（见 mentions_with_context）。
    let mut out = Vec::new();
    let mut hits = hits;
    // 「猫猫刚说她不来了」：名字后紧跟（刚/刚才/又/还/一直/都）+说 → 名字是转述主语，不是被叫的人。
    // 区分「猫猫你说说看」：名字后是「你」不是「说」。
    if hits.len() == 1 {
        let (start, len, _id, _alias) = &hits[0];
        let after: String = chars[start + len..].iter().collect();
        let aft = after.trim_start();
        let mut reported = false;
        for lead in ["", "刚", "刚才", "又", "还", "一直", "都", "也"] {
            if let Some(rest) = aft.strip_prefix(lead) {
                if lead.is_empty() {
                    if rest.starts_with("说") && !rest.starts_with("说说") {
                        reported = true;
                    }
                } else if rest.starts_with("说") {
                    reported = true;
                }
            }
        }
        if reported {
            return Vec::new();
        }
    }
    for (start, len, id, alias) in hits.drain(..) {
        let before: String = chars[..start].iter().collect();
        let after: String = chars[start + len..].iter().collect();
        let before_trim = before.trim_end();
        let after_trim = after.trim_start();
        // 数量词：前面紧邻 数词+量词
        let quantity = preceded_by_quantity(before_trim);
        let neg_before = NEG_BEFORE.iter().any(|n| before_trim.ends_with(n));
        let neg_after = NEG_AFTER.iter().any(|n| after_trim.starts_with(n));
        // 「是我/是X」纠正的肯定，不算否定
        let kind = if quantity {
            MentionKind::Quantity
        } else if neg_before && !(before_trim.ends_with("不是") && after_trim.starts_with("，是")) {
            // 注意「不是猫猫，是大肥鱼」里猫猫是被排除的；上面条件只对后接“，是”的做保留会错，这里一律排除、
            // 由 included 的其他称呼决定结果。
            MentionKind::Excluded
        } else if neg_after {
            MentionKind::Excluded
        } else {
            MentionKind::Included
        };
        out.push(Mention { id, alias, kind });
    }
    // 去重：同一成员同一类只留第一次
    let mut seen = Vec::new();
    out.retain(|m| {
        let key = format!("{}|{:?}", m.id, match m.kind { MentionKind::Included => 0, MentionKind::Excluded => 1, MentionKind::Quantity => 2 });
        if seen.contains(&key) {
            false
        } else {
            seen.push(key);
            true
        }
    });
    out
}

fn preceded_by_quantity(before_trim: &str) -> bool {
    // 取末尾 1~3 个汉字看是不是 数词+量词（如 三个、两只、四位、10个）
    let tail: String = before_trim.chars().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect();
    let nums = ["一", "二", "两", "三", "四", "五", "六", "七", "八", "九", "十", "半", "几", "0", "1", "2", "3", "4", "5", "6", "7", "8", "9"];
    let measures = ["个", "只", "位", "名", "条", "张", "头", "群", "帮"];
    for m in measures {
        if tail.ends_with(m) {
            let head = &tail[..tail.len() - m.len()];
            if head.chars().last().is_some_and(|ch| nums.contains(&ch.to_string().as_str())) {
                return true;
            }
        }
    }
    false
}

/// 供测试与状态回显：某文本是否直接点了某个成员的名字（不处理否定/转述，仅调试用）。
pub fn plain_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for c in split_clauses(text) {
        if is_reported(c) {
            continue;
        }
        for m in mentions_with_context(c) {
            if matches!(m.kind, MentionKind::Included) && !out.contains(&m.id) {
                out.push(m.id);
            }
        }
    }
    out
}

/// 把别名映射回角色 id（工具/测试用）。
pub fn member_for_alias(alias: &str) -> Option<&'static str> {
    id_for_alias(alias)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn explicit_name_only_wakes_that_member() {
        let d = resolve_targets("猫猫你过来帮我看看", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, None, &[]);
        assert_eq!(d.targets, v(&["antigravity"]));
    }

    #[test]
    fn parallel_names_wake_both() {
        let d = resolve_targets("猫猫和大肥鱼一起过来", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, None, &[]);
        assert!(d.targets.contains(&"antigravity".to_string()));
        assert!(d.targets.contains(&"fish".to_string()));
        assert!(!d.targets.contains(&"codex".to_string()));
    }

    #[test]
    fn group_action_wakes_all_three() {
        let d = resolve_targets("你们仨找个地方坐看一下动作", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, None, &[]);
        assert_eq!(d.targets.len(), 3);
        assert!(d.group && d.all_execute);
    }

    #[test]
    fn group_question_asks_one_answer() {
        let d = resolve_targets("大家今天觉得怎么样", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, Some("codex"), &[]);
        assert_eq!(d.targets, v(&["codex"]));
        assert!(!d.all_execute);
    }

    #[test]
    fn group_one_only_hint_picks_one() {
        let d = resolve_targets("你们三个谁来说一句", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, None, &v(&["fish"]));
        assert_eq!(d.targets, v(&["fish"]));
    }

    #[test]
    fn negation_and_correction_exclude() {
        let d = resolve_targets("不要猫猫，大肥鱼你去", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, None, &[]);
        assert_eq!(d.targets, v(&["fish"]));
        let d2 = resolve_targets("不是猫猫，是大肥鱼", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, None, &[]);
        assert_eq!(d2.targets, v(&["fish"]));
    }

    #[test]
    fn reported_speech_is_ignored() {
        let d = resolve_targets("他说：猫猫快过来。大肥鱼你听听", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, None, &[]);
        assert_eq!(d.targets, v(&["fish"]));
    }

    #[test]
    fn unheard_named_member_is_not_woken() {
        let d = resolve_targets("猫猫你过来", &v(&["fish", "antigravity"]), &v(&["fish"]), None, None, &[]);
        assert!(d.targets.is_empty());
    }

    #[test]
    fn unnamed_prefers_gaze_then_recent_then_idle() {
        let present = v(&["fish", "codex", "antigravity"]);
        let heard = present.clone();
        let d = resolve_targets("这朵花真好看", &present, &heard, Some("antigravity"), Some("codex"), &v(&["fish"]));
        assert_eq!(d.targets, v(&["antigravity"]));
        let d2 = resolve_targets("这朵花真好看", &present, &heard, None, Some("codex"), &v(&["fish"]));
        assert_eq!(d2.targets, v(&["codex"]));
        let d3 = resolve_targets("这朵花真好看", &present, &heard, None, None, &v(&["fish"]));
        assert_eq!(d3.targets, v(&["fish"]));
    }

    /// 本地文本回放：核对一组典型玩家发言的预期接收者（实施版方案要求）。
    /// 不真的唤醒三人——纯规则回放。
    #[test]
    fn text_replay_expected_receivers() {
        let all = v(&["fish", "codex", "antigravity"]);
        let cases: Vec<(&str, Vec<String>)> = vec![
            ("猫猫你在干嘛", v(&["antigravity"])),
            ("大肥鱼你过来", v(&["fish"])),
            ("codex 和 猫猫 一起看看这个", v(&["codex", "antigravity"])),
            ("你们仨找个地方坐看一下动作", v(&["fish", "codex", "antigravity"])),
            ("大家一起来", v(&["fish", "codex", "antigravity"])),
            ("全体起立", v(&["fish", "codex", "antigravity"])),
            ("大家今天觉得怎么样", v(&["fish"])), // 群呼普通问句：最近空闲一人先答（idle_order 为空时取 heard 第一个 fish）
            ("不要猫猫，大肥鱼你去", v(&["fish"])),
            ("不是猫猫，是大肥鱼", v(&["fish"])),
            ("除了猫猫都过来", v(&["fish", "codex"])),
            ("他说：猫猫快过来。大肥鱼你听听", v(&["fish"])),
            ("猫猫和大肥鱼一起过来", v(&["antigravity", "fish"])),
        ];
        for (text, expect) in cases {
            let d = resolve_targets(text, &all, &all, None, None, &[]);
            let mut got = d.targets.clone();
            got.sort();
            let mut exp = expect.clone();
            exp.sort();
            assert_eq!(got, exp, "回放「{text}」期望 {expect:?} 实际 {:?}（原因：{}）", d.targets, d.reason);
        }
    }

    /// 数量词不作为点名：「三个猫猫」不是叫猫猫。
    #[test]
    fn quantity_words_are_not_names() {
        let d = resolve_targets("这里有三个猫猫雕像", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), Some("antigravity"), None, &[]);
        // 没有点名 → 走未点名：给稳定注视对象 antigravity（不是被「三个猫猫」点名）
        assert_eq!(d.targets, v(&["antigravity"]));
        assert!(!d.reason.contains("明确点名"), "不应判成点名：{}", d.reason);
    }

    /// 转述主语不作为称呼：「猫猫刚说她不来了」→ 不是叫猫猫。
    #[test]
    fn reported_subject_is_not_addressed() {
        let d = resolve_targets("猫猫刚说她不来了", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, Some("codex"), &[]);
        assert_eq!(d.targets, v(&["codex"]), "应走未点名→近期对象，而非点名猫猫：{}", d.reason);
        assert!(!d.reason.contains("明确点名"));
        // 反例：「猫猫你说说看」→ 是真点名
        let d2 = resolve_targets("猫猫你说说看", &v(&["fish", "codex", "antigravity"]), &v(&["fish", "codex", "antigravity"]), None, None, &[]);
        assert_eq!(d2.targets, v(&["antigravity"]));
        assert!(d2.reason.contains("明确点名"), "{}", d2.reason);
    }
}
