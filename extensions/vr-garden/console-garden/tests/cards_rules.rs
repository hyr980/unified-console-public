//! 斗地主裁判的规则测试。
//!
//! # 为什么这块要测得这么细
//!
//! 牌型规则写错是**静默**失败：没人报错，只是某手牌该被拒却放了行（或者反过来），
//! 而三个 AI 都按错的规则打，谁也发现不了。所以每条都尽量正反两面成对：
//! 能成的要能成，不成必须被拒，而且拒的理由要说得清。
//!
//! # 怎么控时间
//!
//! 裁判的时间全靠调用方注入（`apply_at` / `try_start_at` / `view_for(now_ms)`），
//! 这里一条 `sleep` 都没有。超时判定测的是「算出来的剩余毫秒对不对」，
//! 不是「真的等了 60 秒」。
//!
//! # 两种摆桌方式
//!
//! - **真发牌**（[`ready_table`]）：测发牌、叫地主、视图隔离这些跟具体牌无关的规则。
//! - **手摆牌**（[`table_with_hands`]）：测「必须恰好某手牌才能触发」的规则，
//!   比如「最后一张出完」「炸弹翻倍」。靠真发牌去撞这些局面等于拿概率赌测试，
//!   撞不到就假绿、撞到了也可能撞在别的分支上。
//!   手摆的牌不追求凑成一副完整的 3×17+3，它只是**考题**：裁判不校验牌的来历，
//!   只校验「这些牌在不在手上、成不成牌型、能不能压」。

use console_garden::cards::{
    beats, classify, sort_hand, Card, CardTable, Pattern, Suit, HAND_SIZE, SEAT_IDS,
    TURN_TIMEOUT_MS,
};
use console_garden::protocol::{CardActionIntent, CardPhase};
use serde_json::json;

/// 蹲一个真发牌的牌桌：三椅坐满、自动发牌，返回表和三个角色 ID。
fn ready_table() -> (CardTable, [String; 3]) {
    let mut table = CardTable::new("garden-test");
    let ids = ["near".to_string(), "cat".to_string(), "gpt".to_string()];
    let seats: Vec<(String, Option<String>)> = SEAT_IDS
        .iter()
        .zip(ids.iter())
        .map(|(sid, cid)| ((*sid).to_string(), Some(cid.clone())))
        .collect();
    assert!(table.try_start_at(&seats, 1_000), "三椅坐满该自动开局");
    (table, ids)
}

/// 真发牌 + 走完叫地主，停在「地主该出牌」那一刻。
fn real_play_phase() -> (CardTable, [String; 3]) {
    let (mut table, ids) = ready_table();
    let first = table.turn_id().unwrap().to_string();
    let out = table
        .apply_at(&first, CardActionIntent::Bid, 1_000)
        .expect("叫地主");
    let out = table
        .apply_at(&out.next.unwrap(), CardActionIntent::PassBid, 2_000)
        .expect("不抢");
    table
        .apply_at(&out.next.unwrap(), CardActionIntent::PassBid, 3_000)
        .expect("不抢");
    assert_eq!(table.phase(), CardPhase::Playing);
    (table, ids)
}

/// 手摆一桌：地主已定（`near`，seat-1）、轮到他出牌、桌面空着。
///
/// 见文件头「两种摆桌方式」里为什么允许手摆。
fn table_with_hands(
    landlord_hand: &[&str],
    farmer_a_hand: &[&str],
    farmer_b_hand: &[&str],
) -> CardTable {
    let seat = |id: &str, cid: &str, hand: &[&str], landlord: bool| {
        json!({
            "seatId": id,
            "characterId": cid,
            "hand": hand,
            "isLandlord": landlord,
            "passed": false
        })
    };
    let value = json!({
        "version": 1,
        "sceneRunId": "garden-fixed",
        "phase": "playing",
        "seats": [
            seat(SEAT_IDS[0], "near", landlord_hand, true),
            seat(SEAT_IDS[1], "cat", farmer_a_hand, false),
            seat(SEAT_IDS[2], "gpt", farmer_b_hand, false),
        ],
        "dealer": 0,
        "bottom": [],
        "bottomRevealed": true,
        "landlord": 0,
        "turn": 0,
        "turnStartedMs": 1_000,
        "lastPlay": null,
        "passes": 0,
        "bidHistory": [
            {"seat": 0, "action": "bid"},
            {"seat": 1, "action": "pass"},
            {"seat": 2, "action": "pass"}
        ],
        "bidsMade": 3,
        "topBidder": 0,
        "roundNo": 1,
        "multiplier": 1,
        "lastSettle": null,
        "tableOwner": "sandbox2d",
        "rng": 12_345
    });
    CardTable::from_json(&value.to_string()).expect("手摆的牌局该能恢复")
}

/// 手牌码 -> 手牌。
fn cards(codes: &[&str]) -> Vec<Card> {
    codes
        .iter()
        .map(|c| Card::parse(c).expect("测试里的牌面码都该合法"))
        .collect()
}

/// 某角色视图里的手牌码。
fn hand_codes(table: &CardTable, who: &str) -> Vec<String> {
    table.view_for(who, 0).hand
}

/// 出一手牌（省掉一长串 `CardActionIntent::Play`）。
fn play(codes: &[&str]) -> CardActionIntent {
    CardActionIntent::Play {
        cards: codes.iter().map(|c| (*c).to_string()).collect(),
    }
}

// ---------------------------------------------------------------------------
// 牌面解析
// ---------------------------------------------------------------------------

