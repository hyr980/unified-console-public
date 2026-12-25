use rusqlite::{params, Connection};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Exact Node.js-compatible SQLite schema for both `mem.db` and `handover.db`.
/// Reuses exact legacy table & column names:
///   - `revive_window` (singular, column `until`)
///   - `dream_pending` (columns `version_at`, `task_id`, `reviewer`, `created_at`, `refreshed_at`)
///   - `maint_tasks` (columns `candidates`, `total`, `dedupe_key`, `lease_owner`, `lease_token`, `error`, `finished_at`)
///   - `maint_notify` (columns `kind`, `last_attempt_at`, `next_attempt_at`, `lease_owner`, `notify_token`, `lease_until`, `paused`)
///   - `agent_notices`
/// Note: NO `emo2_*` tables exist here; emotion is physically isolated per agent in `emotion/<id>.db`.
pub const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS items (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  rel           TEXT NOT NULL UNIQUE,
  title         TEXT NOT NULL,
  category      TEXT NOT NULL,
  tag           TEXT,
  mtime         TEXT,
  aliases       TEXT,
  summary       TEXT,
  body          TEXT,
  keywords      TEXT,
  status        TEXT NOT NULL DEFAULT 'active',
  version       INTEGER NOT NULL DEFAULT 1,
  source        TEXT,
  summary_head  TEXT,
  verified_at   INTEGER,
  file_mtime    INTEGER,
  file_atime    INTEGER,
  file_path     TEXT,
  read_at       INTEGER,
  read_count    INTEGER DEFAULT 0,
  indexed_at    INTEGER NOT NULL,
  track         TEXT NOT NULL DEFAULT 'agent',
  scope         TEXT NOT NULL DEFAULT 'user-global',
  workspace_key TEXT,
  agent_key     TEXT NOT NULL DEFAULT '',
  domain        TEXT NOT NULL DEFAULT 'memory',
  importance    INTEGER NOT NULL DEFAULT 3,
  tier          TEXT NOT NULL DEFAULT 'dynamic',
  inject_kind   TEXT NOT NULL DEFAULT 'none',
  origin        TEXT,
  section       TEXT,
  pinned        INTEGER NOT NULL DEFAULT 0,
  event_kind    TEXT,
  event_at      INTEGER,
  author_id     TEXT,
  author_name   TEXT,
  -- ⚠️ 2026-12-13 加：条目「来自哪个空间」（VR 花园等专用空间自动打标签用）。
  --
  --    为什么单独开一列，而不是复用现有的 `kind` / `tag` / 正文前缀：
  --      · `kind`（`event_kind`）的取值是六种事件类别（rule/pitfall/...），
  --        蓝图明确要求「不改原有 kind」，塞进去会让 /pool/stats 的 byKind
  --        多出一格它不认识的类别，分布统计直接错；
  --      · `tag` 这一列在正本里有另一套语义（'常规' / '历史'，
  --        `readonly.rs` 的 `item_folder_name` 拿它决定导出目录名），借来用会互相覆盖；
  --      · 塞正文前缀会污染 `body`：竞争档的 body 就是记忆全文，
  --        加前缀之后 `pool_search` 的关键词匹配、`summary_head` 截断、
  --        导出／做梦的正文都跟着变，而且想按「哪些条目来自 VR」筛根本没法筛。
  --
  --    ⇒ 独立可空列：老行是 NULL（读出来就是"没有来源标记"），
  --      新行按写入方给的值填，读接口原样带出来，语义单一、可筛可统计。
  source_space  TEXT
);

CREATE TABLE IF NOT EXISTS vectors (
  item_id       INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  dim           INTEGER NOT NULL,
  vec           BLOB NOT NULL,
  text_hash     TEXT
);

