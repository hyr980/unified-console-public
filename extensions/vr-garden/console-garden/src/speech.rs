//! 发言队列：排队、合成、播放、暂缓与停播。
//!
//! 状态机（正常流）：`queued → synthesizing → ready → playing → completed`
//! 分支：`held`（暂缓，保留文本待补说）、`cancelled`（停播/过期）、`failed`（合成或播放失败）。
//!
//! 关键不变量：
//! 1. **一次播放一位。** 同一时刻只能有一个 `Playing`。
//! 2. **同一次发言的音频按 `replyId + chunkIndex` 排序。**
//! 3. **取消后晚到的合成结果不得复活该条。** 合成返回时先核对状态，
//!    已不是 `Synthesizing` 的一律丢弃。
//! 4. **暂缓不丢文本。** 进入 `held` 的发言保留，角色下次有开口机会时能读到。
//!
//! 队列容量满了回 `busy`，由调用方决定是否重试。

use std::collections::VecDeque;

use crate::protocol::{AudioChunk, Reply, ReplyState};

/// 拆出分句 reply_id 的 `(base, 序号)`：`……::s{n}` 且 n 全是数字。不是分句返回 None。
pub fn split_sentence_suffix(reply_id: &str) -> Option<(&str, u32)> {
    let (base, tail) = reply_id.rsplit_once("::s")?;
    if tail.is_empty() || !tail.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    Some((base, tail.parse::<u32>().ok()?))
}

/// 队列操作结果。
#[derive(Debug, Clone, PartialEq)]
pub enum QueueError {
    /// 队列满，回业务忙碌。
    Full { capacity: usize },
    /// 指定发言不存在。
    NotFound(String),
    /// 状态不允许这个操作（例如让已完成的发言再播放）。
    BadState { reply_id: String, state: ReplyState },
}

impl std::fmt::Display for QueueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Full { capacity } => write!(f, "发言队列已满（上限 {capacity}）"),
            Self::NotFound(id) => write!(f, "发言 {id} 不存在"),
            Self::BadState { reply_id, state } => {
                write!(f, "发言 {reply_id} 当前状态 {state:?} 不允许该操作")
            }
        }
    }
}

impl std::error::Error for QueueError {}

/// 发言队列。
///
/// 只维护「轮到谁」的顺序与状态流转；合成和播放本身由外部执行后再回报进来。
#[derive(Debug)]
pub struct SpeechQueue {
    capacity: usize,
    /// 按受理顺序排的待处理队列（queued / held / ready 都在里面，靠状态区分）。
    order: VecDeque<String>,
    replies: std::collections::HashMap<String, Reply>,
    /// 下一个受理顺序号。
    next_order: u64,
    /// 当前正在播的那条。
    playing: Option<String>,
}

