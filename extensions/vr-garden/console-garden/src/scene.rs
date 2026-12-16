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
    ///
    /// 合并语义保留：Unity 未必每次都带全角色；沙盘调试接口（debug_presence / enter）
    /// 放入的角色也可能不在 Unity 的 State 列表里，不能因为一次少报就被抹掉。
    /// 热改绑留下的旧兜底 ID 幽灵由 [`Self::prune_stale_model_aliases`] 按当前
    /// `modelNames` 映射精确清理，不在这里粗暴整表替换。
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

    /// 清理热改绑留下的旧兜底 ID 幽灵（零硬编码成员名/模型名，完全由 `modelNames` 推导）。
    ///
    /// 判据：某 id 不是映射里的任何 agentId 键，却是某个 agentId 的 Unity 模型名值
    /// （即 Unity 早期兜底上报用的模型名）；当它对应的规范 agentId 也已经出现在快照里
    /// （`require_canonical_present=true`）或调用方是「映射刚更新」而直接清理时，它就是
    /// 旧身份的残留，应从 `snapshot.characters` 与 `present` 中一并移除。
    ///
    /// 不做整表替换：不属于任何映射值的调试角色、玩家等原样保留。
    /// 返回被移除的旧 id（去重、升序）。幂等：没有可清理项时返回空、不改状态。
    pub fn prune_stale_model_aliases(
        &mut self,
        model_names: &std::collections::BTreeMap<String, String>,
        require_canonical_present: bool,
    ) -> Vec<String> {
        if model_names.is_empty() {
            return Vec::new();
        }
        let snapshot_ids: std::collections::HashSet<String> = self
            .snapshot
            .characters
            .iter()
            .map(|c| c.character_id.clone())
            .collect();
        let mut stale: Vec<String> = Vec::new();
        for (agent_id, unity_model) in model_names {
            let alias = unity_model.as_str();
            if alias.is_empty() || alias == agent_id {
                continue;
            }
            // 某个模型值本身也是另一个成员 agentId 时，它是合法身份，不能当幽灵删掉。
            if model_names.contains_key(alias) {
                continue;
            }
            if require_canonical_present && !snapshot_ids.contains(agent_id) {
                continue;
            }
            let in_snapshot = snapshot_ids.contains(alias);
            let in_present = self.present.contains_key(alias);
            if (in_snapshot || in_present) && !stale.iter().any(|s| s == alias) {
                stale.push(alias.to_string());
            }
        }
        if stale.is_empty() {
            return Vec::new();
        }
        self.snapshot
            .characters
            .retain(|c| !stale.iter().any(|s| s == &c.character_id));
        for id in &stale {
            self.present.remove(id);
        }
        stale.sort();
        stale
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

    fn mapping(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
    }

    #[test]
    fn hot_rebind_ghost_aliases_are_pruned_when_canonical_present() {
        // 现场：先兜底上报旧模型名，热改绑后又上报规范 agentId ⇒ 两套并存。
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        s.apply_state(
            1,
            t(0.0, 0.0),
            vec![ch("gemini", 1.0, 0.0, None), ch("deepseek", 2.0, 0.0, None)],
        );
        for id in ["gemini", "deepseek"] {
            s.set_present(id, true);
        }
        // 映射写入后、规范 id 尚未上报前：prune(false) 直接清掉旧兜底名（映射值不再对应任何 agentId）
        let m = mapping(&[("fish", "deepseek"), ("antigravity", "gemini")]);
        let removed = s.prune_stale_model_aliases(&m, false);
        assert_eq!(removed, vec!["deepseek".to_string(), "gemini".to_string()]);
        assert!(s.snapshot.characters.is_empty());
        assert!(!s.present.contains_key("gemini") && !s.present.contains_key("deepseek"));

        // 再来一轮：新旧同时存在（例如没赶上映射更新瞬间），require_canonical_present=true 也能清
        s.apply_state(
            2,
            t(0.0, 0.0),
            vec![
                ch("antigravity", 1.0, 0.0, None),
                ch("gemini", 1.0, 0.0, None),
                ch("fish", 2.0, 0.0, None),
                ch("deepseek", 2.0, 0.0, None),
            ],
        );
        s.set_present("gemini", true);
        s.set_present("deepseek", true);
        let removed = s.prune_stale_model_aliases(&m, true);
        assert_eq!(removed, vec!["deepseek".to_string(), "gemini".to_string()]);
        let ids: Vec<&str> = s
            .snapshot
            .characters
            .iter()
            .map(|c| c.character_id.as_str())
            .collect();
        assert_eq!(ids, vec!["antigravity", "fish"], "规范 id 必须保留、旧名清零");
        assert!(!s.present.contains_key("gemini"));
    }

    #[test]
    fn prune_keeps_debug_and_unmapped_characters() {
        // 不属于任何映射值的调试角色 / 普通角色不能被误删。
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        s.apply_state(
            1,
            t(0.0, 0.0),
            vec![ch("debug-helper", 1.0, 0.0, None), ch("gemini", 2.0, 0.0, None)],
        );
        s.set_present("debug-helper", true);
        let m = mapping(&[("antigravity", "gemini")]);
        // 规范 id antigravity 不在快照里时，保留 gemini（旧角色仍可能是当前唯一上报身份）
        let removed = s.prune_stale_model_aliases(&m, true);
        assert!(removed.is_empty(), "规范 id 未出现时不应清掉当前在用的上报 id");
        assert_eq!(s.snapshot.characters.len(), 2);
        // 映射刚改时（prune(false)）才直接清
        let removed = s.prune_stale_model_aliases(&m, false);
        assert_eq!(removed, vec!["gemini".to_string()]);
        assert!(s.character("debug-helper").is_some(), "调试角色必须留着");
    }

    #[test]
    fn prune_skips_alias_that_is_also_a_canonical_agent_id() {
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        s.apply_state(1, t(0.0, 0.0), vec![ch("codex", 1.0, 0.0, None)]);
        // 模型值 codex 同时是另一个成员规范 id：属于合法身份，不能当幽灵清掉
        let m = mapping(&[("fish", "codex"), ("codex", "chatgpt")]);
        let removed = s.prune_stale_model_aliases(&m, false);
        assert!(removed.is_empty());
        assert!(s.character("codex").is_some());
    }

    #[test]
    fn prune_noop_on_empty_mapping() {
        let mut s = SceneInstance::new("g", t(0.0, 0.0));
        s.apply_state(1, t(0.0, 0.0), vec![ch("gemini", 1.0, 0.0, None)]);
        assert!(s.prune_stale_model_aliases(&std::collections::BTreeMap::new(), false).is_empty());
        assert_eq!(s.snapshot.characters.len(), 1, "映射为空时不能清任何角色");
    }
}
