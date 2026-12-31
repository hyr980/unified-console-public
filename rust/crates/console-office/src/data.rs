use chrono::Utc;
use console_shared::store::{read_json_value, write_json_atomic};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::sync::{atomic::{AtomicU64, Ordering}, Arc};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Subtask {
    pub id: String,
    pub to: String,
    #[serde(default)]
    pub desc: String,
    #[serde(default = "default_subtask_state")]
    pub state: String,
    #[serde(default)]
    pub tried: Vec<String>,
    #[serde(default)]
    pub note: String,
    // ⚠️ 2026-12-06 加：旧 Node `data-layer.js:254-264` 建子任务时这几个字段是**必写**的。
    //    原来 Rust 的结构体没有它们 ⇒ **一次读-改-写就把线上这几个字段抹掉**：
    //    · `timeout`（时限，分钟）没了 ⇒ 超时引擎再也判不了时限；
    //    · `heavy`（重任务标记）没了 ⇒ 派发时按"重"做的调度失去依据；
    //    · `dispatchAt`（派发时刻）没了 ⇒ 时限的起算点丢了（规范 `时限\01` §一）。
    //    serde 遇到未知字段默认丢弃，所以这属于"打开就损坏"，比报错更坏。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout: Option<Value>,
    #[serde(default)]
    pub heavy: bool,
    #[serde(default)]
    pub dispatch_at: Option<String>,
    #[serde(default)]
    pub state_updated_at: Option<String>,
    #[serde(default)]
    pub updated_at: String,
}

fn default_subtask_state() -> String {
    "pending".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskRecord {
    pub id: String,
    pub assigner: String,
    #[serde(default)]
    pub title: String,
    /// 任务备注（旧 Node `data-layer.js:251`）。
    /// ⚠️ 2026-12-06 加：原来缺这一格 ⇒ 读-改-写一轮就把备注抹掉，
    ///    而「待处理」里判挂那条要显示 `taskNote`，界面会变成空。
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub subtasks: Vec<Subtask>,
    #[serde(default)]
    pub closed: bool,
    #[serde(default)]
    pub created_at: String,
    #[serde(default)]
    pub closed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MemberCard {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub nick: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub host_at: String,
    #[serde(default)]
    pub host_name: String,
    #[serde(default)]
    pub joined_at: String,
    #[serde(default)]
    pub folder: String,
}

#[derive(Debug, Clone)]
pub struct OfficeDataLayer {
    pub data_dir: PathBuf,
    pub control_data_root: PathBuf,
    /// 收件 / 产出 / 日志 三目录的根。
    ///
    /// ⚠️⚠️ 2026-12-06 修（复审发现，阻断 B7）：
    ///    旧 Node 的 `dirs.js:38-40` 里这三个目录**不在** `OFFICE_DATA_DIR` 里面，
    ///    而在它的**同级**：
    ///      `OFFICE_DATA_DIR=<data>/office` ⇒ 收件/产出/日志 落在 `<data>/收件` 等处。
    ///    真实机器上一看就明白：`data/` 下有 `产出/`、`日志/`，与 `office/` 平级
    ///    （`data/日志/20261126.jsonl` 15MB 这一份就是历史日志正本）。
    ///    Rust 原来一律拼在 `office/` 里面 ⇒ 切换后：
    ///      · `产出/fish/20261122` 这类历史产物新版本看不见；
    ///      · 每天 15MB 的历史日志从 11-26 起断档，且两边互不认得。
    ///    目录位置属于**数据兼容的一部分**，不是内部实现细节。
    pub dirs_root: PathBuf,
    // Shared by all clones of a live instance; meaningful only under the board lock.
    seq_high_watermark: Arc<AtomicU64>,
}

/**
 * 跨进程文件锁（复用 `console_shared::store::StoreLock` 的 OS 级排他锁：
 * Windows `LockFileEx` / Unix `flock`）。
 *
 * 锁所有权由内核绑定在打开的文件句柄上，慢写者不会被误抢占，进程崩溃内核自动释放，
 * `Drop` 不删锁文件，避免旧持有者退出误删新持有者锁文件的竞态。
 */
pub struct FileLock {
    _inner: console_shared::store::StoreLock,
}

impl FileLock {
    pub fn acquire(path: &Path) -> std::io::Result<Self> {
        let inner = console_shared::store::StoreLock::acquire_at(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::WouldBlock {
                std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    format!("账本锁等超时（{} 被占用）", path.display()),
                )
            } else {
                e
            }
        })?;
        Ok(Self { _inner: inner })
    }
}

/// 从消息的 `time` 字段取"哪一天"`YYYYMMDD`。
///
/// ⚠️ 必须**两种格式都认**：账本里混着两种写法 ——
///   旧 Node 写的十四位本地串 `20261118223306`，新代码写的 ISO `2026-12-06T08:15:00+00:00`
///   （真实账本 `data/office/board.jsonl` 第一条就是前者）。
///   旧 Node 原来用 `.startsWith(d)`，对 ISO 恒 false ⇒ 那几条在任何一天都筛不到，
///   2026-11-22 专门修过一次。这里照修好之后的口径实现。
///   返回空串表示"认不出是哪天"（调用方按"不属于这天"处理，而不是按"今天"）。
pub fn day_of_time(t: &str) -> String {
    let s = t.trim();
    if s.is_empty() {
        return String::new();
    }
    // 十四位本地串：前八位就是日期
    if s.len() >= 14 && s.chars().take(14).all(|c| c.is_ascii_digit()) {
        return s[..8].to_string();
    }
    // ISO：取日期段（`2026-12-06T...` → `20261206`）
    // ⚠️ ISO 里的时区可能是 +00:00（UTC）。这里按**字面日期**取，与旧 Node `dayOfTime` 同口径
    //    —— 两边必须一致，否则同一条消息在两个版本里属于不同的天。
    if s.len() >= 10 && s.as_bytes().get(4) == Some(&b'-') && s.as_bytes().get(7) == Some(&b'-') {
        let d: String = s[..10].chars().filter(|c| c.is_ascii_digit()).collect();
        if d.len() == 8 {
            return d;
        }
    }
    // 兜底：认不出来就是空
    String::new()
}

