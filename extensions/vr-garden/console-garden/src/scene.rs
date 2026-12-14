//! 花园实例与现场状态。
//!
//! Unity 的位置、动作、座位和物件状态是现场事实。PC 保存带 `sceneSeq` 的最新副本，
//! 只用于距离判断和工具查询。交互动作发出后先记待执行，
//! 角色「在场」、坐下成功和开播由 Unity 的结果更新。

use std::collections::HashMap;

use crate::protocol::{CharacterSample, CharacterState, SceneSnapshot, Transform, Vec3};

/// 空间位置的权威端（阶段 B 二审 P0-2 新增）。
///
/// # 为什么必须有这个概念
///
/// 同一份坐标有两个可能来源：本机 2D 沙盘（鼠标拖/调试接口）和真 VR（Unity 上报）。
/// 没有权威端的话，两边会**同时写**：VR 里玩家往左走，2D 沙盘上有人拖了一下，
/// 位置就开始抖，而两边都觉得自己是对的，日志里看到的是交替出现的坐标。
///
/// 规则：
/// - 没 VR 连着 ⇒ `Sandbox`，2D 沙盘可写位置。
/// - 真 VR `connect` 之后 ⇒ `Vr`，位置只认 Unity 上报；2D 沙盘写位置被拒（409）。
/// - VR `disconnect` ⇒ 切回 `Sandbox`。
///
/// ⚠️ **发话不受影响**：`/v1/debug/player-speech` 在 `Vr` 权威下仍然可用，
///    按 VR 玩家的真实坐标路由。理由是"备用文字发话"正是为 VR 里打字不便准备的，
///    禁掉它等于把那条腿砍了。
/// ⚠️ 刻意**不派生** `Serialize`：`scene.rs` 这个模块原本没引 serde 派生，
///    而权威端的对外表示只有 `as_str()` 那两个值（`/v1/status` 和事件流里用它）。
///    为了一个两个值的枚举去给整个模块开 serde 依赖，反而会增加以后
///    "有人拿它直接序列化进协议"的机会 —— 那种事一旦发生，
///    协议里就会多出一个本该只出现在状态回显里的字段。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpatialAuthority {
    /// 本机 2D 沙盘。
    Sandbox,
    /// 真 VR（Unity）。
    Vr,
}

impl SpatialAuthority {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sandbox => "sandbox",
            Self::Vr => "vr",
        }
    }
}

/// 一个花园实例的运行时状态。
#[derive(Debug, Clone)]
pub struct SceneInstance {
    pub scene_run_id: String,
    /// 最新现场快照。位置更新只覆盖它，不入队。
    pub snapshot: SceneSnapshot,
    /// 角色是否在场。由 Unity 的 presence 结果更新，不由调用方声明。
    pub present: HashMap<String, bool>,
    /// 玩家关软件时保存、下次入场恢复的角色状态。
    pub restore: HashMap<String, CharacterState>,
    /// 空间位置权威端（阶段 B 二审 P0-2）。
    ///
    /// ⚠️ 不能用 `present` 或"有没有 Unity 连过"来推：那些都只是间接迹象。
    ///    权威是一个**显式状态**，由 `scene_connect` / `scene_disconnect` 明确切换。
    pub authority: SpatialAuthority,
}

impl SceneInstance {
    /// 新开一个实例。开场只有玩家，角色都不在场。
    pub fn new(scene_run_id: impl Into<String>, player: Transform) -> Self {
        Self {
            scene_run_id: scene_run_id.into(),
            snapshot: SceneSnapshot {
                scene_seq: 0,
                player,
                characters: Vec::new(),
            },
            present: HashMap::new(),
            restore: HashMap::new(),
            authority: SpatialAuthority::Sandbox,
        }
    }

    /// 从持久化快照恢复。重连用。
    ///
    /// ⚠️ 恢复出来的实例一律是 `Sandbox` 权威：进程刚起，还没有 VR 连上来。
    ///    真 VR 连上时会显式切到 `Vr`（见 `http::scene::scene_connect`）。
    pub fn from_snapshot(scene_run_id: impl Into<String>, snapshot: SceneSnapshot) -> Self {
        let present: HashMap<String, bool> = snapshot
            .characters
            .iter()
            .map(|c| (c.character_id.clone(), c.present))
            .collect();
        Self {
            scene_run_id: scene_run_id.into(),
            snapshot,
            present,
            restore: HashMap::new(),
            authority: SpatialAuthority::Sandbox,
        }
    }

    /// 玩家位置。距离判断的唯一来源。
    pub fn player_position(&self) -> Vec3 {
        self.snapshot.player.position
    }

    /// 找某角色的位置与姿态。
    pub fn character(&self, character_id: &str) -> Option<&CharacterState> {
        self.snapshot
            .characters
            .iter()
            .find(|c| c.character_id == character_id)
    }

    /// 角色到玩家的水平距离。角色不在场返回 None。
    pub fn distance_to_player(&self, character_id: &str) -> Option<f64> {
        if !self.present.get(character_id).copied().unwrap_or(false) {
            return None;
        }
        self.character(character_id).map(|c| {
            c.transform
                .position
                .horizontal_distance(&self.snapshot.player.position)
        })
    }

