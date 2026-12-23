//! 玩家发言的本地地址解析（2026-12-18：动态复用 UC 成员卡正式名 + 快/慢分流）。
//!
//! 规则层做**本地确定性文本判断**（0 ms）：
//! - 动态读取 UC 成员卡正式名（`MemberCard { id, display_name }`，空则回退 `id`），不再硬编码简称/别名表；
//! - 过滤转述（「他说：」「转告我」类）、数量词（「三个猫猫」）、否定/排除（「不要猫猫」「除了猫猫」）、
//!   自我纠正（「不是猫猫，是大肥鱼」）；
//! 仅明确点名唤醒，未点名不选人。
//! - 语音遵守听觉距离：最终 targets 只在 `heard`（5 米内可听清）名单里的角色；
//! - 提供 `needs_llm_disambiguation` 判定是否交由 `speech_input` 常驻 MiniRBT v12 受话人模型做慢路径消歧。
//!
//! 输出给 `utterance::deliver_utterance` 决定唤醒谁；不在名单里的可听者只记旁听历史。

/// 动态成员卡信息（来自 UC ControlStore 的 `AgentRecord.nick`；空则回退 `id`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberCard {
    pub id: String,
    pub display_name: String,
    /// v12 模块 B：可选多称呼（aliases）。
    pub aliases: Vec<String>,
}

impl MemberCard {
    pub fn new(id: impl Into<String>, display_name: impl Into<String>) -> Self {
        let id = id.into();
        let nick = display_name.into();
        let display_name = if nick.trim().is_empty() {
            id.clone()
        } else {
            nick.trim().to_string()
        };
        Self { id, display_name, aliases: Vec::new() }
    }

    pub fn with_aliases(mut self, aliases: Vec<String>) -> Self {
        self.aliases = aliases;
        self
    }
}

/// 由成员卡与在场/可听名单构造动态称呼对 `(alias, id)`，按字符长度降序排列（最长优先、不重叠）。
fn build_alias_pairs(
    members: &[MemberCard],
    present: &[String],
    heard: &[String],
) -> Vec<(String, String)> {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut push_unique = |alias: &str, id: &str| {
        let a = alias.trim();
        if a.is_empty() {
            return;
        }
        if !pairs
            .iter()
            .any(|(pa, pid)| pid == id && pa.eq_ignore_ascii_case(a))
        {
            pairs.push((a.to_string(), id.to_string()));
        }
    };
    for m in members {
        push_unique(&m.display_name, &m.id);
        push_unique(&m.id, &m.id);
        for a in &m.aliases {
            push_unique(a, &m.id);
        }
    }
    for id in present.iter().chain(heard.iter()) {
        push_unique(id, id);
    }
    pairs.sort_by(|a, b| {
        b.0.chars()
            .count()
            .cmp(&a.0.chars().count())
            .then_with(|| a.0.cmp(&b.0))
    });
    pairs
}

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
    /// 2026-12-23 审查 M1：是否由「显式点名（含多人 / 点名对象不可听）」得出。
    /// 供逻辑分支判断，不依赖中文 reason 文案（改文案不会静默改变行为）。
    pub explicit_named: bool,
    /// 2026-12-23 审查 M1：命中哪一级路由（结构化，便于分支/调试）。
    pub route: RouteSource,
}

/// 2026-12-23 审查 M1：路由来源标记（替代对中文 reason 的前缀/子串判断）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouteSource {
    /// 显式点名，且目标在 5m 听觉范围内。
    ExplicitNamed,
    /// 显式点名，但点名对象不在 5m 听觉范围内（targets 为空）。
    ExplicitNamedUnheard,
    /// 开口前稳定注视（gaze）。
    Gaze,
    /// 5m 内 60s 近期对话延续。
    Recent,
    /// 5m 内随机一人。
    RandomHeard,
    /// 没有可唤醒对象。
    None,
    /// 回退：全场可听者都唤醒（旧行为）。
    FallbackAllHeard,
    /// 由受话人 MiniRBT 模型覆盖。
    Model,
}

/// 兼容入口：仅以 `present`/`heard` 中的角色 ID 作为成员卡调用 [`resolve_targets_with_members`]。
pub fn resolve_targets(
    text: &str,
    present: &[String],
    heard: &[String],
    gaze: Option<&str>,
    recent: Option<&str>,
    idle_order: &[String],
) -> Decision {
    let mut members: Vec<MemberCard> = Vec::new();
    for id in present.iter().chain(heard.iter()) {
        if !members.iter().any(|m| &m.id == id) {
            members.push(MemberCard::new(id, id));
        }
    }
    resolve_targets_with_members(text, &members, present, heard, gaze, recent, idle_order)
}

