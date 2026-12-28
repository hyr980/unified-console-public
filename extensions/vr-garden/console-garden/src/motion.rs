//! 动作索引、生成与重定向。
//!
//! 流程（架构稿 §动作索引、生成和重定向）：
//! 1. Agent 提交原始动作提示词，PC **优先查询已有动作**。
//!    先用动作词和当前站/坐/走状态筛，找不到再调 Kimodo。
//! 2. Kimodo 用 Q4_K_M 在 CPU 编码文本、GPU 跑 30 步扩散。
//!    生成结果先保存原始动作包，再登记提示词、包 ID、源骨架、起始姿势、时长和模型配置。
//! 3. PC 把源骨架结果重定向到目标角色骨骼，产出带目标骨架版本、
//!    骨骼顺序、帧率、帧数及根运动约定的资源。
//! 4. 生成或重定向失败时记原因，**台词照常播，角色保持当前姿态**。
//!
//! 归属：本文件管索引筛选与动作作业的生命周期。真正的推理在 [`crate::models`]。

use std::collections::HashMap;

use crate::protocol::{MotionIndexEntry, Posture, Vec3};

/// 从提示词里抽动作词。用于索引筛选。
///
/// 刻意做得很笨：只做小写化、切词和停用词过滤。
/// 靠猜测的近义词匹配会把不同动作混为一谈，宁可多生成一次。
pub fn extract_tags(prompt: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "a",
        "an",
        "the",
        "person",
        "someone",
        "character",
        "please",
        "and",
        "then",
        "with",
        "to",
        "of",
        "in",
        "on",
        "at",
        "is",
        "are",
        "do",
        "does",
        "slowly",
        "quickly",
        "again",
    ];
    prompt
        .split(|c: char| !c.is_alphanumeric())
        .map(|w| w.to_ascii_lowercase())
        .filter(|w| w.len() > 2 && !STOP.contains(&w.as_str()))
        .collect()
}

/// 一次动作请求的生命周期。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MotionJobState {
    /// 已受理，等模型。
    Queued,
    /// 正在生成源动作包。
    Generating,
    /// 源包已出，正在重定向到目标骨骼。
    Retargeting,
    /// 目标轨道已产出，可以交给 Unity。
    Ready,
    Failed,
    Cancelled,
}

impl MotionJobState {
    pub fn is_terminal(&self) -> bool {
        matches!(self, Self::Ready | Self::Failed | Self::Cancelled)
    }
}

/// 一个动作作业。
#[derive(Debug, Clone)]
pub struct MotionJob {
    pub frames: u32,
    /// 作业 ID，等于「写」里那一项的 requestId。
    pub request_id: String,
    pub character_id: String,
    /// 原始提示词。
    pub prompt: String,
    pub posture: Posture,
    pub state: MotionJobState,
    /// 命中的索引条目（复用时不生成）。
    pub reused: Option<String>,
    /// 生成的源动作包 ID。
    pub source_asset_id: Option<String>,
    /// 重定向后的目标轨道资源 ID。
    pub target_asset_id: Option<String>,
    /// 失败原因，要能诊断。
    pub error: Option<String>,
}

/// 归一化提示词（仅用于动作缓存精确复用判据）：小写、折叠连续空白、去首尾标点。
/// 宁可多生成一次（ARDY-mini 约 115ms），绝不因单个公共词复用成无关动作。
pub fn normalize_prompt_for_reuse(prompt: &str) -> String {
    let folded: String = prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    folded
        .trim_matches(|c: char| matches!(c, '.' | '!' | '?' | ',' | ';' | ':' | '。' | '！' | '？' | '，' | '；' | '：'))
        .trim()
        .to_string()
}

/// 动作调度：索引查询 + 作业表。
///
/// 索引本体在 [`crate::store`]；这里只放调度判断与作业状态，
/// 免得同一条筛选规则写两遍。
#[derive(Debug, Default)]
pub struct MotionScheduler {
    jobs: HashMap<String, MotionJob>,
}

