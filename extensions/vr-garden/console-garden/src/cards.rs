//! 斗地主裁判：牌面码、牌型判定、牌局状态机与落盘。
//!
//! # 这块只做判断，不做接口
//!
//! 本模块不碰 HTTP、不碰 SQLite：`http/tools.rs` 负责把 [`crate::protocol::CardActionIntent`]
//! 递进来，`store` 负责把 [`CardTable::to_json`] 的字符串存进库。
//! 这样裁判逻辑可以脱离端口和数据库单测——牌局规则最容易写错，而写错的后果是
//! 「同一手牌在不同端判得不一样」，只有纯函数 + 注入时钟才测得出来。
//!
//! # 规则依据
//!
//! 全部按**标准斗地主**（三人一副牌，3 最小、2 次之、双王最大）：
//!
//! - 单张 / 对子 / 三张 / 三带一 / 三带二 / 顺子（≥5 张连续，不含 2 和王）/
//!   连对（≥3 对连续，不含 2 和王）/ 飞机（≥2 个连续三张，必须带翅膀）/
//!   四带二 / 炸弹（四张同点）/ 王炸（双王）。
//! - 炸弹压一切非炸弹；王炸最大；炸弹之间比点数。
//! - 顺子、连对、飞机都**不含 2 和王**：这三样都是「连续」牌型，而 2 和王
//!   在斗地主里是断档的（2 在 A 之后单列、王最大），把它们放进去等于把
//!   牌序接错了。判错这一条会让 `10 J Q K A` 之后的排列被当成合法，一局牌里
//!   凭空多出一手不可能存在的牌。
//!
//! # 与「标准」不完全一样的地方
//!
//! 三处简化都写在对应代码旁边（`apply_bid` 的叫抢地主、`settle` 的结算公式、
//! `try_start` 的局中座位变更），这里列个索引方便核对：
//! 1. 叫地主：**每人只有一次发言权**，不支持「叫分 1/2/3 分」也不支持反复抢。
//! 2. 结算：底分固定 1，只有炸弹/王炸翻倍；没有春天、没有叫分加成。
//! 3. 局中换人：不理。

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::protocol::{
    CardActionIntent, CardBidView, CardPhase, CardPlayView, CardSeatView, CardSettleView,
    CardTableOwner, CardTableView,
};

// ---------------------------------------------------------------------------
// 常量
// ---------------------------------------------------------------------------

/// 三个座位 ID。顺序就是座位顺序，轮转按这个顺序 circular 走。
pub const SEAT_IDS: [&str; 3] = ["card-seat-1", "card-seat-2", "card-seat-3"];

/// 每人起手几张。
pub const HAND_SIZE: usize = 17;

/// 底牌几张。
pub const BOTTOM_SIZE: usize = 3;

/// 轮到一个人之后多久算超时（毫秒）。
///
/// 60 秒是给「模型自己读牌、想牌型」留的余量。判超时本身不在这里做，
/// 这里只负责把**剩余毫秒**如实算给调用方——代打/自动过牌是上层策略，
/// 塞进裁判会让「谁在什么时候替谁出了牌」变得不可追溯。
pub const TURN_TIMEOUT_MS: u64 = 60_000;

/// 顺子最短几张。
const STRAIGHT_MIN: usize = 5;

/// 连对最短几对。
const CONSECUTIVE_PAIRS_MIN: usize = 3;

/// 能进「连续牌型」的最大点数：A。
///
/// 2 和王不可参与顺子/连对/飞机，所以这三类牌型的点数量程是
/// `3..=A`（也就是 order 的 `0..=11`）。
const MAX_RUN_RANK: u8 = 11;

/// 落盘格式版本。改字段语义就加一，`from_json` 见到不认识的版本直接拒。
const SERIAL_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// 牌面
// ---------------------------------------------------------------------------

/// 花色。王单独一档，不属于任何花色。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Suit {
    Spade,
    Heart,
    Club,
    Diamond,
    Joker,
}

impl Suit {
    /// 牌面码里的那个字母。王没有花色字母（`SJ` / `BJ` 整串就是牌），这里给 `J`。
    fn letter(self) -> char {
        match self {
            Self::Spade => 'S',
            Self::Heart => 'H',
            Self::Club => 'C',
            Self::Diamond => 'D',
            Self::Joker => 'J',
        }
    }

    fn parse(c: char) -> Option<Self> {
        match c.to_ascii_uppercase() {
            'S' => Some(Self::Spade),
            'H' => Some(Self::Heart),
            'C' => Some(Self::Club),
            'D' => Some(Self::Diamond),
            _ => None,
        }
    }
}

/// 点数。
///
/// ⚠️ **声明顺序就是大小顺序**（3 最小、大王最大），[`Rank::order`] 直接取判别值。
/// 调这个顺序等于改规则，改之前先看 `order_matches_landlord_ranking` 那条测试。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rank {
    Three = 0,
    Four = 1,
    Five = 2,
    Six = 3,
    Seven = 4,
    Eight = 5,
    Nine = 6,
    Ten = 7,
    Jack = 8,
    Queen = 9,
    King = 10,
    Ace = 11,
    Two = 12,
    SmallJoker = 13,
    BigJoker = 14,
}

impl Rank {
    /// 牌面码里的点数部分（大写）。
    fn token(self) -> &'static str {
        match self {
            Self::Three => "3",
            Self::Four => "4",
            Self::Five => "5",
            Self::Six => "6",
            Self::Seven => "7",
            Self::Eight => "8",
            Self::Nine => "9",
            Self::Ten => "10",
            Self::Jack => "J",
            Self::Queen => "Q",
            Self::King => "K",
            Self::Ace => "A",
            Self::Two => "2",
            Self::SmallJoker => "SJ",
            Self::BigJoker => "BJ",
        }
    }

    /// 人话名字。用在简报、结算文案和错误说明里。
    pub fn name(self) -> &'static str {
        match self {
            Self::Three => "3",
            Self::Four => "4",
            Self::Five => "5",
            Self::Six => "6",
            Self::Seven => "7",
            Self::Eight => "8",
            Self::Nine => "9",
            Self::Ten => "10",
            Self::Jack => "J",
            Self::Queen => "Q",
            Self::King => "K",
            Self::Ace => "A",
            Self::Two => "2",
            Self::SmallJoker => "小王",
            Self::BigJoker => "大王",
        }
    }

    /// 排序权值。枚举的判别值就是大小顺序（见 [`Rank`] 的注释）。
    pub fn order(self) -> u8 {
        self as u8
    }

    fn from_order(order: u8) -> Rank {
        // 反查 `order()`。所有 order 都由本枚举的判别值给出，超范围是内部错误，
        // 夹到范围内而不是 panic：裁判处在请求路径上，不能因为一个坏状态把进程带走。
        match order {
            0 => Self::Three,
            1 => Self::Four,
            2 => Self::Five,
            3 => Self::Six,
            4 => Self::Seven,
            5 => Self::Eight,
            6 => Self::Nine,
            7 => Self::Ten,
            8 => Self::Jack,
            9 => Self::Queen,
            10 => Self::King,
            11 => Self::Ace,
            12 => Self::Two,
            13 => Self::SmallJoker,
            _ => Self::BigJoker,
        }
    }
}

