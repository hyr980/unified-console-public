//! 事件 → 3～4 行纯人话简报。
//!
//! # 为什么简报在这一层渲染（而不是留给宿主插件）
//!
//! 旧方案（`三方拓扑正本.md` §三.4）是「控制台 ↔ 插件传结构化 JSON，
//! **插件**把 JSON 渲染成 3～4 行人话」。
//!
//! UC 4.0 蓝图 §一.4 改成：`purpose="garden"` 唤醒时**直接**把简报塞进
//! 唤醒正文，省去一轮「叫醒 → AI 再调 office_call 读正文」的往返。
//! VR 对话要实时，多一轮往返在头显里就是半秒以上的空白。
//!
//! ⇒ 所以渲染搬到这一层。宿主插件只负责「把 `body.text` 原样投进会话」，
//! 不再懂花园的结构化字段。好处是三个宿主不用各写一份渲染，
//! 坏处是**改排版要重启这个进程**——用一次重启换三处一致，划算。
//!
//! # 硬约束
//!
//! 简报正文**绝对不能**出现 `office_call` / `read_messages` 这类办公室寻址话术。
//! 收端是先读 `purpose` 再决定投递路径的，但如果正文里带着「请调用 office_call」，
//! AI 真的会去调办公室工具读一个**空的花园账本**——那是最难查的一类故障：
//! 唤醒成功了、AI 也动了、就是内容对不上。
//! `tests/wake_purpose.rs` 里有一条反向判据专门钉这个。
//!
//! # 机器 ID 一律不进简报
//!
//! `eventId` / `msgId` / `seq` / `sceneRunId` 全部截留在控制台（`tracing` 里留痕）。
//! 给 AI 的只有**足以回应的事实**：谁、多远、在哪、说了什么、你站在哪。
//! 塞机器 ID 只会让它学着背 ID，还占上下文。

use crate::protocol::{CharacterSample, Posture, Vec3};

/// 一行简报最多这么多字符（防御性截断，不是排版目标）。
///
/// 长发言照样要能说清，但一屏几十行的正文会让 AI 把注意力放在排版上。
/// 800 字符约等于 250 个汉字，够一段完整发言。
const MAX_BRIEF_CHARS: usize = 800;

/// 渲染一条「听到了原话」的简报所需的全部事实。
#[derive(Debug, Clone)]
pub struct HeardBrief {
    /// 收件角色（写进抬头 `【VR花园·X】`）。
    pub to_character_id: String,
    /// 说话人显示名（玩家是「玩家」）。
    pub speaker_name: String,
    /// 说的话。
    pub text: String,
    /// 说话人位置（平面 xz 会用到）。
    pub origin: Vec3,
    /// 收件角色自己的位置。`None` 表示现场快照里没有它（那时不写「你当前」）。
    pub self_position: Option<Vec3>,
    /// 收件角色当前姿态。
    pub self_posture: Option<Posture>,
    /// 语音情绪标签（如「好奇」）。
    pub emotion: Option<String>,
    /// 同一条发言里 5 米内的其他说话人（含自己以外的）。
    pub nearby_speakers: Vec<String>,
    /// 说话人同次附带的动作描述（2026-12-16：路 A 直转会话时要把动作一起打包）。
    pub action: Option<String>,
    /// 说话人同次的表情（2026-12-16）。
    pub expression: Option<String>,
}

impl HeardBrief {
    /// 说话人到收件人的水平距离。收件人位置缺失时返回 `None`。
    pub fn distance_m(&self) -> Option<f64> {
        self.self_position
            .map(|p| p.horizontal_distance(&self.origin))
    }
}

