//! 办公室成员卡 ↔ Unity 模型名 的动态绑定配置（任务 3.3，2026-12-16）。
//!
//! # 为什么单独一个文件
//!
//! 花园里角色的身份有两套名字：
//! - UC / 办公室侧：`agentId`（如 `fish`、`codex`、`antigravity`），来自控制面成员卡，
//!   是绑定的键、是竞争档的署名；
//! - Unity 场景侧：模型名（如 `deepseek`、`chatgpt`、`gemini`），是场景里角色实例的名字。
//!
//! 两套名字由**配置**对应，不在代码里写死任何一对：配置落在
//! `<GARDEN_DATA_DIR>/members.json`（与 `switches.json` / `voices.json` 同目录），
//! 形如：
//! ```json
//! { "members": { "fish": "deepseek", "codex": "chatgpt", "antigravity": "gemini" } }
//! ```
//! 运行时改配置不用重启：每次读都从内存表取，写入即生效并落盘。
//! 通过 `GET/POST /v1/config/members` 读改；连接回包、`/v1/status` 与
//! 指令列表回包都会带上这张表，供 Unity 把 `characterId`（agentId）翻成模型名。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 文件名（落在 `GARDEN_DATA_DIR` 下）。
pub const MEMBERS_FILE: &str = "members.json";

/// 临时文件唯一名的进程内自增序号（与微秒时间戳拼成唯一名）。
static NEXT_TMP: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// 磁盘形态：`{ "members": { agentId: unityModel } }`。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MembersFile {
    #[serde(default)]
    pub members: BTreeMap<String, String>,
}

/// 成员模型映射表（内存 + 落盘）。
#[derive(Debug, Clone)]
pub struct MemberStore {
    path: PathBuf,
    members: BTreeMap<String, String>,
}

impl MemberStore {
    /// 从数据目录打开；文件缺失/损坏按空表处理（不 panic、不阻塞启动）。
    pub fn open(data_dir: &Path) -> Self {
        let path = data_dir.join(MEMBERS_FILE);
        let members = match std::fs::read_to_string(&path) {
            Ok(text) => match serde_json::from_str::<MembersFile>(&text) {
                Ok(f) => sanitize(f.members),
                Err(e) => {
                    tracing::warn!("成员模型映射文件损坏（{e}），按空表启动：{}", path.display());
                    BTreeMap::new()
                }
            },
            Err(_) => BTreeMap::new(),
        };
        Self { path, members }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 当前完整映射（`agentId -> unityModel`，按 agentId 排序）。
    pub fn all(&self) -> BTreeMap<String, String> {
        self.members.clone()
    }

    /// 查某 agentId 对应的 Unity 模型名。
    pub fn unity_model(&self, agent_id: &str) -> Option<&str> {
        self.members.get(agent_id).map(String::as_str)
    }

    /// 整体替换映射并落盘（空值/空白项被丢弃）。
    pub fn replace(&mut self, members: BTreeMap<String, String>) -> Result<(), String> {
        let clean = sanitize(members);
        let f = MembersFile { members: clean.clone() };
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("建目录失败：{e}"))?;
        }
        let json = serde_json::to_string_pretty(&f).map_err(|e| format!("序列化失败：{e}"))?;
        // 先写唯一临时文件再改名，避免半截文件；失败时尽力清掉临时文件，不留 .tmp 残留。
        // 唯一名：时间戳微秒 + 进程内自增计数（同进程并发 replace 也不会互相踩同一个 .tmp）。
        let unique = format!(
            "{}-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_micros())
                .unwrap_or(0),
            NEXT_TMP.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let tmp = self.path.with_extension(format!("json.tmp-{unique}"));
        let write_res: Result<(), std::io::Error> = match std::fs::write(&tmp, json.as_bytes()) {
            Ok(()) => std::fs::rename(&tmp, &self.path),
            Err(e) => Err(e),
        };
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("写成员配置失败：{e}"));
        }
        self.members = clean;
        Ok(())
    }

    /// 局部更新：给出的键覆盖/新增，值为空串则删除该键。
    pub fn patch(&mut self, changes: BTreeMap<String, String>) -> Result<(), String> {
        let mut next = self.members.clone();
        for (k, v) in changes {
            let k = k.trim().to_string();
            let v = v.trim().to_string();
            if k.is_empty() {
                continue;
            }
            if v.is_empty() {
                next.remove(&k);
            } else {
                next.insert(k, v);
            }
        }
        self.replace(next)
    }
}