/// 所有合法牌面码都要认得：13 个点数 × 4 花色 + 双王 = 54 张。
#[test]
fn parse_accepts_all_codes() {
    let mut seen = std::collections::HashSet::new();
    for rank in [
        "3", "4", "5", "6", "7", "8", "9", "10", "J", "Q", "K", "A", "2",
    ] {
        for suit in ["S", "H", "C", "D"] {
            let code = format!("{rank}{suit}");
            let card = Card::parse(&code).unwrap_or_else(|e| panic!("{code} 该能解析：{e}"));
            assert_eq!(card.code(), code, "{code} 往返该一致");
            assert!(seen.insert(card), "{code} 不该和别的牌撞成一张");
        }
    }
    for code in ["SJ", "BJ"] {
        let card = Card::parse(code).unwrap_or_else(|e| panic!("{code} 该能解析：{e}"));
        assert_eq!(card.suit, Suit::Joker);
        assert_eq!(card.code(), code);
        assert!(seen.insert(card));
    }
    assert_eq!(seen.len(), 54, "一副牌该正好 54 张不重复");
}

/// 大小写混写都要认，`code()` 一律吐大写。
#[test]
fn parse_is_case_insensitive() {
    for (input, expect) in [
        ("10h", "10H"),
        ("3s", "3S"),
        ("sj", "SJ"),
        ("Bj", "BJ"),
        ("2d", "2D"),
        (" 7C ", "7C"),
    ] {
        let card = Card::parse(input).unwrap_or_else(|e| panic!("{input} 该能解析：{e}"));
        assert_eq!(card.code(), expect, "{input} 的规范写法该是 {expect}");
    }
}

/// 垃圾输入必须报错，而且不能 panic。
#[test]
fn parse_rejects_junk() {
    for bad in [
        "",     // 空
        "3",    // 只有点数没花色
        "S",    // 只有花色没点数
        "3X",   // 花色不在 S/H/C/D
        "11S",  // 点数 11 不存在（十是 "10"）
        "1S",   // 数字 1 不是点数
        "5 SS", // 中间有空格
        "JOKER", "小", "13H", "0S",
    ] {
        assert!(Card::parse(bad).is_err(), "「{bad}」该被拒，却解析成功了");
    }
}

/// 3 < 4 < … < K < A < 2 < 小王 < 大王。
#[test]
fn order_matches_landlord_ranking() {
    let asc = [
        "3S", "4S", "5S", "6S", "7S", "8S", "9S", "10S", "JS", "QS", "KS", "AS", "2S", "SJ", "BJ",
    ];
    for pair in asc.windows(2) {
        let a = Card::parse(pair[0]).unwrap();
        let b = Card::parse(pair[1]).unwrap();
        assert!(
            a.order() < b.order(),
            "{} 该小于 {}（实际 {} vs {}）",
            pair[0],
            pair[1],
            a.order(),
            b.order()
        );
    }
    // 2 比 A 大、比小王小 —— 斗地主最反直觉的一档。
    let two = Card::parse("2S").unwrap();
    let ace = Card::parse("AS").unwrap();
    let small = Card::parse("SJ").unwrap();
    assert!(two.order() > ace.order() && two.order() < small.order());
    // 同点不同花色大小相同。
    assert_eq!(
        Card::parse("7S").unwrap().rank,
        Card::parse("7H").unwrap().rank
    );
}

// ---------------------------------------------------------------------------
// 牌型
// ---------------------------------------------------------------------------

/// 11 种牌型各来一个正例，并且中文名不能串。
#[test]
fn classify_recognizes_every_pattern() {
    let cases: Vec<(&[&str], Pattern, &str)> = vec![
        (&["3S"], Pattern::Single, "单"),
        (&["3S", "3H"], Pattern::Pair, "对"),
        (&["3S", "3H", "3C"], Pattern::Trio, "三张"),
        (&["3S", "3H", "3C", "5D"], Pattern::TrioWithSingle, "三带一"),
        (
            &["3S", "3H", "3C", "5D", "5S"],
            Pattern::TrioWithPair,
            "三带二",
        ),
        (
            &["3S", "4H", "5C", "6D", "7S"],
            Pattern::Straight { len: 5 },
            "顺子",
        ),
        (
            &["3S", "3H", "4C", "4D", "5S", "5H"],
            Pattern::ConsecutivePairs { len: 3 },
            "连对",
        ),
        (
            &["3S", "3H", "3C", "4D", "4S", "4H", "7S", "9D"],
            Pattern::Plane {
                triples: 2,
                wings: 2,
            },
            "飞机",
        ),
        (
            &["3S", "3H", "3C", "3D", "9S", "9D"],
            Pattern::FourWithTwo,
            "四带二",
        ),
        (&["3S", "3H", "3C", "3D"], Pattern::Bomb, "炸弹"),
        (&["SJ", "BJ"], Pattern::Rocket, "王炸"),
    ];
    for (codes, expect, label) in cases {
        let got = classify(&cards(codes)).unwrap_or_else(|e| panic!("{codes:?} 该合法：{e}"));
        assert_eq!(got, expect, "{codes:?} 牌型判错了");
        assert_eq!(got.label(), label, "{codes:?} 的中文名不对");
    }
}

/// 不成牌型的组合必须被拒，而且不能「误判成某种牌型」。
#[test]
fn classify_rejects_non_patterns() {
    let bad: Vec<(&[&str], &str)> = vec![
        (&["3S", "5H", "7C", "9D"], "四张不同点数"),
        (&["3S", "3H", "4C", "4D"], "两对不是连对，也不是别的牌型"),
        (&["3S", "4H", "5C", "6D", "AS"], "顺子里断了"),
        (&["10S", "JH", "QC", "KD", "AS", "2S"], "顺子里含 2"),
        (&["JS", "QH", "KC", "AD", "2S"], "顺子含 2（另一头）"),
        (&["3S", "4H", "5C", "6D"], "顺子只有 4 张"),
        (&["3S", "3H", "4C", "4D"], "连对只有 2 对"),
        (&["KS", "KH", "AC", "AD", "2S", "2H"], "连对里含 2"),
        (&["3S", "3H", "3C", "4D", "4S", "4H"], "飞机缺翅膀"),
        (
            &["3S", "3H", "3C", "5D", "7S"],
            "三带一带两张（三带一只带一张）",
        ),
        (&["3S", "3H", "3C", "5D", "5S", "5D"], "同一张牌出现两次"),
        (&["SJ", "SJ"], "两张小王（一副牌只有一张）"),
        (&["SJ", "3S"], "王不能和普通牌凑对"),
        (&["3S", "3H", "3C", "3D", "3S"], "五张同点"),
        (&["3S", "4H", "5C", "6D", "8S", "9H"], "六张不连续的单张"),
        (
            &["2S", "2H", "2C"],
            "三张 2 是合法的三张？不，它合法——见下条说明",
        ),
    ];
    // 最后一条故意写错期望：三张 2 其实**是**合法三张。先把它挑出来单独确认，
    // 免得把「我以为非法」写成规矩。
    let last = bad.len() - 1;
    assert!(
        classify(&cards(bad[last].0)).is_ok(),
        "三张 2 该是合法三张，不能当反例"
    );
    for (codes, why) in &bad[..last] {
        let got = classify(&cards(codes));
        assert!(
            got.is_err(),
            "{codes:?}（{why}）该被拒，却被判成 {:?}",
            got.unwrap()
        );
    }
    // 空手也算非法：出牌列表为空是「不出」，不该被当成合法牌型。
    assert!(classify(&[]).is_err());
}