/// 渲染「听到原话」简报。最多 4 行。
///
/// 版面（与 `三方拓扑正本.md` §三.4 的示例同构，但去掉了机器 ID）：
/// ```text
/// 【VR花园·猫猫】14:03:21
/// 玩家（2.3m，位置(1.2, -3.4)，语气：好奇）说：「猫猫你过来帮我看看这边花坛」
/// 5米内正在说话：玩家、大肥鱼
/// 你当前：(3.1, -2.1)，站着
/// ```
pub fn render_heard(b: &HeardBrief, time_hms: &str) -> String {
    let mut lines: Vec<String> = Vec::new();

    lines.push(format!("【VR花园·{}】{}", b.to_character_id, time_hms));

    // 第二行：谁、多远、在哪、什么语气、说了什么。
    let mut who = b.speaker_name.clone();
    let mut facts: Vec<String> = Vec::new();
    if let Some(d) = b.distance_m() {
        facts.push(format!("{d:.1}m"));
    }
    facts.push(format!("位置({:.1}, {:.1})", b.origin.x, b.origin.z));
    if let Some(e) = b.emotion.as_deref().filter(|s| !s.trim().is_empty()) {
        facts.push(format!("语气：{e}"));
    }
    if !facts.is_empty() {
        who = format!("{who}（{}）", facts.join("，"));
    }
    lines.push(format!("{who}说：「{}」", b.text.trim()));
    // 同次附带的动作/表情（2026-12-16）：紧跟原话后面，一行之内写清；没有就不写。
    if b.action.is_some() || b.expression.is_some() {
        let mut bits: Vec<String> = Vec::new();
        if let Some(a) = b.action.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            bits.push(format!("动作：{a}"));
        }
        if let Some(e) = b.expression.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            bits.push(format!("表情：{e}"));
        }
        lines.push(format!("（同时{}）", bits.join("；")));
    }

    // 第三行：5 米内还在说话的人。空着就不写（别留一行「无」，那只是噪声）。
    if !b.nearby_speakers.is_empty() {
        lines.push(format!("5米内正在说话：{}", b.nearby_speakers.join("、")));
    }

    // 第四行：你自己站哪。缺位置就整行省略，而不是写「位置不明」——
    // 缺快照时写假坐标比不写更坏。
    if let Some(p) = b.self_position {
        let posture = match b.self_posture {
            Some(Posture::Standing) => "，站着",
            Some(Posture::Sitting) => "，坐着",
            Some(Posture::Walking) => "，走着",
            None => "",
        };
        lines.push(format!("你当前：({:.1}, {:.1}){posture}", p.x, p.z));
    }

    clamp_chars(lines.join("\n"))
}

/// 渲染「中距离旁听提醒」简报。**不给原话**（5–15 米听不清，这是规则）。
///
/// 只两行：抬头 + 提醒正文。正文由 [`crate::routing::nudge_text`] 提供，
/// 这里不另写一套话术——同一个语义两处措辞是最容易漂的地方。
pub fn render_nudge(to_character_id: &str, nudge: &str, time_hms: &str) -> String {
    clamp_chars(format!("【VR花园·{to_character_id}】{time_hms}\n{nudge}"))
}

/// 渲染「有人进场/离场」简报。
///
/// 这条不是必须回应的，所以只给一行事实 + 一行「你自己在哪」。
/// 3～4 行的上限是给「有人对你说话」那种要立刻反应的场景留的，
/// 事件类简报短一点更好。
pub fn render_presence(to_character_id: &str, who: &str, present: bool, time_hms: &str) -> String {
    let verb = if present { "进来了" } else { "离开了" };
    clamp_chars(format!(
        "【VR花园·{to_character_id}】{time_hms}\n{who}{verb}。"
    ))
}

/// 渲染「被唤醒」简报（空闲随机唤醒，没有具体发言）。
pub fn render_woke(to_character_id: &str, text: &str, time_hms: &str) -> String {
    clamp_chars(format!(
        "【VR花园·{to_character_id}】{time_hms}\n{}",
        text.trim()
    ))
}