impl MotionScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    /// 决定这次是复用还是生成。
    ///
    /// 复用判据：姿态一致 **且** 归一化后的完整提示词相等。
    /// 严禁再按单个标签重叠复用——否则 clap/hips 等共享 `both`/`arms`/`down`/`their`
    /// 会被错复用成无关旧挥手，连带手部接触 IK 也读错 prompt。
    pub fn plan<'a>(
        prompt: &str,
        posture: Posture,
        index: &'a [MotionIndexEntry],
    ) -> MotionPlan<'a> {
        let tags = extract_tags(prompt);
        let want = normalize_prompt_for_reuse(prompt);
        let hit = if want.is_empty() {
            None
        } else {
            index
                .iter()
                .filter(|e| e.posture == posture)
                .find(|e| normalize_prompt_for_reuse(&e.prompt) == want)
        };
        match hit {
            Some(e) => MotionPlan::Reuse(e),
            None => MotionPlan::Generate { tags },
        }
    }

    /// 新建一个作业。同一 `requestId` 重复受理是幂等的。
    pub fn submit(
        &mut self,
        request_id: &str,
        character_id: &str,
        prompt: &str,
        posture: Posture,
    ) -> MotionJob {
        self.submit_frames(request_id, character_id, prompt, posture, 80)
    }

    pub fn submit_frames(
        &mut self,
        request_id: &str,
        character_id: &str,
        prompt: &str,
        posture: Posture,
        frames: u32,
    ) -> MotionJob {
        if let Some(j) = self.jobs.get(request_id) {
            return j.clone();
        }
        let job = MotionJob {
            frames,
            request_id: request_id.to_string(),
            character_id: character_id.to_string(),
            prompt: prompt.to_string(),
            posture,
            state: MotionJobState::Queued,
            reused: None,
            source_asset_id: None,
            target_asset_id: None,
            error: None,
        };
        self.jobs.insert(request_id.to_string(), job.clone());
        job
    }

    /// 采纳复用结果：直接把命中条目的资源当目标轨道。
    pub fn accept_reuse(&mut self, request_id: &str, entry: &MotionIndexEntry) -> bool {
        let Some(j) = self.jobs.get_mut(request_id) else {
            return false;
        };
        if j.state != MotionJobState::Queued {
            return false;
        }
        j.reused = Some(entry.motion_asset_id.clone());
        j.target_asset_id = Some(entry.motion_asset_id.clone());
        j.state = MotionJobState::Ready;
        true
    }

    /// 生成完成：登记源包并进入重定向阶段。
    ///
    /// 晚到保护：已被取消或已结束的作业不接受新结果。
    pub fn mark_generated(&mut self, request_id: &str, source_asset_id: &str) -> bool {
        let Some(j) = self.jobs.get_mut(request_id) else {
            return false;
        };
        if j.state != MotionJobState::Generating {
            return false;
        }
        j.source_asset_id = Some(source_asset_id.to_string());
        j.state = MotionJobState::Retargeting;
        true
    }

    /// 重定向完成：可以交给 Unity 播放。
    pub fn mark_retargeted(&mut self, request_id: &str, target_asset_id: &str) -> bool {
        let Some(j) = self.jobs.get_mut(request_id) else {
            return false;
        };
        if j.state != MotionJobState::Retargeting {
            return false;
        }
        j.target_asset_id = Some(target_asset_id.to_string());
        j.state = MotionJobState::Ready;
        true
    }

    /// 进入生成阶段。
    pub fn mark_generating(&mut self, request_id: &str) -> bool {
        let Some(j) = self.jobs.get_mut(request_id) else {
            return false;
        };
        if j.state != MotionJobState::Queued {
            return false;
        }
        j.state = MotionJobState::Generating;
        true
    }

    /// 失败。`reason` 要写清哪一步、什么原因。
    ///
    /// **失败不影响台词**：调用方照常推进语音队列。
    pub fn fail(&mut self, request_id: &str, reason: &str) -> bool {
        let Some(j) = self.jobs.get_mut(request_id) else {
            return false;
        };
        if j.state.is_terminal() {
            return false;
        }
        j.state = MotionJobState::Failed;
        j.error = Some(reason.to_string());
        true
    }

    /// 取消（停播或角色离场）。晚到的生成结果不会再改状态。
    pub fn cancel(&mut self, request_id: &str) -> bool {
        let Some(j) = self.jobs.get_mut(request_id) else {
            return false;
        };
        if j.state.is_terminal() {
            return false;
        }
        j.state = MotionJobState::Cancelled;
        true
    }

    pub fn get(&self, request_id: &str) -> Option<&MotionJob> {
        self.jobs.get(request_id)
    }

    /// 还没到终态的作业数。用来判「动作队列满没满」。
    ///
    /// 判据是**在途**而不是累计受理数：动作生成完就腾出位置，
    /// 拿累计数当容量的话跑几次动作之后就永远满了。
    pub fn inflight(&self) -> usize {
        self.jobs
            .values()
            .filter(|j| !j.state.is_terminal())
            .count()
    }

    /// 作业总数（含已终结未清理的）。诊断用。
    pub fn len(&self) -> usize {
        self.jobs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.jobs.is_empty()
    }

    /// 清理已终结的作业。
    pub fn sweep(&mut self) -> usize {
        let dead: Vec<String> = self
            .jobs
            .values()
            .filter(|j| j.state.is_terminal())
            .map(|j| j.request_id.clone())
            .collect();
        for id in &dead {
            self.jobs.remove(id);
        }
        dead.len()
    }
}