/// 一张牌。
///
/// 落盘时**不**按 `{rank, suit}` 两个字段存，而是压成牌面码字符串
/// （`"10H"` / `"SJ"`）：协议里的 [`crate::protocol::CardCode`] 就是这套写法，
/// 存库再换一套表示等于同一个东西两处正本，迟早对不上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Card {
    pub rank: Rank,
    pub suit: Suit,
}

impl Card {
    /// 解析牌面码。
    ///
    /// 格式（唯一正本见 [`crate::protocol::CardCode`] 的文档）：
    /// - 普通牌：点数 + 花色，如 `"3S"`、`"10H"`、`"2D"`；
    /// - 王：`"SJ"`（小王）、`"BJ"`（大王）。
    ///
    /// ⚠️ 大小写不敏感。模型写牌经常混着大小写（`"10h"`），
    /// 严格匹配会让一整轮出牌因为一个字母的大小写被判非法。
    /// ⚠️ 先认 `SJ`/`BJ` 再拆点数+花色：`"SJ"` 如果按「点数+花色」拆就是
    /// S 牌 + J 花色，而 `S` 不是点数、`J` 不是花色，两边都不对——
    /// 必须整体认。
    pub fn parse(code: &str) -> Result<Card, String> {
        let raw = code.trim();
        if raw.is_empty() {
            return Err("牌面码是空的".to_string());
        }
        let upper = raw.to_ascii_uppercase();
        match upper.as_str() {
            "SJ" => {
                return Ok(Card {
                    rank: Rank::SmallJoker,
                    suit: Suit::Joker,
                })
            }
            "BJ" => {
                return Ok(Card {
                    rank: Rank::BigJoker,
                    suit: Suit::Joker,
                })
            }
            _ => {}
        }

        let mut chars = upper.chars();
        let last = chars
            .next_back()
            .ok_or_else(|| format!("「{raw}」不像一张牌"))?;
        let suit = Suit::parse(last)
            .ok_or_else(|| format!("「{raw}」最后一位应是花色 S/H/C/D，实际是「{last}」"))?;
        let rank_token: String = upper[..upper.len() - last.len_utf8()].to_string();
        let rank = match rank_token.as_str() {
            "3" => Rank::Three,
            "4" => Rank::Four,
            "5" => Rank::Five,
            "6" => Rank::Six,
            "7" => Rank::Seven,
            "8" => Rank::Eight,
            "9" => Rank::Nine,
            "10" => Rank::Ten,
            "J" => Rank::Jack,
            "Q" => Rank::Queen,
            "K" => Rank::King,
            "A" => Rank::Ace,
            "2" => Rank::Two,
            "" => return Err(format!("「{raw}」只有花色没有点数")),
            other => {
                return Err(format!(
                    "「{other}」不是合法点数，只能是 3 4 5 6 7 8 9 10 J Q K A 2"
                ))
            }
        };
        Ok(Card { rank, suit })
    }

    /// 规范化牌面码（一律大写）。
    pub fn code(&self) -> String {
        match self.suit {
            Suit::Joker => self.rank.token().to_string(),
            s => format!("{}{}", self.rank.token(), s.letter()),
        }
    }

    /// 排序权值：3 最小，2 次之，小王，大王最大。
    pub fn order(&self) -> u8 {
        self.rank.order()
    }
}

impl Serialize for Card {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.code())
    }
}

impl<'de> Deserialize<'de> for Card {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Card::parse(&text).map_err(serde::de::Error::custom)
    }
}

/// 一手牌按点数、花色排好。
///
/// 排序不是为了好看：`hand` 会原样进模型上下文，乱序的 17 张牌里
/// 找顺子/连对要靠模型自己扫，排好了它一眼就能看出「3-7 连着」。
pub fn sort_hand(cards: &mut [Card]) {
    cards.sort_by_key(|c| (c.order(), c.suit));
}

/// 一副完整的牌（52 张 + 双王）。
fn full_deck() -> Vec<Card> {
    let mut deck = Vec::with_capacity(54);
    for rank in [
        Rank::Three,
        Rank::Four,
        Rank::Five,
        Rank::Six,
        Rank::Seven,
        Rank::Eight,
        Rank::Nine,
        Rank::Ten,
        Rank::Jack,
        Rank::Queen,
        Rank::King,
        Rank::Ace,
        Rank::Two,
    ] {
        for suit in [Suit::Spade, Suit::Heart, Suit::Club, Suit::Diamond] {
            deck.push(Card { rank, suit });
        }
    }
    deck.push(Card {
        rank: Rank::SmallJoker,
        suit: Suit::Joker,
    });
    deck.push(Card {
        rank: Rank::BigJoker,
        suit: Suit::Joker,
    });
    debug_assert_eq!(deck.len(), 54);
    deck
}

// ---------------------------------------------------------------------------
// 牌型
// ---------------------------------------------------------------------------

/// 一手牌的牌型。
///
/// `Straight { len }` 的 `len` 是**牌张数**；`ConsecutivePairs { len }` 的 `len`
/// 是**对子数**；`Plane { triples, wings }` 的 `wings` 是**翅膀张数**。
/// 三个都写成字段而不是让调用方自己数，是因为「同型才能比大小」必须比得出
/// 长度：5 张顺子压不了 6 张顺子，靠 `len` 一眼判定。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pattern {
    /// 单张。
    Single,
    /// 对子。
    Pair,
    /// 三张同点（不带）。
    Trio,
    /// 三带一。
    TrioWithSingle,
    /// 三带二。
    TrioWithPair,
    /// 顺子，`len` = 张数（≥5）。
    Straight { len: usize },
    /// 连对，`len` = 对子数（≥3）。
    ConsecutivePairs { len: usize },
    /// 飞机，`triples` = 连续三张组数（≥2），`wings` = 翅膀张数。
    Plane { triples: usize, wings: usize },
    /// 四带二（四张同点 + 两张）。
    FourWithTwo,
    /// 炸弹（四张同点）。
    Bomb,
    /// 王炸（双王）。
    Rocket,
}

impl Pattern {
    /// 中文牌型名。直接给中文是协议定的（[`crate::protocol::CardPlayView::pattern`]），
    /// 给英文枚举还得再翻一层，翻译层迟早漂开。
    pub fn label(self) -> &'static str {
        match self {
            Self::Single => "单",
            Self::Pair => "对",
            Self::Trio => "三张",
            Self::TrioWithSingle => "三带一",
            Self::TrioWithPair => "三带二",
            Self::Straight { .. } => "顺子",
            Self::ConsecutivePairs { .. } => "连对",
            Self::Plane { .. } => "飞机",
            Self::FourWithTwo => "四带二",
            Self::Bomb => "炸弹",
            Self::Rocket => "王炸",
        }
    }

    /// 是不是炸弹（含王炸）。炸弹翻倍、模型判断要不要炸都看这个。
    pub fn is_bomb(self) -> bool {
        matches!(self, Self::Bomb | Self::Rocket)
    }
}