    /// 在场且离玩家超过 `min_m` 的角色。随机唤醒的候选集。
    ///
    /// 只考虑在场、空闲（没在播语音）、离玩家超过 5 米的角色。
    pub fn idle_characters_beyond(&self, min_m: f64) -> Vec<String> {
        self.snapshot
            .characters
            .iter()
            .filter(|c| self.present.get(&c.character_id).copied().unwrap_or(false))
            .filter(|c| c.playing_reply_id.is_none())
            .filter(|c| {
                c.transform
                    .position
                    .horizontal_distance(&self.snapshot.player.position)
                    > min_m
            })
            .map(|c| c.character_id.clone())
            .collect()
    }

    /// 把一批位置采样折进快照。`scene_seq` 更小的快照视为过期，丢弃。
    ///
    /// 位置更新只保留最新：这里直接覆盖，不产生事件队列。
    pub fn apply_state(
        &mut self,
        seq: u64,
        player: Transform,
        characters: Vec<CharacterState>,
    ) -> bool {
        if seq <= self.snapshot.scene_seq {
            return false;
        }
        self.snapshot.scene_seq = seq;
        self.snapshot.player = player;
        // 保留上一轮已知的 present 标记（Unity 未必每次都带全），再合并新状态。
        let mut merged: HashMap<String, CharacterState> = self
            .snapshot
            .characters
            .drain(..)
            .map(|c| (c.character_id.clone(), c))
            .collect();
        for c in characters {
            merged.insert(c.character_id.clone(), c);
        }
        self.snapshot.characters = merged.into_values().collect();
        self.snapshot
            .characters
            .sort_by(|a, b| a.character_id.cmp(&b.character_id));
        true
    }

    /// 更新角色在场状态。**只由 Unity 的 presence 结果调用**，不允许调用方直接声明。
    pub fn set_present(&mut self, character_id: &str, present: bool) {
        self.present.insert(character_id.to_string(), present);
        if let Some(c) = self
            .snapshot
            .characters
            .iter_mut()
            .find(|c| c.character_id == character_id)
        {
            c.present = present;
            if !present {
                // 离场即释放播放与座位标记，避免下次入场沿用陈旧状态。
                c.playing_reply_id = None;
                c.seat_id = None;
            }
        }
    }

    /// 取用于路由的听众采样：在场角色 + 玩家。
    pub fn listeners(&self) -> Vec<CharacterSample> {
        self.snapshot
            .characters
            .iter()
            .filter(|c| self.present.get(&c.character_id).copied().unwrap_or(false))
            .map(|c| CharacterSample {
                character_id: c.character_id.clone(),
                position: c.transform.position,
                posture: Some(c.posture),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::Posture;

    fn t(x: f64, z: f64) -> Transform {
        Transform {
            position: Vec3::new(x, 0.0, z),
            yaw: 0.0,
        }
    }

    fn ch(id: &str, x: f64, z: f64, playing: Option<&str>) -> CharacterState {
        CharacterState {
            character_id: id.into(),
            present: true,
            transform: t(x, z),
            posture: Posture::Standing,
            seat_id: None,
            playing_reply_id: playing.map(|s| s.to_string()),
        }
    }

    #[test]
    fn stale_state_is_dropped() {
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        assert!(s.apply_state(5, t(1.0, 0.0), vec![]));
        assert!(!s.apply_state(4, t(9.0, 0.0), vec![]), "旧 seq 应丢弃");
        assert_eq!(s.player_position().x, 1.0);
    }

    #[test]
    fn distance_only_counts_present_characters() {
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        s.apply_state(
            1,
            t(0.0, 0.0),
            vec![ch("fish", 3.0, 4.0, None), ch("cat", 100.0, 0.0, None)],
        );
        assert!(s.distance_to_player("cat").is_none(), "未在场不应算距离");
        s.set_present("fish", true);
        s.set_present("cat", true);
        assert!((s.distance_to_player("fish").unwrap() - 5.0).abs() < 1e-9);
    }

    #[test]
    fn idle_filter_excludes_busy_and_near() {
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        s.apply_state(
            1,
            t(0.0, 0.0),
            vec![
                ch("near", 1.0, 0.0, None),
                ch("far", 10.0, 0.0, None),
                ch("busy", 10.0, 0.0, Some("r1")),
            ],
        );
        for id in ["near", "far", "busy"] {
            s.set_present(id, true);
        }
        assert_eq!(s.idle_characters_beyond(5.0), vec!["far".to_string()]);
    }

    #[test]
    fn leaving_clears_playing_and_seat() {
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        let mut c = ch("fish", 1.0, 0.0, Some("r1"));
        c.seat_id = Some("seat-1".into());
        s.apply_state(1, t(0.0, 0.0), vec![c]);
        s.set_present("fish", true);
        s.set_present("fish", false);
        let c = s.character("fish").unwrap();
        assert!(c.playing_reply_id.is_none());
        assert!(c.seat_id.is_none());
    }

    #[test]
    fn apply_state_merges_known_characters() {
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        s.apply_state(
            1,
            t(0.0, 0.0),
            vec![ch("fish", 1.0, 0.0, None), ch("cat", 2.0, 0.0, None)],
        );
        s.apply_state(2, t(0.0, 0.0), vec![ch("fish", 5.0, 0.0, None)]);
        assert_eq!(s.snapshot.characters.len(), 2, "没上报的角色应保留");
        assert!((s.character("fish").unwrap().transform.position.x - 5.0).abs() < 1e-9);
    }
}