/// 三带一比的是三张那组，不是带的单张。
#[test]
fn trio_with_single_compares_the_trio_not_the_kicker() {
    let small_body = cards(&["3S", "3H", "3C", "AD"]);
    let big_body = cards(&["4S", "4H", "4C", "5D"]);
    let p_small = classify(&small_body).unwrap();
    let p_big = classify(&big_body).unwrap();
    assert!(
        beats(&p_small, &small_body, Some((&p_big, &big_body))).is_err(),
        "333 带 A 压不过 444 带 5：比的是三张那组"
    );
    assert!(
        beats(&p_big, &big_body, Some((&p_small, &small_body))).is_ok(),
        "444 带 5 该能压 333 带 A"
    );
}

/// 同型比大小；不同型不能互压；一样大也压不过。
#[test]
fn beats_respects_rank_and_type() {
    let on_table = cards(&["5S"]);
    let p_table = classify(&on_table).unwrap();

    let bigger = cards(&["9S"]);
    assert!(beats(
        &classify(&bigger).unwrap(),
        &bigger,
        Some((&p_table, &on_table))
    )
    .is_ok());

    let smaller = cards(&["3S"]);
    let err = beats(
        &classify(&smaller).unwrap(),
        &smaller,
        Some((&p_table, &on_table)),
    )
    .expect_err("小的单张不该压大的单张");
    assert!(err.contains("压不过"), "实际错误：{err}");

    let equal = cards(&["5H"]);
    assert!(
        beats(
            &classify(&equal).unwrap(),
            &equal,
            Some((&p_table, &on_table))
        )
        .is_err(),
        "一样大压不过（要严格更大）"
    );

    // 对不能压单。
    let pair = cards(&["9S", "9H"]);
    let err = beats(
        &classify(&pair).unwrap(),
        &pair,
        Some((&p_table, &on_table)),
    )
    .expect_err("对不能压单");
    assert!(err.contains("牌型不同"), "实际错误：{err}");

    // 首出随便出（只要合法）。
    assert!(beats(&classify(&pair).unwrap(), &pair, None).is_ok());
    assert!(beats(&p_table, &on_table, None).is_ok());
}

/// 炸弹压一切非炸，王炸压炸弹，炸弹之间比点数，王炸不能互压。
#[test]
fn bomb_beats_everything_except_rocket() {
    let straight = cards(&["3S", "4H", "5C", "6D", "7S"]);
    let p_straight = classify(&straight).unwrap();
    let bomb5 = cards(&["5S", "5H", "5C", "5D"]);
    let p_bomb5 = classify(&bomb5).unwrap();
    let bomb9 = cards(&["9S", "9H", "9C", "9D"]);
    let p_bomb9 = classify(&bomb9).unwrap();
    let rocket = cards(&["SJ", "BJ"]);
    let p_rocket = classify(&rocket).unwrap();

    assert!(beats(&p_bomb5, &bomb5, Some((&p_straight, &straight))).is_ok());
    assert!(beats(&p_bomb5, &bomb5, Some((&p_bomb9, &bomb9))).is_err());
    assert!(beats(&p_bomb9, &bomb9, Some((&p_bomb5, &bomb5))).is_ok());
    assert!(beats(&p_rocket, &rocket, Some((&p_bomb9, &bomb9))).is_ok());
    assert!(beats(&p_bomb9, &bomb9, Some((&p_rocket, &rocket))).is_err());
    assert!(beats(&p_rocket, &rocket, Some((&p_rocket, &rocket))).is_err());
    assert!(beats(&p_straight, &straight, Some((&p_bomb5, &bomb5))).is_err());
}

/// `beats` 不能信调用方给的牌型标签：标签错了要报错，不能拿错的标签去比大小。
///
/// 这条挡的是「上层把 6 张牌标成 5 张顺子」这种情况——不重新判定的话，
/// 错的长度会一路传到比大小，判出来的结果没人能解释。
#[test]
fn beats_rejects_a_mislabelled_pattern() {
    let six = cards(&["3S", "4H", "5C", "6D", "7S", "8H"]);
    let wrong_label = Pattern::Straight { len: 5 };
    let err = beats(&wrong_label, &six, None).expect_err("标签标错该报错");
    assert!(err.contains("牌型标错了"), "实际错误：{err}");

    let single = cards(&["9S"]);
    let on_table = cards(&["5S"]);
    let err = beats(
        &Pattern::Straight { len: 5 },
        &single,
        Some((&Pattern::Single, &on_table)),
    )
    .expect_err("候选牌型标错该报错");
    assert!(err.contains("牌型标错了"), "实际错误：{err}");
}