/// 连续升序（严格 +1）。
fn is_consecutive(ranks: &[u8]) -> bool {
    ranks.windows(2).all(|w| w[1] == w[0] + 1)
}

/// 判定一组牌的牌型。非法组合返回人话。
pub fn classify(cards: &[Card]) -> Result<Pattern, String> {
    let n = cards.len();
    if n == 0 {
        return Err("没有出牌：要出牌至少得放一张".to_string());
    }

    // 一副牌里没有两张一模一样的牌。放过这条，调用方把 "3S" 写两遍就能
    // 凭空凑出对子——而它手上可能只有一张 3S。
    let mut seen = HashSet::with_capacity(n);
    for c in cards {
        if !seen.insert(*c) {
            return Err(format!(
                "{} 出现了两次，一副牌里没有两张一模一样的牌",
                c.code()
            ));
        }
    }

    let mut counts: BTreeMap<u8, usize> = BTreeMap::new();
    for c in cards {
        *counts.entry(c.order()).or_insert(0) += 1;
    }
    let distinct: Vec<u8> = counts.keys().copied().collect();

    // 王炸。必须先认：两张王不是对子，落到「同点数」分支会被当成非法。
    if n == 2
        && counts.contains_key(&Rank::SmallJoker.order())
        && counts.contains_key(&Rank::BigJoker.order())
    {
        return Ok(Pattern::Rocket);
    }

    // 同点数：1 单 / 2 对 / 3 三张 / 4 炸弹。
    if distinct.len() == 1 {
        return match n {
            1 => Ok(Pattern::Single),
            2 => Ok(Pattern::Pair),
            3 => Ok(Pattern::Trio),
            4 => Ok(Pattern::Bomb),
            _ => Err(format!("{n} 张同一个点数不是任何牌型")),
        };
    }

    // 三带一 / 三带二。放在炸弹之后：4 张同点已经在上面被认成炸弹了。
    if n == 4 && counts.values().any(|c| *c == 3) {
        return Ok(Pattern::TrioWithSingle);
    }
    if n == 5 && counts.values().any(|c| *c == 3) && counts.values().any(|c| *c == 2) {
        return Ok(Pattern::TrioWithPair);
    }
    // 四带二。
    if n == 6 && counts.values().any(|c| *c == 4) {
        return Ok(Pattern::FourWithTwo);
    }
    // 顺子：≥5 张、张张不同点、连续、最高到 A。
    if n >= STRAIGHT_MIN
        && distinct.len() == n
        && is_consecutive(&distinct)
        && *distinct.last().unwrap() <= MAX_RUN_RANK
    {
        return Ok(Pattern::Straight { len: n });
    }
    // 连对：≥3 对、每对同点、点数连续、最高到 A。
    if n >= CONSECUTIVE_PAIRS_MIN * 2
        && n % 2 == 0
        && counts.values().all(|c| *c == 2)
        && distinct.len() >= CONSECUTIVE_PAIRS_MIN
        && is_consecutive(&distinct)
        && *distinct.last().unwrap() <= MAX_RUN_RANK
    {
        return Ok(Pattern::ConsecutivePairs {
            len: distinct.len(),
        });
    }
    // 飞机。
    if let Some(p) = classify_plane(n, &counts) {
        return Ok(p);
    }

    Err(explain_failure(n, &counts, &distinct))
}

/// 飞机：≥2 个连续三张 + 翅膀。
///
/// 机身只认**恰好 3 张**的点数：把四张拆出一个三张当机身，等于允许
/// 「拆炸弹」，标准规则不允许，判过了就是白送一手牌。
fn classify_plane(n: usize, counts: &BTreeMap<u8, usize>) -> Option<Pattern> {
    let triple_ranks: Vec<u8> = counts
        .iter()
        .filter(|(r, c)| **c == 3 && **r <= MAX_RUN_RANK)
        .map(|(r, _)| *r)
        .collect();
    if triple_ranks.len() < 2 {
        return None;
    }
    for start in 0..triple_ranks.len() {
        let mut run: Vec<u8> = Vec::new();
        for &r in &triple_ranks[start..] {
            if let Some(&prev) = run.last() {
                if r != prev + 1 {
                    break;
                }
            }
            run.push(r);
            if run.len() < 2 {
                continue;
            }
            let body = 3 * run.len();
            if body > n {
                break;
            }
            let wings = n - body;
            // 翅膀张数只有两种：组数（带单）或两倍组数（带对）。
            if wings != run.len() && wings != 2 * run.len() {
                continue;
            }
            if plane_wings_ok(counts, &run, wings) {
                return Some(Pattern::Plane {
                    triples: run.len(),
                    wings,
                });
            }
        }
    }
    None
}

fn plane_wings_ok(counts: &BTreeMap<u8, usize>, run: &[u8], wings: usize) -> bool {
    let mut total = 0usize;
    let mut all_pairs = true;
    for (r, c) in counts {
        if run.contains(r) {
            continue;
        }
        // 翅膀里不许出现三张/四张：三张该进机身，四张是炸弹不能拆成翅膀。
        if *c > 2 {
            return false;
        }
        if *c != 2 {
            all_pairs = false;
        }
        total += c;
    }
    if total != wings {
        return false;
    }
    // 翅膀张数等于两组数 ⇒ 必须真是对子（「带两对」），不能是四个散单。
    if wings == 2 * run.len() {
        all_pairs
    } else {
        true
    }
}

/// 说清「为什么不成牌型」，别只回一句「非法」。
///
/// 这句会进模型的上下文：它要知道是「顺子里带了 2」还是「张数不够」，
/// 否则下一轮照样出同一手牌。
fn explain_failure(n: usize, counts: &BTreeMap<u8, usize>, distinct: &[u8]) -> String {
    let all_one = counts.values().all(|c| *c == 1);
    let all_two = counts.values().all(|c| *c == 2);
    let top = distinct.last().copied().unwrap_or(0);

    if all_one {
        if n < STRAIGHT_MIN {
            return format!("{n} 张不同点数不成牌型：顺子至少要 {STRAIGHT_MIN} 张");
        }
        if !is_consecutive(distinct) {
            return "点数不连续：顺子要一张接一张地连着".to_string();
        }
        if top > MAX_RUN_RANK {
            return "顺子里不能有 2 和王，A 是顺子的最高头".to_string();
        }
    }
    if all_two {
        if distinct.len() < CONSECUTIVE_PAIRS_MIN {
            return format!(
                "{} 对不够连对：连对至少要 {CONSECUTIVE_PAIRS_MIN} 对",
                distinct.len()
            );
        }
        if !is_consecutive(distinct) {
            return "点数不连续：连对要求每组点都连着".to_string();
        }
        if top > MAX_RUN_RANK {
            return "连对里不能有 2 和王，A 是连对的最高头".to_string();
        }
    }
    let dist = counts
        .iter()
        .map(|(r, c)| format!("{}×{c}", Rank::from_order(*r).name()))
        .collect::<Vec<_>>()
        .join(" ");
    format!("这 {n} 张牌不成牌型（点数分布：{dist}）")
}

