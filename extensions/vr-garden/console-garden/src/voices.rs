//! 角色音色双目录配置。
//!
//! # 两个目录，一个用途各自清楚
//!
//! ```text
//! GARDEN_DATA_DIR/voices/
//!   builtin/     ← 随包分发的默认音色，**只读**
//!   custom/      ← 用户自己丢进去的音色
//! ```
//!
//! 为什么不放一个目录靠文件名前缀区分：`builtin/` 是「随包分发」的，
//! 升级包时会整个覆盖；`custom/` 是「用户的」，升级绝不能碰。
//! 混在一个目录里，升级脚本要么漏掉用户文件、要么把用户文件当默认音色覆盖掉——
//! 后者是**不可恢复的数据丢失**。
//!
//! # 配置落在哪
//!
//! `GARDEN_DATA_DIR/voices.json`，**不塞进 garden.db**。理由跟 `switches.json`
//! 完全一样：`garden.db` 是「现场事实」（场景快照、事件去重），删库重来是合理的
//! 运维动作；音色偏好是「这台机器怎么配的」，不该跟着现场数据一起被删。
//!
//! # 缺文件时的回退
//!
//! 角色配了 `voiceId = "my_voice"`、`mode = "custom"`，但 `custom/my_voice.*`
//! 已经被人删了 ⇒ **回退到 builtin 默认**，并且**在回包里如实说明回退了**。
//!
//! ⚠️ 不许静默回退。静默回退的表现是「这个角色最近说话声音变了」，
//!    而用户完全不知道是自己删了文件导致的——会去怀疑模型、怀疑驱动。
//!    也不许报错拒绝：音色文件缺失不该让角色变成哑巴。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 配置文件名。跟 `switches.json` 同级。
pub const VOICES_FILE: &str = "voices.json";

/// 两个子目录名。
pub const DIR_BUILTIN: &str = "builtin";
pub const DIR_CUSTOM: &str = "custom";

/// 认作音色文件的扩展名（小写比较）。
///
/// ⚠️ 只认这四种是**刻意的**：一个目录里可能还躺着 README、`.gitkeep`、
///    甚至 `Thumbs.db`。把它们当成音色列出来，界面就会出现一堆
///    「点不了也删不掉」的条目。
pub const VOICE_EXTS: [&str; 4] = ["wav", "mp3", "ogg", "flac"];

/// 音色来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceMode {
    /// 内置（随包分发）。
    Builtin,
    /// 用户自定义。
    Custom,
}

impl VoiceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Builtin => DIR_BUILTIN,
            Self::Custom => DIR_CUSTOM,
        }
    }
}

/// 一个可用音色。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceEntry {
    /// 音色 ID = 文件名去掉扩展名。同一个 ID 在两个目录里都有时，custom 优先，
    /// 但**两条都会列出来**（带 `mode` 区分），否则用户没法知道自己在覆盖什么。
    pub voice_id: String,
    pub mode: VoiceMode,
    /// 绝对路径。前端"试听"要直接读它。
    pub path: String,
    /// 文件大小（字节）。给界面显示，也顺带证明文件真的存在。
    pub bytes: u64,
}

/// 单个角色的音色配置。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VoiceConfig {
    /// 选的是内置还是自定义。
    #[serde(default = "default_mode")]
    pub mode: VoiceMode,
    /// 音色 ID。空 = 用该角色的缺省音色。
    #[serde(default)]
    pub voice_id: String,
    /// 语速倍率。1.0 = 原速。
    ///
    /// ⚠️ 夹到 0.5..=2.0：模型侧对极端值的行为没有保证，而 0 或负数
    ///    会让合成直接失败或产出零长音频——那种"没有报错但没有声音"最难查。
    #[serde(default = "default_speed")]
    pub speed: f64,
    /// 音量 0.0..=1.0。
    #[serde(default = "default_volume")]
    pub volume: f64,
}

fn default_mode() -> VoiceMode {
    VoiceMode::Builtin
}
fn default_speed() -> f64 {
    1.0
}
fn default_volume() -> f64 {
    1.0
}

