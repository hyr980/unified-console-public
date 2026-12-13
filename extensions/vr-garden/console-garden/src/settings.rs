//! 四个运行时开关：3 个模型子进程 + 1 个并发模式。
//!
//! # 为什么单独一个模块
//!
//! 这四项都有同一条纪律：**可以查、可以切、切完重启还在**，而且
//! **关着就真的不干活、并且明确说没接通**。把「开关状态」和「开关生效」
//! 写散在 http 层、models 层、wake 层，就会出现「配置显示开着、
//! 实际没拉起」或反过来——那种 bug 没有任何报错，只表现为「叫了没反应」。
//!
//! # 默认值（蓝图 §三.3 定案）
//!
//! | 开关 | 默认 | 理由 |
//! | --- | --- | --- |
//! | `speech_input` | `false` | 转写要跑 SenseVoice + emotion2vec，CPU 吃满 |
//! | `speech_output` | `false` | TTS 要跑 MOSS ONNX |
//! | `motion` | `false` | Kimodo 要占 GPU 跑 30 步扩散 |
//! | `concurrency_mode` | **`true`** | 并发只是「允许多开一套槽位」，不预先吃资源 |
//!
//! 前三个是**重型模型子进程**，默认全关是为了「不开也能跑通全链路」；
//! 并发模式默认开是因为它本身不占资源，只是决定 ≥2 个 AI 在场时**要不要**
//! 再分配第二套槽位。
//!
//! # 持久化
//!
//! 落在 `GARDEN_DATA_DIR/switches.json`，**不塞进 garden.db**。
//!
//! 理由：`garden.db` 是「现场事实」（场景快照、事件去重、发言队列），
//! 删库重来是合理的运维动作。开关是「这台机器怎么装」的偏好，
//! 不该跟着现场数据一起被删。而且 `switches.json` 可以直接 `cat` 出来看，
//! 排障时省一步。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::models::ModelRole;

/// 三个模型子进程的开关名。与 [`ModelRole`] 一一对应。
pub const MODEL_SWITCHES: [&str; 3] = ["speech_output", "motion", "speech_input"];

/// 开关文件的文件名。
pub const SWITCHES_FILE: &str = "switches.json";

/// 四个运行时开关。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Switches {
    /// 语音转写（SenseVoice + emotion2vec 共用一个子进程）。
    #[serde(default)]
    pub speech_input: bool,
    /// 语音合成（MOSS TTS）。
    #[serde(default)]
    pub speech_output: bool,
    /// 动作生成与重定向（Kimodo）。
    #[serde(default)]
    pub motion: bool,
    /// 并发模式：默认**开**。
    #[serde(default = "default_true")]
    pub concurrency_mode: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Switches {
    /// 默认值 = 「3 关 1 开」。这是蓝图定的，不是口味。
    fn default() -> Self {
        Self {
            speech_input: false,
            speech_output: false,
            motion: false,
            concurrency_mode: true,
        }
    }
}

impl Switches {
    /// 该模型模块是否开启。
    ///
    /// 放在 `Switches` 上而不是只在 `SwitchStore` 上，因为两处都要用：
    /// 持有 store 的地方（`has_role` / `require_adapter`）和只拿到一份
    /// 快照的地方（`/v1/status` 的回显）。两边各写一遍 match 迟早漂开。
    pub fn model_enabled(&self, role: ModelRole) -> bool {
        match role {
            ModelRole::SpeechOutput => self.speech_output,
            ModelRole::Motion => self.motion,
            ModelRole::SpeechInput => self.speech_input,
        }
    }
}

/// 单字段补丁：跟 `console_shared::store::FieldPatch` 同一套语义。
/// **为什么不能直接用 `Option<bool>`**：那样 `null` 与「没写这个键」分不开，
/// 而 `POST /v1/config/switches` 必须能表达三种意图——不动、改、显式写 false。
/// 用 `Option<bool>` 的话 `{"speech_input": false}` 与 `{}` 都是 `None`，
/// 于是「想关掉」变成「没反应」，切开关的人会以为接口坏了。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Toggle {
    #[default]
    Keep,
    Set(bool),
}

