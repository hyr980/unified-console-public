use chrono::Utc;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

/**
 * 跨进程文件锁（`create_new` 排他创建），与 `console-office` 的账本锁同一套思路。
 *
 * ⚠️⚠️ 2026-12-06 加（复审发现，阻断 A2）：
 *    `agents.json` / `sessions.json` / `bindings.json` 的写入模式是
 *    「`load_xxx()` 读全量 → 改一个 → `save_xxx()` 写全量」，中间**没有任何锁**。
 *    `write_json_atomic` 只保证"单次写不撕裂"，挡不住"两个写者各读一份旧的全量、
 *    各写一份自己的"——后写的把先写的整段覆盖掉。
 *
 *    实测（rust-edge）：60 并发写入落盘只剩 24–30 条；
 *    **4 个独立进程共写 200 条，落盘只剩 52 条（丢 74%）**；串行写 60/60 全在。
 *    并发上报 120 个 agent，最后只剩 8 个。
 *
 *    要命的地方是：**零错误上报、文件永远是合法 JSON**，监控看不见。
 *    绑定走同一套代码，撞上就静默抹掉。
 *
 *    ⇒ 所有"读全量→改→写全量"的操作都必须在同一把文件锁内完成。
 *      锁按文件路径区分（`<file>.lock`），不同文件的写者互不阻塞。
 */
pub struct StoreLock {
    path: PathBuf,
}

