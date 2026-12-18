//! 待转写的录音，以及一次性转写入口。

use std::sync::Arc;
use std::time::Duration;

use crate::audio_dedup::{ClaimOrWait, DedupOutcome};
use crate::protocol::{CharacterSample, Vec3, VoiceEmotion};

use super::state::AppState;

/// 待转写的录音。
pub struct PendingUtterance {
    pub scene_run_id: String,
    pub event_id: String,
    pub speaker_id: String,
    pub audio_asset_id: String,
    pub origin: Vec3,
    pub listeners: Vec<CharacterSample>,
    /// 2026-12-17：玩家稳定注视的可见角色 id（事件带来；旧端 None）。
    pub gaze_target: Option<String>,
}

impl PendingUtterance {
    /// 说话人在正文里的显示名。玩家用「玩家」，其他用角色 ID。
    pub fn speaker_label(&self) -> &str {
        if self.speaker_id == "player" {
            "玩家"
        } else {
            &self.speaker_id
        }
    }
}

/// 把去重结果转成可投递正文与语音情绪（空白不算正文）。
fn deliverable_result(outcome: &DedupOutcome) -> Option<(String, Option<VoiceEmotion>)> {
    outcome
        .deliverable()
        .map(|s| (s.to_string(), outcome.emotion.clone()))
}

