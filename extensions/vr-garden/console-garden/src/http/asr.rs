//! 待转写的录音，以及一次性转写入口。

use std::sync::Arc;

use crate::protocol::{CharacterSample, Vec3};

use super::state::AppState;

/// 待转写的录音。
pub struct PendingUtterance {
    pub scene_run_id: String,
    pub event_id: String,
    pub speaker_id: String,
    pub audio_asset_id: String,
    pub origin: Vec3,
    pub listeners: Vec<CharacterSample>,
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

/// 转写一段录音。
///
/// 返回 `None` 表示**这段不能投递**，原因已经记进日志：
/// - 录音读不到
/// - 转写为空
/// - 转写失败
/// - 模型未接通
///
/// 关键纪律：拿不到真正文就不投递。绝不拿「（待转写）」之类的占位符
/// 当正文路由出去——那会让角色对着占位符接话。
pub async fn transcribe_one(st: &Arc<AppState>, p: &PendingUtterance) -> Option<String> {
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

    match adapter.transcribe(&wav).await {
        crate::models::JobOutcome::Ok(t) => {
            if t.text.trim().is_empty() {
                tracing::info!("发言 {} 转写为空，不投递", p.event_id);
                None
            } else {
                Some(t.text)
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