CREATE TABLE IF NOT EXISTS heat (
  item_id           INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  stability         REAL NOT NULL DEFAULT 0,
  difficulty        REAL NOT NULL DEFAULT 0,
  last_review       INTEGER,
  review_cnt        INTEGER NOT NULL DEFAULT 0,
  hits              INTEGER NOT NULL DEFAULT 0,
  seen_uptime_ms    INTEGER,
  last_seen_session TEXT,
  last_seen_depth   INTEGER,
  heat_pct          REAL
);

CREATE TABLE IF NOT EXISTS events (
  id      INTEGER PRIMARY KEY AUTOINCREMENT,
  ts      INTEGER NOT NULL,
  type    TEXT NOT NULL,
  payload TEXT
);

-- ⚠️ 2026-12-06 补：`links` / `audit` / `jobs` 三张表原来**本仓库根本没建**。
--
--    生产库里有这三张（`sqlite_master` 实测），而 Rust 版建库时漏了。
--    后果是"新库少三张表"：老库打开还能用（表本来就在），
--    而 Rust 起的**新库**到用时才报 `no such table` —— 那时已经在半路了。
--
--    表结构逐字照抄生产库，一个列名都不改。

-- 条目之间的关系（消化时的"新条目↔源条目"就用它）
CREATE TABLE IF NOT EXISTS links (
  src        INTEGER NOT NULL,
  dst        INTEGER NOT NULL,
  kind       TEXT NOT NULL,
  created_at INTEGER,
  PRIMARY KEY (src, dst, kind)
);

-- 改动审计：谁在什么时候把哪条改成了什么
CREATE TABLE IF NOT EXISTS audit (
  id         INTEGER PRIMARY KEY AUTOINCREMENT,
  ts         INTEGER NOT NULL,
  actor      TEXT NOT NULL,
  item_id    INTEGER NOT NULL,
  action     TEXT NOT NULL,
  fields     TEXT,
  before_hash TEXT, after_hash TEXT,
  before_len  INTEGER, after_len  INTEGER,
  summary_before TEXT, summary_after TEXT,
  version    INTEGER,
  note       TEXT
);

-- 长任务（断点续跑用）
CREATE TABLE IF NOT EXISTS jobs (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  name        TEXT NOT NULL,
  status      TEXT NOT NULL,
  started_at  INTEGER,
  finished_at INTEGER,
  cursor      TEXT,
  input_hash  TEXT,
  result      TEXT,
  note        TEXT
);

CREATE TABLE IF NOT EXISTS attachments (
  id        INTEGER PRIMARY KEY AUTOINCREMENT,
  item_id   INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  filename  TEXT NOT NULL,
  orig_name TEXT,
  caption   TEXT,
  mime      TEXT,
  size      INTEGER,
  sha256    TEXT,
  added_at  INTEGER,
  UNIQUE(item_id, filename)
);

CREATE TABLE IF NOT EXISTS categories (
  seq         INTEGER PRIMARY KEY,
  name        TEXT NOT NULL UNIQUE,
  description TEXT,
  created_at  INTEGER
);

CREATE TABLE IF NOT EXISTS service (
  id               INTEGER PRIMARY KEY CHECK (id = 1),
  first_started_at INTEGER NOT NULL,
  uptime_total_ms  INTEGER NOT NULL DEFAULT 0,
  started_at       INTEGER,
  last_beat_at     INTEGER
);

CREATE TABLE IF NOT EXISTS sessions (
  id              TEXT PRIMARY KEY,
  started_at      INTEGER NOT NULL,
  ended_at        INTEGER,
  uptime_at_start INTEGER,
  uptime_at_end   INTEGER,
  source          TEXT
);

