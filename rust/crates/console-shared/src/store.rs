use chrono::Utc;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod os_lock {
    use std::ffi::c_void;
    use std::fs::File;
    use std::os::windows::io::AsRawHandle;

    const LOCKFILE_FAIL_IMMEDIATELY: u32 = 0x0000_0001;
    const LOCKFILE_EXCLUSIVE_LOCK: u32 = 0x0000_0002;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: *mut c_void,
    }

    extern "system" {
        fn LockFileEx(
            h_file: *mut c_void,
            dw_flags: u32,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;

        fn UnlockFileEx(
            h_file: *mut c_void,
            dw_reserved: u32,
            n_number_of_bytes_to_lock_low: u32,
            n_number_of_bytes_to_lock_high: u32,
            lp_overlapped: *mut Overlapped,
        ) -> i32;
    }

    pub fn try_lock_exclusive(file: &File) -> std::io::Result<bool> {
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        let ok = unsafe {
            LockFileEx(
                file.as_raw_handle() as *mut c_void,
                LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
                0,
                1,
                0,
                &mut ov,
            )
        };
        if ok != 0 {
            Ok(true)
        } else {
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(33) | Some(997) => Ok(false),
                _ => Err(err),
            }
        }
    }

    pub fn unlock(file: &File) {
        let mut ov = Overlapped {
            internal: 0,
            internal_high: 0,
            offset: 0,
            offset_high: 0,
            h_event: std::ptr::null_mut(),
        };
        unsafe {
            let _ = UnlockFileEx(file.as_raw_handle() as *mut c_void, 0, 1, 0, &mut ov);
        }
    }
}

#[cfg(unix)]
mod os_lock {
    use std::fs::File;
    use std::os::unix::io::AsRawFd;

    const LOCK_EX: i32 = 2;
    const LOCK_NB: i32 = 4;
    const LOCK_UN: i32 = 8;

    extern "C" {
        fn flock(fd: i32, operation: i32) -> i32;
    }

    pub fn try_lock_exclusive(file: &File) -> std::io::Result<bool> {
        let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
        if rc == 0 {
            Ok(true)
        } else {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::WouldBlock {
                Ok(false)
            } else {
                Err(err)
            }
        }
    }

    pub fn unlock(file: &File) {
        unsafe {
            let _ = flock(file.as_raw_fd(), LOCK_UN);
        }
    }
}

/**
 * 跨进程文件锁（OS 级排他锁：Windows `LockFileEx` / Unix `flock`）。
 *
 * 相比旧版 `create_new` + 30 秒 mtime 抢占 + `Drop` 删文件：
 * - 锁所有权由操作系统内核绑定在已打开的 `File` 句柄上，进程崩溃/被杀时内核自动释放；
 * - 慢写者（持锁 > 30 秒）不会被误判为已死而遭抢占；
 * - `Drop` 只解锁不删锁文件，彻底消除旧持有者 `Drop` 误删新持有者锁文件的 TOCTOU 竞态。
 */
pub struct StoreLock {
    file: File,
}

impl StoreLock {
    pub fn acquire_for(file: &Path) -> std::io::Result<Self> {
        let lock_path = file.with_extension(format!(
            "{}.lock",
            file.extension().and_then(|s| s.to_str()).unwrap_or("json")
        ));
        Self::acquire_at(&lock_path)
    }

    pub fn acquire_at(lock_path: &Path) -> std::io::Result<Self> {
        Self::acquire_at_with_timeout(lock_path, std::time::Duration::from_secs(5))
    }