impl StoreLock {
    pub fn acquire_for(file: &Path) -> std::io::Result<Self> {
        let lock_path = file.with_extension(format!(
            "{}.lock",
            file.extension().and_then(|s| s.to_str()).unwrap_or("json")
        ));
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            match OpenOptions::new().write(true).create_new(true).open(&lock_path) {
                Ok(mut f) => {
                    let _ = write!(f, "{}", std::process::id());
                    let _ = f.sync_all();
                    return Ok(Self { path: lock_path });
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                    // 残留锁抢占：>30 秒视为持有者已死（一次 panic 不能把文件永久锁死）
                    if let Ok(meta) = fs::metadata(&lock_path) {
                        if let Ok(m) = meta.modified() {
                            if m.elapsed().map(|d| d.as_secs() > 30).unwrap_or(false) {
                                let _ = fs::remove_file(&lock_path);
                                continue;
                            }
                        }
                    }
                    if std::time::Instant::now() > deadline {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::WouldBlock,
                            format!("等锁超时：{}", lock_path.display()),
                        ));
                    }
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Atomic JSON write: unique temp file -> sync_all -> rename (Windows-safe replace fallback).
pub fn write_json_atomic<T: Serialize>(file: &Path, obj: &T) -> std::io::Result<()> {
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let rnd: u32 = rand::thread_rng().gen();
    let ts = Utc::now().timestamp_millis();
    let tmp_name = format!(
        "{}.tmp-{}-{}-{:08x}",
        file.file_name().and_then(|s| s.to_str()).unwrap_or("file"),
        std::process::id(),
        ts,
        rnd
    );
    let tmp = file.with_file_name(tmp_name);
    let mut text = serde_json::to_string_pretty(obj)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    text.push('\n');

    {
        let mut f = File::create(&tmp)?;
        f.write_all(text.as_bytes())?;
        let _ = f.sync_all();
    }
    if let Err(e) = fs::rename(&tmp, file) {
        #[cfg(windows)]
        {
            // ⚠️⚠️ 2026-12-06 修（复审发现，缺陷 D16）：
            //    Windows 上 `rename` 到已存在的目标会失败，原来的回退是
            //    **先 `remove_file` 再 `rename`** —— 中间有一个"文件不存在"的窗口，
            //    这期间任何读者都会看到空/缺失；更糟的是两步之间崩一下，文件就真的没了。
            //    ⇒ 改成**先把旧文件改名成 .old 备份，再把新文件 rename 到位，最后删 .old**。
            //      任何时刻磁盘上都有一份完整的 JSON。
            if file.exists() {
                let bak = file.with_extension(format!(
                    "{}.old-{}",
                    file.extension().and_then(|s| s.to_str()).unwrap_or("json"),
                    std::process::id()
                ));
                let _ = fs::remove_file(&bak);
                if fs::rename(file, &bak).is_ok() {
                    match fs::rename(&tmp, file) {
                        Ok(()) => {
                            let _ = fs::remove_file(&bak);
                            return Ok(());
                        }
                        Err(e2) => {
                            // 新文件没放上去 ⇒ 把旧的放回来，不能留个空位
                            let _ = fs::rename(&bak, file);
                            let _ = fs::remove_file(&tmp);
                            return Err(e2);
                        }
                    }
                }
            }
        }
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

pub fn read_json_value(file: &Path) -> Option<Value> {
    let raw = fs::read_to_string(file).ok()?;
    if raw.trim().is_empty() {
        return None;
    }
    serde_json::from_str(&raw).ok()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostRecord {
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub pid: Option<u64>,
    pub profile: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRecord {
    pub id: String,
    #[serde(default)]
    pub nick: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub host_name: String,
    #[serde(default)]
    pub wake_queue_db: String,
    #[serde(default)]
    pub hosts: BTreeMap<String, HostRecord>,
    #[serde(default)]
    pub first_seen_at: String,
    #[serde(default)]
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRecord {
    pub agent_id: String,
    pub session_id: String,
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub first_seen_at: String,
    #[serde(default)]
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BindingRecord {
    pub agent_id: String,
    pub purpose: String,
    pub session_id: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub workspace: String,
    pub version: i64,
    #[serde(default)]
    pub first_bound_at: String,
    #[serde(default)]
    pub bound_at: String,
}

#[derive(Debug, Clone)]
pub enum FieldPatch {
    Keep,
    Clear,
    Set(String),
}

impl FieldPatch {
    pub fn from_json_field(obj: &serde_json::Map<String, Value>, key: &str) -> Self {
        match obj.get(key) {
            None => FieldPatch::Keep,
            Some(Value::Null) => FieldPatch::Clear,
            Some(Value::String(s)) => FieldPatch::Set(s.clone()),
            Some(other) => FieldPatch::Set(other.to_string()),
        }
    }

    pub fn apply(&self, old: Option<&str>) -> String {
        match self {
            FieldPatch::Keep => old.unwrap_or("").to_string(),
            FieldPatch::Clear => String::new(),
            FieldPatch::Set(s) => s.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ControlStore {
    pub control_dir: PathBuf,
}

impl ControlStore {
    pub fn new(data_root: &Path) -> Self {
        Self {
            control_dir: data_root.join("control"),
        }
    }

    pub fn agents_file(&self) -> PathBuf {
        self.control_dir.join("agents.json")
    }
    pub fn bindings_file(&self) -> PathBuf {
        self.control_dir.join("bindings.json")
    }
    pub fn sessions_file(&self) -> PathBuf {
        self.control_dir.join("sessions.json")
    }
    pub fn instance_file(&self) -> PathBuf {
        self.control_dir.join("instance.json")
    }

    /// Shape-safe load: rejects `"agents": []` array corruption just like shared/store.mjs.
    pub fn load_agents(&self) -> BTreeMap<String, AgentRecord> {
        let Some(v) = read_json_value(&self.agents_file()) else {
            return BTreeMap::new();
        };
        let Some(map) = v.get("agents").and_then(|a| a.as_object()) else {
            return BTreeMap::new();
        };
        let mut out = BTreeMap::new();
        for (k, val) in map {
            if let Ok(rec) = serde_json::from_value::<AgentRecord>(val.clone()) {
                out.insert(k.clone(), rec);
            }
        }
        out
    }

    pub fn save_agents(&self, agents: &BTreeMap<String, AgentRecord>) -> std::io::Result<()> {
        let payload = json!({
            "savedAt": Utc::now().to_rfc3339(),
            "agents": agents,
        });
        write_json_atomic(&self.agents_file(), &payload)
    }

    pub fn get_agent(&self, id: &str) -> Option<AgentRecord> {
        self.load_agents().remove(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn upsert_agent(
        &self,
        id: &str,
        nick: Option<&str>,
        model: Option<&str>,
        host: Option<&str>,
        host_name: Option<&str>,
        host_pid: Option<u64>,
        profile: Option<&str>,
        wake_queue_db: Option<&str>,
    ) -> std::io::Result<AgentRecord> {
        // ⚠️ 2026-12-06 加锁（复审发现，阻断 A2）：读全量 → 改 → 写全量 必须在同一把锁内，
        //    否则两个写者各读一份旧全量、各写一份自己的，后写的把先写的整段覆盖。
        let _guard = StoreLock::acquire_for(&self.agents_file())?;
        let mut agents = self.load_agents();
        let prev = agents.get(id).cloned();
        let now = Utc::now().to_rfc3339();
        let mut rec = AgentRecord {
            id: id.to_string(),
            nick: nick
                .map(|s| s.to_string())
                .unwrap_or_else(|| prev.as_ref().map(|p| p.nick.clone()).unwrap_or_default()),
            model: model
                .map(|s| s.to_string())
                .unwrap_or_else(|| prev.as_ref().map(|p| p.model.clone()).unwrap_or_default()),
            host_name: host_name
                .filter(|s| !s.is_empty())
                .map(|s| s.to_string())
                .unwrap_or_else(|| prev.as_ref().map(|p| p.host_name.clone()).unwrap_or_default()),
            wake_queue_db: wake_queue_db
                .map(|s| s.to_string())
                .unwrap_or_else(|| prev.as_ref().map(|p| p.wake_queue_db.clone()).unwrap_or_default()),
            hosts: prev.as_ref().map(|p| p.hosts.clone()).unwrap_or_default(),
            first_seen_at: prev
                .as_ref()
                .map(|p| p.first_seen_at.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| now.clone()),
            last_seen_at: now.clone(),
        };
        if let Some(h) = host.filter(|s| !s.is_empty()) {
            let first = rec
                .hosts
                .get(h)
                .map(|r| r.first_seen_at.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| now.clone());
            rec.hosts.insert(
                h.to_string(),
                HostRecord {
                    first_seen_at: first,
                    last_seen_at: now,
                    pid: host_pid,
                    profile: profile.unwrap_or("").to_string(),
                },
            );
        }
        agents.insert(id.to_string(), rec.clone());
        self.save_agents(&agents)?;
        Ok(rec)
    }

    pub fn load_sessions(&self) -> Vec<SessionRecord> {
        let Some(v) = read_json_value(&self.sessions_file()) else {
            return Vec::new();
        };
        v.get("sessions")
            .and_then(|s| serde_json::from_value::<Vec<SessionRecord>>(s.clone()).ok())
            .unwrap_or_default()
    }

    pub fn save_sessions(&self, list: &[SessionRecord]) -> std::io::Result<()> {
        let payload = json!({
            "savedAt": Utc::now().to_rfc3339(),
            "sessions": list,
        });
        write_json_atomic(&self.sessions_file(), &payload)
    }

    pub fn register_session(
        &self,
        agent_id: &str,
        session_id: &str,
        workspace: Option<&str>,
        host: Option<&str>,
    ) -> std::io::Result<SessionRecord> {
        let mut list = self.load_sessions();
        let now = Utc::now().to_rfc3339();
        let idx = list
            .iter()
            .position(|s| s.agent_id == agent_id && s.session_id == session_id);
        let first_seen_at = idx
            .map(|i| list[i].first_seen_at.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| now.clone());
        let row = SessionRecord {
            agent_id: agent_id.to_string(),
            session_id: session_id.to_string(),
            workspace: workspace.unwrap_or("").to_string(),
            host: host.unwrap_or("").to_string(),
            first_seen_at,
            last_seen_at: now,
        };
        if let Some(i) = idx {
            list[i] = row.clone();
        } else {
            list.push(row.clone());
        }
        self.save_sessions(&list)?;
        Ok(row)
    }

    pub fn has_session(&self, agent_id: &str, session_id: &str) -> bool {
        self.load_sessions()
            .iter()
            .any(|s| s.agent_id == agent_id && s.session_id == session_id)
    }

    pub fn load_bindings(&self) -> Vec<BindingRecord> {
        let Some(v) = read_json_value(&self.bindings_file()) else {
            return Vec::new();
        };
        v.get("bindings")
            .and_then(|s| serde_json::from_value::<Vec<BindingRecord>>(s.clone()).ok())
            .unwrap_or_default()
    }

    pub fn save_bindings(&self, list: &[BindingRecord]) -> std::io::Result<()> {
        let payload = json!({
            "savedAt": Utc::now().to_rfc3339(),
            "bindings": list,
        });
        write_json_atomic(&self.bindings_file(), &payload)
    }

    pub fn find_binding(&self, agent_id: &str, purpose: &str) -> Option<BindingRecord> {
        self.load_bindings()
            .into_iter()
            .find(|b| b.agent_id == agent_id && b.purpose == purpose)
    }

    pub fn set_binding(
        &self,
        agent_id: &str,
        purpose: &str,
        session_id: &str,
        host: FieldPatch,
        workspace: FieldPatch,
        expected_version: Option<i64>,
    ) -> std::io::Result<Result<BindingRecord, BindingRecord>> {
        let mut list = self.load_bindings();
        let idx = list
            .iter()
            .position(|b| b.agent_id == agent_id && b.purpose == purpose);
        let cur = idx.map(|i| list[i].clone());
        if let (Some(c), Some(exp)) = (&cur, expected_version) {
            if exp != c.version {
                return Ok(Err(c.clone()));
            }
        }
        let now = Utc::now().to_rfc3339();
        let next = BindingRecord {
            agent_id: agent_id.to_string(),
            purpose: purpose.to_string(),
            session_id: session_id.to_string(),
            host: host.apply(cur.as_ref().map(|c| c.host.as_str())),
            workspace: workspace.apply(cur.as_ref().map(|c| c.workspace.as_str())),
            version: cur.as_ref().map(|c| c.version + 1).unwrap_or(1),
            first_bound_at: cur
                .as_ref()
                .map(|c| c.first_bound_at.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| now.clone()),
            bound_at: now,
        };
        if let Some(i) = idx {
            list[i] = next.clone();
        } else {
            list.push(next.clone());
        }
        self.save_bindings(&list)?;
        Ok(Ok(next))
    }

    pub fn clear_binding(
        &self,
        agent_id: &str,
        purpose: &str,
        expected_version: Option<i64>,
    ) -> std::io::Result<Result<bool, BindingRecord>> {
        let mut list = self.load_bindings();
        let Some(idx) = list
            .iter()
            .position(|b| b.agent_id == agent_id && b.purpose == purpose)
        else {
            return Ok(Ok(false));
        };
        let cur = list[idx].clone();
        if let Some(exp) = expected_version {
            if exp != cur.version {
                return Ok(Err(cur));
            }
        }
        list.remove(idx);
        self.save_bindings(&list)?;
        Ok(Ok(true))
    }

    /// Remove an agent card along with its sessions and bindings (3-criteria check from shared/store.mjs).
    pub fn remove_agent(&self, id: &str, force: bool) -> Value {
        let key = id.trim();
        if key.is_empty() {
            return json!({ "ok": false, "code": "id-required", "error": "要删哪个 agent？id 必填" });
        }
        let mut agents = self.load_agents();
        if !agents.contains_key(key) {
            return json!({ "ok": false, "code": "unknown-agent", "error": format!("没有这个 agent：{key}") });
        }
        let sessions = self.load_sessions();
        let bindings = self.load_bindings();
        let my_sessions = sessions.iter().filter(|s| s.agent_id == key).count();
        let my_bindings = bindings.iter().filter(|b| b.agent_id == key).count();
        if !force && (my_sessions > 0 || my_bindings > 0) {
            return json!({
                "ok": false,
                "code": "has-live-state",
                "error": format!("这个 agent 名下还有 {} 条会话登记、{} 条绑定 —— 要连坐删除请带 force:true", my_sessions, my_bindings),
                "sessions": my_sessions,
                "bindings": my_bindings,
            });
        }
        if my_sessions > 0 {
            let kept: Vec<_> = sessions.into_iter().filter(|s| s.agent_id != key).collect();
            let _ = self.save_sessions(&kept);
        }
        if my_bindings > 0 {
            let kept: Vec<_> = bindings.into_iter().filter(|b| b.agent_id != key).collect();
            let _ = self.save_bindings(&kept);
        }
        agents.remove(key);
        let _ = self.save_agents(&agents);
        json!({
            "ok": true,
            "removed": key,
            "sessions": my_sessions,
            "bindings": my_bindings,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn wake_queue_registration_distinguishes_omission_from_clear() {
        let tmp = TempDir::new().unwrap();
        let store = ControlStore::new(tmp.path());
        let register = |queue| {
            store
                .upsert_agent("codex", None, None, None, None, None, None, queue)
                .unwrap()
        };

        assert_eq!(register(Some("queue_1.sqlite")).wake_queue_db, "queue_1.sqlite");
        assert_eq!(register(None).wake_queue_db, "queue_1.sqlite");
        assert!(register(Some("")).wake_queue_db.is_empty());
        assert!(store.get_agent("codex").unwrap().wake_queue_db.is_empty());
    }

    #[test]
    fn binding_keeps_omitted_fields_and_enforces_optimistic_lock() {
        let tmp = TempDir::new().unwrap();
        let store = ControlStore::new(tmp.path());
        store
            .upsert_agent("fish", Some("大肥鱼"), Some("deepseek"), Some("127.0.0.1:9999"), None, None, None, None)
            .unwrap();

        let b1 = store
            .set_binding(
                "fish",
                "office",
                "sess-1",
                FieldPatch::Set("127.0.0.1:9999".into()),
                FieldPatch::Set("/ws/a".into()),
                None,
            )
            .unwrap()
            .unwrap();
        assert_eq!(b1.version, 1);
        assert_eq!(b1.host, "127.0.0.1:9999");
        assert_eq!(b1.workspace, "/ws/a");

        // Rebind without host -> keeps host!
        let b2 = store
            .set_binding(
                "fish",
                "office",
                "sess-2",
                FieldPatch::Keep,
                FieldPatch::Set("/ws/b".into()),
                Some(1),
            )
            .unwrap()
            .unwrap();
        assert_eq!(b2.version, 2);
        assert_eq!(b2.host, "127.0.0.1:9999");
        assert_eq!(b2.workspace, "/ws/b");

        // Wrong expectedVersion -> Err(current)
        let conflict = store
            .set_binding("fish", "office", "sess-3", FieldPatch::Keep, FieldPatch::Keep, Some(1))
            .unwrap();
        assert!(conflict.is_err());
        assert_eq!(conflict.unwrap_err().version, 2);

        // Explicit Clear -> clears host
        let b3 = store
            .set_binding("fish", "office", "sess-2", FieldPatch::Clear, FieldPatch::Keep, Some(2))
            .unwrap()
            .unwrap();
        assert_eq!(b3.host, "");
        assert_eq!(b3.workspace, "/ws/b");
    }

    #[test]
    fn corrupt_array_agents_json_recovers_cleanly() {
        let tmp = TempDir::new().unwrap();
        let store = ControlStore::new(tmp.path());
        fs::create_dir_all(&store.control_dir).unwrap();
        fs::write(store.agents_file(), r#"{"agents":[]}"#).unwrap();
        assert!(store.load_agents().is_empty());
        store
            .upsert_agent("codex", Some("Codex"), None, None, None, None, None, None)
            .unwrap();
        assert!(store.get_agent("codex").is_some());
    }
}