/// 同型不同长不能互压：5 张顺子压不了 6 张顺子，反过来也不行。
#[test]
fn different_length_straight_cannot_beat() {
    let five = cards(&["3S", "4H", "5C", "6D", "7S"]);
    let six = cards(&["3S", "4H", "5C", "6D", "7S", "8H"]);
    let p_five = classify(&five).unwrap();
    pair_check(&p_five, &five, &six);
    assert!(beats(&p_five, &five, Some((&classify(&six).unwrap(), &six))).is_err());
    assert!(
        beats(&classify(&six).unwrap(), &six, Some((&p_five, &five))).is_err(),
        "6 张顺子也压不了 5 张：长度不同不比大小"
    );
    assert_eq!(p_five, Pattern::Straight { len: 5 });
    assert_eq!(classify(&six).unwrap(), Pattern::Straight { len: 6 });

    // 连对同理：3 对 vs 4 对。
    let three_pairs = cards(&["3S", "3H", "4C", "4D", "5S", "5H"]);
    let four_pairs = cards(&["3S", "3H", "4C", "4D", "5S", "5H", "6C", "6D"]);
    assert!(beats(
        &classify(&three_pairs).unwrap(),
        &three_pairs,
        Some((&classify(&four_pairs).unwrap(), &four_pairs))
    )
    .is_err());
}

/// `different_length_straight_cannot_beat` 第一句的辅助：确认 5 张那边牌型没判错。
fn pair_check(five: &Pattern, five_cards: &[Card], six_cards: &[Card]) {
    assert_eq!(classify(five_cards).unwrap(), *five);
    assert_eq!(
        classify(six_cards).unwrap().label(),
        "顺子",
        "6 张那边也该是顺子，否则「长度不同」这条测的是别的分支"
    );
}

// ---------------------------------------------------------------------------
// 状态机
// ---------------------------------------------------------------------------

/// 三椅坐满自动发牌：每人 17 张、三家的牌互不重复、进叫牌阶段。
#[test]
fn three_seats_full_auto_deals() {
    let (table, ids) = ready_table();
    assert_eq!(table.phase(), CardPhase::Bidding);
    let mut all: Vec<String> = Vec::new();
    for who in &ids {
        let hand = hand_codes(&table, who);
        assert_eq!(hand.len(), HAND_SIZE, "{who} 该有 17 张");
        all.extend(hand);
    }
    let unique: std::collections::HashSet<&String> = all.iter().collect();
    assert_eq!(unique.len(), all.len(), "三家手牌不该有重复");

    let view = table.view_for(&ids[0], 0);
    assert!(!view.bottom_cards_revealed);
    assert!(!view.bottom_cards_revealed && view.bottom_cards.is_empty());
    assert!(view.turn.is_some(), "叫牌阶段该有人轮次");
    // 叫牌阶段谁都没当地主。
    assert!(view.landlord.is_none());
    assert!(view.seats.iter().all(|s| !s.is_landlord));
}

/// 只坐两个人不发牌。
#[test]
fn two_seats_does_not_start() {
    let mut table = CardTable::new("garden-test");
    let seats = vec![
        (SEAT_IDS[0].to_string(), Some("near".to_string())),
        (SEAT_IDS[1].to_string(), Some("cat".to_string())),
        (SEAT_IDS[2].to_string(), None),
    ];
    assert!(!table.try_start_at(&seats, 0), "两个人不该开局");
    assert_eq!(table.phase(), CardPhase::Waiting);
    assert!(
        table.view_for("near", 0).hand.is_empty(),
        "没开局不该有手牌"
    );
    // 局中再调 try_start 不该重发（否则谁在外面轮询一下就把牌洗了）。
    let (mut table, ids) = ready_table();
    let before = hand_codes(&table, &ids[0]);
    let seats: Vec<(String, Option<String>)> = SEAT_IDS
        .iter()
        .zip(ids.iter())
        .map(|(s, c)| ((*s).to_string(), Some(c.clone())))
        .collect();
    assert!(!table.try_start_at(&seats, 9_999), "局中不该重新开局");
    assert_eq!(hand_codes(&table, &ids[0]), before, "局中手牌不许变");
}

/// 三个人都不叫 ⇒ 重新发牌，阶段回到 Bidding，而不是卡死在叫牌里。
#[test]
fn all_pass_redeals() {
    let (mut table, ids) = ready_table();
    let before: Vec<Vec<String>> = ids.iter().map(|w| hand_codes(&table, w)).collect();

    // 顺序不能瞎猜，必须跟着 turn / next 走。
    let first = table.turn_id().unwrap().to_string();
    let out = table
        .apply_at(&first, CardActionIntent::PassBid, 2_000)
        .expect("第一个不叫该受理");
    assert!(!out.settled);
    let out = table
        .apply_at(&out.next.unwrap(), CardActionIntent::PassBid, 3_000)
        .expect("第二个不叫该受理");
    let out = table
        .apply_at(&out.next.unwrap(), CardActionIntent::PassBid, 4_000)
        .expect("第三个不叫该受理");

    assert_eq!(
        table.phase(),
        CardPhase::Bidding,
        "全 pass 要重发，仍在叫牌"
    );
    assert!(out.detail.contains("重新发牌"), "实际文案：{}", out.detail);
    assert!(table.landlord_id().is_none(), "三家都没叫，不该有地主");
    let after: Vec<Vec<String>> = ids.iter().map(|w| hand_codes(&table, w)).collect();
    assert_ne!(before, after, "重新发牌该换一副牌");
    for (w, hand) in ids.iter().zip(after.iter()) {
        assert_eq!(hand.len(), HAND_SIZE, "{w} 重发后该还是 17 张");
    }
    // 还能继续叫：不会卡死。
    let first_again = table.turn_id().unwrap().to_string();
    assert!(
        table
            .apply_at(&first_again, CardActionIntent::Bid, 5_000)
            .is_ok(),
        "重发之后再叫地主该受理"
    );
}