    pub fn acquire_at_with_timeout(
        lock_path: &Path,
        timeout: std::time::Duration,
    ) -> std::io::Result<Self> {
        if let Some(parent) = lock_path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .open(lock_path)?;
        let deadline = std::time::Instant::now() + timeout;
        loop {
            if os_lock::try_lock_exclusive(&f)? {
                let _ = f.set_len(0);
                let _ = f.seek(SeekFrom::Start(0));
                let _ = write!(f, "{}", std::process::id());
                let _ = f.flush();
                return Ok(Self { file: f });
            }
            if std::time::Instant::now() >= deadline {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    format!("等锁超时：{}", lock_path.display()),
                ));
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        os_lock::unlock(&self.file);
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
        let _lock = StoreLock::acquire_for(&self.sessions_file())?;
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

    pub fn load_bindings_doc(&self) -> (Vec<BindingRecord>, BTreeMap<String, bool>) {
        let Some(v) = read_json_value(&self.bindings_file()) else {
            return (Vec::new(), BTreeMap::new());
        };
        let list = v
            .get("bindings")
            .and_then(|s| serde_json::from_value::<Vec<BindingRecord>>(s.clone()).ok())
            .unwrap_or_default();
        let sync = v
            .get("syncPurposes")
            .and_then(|s| serde_json::from_value::<BTreeMap<String, bool>>(s.clone()).ok())
            .unwrap_or_default();
        (list, sync)
    }

    pub fn load_bindings(&self) -> Vec<BindingRecord> {
        self.load_bindings_doc().0
    }

    pub fn load_wake_sync_map(&self) -> BTreeMap<String, bool> {
        self.load_bindings_doc().1
    }

    /// 唤醒三端同步绑定（office / garden / media）默认开启（true）；显式设为 false 时各自独立调。
    pub fn is_wake_sync_enabled(&self, agent_id: &str) -> bool {
        self.load_bindings_doc()
            .1
            .get(agent_id)
            .copied()
            .unwrap_or(true)
    }

    pub fn save_bindings_doc(
        &self,
        list: &[BindingRecord],
        sync: &BTreeMap<String, bool>,
    ) -> std::io::Result<()> {
        let payload = json!({
            "savedAt": Utc::now().to_rfc3339(),
            "syncPurposes": sync,
            "bindings": list,
        });
        write_json_atomic(&self.bindings_file(), &payload)
    }

    pub fn save_bindings(&self, list: &[BindingRecord]) -> std::io::Result<()> {
        let sync = self.load_wake_sync_map();
        self.save_bindings_doc(list, &sync)
    }

    pub fn set_wake_sync(&self, agent_id: &str, enabled: bool) -> std::io::Result<bool> {
        let _lock = StoreLock::acquire_for(&self.bindings_file())?;
        let (list, mut sync) = self.load_bindings_doc();
        sync.insert(agent_id.to_string(), enabled);
        self.save_bindings_doc(&list, &sync)?;
        Ok(enabled)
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
        self.set_binding_with_sync(agent_id, purpose, session_id, host, workspace, expected_version, false)
            .map(|r| r.map(|(b, _)| b))
    }

    /// 写入会话绑定；当 `allow_sync == true` 且 `purpose` 属于 `["office", "garden", "media"]`
    /// 且该成员开启三端同步（默认开启）时，自动把三个用途一起同步切到同一会话（不碰 `maintenance`）。
    pub fn set_binding_with_sync(
        &self,
        agent_id: &str,
        purpose: &str,
        session_id: &str,
        host: FieldPatch,
        workspace: FieldPatch,
        expected_version: Option<i64>,
        allow_sync: bool,
    ) -> std::io::Result<Result<(BindingRecord, Vec<String>), BindingRecord>> {
        const SYNC_GROUP: [&str; 3] = ["office", "garden", "media"];
        let _lock = StoreLock::acquire_for(&self.bindings_file())?;
        let (mut list, sync_map) = self.load_bindings_doc();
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
        let primary = BindingRecord {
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
            bound_at: now.clone(),
        };
        if let Some(i) = idx {
            list[i] = primary.clone();
        } else {
            list.push(primary.clone());
        }

        let sync_enabled = sync_map.get(agent_id).copied().unwrap_or(true);
        let mut synced = vec![purpose.to_string()];
        if allow_sync && sync_enabled && SYNC_GROUP.contains(&purpose) {
            for &other in &SYNC_GROUP {
                if other == purpose {
                    continue;
                }
                let oidx = list
                    .iter()
                    .position(|b| b.agent_id == agent_id && b.purpose == other);
                let ocur = oidx.map(|i| list[i].clone());
                let resolved_host = match &host {
                    FieldPatch::Set(_) | FieldPatch::Clear => host.apply(ocur.as_ref().map(|c| c.host.as_str())),
                    FieldPatch::Keep => {
                        let existing = ocur.as_ref().map(|c| c.host.as_str()).unwrap_or("");
                        if !existing.is_empty() { existing.to_string() } else { primary.host.clone() }
                    }
                };
                let resolved_ws = match &workspace {
                    FieldPatch::Set(_) | FieldPatch::Clear => workspace.apply(ocur.as_ref().map(|c| c.workspace.as_str())),
                    FieldPatch::Keep => {
                        let existing = ocur.as_ref().map(|c| c.workspace.as_str()).unwrap_or("");
                        if !existing.is_empty() { existing.to_string() } else { primary.workspace.clone() }
                    }
                };
                let next_other = BindingRecord {
                    agent_id: agent_id.to_string(),
                    purpose: other.to_string(),
                    session_id: session_id.to_string(),
                    host: resolved_host,
                    workspace: resolved_ws,
                    version: ocur.as_ref().map(|c| c.version + 1).unwrap_or(1),
                    first_bound_at: ocur
                        .as_ref()
                        .map(|c| c.first_bound_at.clone())
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| now.clone()),
                    bound_at: now.clone(),
                };
                if let Some(i) = oidx {
                    list[i] = next_other;
                } else {
                    list.push(next_other);
                }
                synced.push(other.to_string());
            }
        }
        self.save_bindings_doc(&list, &sync_map)?;
        Ok(Ok((primary, synced)))
    }