/// 比大小用的主牌点数。
///
/// 三带一/三带二比的是**三张那组**，四带二比的是四张那组，顺子连对比最大那个点，
/// 飞机比机身最高的三张。拿错主牌点（比如三带一用带的单张去比）会让
/// 「333 + 带个大牌」压过「444 + 带个小牌」——大对了，规则也错了。
fn key_rank(pattern: &Pattern, cards: &[Card]) -> Result<u8, String> {
    let mut counts: BTreeMap<u8, usize> = BTreeMap::new();
    for c in cards {
        *counts.entry(c.order()).or_insert(0) += 1;
    }
    let max_of = |want: usize| -> Option<u8> {
        counts
            .iter()
            .filter(|(_, c)| **c == want)
            .map(|(r, _)| *r)
            .max()
    };
    let top = || counts.keys().copied().max();
    match pattern {
        Pattern::Single | Pattern::Pair | Pattern::Trio | Pattern::Bomb => {}
        Pattern::Straight { .. } | Pattern::ConsecutivePairs { .. } => {}
        Pattern::TrioWithSingle | Pattern::TrioWithPair | Pattern::Plane { .. } => {
            return max_of(3).ok_or_else(|| "牌面和牌型对不上：找不到三张那组".to_string())
        }
        Pattern::FourWithTwo => {
            return max_of(4).ok_or_else(|| "牌面和牌型对不上：找不到四张那组".to_string())
        }
        Pattern::Rocket => return Ok(Rank::BigJoker.order()),
    }
    top().ok_or_else(|| "牌面和牌型对不上：牌是空的".to_string())
}

/// `candidate` 能不能压过 `on_table`。`None` 表示自己是本轮首出。
///
/// 会**重新判定**两边的牌：调用方把牌型标错（比如 6 张牌标成 5 张顺子）时
/// 直接报错，而不是拿错的牌型去比大小。
pub fn beats(
    candidate: &Pattern,
    candidate_cards: &[Card],
    on_table: Option<(&Pattern, &[Card])>,
) -> Result<(), String> {
    let real = classify(candidate_cards)?;
    if real != *candidate {
        return Err(format!(
            "牌型标错了：这 {} 张牌实际是{}",
            candidate_cards.len(),
            real.label()
        ));
    }
    let Some((table, table_cards)) = on_table else {
        // 首出：只要牌型合法，出什么都行。
        return Ok(());
    };
    let table_real = classify(table_cards)?;
    if table_real != *table {
        return Err(format!(
            "桌面上那手牌型标错了：实际是{}",
            table_real.label()
        ));
    }

    match (candidate, table) {
        (Pattern::Rocket, Pattern::Rocket) => {
            return Err("王炸压不了王炸，只能等这一轮结束".to_string())
        }
        (Pattern::Rocket, _) => return Ok(()),
        (_, Pattern::Rocket) => return Err("桌面上是王炸，最大的牌，压不过".to_string()),
        (Pattern::Bomb, Pattern::Bomb) => {
            let mine = key_rank(candidate, candidate_cards)?;
            let theirs = key_rank(table, table_cards)?;
            return if mine > theirs {
                Ok(())
            } else {
                Err(format!(
                    "炸弹 {} 压不过炸弹 {}",
                    Rank::from_order(mine).name(),
                    Rank::from_order(theirs).name()
                ))
            };
        }
        // 炸弹压一切非炸非王炸。
        (Pattern::Bomb, _) => return Ok(()),
        (_, Pattern::Bomb) => return Err("桌面上是炸弹，只能用更大的炸弹或王炸压".to_string()),
        _ => {}
    }

    // 剩下的类型必须同型同长才谈得上比大小。
    if candidate != table {
        return Err(format!(
            "牌型不同：桌面上是{}，你出的是{}，压不上",
            table.label(),
            candidate.label()
        ));
    }
    let mine = key_rank(candidate, candidate_cards)?;
    let theirs = key_rank(table, table_cards)?;
    if mine > theirs {
        Ok(())
    } else {
        Err(format!(
            "{} 压不过 {}：得更大才行",
            Rank::from_order(mine).name(),
            Rank::from_order(theirs).name()
        ))
    }
}

// ---------------------------------------------------------------------------
// 牌局状态机
// ---------------------------------------------------------------------------

/// 一次动作的处理结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CardActionOutcome {
    /// 一句人话，用于唤醒文案与回包（如「near 出了 顺子 3-7」）。
    pub detail: String,
    /// 下一个该动的人（None = 本局结束）。
    pub next: Option<String>,
    /// 本局是否刚刚结束。
    pub settled: bool,
}

/// 牌桌上的一手牌。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct LastPlay {
    /// 座位下标。
    seat: usize,
    cards: Vec<Card>,
    pattern: Pattern,
}

/// 一条叫地主记录。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BidRecord {
    seat: usize,
    /// `"bid"` / `"rob"` / `"pass"`。
    action: String,
}

/// 一个座位。
///
/// ⚠️ `hand` 是**别人的手牌**从这里出去的唯一来源。只有 [`CardTable::view_for`]
/// 会读它，而且只读调用方自己那一份。别的地方把它 clone 出来往上层送，
/// 就等于把三个 AI 的牌全公开了。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Seat {
    seat_id: String,
    character_id: Option<String>,
    hand: Vec<Card>,
    is_landlord: bool,
    passed: bool,
}

/// 一张牌桌的完整状态。
///
/// # 为什么不存「上一次洗牌的牌堆」
///
/// 只存 RNG 状态（`rng`），不存牌堆。存牌堆就得同时存「用到了第几张」，
/// 两个字段一错位，恢复之后发的牌就错位——而错位是静默的（照样 17 张）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CardTable {
    /// 落盘格式版本。
    version: u32,
    scene_run_id: String,
    phase: CardPhase,
    /// 永远是三个，顺序同 [`SEAT_IDS`]。
    seats: Vec<Seat>,
    /// 庄家（叫牌起点）。每局换人，否则永远同一个人先叫。
    dealer: usize,
    /// 底牌。翻之前只有裁判自己知道。
    bottom: Vec<Card>,
    bottom_revealed: bool,
    landlord: Option<usize>,
    /// 轮到谁。叫牌阶段指的是「轮到谁叫」，出牌阶段指的是「轮到谁出」。
    turn: Option<usize>,
    /// 本轮（这次轮到某人）开始的毫秒时刻。超时上限看 [`TURN_TIMEOUT_MS`]。
    turn_started_ms: u64,
    /// 桌面上待压的那一手。
    last_play: Option<LastPlay>,
    /// 连续几家没出。
    passes: u32,
    bid_history: Vec<BidRecord>,
    /// 已经叫过几家（0..=3）。
    bids_made: u32,
    /// 目前叫得最高的人。
    top_bidder: Option<usize>,
    /// 第几局（只用于排障和洗牌种子）。
    round_no: u32,
    multiplier: u32,
    last_settle: Option<CardSettleView>,
    table_owner: CardTableOwner,
    /// 洗牌随机状态。
    ///
    /// ⚠️ 必须是状态而不是「每次从时间取种子」：`to_json` / `from_json` 要能
    /// 完整往返，恢复之后下一局发的牌得跟没重启一样。而且测试需要可复现的牌序，
    /// `thread_rng` 那种路子只能靠「多跑几次总会撞上」来测规则，等于没测。
    rng: u64,
}

