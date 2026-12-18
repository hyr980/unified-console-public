//! 上行语音（WAV 字节）内容去重。
//!
//! 来源：旧 `vr-backend/src/hear.js` 的 DEDUP_*（2026-11-06 加、2026-11-10 修两轮）。
//! 为什么在 `console-garden` 这一侧做：麦克风在 Unity 头显上，上传遇到「请求已到、响应丢回程」
//! 时唯一安全的选择是重试，重试会让同一段 wav 到达两次。按**字节内容**（sha256）去重，
//! 窗口内重复到达直接复用第一次的结果：不重复转写、不重复投递、不重复唤醒。
//!
//! 规则（与旧实现一一对应）：
//! - 键 = wav 原文 sha256（不是识别出的文字；两段不同录音说出同样的话不能吞）。
//! - 完成态 TTL 从**处理完成时**起算（不是请求到达），默认 **190 秒**：
//!   Unity 侧事件上报有界重试（默认 3 次尝试），预算要覆盖到第三次结束。
//! - 处理中的占位可被后来者**共用**（等同一个结果），不是各自再跑一遍。
//! - 失败**不缓存**（失败本来就要重试），但必须把等待者放走，不能挂死。
//! - 占位有 owner token：占位被 grace 过期作废或被别人顶替后，旧 owner 迟到的结果/失败
//!   一律丢弃，不得覆盖新条目、也不得删掉新占位。
//! - 上限有界：总条目 ≤ DEDUP_MAX；处理中占位 ≤ DEDUP_INFLIGHT_MAX（超了回 Busy，不退化成不去重）。

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::oneshot;

/// 完成态 TTL：190 秒（旧 hear.js 的默认值）。
pub const DEDUP_TTL: Duration = Duration::from_secs(190);
/// 完成态 + 处理中总条目上限。
pub const DEDUP_MAX: usize = 64;
/// 处理中占位上限；超了回 busy（由客户端重试），**不退化成不去重**。
pub const DEDUP_INFLIGHT_MAX: usize = 16;
/// 占位最长存活：卡死的占位自动作废，别拖死后续请求。
pub const DEDUP_PENDING_GRACE: Duration = Duration::from_secs(180);

/// 一段音频的一次处理结果。
///
/// `text` 为 `None` 表示“处理完了但没有可投递正文”（没配 ASR、VAD 判非人声、识别为空/失败）；
/// 这种结果同样缓存，避免同一份无效音频反复跑模型。
#[derive(Debug, Clone, PartialEq)]
pub struct DedupOutcome {
    pub text: Option<String>,
    pub emotion: Option<crate::protocol::VoiceEmotion>,
    pub vad_skipped: bool,
}

impl DedupOutcome {
    pub fn text(text: String) -> Self {
        Self { text: Some(text), emotion: None, vad_skipped: false }
    }

    pub fn text_with_emotion(text: String, emotion: Option<crate::protocol::VoiceEmotion>) -> Self {
        Self { text: Some(text), emotion, vad_skipped: false }
    }

    /// 处理完了但没有正文（非错误）。
    pub fn silent() -> Self {
        Self { text: None, emotion: None, vad_skipped: false }
    }

    /// VAD 判定不是人声，跳过转写。
    pub fn vad_rejected() -> Self {
        Self { text: None, emotion: None, vad_skipped: true }
    }

    /// 是否应该进入投递链。空白文本不算。
    pub fn deliverable(&self) -> Option<&str> {
        self.text.as_deref().map(str::trim).filter(|t| !t.is_empty())
    }
}

enum Slot {
    Pending {
        started: Instant,
        token: u64,
        waiters: Vec<oneshot::Sender<Result<DedupOutcome, String>>>,
    },
    Done {
        at: Instant,
        outcome: DedupOutcome,
    },
}

impl Slot {
    fn is_pending(&self) -> bool {
        matches!(self, Slot::Pending { .. })
    }
}

#[derive(Default)]
struct Inner {
    entries: HashMap<String, Slot>,
    /// 插入顺序（新的在队尾）；命中不重排，淘汰只看最老完成态，避免「频繁命中」赖着不淘汰。
    order: VecDeque<String>,
}

impl Inner {
    fn push_new(&mut self, key: String) {
        self.order.push_back(key.clone());
        let _ = key;
    }

    fn remove_key(&mut self, key: &str) -> Option<Slot> {
        if let Some(pos) = self.order.iter().position(|k| k == key) {
            self.order.remove(pos);
        }
        self.entries.remove(key)
    }

    /// 淘汰最老的**完成态**条目，直到总数 ≤ max。占位永不淘汰。
    fn trim(&mut self, max: usize, keep_key: &str) {
        while self.entries.len() > max {
            let victim = self
                .order
                .iter()
                .find(|k| {
                    k.as_str() != keep_key
                        && self.entries.get(k.as_str()).map(|s| !s.is_pending()).unwrap_or(false)
                })
                .cloned();
            let Some(v) = victim else { break };
            self.remove_key(&v);
        }
    }