impl Default for VoiceConfig {
    fn default() -> Self {
        Self {
            mode: VoiceMode::Builtin,
            voice_id: String::new(),
            speed: 1.0,
            volume: 1.0,
        }
    }
}

impl VoiceConfig {
    /// 把语速与音量夹到安全区间。**返回值可能跟原来不同**，调用方要回显这个结果。
    pub fn clamped(mut self) -> Self {
        self.speed = if self.speed.is_finite() {
            self.speed.clamp(0.5, 2.0)
        } else {
            1.0
        };
        self.volume = if self.volume.is_finite() {
            self.volume.clamp(0.0, 1.0)
        } else {
            1.0
        };
        self
    }
}

/// 一份**解析后**的音色配置：查到了哪个文件、有没有回退。
///
/// 与 [`VoiceConfig`] 分开的理由：`VoiceConfig` 是"用户想要什么"（要落盘），
/// 这个是"实际会用什么"（每次现算）。混成一个结构体就会出现
/// 「把回退结果写回配置」——那等于用户删了个文件、配置被永久改写。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolvedVoice {
    /// 实际会用的音色 ID（回退后可能跟配置里写的不一样）。
    pub voice_id: String,
    pub mode: VoiceMode,
    pub path: String,
    pub speed: f64,
    pub volume: f64,
    /// 是否发生了回退。
    pub fell_back: bool,
    /// 回退原因（一段人话）。没回退就是空串。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub fallback_reason: String,
}

/// 音色仓库：两个目录 + 每个角色的配置。
pub struct VoiceStore {
    /// `GARDEN_DATA_DIR`（`voices/` 与 `voices.json` 都在这下面）。
    data_dir: PathBuf,
    /// 角色 ID → 配置。
    /// 用 `BTreeMap` 而不是 `HashMap`：`GET /v1/config/voices` 回给界面时
    /// 顺序必须稳定，否则每次刷新条目乱跳。
    configs: BTreeMap<String, VoiceConfig>,
}

impl VoiceStore {
    /// 打开：建两个目录、读配置。
    ///
    /// ⚠️ 建目录失败**不返回错误**，只 warn：音色目录建不出来不该让整个花园起不来
    ///    （模型开关也可能全关，那这些目录根本没用途）。
    ///    但**必须 warn**，否则用户放进去的文件不生效还找不到原因。
    pub fn open(data_dir: impl AsRef<Path>) -> Self {
        let data_dir = data_dir.as_ref().to_path_buf();
        for dir in [DIR_BUILTIN, DIR_CUSTOM] {
            let p = data_dir.join("voices").join(dir);
            if let Err(e) = std::fs::create_dir_all(&p) {
                tracing::warn!("音色目录 {} 建不出来：{e}", p.display());
            }
        }
        let path = data_dir.join(VOICES_FILE);
        let configs = match std::fs::read_to_string(&path) {
            Ok(raw) => match serde_json::from_str::<BTreeMap<String, VoiceConfig>>(&raw) {
                Ok(m) => m
                    .into_iter()
                    // 读进来就夹一遍：手改出 speed = 99 不该等到合成时才炸。
                    .map(|(k, v)| (k, v.clamped()))
                    .collect(),
                Err(e) => {
                    tracing::warn!("{} 解析失败（{e}），音色配置按空处理", path.display());
                    BTreeMap::new()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                tracing::warn!("{} 读不出来（{e}），音色配置按空处理", path.display());
                BTreeMap::new()
            }
        };
        Self { data_dir, configs }
    }

    /// 两个目录的绝对路径（`GET /v1/config/voices` 要回显，用户好去丢文件）。
    pub fn dirs(&self) -> (PathBuf, PathBuf) {
        (
            self.data_dir.join("voices").join(DIR_BUILTIN),
            self.data_dir.join("voices").join(DIR_CUSTOM),
        )
    }

    /// 列出两个目录里所有可用音色。
    ///
    /// 排序：先 custom 后 builtin，各自按 `voice_id` 字典序。
    /// 为什么 custom 在前：用户自己放的东西更可能是他此刻想选的。
    pub fn list(&self) -> Vec<VoiceEntry> {
        let mut out = Vec::new();
        for mode in [VoiceMode::Custom, VoiceMode::Builtin] {
            let dir = self.data_dir.join("voices").join(mode.as_str());
            let Ok(rd) = std::fs::read_dir(&dir) else {
                // 目录不存在 ⇒ 这一类就是空的，不是错误。
                continue;
            };
            let mut entries: Vec<VoiceEntry> = rd
                .filter_map(Result::ok)
                .filter_map(|e| {
                    let path = e.path();
                    if !path.is_file() {
                        return None;
                    }
                    let ext = path
                        .extension()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase())?;
                    if !VOICE_EXTS.contains(&ext.as_str()) {
                        return None;
                    }
                    let voice_id = path.file_stem()?.to_str()?.to_string();
                    let bytes = e.metadata().ok().map(|m| m.len()).unwrap_or(0);
                    Some(VoiceEntry {
                        voice_id,
                        mode,
                        path: path.to_string_lossy().to_string(),
                        bytes,
                    })
                })
                .collect();
            entries.sort_by(|a, b| a.voice_id.cmp(&b.voice_id));
            out.extend(entries);
        }
        out
    }