/// 复用还是生成。
#[derive(Debug, Clone, PartialEq)]
pub enum MotionPlan<'a> {
    Reuse(&'a MotionIndexEntry),
    Generate { tags: Vec<String> },
}

/// 目标骨骼约定。Unity 靠这个把轨道接上角色。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetargetSpec {
    /// 目标骨架版本，如 vrm0 / vrm1。
    pub skeleton_version: String,
    /// 骨骼顺序，Unity 按这个顺序读轨道。
    pub bone_order: Vec<String>,
    pub fps: u32,
    pub frame_count: u32,
    /// 根运动约定：是否带位移、位移在局部还是世界。
    pub root_motion: RootMotionMode,
}

/// 根运动处理方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RootMotionMode {
    /// 不含位移，原地播。
    InPlace,
    /// 位移在局部坐标系，由 Unity 叠到角色变换上。
    LocalOffset,
    /// 位移即世界坐标，直接设置角色位置。
    WorldPosition,
}

/// 位置与朝向的启发式：把一个源动作重定向到目标角色时，
/// 需要知道源骨架的朝向基准。这里只做常量，实测后再改。
pub const SOMA_FORWARD_AXIS: Vec3 = Vec3::new(0.0, 0.0, 1.0);

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, tags: &[&str], posture: Posture) -> MotionIndexEntry {
        MotionIndexEntry {
            motion_asset_id: id.into(),
            prompt: tags.join(" "),
            tags: tags.iter().map(|s| s.to_string()).collect(),
            posture,
            source_skeleton: "soma77".into(),
            duration_ms: 2000,
            model_config: None,
            created_at: crate::protocol::now_rfc3339(),
        }
    }

    #[test]
    fn tags_are_lowercased_and_stopwords_dropped() {
        let tags = extract_tags("A person waves their right hand.");
        assert!(tags.contains(&"waves".to_string()));
        assert!(tags.contains(&"right".to_string()));
        assert!(!tags.contains(&"person".to_string()), "停用词该滤掉");
        assert!(!tags.contains(&"a".to_string()));
    }

    #[test]
    fn reuse_requires_matching_posture() {
        let idx = vec![entry("m1", &["wave", "hand"], Posture::Standing)];
        assert!(matches!(
            MotionScheduler::plan("Wave hand.", Posture::Standing, &idx),
            MotionPlan::Reuse(e) if e.motion_asset_id == "m1"
        ));
        assert!(
            matches!(
                MotionScheduler::plan("wave hand", Posture::Sitting, &idx),
                MotionPlan::Generate { .. }
            ),
            "坐着的不能复用站着的动作"
        );
    }

    #[test]
    fn unrelated_prompts_sharing_common_word_never_reuse() {
        let idx = vec![MotionIndexEntry {
            motion_asset_id: "wave1".into(),
            prompt: "A person raises the right hand above shoulder height, waves twice from side to side, then lowers the right arm back down to the side.".into(),
            tags: extract_tags("A person raises the right hand above shoulder height, waves twice from side to side, then lowers the right arm back down to the side."),
            posture: Posture::Standing,
            source_skeleton: "ardy_core27".into(),
            duration_ms: 4000,
            model_config: None,
            created_at: crate::protocol::now_rfc3339(),
        }];
        assert!(matches!(
            MotionScheduler::plan(
                "A person stands facing forward and claps their hands together rhythmically in front of their chest, then lowers both arms.",
                Posture::Standing,
                &idx,
            ),
            MotionPlan::Generate { .. }
        ));
        assert!(matches!(
            MotionScheduler::plan(
                "A person stands straight with both hands resting firmly on their hips and elbows bent outward, then relaxes both arms down.",
                Posture::Standing,
                &idx,
            ),
            MotionPlan::Generate { .. }
        ));
    }

    #[test]
    fn empty_tags_never_reuse() {
        let idx = vec![entry("m1", &["wave"], Posture::Standing)];
        assert!(matches!(
            MotionScheduler::plan("a person", Posture::Standing, &idx),
            MotionPlan::Generate { .. }
        ));
    }

    #[test]
    fn job_lifecycle_generate_then_retarget() {
        let mut s = MotionScheduler::new();
        s.submit("r1", "fish", "wave", Posture::Standing);
        assert!(s.mark_generating("r1"));
        assert!(s.mark_generated("r1", "asset-src"));
        assert!(s.mark_retargeted("r1", "asset-tgt"));
        let j = s.get("r1").unwrap();
        assert_eq!(j.state, MotionJobState::Ready);
        assert_eq!(j.target_asset_id.as_deref(), Some("asset-tgt"));
    }

    #[test]
    fn cancelled_job_ignores_late_results() {
        let mut s = MotionScheduler::new();
        s.submit("r1", "fish", "wave", Posture::Standing);
        s.mark_generating("r1");
        s.cancel("r1");
        assert!(!s.mark_generated("r1", "asset-src"), "取消后不接受生成结果");
        assert_eq!(s.get("r1").unwrap().state, MotionJobState::Cancelled);
    }

    #[test]
    fn failure_records_reason_and_is_terminal() {
        let mut s = MotionScheduler::new();
        s.submit("r1", "fish", "wave", Posture::Standing);
        s.mark_generating("r1");
        assert!(s.fail("r1", "Kimodo 超时 60000ms"));
        let j = s.get("r1").unwrap();
        assert_eq!(j.state, MotionJobState::Failed);
        assert!(j.error.as_deref().unwrap().contains("超时"));
        assert!(!s.fail("r1", "再失败一次"), "终态之后不再改");
    }

    #[test]
    fn duplicate_submit_is_idempotent() {
        let mut s = MotionScheduler::new();
        let a = s.submit("r1", "fish", "wave", Posture::Standing);
        let b = s.submit("r1", "fish", "wave", Posture::Standing);
        assert_eq!(a.request_id, b.request_id);
        assert_eq!(a.state, b.state);
    }
}