impl Toggle {
    pub fn apply(self, old: bool) -> bool {
        match self {
            Toggle::Keep => old,
            Toggle::Set(v) => v,
        }
    }

    /// 从 JSON 对象的一个键解出来：缺键 = Keep，`null` 也当 Keep（不改），
    /// 布尔值 = Set。别的一律当非法，由调用方回 400。
    pub fn from_json(obj: &serde_json::Map<String, serde_json::Value>, key: &str) -> Result<Self, String> {
        match obj.get(key) {
            None | Some(serde_json::Value::Null) => Ok(Toggle::Keep),
            Some(serde_json::Value::Bool(b)) => Ok(Toggle::Set(*b)),
            Some(other) => Err(format!("{key} 必须是布尔值，收到 {other}")),
        }
    }
}

/// `POST /v1/config/switches` 的请求体：只写想改的那几项。
///
/// 用显式四字段而不是 `HashMap`：拼错的键要能**报错**，
/// 不然 `{"concurrenyMode": false}` 会被静默忽略，切了没反应还没人知道。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SwitchPatch {
    pub speech_input: Option<bool>,
    pub speech_output: Option<bool>,
    pub motion: Option<bool>,
    pub concurrency_mode: Option<bool>,
}

impl SwitchPatch {
    pub fn apply(&self, old: &Switches) -> Switches {
        Switches {
            speech_input: self.speech_input.unwrap_or(old.speech_input),
            speech_output: self.speech_output.unwrap_or(old.speech_output),
            motion: self.motion.unwrap_or(old.motion),
            concurrency_mode: self.concurrency_mode.unwrap_or(old.concurrency_mode),
        }
    }

    /// 是否一项都没改。空补丁回 400：调用方多半拼错了键，
    /// 回 200「成功」会让人以为已经生效。
    pub fn is_empty(&self) -> bool {
        self.speech_input.is_none()
            && self.speech_output.is_none()
            && self.motion.is_none()
            && self.concurrency_mode.is_none()
    }
}

/// 并发槽位的分配结果。
///
/// `active_slots` 是**真正生效**的套位数，不是「配置里允许几套」。
/// 这两个数必须分开报，否则「开关开着但只有 1 个 AI」会被误读成「并发没生效」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotPlan {
    /// 在场 AI 数。
    pub present_ai: usize,
    /// 实际分配的槽位数：1 或 2。
    pub active_slots: usize,
    /// 并发模式开关的值（回显，便于一眼看出是哪条规则在起作用）。
    pub concurrency_mode: bool,
    /// 为什么是这个套位数，一句人话（写进 `/v1/status`，排障时不用读代码）。
    pub reason: &'static str,
}

/// 按「在场 AI 数 + 并发开关」算该给几套槽位。
///
/// 规则（蓝图 §三.3，别改语义）：
/// - 场内仅 1 个 AI（或 0 个）→ **恒 1 套**。人不在，第二套没有任何用处。
/// - ≥2 个 AI 且 `concurrency_mode == true` → **2 套**。
/// - ≥2 个 AI 且 `concurrency_mode == false` → **强制共用 1 套串行**，省资源。
///
/// 上限就是 2：这个上限来自蓝图「是否启动第 2 套并发实例」，
/// 不是「有几个 AI 就开几套」。三个人也不会开第三套——那会把机器跑爆，
/// 而第二套之后收益已经很小了。
pub fn plan_slots(present_ai: usize, concurrency_mode: bool) -> SlotPlan {
    if present_ai < 2 {
        SlotPlan {
            present_ai,
            active_slots: 1,
            concurrency_mode,
            reason: if present_ai == 0 {
                "场内没有 AI，仍保留 1 套待命槽位"
            } else {
                "场内仅 1 个 AI，按规则始终只用 1 套"
            },
        }
    } else if concurrency_mode {
        SlotPlan {
            present_ai,
            active_slots: 2,
            concurrency_mode,
            reason: "≥2 个 AI 且并发模式开启，启用第 2 套并发槽位",
        }
    } else {
        SlotPlan {
            present_ai,
            active_slots: 1,
            concurrency_mode,
            reason: "≥2 个 AI 但并发模式关闭，强制共用 1 套串行",
        }
    }
}