impl CardTable {
    pub fn new(scene_run_id: impl Into<String>) -> Self {
        let scene_run_id = scene_run_id.into();
        let seats = SEAT_IDS
            .iter()
            .map(|id| Seat {
                seat_id: (*id).to_string(),
                character_id: None,
                hand: Vec::new(),
                is_landlord: false,
                passed: false,
            })
            .collect();
        Self {
            version: SERIAL_VERSION,
            rng: seed_from(&scene_run_id, 0),
            scene_run_id,
            phase: CardPhase::Waiting,
            seats,
            dealer: 0,
            bottom: Vec::new(),
            bottom_revealed: false,
            landlord: None,
            turn: None,
            turn_started_ms: 0,
            last_play: None,
            passes: 0,
            bid_history: Vec::new(),
            bids_made: 0,
            top_bidder: None,
            round_no: 0,
            multiplier: 1,
            last_settle: None,
            table_owner: CardTableOwner::Sandbox2d,
        }
    }

    pub fn scene_run_id(&self) -> &str {
        &self.scene_run_id
    }

    pub fn phase(&self) -> CardPhase {
        self.phase
    }

    pub fn multiplier(&self) -> u32 {
        self.multiplier
    }

    pub fn table_owner(&self) -> CardTableOwner {
        self.table_owner
    }

    /// 换展示权。裁判照旧在本进程，换的只是「谁画这张桌子」。
    pub fn set_table_owner(&mut self, owner: CardTableOwner) {
        self.table_owner = owner;
    }

    /// 地主是谁（还没定就是 None）。
    pub fn landlord_id(&self) -> Option<&str> {
        self.landlord
            .and_then(|i| self.seats[i].character_id.as_deref())
    }

    /// 轮到谁。没在叫牌/出牌阶段就是 None。
    pub fn turn_id(&self) -> Option<&str> {
        self.turn
            .and_then(|i| self.seats[i].character_id.as_deref())
    }

    /// 某角色是否坐在牌桌上。
    pub fn is_seated(&self, character_id: &str) -> bool {
        self.seat_index_of(character_id).is_some()
    }

    /// 当前轮次的绝对截止时刻（毫秒时间戳）。没在打就是 None。
    ///
    /// 上层拿它判超时自动过牌；裁判自己不做代打，理由见 [`TURN_TIMEOUT_MS`]。
    pub fn turn_deadline_ms(&self) -> Option<u64> {
        if !matches!(self.phase, CardPhase::Bidding | CardPhase::Playing) {
            return None;
        }
        self.turn
            .map(|_| self.turn_started_ms.saturating_add(TURN_TIMEOUT_MS))
    }

    fn seat_index_of(&self, character_id: &str) -> Option<usize> {
        self.seats
            .iter()
            .position(|s| s.character_id.as_deref() == Some(character_id))
    }

    /// 座位上的名字。空座回座位 ID，保证文案里永远有个能指的称呼。
    fn seat_name(&self, idx: usize) -> String {
        self.seats
            .get(idx)
            .and_then(|s| s.character_id.clone())
            .unwrap_or_else(|| self.seats[idx].seat_id.clone())
    }

    // -----------------------------------------------------------------------
    // 开局
    // -----------------------------------------------------------------------

    /// 座位就绪检查 + 自动开局。返回本次是否真的开了新局。
    ///
    /// `seats` 是 `(seat_id, character_id)`，`character_id` 为 `None` 表示这个人走了。
    ///
    /// ⚠️ 三个 `card-seat-1/2/3` 坐满才发牌。少一个人不发：斗地主是三人牌，
    /// 硬凑两个人会让「农民的牌从哪来」变成没有定义的问题。
    ///
    /// ⚠️ 局中（叫牌/出牌）**不理座位变更**。中途换人时座位与手牌对不上，
    /// 换个人进来接着打等于换了个人的牌继续玩。要让上层重开，调
    /// [`Self::reset_to_waiting`]。
    pub fn try_start(&mut self, seats: &[(String, Option<String>)]) -> bool {
        self.try_start_at(seats, now_ms())
    }

    /// [`Self::try_start`] 的注时钟版本。测试用它把时间钉死，不用 sleep。
    pub fn try_start_at(&mut self, seats: &[(String, Option<String>)], now_ms: u64) -> bool {
        if matches!(self.phase, CardPhase::Bidding | CardPhase::Playing) {
            return false;
        }
        for (seat_id, character_id) in seats {
            if let Some(idx) = SEAT_IDS.iter().position(|id| id == seat_id) {
                self.seats[idx].character_id = character_id.clone();
            }
        }
        // 同一个人不能占两个座位：占两个的话「他出了牌算谁出的」判不清。
        let mut taken = HashSet::new();
        for seat in self.seats.iter_mut() {
            if let Some(cid) = &seat.character_id {
                if !taken.insert(cid.clone()) {
                    seat.character_id = None;
                }
            }
        }

        if self.seats.iter().all(|s| s.character_id.is_some()) {
            self.deal_new_round(now_ms);
            return true;
        }
        // 没坐满：结算完的局退回等待，别让界面显示「已结算」却再也开不了。
        if self.phase == CardPhase::Settled {
            self.phase = CardPhase::Waiting;
            self.turn = None;
        }
        false
    }

    /// 整桌重来（回到等位）。中途有人走、或者上层想硬开新一局时用。
    ///
    /// 手牌全部丢掉：这是**唯一**允许手牌凭空消失的入口，所以名字必须直白。
    pub fn reset_to_waiting(&mut self) {
        self.phase = CardPhase::Waiting;
        for seat in self.seats.iter_mut() {
            seat.hand.clear();
            seat.is_landlord = false;
            seat.passed = false;
        }
        self.bottom.clear();
        self.bottom_revealed = false;
        self.landlord = None;
        self.turn = None;
        self.last_play = None;
        self.passes = 0;
        self.bid_history.clear();
        self.bids_made = 0;
        self.top_bidder = None;
        self.multiplier = 1;
        self.turn_started_ms = 0;
    }