impl OfficeDataLayer {
    pub fn new(office_dir: PathBuf, data_root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&office_dir);
        // 收件/产出/日志 的根：`office_dir` 的同级（= 数据根）。
        // ⚠️ 与旧 Node `dirs.js` 的 `DEFAULT_ROOT` 同义：`OFFICE_DATA_DIR` 的上一级。
        //    这里不在签名上加参数 —— 7 处调用点全都是 `new(<data>/office, data)` 这个形状，
        //    改签名只会让 7 个地方各抄一遍同样的推导，反而更容易漂。
        let dirs_root = office_dir
            .parent()
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|| data_root.clone());
        let _ = fs::create_dir_all(dirs_root.join("收件"));
        let _ = fs::create_dir_all(dirs_root.join("产出"));
        let _ = fs::create_dir_all(dirs_root.join("日志"));
        Self {
            data_dir: office_dir,
            control_data_root: data_root,
            dirs_root,
            seq_high_watermark: Arc::new(AtomicU64::new(0)),
        }
    }

    /// 收件根：`<数据根>/收件`（与旧 Node `dirs.INBOX_DIR` 同位置）
    pub fn inbox_root(&self) -> PathBuf {
        self.dirs_root.join("收件")
    }

    /// 产出根：`<数据根>/产出`（与旧 Node `dirs.OUTPUT_DIR` 同位置）
    pub fn output_root(&self) -> PathBuf {
        self.dirs_root.join("产出")
    }

    /// 日志根：`<数据根>/日志`（与旧 Node `dirs.LOG_DIR` 同位置）
    pub fn log_root(&self) -> PathBuf {
        self.dirs_root.join("日志")
    }

    /// 某成员某天的产出目录 `产出/<成员>/<日期>`，并确保存在。
    /// 判据照抄旧 Node `dirs.js:97-103`：成员 id 不许带路径分隔符/危险字符，
    /// 日期必须是八位数字 —— 这两道是防路径注入的闸，不是可有可无的校验。
    pub fn work_dir(&self, member_id: &str, date: &str) -> std::io::Result<PathBuf> {
        if !Self::valid_member_id(member_id) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("非法的成员 id: {member_id}"),
            ));
        }
        if !Self::valid_date(date) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("日期必须是 YYYYMMDD 八位数字: {date}"),
            ));
        }
        let dir = self.output_root().join(member_id).join(date);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    /// 成员 id 安全校验（照抄旧 Node `dirs.js:50-53`）
    pub fn valid_member_id(id: &str) -> bool {
        !id.is_empty()
            && id.chars().count() <= 64
            && !id.starts_with('.')
            && !id.chars().any(|c| "\\/:*?\"<>|".contains(c))
    }

    /// 日期段安全校验（照抄旧 Node `dirs.js:62-64`）
    pub fn valid_date(date: &str) -> bool {
        date.len() == 8 && date.chars().all(|c| c.is_ascii_digit())
    }

    /// 本地日期 `YYYYMMDD`（照抄旧 Node `dirs.dateStamp`，用**本地**时区，
    /// 不是 UTC —— 按天分目录必须跟人看到的"今天"一致）
    pub fn date_stamp_now() -> String {
        chrono::Local::now().format("%Y%m%d").to_string()
    }

    pub fn messages_file(&self) -> PathBuf {
        // ⚠️⚠️ 2026-12-06 修（复审发现，阻断 B6）：
        //    这行原来写的是 `messages.jsonl`，而旧 Node 账本叫 `board.jsonl`
        //    （`backend/office/data-layer.js` 的 BOARD_FILE）。线上一份 1229 条的账本，
        //    Rust 版 `read_messages()` 读到 **0 条**，切换后历史消息整段消失，且不报错。
        //    ⇒ 改回 `board.jsonl`。文件名是**数据兼容的一部分**，不是内部实现细节。
        self.data_dir.join("board.jsonl")
    }

    /// 账本 seq 的正本：`seq.txt`（与旧 Node 的 `SEQ_FILE` 同名同义）。
    ///
    /// ⚠️ 2026-12-06 加：旧实现在每次 `append_message` 里 `read_messages()` 读**整个账本**
    ///    再数最大 seq —— 账本 1229 条时每发一条消息读一遍全文件，而且并发下两个线程
    ///    读到同一个 max 就会写重复 seq。改成读一个小文件，并在文件锁内自增。
    pub fn seq_file(&self) -> PathBuf {
        self.data_dir.join("seq.txt")
    }

    pub fn read_messages(&self) -> Vec<Value> {
        let Ok(raw) = fs::read_to_string(self.messages_file()) else {
            return Vec::new();
        };
        raw.lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect()
    }

    /// 2026-12-21 审查 L8：按 seq / msgId 精确查单条，逐行流式扫描账本、命中即停，
    /// 不再先整文件读入并解析全部消息再线性查找。语义与原 `read_messages()` 后过滤一致：
    /// 返回 (seq 命中, msgId 命中)；同传两者时由调用方比较是否同一条。
    pub fn find_message(&self, seq_want: Option<u64>, id_want: Option<&str>) -> (Option<Value>, Option<Value>) {
        use std::io::{BufRead, BufReader};
        let Ok(f) = fs::File::open(self.messages_file()) else {
            return (None, None);
        };
        let mut seq_hit: Option<Value> = None;
        let mut id_hit: Option<Value> = None;
        for line in BufReader::new(f).lines() {
            let Ok(line) = line else { continue };
            let t = line.trim();
            if t.is_empty() {
                continue;
            }
            // 快速路径：不含目标 seq/msgId 特征的行不必解析整条 JSON
            let maybe_seq = seq_want.is_some() && t.contains("\"seq\"");
            let maybe_id = id_want.is_some() && t.contains("\"id\"");
            if !maybe_seq && !maybe_id {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(t) else {
                continue;
            };
            if seq_hit.is_none() {
                if let Some(s) = seq_want {
                    if v.get("seq").and_then(|x| x.as_u64()) == Some(s) {
                        seq_hit = Some(v.clone());
                    }
                }
            }
            if id_hit.is_none() {
                if let Some(id) = id_want {
                    if v.get("id").and_then(|x| x.as_str()) == Some(id) {
                        id_hit = Some(v.clone());
                    }
                }
            }
            if seq_hit.is_some() && id_hit.is_some() {
                break;
            }
            // 只查 msgId 时命中即可停；只查 seq 或 seq 命中且 id 已对上时也可停
            // （seq 命中的 id 与目标不符时，调用方按 mismatch 处理，无需再找 id_hit）。
            if seq_want.is_none() && id_hit.is_some() {
                break;
            }
            if let Some(s) = seq_hit.as_ref() {
                if id_want.is_none() || s.get("id").and_then(|x| x.as_str()) == id_want {
                    break;
                }
            }
        }
        (seq_hit, id_hit)
    }

    /**
     * 追加一条消息（**并发安全**）。
     *
     * ⚠️⚠️ 2026-12-06 重写（复审发现，阻断 A1）。原实现三个缺陷叠在一起：
     *   ① **没有锁**：整个 crate `grep Mutex|RwLock` 零命中；
     *   ② **读全文件算 seq**：两线程同时读到最后一条 seq=100，都写 101；
     *   ③ **`writeln!` 拆两次系统调用**：`write("...")` + `write("\n")`，
     *      并发时两行交叉 ⇒ 半行。
     *    实测：16 客户端 × 10 条 = 160 请求**全部返回 ok:true**，实际只落 136 行，
     *    其中 18 行坏 JSON 被 `read_messages` 的 `filter_map(...ok())` 静默丢弃，
     *    160 条消息只占 44 个不同 seq。
     *
     *    ⇒ 三重修法：
     *      · **文件锁**（跨进程也有效，因为 `OfficeDataLayer` 会被 clone 成多份，
     *        进程内 `Mutex` 挡不住另一个进程/另一个实例）；
     *      · **seq 从 `seq.txt` 取**，不读账本；
     *      · **单次 `write_all`**，把正文和换行拼成一个 buffer 一次写完。
     *
     *    读侧 `filter_map(...ok())` 保留（坏行不该让整个账本读不出来），
     *    但写侧从此不该再产生坏行。
     */
    pub fn append_message(&self, env: Value) -> io::Result<Value> {
        io_step("创建办公室数据目录", fs::create_dir_all(&self.data_dir))?;

        // 文件锁覆盖「取 seq → 写行」整段：中间不能让别的写者插进来。
        let _guard = io_step("创建账本锁 .board.lock", FileLock::acquire(&self.data_dir.join(".board.lock")))?;

        self.append_message_locked(env)
    }

    /// Validate the current ledger and append only while holding the same board
    /// lock. A duplicate (or conflicting reuse of source+id) cannot slip in
    /// between validation and persistence, even across data-layer instances.
    pub(crate) fn append_validated_message(
        &self,
        env: Value,
        known_members: &std::collections::BTreeSet<String>,
    ) -> io::Result<Result<Value, crate::envelope::ValidateOutcome>> {
        fs::create_dir_all(&self.data_dir)?;
        let _guard = FileLock::acquire(&self.data_dir.join(".board.lock"))?;
        match crate::envelope::validate_envelope(self, &env, known_members) {
            crate::envelope::ValidateOutcome::Accept => self.append_message_locked(env).map(Ok),
            outcome => Ok(Err(outcome)),
        }
    }

    fn append_message_locked(&self, mut env: Value) -> io::Result<Value> {
        let next_seq = self.next_seq_locked()?;
        if let Some(obj) = env.as_object_mut() {
            obj.insert("seq".to_string(), json!(next_seq));
            if !obj.contains_key("time") || obj.get("time").and_then(|v| v.as_str()).unwrap_or("").is_empty() {
                obj.insert("time".to_string(), json!(Utc::now().to_rfc3339()));
            }
        }
        let mut line = serde_json::to_string(&env)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        line.push('\n');   // ⚠️ 换行必须在同一次写里，否则就是原来那个撕裂行

        let mut f = io_step(
            "打开账本 board.jsonl",
            OpenOptions::new().create(true).append(true).open(self.messages_file()),
        )?;
        io_step("追加账本 board.jsonl", f.write_all(line.as_bytes()))?;
        io_step("同步账本 board.jsonl", f.sync_all())?;
        Ok(env)
    }

    /// Allocate under .board.lock; reconcile before the first write or after a counter reset.
    fn next_seq_locked(&self) -> io::Result<u64> {
        let seq_path = self.seq_file();
        let persisted = match fs::read_to_string(&seq_path) {
            Ok(raw) => raw.trim().parse::<u64>().unwrap_or(0),
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => 0,
            Err(err) => io_step("读取消息序号 seq.txt", Err(err))?,
        };
        let seen = self.seq_high_watermark.load(Ordering::Relaxed);
        let base = if seen == 0 || persisted < seen {
            persisted.max(seen).max(io_step("核对账本最大序号", self.ledger_max_seq())?)
        } else {
            persisted
        };
        let next = base.checked_add(1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "消息序号已达上限"))?;
        let tmp = seq_path.with_extension("txt.tmp");
        io_step("写入序号临时文件 seq.txt.tmp", fs::write(&tmp, next.to_string()))?;
        io_step("更新消息序号 seq.txt", fs::rename(&tmp, &seq_path))?;
        self.seq_high_watermark.store(next, Ordering::Relaxed);
        Ok(next)
    }

    fn ledger_max_seq(&self) -> io::Result<u64> {
        let file = match fs::File::open(self.messages_file()) {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(err) => return Err(err),
        };
        let mut reader = BufReader::new(file);
        let mut line = Vec::new();
        let mut max_seq = 0;
        while reader.read_until(b'\n', &mut line)? != 0 {
            if let Ok(value) = serde_json::from_slice::<Value>(&line) {
                if let Some(seq) = value.get("seq").and_then(Value::as_u64) {
                    max_seq = max_seq.max(seq);
                }
            }
            line.clear();
        }
        Ok(max_seq)
    }

    pub fn tasks_file(&self) -> PathBuf {
        self.data_dir.join("tasks.json")
    }

    pub fn members_file(&self) -> PathBuf {
        self.data_dir.join("members.json")
    }

    pub fn events_file(&self) -> PathBuf {
        // ⚠️⚠️ 2026-12-06 修（阻断 B8）：旧 Node 的日志是**按天一个文件**
        //    `日志/<YYYYMMDD>.jsonl`（`log.js:91`），而这里原来是一个 `events.jsonl`。
        //    真实机器 `data/日志/` 下已经有 20261118..20261126 每天 10~25MB 的正本，
        //    Rust 版切换后会另起一个文件 ⇒ `read_log` 按天翻**一条都读不到**，
        //    历史与新增全断，且不报错。⇒ 改成按天，路径与 `read_log(date)` 同步。
        self.log_file_for(&Self::date_stamp_now())
    }

    /// 某天的日志文件 `日志/<YYYYMMDD>.jsonl`（与旧 Node `log.js:103` 同路径同格式）
    pub fn log_file_for(&self, date: &str) -> PathBuf {
        self.log_root().join(format!("{date}.jsonl"))
    }

    pub fn state_file(&self) -> PathBuf {
        self.data_dir.join("bridge-state.json")
    }

    pub fn list_tasks(&self) -> Vec<TaskRecord> {
        let Some(v) = read_json_value(&self.tasks_file()) else {
            return Vec::new();
        };
        if let Some(arr) = v.get("tasks").and_then(|t| t.as_array()) {
            return arr
                .iter()
                .filter_map(|x| serde_json::from_value::<TaskRecord>(x.clone()).ok())
                .collect();
        }
        if let Some(arr) = v.as_array() {
            return arr
                .iter()
                .filter_map(|x| serde_json::from_value::<TaskRecord>(x.clone()).ok())
                .collect();
        }
        // ⚠️ 2026-12-06 加：旧 Node 的 `tasks.json` 在**有内容**时是顶层扁平 map
        //    （`{ "T2026...": {...} }`，键是主任务 id），没有 `tasks` 这层包装。
        //    线上那份当前是 `{}`（空对象）所以没暴露，但一旦有历史任务，
        //    不认这个形状就等于任务表读不到 —— 与 `members.json` 同一个坑。
        if let Some(obj) = v.as_object() {
            return obj
                .values()
                .filter_map(|x| serde_json::from_value::<TaskRecord>(x.clone()).ok())
                .collect();
        }
        Vec::new()
    }

    /// 写任务板。
    ///
    /// ⚠️⚠️ 2026-12-06 修（阻断 A1 的同一类问题，任务板这一半）：
    ///    原来 `set_subtask_state` / `upsert_task` 都是「读全表 → 改一处 → 整表写回」，
    ///    而这条读改写链**没有锁**。同一份 `tasks.json` 有两个写者时，
    ///    后写完的那份会拿自己读到的旧快照盖掉对方的改动 —— 静默丢更新。
    ///    加进时限巡检之后写者变多了（巡检 + 收消息），这个洞会明显更容易撞上。
    ///    ⇒ 收进文件锁。
    pub fn save_tasks(&self, tasks: &[TaskRecord]) -> std::io::Result<()> {
        let _guard = FileLock::acquire(&self.data_dir.join(".tasks.lock"))?;
        self.save_tasks_unlocked(tasks)
    }

    /// 不加锁地写（只给已经持锁的调用方用）
    fn save_tasks_unlocked(&self, tasks: &[TaskRecord]) -> std::io::Result<()> {
        let _ = fs::create_dir_all(&self.data_dir);
        write_json_atomic(
            &self.tasks_file(),
            &json!({ "savedAt": Utc::now().to_rfc3339(), "tasks": tasks }),
        )
    }

    /// 读-改-写一条子任务（**持锁**，并发安全）。
    ///
    /// `f` 拿到那件子任务的引用，改完返回 `true` 表示"这次确实改了"。
    /// ⚠️ 不要在 `f` 里再调本结构体的任何加锁方法：`FileLock` 不重入。
    pub fn update_subtask<F>(&self, sub_id: &str, mut f: F) -> std::io::Result<bool>
    where
        F: FnMut(&mut Subtask) -> bool,
    {
        let _guard = FileLock::acquire(&self.data_dir.join(".tasks.lock"))?;
        let mut tasks = self.list_tasks();
        let now = Utc::now().to_rfc3339();
        let mut changed = false;
        for t in &mut tasks {
            for st in &mut t.subtasks {
                if st.id == sub_id {
                    if f(st) {
                        st.state_updated_at = Some(now.clone());
                        changed = true;
                    }
                }
            }
        }
        if changed {
            self.save_tasks_unlocked(&tasks)?;
        }
        Ok(changed)
    }

    /// tried 补一个人（重派时用来拒原人）。幂等：已在名单里就不重复加。
    pub fn add_subtask_tried(&self, sub_id: &str, member_id: &str) -> std::io::Result<bool> {
        self.update_subtask(sub_id, |st| {
            if st.tried.iter().any(|x| x == member_id) {
                false
            } else {
                st.tried.push(member_id.to_string());
                true
            }
        })
    }

    pub fn get_task(&self, main_id: &str) -> Option<TaskRecord> {
        self.list_tasks().into_iter().find(|t| t.id == main_id)
    }

    /// 持锁读-改-写整个任务板（并发安全）。
    pub fn update_tasks<F, R>(&self, f: F) -> std::io::Result<R>
    where
        F: FnOnce(&mut Vec<TaskRecord>) -> (bool, R),
    {
        fs::create_dir_all(&self.data_dir)?;
        let _guard = FileLock::acquire(&self.data_dir.join(".tasks.lock"))?;
        let mut tasks = self.list_tasks();
        let (changed, out) = f(&mut tasks);
        if changed {
            self.save_tasks_unlocked(&tasks)?;
        }
        Ok(out)
    }

    pub fn upsert_task(&self, task: TaskRecord) -> std::io::Result<()> {
        self.update_tasks(|tasks| {
            if let Some(pos) = tasks.iter().position(|t| t.id == task.id) {
                tasks[pos] = task;
            } else {
                tasks.push(task);
            }
            (true, ())
        })
    }

    pub fn set_subtask_state(&self, sub_id: &str, state: &str, note: Option<&str>) -> std::io::Result<bool> {
        // ⚠️ 2026-12-06：改走 `update_subtask`（持锁读-改-写）。
        //    原来这里是裸的"读全表→改→整表写回"，并发下会丢更新。
        self.update_subtask(sub_id, |st| {
            st.state = state.to_string();
            if let Some(n) = note {
                st.note = n.to_string();
            }
            true
        })
    }

    pub fn close_task(&self, main_id: &str) -> std::io::Result<bool> {
        self.update_tasks(|tasks| {
            let mut changed = false;
            for t in tasks.iter_mut() {
                if t.id == main_id && !t.closed {
                    t.closed = true;
                    t.closed_at = Some(Utc::now().to_rfc3339());
                    changed = true;
                }
            }
            (changed, changed)
        })
    }

    pub fn next_task_id(&self) -> String {
        let today = Utc::now().format("%Y%m%d").to_string();
        let prefix = format!("T{today}-");
        let max_n = self
            .list_tasks()
            .iter()
            .filter_map(|t| t.id.strip_prefix(&prefix))
            .filter_map(|s| s.parse::<u32>().ok())
            .max()
            .unwrap_or(0);
        format!("{prefix}{:03}", max_n + 1)
    }

    pub fn load_members(&self) -> BTreeMap<String, MemberCard> {
        self.load_members_unlocked()
    }

    pub fn save_members(&self, map: &BTreeMap<String, MemberCard>) -> std::io::Result<()> {
        self.save_members_unlocked(map)
    }

    /**
     * 成员册的**读—改—写**一体化（并发安全）。
     *
     * ⚠️ 2026-12-06 加（复审发现，与阻断 A2 同一类）：办公室有 3 处
     *    「`load_members()` → 改 → `save_members()`」的调用（`bridge.rs:576/623/1011`），
     *    中间没有锁 ⇒ 两个并发请求各读一份旧册、各写一份自己的，后写的覆盖先写的。
     *    成员卡被覆盖的后果是成员"消失"、门牌号丢失 ⇒ 唤醒全哑。
     *
     *    统一走这里：锁内读、改、写，调用方只给闭包。
     *
     * ⚠️ **不要在闭包里再调 `update_members`**：`FileLock` 不重入，会等 5 秒然后报超时。
     * @param f 拿到可变成员册之后的改动
     */
    pub fn update_members<F, R>(&self, f: F) -> std::io::Result<R>
    where
        F: FnOnce(&mut BTreeMap<String, MemberCard>) -> R,
    {
        fs::create_dir_all(&self.data_dir)?;
        let _guard = FileLock::acquire(&self.data_dir.join(".members.lock"))?;
        let mut map = self.load_members_unlocked();
        let out = f(&mut map);
        self.save_members_unlocked(&map)?;
        Ok(out)
    }

    /// 不取锁的读（`update_members` 内部用；外部请用 `load_members`）
    fn load_members_unlocked(&self) -> BTreeMap<String, MemberCard> {
        let Some(v) = read_json_value(&self.members_file()) else {
            return BTreeMap::new();
        };
        let mut out = BTreeMap::new();
        if let Some(obj) = v.get("members").and_then(|m| m.as_object()) {
            for (k, val) in obj {
                if let Ok(card) = serde_json::from_value::<MemberCard>(val.clone()) {
                    out.insert(k.clone(), card);
                }
            }
        } else if let Some(arr) = v.as_array() {
            for val in arr {
                if let Ok(card) = serde_json::from_value::<MemberCard>(val.clone()) {
                    out.insert(card.id.clone(), card);
                }
            }
        } else if let Some(obj) = v.as_object() {
            // 旧 Node 的 `members.json` 是**顶层扁平 map**（没有 `members` 包装），
            // 线上那份 5 张卡就长这样。不认它 ⇒ 全体成员被判不存在。
            for (k, val) in obj {
                if let Ok(card) = serde_json::from_value::<MemberCard>(val.clone()) {
                    out.insert(k.clone(), card);
                }
            }
        }
        out
    }

    fn save_members_unlocked(&self, map: &BTreeMap<String, MemberCard>) -> std::io::Result<()> {
        write_json_atomic(
            &self.members_file(),
            &json!({ "savedAt": Utc::now().to_rfc3339(), "members": map }),
        )
    }

    /// 追加一条系统日志。
    ///
    /// ⚠️⚠️ 2026-12-06 重写（阻断 B8）。原来是 `self.data_dir` 下一个 `events.jsonl`、
    /// 字段随手塞个 `time`。旧 Node 的正本在 `log.js:75-93`：
    ///   · 路径 `日志/<YYYYMMDD>.jsonl`（按天一个，与 `read_log(date)` 一一对应）；
    ///   · 字段固定七个：`ts`(本地 `YYYY-MM-DD HH:MM:SS`) / `type` / `taskId` / `subId`
    ///     / `who` / `why` / `extra`，**缺了也要写 null**（界面按这几个键取值）；
    ///   · `type` 只许固定词，写错必须报错 —— 界面按类型上色，自由文本会显示成空白。
    /// 这里照抄这三条。字段名不改：`ts` 不是 `time`，`type` 不是 `event`
    /// —— 旧日志 100+MB 就在盘上，改一个字就是读不出来。
    pub fn log_event(&self, event: Value) -> std::io::Result<()> {
        const EVENT_TYPES: [&str; 7] =
            ["reject", "cancel", "kick", "dispatcher-dead", "over", "state", "retry"];
        let etype = event
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        if !EVENT_TYPES.contains(&etype.as_str()) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "日志事件 type 必须是固定词({})，收到: {etype}",
                    EVENT_TYPES.join("/")
                ),
            ));
        }
        let mut line = serde_json::Map::new();
        line.insert(
            "ts".into(),
            json!(chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()),
        );
        line.insert("type".into(), json!(etype));
        // 四个可选字段：**缺了写 null**，不能省略键（界面按键取值）
        for k in ["taskId", "subId", "who", "why"] {
            let v = match event.get(k) {
                Some(Value::String(s)) => json!(s),
                Some(Value::Null) | None => Value::Null,
                Some(other) => json!(other.to_string()),
            };
            line.insert(k.into(), v);
        }
        line.insert(
            "extra".into(),
            event.get("extra").cloned().unwrap_or(Value::Null),
        );

        let file = self.events_file();
        if let Some(parent) = file.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut f = OpenOptions::new().create(true).append(true).open(&file)?;
        writeln!(f, "{}", Value::Object(line))?;
        Ok(())
    }

    /// 读某天的日志（`date` 缺省今天）。返回旧 Node 那七个字段的行。
    pub fn read_log(&self, date: Option<&str>) -> std::io::Result<Vec<Value>> {
        let d = match date {
            Some(s) if !s.trim().is_empty() => s.trim().to_string(),
            _ => Self::date_stamp_now(),
        };
        if !Self::valid_date(&d) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("日期必须是 YYYYMMDD 八位数字: {d}"),
            ));
        }
        let Ok(raw) = fs::read_to_string(self.log_file_for(&d)) else {
            return Ok(Vec::new());
        };
        let mut all: Vec<Value> = raw
            .lines()
            .filter(|l| !l.trim().is_empty())
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect();
        // 旧 Node 读完按 ts 升序（`bridge.js:2229`）
        all.sort_by(|a, b| {
            let ka = a.get("ts").and_then(|v| v.as_str()).unwrap_or("");
            let kb = b.get("ts").and_then(|v| v.as_str()).unwrap_or("");
            ka.cmp(kb)
        });
        Ok(all)
    }

    /// 收件目录 `收件/<主任务 id>`（与旧 Node `dirs.inboxDir` 同位置）。
    /// ⚠️ 调用即建目录 —— 旧 Node 注释点名：只在**真要往里放东西**时调。
    pub fn inbox_dir(&self, main_id: &str) -> PathBuf {
        self.inbox_root().join(main_id)
    }

    fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
        if meta.file_type().is_symlink() {
            return true;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
            if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
                return true;
            }
        }
        false
    }

    fn validate_single_segment(seg: &str) -> std::io::Result<()> {
        let s = seg.trim();
        if s.is_empty()
            || s == "."
            || s == ".."
            || s.contains("..")
            || s.contains('/')
            || s.contains('\\')
            || s.contains(':')
            || s.chars().any(|c| c.is_control())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("非法路径段（仅允许单个安全目录名）：{seg}"),
            ));
        }
        Ok(())
    }

    fn check_no_reparse_between(root: &Path, target: &Path) -> std::io::Result<()> {
        let mut cur = target.to_path_buf();
        loop {
            if let Ok(meta) = fs::symlink_metadata(&cur) {
                if Self::is_reparse_or_symlink(&meta) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("路径经过符号链接或重解析点，拒绝访问：{}", cur.display()),
                    ));
                }
            }
            if cur == root {
                break;
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            if parent == cur {
                break;
            }
            cur = parent.to_path_buf();
        }
        Ok(())
    }

    /// 校验并返回收件目录 `收件/<主任务 id>`，保证 `main_id` 为单路径段且目标严格留在 `inbox_root()` 内（不经符号链接/重解析点）。
    pub fn validated_inbox_dir(&self, main_id: &str) -> std::io::Result<PathBuf> {
        Self::validate_single_segment(main_id)?;
        let root = self.inbox_root();
        fs::create_dir_all(&root)?;
        let root_meta = fs::symlink_metadata(&root)?;
        if Self::is_reparse_or_symlink(&root_meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("收件根目录是符号链接或重解析点：{}", root.display()),
            ));
        }
        let canon_root = fs::canonicalize(&root)?;
        let dest = root.join(main_id.trim());
        Self::check_no_reparse_between(&root, &dest)?;
        let canon_dest = Self::canonicalize_with_missing_tail(&dest)?;
        if !canon_dest.starts_with(&canon_root) || canon_dest == canon_root {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("目标路径超出收件目录边界：{}", dest.display()),
            ));
        }
        Ok(dest)
    }

    /// 校验 `task.deliver` 的 `where` 源路径是否位于本办公室 `产出/` 根目录内且非符号链接/重解析点。
    pub fn validate_deliver_source(&self, src: &Path) -> std::io::Result<PathBuf> {
        let meta = fs::symlink_metadata(src)?;
        if Self::is_reparse_or_symlink(&meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("拒绝复制符号链接或重解析点路径：{}", src.display()),
            ));
        }
        let out_root = self.output_root();
        let root_meta = fs::symlink_metadata(&out_root)?;
        if Self::is_reparse_or_symlink(&root_meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("产出根目录是符号链接或重解析点：{}", out_root.display()),
            ));
        }
        let canon_root = fs::canonicalize(&out_root)?;
        let canon_src = fs::canonicalize(src)?;
        if !canon_src.starts_with(&canon_root) || canon_src == canon_root {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "源路径超出允许的产出目录边界：{}（仅允许 {} 下的子路径）",
                    src.display(),
                    self.output_root().display()
                ),
            ));
        }
        Self::check_no_reparse_between(&out_root, src)?;
        Ok(canon_src)
    }

    /// 完整的受边界约束交付复制：源严格限定在 `产出/` 内，目标严格限定在 `收件/<main_id>` 内，
    /// 且递归过程中每层源、目标与已有文件均禁止经过符号链接/重解析点或越界。
    pub fn deliver_into_inbox(&self, src: &Path, main_id: &str) -> std::io::Result<()> {
        let valid_src = self.validate_deliver_source(src)?;
        let dest = self.validated_inbox_dir(main_id)?;
        let canon_out_root = fs::canonicalize(self.output_root())?;
        let canon_inbox_root = fs::canonicalize(self.inbox_root())?;
        Self::copy_into_with_bounds(&valid_src, &dest, Some(&canon_out_root), Some(&canon_inbox_root))
    }

    pub fn copy_into(src: &Path, dest: &Path) -> std::io::Result<()> {
        Self::copy_into_with_bounds(src, dest, None, None)
    }

    fn copy_into_with_bounds(
        src: &Path,
        dest: &Path,
        src_bound: Option<&Path>,
        dest_bound: Option<&Path>,
    ) -> std::io::Result<()> {
        const MAX_COPY_DEPTH: usize = 32;
        let canon_src = fs::canonicalize(src)?;
        let dest_check = Self::canonicalize_with_missing_tail(dest)?;
        if dest_check == canon_src || dest_check.starts_with(&canon_src) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "拒绝循环复制：目标路径 {} 位于源路径 {} 内部",
                    dest.display(),
                    src.display()
                ),
            ));
        }
        if let Some(sb) = src_bound {
            if !canon_src.starts_with(sb) || canon_src == sb {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("源路径超出边界：{}", src.display()),
                ));
            }
        }
        if let Some(db) = dest_bound {
            if !dest_check.starts_with(db) || dest_check == db {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("目标路径超出边界：{}", dest.display()),
                ));
            }
        }
        let mut visited = HashSet::new();
        Self::copy_into_checked(src, dest, 0, MAX_COPY_DEPTH, &mut visited, src_bound, dest_bound)
    }

    fn canonicalize_with_missing_tail(path: &Path) -> std::io::Result<PathBuf> {
        let mut tail: Vec<std::ffi::OsString> = Vec::new();
        let mut cur = path;
        loop {
            if cur.exists() {
                let mut base = fs::canonicalize(cur)?;
                for seg in tail.into_iter().rev() {
                    base.push(seg);
                }
                return Ok(base);
            }
            let Some(name) = cur.file_name() else {
                return Ok(path.to_path_buf());
            };
            tail.push(name.to_os_string());
            let Some(parent) = cur.parent() else {
                return Ok(path.to_path_buf());
            };
            if parent == cur {
                return Ok(path.to_path_buf());
            }
            cur = parent;
        }
    }

    fn copy_into_checked(
        src: &Path,
        dest: &Path,
        depth: usize,
        max_depth: usize,
        visited: &mut HashSet<PathBuf>,
        src_bound: Option<&Path>,
        dest_bound: Option<&Path>,
    ) -> std::io::Result<()> {
        if depth > max_depth {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("目录复制层级超过上限（>{max_depth}）：{}", src.display()),
            ));
        }
        let meta = fs::symlink_metadata(src)?;
        if Self::is_reparse_or_symlink(&meta) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("拒绝跟随符号链接或重解析点：{}", src.display()),
            ));
        }
        let canon_src = fs::canonicalize(src)?;
        if let Some(sb) = src_bound {
            if !canon_src.starts_with(sb) {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("递归源路径超出产出根边界：{}", src.display()),
                ));
            }
        }
        if let Ok(dest_meta) = fs::symlink_metadata(dest) {
            if Self::is_reparse_or_symlink(&dest_meta) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("目标位置是符号链接或重解析点，拒绝写入：{}", dest.display()),
                ));
            }
        }
        if let Some(db) = dest_bound {
            Self::check_no_reparse_between(db, dest)?;
            let dest_check = Self::canonicalize_with_missing_tail(dest)?;
            if !dest_check.starts_with(db) || dest_check == db {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("目标路径超出收件根边界：{}", dest.display()),
                ));
            }
        }
        if meta.is_dir() {
            if !visited.insert(canon_src.clone()) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("检测到目录循环引用：{}", src.display()),
                ));
            }
            fs::create_dir_all(dest)?;
            if let Ok(dest_meta) = fs::symlink_metadata(dest) {
                if Self::is_reparse_or_symlink(&dest_meta) {
                    visited.remove(&canon_src);
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("目标目录是符号链接或重解析点：{}", dest.display()),
                    ));
                }
            }
            let res = (|| -> std::io::Result<()> {
                for entry in fs::read_dir(src)? {
                    let entry = entry?;
                    let name = entry.file_name();
                    let name_str = name.to_string_lossy();
                    Self::validate_single_segment(&name_str)?;
                    Self::copy_into_checked(
                        &entry.path(),
                        &dest.join(&name),
                        depth + 1,
                        max_depth,
                        visited,
                        src_bound,
                        dest_bound,
                    )?;
                }
                Ok(())
            })();
            visited.remove(&canon_src);
            res?;
        } else if meta.is_file() {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent)?;
            }
            if let Ok(dest_meta) = fs::symlink_metadata(dest) {
                if Self::is_reparse_or_symlink(&dest_meta) {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("目标文件是符号链接或重解析点，拒绝覆盖：{}", dest.display()),
                    ));
                }
            }
            fs::copy(src, dest)?;
        } else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("不支持的非常规文件类型：{}", src.display()),
            ));
        }
        Ok(())
    }
}