    pub fn clear_binding(
        &self,
        agent_id: &str,
        purpose: &str,
        expected_version: Option<i64>,
    ) -> std::io::Result<Result<bool, BindingRecord>> {
        self.clear_binding_with_sync(agent_id, purpose, expected_version, false)
            .map(|r| r.map(|(cleared, _)| cleared))
    }

    pub fn clear_binding_with_sync(
        &self,
        agent_id: &str,
        purpose: &str,
        expected_version: Option<i64>,
        allow_sync: bool,
    ) -> std::io::Result<Result<(bool, Vec<String>), BindingRecord>> {
        const SYNC_GROUP: [&str; 3] = ["office", "garden", "media"];
        let _lock = StoreLock::acquire_for(&self.bindings_file())?;
        let (mut list, sync_map) = self.load_bindings_doc();
        let sync_enabled = sync_map.get(agent_id).copied().unwrap_or(true);
        let targets: Vec<&str> = if allow_sync && sync_enabled && SYNC_GROUP.contains(&purpose) {
            SYNC_GROUP.to_vec()
        } else {
            vec![purpose]
        };
        if let Some(exp) = expected_version {
            if let Some(cur) = list.iter().find(|b| b.agent_id == agent_id && b.purpose == purpose) {
                if exp != cur.version {
                    return Ok(Err(cur.clone()));
                }
            }
        }
        let mut cleared_purposes = Vec::new();
        for t in &targets {
            let before = list.len();
            list.retain(|b| !(b.agent_id == agent_id && b.purpose == *t));
            if list.len() != before {
                cleared_purposes.push((*t).to_string());
            }
        }
        if cleared_purposes.is_empty() {
            return Ok(Ok((false, Vec::new())));
        }
        self.save_bindings_doc(&list, &sync_map)?;
        Ok(Ok((true, cleared_purposes)))
    }

    /// Remove an agent card along with its sessions and bindings (3-criteria check from shared/store.mjs).
    pub fn remove_agent(&self, id: &str, force: bool) -> Value {
        let key = id.trim();
        if key.is_empty() {
            return json!({ "ok": false, "code": "id-required", "error": "要删哪个 agent？id 必填" });
        }
        let Ok(_lock_a) = StoreLock::acquire_for(&self.agents_file()) else {
            return json!({ "ok": false, "code": "lock-timeout", "error": "获取 agents 锁超时" });
        };
        let Ok(_lock_s) = StoreLock::acquire_for(&self.sessions_file()) else {
            return json!({ "ok": false, "code": "lock-timeout", "error": "获取 sessions 锁超时" });
        };
        let Ok(_lock_b) = StoreLock::acquire_for(&self.bindings_file()) else {
            return json!({ "ok": false, "code": "lock-timeout", "error": "获取 bindings 锁超时" });
        };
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
            if let Err(e) = self.save_sessions(&kept) {
                return json!({ "ok": false, "code": "io-error", "error": format!("保存 sessions 失败：{e}") });
            }
        }
        if my_bindings > 0 {
            let kept: Vec<_> = bindings.into_iter().filter(|b| b.agent_id != key).collect();
            if let Err(e) = self.save_bindings(&kept) {
                return json!({ "ok": false, "code": "io-error", "error": format!("保存 bindings 失败：{e}") });
            }
        }
        agents.remove(key);
        if let Err(e) = self.save_agents(&agents) {
            return json!({ "ok": false, "code": "io-error", "error": format!("保存 agents 失败：{e}") });
        }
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

    #[test]
    fn store_lock_holds_across_slow_holder_and_hands_off_cleanly() {
        use std::sync::{
            atomic::{AtomicUsize, Ordering},
            Arc, Barrier,
        };
        use std::time::Duration;

        let tmp = TempDir::new().unwrap();
        let lock_path = tmp.path().join("state.json.lock");

        // 1. Slow holder: even while held, another acquirer with short timeout MUST get WouldBlock (no mtime steal)
        let holder_a = StoreLock::acquire_at(&lock_path).unwrap();
        let err = StoreLock::acquire_at_with_timeout(&lock_path, Duration::from_millis(60))
            .err()
            .expect("concurrent acquire must fail while holder_a is alive");
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);

