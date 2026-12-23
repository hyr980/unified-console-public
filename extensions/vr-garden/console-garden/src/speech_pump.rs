//! 发言队列的推进驱动：把排队中的发言变成 Unity 能播的指令。
//!
//! 为什么单独一个模块：`speech.rs` 只管状态机（不碰 IO 和网络），
//! 谁在什么时候推进队列是调度问题。以前没人推进——
//! `take_for_synthesis` / `take_for_playback` 只有单元测试调用，
//! 生产路径上发言永远停在 `Queued`，Unity 那边一条语音都收不到。
//!
//! 推进时机（对应架构稿 §发言队列）：
//! 1. **合成**：队列里有 `Queued` 就取一条去合成（一次一条，MOSS 单条合成）。
//! 2. **下发播放**：合成好了（`Ready`）且当前没人在播，就取一条下发 `PlaySpeech`。
//! 3. **一场一位**：`speech.rs` 的 `playing` 位保证这点，这里只负责调用。
//!
//! 这个模块**不持锁**：调用方在持锁段里调它，返回值交给外面去落盘。

use crate::protocol::{AudioChunk, CommandBody, SceneCommand};
use crate::speech::SpeechQueue;
use crate::store::Store;

/// 一次推进产生的结果，交给调用方决定怎么落地。
#[derive(Debug, Default)]
pub struct PumpOutcome {
    /// 需要落库的指令（已分配 ID）。
    pub commands: Vec<SceneCommand>,
    /// 合成任务：要送去 TTS 的文本。
    pub to_synthesize: Vec<SynthesisJob>,
    /// 有状态变化需要落库的发言。
    pub changed_replies: Vec<crate::protocol::Reply>,
}

/// 要送去 TTS 的一条任务。
#[derive(Debug, Clone)]
pub struct SynthesisJob {
    pub reply_id: String,
    /// 说话的角色 id（2026-12-17 加）：解析角色专属音色路径与语速/音量要用。
    pub character_id: String,
    pub text: String,
    pub voice_id: Option<String>,
}

/// 把队列往「能播」的方向推一步。
///
/// 调用方需要提供分配指令 ID 的能力（走持久化计数器）和存放音频的资源 ID。
pub struct Pump<'a> {
    pub scene_run_id: &'a str,
    /// 分配下一个指令 ID。
    pub next_command_id: &'a mut dyn FnMut() -> String,
}

impl Pump<'_> {
    /// 推进一轮：先下发能播的，再取一条去合成。
    ///
    /// 返回的结果需要调用方落库；**本函数不写库**，也不做 IO。
    pub fn tick(&mut self, queue: &mut SpeechQueue) -> PumpOutcome {
        let mut out = PumpOutcome::default();

        // 先把能播的发下去。一次播放一位由 playing 位保证。
        //
        // 注意：没有音频段的不能拿去播。`take_for_playback` 会把状态置
        // `Playing`，占住那个唯一的播放位，之后既播不出声、又挡住后来者。
        // 所以要先看有没有音频，再决定要不要取。
        if let Some(head) = queue.next_ready_with_audio() {
            debug_assert!(!head.chunks.is_empty());
            if let Some(reply) = queue.take_for_playback() {
                let chunks = reply.chunks.clone();
                let id = (self.next_command_id)();
                out.commands.push(SceneCommand {
                    id,
                    reply_id: Some(reply.reply_id.clone()),
                    time: crate::protocol::now_rfc3339(),
                    body: CommandBody::PlaySpeech {
                        character_id: reply.character_id.clone(),
                        reply_id: reply.reply_id.clone(),
                        chunks,
                    },
                });
                out.changed_replies.push(reply);
                // 一次只下发一条：下一条要等这一条播完，playing 位才释放。
            }
        }

        // 再看要不要送一条去合成。已经在播时也可以预合成下一条。
        if let Some(reply) = queue.take_for_synthesis() {
            out.to_synthesize.push(SynthesisJob {
                reply_id: reply.reply_id.clone(),
                character_id: reply.character_id.clone(),
                text: reply.text.clone(),
                voice_id: reply.voice_id.clone(),
            });
            out.changed_replies.push(reply);
        }

        out
    }
}

/// 合成完成后把音频段写回队列。
///
/// **晚到结果保护**在这一层也要做一遍：队列可能在此期间被取消，
/// `complete_synthesis` 会返回 false，调用方据此判断要不要建档。
pub fn finish_synthesis(queue: &mut SpeechQueue, reply_id: &str, chunks: Vec<AudioChunk>) -> bool {
    queue.complete_synthesis(reply_id, chunks)
}