/// 主入口：结合动态 UC 成员卡正式名解析一段玩家发言，返回要唤醒谁。
///
/// 已定路由优先级（2026-12-22）：
/// 1. 显式点名（含多人）— 若点名了但全在 5m 外/被排除，则返回空，不误唤醒别人；
/// 2. 开口锁定明确注视（`gaze`，需在 `heard` 5m 内且未被排除）；
/// 3. 5m 内 60s 近期有效对话（`recent`，需在 `heard` 5m 内且未被排除）；
/// 4. 5m 内随机一人（从 `heard` 剔除被排除者后选 1 人）。
/// 群称（「你们」「大家」「全体」等）不强制全唤醒，无显式点名时照走 2→3→4。
pub fn resolve_targets_with_members(
    text: &str,
    members: &[MemberCard],
    present: &[String],
    heard: &[String],
    gaze: Option<&str>,
    recent: Option<&str>,
    idle_order: &[String],
) -> Decision {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64 ^ (d.subsec_nanos() as u64).rotate_left(17))
        .unwrap_or(0);
    resolve_targets_with_members_and_seed(text, members, present, heard, gaze, recent, idle_order, seed)
}

/// 可注入随机种子的确定性入口（供隔离回归矩阵精确验证 4 级路由）。
pub fn resolve_targets_with_members_and_seed(
    text: &str,
    members: &[MemberCard],
    present: &[String],
    heard: &[String],
    gaze: Option<&str>,
    recent: Option<&str>,
    _idle_order: &[String],
    random_seed: u64,
) -> Decision {
    let aliases = build_alias_pairs(members, present, heard);
    let clauses = split_clauses(text);
    let mut included: Vec<String> = Vec::new();
    let mut excluded: Vec<String> = Vec::new();
    let mut ignored_note: Vec<String> = Vec::new();
    let mut corrected_pairs: Vec<(usize, usize)> = Vec::new();

    // 先找「不是 X，是 Y」/「X 不对，是 Y」纠正：排除前者、只取后者。
    for i in 0..clauses.len() {
        let c = clauses[i];
        if c.starts_with("不是") || c.starts_with("并非") {
            excluded.extend(mentioned_members(c, &aliases));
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
        // 数量词：三个猫猫 / 两只猫… → 不当作点名。
        let mentions = mentions_with_context(c, &aliases);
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
                explicit_named: true,
                route: RouteSource::ExplicitNamed,
            };
        }
        // 被点名者都不可听（>5m / 不在场）：语音遵守听觉距离 ⇒ 不唤醒。
        return Decision {
            targets: Vec::new(),
            reason: format!("点名对象不在 5 米听觉范围内：{}", included.join("、")),
            group: false,
            all_execute: false,
            ignored: ignored_note,
            explicit_named: true,
            route: RouteSource::ExplicitNamedUnheard,
        };
    }

    // 2) 开口锁定明确注视（需在 5m 内可听清且未被排除）
    if let Some(g) = gaze.map(str::trim).filter(|s| !s.is_empty()) {
        if in_heard(g) && !excluded.iter().any(|x| x == g) {
            return Decision {
                targets: vec![g.to_string()],
                reason: format!("开口前稳定注视：{g}"),
                group: false,
                all_execute: false,
                ignored: ignored_note,
                explicit_named: false,
                route: RouteSource::Gaze,
            };
        }
    }

    // 3) 5m 内 60s 近期有效对话（由调用方按 RECENT_PARTNER_TTL_MS 过滤过期）
    if let Some(r) = recent.map(str::trim).filter(|s| !s.is_empty()) {
        if in_heard(r) && !excluded.iter().any(|x| x == r) {
            return Decision {
                targets: vec![r.to_string()],
                reason: format!("近期对话延续（60s 内）：{r}"),
                group: false,
                all_execute: false,
                ignored: ignored_note,
                explicit_named: false,
                route: RouteSource::Recent,
            };
        }
    }

    // 4) 5m 内随机一人（剔除被排除者后无偏选取 1 人；群称亦不强制全唤醒）
    let mut candidates: Vec<String> = heard_set
        .iter()
        .filter(|id| !excluded.contains(id))
        .cloned()
        .collect();
    candidates.sort();
    candidates.dedup();
    if !candidates.is_empty() {
        let idx = (random_seed as usize) % candidates.len();
        let chosen = candidates[idx].clone();
        return Decision {
            targets: vec![chosen.clone()],
            reason: format!("5 米内随机一人：{chosen}"),
            group: false,
            all_execute: false,
            ignored: ignored_note,
            explicit_named: false,
            route: RouteSource::RandomHeard,
        };
    }

    Decision {
        targets: Vec::new(),
        reason: "没有可唤醒对象".into(),
        group: false,
        all_execute: false,
        ignored: ignored_note,
        explicit_named: false,
        route: RouteSource::None,
    }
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