impl SpeechQueue {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            order: VecDeque::new(),
            replies: std::collections::HashMap::new(),
            next_order: 0,
            playing: None,
        }
    }

    /// 受理一条新发言，状态置 `Queued`。
    pub fn submit(&mut self, mut reply: Reply) -> Result<Reply, QueueError> {
        // 同一 replyId 重复提交视为幂等：返回已有的，不重复排队。
        if let Some(existing) = self.replies.get(&reply.reply_id) {
            return Ok(existing.clone());
        }
        // 先清掉已终结的条目再判容量。
        //
        // 以前按 `order.len()` 判满，而 `order` 里含已播完/已取消的条目；
        // 清理只在 `sweep()` 里做，那个函数在生产路径上没人调。
        // 结果就是容量按**累计提交次数**算，播完 N 条后再也提交不进来。
        self.sweep();
        if self.pending() >= self.capacity {
            return Err(QueueError::Full {
                capacity: self.capacity,
            });
        }
        reply.order = self.next_order;
        reply.state = ReplyState::Queued;
        self.next_order += 1;
        self.order.push_back(reply.reply_id.clone());
        self.replies.insert(reply.reply_id.clone(), reply.clone());
        Ok(reply)
    }

    /// 还剩几个位置。写请求要先问一句再落库，满了就不该入库。
    pub fn remaining_capacity(&self) -> usize {
        self.capacity.saturating_sub(self.order.len())
    }

    /// 队列上限。拼错误信息用。
    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// 队列是否已满。判据是**在途条数**（未到终态的），
    /// 不是累计提交条数——播完的不能继续占位。
    pub fn is_full(&self) -> bool {
        self.pending() >= self.capacity
    }

    /// 2026-12-17 二轮退修（猫猫 #1506 第3项）：分句首播。把一句回复的文本按自然句末（。！？；!?; 换行）
    /// 切成若干句子；调用方为每句建一条独立 Reply（`<replyId>::s0`, `::s1`…），按序入队即可
    /// 「先合成好的先播」：第 1 句合成完就 Ready→Playing，余句仍在后台 Synthesizing。
    /// 单句不拆；空串返回空表。
    pub fn split_sentences(text: &str) -> Vec<String> {
        let t = text.trim();
        if t.is_empty() {
            return Vec::new();
        }
        let mut out: Vec<String> = Vec::new();
        let mut cur = String::new();
        for ch in t.chars() {
            cur.push(ch);
            let end = matches!(ch, '。' | '！' | '？' | '；' | '!' | '?' | ';' | '\n');
            if end {
                let piece = cur.trim().to_string();
                if !piece.is_empty() {
                    out.push(piece);
                }
                cur.clear();
            }
        }
        let tail = cur.trim().to_string();
        if !tail.is_empty() {
            out.push(tail);
        }
        if out.is_empty() {
            vec![t.to_string()]
        } else {
            out
        }
    }

    /// 取队首待合成的发言，把它推进到 `Synthesizing`。
    ///
    /// 2026-12-17 二轮退修（分句首播）：同一组句子 `<base>::s0, ::s1, …` **严格按序合成**——
    /// 只有前序分句已经合成完（`Ready` 及之后/终态）才取下一个；否则跳过它去找别的组。
    /// 不同组（不同角色/不同发言）仍然各取各的，保持并发。
    pub fn take_for_synthesis(&mut self) -> Option<Reply> {
        let id = self.order.iter().find_map(|id| {
            let r = self.replies.get(id)?;
            if r.state != ReplyState::Queued {
                return None;
            }
            if let Some((base, n)) = split_sentence_suffix(&r.reply_id) {
                for j in 0..n {
                    let prev = format!("{base}::s{j}");
                    if let Some(p) = self.replies.get(&prev) {
                        let done = matches!(
                            p.state,
                            ReplyState::Ready
                                | ReplyState::Playing
                                | ReplyState::Completed
                                | ReplyState::Cancelled
                                | ReplyState::Failed
                                | ReplyState::Held
                        );
                        if !done {
                            return None;
                        }
                    }
                }
            }
            Some(id.clone())
        })?;
        let r = self.replies.get_mut(&id)?;
        r.state = ReplyState::Synthesizing;
        Some(r.clone())
    }

    /// 合成成功：登记音频段并推进到 `Ready`。
    ///
    /// **晚到结果保护**：若该条已不在 `Synthesizing`（被取消或暂缓），
    /// 直接丢弃并返回 `false`，绝不复活。
    ///
    /// **空音频不算成功**：合成器返回零段，说明这条其实失败了。
    /// 若照 `Ready` 收下，它会永远卡在队列里（有状态但没声音），
    /// 占着位置又播不出来。
    pub fn complete_synthesis(&mut self, reply_id: &str, mut chunks: Vec<AudioChunk>) -> bool {
        let Some(r) = self.replies.get_mut(reply_id) else {
            return false;
        };
        if r.state != ReplyState::Synthesizing {
            return false;
        }
        if chunks.is_empty() {
            r.state = ReplyState::Failed;
            return true;
        }
        chunks.sort_by_key(|c| c.chunk_index);
        r.chunks = chunks;
        r.state = ReplyState::Ready;
        true
    }

    /// 合成失败：推进到 `Failed`。
    ///
    /// 同样做晚到保护：已被取消的不改成失败（保持 `Cancelled`）。
    pub fn fail_synthesis(&mut self, reply_id: &str, _reason: &str) -> bool {
        let Some(r) = self.replies.get_mut(reply_id) else {
            return false;
        };
        if r.state != ReplyState::Synthesizing {
            return false;
        }
        r.state = ReplyState::Failed;
        true
    }

    /// 找下一條可以播的（`Ready` 且有音频）。**不改状态。**
    ///
    /// 为什么要单独一个查询：`take_for_playback` 会把状态置 `Playing`
    /// 并占住唯一的播放位。如果先取出来才发现没音频，
    /// 那个位就被一条播不出声的发言占死了。
    pub fn next_ready_with_audio(&self) -> Option<&Reply> {
        if self.playing.is_some() {
            return None;
        }
        self.order
            .iter()
            .filter_map(|id| self.replies.get(id))
            .find(|r| r.state == ReplyState::Ready && !r.chunks.is_empty())
    }

    /// 取下一条可开播的发言：必须 `Ready`，且当前没有人在播。
    ///
    /// 一次播放一位，所以 `playing` 非空时返回 `None`。
    pub fn take_for_playback(&mut self) -> Option<Reply> {
        if self.playing.is_some() {
            return None;
        }
        let id = self
            .order
            .iter()
            .find(|id| {
                self.replies
                    .get(*id)
                    .is_some_and(|r| r.state == ReplyState::Ready)
            })
            .cloned()?;
        let r = self.replies.get_mut(&id)?;
        r.state = ReplyState::Playing;
        self.playing = Some(id);
        Some(r.clone())
    }

    /// 播放结束：`Playing → Completed`，释放「一次一位」的位置。
    pub fn finish_playback(&mut self, reply_id: &str) -> bool {
        let Some(r) = self.replies.get_mut(reply_id) else {
            return false;
        };
        if r.state != ReplyState::Playing {
            return false;
        }
        r.state = ReplyState::Completed;
        if self.playing.as_deref() == Some(reply_id) {
            self.playing = None;
        }
        true
    }

    /// 手动停播：立刻释放播放位，并把该条置 `Cancelled`。
    ///
    /// 返回被取消的那条（含已合成的段），供调用方通知 Unity 停播。
    pub fn cancel(&mut self, reply_id: &str) -> Option<Reply> {
        let r = self.replies.get_mut(reply_id)?;
        if r.state.is_terminal() {
            return None;
        }
        r.state = ReplyState::Cancelled;
        r.chunks.clear();
        if self.playing.as_deref() == Some(reply_id) {
            self.playing = None;
        }
        Some(r.clone())
    }

    /// 暂缓：玩家换题或换人时调用。保留文本与归属，等角色自己决定是否补说。
    ///
    /// 只对尚未开口（`Queued` / `Ready` / `Synthesizing`）的生效。
    /// 已在播的不暂缓——那是手动停播的范畴。
    pub fn hold(&mut self, reply_id: &str) -> Option<Reply> {
        let r = self.replies.get_mut(reply_id)?;
        match r.state {
            ReplyState::Queued | ReplyState::Ready | ReplyState::Synthesizing => {
                r.state = ReplyState::Held;
                Some(r.clone())
            }
            _ => None,
        }
    }

    /// 被暂缓的发言（正文仍在，供角色下次决定）。按受理顺序。
    pub fn held(&self) -> Vec<Reply> {
        self.order
            .iter()
            .filter_map(|id| self.replies.get(id))
            .filter(|r| r.state == ReplyState::Held)
            .cloned()
            .collect()
    }

    /// 把暂缓的发言取回队列（角色决定补说）。
    pub fn resume_held(&mut self, reply_id: &str) -> bool {
        let Some(r) = self.replies.get_mut(reply_id) else {
            return false;
        };
        if r.state != ReplyState::Held {
            return false;
        }
        r.state = ReplyState::Queued;
        true
    }

    /// 查一条发言。
    pub fn get(&self, reply_id: &str) -> Option<&Reply> {
        self.replies.get(reply_id)
    }

    /// 当前在播的那条。
    pub fn playing(&self) -> Option<&Reply> {
        self.playing.as_ref().and_then(|id| self.replies.get(id))
    }

    /// 队列里还有多少条没到终态。
    pub fn pending(&self) -> usize {
        self.order
            .iter()
            .filter_map(|id| self.replies.get(id))
            .filter(|r| !r.state.is_terminal())
            .count()
    }

    /// 清掉已到终态的条目，避免无限增长。保留 `held`（还没解决）。
    pub fn sweep(&mut self) -> usize {
        let dead: Vec<String> = self
            .order
            .iter()
            .filter_map(|id| self.replies.get(id))
            .filter(|r| r.state.is_terminal())
            .map(|r| r.reply_id.clone())
            .collect();
        for id in &dead {
            self.replies.remove(id);
        }
        self.order.retain(|id| !dead.contains(id));
        dead.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply(id: &str) -> Reply {
        Reply {
            reply_id: id.into(),
            character_id: "fish".into(),
            text: format!("text-{id}"),
            voice_id: None,
            to: None,
            targets: vec![],
            state: ReplyState::Queued,
            chunks: vec![],
            order: 0,
            created_at: crate::protocol::now_rfc3339(),
        }
    }

    fn chunk(i: u32) -> AudioChunk {
        AudioChunk {
            chunk_index: i,
            asset_id: format!("a{i}"),
            duration_ms: 300,
        }
    }

    #[test]
    fn only_one_plays_at_a_time() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.submit(reply("r2")).unwrap();
        q.take_for_synthesis().unwrap();
        q.take_for_synthesis().unwrap();
        q.complete_synthesis("r1", vec![chunk(0)]);
        q.complete_synthesis("r2", vec![chunk(0)]);

        let first = q.take_for_playback().expect("r1 该能播");
        assert_eq!(first.reply_id, "r1");
        assert!(q.take_for_playback().is_none(), "r1 还在播，r2 不许抢");
        q.finish_playback("r1");
        let second = q.take_for_playback().expect("r1 播完后 r2 该能播");
        assert_eq!(second.reply_id, "r2");
    }

    #[test]
    fn late_synthesis_does_not_resurrect_cancelled() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.take_for_synthesis();
        assert!(q.cancel("r1").is_some());
        assert!(
            !q.complete_synthesis("r1", vec![chunk(0)]),
            "已取消的不能被合成结果复活"
        );
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Cancelled);
        assert!(!q.fail_synthesis("r1", "超时"), "也不能被改成 Failed");
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Cancelled);
    }

    #[test]
    fn late_synthesis_does_not_resurrect_held() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.take_for_synthesis();
        assert!(q.hold("r1").is_some());
        assert!(!q.complete_synthesis("r1", vec![chunk(0)]));
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Held);
    }

    #[test]
    fn hold_keeps_text_and_can_resume() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.hold("r1");
        let held = q.held();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].text, "text-r1", "暂缓必须保住正文");
        assert!(q.resume_held("r1"));
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Queued);
        assert_eq!(q.take_for_synthesis().unwrap().reply_id, "r1");
    }

    #[test]
    fn hold_does_not_apply_to_playing() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.take_for_synthesis();
        q.complete_synthesis("r1", vec![chunk(0)]);
        q.take_for_playback().unwrap();
        assert!(q.hold("r1").is_none(), "已在播的不能暂缓");
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Playing);
    }

    #[test]
    fn cancel_playing_frees_the_slot() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.submit(reply("r2")).unwrap();
        q.take_for_synthesis();
        q.take_for_synthesis();
        q.complete_synthesis("r1", vec![chunk(0)]);
        q.complete_synthesis("r2", vec![chunk(0)]);
        q.take_for_playback();
        let cancelled = q.cancel("r1").expect("在播的能被取消");
        assert_eq!(cancelled.state, ReplyState::Cancelled);
        assert!(q.playing().is_none(), "取消后播放位要空出来");
        assert_eq!(q.take_for_playback().unwrap().reply_id, "r2");
    }

    #[test]
    fn queue_reports_full_instead_of_growing() {
        let mut q = SpeechQueue::new(2);
        q.submit(reply("r1")).unwrap();
        q.submit(reply("r2")).unwrap();
        assert_eq!(q.submit(reply("r3")), Err(QueueError::Full { capacity: 2 }));
    }

    #[test]
    fn duplicate_submit_is_idempotent() {
        let mut q = SpeechQueue::new(8);
        let a = q.submit(reply("r1")).unwrap();
        let b = q.submit(reply("r1")).unwrap();
        assert_eq!(a.order, b.order);
        assert_eq!(q.pending(), 1, "只该排一条");
    }

    #[test]
    fn chunks_are_sorted_by_index() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.take_for_synthesis();
        q.complete_synthesis("r1", vec![chunk(2), chunk(0), chunk(1)]);
        let idx: Vec<u32> = q
            .get("r1")
            .unwrap()
            .chunks
            .iter()
            .map(|c| c.chunk_index)
            .collect();
        assert_eq!(idx, vec![0, 1, 2]);
    }

    #[test]
    fn sweep_removes_terminal_but_keeps_held() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.submit(reply("r2")).unwrap();
        q.submit(reply("r3")).unwrap();
        q.take_for_synthesis();
        q.take_for_synthesis();
        q.complete_synthesis("r1", vec![chunk(0)]);
        q.take_for_playback();
        q.finish_playback("r1");
        q.hold("r2");
        q.cancel("r3");
        assert_eq!(q.sweep(), 2, "r1 与 r3 该清掉");
        assert_eq!(q.held().len(), 1, "held 必须留着");
    }
}