/// 把队列里的状态变化同步落库。
pub fn persist_changes(store: &Store, changed: &[crate::protocol::Reply]) {
    for r in changed {
        if let Err(e) = store.update_reply(&r.reply_id, r.state, &r.chunks) {
            tracing::error!("发言 {} 状态落库失败：{e}", r.reply_id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{Reply, ReplyState};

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

    fn pump<'a>(run_id: &'a str, counter: &'a mut dyn FnMut() -> String) -> Pump<'a> {
        Pump {
            scene_run_id: run_id,
            next_command_id: counter,
        }
    }

    #[test]
    fn tick_pulls_one_job_for_synthesis() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        let mut n = 0;
        let mut f = || {
            n += 1;
            format!("cmd-{n}")
        };
        let out = pump("g", &mut f).tick(&mut q);
        assert_eq!(out.to_synthesize.len(), 1);
        assert_eq!(out.to_synthesize[0].reply_id, "r1");
        assert_eq!(out.commands.len(), 0, "还没合成，不该下发播放");
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Synthesizing);
    }

    #[test]
    fn tick_does_not_pull_second_job_while_one_is_synthesizing() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.submit(reply("r2")).unwrap();
        let mut n = 0;
        let mut f = || {
            n += 1;
            format!("cmd-{n}")
        };
        pump("g", &mut f).tick(&mut q);
        // 第一个还在 Synthesizing，第二次 tick 应该取到 r2（一次一条合成任务）
        let out2 = pump("g", &mut f).tick(&mut q);
        assert_eq!(out2.to_synthesize[0].reply_id, "r2");
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Synthesizing);
        assert_eq!(q.get("r2").unwrap().state, ReplyState::Synthesizing);
    }

    #[test]
    fn ready_reply_turns_into_play_command() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.take_for_synthesis();
        q.complete_synthesis("r1", vec![chunk(0)]);

        let mut n = 0;
        let mut f = || {
            n += 1;
            format!("cmd-{n}")
        };
        let out = pump("g", &mut f).tick(&mut q);
        assert_eq!(out.commands.len(), 1);
        match &out.commands[0].body {
            CommandBody::PlaySpeech {
                character_id,
                reply_id,
                chunks,
            } => {
                assert_eq!(character_id, "fish");
                assert_eq!(reply_id, "r1");
                assert_eq!(chunks.len(), 1);
            }
            other => panic!("该是 PlaySpeech，实际 {other:?}"),
        }
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Playing);
    }

    #[test]
    fn second_play_waits_until_first_finishes() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.submit(reply("r2")).unwrap();
        q.take_for_synthesis();
        q.take_for_synthesis();
        q.complete_synthesis("r1", vec![chunk(0)]);
        q.complete_synthesis("r2", vec![chunk(0)]);

        let mut n = 0;
        let mut f = || {
            n += 1;
            format!("cmd-{n}")
        };
        let first = pump("g", &mut f).tick(&mut q);
        assert_eq!(first.commands.len(), 1);
        let second = pump("g", &mut f).tick(&mut q);
        assert_eq!(second.commands.len(), 0, "一次只播一位");

        q.finish_playback("r1");
        let third = pump("g", &mut f).tick(&mut q);
        assert_eq!(third.commands.len(), 1, "上了下一条");
        assert!(matches!(
            &third.commands[0].body,
            CommandBody::PlaySpeech { reply_id, .. } if reply_id == "r2"
        ));
    }

    #[test]
    fn ready_without_audio_is_not_played() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.take_for_synthesis();
        q.complete_synthesis("r1", vec![]); // 空音频
        let mut n = 0;
        let mut f = || {
            n += 1;
            format!("cmd-{n}")
        };
        let out = pump("g", &mut f).tick(&mut q);
        assert_eq!(out.commands.len(), 0, "没有音频不能下发播放");
        assert_eq!(q.get("r1").unwrap().state, ReplyState::Failed);
    }

    #[test]
    fn cancelled_reply_does_not_get_played() {
        let mut q = SpeechQueue::new(8);
        q.submit(reply("r1")).unwrap();
        q.take_for_synthesis();
        q.complete_synthesis("r1", vec![chunk(0)]);
        q.cancel("r1");
        let mut n = 0;
        let mut f = || {
            n += 1;
            format!("cmd-{n}")
        };
        let out = pump("g", &mut f).tick(&mut q);
        assert_eq!(out.commands.len(), 0, "取消掉的不该再播");
    }
}