/// 构造「5米内正在说话」名单（联调优化 2026-12-17，按听者位置与真实播放状态）。
///
/// - 距离按**听者**位置算（`self_position` 到各说话人位置 ≤ 5m），而不是从发言点算；
/// - 只列**真实在说话的人**：本次发言的说话人（`speaker_name` 非空时），以及采样里
///   `speaking == true` 的角色（Unity 播音中/正在说话）。旁听者、静默的人不计入；
/// - 永远排除听者自己；结果去重保序。
pub fn nearby_speakers_for_listener(
    speaker_name: &str,
    speaker_pos: Option<&Vec3>,
    active_speakers: &[(String, Vec3)], // 其他真实在说话的角色（角色ID/显示名，位置）
    self_position: Option<&Vec3>,
) -> Vec<String> {
    let Some(listener) = self_position else {
        // 没有听者位置就无从按听者距离算，宁可省略也不拿发言点乱列。
        return Vec::new();
    };
    let mut out: Vec<String> = Vec::new();
    let mut candidates: Vec<(&str, Option<&Vec3>)> = Vec::new();
    if speaker_pos.is_some() || !speaker_name.trim().is_empty() {
        candidates.push((speaker_name, speaker_pos));
    }
    for (name, pos) in active_speakers {
        candidates.push((name.as_str(), Some(pos)));
    }
    for (name, pos) in candidates {
        if name.trim().is_empty() || out.iter().any(|x| x == name) {
            continue;
        }
        match pos {
            Some(p) => {
                if p.horizontal_distance(listener) <= crate::protocol::HEARING_NEAR_M {
                    out.push(name.to_string());
                }
            }
            None => {
                // 兼容老调用：没有发言点时仍按旧口径列入（但按听者距离无法算）。
                out.push(name.to_string());
            }
        }
    }
    out
}

/// 从现场采样里挑出「离发言点 5 米内、且不是收件人自己」的说话人名单。
///
/// 判据用 [`crate::protocol::HEARING_NEAR_M`]，跟听觉路由同一个常量。
/// ⚠️ 旧实现（`nearby_real_only=false` 回退路径）把采样里**全部**角色都当"正在说话"，
///    且按发言点到收件人的距离算，实测会让 5m 内每个人都被列为正在说话。
pub fn nearby_speakers(
    listeners: &[CharacterSample],
    origin: &Vec3,
    exclude: &str,
    speaker_name: &str,
    include_speaker: bool,
) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    if include_speaker {
        out.push(speaker_name.to_string());
    }
    for l in listeners {
        if l.character_id == exclude {
            continue;
        }
        if l.position.horizontal_distance(origin) <= crate::protocol::HEARING_NEAR_M {
            out.push(l.character_id.clone());
        }
    }
    out.dedup();
    out
}

/// 防御性截断。按 `char` 数截，不按字节——按字节会把汉字切成半个。
fn clamp_chars(s: String) -> String {
    if s.chars().count() <= MAX_BRIEF_CHARS {
        return s;
    }
    let kept: String = s.chars().take(MAX_BRIEF_CHARS).collect();
    format!("{kept}…")
}