CREATE TABLE IF NOT EXISTS revive_window (
  item_id      INTEGER PRIMARY KEY,
  until        INTEGER NOT NULL,
  task_id      TEXT,
  verdict      TEXT,
  reason       TEXT,
  reviewer     TEXT,
  created_at   INTEGER NOT NULL,
  refreshed_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_revive_until ON revive_window(until);

CREATE TABLE IF NOT EXISTS dream_pending (
  item_id      INTEGER PRIMARY KEY,
  verdict      TEXT NOT NULL,
  task_id      TEXT,
  version_at   INTEGER NOT NULL DEFAULT 1,
  reason       TEXT,
  reviewer     TEXT,
  created_at   INTEGER NOT NULL,
  refreshed_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_dream_pending_verdict ON dream_pending(verdict);

CREATE TABLE IF NOT EXISTS maint_tasks (
  id          TEXT PRIMARY KEY,
  kind        TEXT NOT NULL,
  state       TEXT NOT NULL,
  candidates  TEXT,
  total       INTEGER NOT NULL DEFAULT 0,
  dedupe_key  TEXT,
  lease_owner TEXT,
  lease_token TEXT,
  lease_until INTEGER,
  attempts    INTEGER NOT NULL DEFAULT 0,
  result      TEXT,
  error       TEXT,
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL,
  finished_at INTEGER
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_maint_dedupe_open
  ON maint_tasks(dedupe_key)
  WHERE dedupe_key IS NOT NULL AND state IN ('claimable','in_progress','pending_apply');
CREATE INDEX IF NOT EXISTS idx_maint_state ON maint_tasks(state, kind);

CREATE TABLE IF NOT EXISTS maint_notify (
  id              INTEGER PRIMARY KEY AUTOINCREMENT,
  task_id         TEXT NOT NULL,
  kind            TEXT NOT NULL DEFAULT '',
  created_at      INTEGER NOT NULL,
  delivered_at    INTEGER,
  attempts        INTEGER NOT NULL DEFAULT 0,
  last_attempt_at INTEGER,
  next_attempt_at INTEGER,
  last_error      TEXT,
  lease_owner     TEXT,
  notify_token    TEXT,
  lease_until     INTEGER,
  paused          INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_maint_notify_pending ON maint_notify(delivered_at, id);

CREATE TABLE IF NOT EXISTS agent_notices (
  id           INTEGER PRIMARY KEY AUTOINCREMENT,
  agent_id     TEXT NOT NULL,
  -- ⚠️⚠️ 2026-12-06 补两列（复审发现，阻断 A3）。
  --    线上旧库（`data/memory/mem.db`，`PRAGMA table_info` 实测）是：
  --      id, agent_id, from_agent, task_id, kind(默认'permanent-layer'),
  --      text(NOT NULL), created_at, delivered_at, acked_at
  --    Rust 原来建的缺 `from_agent` 与 `text`，还多了一个 `payload`。
  --    而 `text` 在旧库里是 **NOT NULL** ⇒ Rust 那条 INSERT 直接报
  --      `NOT NULL constraint failed: agent_notices.text`
  --    错误又被 `let _ =` 吞掉，接口照回 `ok:true`。
  --    后果：维护任务完成时"通知某某去看永久层"**一条也发不出去，零报错**。
  from_agent   TEXT,
  kind         TEXT NOT NULL DEFAULT 'permanent-layer',
  task_id      TEXT,
  text         TEXT NOT NULL,
  created_at   INTEGER NOT NULL,
  acked_at     INTEGER,
  delivered_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_agent_notices_agent ON agent_notices(agent_id, acked_at);

CREATE INDEX IF NOT EXISTS idx_items_cat ON items(category);
CREATE INDEX IF NOT EXISTS idx_heat_review ON heat(last_review);
CREATE INDEX IF NOT EXISTS idx_events_ts ON events(ts);
CREATE INDEX IF NOT EXISTS idx_attach_item ON attachments(item_id);
CREATE INDEX IF NOT EXISTS idx_sessions_start ON sessions(started_at);

-- 1. 轻量事件锚点（海马体索引，不存正文）
CREATE TABLE IF NOT EXISTS event_anchors (
  id              TEXT PRIMARY KEY,          -- 如 evt_20261224_a1b2
  title           TEXT NOT NULL,
  scope           TEXT NOT NULL DEFAULT 'shared', -- 'shared' | 'personal'
  owner_agent_id  TEXT NOT NULL DEFAULT '',  -- personal 时填归属成员 ID
  workspace_key   TEXT NOT NULL DEFAULT '',
  parent_event_id TEXT,                      -- 可选：personal 单向指向 shared 事件
  cues_json       TEXT NOT NULL DEFAULT '[]',-- 2~4 个高区分度唤起线索 JSON 数组
  heat_pct        REAL NOT NULL DEFAULT 60.0,-- 与竞争档热度/有效运行小时挂钩，低于沉降线转 dormant
  last_active_at  INTEGER NOT NULL,          -- 最近活跃时间戳（用于有效小时衰减）
  first_ts        INTEGER NOT NULL,
  last_ts         INTEGER NOT NULL,
  status          TEXT NOT NULL DEFAULT 'active', -- 'active' | 'dormant' | 'archived'
  created_at      INTEGER NOT NULL,
  updated_at      INTEGER NOT NULL
);

-- 2. 跨层事件指针表（连接原话 / 情景 / 竞争档 / 静态）
-- target_id 混存 mem.db (items/episodic_items) 与 transcript.db (tx_id)，
-- SQLite 不支持跨库外键级联。读取时须二次校验目标 status == 'active'，
-- 并在既有低频巡检清理任务中附带清理孤儿 event_links。
CREATE TABLE IF NOT EXISTS event_links (
  event_id    TEXT NOT NULL REFERENCES event_anchors(id) ON DELETE CASCADE,
  target_kind TEXT NOT NULL,                 -- 'item' | 'episodic' | 'transcript'
  target_id   TEXT NOT NULL,                 -- item.id / episodic.id / tx_id
  created_at  INTEGER NOT NULL,
  PRIMARY KEY (event_id, target_kind, target_id)
);

-- 3. 个人情景记忆层（不进热度/Digest/Dream）
CREATE TABLE IF NOT EXISTS episodic_items (
  id                    INTEGER PRIMARY KEY AUTOINCREMENT,
  owner_agent_id        TEXT NOT NULL,
  visibility            TEXT NOT NULL DEFAULT 'shared_read', -- 'shared_read' | 'private_only'（预留）
  workspace_key         TEXT NOT NULL DEFAULT '',
  event_id              TEXT REFERENCES event_anchors(id) ON DELETE SET NULL,
  title                 TEXT NOT NULL,
  body                  TEXT NOT NULL,
  cues_json             TEXT NOT NULL DEFAULT '[]',
  source_tx_refs_json   TEXT NOT NULL DEFAULT '[]', -- 落库字段（TEXT JSON 数组）；对外 API 映射为 sourceTxRefs: number[]
  emotion_source        TEXT NOT NULL DEFAULT 'none', -- 'none' | 'recorded' | 'inferred'
  emotion_snapshot_json TEXT,                -- 可选：当时的情绪标签与诱因
  status                TEXT NOT NULL DEFAULT 'active',
  version               INTEGER NOT NULL DEFAULT 1,
  draft_review_after    INTEGER NOT NULL DEFAULT 0,
  created_at            INTEGER NOT NULL,
  updated_at            INTEGER NOT NULL
);

-- 4. 个人情景向量表（独立主键，不污染静态层 items/vectors 判重）
CREATE TABLE IF NOT EXISTS episodic_vectors (
  episodic_id INTEGER PRIMARY KEY REFERENCES episodic_items(id) ON DELETE CASCADE,
  dim         INTEGER NOT NULL,
  vec         BLOB NOT NULL,
  text_hash   TEXT
);

CREATE INDEX IF NOT EXISTS idx_event_anchors_status_active ON event_anchors(status, last_active_at);
CREATE INDEX IF NOT EXISTS idx_event_links_target ON event_links(target_kind, target_id);
CREATE INDEX IF NOT EXISTS idx_episodic_items_owner_status ON episodic_items(owner_agent_id, status);

-- 5. 条目版本历史快照表（静态记忆合并 / 编辑 / 回滚前自动落盘完整原文，支持库内追溯与一键还原）
CREATE TABLE IF NOT EXISTS item_history (
  id               INTEGER PRIMARY KEY AUTOINCREMENT,
  item_id          INTEGER NOT NULL,
  version          INTEGER NOT NULL,
  action           TEXT NOT NULL,
  actor            TEXT NOT NULL DEFAULT '',
  reason           TEXT NOT NULL DEFAULT '',
  title            TEXT NOT NULL,
  summary          TEXT NOT NULL DEFAULT '',
  body             TEXT NOT NULL DEFAULT '',
  category         TEXT NOT NULL DEFAULT '',
  status           TEXT NOT NULL DEFAULT 'active',
  aliases          TEXT NOT NULL DEFAULT '[]',
  keywords         TEXT NOT NULL DEFAULT '[]',
  tier             TEXT NOT NULL DEFAULT 'dynamic',
  related_ids_json TEXT NOT NULL DEFAULT '[]',
  body_sha256      TEXT NOT NULL DEFAULT '',
  archived_at      INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_item_history_item ON item_history(item_id, archived_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_item_history_recent ON item_history(archived_at DESC, id DESC);
"#;

pub const HANDOVER_ID_FLOOR: i64 = 1_000_000;

pub fn open_sqlite(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let mut conn = Connection::open(path)?;
    conn.busy_timeout(Duration::from_millis(5000))?;
    conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")?;
    conn.execute_batch(SCHEMA)?;
    migrate_columns_transactional(&mut conn)?;
    Ok(conn)
}

fn table_cols(conn: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut stmt = conn.prepare(&format!("PRAGMA table_info({table})"))?;
    let cols = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(|r| r.ok())
        .collect();
    Ok(cols)
}

fn ensure_cols(conn: &Connection, table: &str, cols: &[(&str, &str)]) -> rusqlite::Result<()> {
    let existing = table_cols(conn, table)?;
    for (name, ty) in cols {
        if !existing.contains(*name) {
            conn.execute(&format!("ALTER TABLE {table} ADD COLUMN {name} {ty}"), [])?;
        }
    }
    Ok(())
}

/// Transactional, non-destructive additive migration for existing Node.js SQLite databases.
/// Rolls back cleanly on any failure without dropping or overwriting existing rows.
fn migrate_columns_transactional(conn: &mut Connection) -> rusqlite::Result<()> {
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    ensure_cols(&tx, "episodic_items", &[("version", "INTEGER NOT NULL DEFAULT 1"), ("draft_review_after", "INTEGER NOT NULL DEFAULT 0")])?;
    ensure_cols(
        &tx,
        "items",
        &[
            ("tag", "TEXT"),
            ("mtime", "TEXT"),
            ("aliases", "TEXT"),
            ("summary", "TEXT"),
            ("body", "TEXT"),
            ("keywords", "TEXT"),
            ("source", "TEXT"),
            ("summary_head", "TEXT"),
            ("verified_at", "INTEGER"),
            ("file_mtime", "INTEGER"),
            ("file_atime", "INTEGER"),
            ("file_path", "TEXT"),
            ("read_at", "INTEGER"),
            ("read_count", "INTEGER DEFAULT 0"),
            ("track", "TEXT NOT NULL DEFAULT 'agent'"),
            ("scope", "TEXT NOT NULL DEFAULT 'user-global'"),
            ("workspace_key", "TEXT"),
            ("agent_key", "TEXT NOT NULL DEFAULT ''"),
            ("domain", "TEXT NOT NULL DEFAULT 'memory'"),
            ("importance", "INTEGER NOT NULL DEFAULT 3"),
            ("tier", "TEXT NOT NULL DEFAULT 'dynamic'"),
            ("inject_kind", "TEXT NOT NULL DEFAULT 'none'"),
            ("origin", "TEXT"),
            ("section", "TEXT"),
            ("pinned", "INTEGER NOT NULL DEFAULT 0"),
            ("event_kind", "TEXT"),
            ("event_at", "INTEGER"),
            ("author_id", "TEXT"),
            ("author_name", "TEXT"),
            // ⚠️ 2026-12-13 加（老库兼容的关键一步）：
            //    线上 `mem.db` 的 `items` 表**没有** `source_space` 列 ——
            //    `CREATE TABLE IF NOT EXISTS` 对已存在的表是空操作，补不了列，
            //    所以必须在迁移里显式 `ALTER TABLE ADD COLUMN`。
            //    这里声明成 **可空、无默认值**：
            //      · 老行加完列后是 NULL ⇒ 读接口认为"没有来源标记"，
            //        连字段都不插（见 `pool::attach_space`），
            //        跟改动前返回的形状逐字一致，导出/检索不会误判成 VR；
            //      · 不给 DEFAULT 是为了不用 `DEFAULT ''` 那种"空字符串也算值"的假值，
            //        NULL 才是"没标记"，判据写 `IS NOT NULL` 不会有歧义；
            //      · ADD COLUMN 带可空列在 SQLite 上只改 schema、不重写表，
            //        大库（实测 2941 条）也是毫秒级，且整个迁移包在一个事务里，
            //        失败会整体回滚，不会留下半张表。
            ("source_space", "TEXT"),
        ],
    )?;
    ensure_cols(
        &tx,
        "maint_tasks",
        &[
            ("candidates", "TEXT"),
            ("total", "INTEGER NOT NULL DEFAULT 0"),
            ("dedupe_key", "TEXT"),
            ("lease_owner", "TEXT"),
            ("lease_token", "TEXT"),
            ("lease_until", "INTEGER"),
            ("attempts", "INTEGER NOT NULL DEFAULT 0"),
            ("result", "TEXT"),
            ("error", "TEXT"),
            ("finished_at", "INTEGER"),
            // ⚠️ 2026-12-06 补（复审发现，缺陷 D9）：旧 Node 会写 `started_at` 并在
            //    `getTask` 里上报；Rust 侧不写 ⇒ 任务列表里这个字段永远是 undefined。
            ("started_at", "INTEGER"),
        ],
    )?;
    // ⚠️ 2026-12-06 加（复审发现，阻断 A3 + 缺陷「回退不兼容」）：
    //    旧库的 `agent_notices` 有 `from_agent` / `text` 两列（`text` 是 NOT NULL），
    //    Rust 建表时缺了它们。对**已经存在**的旧库，`CREATE TABLE IF NOT EXISTS` 不会补列，
    //    所以必须显式 ALTER。
    //    `text` 在 ALTER 里只能给默认值 ''（旧表上没法加 NOT NULL 无默认的列），
    //    这对读旧数据无影响；新写入自己会给真正的正文。
    ensure_cols(
        &tx,
        "agent_notices",
        &[
            ("from_agent", "TEXT"),
            ("text", "TEXT NOT NULL DEFAULT ''"),
            ("kind", "TEXT NOT NULL DEFAULT 'permanent-layer'"),
            ("task_id", "TEXT"),
            ("delivered_at", "INTEGER"),
            ("acked_at", "INTEGER"),
        ],
    )?;
    ensure_cols(
        &tx,
        "maint_notify",
        &[
            ("kind", "TEXT NOT NULL DEFAULT ''"),
            ("delivered_at", "INTEGER"),
            ("attempts", "INTEGER NOT NULL DEFAULT 0"),
            ("last_attempt_at", "INTEGER"),
            ("next_attempt_at", "INTEGER"),
            ("last_error", "TEXT"),
            ("lease_owner", "TEXT"),
            ("notify_token", "TEXT"),
            ("lease_until", "INTEGER"),
            ("paused", "INTEGER NOT NULL DEFAULT 0"),
        ],
    )?;
    ensure_cols(
        &tx,
        "revive_window",
        &[
            ("task_id", "TEXT"),
            ("verdict", "TEXT"),
            ("reason", "TEXT"),
            ("reviewer", "TEXT"),
            ("refreshed_at", "INTEGER"),
        ],
    )?;
    ensure_cols(
        &tx,
        "dream_pending",
        &[
            ("task_id", "TEXT"),
            ("version_at", "INTEGER NOT NULL DEFAULT 1"),
            ("reason", "TEXT"),
            ("reviewer", "TEXT"),
            ("refreshed_at", "INTEGER"),
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// Ensure handover.db AUTOINCREMENT starts at >= 1,000,000 even on a brand-new empty DB.
pub fn ensure_handover_id_floor(hdb: &Connection, floor: i64) -> i64 {
    let existing: Option<i64> = hdb
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'items'",
            [],
            |r| r.get(0),
        )
        .ok();
    match existing {
        None => {
            let _ = hdb.execute(
                "INSERT INTO sqlite_sequence (name, seq) VALUES ('items', ?)",
                params![floor],
            );
            floor
        }
        Some(seq) if seq < floor => {
            let _ = hdb.execute(
                "UPDATE sqlite_sequence SET seq = ? WHERE name = 'items'",
                params![floor],
            );
            floor
        }
        Some(seq) => seq,
    }
}

#[derive(Debug, Clone)]
pub struct MemoryPaths {
    pub memory_dir: PathBuf,
    pub data_root: PathBuf,
}

impl MemoryPaths {
    pub fn new(memory_dir: PathBuf, data_root: PathBuf) -> Self {
        let _ = fs::create_dir_all(&memory_dir);
        Self {
            memory_dir,
            data_root,
        }
    }

    pub fn main_db(&self) -> PathBuf {
        self.memory_dir.join("mem.db")
    }

    pub fn handover_db(&self) -> PathBuf {
        self.memory_dir.join("handover.db")
    }

    pub fn user_db(&self) -> PathBuf {
        self.memory_dir.join("user.db")
    }

    pub fn agents_dir(&self) -> PathBuf {
        self.memory_dir.join("agents")
    }

    pub fn agent_db(&self, agent_id: &str) -> PathBuf {
        self.agents_dir().join(format!("{agent_id}.db"))
    }

    pub fn emotion_dir(&self) -> PathBuf {
        self.memory_dir.join("emotion")
    }

    pub fn emotion_db(&self, agent_id: &str) -> PathBuf {
        self.emotion_dir().join(format!("{agent_id}.db"))
    }

    pub fn transcript_db(&self) -> PathBuf {
        self.memory_dir.join("transcript.db")
    }

    pub fn snapshots_dir(&self) -> PathBuf {
        self.data_root.join("db-snapshots")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_root.join("日志")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn empty_handover_db_starts_at_one_million_floor() {
        let tmp = TempDir::new().unwrap();
        let hpath = tmp.path().join("handover.db");
        let conn = open_sqlite(&hpath).unwrap();
        let seq = ensure_handover_id_floor(&conn, HANDOVER_ID_FLOOR);
        assert_eq!(seq, HANDOVER_ID_FLOOR);
        conn.execute(
            "INSERT INTO items (rel, title, category, domain, indexed_at) VALUES ('h1', 't1', '交接\\ws', 'handover', 1)",
            [],
        )
        .unwrap();
        let id = conn.last_insert_rowid();
        assert!(id > HANDOVER_ID_FLOOR, "first handover id must exceed 1_000_000, got {id}");
    }
}