    /// 清理过期完成态（TTL 从完成时起算）与超 grace 的占位（等待者收到错误，由调用方重入）。
    fn sweep(&mut self, now: Instant, ttl: Duration, grace: Duration) {
        let stale: Vec<String> = self
            .entries
            .iter()
            .filter_map(|(k, slot)| match slot {
                Slot::Done { at, .. } if now.duration_since(*at) > ttl => Some(k.clone()),
                Slot::Pending { started, .. } if now.duration_since(*started) > grace => Some(k.clone()),
                _ => None,
            })
            .collect();
        for k in stale {
            if let Some(Slot::Pending { waiters, .. }) = self.remove_key(&k) {
                for w in waiters {
                    let _ = w.send(Err("去重占位超时".to_string()));
                }
            }
        }
    }

    fn pending_count(&self) -> usize {
        self.entries.values().filter(|s| s.is_pending()).count()
    }
}

/// 拿到占位后的句柄：正常 `finish`，失败 `fail`；被作废/顶替时 `is_owner()` 变 false。
pub struct DedupClaim {
    key: String,
    token: u64,
    inner: std::sync::Arc<Mutex<Inner>>,
    ttl: Duration,
    grace: Duration,
    max: usize,
    settled: bool,
}

impl DedupClaim {
    /// 占位现在还是不是我的（没被 grace 作废、没被新请求顶替）。
    pub fn is_owner(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        matches!(g.entries.get(&self.key), Some(Slot::Pending { token, .. }) if *token == self.token)
    }

    /// 正常完成：只有仍是 owner 才存结果并把等待者放走；否则丢弃并返回 false。
    pub fn finish(mut self, outcome: DedupOutcome) -> bool {
        self.settled = true;
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mine = matches!(g.entries.get(&self.key), Some(Slot::Pending { token, .. }) if *token == self.token);
        if !mine {
            return false;
        }
        let waiters = match g
            .entries
            .insert(self.key.clone(), Slot::Done { at: now, outcome: outcome.clone() })
        {
            Some(Slot::Pending { waiters, .. }) => waiters,
            _ => Vec::new(),
        };
        for w in waiters {
            let _ = w.send(Ok(outcome.clone()));
        }
        g.trim(self.max, &self.key);
        true
    }

    /// 失败：不缓存；只有仍是 owner 才删占位并放走等待者。返回是否仍是 owner。
    pub fn fail(mut self, message: impl Into<String>) -> bool {
        self.settled = true;
        let msg = message.into();
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mine = matches!(g.entries.get(&self.key), Some(Slot::Pending { token, .. }) if *token == self.token);
        if !mine {
            return false;
        }
        if let Some(Slot::Pending { waiters, .. }) = g.remove_key(&self.key) {
            for w in waiters {
                let _ = w.send(Err(msg.clone()));
            }
        }
        true
    }
}

impl Drop for DedupClaim {
    fn drop(&mut self) {
        // 没显式 finish/fail 就被丢弃（例如处理协程被取消）⇒ 按失败处理，不能把等待者挂死。
        if self.settled {
            return;
        }
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        let mine = matches!(g.entries.get(&self.key), Some(Slot::Pending { token, .. }) if *token == self.token);
        if mine {
            if let Some(Slot::Pending { waiters, .. }) = g.remove_key(&self.key) {
                for w in waiters {
                    let _ = w.send(Err("处理被取消".to_string()));
                }
            }
        }
        let _ = (self.ttl, self.grace);
    }
}

/// 一次 `claim` 的结果。
pub enum ClaimOrWait {
    /// 命中完成态：直接用。
    Hit(DedupOutcome),
    /// 前面有人在处理同一个 key：等它出结果（成功共用 / 失败由调用方重入）。
    Wait(oneshot::Receiver<Result<DedupOutcome, String>>),
    /// 占上了：本次由自己处理。
    Claim(DedupClaim),
    /// 处理中占位已满：应回 busy 让客户端重试，不绕过去重硬跑。
    Busy,
}

/// 基于内容的并发去重器（按 wav 字节 sha256）。
pub struct AudioDedup {
    inner: std::sync::Arc<Mutex<Inner>>,
    ttl: Duration,
    max: usize,
    inflight_max: usize,
    grace: Duration,
    next_token: std::sync::atomic::AtomicU64,
}

impl Default for AudioDedup {
    fn default() -> Self {
        Self::new()
    }
}

impl AudioDedup {
    pub fn new() -> Self {
        Self::with_limits(DEDUP_TTL, DEDUP_MAX, DEDUP_INFLIGHT_MAX, DEDUP_PENDING_GRACE)
    }