    /// 发一局新牌：洗牌、17×3、留 3 张底牌，进叫牌阶段。
    fn deal_new_round(&mut self, now_ms: u64) {
        self.round_no += 1;
        // 庄家轮换：不轮的话永远同一个人先叫，先叫的人天生占便宜。
        self.dealer = (self.dealer + 1) % self.seats.len();

        let mut deck = full_deck();
        self.shuffle(&mut deck);

        for seat in self.seats.iter_mut() {
            seat.hand.clear();
            seat.is_landlord = false;
            seat.passed = false;
        }
        // 逐张轮流发，跟真人发牌一个意思：连发 17 张再换下家会让「一副牌的
        // 顺序」暴露给牌堆位置，虽然概率上没差别，但轮发是唯一说得清的做法。
        let seat_count = self.seats.len();
        for (i, card) in deck.iter().enumerate().take(HAND_SIZE * 3) {
            self.seats[i % seat_count].hand.push(*card);
        }
        self.bottom = deck[HAND_SIZE * 3..HAND_SIZE * 3 + BOTTOM_SIZE].to_vec();
        sort_hand(&mut self.bottom);
        for seat in self.seats.iter_mut() {
            sort_hand(&mut seat.hand);
        }

        self.phase = CardPhase::Bidding;
        self.bottom_revealed = false;
        self.landlord = None;
        self.turn = Some(self.dealer);
        self.turn_started_ms = now_ms;
        self.last_play = None;
        self.passes = 0;
        self.bid_history.clear();
        self.bids_made = 0;
        self.top_bidder = None;
        self.multiplier = 1;
        self.last_settle = None;
    }

    /// Fisher–Yates。RNG 状态存在 `self.rng` 里，落盘后能接着用。
    fn shuffle(&mut self, deck: &mut [Card]) {
        let mut state = self.rng | 1; // xorshift 状态不能是 0
        for i in (1..deck.len()).rev() {
            let j = (next_rand(&mut state) % (i as u64 + 1)) as usize;
            deck.swap(i, j);
        }
        self.rng = state;
    }

    // -----------------------------------------------------------------------
    // 动作
    // -----------------------------------------------------------------------

    /// 执行一个动作。
    pub fn apply(
        &mut self,
        character_id: &str,
        action: CardActionIntent,
    ) -> Result<CardActionOutcome, String> {
        self.apply_at(character_id, action, now_ms())
    }

    /// [`Self::apply`] 的注时钟版本。
    pub fn apply_at(
        &mut self,
        character_id: &str,
        action: CardActionIntent,
        now_ms: u64,
    ) -> Result<CardActionOutcome, String> {
        let seat = self
            .seat_index_of(character_id)
            .ok_or_else(|| format!("{character_id} 不在牌桌上，先坐下才能打牌"))?;
        match self.phase {
            CardPhase::Waiting => Err("还没发牌：三个座位坐满才会开局".to_string()),
            CardPhase::Settled => Err("本局已经结束，等下一局开牌".to_string()),
            CardPhase::Bidding => self.apply_bid(seat, action, now_ms),
            CardPhase::Playing => self.apply_play(seat, action, now_ms),
        }
    }

    /// 叫/抢地主。
    ///
    /// # 简化规则（自洽，但不是标准「叫分制」）
    ///
    /// 标准斗地主是三个人依次叫分（1 分 / 2 分 / 3 分），叫到 3 分立即定地主；
    /// 这里简化为「要不要」两态：
    /// - 从庄家开始，三个人**各轮一次**；
    /// - `bid` = 我要当地主（没人叫过时用），`rob` = 我要抢（已经有人叫过时用）；
    /// - `pass` = 不叫 / 不抢；
    /// - 三人全 `pass` ⇒ **重新发牌**，不卡死（不重发就会停在叫牌阶段，三个 AI
    ///   互相等，牌桌永远开不了）；
    /// - 最后一个叫/抢成功的人当地主。
    ///
    /// ⚠️ `bid` 与 `rob` 都表示「我要」：已经有人叫过之后再 `bid` 按 `rob` 记账。
    ///    这不宽松过头——模型分不清 bid/rob 的时机很常见，为此判一次错误出牌
    ///    比按抢地主记账更伤（它会以为自己被禁止叫牌）。
    fn apply_bid(
        &mut self,
        seat: usize,
        action: CardActionIntent,
        now_ms: u64,
    ) -> Result<CardActionOutcome, String> {
        let current = self.turn.ok_or("叫牌阶段却没记轮次，状态坏了")?;
        if current != seat {
            return Err(format!(
                "现在轮到 {} 叫牌，还没到你",
                self.seat_name(current)
            ));
        }
        let takes = match action {
            CardActionIntent::PassBid => false,
            CardActionIntent::Bid | CardActionIntent::Rob => true,
            _ => return Err("叫地主阶段只能「叫 / 抢 / 不叫」，不能出牌".to_string()),
        };
        let recorded = if !takes {
            "pass"
        } else if self.top_bidder.is_some() {
            "rob"
        } else {
            "bid"
        };
        self.bid_history.push(BidRecord {
            seat,
            action: recorded.to_string(),
        });
        if takes {
            self.top_bidder = Some(seat);
        }
        self.bids_made += 1;
        self.turn_started_ms = now_ms;

        let name = self.seat_name(seat);
        if self.bids_made >= self.seats.len() as u32 {
            if let Some(winner) = self.top_bidder {
                return Ok(self.crown_landlord(winner, now_ms));
            }
            // 三家都不叫：重新发牌。这里必须真的重发，只清状态不发牌会让
            // 下一轮 apply 撞上「没牌可出」。
            self.deal_new_round(now_ms);
            let first = self.seat_name(self.dealer);
            return Ok(CardActionOutcome {
                detail: "三家都不叫地主，重新发牌".to_string(),
                next: Some(first),
                settled: false,
            });
        }

        let next_seat = (self.dealer + self.bids_made as usize) % self.seats.len();
        self.turn = Some(next_seat);
        let detail = match recorded {
            "pass" => format!("{name} 不叫"),
            "rob" => format!("{name} 抢地主"),
            _ => format!("{name} 叫地主"),
        };
        Ok(CardActionOutcome {
            detail,
            next: Some(self.seat_name(next_seat)),
            settled: false,
        })
    }

    /// 定地主：拿三张底牌、翻底、进打出牌阶段。
    fn crown_landlord(&mut self, seat: usize, now_ms: u64) -> CardActionOutcome {
        self.landlord = Some(seat);
        self.seats[seat].is_landlord = true;
        let bottom = self.bottom.clone();
        self.seats[seat].hand.extend(bottom);
        sort_hand(&mut self.seats[seat].hand);
        // 底牌翻开了：地主自己也得知道手里多了哪三张，其他两家至少看到过这三张。
        self.bottom_revealed = true;
        self.phase = CardPhase::Playing;
        self.turn = Some(seat);
        self.turn_started_ms = now_ms;
        self.last_play = None;
        self.passes = 0;
        let name = self.seat_name(seat);
        let bottom_codes: Vec<String> = self.bottom.iter().map(Card::code).collect();
        CardActionOutcome {
            detail: format!("{name} 当地主，底牌 {}", bottom_codes.join(" ")),
            next: Some(name),
            settled: false,
        }
    }

