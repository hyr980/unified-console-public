//! 花园实例与现场状态。
//!
//! Unity 的位置、动作、座位和物件状态是现场事实。PC 保存带 `sceneSeq` 的最新副本，
//! 只用于距离判断和工具查询。交互动作发出后先记待执行，
//! 角色「在场」、坐下成功和开播由 Unity 的结果更新。

use std::collections::HashMap;

use crate::protocol::{CharacterSample, CharacterState, SceneSnapshot, Transform, Vec3};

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
        }
    }

    /// 从持久化快照恢复。重连用。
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