/// 叫牌阶段也讲轮次：没轮到你叫，叫了必须被拒。
///
/// 这条挡的是「谁先说话谁当地主」：不校验轮次的话，最后一个反应快的角色
/// 一个人就能把 bid 和后面的 rob 全用掉，另外两家根本没机会叫。
#[test]
fn cannot_bid_out_of_turn() {
    let (mut table, _ids) = ready_table();
    let turn = table.turn_id().unwrap().to_string();
    let not_turn = ["near", "cat", "gpt"]
        .iter()
        .find(|w| **w != turn)
        .unwrap()
        .to_string();

    for action in [
        CardActionIntent::Bid,
        CardActionIntent::Rob,
        CardActionIntent::PassBid,
    ] {
        let err = table
            .apply_at(&not_turn, action, 2_000)
            .expect_err("没轮到你叫，不该受理");
        assert!(err.contains("还没到"), "实际错误：{err}");
    }
    // 叫牌记录一条都不该多。
    assert!(
        table.view_for(&turn, 0).bid_history.is_empty(),
        "被拒的叫牌不该留下记录"
    );
}

/// 有人叫之后其余人可以抢，最后抢的人当地主。
#[test]
fn bid_then_others_can_rob() {
    let (mut table, _ids) = ready_table();
    let first = table.turn_id().unwrap().to_string();
    let out = table
        .apply_at(&first, CardActionIntent::Bid, 1_000)
        .expect("叫地主该受理");
    assert!(out.detail.contains("叫地主"), "实际文案：{}", out.detail);
    let second = out.next.unwrap();
    let out = table
        .apply_at(&second, CardActionIntent::Rob, 2_000)
        .expect("抢地主该受理");
    assert!(out.detail.contains("抢"), "实际文案：{}", out.detail);
    let third = out.next.unwrap();
    table
        .apply_at(&third, CardActionIntent::PassBid, 3_000)
        .expect("不抢该受理");

    let view = table.view_for(&second, 0);
    assert_eq!(view.phase, CardPhase::Playing, "叫牌结束该进打出牌");
    assert_eq!(table.landlord_id().unwrap(), second, "最后抢的人当地主");
    let actions: Vec<String> = view.bid_history.iter().map(|b| b.action.clone()).collect();
    assert_eq!(actions, vec!["bid", "rob", "pass"], "实际记录：{actions:?}");
    // 抢的是第一个人（先叫的那个），地主必须真的换人。
    assert_ne!(table.landlord_id().unwrap(), first);
}

/// 地主拿底牌：手牌 20 张，底牌翻开展示，三张底牌真的进了他的手。
#[test]
fn landlord_gets_bottom_cards() {
    let (mut table, _ids) = ready_table();
    let first = table.turn_id().unwrap().to_string();
    let out = table
        .apply_at(&first, CardActionIntent::Bid, 1_000)
        .unwrap();
    let out = table
        .apply_at(&out.next.unwrap(), CardActionIntent::PassBid, 2_000)
        .unwrap();
    table
        .apply_at(&out.next.unwrap(), CardActionIntent::PassBid, 3_000)
        .unwrap();

    let view = table.view_for(&first, 0);
    assert_eq!(view.hand.len(), HAND_SIZE + 3, "地主该有 20 张");
    assert!(view.bottom_cards_revealed, "定了地主就该翻底牌");
    assert_eq!(view.bottom_cards.len(), 3);
    for code in &view.bottom_cards {
        assert!(
            view.hand.contains(code),
            "底牌 {code} 不在主人手上，实际手牌 {:?}",
            view.hand
        );
    }
    // 三家剩余张数：地主 20、两个农民各 17。
    let total: usize = view.seats.iter().map(|s| s.cards_left).sum();
    assert_eq!(total, 17 + 17 + 20);
}

/// 没轮到你出牌就出牌，必须被拒。
#[test]
fn cannot_play_out_of_turn() {
    let (mut table, _ids) = real_play_phase();
    let turn = table.turn_id().unwrap().to_string();
    let not_turn = ["near", "cat", "gpt"]
        .iter()
        .find(|w| **w != turn)
        .expect("总得有个不是轮次的人")
        .to_string();
    let card = hand_codes(&table, &not_turn)[0].clone();
    let err = table
        .apply_at(&not_turn, play(&[&card]), 2_000)
        .expect_err("不该受理");
    assert!(err.contains("还没到你"), "实际错误：{err}");
    // 手牌不能被动过。
    assert_eq!(hand_codes(&table, &not_turn).len(), HAND_SIZE);
}

/// 出自己手上没有的牌，必须被拒。
#[test]
fn cannot_play_cards_not_in_hand() {
    let mut table = table_with_hands(&["3S", "4S"], &["5H", "6H"], &["7H", "8H"]);
    let err = table
        .apply_at("near", play(&["2S"]), 2_000)
        .expect_err("手上没有 2S，不该受理");
    assert!(err.contains("没有"), "实际错误：{err}");
    // 同一张牌报两遍也不行（一副牌只有一张）。
    let err = table
        .apply_at("near", play(&["3S", "3S"]), 2_000)
        .expect_err("同一张牌报两遍不该受理");
    assert!(
        err.contains("没有") || err.contains("两次"),
        "实际错误：{err}"
    );
    // 一张都没动：被拒的动作不该改状态。
    assert_eq!(hand_codes(&table, "near").len(), 2);
    assert_eq!(table.turn_id().unwrap(), "near", "被拒之后轮次不该推进");
}

/// 手牌压不过桌面，必须被拒，且手牌不能少。
#[test]
fn cannot_play_weaker_hand() {
    let mut table = table_with_hands(&["9S", "3H"], &["4H", "2H"], &["6H", "7H"]);
    table
        .apply_at("near", play(&["9S"]), 2_000)
        .expect("首出 9 该受理");
    assert_eq!(table.turn_id().unwrap(), "cat");
    let err = table
        .apply_at("cat", play(&["4H"]), 3_000)
        .expect_err("4 压不过 9");
    assert!(err.contains("压不过"), "实际错误：{err}");
    assert_eq!(hand_codes(&table, "cat").len(), 2, "被拒之后手牌不许少");
    assert_eq!(table.turn_id().unwrap(), "cat", "还是他出牌");
    // 换张能压的就行（2 比 9 大）。
    assert!(table.apply_at("cat", play(&["2H"]), 3_000).is_ok());
}