    /// 测试用：可注入窗口/上限（生产路径只用 `new()`）。
    pub fn with_limits(ttl: Duration, max: usize, inflight_max: usize, grace: Duration) -> Self {
        Self {
            inner: std::sync::Arc::new(Mutex::new(Inner::default())),
            ttl,
            max,
            inflight_max,
            grace,
            next_token: std::sync::atomic::AtomicU64::new(1),
        }
    }

    /// wav 原文的 sha256（十六进制小写）。只按字节判，不看识别文字。
    pub fn key_of(wav: &[u8]) -> String {
        let digest = Sha256::digest(wav);
        let mut s = String::with_capacity(digest.len() * 2);
        for b in digest {
            use std::fmt::Write;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }

    /// 查/占位。
    pub fn claim(&self, wav: &[u8]) -> ClaimOrWait {
        let key = Self::key_of(wav);
        let now = Instant::now();
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        g.sweep(now, self.ttl, self.grace);

        if let Some(slot) = g.entries.get_mut(&key) {
            match slot {
                Slot::Done { outcome, .. } => return ClaimOrWait::Hit(outcome.clone()),
                Slot::Pending { waiters, .. } => {
                    let (tx, rx) = oneshot::channel();
                    waiters.push(tx);
                    return ClaimOrWait::Wait(rx);
                }
            }
        }

        if g.pending_count() >= self.inflight_max {
            return ClaimOrWait::Busy;
        }

        let token = self.next_token.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        g.entries.insert(key.clone(), Slot::Pending { started: now, token, waiters: Vec::new() });
        g.push_new(key.clone());
        g.trim(self.max, &key);
        ClaimOrWait::Claim(DedupClaim {
            key,
            token,
            inner: self.inner.clone(),
            ttl: self.ttl,
            grace: self.grace,
            max: self.max,
            settled: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_is_sha256_of_bytes_not_text() {
        // 已知向量：空串 sha256 = e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855
        assert_eq!(
            AudioDedup::key_of(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            AudioDedup::key_of(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_ne!(AudioDedup::key_of(b"aaaa"), AudioDedup::key_of(b"aaab"));
    }

    #[tokio::test]
    async fn done_hit_returns_same_outcome_and_failed_is_not_cached() {
        let d = AudioDedup::new();
        let ClaimOrWait::Claim(c) = d.claim(b"wav-1") else { panic!("首次应占上") };
        assert!(c.is_owner());
        assert!(c.finish(DedupOutcome::text("你好".into())));
        match d.claim(b"wav-1") {
            ClaimOrWait::Hit(o) => assert_eq!(o, DedupOutcome::text("你好".into())),
            _ => panic!("窗口内同内容应命中完成态"),
        }
        // 失败不缓存：下次允许重来
        let ClaimOrWait::Claim(c2) = d.claim(b"wav-2") else { panic!("新内容应占上") };
        assert!(c2.fail("转写失败"));
        let ClaimOrWait::Claim(c3) = d.claim(b"wav-2") else { panic!("失败后应能重新占位") };
        assert!(c3.finish(DedupOutcome::text("重试成功".into())));
    }

    #[tokio::test]
    async fn concurrent_same_key_shares_one_result() {
        let d = AudioDedup::new();
        let ClaimOrWait::Claim(c) = d.claim(b"same") else { panic!() };
        let ClaimOrWait::Wait(rx) = d.claim(b"same") else { panic!("并发第二个应等共用结果") };
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            c.finish(DedupOutcome::text("共用".into()));
        });
        let got = tokio::time::timeout(Duration::from_secs(2), rx).await.expect("不该挂死").unwrap();
        assert_eq!(got.unwrap(), DedupOutcome::text("共用".into()));
        match d.claim(b"same") {
            ClaimOrWait::Hit(o) => assert_eq!(o.deliverable(), Some("共用")),
            _ => panic!("完成态应在窗口内"),
        }
    }

    #[tokio::test]
    async fn failure_wakes_waiter_with_error_and_frees_slot() {
        let d = AudioDedup::new();
        let ClaimOrWait::Claim(c) = d.claim(b"same") else { panic!() };
        let ClaimOrWait::Wait(rx) = d.claim(b"same") else { panic!() };
        c.fail("boom");
        let got = tokio::time::timeout(Duration::from_secs(2), rx).await.expect("等待者不能挂死").unwrap();
        assert!(got.is_err());
        assert!(matches!(d.claim(b"same"), ClaimOrWait::Claim(_)), "失败不缓存，可重新占位");
    }

    #[tokio::test]
    async fn ttl_counts_from_completion_and_expires() {
        let d = AudioDedup::with_limits(Duration::from_millis(60), DEDUP_MAX, DEDUP_INFLIGHT_MAX, DEDUP_PENDING_GRACE);
        let ClaimOrWait::Claim(c) = d.claim(b"x") else { panic!() };
        tokio::time::sleep(Duration::from_millis(40)).await; // 处理耗时不应先被算进 TTL
        c.finish(DedupOutcome::text("ok".into()));
        assert!(matches!(d.claim(b"x"), ClaimOrWait::Hit(_)));
        tokio::time::sleep(Duration::from_millis(80)).await;
        assert!(matches!(d.claim(b"x"), ClaimOrWait::Claim(_)), "过期后应可重新处理");
    }

    #[tokio::test]
    async fn inflight_cap_returns_busy_instead_of_running_duplicate() {
        let d = AudioDedup::with_limits(DEDUP_TTL, DEDUP_MAX, 2, DEDUP_PENDING_GRACE);
        let a = d.claim(b"a");
        let b = d.claim(b"b");
        assert!(matches!(a, ClaimOrWait::Claim(_)) && matches!(b, ClaimOrWait::Claim(_)));
        assert!(matches!(d.claim(b"c"), ClaimOrWait::Busy), "占位满必须回 busy，不退化成不去重");
        // 同 key 仍然可以等共用，不被 cap 挡
        assert!(matches!(d.claim(b"a"), ClaimOrWait::Wait(_)));
    }

    #[tokio::test]
    async fn stale_owner_cannot_overwrite_new_owner() {
        let d = AudioDedup::with_limits(DEDUP_TTL, DEDUP_MAX, DEDUP_INFLIGHT_MAX, Duration::from_millis(30));
        let ClaimOrWait::Claim(old) = d.claim(b"k") else { panic!() };
        let ClaimOrWait::Wait(rx_old) = d.claim(b"k") else { panic!() };
        tokio::time::sleep(Duration::from_millis(60)).await; // 让旧占位过 grace
        // 新请求进来会顺带 sweep：旧占位被作废、旧等待者收到超时错误，新请求拿到占位
        let ClaimOrWait::Claim(new) = d.claim(b"k") else { panic!("旧占位过期后新请求应占上") };
        assert!(new.is_owner());
        assert!(!old.is_owner(), "被顶替后旧 owner 必须失权");
        assert!(new.finish(DedupOutcome::text("新结果".into())));
        // 旧 owner 迟到的 finish/fail 都不能覆盖新结果
        assert!(!old.finish(DedupOutcome::text("旧结果".into())));
        match d.claim(b"k") {
            ClaimOrWait::Hit(o) => assert_eq!(o.deliverable(), Some("新结果")),
            _ => panic!(),
        }
        // 旧等待者在占位被 sweep 作废时就该放走（拿到超时错误），不挂死
        let got = tokio::time::timeout(Duration::from_secs(1), rx_old).await.expect("旧等待者不该挂死").unwrap();
        assert!(got.is_err());
    }

    #[tokio::test]
    async fn drop_without_settle_releases_waiters() {
        let d = AudioDedup::new();
        let ClaimOrWait::Claim(c) = d.claim(b"k") else { panic!() };
        let ClaimOrWait::Wait(rx) = d.claim(b"k") else { panic!() };
        drop(c);
        let got = tokio::time::timeout(Duration::from_secs(1), rx).await.expect("Drop 必须放走等待者").unwrap();
        assert!(got.is_err());
        assert!(matches!(d.claim(b"k"), ClaimOrWait::Claim(_)));
    }

    #[tokio::test]
    async fn max_entries_evicts_oldest_done_but_never_pending() {
        let d = AudioDedup::with_limits(DEDUP_TTL, 2, DEDUP_INFLIGHT_MAX, DEDUP_PENDING_GRACE);
        let ClaimOrWait::Claim(a) = d.claim(b"a") else { panic!() };
        a.finish(DedupOutcome::text("A".into()));
        let ClaimOrWait::Claim(b) = d.claim(b"b") else { panic!() };
        b.finish(DedupOutcome::text("B".into()));
        // 再占一个 pending：总数临时 3 > max，淘汰最老的完成态 A
        let ClaimOrWait::Claim(_c) = d.claim(b"c") else { panic!() };
        assert!(matches!(d.claim(b"c"), ClaimOrWait::Wait(_)), "处理中的占位绝不能被淘汰");
        // 先验 b 仍在（Hit），再验 a 已被淘汰（要重新 Claim 占位）
        assert!(matches!(d.claim(b"b"), ClaimOrWait::Hit(_)), "次老的完成态 b 不该被淘汰");
        assert!(matches!(d.claim(b"a"), ClaimOrWait::Claim(_)), "最老的完成态 a 应已被淘汰");
        drop(_c);
    }
}