    /// 出牌 / 不出。
    fn apply_play(
        &mut self,
        seat: usize,
        action: CardActionIntent,
        now_ms: u64,
    ) -> Result<CardActionOutcome, String> {
        let current = self.turn.ok_or("出牌阶段却没记轮次，状态坏了")?;
        if current != seat {
            return Err(format!(
                "现在轮到 {} 出牌，还没到你",
                self.seat_name(current)
            ));
        }
        match action {
            CardActionIntent::Play { cards } => self.play_cards(seat, &cards, now_ms),
            CardActionIntent::Pass => self.pass_turn(seat, now_ms),
            _ => Err("已经开打了，不能再叫地主".to_string()),
        }
    }

    fn play_cards(
        &mut self,
        seat: usize,
        codes: &[String],
        now_ms: u64,
    ) -> Result<CardActionOutcome, String> {
        if codes.is_empty() {
            return Err("出牌列表是空的：不想出请用「不出」".to_string());
        }
        let mut played = Vec::with_capacity(codes.len());
        for code in codes {
            let card = Card::parse(code)
                .map_err(|e| format!("出的牌里有认不出的牌面码「{code}」：{e}"))?;
            played.push(card);
        }

        // 手上真有这些牌吗。按张数扣，不是按「有没有这张」：一对 3 必须手上两张。
        let mut remaining = self.seats[seat].hand.clone();
        for card in &played {
            let pos = remaining
                .iter()
                .position(|h| h == card)
                .ok_or_else(|| format!("你手上没有 {}", card.code()))?;
            remaining.remove(pos);
        }

        let pattern = classify(&played).map_err(|e| format!("这手牌不成牌型：{e}"))?;
        match self.last_play.as_ref() {
            Some(last) => beats(&pattern, &played, Some((&last.pattern, &last.cards)))
                .map_err(|e| format!("压不过：{e}"))?,
            None => beats(&pattern, &played, None)?,
        }

        self.seats[seat].hand = remaining;
        self.seats[seat].passed = false;
        if pattern.is_bomb() {
            // 每个炸弹 ×2，王炸也算一次 ×2（不是 ×4：王炸本身就是「一次炸弹」）。
            self.multiplier = self.multiplier.saturating_mul(2);
        }
        self.last_play = Some(LastPlay {
            seat,
            cards: played.clone(),
            pattern,
        });
        self.passes = 0;
        self.turn_started_ms = now_ms;

        let name = self.seat_name(seat);
        let detail = format!("{name} 出了 {}", describe_play(&played, pattern));

        if self.seats[seat].hand.is_empty() {
            return Ok(self.settle(seat, now_ms, detail));
        }
        let next = (seat + 1) % self.seats.len();
        self.turn = Some(next);
        Ok(CardActionOutcome {
            detail,
            next: Some(self.seat_name(next)),
            settled: false,
        })
    }

    /// 不出。
    fn pass_turn(&mut self, seat: usize, now_ms: u64) -> Result<CardActionOutcome, String> {
        if self.last_play.is_none() {
            // 自己是本轮首出：没有「待压的牌」就谈不上不出。
            // 放过这条会让一个人靠连续 pass 把出牌权绕过去，桌面永远停在空着。
            return Err("你是这一轮的首出，必须出牌，不能不出".to_string());
        }
        self.seats[seat].passed = true;
        self.passes += 1;
        self.turn_started_ms = now_ms;
        let name = self.seat_name(seat);

        if self.passes >= 2 {
            // 连续两家不出 ⇒ 桌面清空，由**上一手出牌的人**重新首出。
            // 这里最容易写错：顺手写成 `next = (seat+1)%3` 就把出牌权交给了
            // 刚刚说「不出」的那个人的下家，等于白送一手牌。
            let leader = self
                .last_play
                .as_ref()
                .map(|p| p.seat)
                .ok_or("两家不出但桌面没有上一手，状态坏了")?;
            self.last_play = None;
            self.passes = 0;
            for s in self.seats.iter_mut() {
                s.passed = false;
            }
            self.turn = Some(leader);
            let leader_name = self.seat_name(leader);
            return Ok(CardActionOutcome {
                detail: format!("{name} 也不出，桌面清空，{leader_name} 重新首出"),
                next: Some(leader_name),
                settled: false,
            });
        }

        let next = (seat + 1) % self.seats.len();
        self.turn = Some(next);
        Ok(CardActionOutcome {
            detail: format!("{name} 不出"),
            next: Some(self.seat_name(next)),
            settled: false,
        })
    }

    /// 结算。
    ///
    /// # 公式（简化，不是标准计分）
    ///
    /// 底分固定 1，倍数只由炸弹/王炸翻（每个 ×2）；**没有**春天、没有叫分加成、
    /// 没有封顶。地主赢：地主 `+2×倍数`，两个农民各 `−倍数`；地主输反过来。
    /// 这样三家得失之和恒为 0，账面上不会凭空多分少分。
    fn settle(&mut self, winner: usize, now_ms: u64, prefix: String) -> CardActionOutcome {
        let landlord = self.landlord.unwrap_or(winner);
        let landlord_won = winner == landlord;
        let m = self.multiplier as i64;
        let mut scores = BTreeMap::new();
        for (i, seat) in self.seats.iter().enumerate() {
            let Some(cid) = seat.character_id.clone() else {
                continue;
            };
            let delta = if i == landlord {
                if landlord_won {
                    2 * m
                } else {
                    -2 * m
                }
            } else if landlord_won {
                -m
            } else {
                m
            };
            scores.insert(cid, delta as i32);
        }
        let winner_name = self.seat_name(winner);
        self.last_settle = Some(CardSettleView {
            landlord_won,
            scores,
            multiplier: self.multiplier,
        });
        self.phase = CardPhase::Settled;
        self.turn = None;
        self.turn_started_ms = now_ms;
        let who = if landlord_won {
            format!("地主 {winner_name} 出完牌，地主赢")
        } else {
            format!("农民 {winner_name} 出完牌，农民赢")
        };
        CardActionOutcome {
            detail: format!("{prefix}；{who}，倍数 {}", self.multiplier),
            next: None,
            settled: true,
        }
    }

    // -----------------------------------------------------------------------
    // 视图
    // -----------------------------------------------------------------------