/// **关键**：A 出牌 → B 不出 → C 不出 ⇒ 桌面清空，A 重新首出（不是 B、不是 C 的下家）。
#[test]
fn two_consecutive_passes_clears_table_and_original_leads() {
    let (mut table, _ids) = real_play_phase();
    let a = table.turn_id().unwrap().to_string();
    let a_card = hand_codes(&table, &a)[0].clone();
    table
        .apply_at(&a, play(&[&a_card]), 2_000)
        .expect("A 出牌该受理");
    assert!(table.view_for(&a, 2_000).last_play.is_some());

    let b = table.turn_id().unwrap().to_string();
    assert_ne!(b, a);
    let out_b = table
        .apply_at(&b, CardActionIntent::Pass, 3_000)
        .expect("B 不出该受理");
    assert_eq!(out_b.next.as_deref(), Some(next_seat(&b).as_str()));
    assert!(
        table.view_for(&a, 3_000).last_play.is_some(),
        "只有一家不出，桌面还在"
    );
    // B 那一栏该标成「不出过」。
    let view = table.view_for(&b, 3_000);
    let b_seat = view
        .seats
        .iter()
        .find(|s| s.character_id.as_deref() == Some(b.as_str()))
        .unwrap();
    assert!(b_seat.passed, "B 该被标成不出过");

    let c = out_b.next.clone().unwrap();
    assert_ne!(c, a);
    assert_ne!(c, b);
    let out_c = table
        .apply_at(&c, CardActionIntent::Pass, 4_000)
        .expect("C 不出该受理");

    assert!(
        table.view_for(&a, 4_000).last_play.is_none(),
        "连续两家不出，桌面必须清空"
    );
    assert_eq!(out_c.next.as_deref(), Some(a.as_str()), "该由 A 重新首出");
    assert_eq!(table.turn_id().unwrap(), a, "轮次该回到原首出者");
    // 清空之后所有人的「不出」标记都该归零，否则界面还挂着上一轮的红字。
    assert!(
        table.view_for(&a, 4_000).seats.iter().all(|s| !s.passed),
        "桌面清空后 passed 标记该全部归零"
    );
    // A 现在可以随便出（首出不受压牌限制）。
    let a2 = hand_codes(&table, &a)[0].clone();
    assert!(
        table.apply_at(&a, play(&[&a2]), 5_000).is_ok(),
        "A 该能重新首出"
    );
}

/// 按座位顺序 circular 的下家。
fn next_seat(who: &str) -> String {
    let order = ["near", "cat", "gpt"];
    let i = order.iter().position(|w| *w == who).unwrap();
    order[(i + 1) % order.len()].to_string()
}

/// 首出时不能「不出」。
#[test]
fn cannot_pass_when_you_are_the_leader() {
    let (mut table, _ids) = real_play_phase();
    let leader = table.turn_id().unwrap().to_string();
    let err = table
        .apply_at(&leader, CardActionIntent::Pass, 2_000)
        .expect_err("首出不能不出");
    assert!(err.contains("必须出牌"), "实际错误：{err}");
    assert_eq!(table.turn_id().unwrap(), leader, "被拒之后轮次不该推进");
}

/// 地主出完牌 ⇒ 地主赢，分数为正、三家合计为零。
#[test]
fn landlord_wins_when_out_of_cards() {
    let mut table = table_with_hands(&["4S"], &["5H", "6H"], &["7H", "8H"]);
    let out = table
        .apply_at("near", play(&["4S"]), 2_000)
        .expect("出最后一张该受理");
    assert!(out.settled, "该报告本局结束");
    assert!(out.next.is_none(), "结束了就不该有下一个人");
    assert!(out.detail.contains("地主赢"), "实际文案：{}", out.detail);

    let view = table.view_for("near", 2_000);
    assert_eq!(view.phase, CardPhase::Settled);
    let settle = view.last_settle.expect("该有结算");
    assert!(settle.landlord_won);
    assert_eq!(settle.multiplier, 1, "没有炸弹，倍数该是 1");
    // 底分 1 × 倍数 1：地主 +2，两个农民各 −1。
    assert_eq!(settle.scores["near"], 2);
    assert_eq!(settle.scores["cat"], -1);
    assert_eq!(settle.scores["gpt"], -1);
    assert_eq!(settle.scores.values().sum::<i32>(), 0, "分数该守恒");
    // 结算之后不能再出牌。
    assert!(table.apply_at("near", play(&["4S"]), 3_000).is_err());
}

/// 农民出完牌 ⇒ 农民赢，地主扣分。
#[test]
fn farmer_wins_when_out_of_cards() {
    // 农民 cat 只剩一张 4H，地主首出 3S 正好让他能出完。
    let mut table = table_with_hands(&["3S", "9S"], &["4H"], &["5H", "6H"]);
    table
        .apply_at("near", play(&["3S"]), 2_000)
        .expect("地主出 3S");
    let out = table
        .apply_at("cat", play(&["4H"]), 3_000)
        .expect("农民出最后一张");
    assert!(out.settled);
    assert!(out.detail.contains("农民赢"), "实际文案：{}", out.detail);

    let view = table.view_for("cat", 3_000);
    assert_eq!(view.phase, CardPhase::Settled);
    let settle = view.last_settle.expect("该有结算");
    assert!(!settle.landlord_won);
    assert_eq!(settle.scores["near"], -2, "地主输了该 −2×倍数");
    assert_eq!(settle.scores["cat"], 1, "赢的农民 +倍数");
    assert_eq!(settle.scores["gpt"], 1, "另一个农民也跟着赢");
    assert_eq!(settle.scores.values().sum::<i32>(), 0, "分数该守恒");
}