/// 转写一段录音，返回 `(正文, 可选语音情绪)`。
///
/// 返回 `None` 表示**这段不能投递**，原因已经记进日志：
/// - 录音读不到
/// - 转写为空 / VAD 判定不是人声
/// - 转写失败
/// - 模型未接通
///
/// 关键纪律：拿不到真正文就不投递。绝不拿「（待转写）」之类的占位符
/// 当正文路由出去——那会让角色对着占位符接话。
/// 缺失 E2V 情绪（`None`）绝不阻断发言投递。
///
/// 2026-12-17 加：**按 wav 字节内容 sha256 去重**（迁移自旧 vr-backend/hear.js 的 DEDUP_*）。
/// 同一份音频在窗口内重复到达（Unity 上传重试 / 重复上报）只转写一次、只投递一次；
/// 处理中的并发重复等同一份结果；失败不缓存，允许重试。
pub async fn transcribe_one(
    st: &Arc<AppState>,
    p: &PendingUtterance,
) -> Option<(String, Option<VoiceEmotion>)> {
    let wav = {
        let store = st.store.lock().expect("store 锁");
        match store.get_asset(&p.audio_asset_id, None) {
            Ok((_, bytes)) => bytes,
            Err(e) => {
                tracing::warn!("发言 {} 的录音读不到（{e}），本段不投递", p.event_id);
                return None;
            }
        }
    };

    // 走统一的可用性检查：既看适配器在不在、开关开没开，
    // 也看 speech_input 模块是不是真的配了 program。
    // 只看「适配器存在」会把「配了但没开」当成能用——那是假成功。
    //
    // ⚠️ 开关默认关（`settings::Switches::default().speech_input == false`）。
    //    所以默认部署下每一段录音都会走到这里并记一条 warn，
    //    然后**不投递**。这是正确行为：没转写就没有正文，
    //    拿占位符去路由会让角色对着「（待转写）」接话。
    //    未接通不算「处理完了」，不进去重缓存：开关打开后同一段重来应能正常转写。
    let adapter = match st.require_adapter(crate::models::ModelRole::SpeechInput, "语音转写") {
        Ok(a) => a.clone(),
        Err(_resp) => {
            tracing::warn!(
                "发言 {} 收到但转写未接通（speech_input 开关关着或未配置 program），本轮不投递正文",
                p.event_id
            );
            return None;
        }
    };

    // 内容去重：重入最多 3 轮（对齐旧 hear.js 的 MAX_REENTRY）。
    // 共用处理失败 / 占位超时后回到循环重新查/占位，不各自再跑一遍。
    const MAX_REENTRY: usize = 3;
    let mut last_reason = String::new();
    for _ in 0..MAX_REENTRY {
        match st.audio_dedup.claim(&wav) {
            ClaimOrWait::Hit(outcome) => {
                tracing::info!(
                    "发言 {} 去重命中（同一段 wav 内容在窗口内已处理过），直接复用上次结果，不重复转写/唤醒",
                    p.event_id
                );
                if outcome.vad_skipped {
                    tracing::info!("发言 {} 上次处理结论：VAD 判定不是人声，未投递", p.event_id);
                }
                return deliverable_result(&outcome);
            }
            ClaimOrWait::Wait(rx) => {
                tracing::info!("发言 {} 与在途转写是同一段 wav 内容，等待共用结果", p.event_id);
                match rx.await {
                    Ok(Ok(outcome)) => return deliverable_result(&outcome),
                    Ok(Err(e)) => {
                        last_reason = e;
                        continue;
                    }
                    Err(_) => {
                        last_reason = "共用处理的请求被取消".to_string();
                        continue;
                    }
                }
            }
            ClaimOrWait::Busy => {
                last_reason = "处理中占位已满".to_string();
                // 旧实现回 503 让 Unity 重试；这里事件已落库受理，客户端不会重发，
                // 所以短等一下占位释放再重入，尽量不把话丢掉。
                tokio::time::sleep(Duration::from_millis(80)).await;
                continue;
            }
            ClaimOrWait::Claim(claim) => {
                if !claim.is_owner() {
                    last_reason = "占位刚拿到就被顶替".to_string();
                    continue;
                }
                match adapter.transcribe(&wav).await {
                    crate::models::JobOutcome::Ok(t) => {
                        let text = t.text.trim().to_string();
                        let outcome = if text.is_empty() {
                            if t.vad_skipped {
                                tracing::info!("发言 {} 被 worker 的 Silero VAD 判为非人声，跳过转写、不投递（缓存该结论）", p.event_id);
                                DedupOutcome::vad_rejected()
                            } else {
                                tracing::info!("发言 {} 转写为空，不投递、缓存该结论", p.event_id);
                                DedupOutcome::silent()
                            }
                        } else {
                            DedupOutcome::text_with_emotion(text, t.emotion)
                        };
                        if !claim.finish(outcome.clone()) {
                            // 占位已易主（grace 作废或被新请求顶替）：本次结果丢弃，不投递。
                            tracing::warn!(
                                "发言 {} 的转写占位已易主，丢弃本次结果（不投递、不覆盖新条目）",
                                p.event_id
                            );
                            return None;
                        }
                        return deliverable_result(&outcome);
                    }
                    other => {
                        tracing::warn!(
                            "发言 {} 转写失败（{:?}），本段不投递（失败不缓存，允许重试）",
                            p.event_id,
                            other.error_code()
                        );
                        // fail 只认自己的 token：占位已易主时绝不动新 owner 的条目。
                        let _ = claim.fail(format!("转写失败（{:?}）", other.error_code()));
                        return None;
                    }
                }
            }
        }
    }

    // 重入耗尽（多半是占位一直满 / 共用方连续失败）：宁可跑一遍也别丢这句话。
    // 这一遍不去重、不缓存结果，并记 warn 便于排查。
    tracing::warn!(
        "发言 {} 去重占位未拿到（{last_reason}），本次直接转写不缓存结果",
        p.event_id
    );
    match adapter.transcribe(&wav).await {
        crate::models::JobOutcome::Ok(t) => {
            let text = t.text.trim().to_string();
            if text.is_empty() {
                tracing::info!("发言 {} 转写为空，不投递", p.event_id);
                None
            } else {
                Some((text, t.emotion))
            }
        }
        other => {
            tracing::warn!(
                "发言 {} 转写失败（{:?}），本段不投递",
                p.event_id,
                other.error_code()
            );
            None
        }
    }
}
