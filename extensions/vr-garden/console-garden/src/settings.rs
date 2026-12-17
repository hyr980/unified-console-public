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

/// 八个运行时开关。
///
/// # 阶段 B 的升级（2026-12-14）
///
/// 从「3 个模型 + 并发」扩到八项，核心变化是引入 **`vrMode` 母开关**：
///
/// | 开关 | 默认 | 与其它项的关系 |
/// | --- | --- | --- |
/// | `vrMode` | `false` | **母开关**：开 ⇒ 拉 3 个模型全开 + `hearingRouting` 锁定开；关 ⇒ 3 个模型全关 + `hearingRouting` 解锁 |
/// | `speechInput` | `false` | VR 模式下仍可单独关（省资源） |
/// | `speechOutput` | `false` | 同上 |
/// | `motion` | `false` | 同上 |
/// | `hearingRouting` | `false` | VR 模式下**强制 `true` 且锁定**，尝试关掉回 400 |
/// | `randomWake` | `false` | 空闲随机唤醒，与 VR 无关 |
/// | `lanEnabled` | `false` | 局域网开放偏好，与 VR 无关（VR 也可能走本机回环） |
/// | `concurrencyMode` | **`true`** | **完全独立于 `vrMode`**，开关 VR 绝不碰它 |
///
/// ⚠️ `concurrencyMode` 的独立性是**红线**，不是口味：它管的是「≥2 个 AI 在场
///    时给几套槽位」，而 VR 模式管的是「有没有重型模型在跑」。把两者绑在一起，
///    就会在「关掉 VR 之后并发也被悄悄改掉」这种没人预期的行为上炸——
///    而这类联动错误**没有任何报错**，只表现为「明明没动过，怎么就变了」。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Switches {
    /// VR 模式母开关。见类型文档的联动表。
    #[serde(default)]
    pub vr_mode: bool,
    /// 语音转写（SenseVoice + emotion2vec 共用一个子进程）。
    #[serde(default)]
    pub speech_input: bool,
    /// 语音合成（MOSS TTS）。
    #[serde(default)]
    pub speech_output: bool,
    /// 动作生成与重定向（Kimodo）。
    #[serde(default)]
    pub motion: bool,
    /// 听觉距离路由：关着时全场在场角色都听见；开着按 5m/15m 路由。
    #[serde(default)]
    pub hearing_routing: bool,
    /// 空闲随机唤醒。
    #[serde(default)]
    pub random_wake: bool,
    /// 局域网开放偏好。**只是偏好**——真正的监听地址由 supervisor 注入
    /// 的 `GARDEN_LISTEN_HOST` 决定，这里存的是「用户想不想开」。
    #[serde(default)]
    pub lan_enabled: bool,
    /// 并发模式：默认**开**。与 `vrMode` 完全独立。
    #[serde(default = "default_true")]
    pub concurrency_mode: bool,
}

fn default_true() -> bool {
    true
}

impl Default for Switches {
    /// 默认值 = 「3 关 1 开 + 其余关」。这是蓝图定的，不是口味。
    fn default() -> Self {
        Self {
            vr_mode: false,
            speech_input: false,
            speech_output: false,
            motion: false,
            hearing_routing: false,
            random_wake: false,
            lan_enabled: false,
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
    pub fn from_json(
        obj: &serde_json::Map<String, serde_json::Value>,
        key: &str,
    ) -> Result<Self, String> {
        match obj.get(key) {
            None | Some(serde_json::Value::Null) => Ok(Toggle::Keep),
            Some(serde_json::Value::Bool(b)) => Ok(Toggle::Set(*b)),
            Some(other) => Err(format!("{key} 必须是布尔值，收到 {other}")),
        }
    }
}

/// `POST /v1/config/switches` 的请求体：只写想改的那几项。
///
/// 用显式字段而不是 `HashMap`：拼错的键要能**报错**，
/// 不然 `{"concurrenyMode": false}` 会被静默忽略，切了没反应还没人知道。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SwitchPatch {
    pub vr_mode: Option<bool>,
    pub speech_input: Option<bool>,
    pub speech_output: Option<bool>,
    pub motion: Option<bool>,
    pub hearing_routing: Option<bool>,
    pub random_wake: Option<bool>,
    pub lan_enabled: Option<bool>,
    pub concurrency_mode: Option<bool>,
}

impl SwitchPatch {
    /// 只把**写了的**那几项盖到旧值上。联动**不在这里做**，见 [`resolve`]。
    ///
    /// ⚠️ 为什么联动要单独一个函数而不是写在这个 `apply` 里：
    ///    联动是**规则**，`apply` 是**赋值**。混在一起的结果是
    ///    「直接构造一个 `Switches` 字面量（测试、反序列化恢复）就绕过了联动」，
    ///    于是同一个状态有两个来路、两套结果。
    pub fn apply(&self, old: &Switches) -> Switches {
        Switches {
            vr_mode: self.vr_mode.unwrap_or(old.vr_mode),
            speech_input: self.speech_input.unwrap_or(old.speech_input),
            speech_output: self.speech_output.unwrap_or(old.speech_output),
            motion: self.motion.unwrap_or(old.motion),
            hearing_routing: self.hearing_routing.unwrap_or(old.hearing_routing),
            random_wake: self.random_wake.unwrap_or(old.random_wake),
            lan_enabled: self.lan_enabled.unwrap_or(old.lan_enabled),
            concurrency_mode: self.concurrency_mode.unwrap_or(old.concurrency_mode),
        }
    }