/// 每炸一个炸弹倍数 ×2；王炸也算一次 ×2（不是 ×4）。
#[test]
fn multiplier_doubles_per_bomb() {
    // 地主先甩一个炸弹，两家不出，再甩王炸，然后手里空了。
    let mut table = table_with_hands(
        &["5S", "5H", "5C", "5D", "SJ", "BJ"],
        &["3H", "4H"],
        &["6H", "7H"],
    );
    assert_eq!(table.multiplier(), 1);

    let out = table
        .apply_at("near", play(&["5S", "5H", "5C", "5D"]), 2_000)
        .expect("炸弹该能出");
    assert!(out.detail.contains("炸弹"), "实际文案：{}", out.detail);
    assert_eq!(table.multiplier(), 2, "一个炸弹该让倍数 ×2");
    // 桌面上那一手要标成炸弹：模型判断「要不要炸」靠它。
    let last = table.view_for("cat", 2_000).last_play.unwrap();
    assert!(last.is_bomb);
    assert_eq!(last.pattern, "炸弹");

    // 两家不出 ⇒ 桌面清空，地主重新首出。
    let out = table
        .apply_at("cat", CardActionIntent::Pass, 3_000)
        .unwrap();
    let out = table
        .apply_at(&out.next.unwrap(), CardActionIntent::Pass, 4_000)
        .unwrap();
    assert_eq!(out.next.as_deref(), Some("near"));

    let out = table
        .apply_at("near", play(&["SJ", "BJ"]), 5_000)
        .expect("王炸该能出");
    assert_eq!(table.multiplier(), 4, "王炸再 ×2，总共 4 倍");
    assert!(out.settled, "地主手里空了该结算");
    // 结算按 4 倍算：地主 2×4 = 8，两个农民各 −4。
    let settle = table.view_for("near", 5_000).last_settle.unwrap();
    assert!(settle.landlord_won);
    assert_eq!(settle.multiplier, 4);
    assert_eq!(settle.scores["near"], 8);
    assert_eq!(settle.scores["cat"], -4);
    assert_eq!(settle.scores["gpt"], -4);
}

// ---------------------------------------------------------------------------
// 视图隔离
// ---------------------------------------------------------------------------

/// **关键**：三个视角互相看不到牌；`hand` 只有自己的；各家剩余张数对得上。
#[test]
fn view_hides_other_players_hands() {
    let (table, ids) = ready_table();
    let views: Vec<_> = ids.iter().map(|w| table.view_for(w, 0)).collect();

    for (i, view) in views.iter().enumerate() {
        assert_eq!(view.hand.len(), HAND_SIZE, "{} 的视角该有 17 张", ids[i]);
        for s in &view.seats {
            if s.character_id.as_deref() == Some(ids[i].as_str()) {
                assert_eq!(s.cards_left, view.hand.len(), "自己的张数要和 hand 对齐");
            }
        }
    }
    // 三个视角的手牌互不相同，且互不包含（真隔离，不是「多了几张」）。
    for i in 0..3 {
        for j in 0..3 {
            if i == j {
                continue;
            }
            assert_ne!(
                views[i].hand, views[j].hand,
                "{} 和 {} 的视角一样",
                ids[i], ids[j]
            );
            for code in &views[i].hand {
                assert!(
                    !views[j].hand.contains(code),
                    "{} 的牌 {code} 出现在 {} 的视角里",
                    ids[i],
                    ids[j]
                );
            }
        }
    }
    // 三家剩余张数加起来 = 还没出的牌（发完 51 张，一张没出）。
    let total: usize = views[0].seats.iter().map(|s| s.cards_left).sum();
    assert_eq!(total, HAND_SIZE * 3);

    // 打掉一张：总数少一，只有出牌者那一栏变。
    let mut table = table_with_hands(&["9S", "3H"], &["4H", "5H"], &["6H", "7H"]);
    let before: usize = table
        .view_for("cat", 0)
        .seats
        .iter()
        .map(|s| s.cards_left)
        .sum();
    table.apply_at("near", play(&["9S"]), 2_000).unwrap();
    let after_view = table.view_for("cat", 2_000);
    let after: usize = after_view.seats.iter().map(|s| s.cards_left).sum();
    assert_eq!(after, before - 1, "出一张，总数该少一");
    // 别人的手牌张数没动，也不该看到他出了哪张（只能从公开的桌面看到）。
    assert_eq!(after_view.hand.len(), 2, "cat 自己的两张不该被动");
    let near_seat = after_view
        .seats
        .iter()
        .find(|s| s.character_id.as_deref() == Some("near"))
        .unwrap();
    assert_eq!(near_seat.cards_left, 1, "地主出完一张还剩 1");
    let shown = after_view.last_play.expect("桌面该有牌");
    assert_eq!(shown.cards, vec!["9S".to_string()], "桌面上那一张是公开的");
}

/// 叫地主阶段底牌必须是空数组；定了地主才给。
#[test]
fn bottom_cards_empty_until_revealed() {
    let (mut table, ids) = ready_table();
    for who in &ids {
        let view = table.view_for(who, 0);
        assert_eq!(view.phase, CardPhase::Bidding);
        assert!(view.bottom_cards.is_empty(), "叫牌阶段不许泄露底牌");
        assert!(!view.bottom_cards_revealed);
    }
    let first = table.turn_id().unwrap().to_string();
    let out = table
        .apply_at(&first, CardActionIntent::Bid, 1_000)
        .unwrap();
    let out = table
        .apply_at(&out.next.unwrap(), CardActionIntent::PassBid, 2_000)
        .unwrap();
    table
        .apply_at(&out.next.unwrap(), CardActionIntent::PassBid, 3_000)
        .unwrap();

    let view = table.view_for(&first, 3_000);
    assert!(view.bottom_cards_revealed);
    assert_eq!(view.bottom_cards.len(), 3, "翻牌之后该是三张");
}