        // 2. Concurrent waiter acquires cleanly as soon as holder_a drops, and holder_a's drop does NOT break holder_b's exclusivity
        let lock_path_b = lock_path.clone();
        let barrier = Arc::new(Barrier::new(2));
        let b_clone = barrier.clone();
        let handle = std::thread::spawn(move || {
            b_clone.wait();
            let holder_b = StoreLock::acquire_at_with_timeout(&lock_path_b, Duration::from_secs(2))
                .expect("holder_b must acquire after holder_a drops");
            // While holder_b holds the lock, a third acquirer must still be blocked
            let err_c = StoreLock::acquire_at_with_timeout(&lock_path_b, Duration::from_millis(50))
                .err()
                .expect("third acquirer must be blocked while holder_b holds lock");
            assert_eq!(err_c.kind(), std::io::ErrorKind::WouldBlock);
            drop(holder_b);
        });
        barrier.wait();
        std::thread::sleep(Duration::from_millis(40));
        drop(holder_a);
        handle.join().unwrap();

        // 3. Multi-thread contention never overlaps critical sections
        let active = Arc::new(AtomicUsize::new(0));
        let max_concurrent = Arc::new(AtomicUsize::new(0));
        let mut threads = Vec::new();
        for _ in 0..6 {
            let p = lock_path.clone();
            let act = active.clone();
            let max_c = max_concurrent.clone();
            threads.push(std::thread::spawn(move || {
                for _ in 0..8 {
                    let _g = StoreLock::acquire_at(&p).unwrap();
                    let now = act.fetch_add(1, Ordering::SeqCst) + 1;
                    max_c.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(2));
                    act.fetch_sub(1, Ordering::SeqCst);
                }
            }));
        }
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(max_concurrent.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn wake_sync_defaults_on_syncs_three_purposes_and_respects_toggle() {
        let tmp = tempfile::tempdir().unwrap();
        let st = ControlStore::new(tmp.path());
        // 默认开启三端同步（office / garden / media），不碰 maintenance
        assert!(st.is_wake_sync_enabled("cat"));
        let (_, synced) = st
            .set_binding_with_sync(
                "cat",
                "office",
                "sess-1",
                FieldPatch::Set("127.0.0.1:19392".into()),
                FieldPatch::Set("/ws".into()),
                None,
                true,
            )
            .unwrap()
            .unwrap();
        assert_eq!(synced, vec!["office", "garden", "media"]);
        assert_eq!(st.find_binding("cat", "office").unwrap().session_id, "sess-1");
        assert_eq!(st.find_binding("cat", "garden").unwrap().session_id, "sess-1");
        assert_eq!(st.find_binding("cat", "media").unwrap().session_id, "sess-1");
        assert_eq!(st.find_binding("cat", "media").unwrap().host, "127.0.0.1:19392");
        assert!(st.find_binding("cat", "maintenance").is_none());

        // maintenance 绑定绝不触发三端同步
        let (_, m_synced) = st
            .set_binding_with_sync("cat", "maintenance", "sess-maint", FieldPatch::Keep, FieldPatch::Keep, None, true)
            .unwrap()
            .unwrap();
        assert_eq!(m_synced, vec!["maintenance"]);
        assert_eq!(st.find_binding("cat", "office").unwrap().session_id, "sess-1");

        // 关掉同步开关后：各自独立调
        st.set_wake_sync("cat", false).unwrap();
        assert!(!st.is_wake_sync_enabled("cat"));
        let (_, only_garden) = st
            .set_binding_with_sync("cat", "garden", "sess-garden-only", FieldPatch::Keep, FieldPatch::Keep, None, true)
            .unwrap()
            .unwrap();
        assert_eq!(only_garden, vec!["garden"]);
        assert_eq!(st.find_binding("cat", "garden").unwrap().session_id, "sess-garden-only");
        assert_eq!(st.find_binding("cat", "office").unwrap().session_id, "sess-1");
        assert_eq!(st.find_binding("cat", "media").unwrap().session_id, "sess-1");

        // 关掉同步后单解绑 media 不影响 office/garden
        let (cleared, cp) = st.clear_binding_with_sync("cat", "media", None, true).unwrap().unwrap();
        assert!(cleared);
        assert_eq!(cp, vec!["media"]);
        assert!(st.find_binding("cat", "media").is_none());
        assert!(st.find_binding("cat", "office").is_some());
    }
}
