//! 防 AI 聊没完的双档刹车（3 / 8 / 10 句）。
//!
//! # 正本
//!
//! `docs/毕设讨论/三方拓扑正本.md` §5.3 定的规则，逐字照抄如下：
//!
//! - **5m 内有玩家在场**：所有 AI **加起来连说 3 句**后，控制台暂停 AI→AI
//!   二次路由（原本直接回玩家的排队句照常播完），把话茬交回玩家；
//!   **玩家一开口立刻清零**。
//! - **5m 内只有 AI 自聊**：第 **8 句**起在简报末尾附软提示
//!   `【提示】这段闲聊已经够长了，自然收个尾吧，别再开新话头。`；
//!   第 **10 句**硬熔断停 AI→AI 路由，待冷却/空闲唤醒或玩家走近重开。
//!
//! # ⚠️ 这一块是**新写的**，不是搬来的
//!
//! 原 `_fixa/pc-console` 里**没有**这套刹车。我核对过全部源文件与测试：
//! `routing.rs` 只有 5m/15m 听觉路由和「20 秒内累计 5 次玩家发言发一次旁听提醒」
//! （`NEAR_MISS_NUDGE_AT`），是**玩家发言计数**，跟「AI 连说几句」不是一回事。
//! `grep` 过 `8 句 / 10 句 / 熔断 / BRAKE / chain / self_talk / soft_hint`，
//! 零命中。所以这里是按文档语义**从零实现**，不是搬运。
//!
//! 这也意味着：**没有原工程的实测行为可以对照**，判据只能照文档字面。
//! 三处边界（第 3 / 8 / 10 句）我在下面的测试里逐句钉死了。
//!
//! # 两个计数器，别合成一个
//!
//! 两档模式的阈值语义不同：
//! - 有玩家：到 3 就**停**（不是提示），且玩家一开口清零；
//! - 只有 AI：到 8 只**加提示**，到 10 才停。
//!
//! 合成一个计数器就必须在每次读的时候反推「现在是哪档」，那种代码两个月后
//! 没人敢改。这里是**一个计数器 + 一个模式**，模式由调用方每次算好传进来
//! （见 [`crate::routing`] 的距离判定）。

use crate::protocol::HEARING_NEAR_M;

/// 有玩家在场时的刹车阈值：所有 AI 加起来连说几句就停 AI→AI。
pub const BRAKE_WITH_PLAYER_AT: u32 = 3;

/// 只有 AI 自聊时，从第几句起加软提示。
pub const SOFT_HINT_FROM: u32 = 8;

/// 只有 AI 自聊时，第几句硬熔断。
pub const HARD_CUT_AT: u32 = 10;

/// 软提示正文。**必须与文档一字不差**——它是塞进简报里给 AI 看的话术，
/// 改了措辞就等于改了给 AI 的指令。
pub const SOFT_HINT_TEXT: &str = "【提示】这段闲聊已经够长了，自然收个尾吧，别再开新话头。";

/// 当前该按哪档规则算。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BrakeMode {
    /// 玩家在 5 米内（有人在听，AI 别抢话）。
    WithPlayer,
    /// 5 米内只有 AI（没人打断就永远不会停）。
    AiOnly,
}

impl BrakeMode {
    /// 按「玩家是否在 5 米内」选档。
    ///
    /// 判据用 [`HEARING_NEAR_M`] 而不是另写一个常量：这套系统里「5 米」
    /// 只有一个含义（能听清原话的距离），两处各写一个数迟早漂开。
    pub fn from_player_distance(distance_m: f64) -> Self {
        if distance_m <= HEARING_NEAR_M {
            Self::WithPlayer
        } else {
            Self::AiOnly
        }
    }
}