fn io_step<T>(step: &str, result: io::Result<T>) -> io::Result<T> {
    result.map_err(|err| io::Error::new(err.kind(), format!("{step}：{err}")))
}

#[cfg(test)]
mod seq_recovery_tests {
    use super::*;

    #[test]
    fn validated_board_append_deduplicates_concurrent_source_and_id() {
        use crate::envelope::ValidateOutcome;
        use std::{collections::BTreeSet, sync::Barrier, thread};
        let root = tempfile::tempdir().unwrap();
        let data = OfficeDataLayer::new(root.path().join("office"), root.path().into());
        let barrier = Arc::new(Barrier::new(8));
        let mut threads = Vec::new();
        let env = json!({"id":"same", "source":"alice", "specversion":"1.0",
                         "type":"chat.message", "to":["bob"], "data":{"text":"hi"}});
        for _ in 0..8 {
            let data = data.clone();
            let barrier = barrier.clone();
            let env = env.clone();
            threads.push(thread::spawn(move || {
                let known = BTreeSet::from(["alice".to_owned(), "bob".to_owned()]);
                barrier.wait();
                data.append_validated_message(env, &known).unwrap()
            }));
        }
        let mut appended = 0;
        for t in threads {
            match t.join().unwrap() {
                Ok(msg) => { appended += 1; assert_eq!(msg["seq"], 1); }
                Err(ValidateOutcome::Duplicate { seq, .. }) => assert_eq!(seq, 1),
                other => panic!("unexpected validation result: {other:?}"),
            }
        }
        assert_eq!(appended, 1);
        assert_eq!(data.read_messages().len(), 1);
        let mut conflict = env;
        conflict["data"]["text"] = json!("different");
        let known = BTreeSet::from(["alice".to_owned(), "bob".to_owned()]);
        assert!(matches!(data.append_validated_message(conflict, &known).unwrap(),
                         Err(ValidateOutcome::Reject { .. })));
        assert_eq!(data.read_messages().len(), 1);
        assert_eq!(data.append_message(json!({})).unwrap()["seq"], 2);
    }

    #[test]
    fn reconciles_stale_counter_before_first_append_and_after_reset() {
        let root = tempfile::tempdir().unwrap();
        let data = OfficeDataLayer::new(root.path().join("office"), root.path().into());
        fs::write(data.messages_file(), b"{\"seq\":1237}\nnot json\n{\"seq\":1180}\n").unwrap();
        fs::write(data.seq_file(), "2").unwrap();
        assert_eq!(data.append_message(json!({})).unwrap()["seq"], 1238);
        assert_eq!(data.clone().append_message(json!({})).unwrap()["seq"], 1239);
        fs::write(data.seq_file(), "2").unwrap();
        assert_eq!(data.append_message(json!({})).unwrap()["seq"], 1240);
    }

    #[test]
    fn preserves_counter_if_a_sequence_was_reserved_but_not_appended() {
        let root = tempfile::tempdir().unwrap();
        let data = OfficeDataLayer::new(root.path().join("office"), root.path().into());
        fs::write(data.messages_file(), b"{\"seq\":5}\n").unwrap();
        fs::write(data.seq_file(), "8").unwrap();
        assert_eq!(data.append_message(json!({})).unwrap()["seq"], 9);
    }
}