fn mentioned_members(c: &str, aliases: &[(String, String)]) -> Vec<String> {
    mentions_with_context(c, aliases)
        .into_iter()
        .filter(|m| !matches!(m.kind, MentionKind::Quantity))
        .map(|m| m.id)
        .collect()
}

/// 找出一句里所有成员称呼，带上下文判断包含/排除/数量词。
fn mentions_with_context(c: &str, all_aliases: &[(String, String)]) -> Vec<Mention> {
    let chars: Vec<char> = c.chars().collect();
    let lower: Vec<char> = c.to_lowercase().chars().collect();
    let mut hits: Vec<(usize, usize, String, String)> = Vec::new(); // (start char idx, len, id, alias)
    let mut occupied = vec![false; chars.len()];

    for (alias, id) in all_aliases {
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
        // 「不是猫猫，是大肥鱼」：上游 split_clauses 已按「，」切句，后分句的「是大肥鱼」会独立成为
        // Included；这里被否定的猫猫一律归 Excluded，最终目标由 included 的其他称呼决定。
        // 2026-12-21 审查 L7：去掉永远不会成立的 `!(... && after_trim.starts_with("，是"))` 死分支。
        let kind = if quantity {
            MentionKind::Quantity
        } else if neg_before {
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

/// 是否需要把本句送入 `speech_input` 常驻 MiniRBT v12 受话人模型做慢路径消歧。
///
/// 快路径（返回 `false`，0 ms 直出）：
/// - 可听成员 ≤ 1 人；
/// - 明确群呼（你们/大家/全体等）；
/// - 句首直接单人点名且句中未混杂其他成员名。
///
/// 慢路径（返回 `true`）：
/// - 2+ 可听成员，且名字出现在句中（可能是向 A 谈论 B）或混杂多人，或未点名且无明确注视/近期对象。
pub fn needs_llm_disambiguation(
    text: &str,
    members: &[MemberCard],
    heard: &[String],
    fast_decision: &Decision,
) -> bool {
    if heard.len() <= 1 || fast_decision.group {
        return false;
    }
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }
    let trimmed_lower = trimmed.to_lowercase();
    // 2026-12-23 审查 M1：改用结构化 route，不再依赖中文 reason 文案。
    if fast_decision.targets.len() == 1 && fast_decision.route == RouteSource::ExplicitNamed {
        let target_id = &fast_decision.targets[0];
        let starts_with_target = members
            .iter()
            .filter(|m| &m.id == target_id)
            .any(|m| {
                trimmed.starts_with(&m.display_name)
                    || trimmed_lower.starts_with(&m.id.to_lowercase())
                    || m.aliases.iter().any(|a| trimmed.starts_with(a.as_str()) || trimmed_lower.starts_with(&a.to_lowercase()))
            });
        let other_mentioned = members
            .iter()
            .filter(|m| &m.id != target_id)
            .any(|m| {
                trimmed.contains(&m.display_name)
                    || trimmed_lower.contains(&m.id.to_lowercase())
                    || m.aliases.iter().any(|a| trimmed.contains(a.as_str()) || trimmed_lower.contains(&a.to_lowercase()))
            });
        if starts_with_target && !other_mentioned {
            return false;
        }
        return true;
    }
    // 2026-12-23 审查 M1：原版这里判断 `reason.contains("最近空闲")`（旧路由「最近空闲」），
    // 该路由已被 2026-12-22 的 4 级路由（注视 > 60s 近期 > 5m 随机）取代，无此 route。
    // 结构化后：只要不是「唯一确定目标的显式点名」，就交给 MiniRBT 慢路径消歧。
    // 保留原语义：单个 target（非显式点名、如注视/近期/随机）时旧逻辑返回 false（不消歧），
    // 只有 targets.len()!=1 时返回 true。
    fast_decision.targets.len() != 1
}

/// 供测试与状态回显：按给定成员卡检查文本是否直接点了某个成员的名字。
pub fn plain_mentions_with_members(text: &str, members: &[MemberCard]) -> Vec<String> {
    let aliases = build_alias_pairs(members, &[], &[]);
    let mut out = Vec::new();
    for c in split_clauses(text) {
        if is_reported(c) {
            continue;
        }
        for m in mentions_with_context(c, &aliases) {
            if matches!(m.kind, MentionKind::Included) && !out.contains(&m.id) {
                out.push(m.id);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &[&str]) -> Vec<String> {
        s.iter().map(|x| x.to_string()).collect()
    }

    fn cards() -> Vec<MemberCard> {
        vec![
            MemberCard::new("fish", "大肥鱼"),
            MemberCard::new("codex", "Codex"),
            MemberCard::new("antigravity", "猫猫"),
        ]
    }

    #[test]
    fn explicit_name_only_wakes_that_member() {
        let all = v(&["fish", "codex", "antigravity"]);
        let d = resolve_targets_with_members("猫猫你过来帮我看看", &cards(), &all, &all, None, None, &[]);
        assert_eq!(d.targets, v(&["antigravity"]));
    }

    #[test]
    fn parallel_names_wake_both() {
        let all = v(&["fish", "codex", "antigravity"]);
        let d = resolve_targets_with_members("猫猫和大肥鱼一起过来", &cards(), &all, &all, None, None, &[]);
        assert!(d.targets.contains(&"antigravity".to_string()));
        assert!(d.targets.contains(&"fish".to_string()));
        assert!(!d.targets.contains(&"codex".to_string()));
    }

    #[test]
    fn negation_and_correction_exclude() {
        let all = v(&["fish", "codex", "antigravity"]);
        let d = resolve_targets_with_members("不要猫猫，大肥鱼你去", &cards(), &all, &all, None, None, &[]);
        assert_eq!(d.targets, v(&["fish"]));
        let d2 = resolve_targets_with_members("不是猫猫，是大肥鱼", &cards(), &all, &all, None, None, &[]);
        assert_eq!(d2.targets, v(&["fish"]));
    }

    #[test]
    fn reported_speech_is_ignored() {
        let all = v(&["fish", "codex", "antigravity"]);
        let d = resolve_targets_with_members("他说：猫猫快过来。大肥鱼你听听", &cards(), &all, &all, None, None, &[]);
        assert_eq!(d.targets, v(&["fish"]));
    }

    #[test]
    fn unheard_named_member_is_not_woken() {
        let d = resolve_targets_with_members("猫猫你过来", &cards(), &v(&["fish", "antigravity"]), &v(&["fish"]), None, None, &[]);
        assert!(d.targets.is_empty());
    }

    #[test]
    fn unnamed_follows_gaze_then_recent_then_random_in_5m() {
        let present = v(&["fish", "codex", "antigravity"]);
        let heard = present.clone();
        // 1) 注视优先于近期与随机
        let d = resolve_targets_with_members_and_seed("这朵花真好看", &cards(), &present, &heard, Some("antigravity"), Some("codex"), &v(&["fish"]), 0);
        assert_eq!(d.targets, v(&["antigravity"]));
        assert!(d.reason.contains("注视"), "{}", d.reason);
        // 2) 无注视时回退 60s 近期对话
        let d2 = resolve_targets_with_members_and_seed("这朵花真好看", &cards(), &present, &heard, None, Some("codex"), &v(&["fish"]), 0);
        assert_eq!(d2.targets, v(&["codex"]));
        assert!(d2.reason.contains("近期对话"), "{}", d2.reason);
        // 3) 注视在 5m 外时跳过注视，选 5m 内近期对话
        let d_out = resolve_targets_with_members_and_seed("这朵花真好看", &cards(), &present, &v(&["fish", "codex"]), Some("antigravity"), Some("codex"), &[], 0);
        assert_eq!(d_out.targets, v(&["codex"]));
        // 4) 无注视无近期时，5m 内随机一人（不为空、仅 1 人）
        let d3 = resolve_targets_with_members_and_seed("这朵花真好看", &cards(), &present, &heard, None, None, &v(&["fish"]), 1);
        assert_eq!(d3.targets.len(), 1);
        assert!(heard.contains(&d3.targets[0]));
        assert!(d3.reason.contains("随机一人"), "{}", d3.reason);
        // 不同种子可覆盖不同候选
        let d4 = resolve_targets_with_members_and_seed("这朵花真好看", &cards(), &present, &heard, None, None, &v(&["fish"]), 2);
        assert_eq!(d4.targets.len(), 1);
        assert_ne!(d3.targets, d4.targets);
        // 5) 5m 内无人时返回空
        let d_empty = resolve_targets_with_members_and_seed("这朵花真好看", &cards(), &present, &[], Some("antigravity"), Some("codex"), &[], 0);
        assert!(d_empty.targets.is_empty());
    }

    #[test]
    fn text_replay_expected_receivers() {
        let all = v(&["fish", "codex", "antigravity"]);
        let c = cards();
        let cases: Vec<(&str, Vec<String>)> = vec![
            ("猫猫你在干嘛", v(&["antigravity"])),
            ("大肥鱼你过来", v(&["fish"])),
            ("codex 和 猫猫 一起看看这个", v(&["codex", "antigravity"])),
            ("不要猫猫，大肥鱼你去", v(&["fish"])),
            ("不是猫猫，是大肥鱼", v(&["fish"])),
            ("他说：猫猫快过来。大肥鱼你听听", v(&["fish"])),
            ("猫猫和大肥鱼一起过来", v(&["antigravity", "fish"])),
        ];
        for (text, expect) in cases {
            let d = resolve_targets_with_members_and_seed(text, &c, &all, &all, None, None, &[], 0);
            let mut got = d.targets.clone();
            got.sort();
            let mut exp = expect.clone();
            exp.sort();
            assert_eq!(got, exp, "回放「{text}」期望 {expect:?} 实际 {:?}（原因：{}）", d.targets, d.reason);
        }
        // 群称不强制全唤醒：最多随机选 1 人（不走全员唤醒）
        for text in ["你们仨找个地方坐看一下动作", "大家一起来", "全体起立", "大家今天觉得怎么样"] {
            let d = resolve_targets_with_members_and_seed(text, &c, &all, &all, None, None, &[], 0);
            assert_eq!(d.targets.len(), 1, "群称「{text}」不应全员唤醒，实际 {:?}", d.targets);
            assert!(!d.group && !d.all_execute);
        }
        // 排除某人且无明确包含人时，不选被排除者
        let ex = resolve_targets_with_members_and_seed("除了猫猫都过来", &c, &all, &all, Some("antigravity"), Some("antigravity"), &[], 0);
        assert_eq!(ex.targets.len(), 1);
        assert_ne!(ex.targets[0], "antigravity");
    }

    #[test]
    fn quantity_words_are_not_names() {
        let all = v(&["fish", "codex", "antigravity"]);
        let d = resolve_targets_with_members_and_seed("这里有三个猫猫雕像", &cards(), &all, &all, Some("antigravity"), None, &[], 0);
        assert!(!d.reason.contains("明确点名"), "不应判成点名：{}", d.reason);
        assert_eq!(d.targets, v(&["antigravity"]), "未点名时按注视回退");
    }

    #[test]
    fn reported_subject_is_not_addressed() {
        let all = v(&["fish", "codex", "antigravity"]);
        let d = resolve_targets_with_members_and_seed("猫猫刚说她不来了", &cards(), &all, &all, None, Some("codex"), &[], 0);
        assert!(!d.reason.contains("明确点名"));
        assert_eq!(d.targets, v(&["codex"]), "转述不触发点名，回退 60s 近期对话");
        let d2 = resolve_targets_with_members_and_seed("猫猫你说说看", &cards(), &all, &all, None, None, &[], 0);
        assert_eq!(d2.targets, v(&["antigravity"]));
        assert!(d2.reason.contains("明确点名"), "{}", d2.reason);
    }

    #[test]
    fn dynamic_member_card_rename_takes_effect_immediately() {
        let all = v(&["fish", "codex", "antigravity"]);
        let custom = vec![
            MemberCard::new("fish", "阿璃"),
            MemberCard::new("codex", "小白"),
            MemberCard::new("antigravity", "小雨"),
        ];
        let d = resolve_targets_with_members_and_seed("阿璃你过来一下", &custom, &all, &all, None, None, &[], 0);
        assert_eq!(d.targets, v(&["fish"]));
        // 旧硬编码昵称不再被识别为点名，回退注视目标 codex
        let d2 = resolve_targets_with_members_and_seed("大肥鱼你过来一下", &custom, &all, &all, Some("codex"), None, &[], 0);
        assert!(!d2.reason.contains("明确点名"));
        assert_eq!(d2.targets, v(&["codex"]));
    }

    #[test]
    fn fast_vs_slow_disambiguation_split() {
        let all = v(&["fish", "codex", "antigravity"]);
        let c = cards();
        // 句首干净单人点名 → 快路径
        let fast = resolve_targets_with_members("猫猫，你过来帮我看看", &c, &all, &all, None, None, &[]);
        assert!(!needs_llm_disambiguation("猫猫，你过来帮我看看", &c, &all, &fast));
        // 句中提及第三方名字（可能是谈论而非呼叫）→ 慢路径
        let mid = resolve_targets_with_members("我刚才跟大肥鱼聊完了", &c, &all, &all, Some("codex"), None, &[]);
        assert!(needs_llm_disambiguation("我刚才跟大肥鱼聊完了", &c, &all, &mid));
        // 多人混杂（「大肥鱼，你去叫一下猫猫」）→ 慢路径
        let multi = resolve_targets_with_members("大肥鱼，你去叫一下猫猫", &c, &all, &all, None, None, &[]);
        assert!(needs_llm_disambiguation("大肥鱼，你去叫一下猫猫", &c, &all, &multi));
    }

    #[test]
    fn decision_exposes_structured_route_and_explicit_named() {
        let all = v(&["fish", "codex", "antigravity"]);
        let c = cards();
        let one = resolve_targets_with_members_and_seed("猫猫你在干嘛", &c, &all, &all, None, None, &[], 0);
        assert!(one.explicit_named, "显式单人点名 explicit_named=true");
        assert_eq!(one.route, RouteSource::ExplicitNamed);
        let multi = resolve_targets_with_members_and_seed("大肥鱼和猫猫一起过来", &c, &all, &all, None, None, &[], 0);
        assert!(multi.explicit_named, "显式多人点名 explicit_named=true");
        assert_eq!(multi.route, RouteSource::ExplicitNamed);
        let unheard = resolve_targets_with_members_and_seed("猫猫你过来", &c, &v(&["fish", "antigravity"]), &v(&["fish"]), None, None, &[], 0);
        assert!(unheard.explicit_named);
        assert_eq!(unheard.route, RouteSource::ExplicitNamedUnheard);
        assert!(unheard.targets.is_empty());
        let g = resolve_targets_with_members_and_seed("这朵花真好看", &c, &all, &all, Some("antigravity"), Some("codex"), &[], 0);
        assert!(!g.explicit_named);
        assert_eq!(g.route, RouteSource::Gaze);
        let r = resolve_targets_with_members_and_seed("这朵花真好看", &c, &all, &all, None, Some("codex"), &[], 0);
        assert!(!r.explicit_named);
        assert_eq!(r.route, RouteSource::Recent);
        let rnd = resolve_targets_with_members_and_seed("这朵花真好看", &c, &all, &all, None, None, &[], 1);
        assert!(!rnd.explicit_named);
        assert_eq!(rnd.route, RouteSource::RandomHeard);
        let none = resolve_targets_with_members_and_seed("这朵花真好看", &c, &all, &[], None, None, &[], 0);
        assert!(!none.explicit_named);
        assert_eq!(none.route, RouteSource::None);
    }

    #[test]
    fn explicit_named_is_independent_of_reason_text() {
        let all = v(&["fish", "codex", "antigravity"]);
        let c = cards();
        let mut multi = resolve_targets_with_members_and_seed("大肥鱼和猫猫一起过来", &c, &all, &all, None, None, &[], 0);
        assert!(multi.explicit_named);
        assert!(multi.targets.contains(&"fish".to_string()));
        assert!(multi.targets.contains(&"antigravity".to_string()));
        multi.reason = "文案被改掉".into();
        assert!(multi.explicit_named, "explicit_named 不依赖中文 reason 文案");
        let single = resolve_targets_with_members_and_seed("猫猫你过来一下", &c, &all, &all, None, None, &[], 0);
        assert_eq!(single.route, RouteSource::ExplicitNamed);
        let mut single_text_changed = single.clone();
        single_text_changed.reason = "换成别的文案".into();
        assert!(!needs_llm_disambiguation("猫猫你过来一下", &c, &all, &single_text_changed),
            "单人句首点名改文案后仍走快路径（结构化 route）");
    }
}