    /// 给某个角色看的视图。
    ///
    /// ⚠️ 手牌隔离在这里落地：`hand` 只装调用方自己那一份，别人的只有张数。
    /// 这个函数是唯一出口，所有「看牌桌」的接口都必须走它——另开一条路读
    /// `self.seats[i].hand`，三个 AI 就会互相看到牌。
    pub fn view_for(&self, character_id: &str, now_ms: u64) -> CardTableView {
        let me = self.seat_index_of(character_id);
        let active = matches!(self.phase, CardPhase::Bidding | CardPhase::Playing);
        let turn_seat = if active { self.turn } else { None };

        let seats = self
            .seats
            .iter()
            .enumerate()
            .map(|(i, s)| CardSeatView {
                seat_id: s.seat_id.clone(),
                character_id: s.character_id.clone(),
                cards_left: s.hand.len(),
                is_landlord: self.landlord == Some(i),
                is_turn: turn_seat == Some(i),
                passed: s.passed,
            })
            .collect();

        let mut hand: Vec<Card> = me.map(|i| self.seats[i].hand.clone()).unwrap_or_default();
        sort_hand(&mut hand);

        let my_turn = match (turn_seat, me) {
            (Some(t), Some(m)) => t == m,
            _ => false,
        };
        let my_turn_deadline_ms = if my_turn {
            // 已经超时也返回 0，而不是负数或 None：None 的含义是「不该你动」，
            // 混用会让调用方以为还没轮到它。
            Some(TURN_TIMEOUT_MS.saturating_sub(now_ms.saturating_sub(self.turn_started_ms)))
        } else {
            None
        };

        CardTableView {
            scene_run_id: self.scene_run_id.clone(),
            phase: self.phase,
            seats,
            landlord: self.landlord.map(|i| self.seat_name(i)),
            turn: turn_seat.map(|i| self.seat_name(i)),
            bottom_cards_revealed: self.bottom_revealed,
            bottom_cards: if self.bottom_revealed {
                self.bottom.iter().map(Card::code).collect()
            } else {
                // 没翻就是空数组，不是「三张 null」：给出去就等于公开底牌。
                Vec::new()
            },
            hand: hand.iter().map(Card::code).collect(),
            last_play: self.last_play.as_ref().map(|p| CardPlayView {
                by: self.seat_name(p.seat),
                cards: p.cards.iter().map(Card::code).collect(),
                pattern: p.pattern.label().to_string(),
                is_bomb: p.pattern.is_bomb(),
            }),
            bid_history: self
                .bid_history
                .iter()
                .map(|b| CardBidView {
                    by: self.seat_name(b.seat),
                    action: b.action.clone(),
                })
                .collect(),
            multiplier: self.multiplier,
            last_settle: self.last_settle.clone(),
            table_owner: self.table_owner,
            my_turn_deadline_ms,
        }
    }

    // -----------------------------------------------------------------------
    // 落盘
    // -----------------------------------------------------------------------

    /// 完整状态转 JSON。
    ///
    /// 手牌按牌面码存（`["3S", "10H"]`），不按 `{rank, suit}`：紧凑、可读，
    /// 而且和协议里的 `CardCode` 同一套写法，store 那边不用再翻。
    pub fn to_json(&self) -> String {
        // 所有字段都能序列化（Card 的手写 impl 只吐字符串，不会失败），
        // 真失败了说明代码改坏了，这时宁可炸也不要把 "{}" 存进库——
        // 存进去之后读出来是「牌桌丢了」，比当场报错难查得多。
        serde_json::to_string(self).expect("CardTable 的字段都可序列化，不该失败")
    }

    /// 从 JSON 恢复。
    ///
    /// 除了 serde 的结构校验，再做一遍**语义校验**：座位数、下标越界、手牌张数。
    /// 反序列化得出来但下标越界的状态，会在 `apply` / `view_for` 里变成
    /// 索引 panic —— 那是在请求路径上崩进程，不能接受。
    pub fn from_json(s: &str) -> Result<Self, String> {
        let table: CardTable =
            serde_json::from_str(s).map_err(|e| format!("牌桌 JSON 解析失败：{e}"))?;
        table.validate()?;
        Ok(table)
    }

    fn validate(&self) -> Result<(), String> {
        if self.version != SERIAL_VERSION {
            return Err(format!(
                "牌桌状态版本 {} 不认识，当前支持 {SERIAL_VERSION}",
                self.version
            ));
        }
        if self.seats.len() != SEAT_IDS.len() {
            return Err(format!("座位数 {} 不对，应该是 3", self.seats.len()));
        }
        for (i, seat) in self.seats.iter().enumerate() {
            if seat.seat_id != SEAT_IDS[i] {
                return Err(format!(
                    "第 {} 个座位是「{}」，应该是「{}」",
                    i + 1,
                    seat.seat_id,
                    SEAT_IDS[i]
                ));
            }
            let max = HAND_SIZE + BOTTOM_SIZE;
            if seat.hand.len() > max {
                return Err(format!(
                    "{} 手里有 {} 张牌，一局最多 {max} 张",
                    seat.seat_id,
                    seat.hand.len()
                ));
            }
        }
        if self.dealer >= self.seats.len() {
            return Err(format!("庄家下标 {} 越界", self.dealer));
        }
        for (what, idx) in [
            ("地主", self.landlord),
            ("轮次", self.turn),
            ("最高叫牌", self.top_bidder),
        ] {
            if let Some(i) = idx {
                if i >= self.seats.len() {
                    return Err(format!("{what}下标 {i} 越界"));
                }
            }
        }
        if let Some(last) = &self.last_play {
            if last.seat >= self.seats.len() {
                return Err(format!("桌面上那手牌的座位下标 {} 越界", last.seat));
            }
        }
        if self.bid_history.iter().any(|b| b.seat >= self.seats.len()) {
            return Err("叫牌记录里有座位下标越界".to_string());
        }
        if self.bottom.len() > BOTTOM_SIZE {
            return Err(format!(
                "底牌 {} 张，最多 {BOTTOM_SIZE} 张",
                self.bottom.len()
            ));
        }
        Ok(())
    }
}

/// 牌型 + 点数说成一句话，用于简报与回包。
fn describe_play(cards: &[Card], pattern: Pattern) -> String {
    let label = pattern.label();
    let key = key_rank(&pattern, cards)
        .map(Rank::from_order)
        .unwrap_or(Rank::Three);
    let lowest = cards.iter().map(Card::order).min().unwrap_or(0);
    match pattern {
        Pattern::Rocket => "王炸".to_string(),
        Pattern::Straight { .. } | Pattern::ConsecutivePairs { .. } => {
            format!("{label} {}-{}", Rank::from_order(lowest).name(), key.name())
        }
        Pattern::Plane { triples, wings } => format!(
            "{label}（{triples} 组三张带 {wings} 张，最高 {}）",
            key.name()
        ),
        Pattern::TrioWithSingle | Pattern::TrioWithPair | Pattern::FourWithTwo => {
            format!("{label}（主牌 {}）", key.name())
        }
        _ => format!("{label} {}", key.name()),
    }
}

/// 洗牌种子。同一个 `sceneRunId` + 同一个局数给出同一副牌，便于复现问题。
fn seed_from(scene_run_id: &str, round_no: u32) -> u64 {
    // FNV-1a：短、稳定、不引依赖。
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in scene_run_id.as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash ^= (round_no as u64)
        .wrapping_add(1)
        .wrapping_mul(0x9e37_79b9_7f4a_7c15);
    hash | 1
}

/// xorshift64*。自己实现而不是引 `rand`：只需要一个可落盘的 64 位状态，
/// 引一个 crate 反而要多想「它的状态怎么序列化」。
fn next_rand(state: &mut u64) -> u64 {
    let mut x = *state;
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    *state = x;
    x.wrapping_mul(0x2545_f491_4f6c_dd1d)
}

/// 当前毫秒时间戳。
fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