    /// 某角色的原始配置（"用户想要什么"）。
    pub fn get_config(&self, character_id: &str) -> VoiceConfig {
        self.configs.get(character_id).cloned().unwrap_or_default()
    }

    /// 全部角色的原始配置（回给界面）。
    pub fn all_configs(&self) -> &BTreeMap<String, VoiceConfig> {
        &self.configs
    }

    /// 写某角色的配置并落盘。夹过范围的**实际值**会回显。
    ///
    /// ⚠️ 落盘失败 ⇒ 内存不改（跟 `SwitchStore::patch` 同一条纪律，
    ///    否则「显示改好了、重启又变回去」）。
    pub fn set_config(
        &mut self,
        character_id: &str,
        cfg: VoiceConfig,
    ) -> Result<VoiceConfig, String> {
        let cfg = cfg.clamped();
        let mut next = self.configs.clone();
        next.insert(character_id.to_string(), cfg.clone());
        let path = self.data_dir.join(VOICES_FILE);
        if let Err(e) = write_configs(&path, &next) {
            return Err(format!("音色配置落盘失败（未生效）：{e}"));
        }
        self.configs = next;
        Ok(cfg)
    }

    /// 把配置解析成**实际会用的**音色，含回退。
    ///
    /// 回退顺序：
    /// 1. 配置的 `voiceId` 在配置的 `mode` 目录里找到 ⇒ 用它，`fell_back = false`。
    /// 2. 配置是 custom 但 custom 里没有 ⇒ 找 builtin 里**同名**的；
    ///    有就用它并说明「自定义文件缺失，已回退到内置同名音色」。
    /// 3. 都没有 ⇒ 用 builtin 里的任意第一个（字典序），说明回退到哪个。
    /// 4. builtin 也一个没有（用户把目录清空了）⇒ 回退到"系统默认音色"，
    ///    `path` 为空串，`voice_id` 为空串。**这不是错误**：
    ///    没音色文件时模型侧的缺省音色就是正确选择，报错会让角色变哑巴。
    pub fn resolve(&self, character_id: &str) -> ResolvedVoice {
        let cfg = self.get_config(character_id);
        let all = self.list();
        let speed = cfg.speed;
        let volume = cfg.volume;

        let find = |id: &str, mode: VoiceMode| {
            all.iter()
                .find(|e| e.voice_id == id && e.mode == mode)
                .cloned()
        };

        // ① 精确命中
        if !cfg.voice_id.is_empty() {
            if let Some(hit) = find(&cfg.voice_id, cfg.mode) {
                return ResolvedVoice {
                    voice_id: hit.voice_id,
                    mode: hit.mode,
                    path: hit.path,
                    speed,
                    volume,
                    fell_back: false,
                    fallback_reason: String::new(),
                };
            }
            // ② custom 缺 → 找 builtin 同名
            if cfg.mode == VoiceMode::Custom {
                if let Some(hit) = find(&cfg.voice_id, VoiceMode::Builtin) {
                    return ResolvedVoice {
                        voice_id: hit.voice_id,
                        mode: hit.mode,
                        path: hit.path,
                        speed,
                        volume,
                        fell_back: true,
                        fallback_reason: format!(
                            "自定义音色「{}」的文件不在了，已回退到内置同名音色",
                            cfg.voice_id
                        ),
                    };
                }
            }
        }

        // ③ 用 builtin 里第一个
        if let Some(first) = all.iter().find(|e| e.mode == VoiceMode::Builtin) {
            let reason = if cfg.voice_id.is_empty() {
                // 配置里根本没指定音色 ⇒ 用默认，这**不算**回退。
                String::new()
            } else {
                format!(
                    "音色「{}」的内置/自定义文件都找不到，已回退到内置「{}」",
                    cfg.voice_id, first.voice_id
                )
            };
            return ResolvedVoice {
                voice_id: first.voice_id.clone(),
                mode: first.mode,
                path: first.path.clone(),
                speed,
                volume,
                fell_back: !cfg.voice_id.is_empty(),
                fallback_reason: reason,
            };
        }

        // ④ 连 builtin 都是空的
        ResolvedVoice {
            voice_id: String::new(),
            mode: VoiceMode::Builtin,
            path: String::new(),
            speed,
            volume,
            fell_back: !cfg.voice_id.is_empty(),
            fallback_reason: if cfg.voice_id.is_empty() {
                "还没有任何音色文件，使用模型缺省音色".into()
            } else {
                format!(
                    "音色「{}」找不到，且 builtin 目录为空，使用模型缺省音色",
                    cfg.voice_id
                )
            },
        }
    }
}