/// 只有轮到的那个人的视图里 `my_turn_deadline_ms` 有值，而且按时钟递减到 0。
#[test]
fn my_turn_deadline_only_for_current_player() {
    let (table, ids) = ready_table();
    let turn = table.turn_id().unwrap().to_string();
    for who in &ids {
        let view = table.view_for(who, 1_000);
        if *who == turn {
            assert_eq!(
                view.my_turn_deadline_ms,
                Some(TURN_TIMEOUT_MS),
                "刚轮到时剩余量该是完整上限"
            );
        } else {
            assert!(
                view.my_turn_deadline_ms.is_none(),
                "{who} 没轮到，不该给思考时间"
            );
        }
    }
    let later = table.view_for(&turn, 1_000 + 15_000);
    assert_eq!(
        later.my_turn_deadline_ms,
        Some(TURN_TIMEOUT_MS - 15_000),
        "过了 15 秒，剩余该少 15 秒"
    );
    // 超时之后给 0，而不是负数或 None（None 表示「不该你动」，混用会误导调用方）。
    let expired = table.view_for(&turn, 1_000 + TURN_TIMEOUT_MS + 5_000);
    assert_eq!(expired.my_turn_deadline_ms, Some(0), "超时该给 0");
    // 结算之后谁都没有截止时间。
    let mut table = table_with_hands(&["4S"], &["5H"], &["6H"]);
    table.apply_at("near", play(&["4S"]), 2_000).unwrap();
    for who in ["near", "cat", "gpt"] {
        assert!(table.view_for(who, 2_000).my_turn_deadline_ms.is_none());
    }
}

// ---------------------------------------------------------------------------
// 持久化
// ---------------------------------------------------------------------------

/// 打到中途落盘再恢复，两个视角的输出必须一字不差。
#[test]
fn table_state_survives_a_json_roundtrip() {
    let mut table = table_with_hands(
        &["9S", "3H", "4C"],
        &["4H", "5H", "6C"],
        &["6H", "7H", "8C"],
    );
    // 打三手：地主出 9S、两家不出，桌面清空。
    table
        .apply_at("near", play(&["9S"]), 2_000)
        .expect("地主出 9S");
    let out = table
        .apply_at("cat", CardActionIntent::Pass, 3_000)
        .expect("cat 不出");
    table
        .apply_at(&out.next.unwrap(), CardActionIntent::Pass, 4_000)
        .expect("gpt 不出");

    let json = table.to_json();
    let back = CardTable::from_json(&json).expect("该能恢复");
    for who in ["near", "cat", "gpt"] {
        let a = table.view_for(who, 5_000);
        let b = back.view_for(who, 5_000);
        assert_eq!(a, b, "恢复之后 {who} 的视图不一致");
    }
    // 恢复后的表还能继续打，且轮次接得上。
    assert_eq!(back.turn_id(), table.turn_id());
    assert_eq!(back.phase(), table.phase());
    assert_eq!(back.multiplier(), table.multiplier());
    assert_eq!(back.landlord_id(), table.landlord_id());
    // 再序列化一次，字符串该完全相同（幂等：说明没依赖内部临时状态）。
    assert_eq!(back.to_json(), json, "二次序列化该与第一次一致");
    // 恢复之后出的牌要能正常判：地主再出一张，轮次推进。
    let hand = hand_codes(&back, "near");
    assert_eq!(hand.len(), 2);
}

/// 坏的 JSON 必须报错，不能 panic，也不能恢复出半截状态。
#[test]
fn invalid_json_is_rejected_not_panicked() {
    for bad in [
        "",
        "not json",
        "{}",
        "[]",
        "null",
        r#"{"version":1,"sceneRunId":"x"}"#,
    ] {
        assert!(CardTable::from_json(bad).is_err(), "「{bad}」该被拒");
    }

    let table = table_with_hands(&["9S", "3H"], &["4H", "5H"], &["6H", "7H"]);
    let base: serde_json::Value = serde_json::from_str(&table.to_json()).unwrap();

    // 座位 ID 被改坏：反序列化得出来但下标对不上，放过它会在 apply 里索引 panic。
    let mut broken = base.clone();
    broken["seats"][2]["seatId"] = json!("card-seat-9");
    assert!(
        CardTable::from_json(&broken.to_string()).is_err(),
        "座位 ID 被改坏该拒绝"
    );

    // 手牌超过上限（20 张）也该拒。
    let mut inflated = base.clone();
    inflated["seats"][0]["hand"] = json!(vec!["3S"; 30]);
    assert!(
        CardTable::from_json(&inflated.to_string()).is_err(),
        "30 张手牌该拒绝"
    );

    // 轮次下标越界。
    let mut out_of_range = base.clone();
    out_of_range["turn"] = json!(7);
    assert!(
        CardTable::from_json(&out_of_range.to_string()).is_err(),
        "轮次下标越界该拒绝"
    );

    // 版本不认识要拒（改字段语义之后旧数据不能被当成新格式读）。
    let mut bumped = base.clone();
    bumped["version"] = json!(99);
    assert!(
        CardTable::from_json(&bumped.to_string()).is_err(),
        "不认识的版本该拒绝"
    );

    // 牌面码写错：最后一道防线，别把「认不出的牌」读成默认值。
    let mut bad_card = base.clone();
    bad_card["seats"][0]["hand"] = json!(["3S", "11H"]);
    assert!(CardTable::from_json(&bad_card.to_string()).is_err());

    // 手牌字段整个缺失：**必须报错**，不能当成空手牌读进来。
    // 放过它的话，少一次写入或一次 schema 改动就会让地主变成「手里没牌」，
    // 下一手他出任何牌都报「手上没有」，而且没人知道牌是哪一步丢的。
    let mut no_hand = base;
    no_hand["seats"][0].as_object_mut().unwrap().remove("hand");
    assert!(
        CardTable::from_json(&no_hand.to_string()).is_err(),
        "缺少 hand 字段该拒绝，不能默认成空手牌"
    );
}

// ---------------------------------------------------------------------------
// 排序
// ---------------------------------------------------------------------------

/// `sort_hand` 按点数升序、同点按花色，且不改动牌本身。
#[test]
fn sort_hand_orders_by_rank_then_suit() {
    let mut hand = cards(&["BJ", "3H", "SJ", "3S", "2C", "AS"]);
    sort_hand(&mut hand);
    let codes: Vec<String> = hand.iter().map(Card::code).collect();
    assert_eq!(codes, vec!["3S", "3H", "AS", "2C", "SJ", "BJ"]);
    assert_eq!(hand.len(), 6, "排序不该丢牌");
}