    /// 是否一项都没改。空补丁回 400：调用方多半拼错了键，
    /// 回 200「成功」会让人以为已经生效。
    pub fn is_empty(&self) -> bool {
        self.vr_mode.is_none()
            && self.speech_input.is_none()
            && self.speech_output.is_none()
            && self.motion.is_none()
            && self.hearing_routing.is_none()
            && self.random_wake.is_none()
            && self.lan_enabled.is_none()
            && self.concurrency_mode.is_none()
    }

    /// 这次补丁有没有**直接**点名 `key`（不关心值）。
    ///
    /// 用途：`vrMode=true` 期间想关 `hearingRouting` 要回 400。判据必须是
    /// 「有没有点名这项」，不能看「结果值变没变」——值本来就锁在 true 时，
    /// 「关」这个动作在结果上看不出来，但意图必须被拒。
    ///
    /// 另一个消费点：局域网不许改 `lanEnabled`（`http::status::set_switches`）。
    /// 那里同样只能看「有没有点名」，因为值可能本来就等于它想设的那个。
    pub fn names(&self, key: &str) -> bool {
        match key {
            "speech_input" => self.speech_input.is_some(),
            "speech_output" => self.speech_output.is_some(),
            "motion" => self.motion.is_some(),
            "hearing_routing" => self.hearing_routing.is_some(),
            "random_wake" => self.random_wake.is_some(),
            "lan_enabled" => self.lan_enabled.is_some(),
            "concurrency_mode" => self.concurrency_mode.is_some(),
            "vr_mode" => self.vr_mode.is_some(),
            _ => false,
        }
    }
}

/// 把一份补丁落成**最终生效**的开关，含全部联动与锁定检查。
///
/// 这是开关联动的**唯一正本**。`SwitchStore::patch`、`main.rs` 启动、
/// 反序列化恢复都必须过这里，否则「同一个状态不同来路」的问题会复活。
///
/// # 联动规则（逐条都能对上任务书）
///
/// 1. `vrMode` 由 `false → true`：3 个模型全置 `true`，`hearingRouting` 置 `true`。
/// 2. `vrMode` 由 `true → false`：3 个模型全置 `false`（卸载释放资源），
///    `hearingRouting` **保持原值不重置**（改回可自由开关的普通项，不是强行关掉）。
/// 3. `vrMode == true` 期间：3 个模型子开关仍可单独开关；
///    `hearingRouting` 被锁死为 `true`，补丁里若点名了它就报错。
/// 4. `concurrencyMode`：**任何情况下都不被 `vrMode` 影响**。
/// 5. `vrMode` 没在这份补丁里出现 ⇒ 按「不进不出」处理，
///    既不强制拉满模型，也不清空它们（用户就是在单独调某个模型开关）。
///
/// ⚠️ 第 1 条要**先看旧值**再判断：`vrMode` 本来就是 `true`、用户又传
///    `{"vrMode": true}`（幂等重放），此时**不该**把用户手动关掉的模型开关
///    再拉起来。判据是「状态真的变了」，不是「补丁里有这个键」。
pub fn resolve(old: &Switches, patch: &SwitchPatch) -> Result<Switches, String> {
    let mut next = patch.apply(old);

    // ── 第 3 条：VR 模式期间锁死 hearingRouting ──────────────────────
    //
    // ⚠️ 判据用 `next.vr_mode`（联动后的结果），不是 `old.vr_mode`。
    //    因为 `{"vrMode": true, "hearingRouting": false}` 这个组合必须被拒：
    //    VR 模式下听到全场是**功能前提**（3D 声音定位不路由就没意义）。
    if next.vr_mode && patch.names("hearing_routing") && patch.hearing_routing == Some(false) {
        return Err(
            "vrMode 开启期间 hearingRouting 强制为 true 且不可关闭；要关请先设 vrMode=false".into(),
        );
    }

    // ── 第 1 / 2 条：母开关的真状态迁移 ────────────────────────────────
    //
    // 只看 `vr_mode` 这个布尔量发生了翻转，不看补丁里写没写。
    if next.vr_mode != old.vr_mode {
        if next.vr_mode {
            // 开 VR ⇒ 拉满
            next.speech_input = true;
            next.speech_output = true;
            next.motion = true;
            next.hearing_routing = true;
        } else {
            // 关 VR ⇒ 三个重型模型全关（释放显存/CPU）。
            next.speech_input = false;
            next.speech_output = false;
            next.motion = false;
            // hearingRouting 不再被锁，值保持原样。
            //
            // ⚠️ 为什么不是「也关掉」：VR 关了之后 2D 沙盘还在用，
            //    听不听得见全场是 2D 那边的既有行为。顺手关掉会让
            //    「退 VR 之后 2D 里所有人都能听见」这个默认行为被悄悄改掉。
        }
    }

    // ── 第 3 条后半：VR 模式下 hearingRouting 恒 true ──────────────────
    //
    // 兜一道：不管补丁怎么绕，只要 vrMode 生效，它就必须是 true。
    // 这比只靠上面那个 Err 更稳 —— 那种「靠拒绝来保证不变量」的写法，
    // 一旦有第三条路径进来（反序列化恢复、手改 JSON）就守不住了。
    if next.vr_mode {
        next.hearing_routing = true;
    }

    // ── 第 4 条：concurrencyMode 绝不被动 ─────────────────────────────
    //
    // 这一行是**显式的**，不是靠"上面没写它"来保证。
    // 将来谁在联动里加了一句 `next.concurrency_mode = ...`，这行会让它失效，
    // 而对应的测试会当场红 —— 这正是想要的效果。
    next.concurrency_mode = patch.concurrency_mode.unwrap_or(old.concurrency_mode);

    Ok(next)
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
                Ok(s) => repair_loaded(s, &path),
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
    ///
    /// ⚠️ 补丁一律过 [`resolve`]，联动与锁定检查都在那边。
    ///    这里只负责「算 → 写 → 生效」三步，不重复实现任何规则。
    pub fn patch(&mut self, patch: &SwitchPatch) -> Result<Switches, String> {
        let next = resolve(&self.current, patch)?;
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

/// 修正在盘上读到的自相矛盾组合。
///
/// # 为什么不在 `resolve` 里一把做完就够
///
/// `resolve` 里的 Err 只挡得住**走 API 的那条路**。`switches.json` 是可以直接
/// 手改的（文档里就写着"排障时省一步，直接 cat"），而且断电、外部脚本、
/// 降级回滚都能造出「`vrMode=true` 但 `hearingRouting=false`」这种组合。
///
/// 这种状态一旦进内存，就会出现：界面显示"VR 已开"、角色却是 5 米外听不见。
/// 排查时第一个被怀疑的是听觉路由算法，而真凶是配置文件。
///
/// ⇒ 加载时**修复并记一条 warn**，不静默、不退化成默认值（用户其它开关还是有意义的）。
///
/// ⚠️ 修完**立刻写回**：只改内存的话，下次启动又读回坏值，
///    表现出来就是「每次都提示一次」而用户什么也没做。
fn repair_loaded(mut s: Switches, path: &Path) -> Switches {
    if s.vr_mode && !s.hearing_routing {
        tracing::warn!(
            "{} 里 vrMode=true 但 hearingRouting=false（自相矛盾），已修正为 true",
            path.display()
        );
        s.hearing_routing = true;
        if let Err(e) = write_switches(path, &s) {
            tracing::warn!("修正后的开关写回失败（内存中已生效）：{e}");
        }
        return s;
    }
    // VR 模式下模型开关可能是全关的（用户手动关过），这是**合法的**，
    // 不做修正 —— 任务书明确允许 VR 期间各自独立开关。
    s
}

/// 原子写开关文件（2026-12-18 UC-P-L1：改用共享正本 `atomic_file::write_text_atomic`：
/// 唯一临时文件 + 失败清理，与 `members.rs` / `voices.rs` 同口径）。
///
/// 直接 `write` 到目标文件的话，写到一半断电会留下半截 JSON；
/// 下次启动读不出来就回默认值，用户的开关全丢——而且这个过程**不报错**。
fn write_switches(path: &Path, s: &Switches) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(s)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    text.push('\n');
    crate::atomic_file::write_text_atomic(path, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 默认值必须是「3 关 1 开 + 其余关」。这条钉的是蓝图定案，不是实现细节。
    #[test]
    fn defaults_are_three_off_one_on() {
        let s = Switches::default();
        assert!(!s.vr_mode, "vrMode 默认关");
        assert!(!s.speech_input, "speech_input 默认关");
        assert!(!s.speech_output, "speech_output 默认关");
        assert!(!s.motion, "motion 默认关");
        assert!(
            !s.hearing_routing,
            "hearingRouting 默认关（2D 沙盘全场可闻）"
        );
        assert!(!s.random_wake, "randomWake 默认关");
        assert!(!s.lan_enabled, "lanEnabled 默认关");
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
            ..Switches::default()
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
        let r: Result<SwitchPatch, _> = serde_json::from_str(r#"{"concurrenyMode": false}"#);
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

    // ── 阶段 B：vrMode 联动 ────────────────────────────────────────────

    /// **vrMode 开 ⇒ 三个模型全开 + hearingRouting 强制开。**
    ///
    /// 这条守的是「开 VR 但模型没起来」——那种状态在界面上显示"VR 已开"，
    /// 实际角色听不见也说不出，一点报错都没有。
    #[test]
    fn vr_mode_on_pulls_up_all_three_models_and_hearing() {
        let old = Switches::default();
        let next = resolve(
            &old,
            &SwitchPatch {
                vr_mode: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(next.vr_mode);
        assert!(next.speech_input, "vrMode 开必须拉 speechInput");
        assert!(next.speech_output, "vrMode 开必须拉 speechOutput");
        assert!(next.motion, "vrMode 开必须拉 motion");
        assert!(next.hearing_routing, "vrMode 开必须拉 hearingRouting");
    }

    /// **vrMode 关 ⇒ 三个模型全关。**
    ///
    /// 关 VR 的目的就是**释放显存和 CPU**。如果只改 vrMode 标志而不关子进程，
    /// 用户的"关掉"就只是界面上变了个字，GPU 还在满负荷跑 —— 这正是
    /// 任务书要的"卸载释放资源"。
    #[test]
    fn vr_mode_off_unloads_all_three_models() {
        let old = Switches {
            vr_mode: true,
            speech_input: true,
            speech_output: true,
            motion: true,
            hearing_routing: true,
            ..Switches::default()
        };
        let next = resolve(
            &old,
            &SwitchPatch {
                vr_mode: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!next.vr_mode);
        assert!(!next.speech_input, "vrMode 关必须卸 speechInput");
        assert!(!next.speech_output, "vrMode 关必须卸 speechOutput");
        assert!(!next.motion, "vrMode 关必须卸 motion");
    }

    /// VR 模式下 hearingRouting 关不掉：**必须报错**，不能静默无视。
    ///
    /// 静默把 `false` 改回 `true` 会让调用方以为关成功了，然后疑惑
    /// "为什么还是听不见远处的人"。回 400 才是诚实的。
    #[test]
    fn vr_mode_locks_hearing_routing_on() {
        let old = Switches {
            vr_mode: true,
            speech_input: true,
            speech_output: true,
            motion: true,
            hearing_routing: true,
            ..Switches::default()
        };
        let err = resolve(
            &old,
            &SwitchPatch {
                hearing_routing: Some(false),
                ..Default::default()
            },
        )
        .expect_err("VR 模式下关 hearingRouting 必须被拒");
        assert!(
            err.contains("hearingRouting"),
            "报错要点名是哪个开关：{err}"
        );

        // 同一个补丁里既开 VR 又关 hearing，也要拒（顺序不能绕过锁）。
        let err2 = resolve(
            &Switches::default(),
            &SwitchPatch {
                vr_mode: Some(true),
                hearing_routing: Some(false),
                ..Default::default()
            },
        )
        .expect_err("同一补丁里开 VR 又关 hearing 也必须被拒");
        assert!(err2.contains("hearingRouting"));
    }

    /// VR 模式下三个模型子开关**仍可各自独立开关**。
    ///
    /// 任务书明确要求这一条。如果写成"VR 模式下全锁死"，
    /// 用户就没法在 VR 里临时关掉占显存最狠的 motion。
    #[test]
    fn vr_mode_still_allows_individual_model_toggles() {
        let old = Switches {
            vr_mode: true,
            speech_input: true,
            speech_output: true,
            motion: true,
            hearing_routing: true,
            ..Switches::default()
        };
        let next = resolve(
            &old,
            &SwitchPatch {
                motion: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(next.vr_mode, "没动 vrMode，它该保持开");
        assert!(!next.motion, "motion 该被单独关掉");
        assert!(next.speech_input, "没点名的 speechInput 不许被动");
        assert!(next.speech_output);
        assert!(next.hearing_routing, "hearingRouting 仍被锁在 true");
    }

    /// **concurrencyMode 完全独立于 vrMode。**
    ///
    /// 这条是红线测试：开关 VR 绝不能顺手改并发模式。
    /// 两个方向都要测——只测一个方向的话，"开 VR 顺手关并发"这种单边错误会漏。
    #[test]
    fn vr_mode_never_touches_concurrency_mode() {
        // 情形一：并发关着，开 VR ⇒ 并发仍是关
        let old = Switches {
            concurrency_mode: false,
            ..Switches::default()
        };
        let on = resolve(
            &old,
            &SwitchPatch {
                vr_mode: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            !on.concurrency_mode,
            "开 VR 不许把 concurrencyMode 改成 true"
        );

        // 情形二：并发开着，关 VR ⇒ 并发仍是开
        let old2 = Switches {
            vr_mode: true,
            speech_input: true,
            speech_output: true,
            motion: true,
            hearing_routing: true,
            concurrency_mode: true,
            ..Switches::default()
        };
        let off = resolve(
            &old2,
            &SwitchPatch {
                vr_mode: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            off.concurrency_mode,
            "关 VR 不许把 concurrencyMode 改成 false"
        );

        // 情形三：同一份补丁里显式改并发 + 开 VR ⇒ 以显式值为准
        let both = resolve(
            &Switches::default(),
            &SwitchPatch {
                vr_mode: Some(true),
                concurrency_mode: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            !both.concurrency_mode,
            "显式写了的 concurrencyMode 必须生效，联动不能盖掉它"
        );
    }

    /// 幂等重放 `{"vrMode": true}` **不该**把用户手动关掉的模型再拉起来。
    ///
    /// 这条抓的是「判据用补丁里有没有这个键」而不是「状态真的变没变」。
    /// 前端重连、重试、双击按钮都会发出同样的补丁；按"键存在"判的话，
    /// 用户刚关掉的 motion 会被悄悄打开。
    #[test]
    fn repeating_vr_mode_true_does_not_relaunch_manually_disabled_model() {
        let old = Switches {
            vr_mode: true,
            speech_input: true,
            speech_output: true,
            motion: false, // 用户在 VR 模式下单独关掉了
            hearing_routing: true,
            ..Switches::default()
        };
        let next = resolve(
            &old,
            &SwitchPatch {
                vr_mode: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!next.motion, "幂等重放不该把用户关掉的 motion 重新拉起");
    }

    /// 不带 `vrMode` 的补丁不该触发任何联动。
    ///
    /// 反例后果：用户只想开 motion，结果 hearingRouting 也被拉起来了，
    /// 于是 2D 沙盘里突然只剩 5 米内能听见 —— 一个完全无关的操作改了别的事。
    #[test]
    fn patch_without_vr_mode_triggers_no_linkage() {
        let old = Switches::default();
        let next = resolve(
            &old,
            &SwitchPatch {
                motion: Some(true),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(next.motion);
        assert!(!next.vr_mode);
        assert!(!next.hearing_routing, "没提 vrMode 就不该动 hearingRouting");
        assert!(!next.speech_input);
    }

    /// 关 VR 时 `hearingRouting` **保持原值**，不被顺手清零。
    ///
    /// 理由：VR 关了 2D 沙盘还在用，此时 hearingRouting 变回普通可自由开关项，
    /// 值应该由用户决定。强行置 false 会悄悄改掉 2D 那边的既有行为。
    #[test]
    fn turning_vr_off_leaves_hearing_routing_alone() {
        let old = Switches {
            vr_mode: true,
            speech_input: true,
            speech_output: true,
            motion: true,
            hearing_routing: true,
            ..Switches::default()
        };
        let off = resolve(
            &old,
            &SwitchPatch {
                vr_mode: Some(false),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(
            off.hearing_routing,
            "关 VR 不该把 hearingRouting 清成 false"
        );
    }

    /// 手改 JSON 绕过后端也守得住：`vrMode=true` 但 `hearingRouting=false`
    /// 读进来之后必须被纠正。
    ///
    /// 这条守的是「靠拒绝来保证不变量」的漏洞：`resolve` 里的 Err 只挡得住
    /// 走 API 的那条路，直接编辑 `switches.json` 就绕过去了。
    #[test]
    fn corrupted_combination_is_repaired_on_load() {
        let tmp = tempfile::TempDir::new().unwrap();
        // 手写一个自相矛盾的文件：VR 开着、听觉却是关的、模型也没起。
        std::fs::write(
            tmp.path().join(SWITCHES_FILE),
            br#"{"vrMode": true, "hearingRouting": false, "motion": false}"#,
        )
        .unwrap();
        let store = SwitchStore::open(tmp.path());
        let s = store.get();
        assert!(s.vr_mode);
        assert!(
            s.hearing_routing,
            "vrMode=true 而 hearingRouting=false 是自相矛盾的状态，读进来必须修正"
        );
    }

    /// 八项开关的 JSON 名必须是 camelCase（前端按这些名字读写）。
    #[test]
    fn all_eight_switches_roundtrip_as_camel_case() {
        let s = Switches {
            vr_mode: true,
            speech_input: true,
            speech_output: true,
            motion: true,
            hearing_routing: true,
            random_wake: true,
            lan_enabled: true,
            concurrency_mode: false,
        };
        let v = serde_json::to_value(&s).unwrap();
        for k in [
            "vrMode",
            "speechInput",
            "speechOutput",
            "motion",
            "hearingRouting",
            "randomWake",
            "lanEnabled",
            "concurrencyMode",
        ] {
            assert!(v.get(k).is_some(), "JSON 里缺 {k}，实际：{v}");
        }
        assert_eq!(v["vrMode"], true);
        assert_eq!(v["concurrencyMode"], false);
        // 反序列化回去必须一模一样
        let back: Switches = serde_json::from_value(v).unwrap();
        assert_eq!(back, s);
    }

    /// 2026-12-18（UC-P-L1）：落盘不再留 `switches.json.part`；失败时清理临时文件且内存不改。
    #[test]
    fn switches_writes_leave_no_part_residue() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = SwitchStore::open(tmp.path());
        let mut p = SwitchPatch::default();
        p.speech_output = Some(true);
        store.patch(&p).unwrap();
        let mut p2 = SwitchPatch::default();
        p2.random_wake = Some(true);
        store.patch(&p2).unwrap();
        let names: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec![SWITCHES_FILE.to_string()], "不应残留 .part/.tmp：{names:?}");

        // 失败路径：switches.json 占成非空目录 ⇒ rename 失败，临时文件被清理、内存不变。
        let tmp2 = tempfile::TempDir::new().unwrap();
        let target = tmp2.path().join(SWITCHES_FILE);
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("blocker"), b"x").unwrap();
        let mut store2 = SwitchStore::open(tmp2.path());
        let before = store2.get();
        let mut p3 = SwitchPatch::default();
        p3.speech_output = Some(true);
        let err = store2.patch(&p3).expect_err("rename 应失败");
        assert!(err.contains("开关落盘失败"), "错误应说明落盘失败：{err}");
        let leftovers: Vec<String> = std::fs::read_dir(tmp2.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec![SWITCHES_FILE.to_string()], "失败后不应残留临时文件：{leftovers:?}");
        assert_eq!(store2.get(), before, "落盘失败时内存开关不应变");
    }
}