/// 一次 AI 发言该不该继续往其他 AI 投。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrakeDecision {
    /// 是否允许这条 AI 发言进入 AI→AI 二次路由。
    ///
    /// `false` 时**不阻止它把话说完**——回玩家的排队句照常播完，
    /// 只是不再转给别的 AI。
    pub allow_ai_to_ai: bool,
    /// 要不要在简报末尾追加 [`SOFT_HINT_TEXT`]。
    pub hint: bool,
    /// 这次判定后累计到第几句。
    pub count: u32,
    /// 一句人话，写进上帝视角事件流，方便事后看「为什么这句被拦了」。
    pub reason: &'static str,
}

/// 刹车状态机。
///
/// **按场景实例各持一份**：两场花园并行时计数器不该互相影响。
#[derive(Debug, Clone)]
pub struct SpeechBrake {
    /// 当前连说了几句 AI 发言（0 表示还没开始算）。
    count: u32,
    /// 熔断后是否已锁死。锁死后要靠 [`Self::reset_reason`] 里的条件重开。
    latched: bool,
}

impl Default for SpeechBrake {
    fn default() -> Self {
        Self::new()
    }
}

impl SpeechBrake {
    pub fn new() -> Self {
        Self {
            count: 0,
            latched: false,
        }
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    /// 是否已经熔断（AI→AI 全停）。
    pub fn is_latched(&self) -> bool {
        self.latched
    }

    /// 记一条 **AI 发言**，返回该不该继续往其他 AI 投。
    ///
    /// `mode` 每次由调用方按现场算——**不缓存**，因为玩家随时会走近走远，
    /// 而档位切换本身就该立刻生效（走近之后按「有人听」的规则算）。
    pub fn on_ai_utterance(&mut self, mode: BrakeMode) -> BrakeDecision {
        // 已经熔断：不累加了，直接拒。再累加会让「第 11、12 句」也留着记录，
        // 而熔断后真正的重开条件是玩家走近或被唤醒，跟句数无关。
        if self.latched {
            return BrakeDecision {
                allow_ai_to_ai: false,
                hint: false,
                count: self.count,
                reason: "已硬熔断，AI→AI 路由关闭，等玩家走近或空闲唤醒重开",
            };
        }

        self.count += 1;

        match mode {
            BrakeMode::WithPlayer => {
                if self.count >= BRAKE_WITH_PLAYER_AT {
                    // ⚠️ 这里是「暂停」不是「熔断」：`latched` 不置位。
                    //    玩家一开口就清零（见 `on_player_utterance`），
                    //    下一条 AI 发言立即重新可用。置位 latch 的话
                    //    就把「暂停」写成了「整场关掉」，跟文档不是一回事。
                    BrakeDecision {
                        allow_ai_to_ai: false,
                        hint: false,
                        count: self.count,
                        reason: "玩家在场时 AI 已连说 3 句，暂停 AI→AI 二次路由，把话茬交回玩家",
                    }
                } else {
                    BrakeDecision {
                        allow_ai_to_ai: true,
                        hint: false,
                        count: self.count,
                        reason: "玩家在场，未到 3 句，AI→AI 放行",
                    }
                }
            }
            BrakeMode::AiOnly => {
                if self.count >= HARD_CUT_AT {
                    self.latched = true;
                    BrakeDecision {
                        allow_ai_to_ai: false,
                        hint: false,
                        count: self.count,
                        reason: "只有 AI 自聊且已到第 10 句，硬熔断 AI→AI 路由",
                    }
                } else if self.count >= SOFT_HINT_FROM {
                    BrakeDecision {
                        allow_ai_to_ai: true,
                        // 第 8、9 句各带一次软提示。文档说「第 8 句起」，
                        // 所以第 9 句也算「8 句起」之内；只有到 10 才熔断。
                        hint: true,
                        count: self.count,
                        reason: "只有 AI 自聊且已到 8 句，附软提示但放行",
                    }
                } else {
                    BrakeDecision {
                        allow_ai_to_ai: true,
                        hint: false,
                        count: self.count,
                        reason: "只有 AI 自聊，未到 8 句，AI→AI 放行",
                    }
                }
            }
        }
    }

    /// 玩家开口。**立刻清零**，并解除熔断。
    ///
    /// 文档：「玩家一开口立刻清零」。熔断也一起解——玩家都回来了，
    /// 没有理由还锁着 AI→AI。
    pub fn on_player_utterance(&mut self) -> u32 {
        let was = self.count;
        self.count = 0;
        self.latched = false;
        was
    }

    /// 玩家走近 5 米内。同样解除熔断（文档：「待冷却/空闲唤醒或玩家走近重开」）。
    pub fn on_player_approached(&mut self) -> bool {
        let was = self.latched;
        self.count = 0;
        self.latched = false;
        was
    }

    /// 空闲唤醒之后的显式重开（另一个重开条件）。
    pub fn reopen(&mut self) {
        self.count = 0;
        self.latched = false;
    }
}

/// 把软提示追加到简报末尾。
///
/// 单独一个函数是因为**拼接位置有讲究**：提示必须在正文最后一行，
/// 不能插在中间把简报的事实切断。而且末尾空行要处理掉，否则会出现两条空行。
pub fn append_hint(text: &str, hint: bool) -> String {
    if !hint {
        return text.to_string();
    }
    let trimmed = text.trim_end();
    if trimmed.contains(SOFT_HINT_TEXT) {
        // 幂等：已经带过就别叠第二条（简报可能被重投）。
        return trimmed.to_string();
    }
    format!("{trimmed}\n{SOFT_HINT_TEXT}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_player() -> BrakeMode {
        BrakeMode::WithPlayer
    }
    fn ai_only() -> BrakeMode {
        BrakeMode::AiOnly
    }

    /// 有玩家在场：第 1、2 句放行，**第 3 句开始停**。
    ///
    /// 判据必须能区分「到 3 才停」和「到 3 之后才停」——差一句就完全不同。
    #[test]
    fn with_player_stops_at_the_third_utterance() {
        let mut b = SpeechBrake::new();
        let d1 = b.on_ai_utterance(with_player());
        assert!(d1.allow_ai_to_ai, "第 1 句该放行，实际 {}", d1.reason);
        assert_eq!(d1.count, 1);
        let d2 = b.on_ai_utterance(with_player());
        assert!(d2.allow_ai_to_ai, "第 2 句该放行，实际 {}", d2.reason);
        assert_eq!(d2.count, 2);
        let d3 = b.on_ai_utterance(with_player());
        assert!(!d3.allow_ai_to_ai, "第 3 句该停，实际 {}", d3.reason);
        assert_eq!(d3.count, 3);
        // 而且它不置 latch：这是「暂停」，不是「熔断」
        assert!(!b.is_latched(), "有玩家档的 3 句是暂停，不该锁死");
        let d4 = b.on_ai_utterance(with_player());
        assert!(!d4.allow_ai_to_ai, "停了之后继续说话也仍不放行");
    }

    /// 玩家一开口立刻清零，下一条 AI 发言重新可用。
    #[test]
    fn player_speaking_resets_the_with_player_counter() {
        let mut b = SpeechBrake::new();
        for _ in 0..3 {
            b.on_ai_utterance(with_player());
        }
        // 第 4 句：仍然放行不了，而且计数已经涨到 4（计数器持续累计，
        // 只有玩家开口或熔断才会清）。
        assert!(!b.on_ai_utterance(with_player()).allow_ai_to_ai);
        assert_eq!(b.count(), 4);
        let before_reset = b.count();
        assert_eq!(
            b.on_player_utterance(),
            before_reset,
            "返回清零前的句数，便于记账"
        );
        assert_eq!(b.count(), 0);
        let after = b.on_ai_utterance(with_player());
        assert!(after.allow_ai_to_ai, "清零后该重新放行");
    }

    /// 只有 AI 自聊：第 1–7 句**不带提示**、第 8、9 句带提示但放行，
    /// 第 10 句熔断。
    #[test]
    fn ai_only_hints_at_eight_and_cuts_at_ten() {
        let mut b = SpeechBrake::new();
        for i in 1..=7 {
            let d = b.on_ai_utterance(ai_only());
            assert!(d.allow_ai_to_ai, "第 {i} 句该放行");
            assert!(!d.hint, "第 {i} 句不该带提示（8 句起才有）");
        }
        let d8 = b.on_ai_utterance(ai_only());
        assert!(d8.allow_ai_to_ai, "第 8 句仍放行");
        assert!(d8.hint, "第 8 句该带软提示");
        let d9 = b.on_ai_utterance(ai_only());
        assert!(d9.allow_ai_to_ai, "第 9 句仍放行");
        assert!(d9.hint, "第 9 句仍在「8 句起」范围内");
        let d10 = b.on_ai_utterance(ai_only());
        assert!(!d10.allow_ai_to_ai, "第 10 句该硬熔断");
        assert!(!d10.hint, "熔断了就别再附提示，那是自相矛盾的话术");
        assert!(b.is_latched());
    }

    /// 熔断之后连投也不放行，且句数不再增长。
    #[test]
    fn latched_stays_closed_until_reopened() {
        let mut b = SpeechBrake::new();
        for _ in 0..10 {
            b.on_ai_utterance(ai_only());
        }
        assert!(b.is_latched());
        let more = b.on_ai_utterance(ai_only());
        assert!(!more.allow_ai_to_ai);
        assert_eq!(more.count, 10, "熔断后不该继续累加");
        // 文档给的重开条件之一：玩家走近
        assert!(b.on_player_approached(), "应当报告「确实解开了一个熔断」");
        assert!(!b.is_latched());
        assert!(b.on_ai_utterance(ai_only()).allow_ai_to_ai);
    }

    /// 熔断也能被玩家开口解开（玩家都回来了，没理由还锁着）。
    #[test]
    fn player_utterance_also_clears_the_latch() {
        let mut b = SpeechBrake::new();
        for _ in 0..10 {
            b.on_ai_utterance(ai_only());
        }
        assert!(b.is_latched());
        b.on_player_utterance();
        assert!(!b.is_latched());
    }

    /// 档位切换要立刻生效：先按「只有 AI」说到 9，玩家走近后按有玩家档算。
    #[test]
    fn mode_switch_takes_effect_immediately() {
        let mut b = SpeechBrake::new();
        for _ in 0..9 {
            b.on_ai_utterance(ai_only());
        }
        assert_eq!(b.count(), 9);
        // 第 10 句时玩家已在 5 米内 → 走有玩家档，3 句阈值早就过了 → 停
        let d = b.on_ai_utterance(with_player());
        assert!(!d.allow_ai_to_ai);
        assert!(!b.is_latched(), "有玩家档停的是暂停，不是熔断");
    }

    #[test]
    fn mode_is_picked_by_the_five_metre_line() {
        assert_eq!(
            BrakeMode::from_player_distance(5.0),
            BrakeMode::WithPlayer,
            "正好 5 米算在场"
        );
        assert_eq!(BrakeMode::from_player_distance(5.01), BrakeMode::AiOnly);
        assert_eq!(BrakeMode::from_player_distance(0.0), BrakeMode::WithPlayer);
    }

    #[test]
    fn hint_goes_to_the_last_line_and_is_idempotent() {
        let body = "有人在你左边三米说话。\n她问你花坛怎么了。";
        let out = append_hint(body, true);
        assert!(out.ends_with(SOFT_HINT_TEXT));
        assert!(out.starts_with(body), "提示不许改动原文");
        // 幂等：再来一次不会叠第二条
        let twice = append_hint(&out, true);
        assert_eq!(twice.matches(SOFT_HINT_TEXT).count(), 1);
    }

    #[test]
    fn hint_is_not_added_when_not_asked() {
        assert_eq!(append_hint("正文", false), "正文");
    }
}