/// 「现在几点」→ `HH:MM:SS`，本地时区。
///
/// 简报里带时间是因为 AI 分不清「刚才」和「五分钟前」，
/// 而它要在对话里表现出「一直在场」的感觉。
pub fn now_hms() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(id: &str, x: f64, z: f64) -> CharacterSample {
        CharacterSample {
            character_id: id.into(),
            position: Vec3::new(x, 0.0, z),
            posture: Some(Posture::Standing),
        }
    }

    fn heard() -> HeardBrief {
        HeardBrief {
            to_character_id: "cat".into(),
            speaker_name: "玩家".into(),
            text: "猫猫你过来帮我看看这边花坛".into(),
            origin: Vec3::new(1.2, 0.0, -3.4),
            self_position: Some(Vec3::new(3.1, 0.0, -2.1)),
            self_posture: Some(Posture::Standing),
            emotion: Some("好奇".into()),
            nearby_speakers: vec!["玩家".into(), "fish".into()],
            action: None,
            expression: None,
        }
    }

    /// 版面必须是 3～4 行，且四类事实都在。
    #[test]
    fn heard_brief_is_three_to_four_lines() {
        let out = render_heard(&heard(), "14:03:21");
        let lines: Vec<&str> = out.lines().collect();
        assert!(
            (3..=4).contains(&lines.len()),
            "应当 3～4 行，实际 {} 行：\n{out}",
            lines.len()
        );
        assert_eq!(lines[0], "【VR花园·cat】14:03:21");
        assert!(lines[1].contains('说'), "第二行该是发言");
        assert!(
            lines[1].contains("猫猫你过来帮我看看这边花坛"),
            "原话要逐字带上"
        );
        assert!(out.contains("2.3m"), "该带距离，实际：\n{out}");
        assert!(
            out.contains("位置(1.2, -3.4)"),
            "该带平面坐标，实际：\n{out}"
        );
        assert!(out.contains("语气：好奇"));
        assert!(lines[2].starts_with("5米内正在说话："));
        assert!(lines[3].starts_with("你当前："));
    }

    /// ⚠️ 反向判据：简报里不许出现办公室寻址话术。
    ///
    /// 这一条是「只有真做对才绿」：正文里只要混进 `office_call`，
    /// AI 就会去调办公室工具读空账本，而整条链路看起来是成功的。
    #[test]
    fn brief_never_contains_office_addressing() {
        let out = render_heard(&heard(), "14:03:21");
        for banned in [
            "office_call",
            "read_messages",
            "office_",
            "threadId",
            "msgId",
            "eventId",
        ] {
            assert!(
                !out.contains(banned),
                "花园简报里不该出现 {banned}，实际：\n{out}"
            );
        }
    }

    /// 「你当前」整行在缺快照时**省略**，不许写假坐标。
    #[test]
    fn missing_self_position_drops_the_line_instead_of_faking_it() {
        let mut b = heard();
        b.self_position = None;
        let out = render_heard(&b, "10:00:00");
        assert!(!out.contains("你当前"), "缺位置就不该写这一行：\n{out}");
        assert!(!out.contains("位置不明"), "也不许写占位话");
        // 距离也就无从算起，第二行不该带距离
        assert!(!out.contains(" m"), "缺位置时不该有距离：\n{out}");
    }

    /// 5 米内没人说话时不留空行（省一行给排版）。
    #[test]
    fn empty_nearby_speakers_drops_that_line() {
        let mut b = heard();
        b.nearby_speakers.clear();
        let out = render_heard(&b, "10:00:00");
        assert!(!out.contains("5米内正在说话"), "实际：\n{out}");
        assert_eq!(out.lines().count(), 3);
    }

    /// 旁听提醒**必须不含原话**。这是 5–15 米的核心规则。
    #[test]
    fn nudge_brief_has_no_transcript() {
        let nudge = crate::routing::nudge_text("玩家", None);
        let out = render_nudge("fish", &nudge, "09:15:00");
        assert_eq!(out.lines().count(), 2);
        assert!(out.starts_with("【VR花园·fish】09:15:00"));
        assert!(out.contains("听不清具体内容"));
    }

    /// 旁听提醒的话术只有一处正本：改 `routing::nudge_text` 就够了。
    #[test]
    fn nudge_text_single_source_of_truth() {
        let a = render_nudge(
            "x",
            &crate::routing::nudge_text("玩家", Some("cat")),
            "00:00:00",
        );
        assert!(a.contains("好像是在叫你"));
    }

    #[test]
    fn presence_brief_is_two_lines() {
        let a = render_presence("cat", "fish", true, "08:00:00");
        assert_eq!(a.lines().count(), 2);
        assert!(a.contains("fish进来了"));
        let b = render_presence("cat", "fish", false, "08:00:00");
        assert!(b.contains("fish离开了"));
    }

    /// 名单只收 5 米内的，且不含收件人自己。
    #[test]
    fn nearby_speakers_filters_by_radius_and_excludes_self() {
        let listeners = vec![
            sample("cat", 0.0, 0.0),
            sample("fish", 2.0, 0.0),
            sample("far", 30.0, 0.0),
        ];
        let got = nearby_speakers(&listeners, &Vec3::new(0.0, 0.0, 0.0), "cat", "玩家", true);
        assert!(got.contains(&"玩家".to_string()), "说话人自己要在名单里");
        assert!(got.contains(&"fish".to_string()));
        assert!(!got.contains(&"cat".to_string()), "收件人不该列自己");
        assert!(!got.contains(&"far".to_string()), "30 米外不该进 5 米名单");
    }

    /// 超长发言要截断，且截断后仍是合法 UTF-8（按字符截，不按字节）。
    #[test]
    fn overlong_text_is_truncated_on_char_boundaries() {
        let mut b = heard();
        b.text = "花".repeat(MAX_BRIEF_CHARS * 2);
        let out = render_heard(&b, "10:00:00");
        assert!(
            out.chars().count() <= MAX_BRIEF_CHARS + 1,
            "要多留一个省略号"
        );
        assert!(out.ends_with('…'));
    }
}