/// 原子写配置：唯一临时文件 + 失败清理（正本 `crate::atomic_file::write_text_atomic`）。
///
/// 2026-12-18（UC-P-L1）：原来固定 `voices.json.part`，并发写互相踩、rename 失败还留残渣；
/// 现在与 `members.rs` 同口径。
fn write_configs(path: &Path, m: &BTreeMap<String, VoiceConfig>) -> std::io::Result<()> {
    let mut text = serde_json::to_string_pretty(m)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    text.push('\n');
    crate::atomic_file::write_text_atomic(path, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(dir: &Path, name: &str) {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join(name), b"fake-audio").unwrap();
    }

    #[test]
    fn both_directories_are_created_on_open() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = VoiceStore::open(tmp.path());
        let (b, c) = store.dirs();
        assert!(b.is_dir(), "builtin 目录必须建出来");
        assert!(c.is_dir(), "custom 目录必须建出来");
        assert!(b.ends_with("builtin"));
        assert!(c.ends_with("custom"));
    }

    #[test]
    fn list_separates_two_modes_and_ignores_non_audio() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = VoiceStore::open(tmp.path());
        let (builtin, custom) = store.dirs();
        touch(&builtin, "calm.wav");
        touch(&builtin, "bright.mp3");
        touch(&custom, "my_voice.flac");
        // 这些不该被当成音色
        touch(&builtin, "README.md");
        touch(&builtin, ".gitkeep");
        touch(&custom, "Thumbs.db");

        let list = store.list();
        let ids: Vec<(&str, VoiceMode)> =
            list.iter().map(|e| (e.voice_id.as_str(), e.mode)).collect();
        assert_eq!(
            ids,
            vec![
                ("my_voice", VoiceMode::Custom),
                ("bright", VoiceMode::Builtin),
                ("calm", VoiceMode::Builtin),
            ],
            "custom 排前面，各自按 id 字典序，非音频扩展名要滤掉"
        );
    }

    #[test]
    fn same_id_in_both_dirs_lists_twice_with_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = VoiceStore::open(tmp.path());
        let (builtin, custom) = store.dirs();
        touch(&builtin, "same.wav");
        touch(&custom, "same.wav");
        let list = store.list();
        let same: Vec<&VoiceEntry> = list.iter().filter(|e| e.voice_id == "same").collect();
        assert_eq!(same.len(), 2, "同名要两条都列，靠 mode 区分");
        assert_eq!(same[0].mode, VoiceMode::Custom);
        assert_eq!(same[1].mode, VoiceMode::Builtin);
    }

    #[test]
    fn exact_hit_does_not_fall_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = VoiceStore::open(tmp.path());
        let (builtin, _) = store.dirs();
        touch(&builtin, "calm.wav");
        store
            .set_config(
                "fish",
                VoiceConfig {
                    mode: VoiceMode::Builtin,
                    voice_id: "calm".into(),
                    speed: 1.2,
                    volume: 0.8,
                },
            )
            .unwrap();
        let r = store.resolve("fish");
        assert_eq!(r.voice_id, "calm");
        assert!(!r.fell_back);
        assert_eq!(r.speed, 1.2);
        assert_eq!(r.volume, 0.8);
    }

    /// custom 文件被删 ⇒ 回退到内置同名，**并说明原因**。
    ///
    /// 这条守的是"静默回退"：不回退用户会觉得角色哑了，静默回退用户会觉得
    /// 声音莫名其妙变了。两种都不行。
    #[test]
    fn missing_custom_falls_back_to_builtin_same_name_with_reason() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = VoiceStore::open(tmp.path());
        let (builtin, custom) = store.dirs();
        touch(&builtin, "hero.wav");
        // 配置指向 custom 的 hero，但 custom 里没有
        store
            .set_config(
                "fish",
                VoiceConfig {
                    mode: VoiceMode::Custom,
                    voice_id: "hero".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert!(!custom.join("hero.wav").exists());

        let r = store.resolve("fish");
        assert_eq!(r.voice_id, "hero");
        assert_eq!(r.mode, VoiceMode::Builtin, "该回退到内置那份");
        assert!(r.fell_back);
        assert!(
            r.fallback_reason.contains("hero"),
            "原因要点名是哪个音色：{}",
            r.fallback_reason
        );
        assert!(builtin.join("hero.wav").exists());
    }

    /// 两个目录都没有这个名字 ⇒ 回退到 builtin 的第一个，并说明。
    #[test]
    fn unknown_voice_falls_back_to_first_builtin() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = VoiceStore::open(tmp.path());
        let (builtin, _) = store.dirs();
        touch(&builtin, "aaa.wav");
        touch(&builtin, "zzz.wav");
        store
            .set_config(
                "fish",
                VoiceConfig {
                    voice_id: "nope".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        let r = store.resolve("fish");
        assert_eq!(r.voice_id, "aaa", "该取字典序第一个");
        assert!(r.fell_back);
        assert!(r.fallback_reason.contains("nope"));
    }

    /// 没配任何音色 ⇒ 用 builtin 第一个，但**不算回退**（没人指定过，何来回退）。
    #[test]
    fn unconfigured_character_uses_default_without_fallback_flag() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = VoiceStore::open(tmp.path());
        let (builtin, _) = store.dirs();
        touch(&builtin, "calm.wav");
        let r = store.resolve("never_configured");
        assert_eq!(r.voice_id, "calm");
        assert!(!r.fell_back, "没指定过就不该报回退");
        assert!(r.fallback_reason.is_empty());
    }

    /// builtin 全空 ⇒ 回退到模型缺省音色（空 path），不报错。
    ///
    /// 报错会让角色变哑巴；这是「用户把音色目录清空了」这种完全合理的情形。
    #[test]
    fn empty_builtin_yields_model_default_not_an_error() {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = VoiceStore::open(tmp.path());
        let r = store.resolve("fish");
        assert!(r.voice_id.is_empty());
        assert!(r.path.is_empty());
        assert_eq!(r.speed, 1.0);
        assert_eq!(r.volume, 1.0);
    }

    #[test]
    fn speed_and_volume_are_clamped() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = VoiceStore::open(tmp.path());
        let got = store
            .set_config(
                "fish",
                VoiceConfig {
                    speed: 99.0,
                    volume: -3.0,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(got.speed, 2.0, "语速上限 2.0");
        assert_eq!(got.volume, 0.0, "音量下限 0.0");

        let got2 = store
            .set_config(
                "fish",
                VoiceConfig {
                    speed: f64::NAN,
                    volume: f64::INFINITY,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(got2.speed, 1.0, "NaN 回落到 1.0，不能是 NaN");
        assert_eq!(got2.volume, 1.0, "inf 回落到 1.0");
    }

    #[test]
    fn configs_survive_a_reopen() {
        let tmp = tempfile::TempDir::new().unwrap();
        {
            let mut store = VoiceStore::open(tmp.path());
            store
                .set_config(
                    "fish",
                    VoiceConfig {
                        mode: VoiceMode::Custom,
                        voice_id: "mine".into(),
                        speed: 1.5,
                        volume: 0.6,
                    },
                )
                .unwrap();
            store
                .set_config("cat", VoiceConfig::default())
                .expect("两个角色都要能存");
        }
        let reopened = VoiceStore::open(tmp.path());
        let fish = reopened.get_config("fish");
        assert_eq!(fish.voice_id, "mine");
        assert_eq!(fish.mode, VoiceMode::Custom);
        assert_eq!(fish.speed, 1.5);
        assert_eq!(fish.volume, 0.6);
        assert_eq!(
            reopened.get_config("cat").voice_id,
            "",
            "另一个角色的配置也要在"
        );
    }

    #[test]
    fn corrupt_config_file_falls_back_to_empty_without_panic() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join(VOICES_FILE), b"{ not json").unwrap();
        let store = VoiceStore::open(tmp.path());
        assert!(store.all_configs().is_empty());
    }

    /// 配置里写了越界值，读进来就该被夹住（不能等到合成时才炸）。
    #[test]
    fn out_of_range_values_are_clamped_on_load() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(
            tmp.path().join(VOICES_FILE),
            br#"{"fish": {"mode": "builtin", "voiceId": "x", "speed": 50.0, "volume": 5.0}}"#,
        )
        .unwrap();
        let store = VoiceStore::open(tmp.path());
        let c = store.get_config("fish");
        assert_eq!(c.speed, 2.0);
        assert_eq!(c.volume, 1.0);
    }

    /// 两个角色的配置互不串。
    #[test]
    fn per_character_configs_are_independent() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = VoiceStore::open(tmp.path());
        let (builtin, _) = store.dirs();
        touch(&builtin, "a.wav");
        touch(&builtin, "b.wav");
        store
            .set_config(
                "fish",
                VoiceConfig {
                    voice_id: "a".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        store
            .set_config(
                "cat",
                VoiceConfig {
                    voice_id: "b".into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(store.resolve("fish").voice_id, "a");
        assert_eq!(store.resolve("cat").voice_id, "b");
    }

    /// 2026-12-18（UC-P-L1）：落盘不再留 `voices.json.part`；失败时也不残留临时文件。
    #[test]
    fn voice_config_writes_leave_no_part_residue() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = VoiceStore::open(tmp.path());
        for i in 0..5 {
            store
                .set_config(
                    "fish",
                    VoiceConfig {
                        voice_id: format!("v{i}"),
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let mut names: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n != "voices")
            .collect();
        names.sort();
        assert_eq!(names, vec![VOICES_FILE.to_string()], "不应残留 .part/.tmp：{names:?}");

        // 失败路径：目标 voices.json 换成非空目录 ⇒ 写入报错、临时文件被清理、内存不变。
        let tmp2 = tempfile::TempDir::new().unwrap();
        let mut store2 = VoiceStore::open(tmp2.path());
        let target = tmp2.path().join(VOICES_FILE);
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("blocker"), b"x").unwrap();
        let err = store2
            .set_config(
                "fish",
                VoiceConfig {
                    voice_id: "v1".into(),
                    ..Default::default()
                },
            )
            .expect_err("rename 应失败");
        assert!(err.contains("音色配置落盘失败"), "错误应说明落盘失败：{err}");
        let leftovers: Vec<String> = std::fs::read_dir(tmp2.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .filter(|n| n != "voices")
            .collect();
        assert_eq!(leftovers, vec![VOICES_FILE.to_string()], "失败后不应残留临时文件：{leftovers:?}");
        assert!(store2.all_configs().is_empty(), "落盘失败时内存配置不应被改成失败的那份");
    }
}