/// 开关的持有者：内存一份 + 落盘一份。
///
/// 每次 `set` 都立即落盘（不是攒着定时写）。理由：这是**人手动切**的低频操作，
/// 一天切不了几次，同步写一次文件的开销完全可以忽略；而「切完立刻断电」时
/// 丢掉的开关状态会让人怀疑按钮坏了。
pub struct SwitchStore {
    path: PathBuf,
    current: Switches,
}

impl SwitchStore {
    /// 从 `data_dir/switches.json` 读；文件不存在或坏了就落默认真值。
    ///
    /// ⚠️ 文件坏了**不报错退出**：一个手改坏的 JSON 不该让整个花园起不来。
    ///    但也**不静默**——打一条 warn 说清楚「回落到默认值了」，
    ///    否则用户会以为自己的配置生效了。
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(SWITCHES_FILE);
        let current = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<Switches>(&raw) {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(
                        "{} 解析失败（{e}），开关回落到默认值：3 个模型关、并发模式开",
                        path.display()
                    );
                    Switches::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Switches::default(),
            Err(e) => {
                tracing::warn!("{} 读不出来（{e}），开关回落到默认值", path.display());
                Switches::default()
            }
        };
        Self { path, current }
    }

    pub fn get(&self) -> Switches {
        self.current.clone()
    }

    /// 该模型模块是否开启。转发到 [`Switches::model_enabled`]——
    /// 判定只留一处正本。
    pub fn model_enabled(&self, role: ModelRole) -> bool {
        self.current.model_enabled(role)
    }

    /// 改几项并落盘。**内存只在落盘成功后才改**，避免「显示改成功了、
    /// 重启又变回去」。
    pub fn patch(&mut self, patch: &SwitchPatch) -> Result<Switches, String> {
        let next = patch.apply(&self.current);
        if next == self.current {
            return Ok(next);
        }
        if let Err(e) = write_switches(&self.path, &next) {
            return Err(format!("开关落盘失败（未生效）：{e}"));
        }
        self.current = next.clone();
        Ok(next)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 原子写开关文件：先写临时文件再改名。
///
/// 直接 `write` 到目标文件的话，写到一半断电会留下半截 JSON；
/// 下次启动读不出来就回默认值，用户的开关全丢——而且这个过程**不报错**。
fn write_switches(path: &Path, s: &Switches) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut text = serde_json::to_string_pretty(s)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    text.push('\n');
    let tmp = path.with_extension("json.part");
    std::fs::write(&tmp, text.as_bytes())?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认值必须是「3 关 1 开」。这条钉的是蓝图定案，不是实现细节。
    #[test]
    fn defaults_are_three_off_one_on() {
        let s = Switches::default();
        assert!(!s.speech_input, "speech_input 默认关");
        assert!(!s.speech_output, "speech_output 默认关");
        assert!(!s.motion, "motion 默认关");
        assert!(s.concurrency_mode, "concurrency_mode 默认开");
    }

    /// 缺字段的 JSON 也要落到「3 关 1 开」，不能因为缺 `concurrencyMode`
    /// 就变成 false（`serde(default)` 在此处必须是 true）。
    #[test]
    fn partial_json_keeps_concurrency_on() {
        let s: Switches = serde_json::from_str(r#"{"motion": true}"#).unwrap();
        assert!(s.motion);
        assert!(
            s.concurrency_mode,
            "缺 concurrencyMode 时必须回到 true，不能落到 bool::default() = false"
        );
        assert!(!s.speech_input);
    }

    #[test]
    fn label_roundtrips_as_camel_case() {
        let s = Switches {
            speech_input: true,
            speech_output: false,
            motion: true,
            concurrency_mode: false,
        };
        let v = serde_json::to_value(&s).unwrap();
        assert_eq!(v["speechInput"], true);
        assert_eq!(v["speechOutput"], false);
        assert_eq!(v["motion"], true);
        assert_eq!(v["concurrencyMode"], false);
    }

    #[test]
    fn patch_only_touches_named_fields() {
        let old = Switches::default();
        let patch = SwitchPatch {
            motion: Some(true),
            ..Default::default()
        };
        let next = patch.apply(&old);
        assert!(next.motion);
        assert!(next.concurrency_mode, "没提的字段不许被动");
        assert!(!next.speech_input);
    }

    /// 拼错的键必须报错，不能静默忽略。
    #[test]
    fn unknown_patch_key_is_rejected() {
        let r: Result<SwitchPatch, _> =
            serde_json::from_str(r#"{"concurrenyMode": false}"#);
        assert!(r.is_err(), "拼错的键应当直接报错");
    }

    /// 空补丁要能识别出来（调用方据此回 400）。
    #[test]
    fn empty_patch_is_detected() {
        let p: SwitchPatch = serde_json::from_str("{}").unwrap();
        assert!(p.is_empty());
        let p2: SwitchPatch = serde_json::from_str(r#"{"motion": false}"#).unwrap();
        assert!(!p2.is_empty());
    }

    /// 四种组合：0 个 AI / 1 个 AI 恒 1 套；≥2 开→2 套；≥2 关→1 套。
    #[test]
    fn slot_plan_covers_four_combinations() {
        // 0 个 AI：仍然 1 套待命
        let p = plan_slots(0, true);
        assert_eq!(p.active_slots, 1);
        // 1 个 AI：恒 1 套，**并发开关开着也一样**
        assert_eq!(plan_slots(1, true).active_slots, 1);
        assert_eq!(plan_slots(1, false).active_slots, 1);
        // ≥2 个 AI + 开 → 2 套
        let on = plan_slots(2, true);
        assert_eq!(on.active_slots, 2);
        assert_eq!(on.present_ai, 2);
        assert_eq!(plan_slots(3, true).active_slots, 2, "上限是 2，不是 N");
        // ≥2 个 AI + 关 → 1 套串行
        assert_eq!(plan_slots(2, false).active_slots, 1);
        assert_eq!(plan_slots(9, false).active_slots, 1);
    }

    /// 持久化：写出去再读回来必须一模一样。
    #[test]
    fn switches_survive_a_reopen() {
        let tmp = tempfile::TempDir::new().unwrap();
        {
            let mut store = SwitchStore::open(tmp.path());
            assert_eq!(store.get(), Switches::default(), "首次打开是默认值");
            let next = store
                .patch(&SwitchPatch {
                    speech_input: Some(true),
                    concurrency_mode: Some(false),
                    ..Default::default()
                })
                .expect("落盘该成功");
            assert!(next.speech_input);
            assert!(!next.concurrency_mode);
        }
        // 「重启」
        let reopened = SwitchStore::open(tmp.path());
        assert!(reopened.get().speech_input, "重启后 speech_input 要还在");
        assert!(
            !reopened.get().concurrency_mode,
            "重启后 concurrency_mode 要还在"
        );
        assert!(!reopened.get().motion, "没改过的仍是默认关");
    }

    /// 文件坏了不能把服务拖死，但必须回落默认值（而不是当成全开）。
    #[test]
    fn corrupt_file_falls_back_to_defaults() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join(SWITCHES_FILE), b"{ this is not json").unwrap();
        let store = SwitchStore::open(tmp.path());
        assert_eq!(store.get(), Switches::default());
    }

    /// `model_enabled` 必须按角色分别读，不能四个开关串成一个。
    #[test]
    fn model_enabled_is_per_role() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = SwitchStore::open(tmp.path());
        store
            .patch(&SwitchPatch {
                speech_output: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert!(store.model_enabled(ModelRole::SpeechOutput));
        assert!(!store.model_enabled(ModelRole::SpeechInput));
        assert!(!store.model_enabled(ModelRole::Motion));
    }
}