/// 清洗：去空白、丢空键空值，键值都做基本字符限制（不能含控制字符）。
fn sanitize(mut raw: BTreeMap<String, String>) -> BTreeMap<String, String> {
    raw.retain(|k, v| {
        let k = k.trim();
        let v = v.trim();
        !k.is_empty()
            && !v.is_empty()
            && !k.chars().any(char::is_control)
            && !v.chars().any(char::is_control)
    });
    raw.into_iter()
        .map(|(k, v)| (k.trim().to_string(), v.trim().to_string()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_when_missing_and_roundtrips() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = MemberStore::open(tmp.path());
        assert!(store.all().is_empty(), "缺省是空表，零硬编码");
        let mut m = BTreeMap::new();
        m.insert("fish".to_string(), "deepseek".to_string());
        m.insert("codex".to_string(), "chatgpt".to_string());
        store.replace(m.clone()).unwrap();
        assert_eq!(store.unity_model("fish"), Some("deepseek"));
        // 重新打开仍在
        let again = MemberStore::open(tmp.path());
        assert_eq!(again.all(), m);
    }

    #[test]
    fn patch_adds_updates_and_deletes() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = MemberStore::open(tmp.path());
        let mut m = BTreeMap::new();
        m.insert("fish".into(), "deepseek".into());
        store.replace(m).unwrap();
        let mut p = BTreeMap::new();
        p.insert("antigravity".into(), "gemini".into());
        p.insert("fish".into(), "wrong".into());
        store.patch(p).unwrap();
        assert_eq!(store.unity_model("fish"), Some("wrong"));
        assert_eq!(store.unity_model("antigravity"), Some("gemini"));
        let mut del = BTreeMap::new();
        del.insert("fish".into(), "".into());
        store.patch(del).unwrap();
        assert_eq!(store.unity_model("fish"), None);
        assert_eq!(store.unity_model("antigravity"), Some("gemini"));
    }

    #[test]
    fn corrupt_file_falls_back_to_empty() {
        let tmp = tempfile::TempDir::new().unwrap();
        std::fs::write(tmp.path().join(MEMBERS_FILE), "{ not json").unwrap();
        let store = MemberStore::open(tmp.path());
        assert!(store.all().is_empty());
    }

    #[test]
    fn replace_uses_unique_temp_names_and_leaves_no_tmp_residue() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = MemberStore::open(tmp.path());
        // 连续多次 replace：每次都成功，且数据目录里只剩 members.json 本身，没有任何 .tmp 残留。
        for i in 0..5 {
            let mut m = BTreeMap::new();
            m.insert("fish".to_string(), format!("deepseek{i}"));
            store.replace(m).unwrap();
        }
        let names: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(names, vec![MEMBERS_FILE.to_string()], "不应留下临时文件：{names:?}");
        // 重新打开读到的是最后一次写入。
        assert_eq!(MemberStore::open(tmp.path()).unity_model("fish"), Some("deepseek4"));
    }

    #[test]
    fn replace_rename_failure_cleans_up_temp_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut store = MemberStore::open(tmp.path());
        // 把 members.json 占成一个非空目录：rename 到它会失败（目录不可被文件覆盖）。
        let target = tmp.path().join(MEMBERS_FILE);
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("blocker"), b"x").unwrap();

        let mut m = BTreeMap::new();
        m.insert("fish".to_string(), "deepseek".to_string());
        let err = store.replace(m).expect_err("rename 应失败");
        assert!(err.contains("写成员配置失败"), "错误应带原因：{err}");

        // 失败后临时文件必须被清理：目录里除了 members.json 目录本身，没有别的文件。
        let leftovers: Vec<String> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(leftovers, vec![MEMBERS_FILE.to_string()], "失败后不应残留临时文件：{leftovers:?}");
        // 内存表也不应被更新成失败的那份。
        assert_eq!(store.unity_model("fish"), None);
    }
}
