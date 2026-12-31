//! 持久化。SQLite 管需要事务更新的记录，文件资源单独放目录。
//!
//! 顺序约定：**先写完资源，再提交可查询的索引记录**。
//! 这样读到的索引一定指向已落盘的文件，不会出现索引在、文件还没写完的中间态。

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection, OptionalExtension};

use crate::protocol::{
    AssetKind, AssetMeta, CharacterState, MotionIndexEntry, Posture, Reply, ReplyState,
    SceneSnapshot,
};

/// 持久化层错误。上层负责翻成 [`crate::protocol::ErrorPayload`]。
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("数据库错误：{0}")]
    Db(#[from] rusqlite::Error),
    #[error("文件错误：{0}")]
    Io(#[from] std::io::Error),
    #[error("资源 {0} 不存在")]
    AssetNotFound(String),
    /// 同一事件 ID 被复用了不同内容。调用方的 bug，要和数据库故障分开报。
    #[error("事件 {event_id} 复用了同一 ID 但内容不同（旧 {old}，新 {new}）")]
    EventIdConflict {
        event_id: String,
        old: String,
        new: String,
    },
    #[error("取景回执无效：{0}")]
    InvalidFrame(String),
    #[error("数据损坏：{0}")]
    Corrupt(String),
}

pub type Result<T> = std::result::Result<T, StoreError>;

/// 一批事件里的一条，含它需要的持久化结果。
pub struct EventInput {
    pub event_id: String,
    pub fingerprint: String,
    /// 位置事件要落的最新快照。非位置事件为 `None`。
    pub snapshot: Option<SceneSnapshot>,
    /// 这条事件产生的宿主历史：(角色, 序号, 正文 JSON)。
    ///
    /// 为什么必须塞进同一个事务：历史写失败时若去重记录已提交，
    /// 客户端重试会被当重复跳过，那条历史永久缺失。
    pub history: Vec<(String, u64, String)>,
    pub frame: Option<FrameReceipt>,
}

#[derive(Debug)]
pub struct FrameReceipt {
    pub request_id: String,
    pub command_id: String,
    pub asset_id: String,
    pub mime_type: String,
}

/// 一批事件的处理结果。
#[derive(Debug, Default)]
pub struct BatchOutcome {
    pub applied: Vec<String>,
    pub duplicates: Vec<String>,
    pub captured_frames: Vec<(String, String, String)>, // (角色, commandId, requestId)
}

/// 一个写请求要落库的全套东西。**必须一个事务写完。**
///
/// 以前是「入内存 → 分别落库，失败只打日志」，回执没写成、
/// 指令没写全也会回 200，客户端不再重试，活就丢了。
pub struct WriteCommit<'a> {
    pub scene_run_id: &'a str,
    pub caller: &'a str,
    pub request_id: &'a str,
    pub fingerprint: &'a str,
    pub response_json: &'a str,
    /// 要新建的指令：(指令 ID, replyId, bodyJson)，ID 已由计数器分配。
    pub commands: &'a [(String, Option<String>, String)],
    /// 要新建的发言。
    pub replies: &'a [crate::protocol::Reply],
    /// 要写进画板的内容：`(summary, svg, image)`。
    ///
    /// ⚠️ 2026-12-14 加（块 4 前置）：画板必须**跟回执在同一个事务里**落库。
    ///    分成两次写的话，中间失败会出现"回执说画上了、板上其实没画"，
    ///    而调用方因为拿到 200 不会再重试 —— 那一笔就永久丢了。
    pub board: Option<BoardCommit>,
}

/// 画板落库内容（2026-12-19 加 revision/asset_id：Unity 贴图恢复与防旧图用）。
#[derive(Debug, Clone, Default)]
pub struct BoardCommit {
    pub summary: String,
    pub svg: String,
    pub image_data: Option<String>,
    pub image_mime: Option<String>,
    /// 画板版本号，单调递增。
    pub revision: u64,
    /// 渲染出的 PNG 贴图 image 资源 ID；渲染失败时沿用 Previous。
    pub asset_id: Option<String>,
}
/// 把任意外来字符串清洗成合法文件名。
///
/// 只保留 ASCII 字母、数字、`-`、`_`。**连 `.` 也一起换掉**：
/// 留着它就可能拼出 `..`，虽然配上 `_` 之后已经越不出去了，
/// 但「文件名里出现 `..`」本身就是个容易吓人的东西，干脆不留。
pub fn safe_file_name(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        // 全被清掉了：给个确定的名字，不要空文件名。
        return "_".to_string();
    }
    trimmed.to_string()
}

#[cfg(test)]
mod safe_name_tests {
    use super::safe_file_name;

    #[test]
    fn traversal_is_neutralized() {
        // 这正是审计实测能写出数据目录的那条。
        for raw in [
            "../../../../escape_deep.bin",
            "..\\..\\win.bin",
            "/etc/passwd",
            "C:\\Windows\\system32\\x",
        ] {
            let safe = safe_file_name(raw);
            assert!(!safe.contains('/'), "{raw} → {safe} 仍含斜杠");
            assert!(!safe.contains('\\'), "{raw} → {safe} 仍含反斜杠");
            assert!(!safe.contains(".."), "{raw} → {safe} 仍含 ..");
            assert!(!safe.is_empty());
        }
    }

    #[test]
    fn colons_are_replaced() {
        // Windows 文件名不能有冒号：`fish::r1::speech-chunk-0` 会写失败。
        assert_eq!(
            safe_file_name("fish::r1::speech-chunk-0"),
            "fish__r1__speech-chunk-0"
        );
    }

    #[test]
    fn normal_names_pass_through() {
        assert_eq!(safe_file_name("rec-20261126_01"), "rec-20261126_01");
    }

    #[test]
    fn asset_path_avoids_sanitized_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let store = super::Store::open(dir.path()).unwrap();
        let a = store.asset_path("a:b", crate::protocol::AssetKind::Audio);
        let b = store.asset_path("a/b", crate::protocol::AssetKind::Audio);
        let c = store.asset_path("clip.wav", crate::protocol::AssetKind::Audio);
        let d = store.asset_path("clip_wav", crate::protocol::AssetKind::Audio);
        assert_ne!(a, b);
        assert_ne!(c, d);
        assert_eq!(
            store.asset_path("rec-20261126_01", crate::protocol::AssetKind::Audio),
            dir.path().join("assets").join("audio").join("rec-20261126_01")
        );
    }

    #[test]
    fn extension_dots_become_underscores() {
        // `.` 不留：文件名里出现 `..` 就算越不出去也够吓人。
        assert_eq!(safe_file_name("clip.wav"), "clip_wav");
    }

    #[test]
    fn empty_becomes_placeholder() {
        assert_eq!(safe_file_name(""), "_");
        assert_eq!(safe_file_name("..."), "_");
    }
}

/// 库文件名。
///
/// ⚠️ 改造点：从 `pc-console.db` 改成 `garden.db`。
/// 换名字的理由不是美观——`pc-console.db` 是那个独立工程的库，
/// 而 `GARDEN_DATA_DIR` 是这个扩展的数据根。名字对不上会让
/// 「这份数据到底属于谁、能不能删」变成每次都要查的事。
/// 用户的 `data/` 是首次启动自动建的，本来就没有旧库要迁。
pub const DB_FILE: &str = "garden.db";

/// 一个打开的库。
pub struct Store {
    conn: Connection,
    data_dir: PathBuf,
}

impl Store {
    /// 打开或新建。`data_dir` 下会建 `assets/` 与 [`DB_FILE`]（`garden.db`）。
    pub fn open(data_dir: impl AsRef<Path>) -> Result<Self> {
        let data_dir = data_dir.as_ref().to_path_buf();
        std::fs::create_dir_all(data_dir.join("assets"))?;
        let conn = Connection::open(data_dir.join(DB_FILE))?;
        // WAL：读写不互相阻塞，崩溃后能恢复。
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        let mut store = Self { conn, data_dir };
        store.migrate()?;
        Ok(store)
    }

    /// 建表与升级。幂等，可重复调用。
    ///
    /// 用 `PRAGMA user_version` 记版本，每步迁移在**事务里**跑完才提交。
    /// 为什么不能只靠 `CREATE TABLE IF NOT EXISTS`：
    /// 它只在表不存在时建表，表已经在（旧版本的）库里主键不会变。
    /// 旧库用 `command_id` 单列主键，新代码写 `ON CONFLICT(scene_run_id, command_id)`
    /// 就找不到对应的唯一约束，直接报错 500。必须显式升级。
    fn migrate(&mut self) -> Result<()> {
        let version: i64 = self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?;

        if version < 1 {
            self.migrate_v1()?;
        }
        if version < 2 {
            self.migrate_v2_command_pk()?;
        }
        if version < 3 {
            self.migrate_v3_card_table()?;
        }
        if version < 4 {
            self.migrate_v4_board_revision()?;
        }
        if version < 5 {
            self.migrate_v5_reply_targets()?;
        }
        if version < 6 {
            self.migrate_v6_random_wake()?;
        }
        Ok(())
    }

    /// 第六版（`seq=2168` 第 1 项）：持久化随机唤醒状态（按 `scene_run_id` 存储 `next_due_ms` 与 `recent_wakes_ms`）。
    fn migrate_v6_random_wake(&mut self) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS random_wake_state (
                scene_run_id TEXT PRIMARY KEY,
                state_json   TEXT NOT NULL,
                updated_at   TEXT NOT NULL
            );
            PRAGMA user_version = 6;
            "#,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 第五版（2026-12-23 审查 M2）：reply 表加 `targets_json` 列（结构化多目标）。
    /// 旧库没有这列；已有行回填 '[]'（旧数据只有 `to_id` 字符串，由读取侧兼容）。
    fn migrate_v5_reply_targets(&mut self) -> Result<()> {
        let has_col = |conn: &rusqlite::Connection, name: &str| -> Result<bool> {
            let mut stmt = conn.prepare("PRAGMA table_info(reply)")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let col: String = row.get(1)?;
                if col == name {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let tx = self.conn.transaction()?;
        if !has_col(&tx, "targets_json")? {
            tx.execute("ALTER TABLE reply ADD COLUMN targets_json TEXT NOT NULL DEFAULT '[]'", [])?;
        }
        tx.execute_batch("PRAGMA user_version = 5;")?;
        tx.commit()?;
        Ok(())
    }

    /// 第四版：画板表加 `revision` 与 `asset_id` 列（2026-12-19，Unity SVG 贴图接入）。
    /// 旧库的 board 表没有这两列；已有行回填 revision=0、asset_id=NULL。
    /// 2026-12-19 复审修复：逐列检查是否已存在，重复/半成品迁移不再因「duplicate column」失败。
    fn migrate_v4_board_revision(&mut self) -> Result<()> {
        let has_col = |conn: &rusqlite::Connection, name: &str| -> Result<bool> {
            let mut stmt = conn.prepare("PRAGMA table_info(board)")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                let col: String = row.get(1)?;
                if col == name {
                    return Ok(true);
                }
            }
            Ok(false)
        };
        let tx = self.conn.transaction()?;
        if !has_col(&tx, "revision")? {
            tx.execute("ALTER TABLE board ADD COLUMN revision INTEGER NOT NULL DEFAULT 0", [])?;
        }
        if !has_col(&tx, "asset_id")? {
            tx.execute("ALTER TABLE board ADD COLUMN asset_id TEXT", [])?;
        }
        tx.execute_batch("PRAGMA user_version = 4;")?;
        tx.commit()?;
        Ok(())
    }

    /// 第一版：全部基础表。旧库（user_version = 0 且已有表）也走这里，
    /// 因为 `IF NOT EXISTS` 对已存在的表是空操作。
    fn migrate_v1(&mut self) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS scene_snapshot (
                scene_run_id TEXT PRIMARY KEY,
                scene_seq    INTEGER NOT NULL,
                player_json  TEXT NOT NULL,
                chars_json   TEXT NOT NULL,
                updated_at   TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS reply (
                reply_id      TEXT PRIMARY KEY,
                character_id  TEXT NOT NULL,
                text          TEXT NOT NULL,
                voice_id      TEXT,
                to_id         TEXT,
                targets_json  TEXT NOT NULL DEFAULT '[]',
                state         TEXT NOT NULL,
                chunks_json   TEXT NOT NULL DEFAULT '[]',
                ord           INTEGER NOT NULL,
                created_at    TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS idx_reply_state ON reply(state, ord);

            CREATE TABLE IF NOT EXISTS asset (
                asset_id     TEXT PRIMARY KEY,
                kind         TEXT NOT NULL,
                bytes        INTEGER NOT NULL,
                scene_run_id TEXT NOT NULL,
                allowed_json TEXT NOT NULL DEFAULT '[]',
                created_at   TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS motion_index (
                motion_asset_id  TEXT PRIMARY KEY,
                prompt           TEXT NOT NULL,
                tags_json        TEXT NOT NULL DEFAULT '[]',
                posture          TEXT NOT NULL,
                source_skeleton  TEXT NOT NULL,
                duration_ms      INTEGER NOT NULL,
                model_config     TEXT,
                created_at       TEXT NOT NULL
            );

            -- 事件去重：收到过的 (sceneRunId, eventId) 只处理一次。
            --
            -- ⚠️ 去重窗口是**全库数量窗口**，不是每场景窗口。
            -- `Store::prune` 对这张表用 `ORDER BY rowid DESC LIMIT keep_events`
            -- 一刀切，不看 scene_run_id。所以：
            --   · 一个场景刷了大量事件，会把**别的**场景的旧去重记录挤出去；
            --   · 被挤出去之后，那条老事件若再被重发，会被当成**新事件重新处理**
            --     一次——不是幂等，副作用会再执行一遍。
            -- 什么时候可能重新处理：跨越了 `keep_events` 条事件（默认下限 64，
            -- 实际值见 `Limits`）之后，同一 (scene, eventId) 再出现就算新的。
            -- 现有取舍是「刚发生过的重发才需要去重，隔几万条的重发本来就是两件事」，
            -- 所以没改成按场景分组；但调用方不能假定去重是永久或按场景隔离的。
            CREATE TABLE IF NOT EXISTS seen_event (
                scene_run_id TEXT NOT NULL,
                event_id     TEXT NOT NULL,
                fingerprint  TEXT NOT NULL,
                at           TEXT NOT NULL,
                PRIMARY KEY (scene_run_id, event_id)
            );

            CREATE TABLE IF NOT EXISTS request_receipt (
                scene_run_id  TEXT NOT NULL,
                caller        TEXT NOT NULL,
                request_id    TEXT NOT NULL,
                fingerprint   TEXT NOT NULL,
                response_json TEXT NOT NULL,
                at            TEXT NOT NULL,
                PRIMARY KEY (scene_run_id, caller, request_id)
            );

            -- 角色可感知的历史。ACK 只推进游标，不删这里。
            CREATE TABLE IF NOT EXISTS host_history (
                scene_run_id TEXT NOT NULL,
                character_id TEXT NOT NULL,
                seq          INTEGER NOT NULL,
                event_id     TEXT NOT NULL,
                body_json    TEXT NOT NULL,
                time         TEXT NOT NULL,
                PRIMARY KEY (scene_run_id, character_id, seq)
            );

            -- 宿主回执游标，与历史分离。
            CREATE TABLE IF NOT EXISTS host_cursor (
                scene_run_id TEXT NOT NULL,
                character_id TEXT NOT NULL,
                acked_seq    INTEGER NOT NULL,
                updated_at   TEXT NOT NULL,
                PRIMARY KEY (scene_run_id, character_id)
            );

            -- 实例级计数器：指令序号等，重启后不复用。
            CREATE TABLE IF NOT EXISTS scene_counter (
                scene_run_id TEXT NOT NULL,
                name         TEXT NOT NULL,
                value        INTEGER NOT NULL,
                PRIMARY KEY (scene_run_id, name)
            );

            -- 座位占用。到达前被别人占了要回 seat_occupied。
            CREATE TABLE IF NOT EXISTS seat (
                scene_run_id TEXT NOT NULL,
                seat_id      TEXT NOT NULL,
                occupied_by  TEXT,
                PRIMARY KEY (scene_run_id, seat_id)
            );

            -- 角色离场/关机时保存的姿态，下次入场时恢复。
            CREATE TABLE IF NOT EXISTS restore_state (
                scene_run_id TEXT NOT NULL,
                character_id TEXT NOT NULL,
                state_json   TEXT NOT NULL,
                saved_at     TEXT NOT NULL,
                PRIMARY KEY (scene_run_id, character_id)
            );

            -- 画板内容（块 4 前置）。
            --
            -- ⚠️ 为什么落库而不是只放内存：画板是**跨会话的共享状态** ——
            --    老板关掉控制台再打开，画上的东西应该还在（蓝图里"画板已恢复上次内容"
            --    说的是同一个语义）。只存内存的话，进程一重启板子就白了，
            --    AI 会以为"从来没画过"，那是错的。
            --
            -- ⚠️ 按 scene_run_id 分：不同花园实例各有各的板子。
            -- ⚠️ image_* 三列可空：可能只有 svg（没渲染器 / 还没渲染完）。
            CREATE TABLE IF NOT EXISTS board (
                scene_run_id TEXT NOT NULL PRIMARY KEY,
                svg          TEXT NOT NULL DEFAULT '',
                summary      TEXT NOT NULL DEFAULT '',
                image_data   TEXT,
                image_mime   TEXT,
                updated_at   TEXT NOT NULL
            );

            -- command 表的建表走 v2：旧库这张表主键不对，
            -- 要显式迁移而不是靠 IF NOT EXISTS。
            CREATE TABLE IF NOT EXISTS command (
                scene_run_id TEXT NOT NULL,
                command_id   TEXT NOT NULL,
                reply_id     TEXT,
                body_json    TEXT NOT NULL,
                status       TEXT NOT NULL,
                created_at   TEXT NOT NULL,
                PRIMARY KEY (scene_run_id, command_id)
            );
            CREATE INDEX IF NOT EXISTS idx_command_scene ON command(scene_run_id, status);

            PRAGMA user_version = 1;
            "#,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 第二版：`command` 表主键从 `command_id` 改成 `(scene_run_id, command_id)`。
    ///
    /// 为什么必须数据迁移而不是重建表：指令是断线重连的依据，
    /// 已经下发还没回报的指令不能丢，否则 Unity 那边永远等不到。
    ///
    /// SQLite 不能 `ALTER TABLE ... DROP CONSTRAINT`，标准做法是
    /// 建新表 → 拷数据 → 删旧表 → 改名 → 重建索引，全程一个事务。
    fn migrate_v2_command_pk(&mut self) -> Result<()> {
        // 先看 command 表是不是已经是新结构（新库走完 v1 就已经是对的了）。
        let already_new = self.command_table_has_composite_pk()?;
        if already_new {
            let tx = self.conn.transaction()?;
            tx.execute(
                r#"CREATE TABLE IF NOT EXISTS command (
                    scene_run_id TEXT NOT NULL,
                    command_id   TEXT NOT NULL,
                    reply_id     TEXT,
                    body_json    TEXT NOT NULL,
                    status       TEXT NOT NULL,
                    created_at   TEXT NOT NULL,
                    PRIMARY KEY (scene_run_id, command_id)
                )"#,
                [],
            )?;
            tx.execute_batch(
                r#"
                CREATE INDEX IF NOT EXISTS idx_command_scene ON command(scene_run_id, status);
                PRAGMA user_version = 2;
                "#,
            )?;
            tx.commit()?;
            return Ok(());
        }

        let tx = self.conn.transaction()?;
        tx.execute_batch(
            r#"
            CREATE TABLE command_v2 (
                scene_run_id TEXT NOT NULL,
                command_id   TEXT NOT NULL,
                reply_id     TEXT,
                body_json    TEXT NOT NULL,
                status       TEXT NOT NULL,
                created_at   TEXT NOT NULL,
                PRIMARY KEY (scene_run_id, command_id)
            );

            -- 旧表的数据原样搬过来。旧表 scene_run_id 本来就有，
            -- 只是没进主键；同一 command_id 若在旧表被别的场景覆盖过，
            -- 那是旧版本的数据丢失，新表只能按现存的那一行搬。
            INSERT INTO command_v2 (scene_run_id, command_id, reply_id, body_json, status, created_at)
                SELECT scene_run_id, command_id, reply_id, body_json, status, created_at
                FROM command
                WHERE scene_run_id IS NOT NULL;

            DROP TABLE command;
            ALTER TABLE command_v2 RENAME TO command;
            CREATE INDEX IF NOT EXISTS idx_command_scene ON command(scene_run_id, status);
            PRAGMA user_version = 2;
            "#,
        )?;
        tx.commit()?;
        Ok(())
    }

    /// 第三版：斗地主牌桌（阶段 B，2026-12-14 加）。
    ///
    /// # 为什么牌桌要落库
    ///
    /// 任务书要求「斗地主牌局落盘 `garden.db`」，而且语义上必须是**跨进程重启**的：
    /// 打一半关控制台、明天接着打，牌不能重发。只放内存的话重启就回 `Waiting`，
    /// 而 AI 那边的手牌记忆还在 —— 于是它按旧手牌出牌，被裁判拒，双方都懵。
    ///
    /// # 为什么整局存成一个 JSON 列而不是拆成表
    ///
    /// 牌局是一个**强一致的整体**：手牌、桌面、轮次、倍数之间任何一处错位都直接毁掉
    /// 这一局。拆成 `card_hand` / `card_play` / `card_turn` 三张表之后，"写到一半
    /// 失败"会留下一个自相矛盾的残局（比如手牌已扣、桌面没写）。存一整列就永远
    /// 只有一个状态，不存在中间态。
    ///
    /// 读的代价是每次都要反序列化整局——但一局就 3 个人 54 张牌，JSON 几十 KB，
    /// 而读牌桌是低频操作（每轮一次）。用正确性换这点开销是值得的。
    ///
    /// ⚠️ `state_json` 的形状由 `cards::CardTable::to_json` 定，版本号在里面
    ///    （`version: 1`）。将来结构变了要升那个版本号并写迁移，不能靠"多几个字段
    ///    就当没看见"——`from_json` 会明确拒绝不认识的版本。
    fn migrate_v3_card_table(&mut self) -> Result<()> {
        let tx = self.conn.transaction()?;
        tx.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS card_table (
                scene_run_id  TEXT PRIMARY KEY,
                state_json    TEXT NOT NULL,
                phase         TEXT NOT NULL,
                round_no      INTEGER NOT NULL,
                updated_at    TEXT NOT NULL
            );
            PRAGMA user_version = 3;
            "#,
        )?;
        tx.commit()?;
        Ok(())
    }
    ///
    /// 用 `PRAGMA index_list` + `index_info` 读，不依赖具体表结构文字。
    fn command_table_has_composite_pk(&self) -> Result<bool> {
        // 表不存在：还没建过，交给 v1。
        let exists: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name='command'",
            [],
            |r| r.get(0),
        )?;
        if exists == 0 {
            return Ok(false);
        }

        // 主键列的集合。SQLite 里主键由 autoindex 承载（origin='pk'）。
        let mut stmt = self.conn.prepare("PRAGMA index_list(command)")?;
        let indexes: Vec<(String, String)> = stmt
            .query_map([], |r| {
                let name: String = r.get(1)?;
                let origin: String = r.get(3)?;
                Ok((name, origin))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;

        for (name, origin) in indexes {
            if origin != "pk" {
                continue;
            }
            let mut info = self.conn.prepare(&format!(
                "PRAGMA index_info('{}')",
                name.replace('\'', "''")
            ))?;
            let cols: Vec<String> = info
                .query_map([], |r| r.get::<_, String>(2))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            if cols.len() == 2 && cols.iter().any(|c| c == "scene_run_id") {
                return Ok(true);
            }
        }
        Ok(false)
    }

    // -- 现场状态副本 ------------------------------------------------------

    /// 覆盖保存某个实例的最新快照。
    pub fn save_snapshot(&self, scene_run_id: &str, snap: &SceneSnapshot) -> Result<()> {
        let player = serde_json::to_string(&snap.player)
            .map_err(|e| StoreError::Corrupt(format!("player 序列化失败：{e}")))?;
        let chars = serde_json::to_string(&snap.characters)
            .map_err(|e| StoreError::Corrupt(format!("characters 序列化失败：{e}")))?;
        self.conn.execute(
            r#"INSERT INTO scene_snapshot (scene_run_id, scene_seq, player_json, chars_json, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5)
               ON CONFLICT(scene_run_id) DO UPDATE SET
                 scene_seq=excluded.scene_seq,
                 player_json=excluded.player_json,
                 chars_json=excluded.chars_json,
                 updated_at=excluded.updated_at"#,
            params![scene_run_id, snap.scene_seq as i64, player, chars, crate::protocol::now_rfc3339()],
        )?;
        Ok(())
    }

    /// 读回快照。没有就返回 None（首轮进场）。
    pub fn load_snapshot(&self, scene_run_id: &str) -> Result<Option<SceneSnapshot>> {
        let row = self
            .conn
            .query_row(
                "SELECT scene_seq, player_json, chars_json FROM scene_snapshot WHERE scene_run_id = ?1",
                params![scene_run_id],
                |r| {
                    let seq: i64 = r.get(0)?;
                    let player: String = r.get(1)?;
                    let chars: String = r.get(2)?;
                    Ok((seq, player, chars))
                },
            )
            .optional()?;
        let Some((seq, player, chars)) = row else {
            return Ok(None);
        };
        Ok(Some(SceneSnapshot {
            scene_seq: seq as u64,
            player: serde_json::from_str(&player)
                .map_err(|e| StoreError::Corrupt(format!("player 反序列化失败：{e}")))?,
            characters: serde_json::from_str(&chars)
                .map_err(|e| StoreError::Corrupt(format!("characters 反序列化失败：{e}")))?,
        }))
    }

    // -- 随机唤醒持久化（seq=2168 第 1 项）---------------------------------

    /// 保存某个场景实例的随机唤醒状态（幂等 upsert）。
    pub fn save_random_wake_state(
        &self,
        scene_run_id: &str,
        state: &crate::random_wake::RandomWakeState,
    ) -> Result<()> {
        let json = serde_json::to_string(state)
            .map_err(|e| StoreError::Corrupt(format!("random_wake_state 序列化失败：{e}")))?;
        self.conn.execute(
            r#"INSERT INTO random_wake_state (scene_run_id, state_json, updated_at)
               VALUES (?1, ?2, ?3)
               ON CONFLICT(scene_run_id) DO UPDATE SET
                 state_json=excluded.state_json,
                 updated_at=excluded.updated_at"#,
            params![scene_run_id, json, crate::protocol::now_rfc3339()],
        )?;
        Ok(())
    }

    /// 按 `scene_run_id` 读回随机唤醒状态。没有就返回 `Ok(None)`。
    pub fn load_random_wake_state(
        &self,
        scene_run_id: &str,
    ) -> Result<Option<crate::random_wake::RandomWakeState>> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT state_json FROM random_wake_state WHERE scene_run_id = ?1",
                params![scene_run_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(s) = raw else {
            return Ok(None);
        };
        let state = serde_json::from_str(&s)
            .map_err(|e| StoreError::Corrupt(format!("random_wake_state 反序列化失败：{e}")))?;
        Ok(Some(state))
    }

    // -- 事件去重 ----------------------------------------------------------

    /// 把**整批事件**的去重记录与持久化结果放进一个事务提交。
    ///
    /// 为什么整批而不是一条一个事务：
    /// 批内若后项与已有内容冲突，前项的副作用不能留一半。
    /// 以前一条一事务，前项已提交、后项报冲突就 `return`，
    /// 前项的处理队列被直接丢掉——seen_event 已落盘，
    /// 客户端单独重试前项只会得到「重复」，**副作用永久丢失**。
    ///
    /// 现在任一条冲突整批回滚，客户端重试整批或重试那一条都能补上。
    pub fn commit_events(
        &mut self,
        scene_run_id: &str,
        events: &[EventInput],
    ) -> Result<BatchOutcome> {
        let tx = self.conn.transaction()?;
        let mut out = BatchOutcome::default();

        for ev in events {
            let inserted = tx.execute(
                "INSERT OR IGNORE INTO seen_event (scene_run_id, event_id, fingerprint, at) VALUES (?1, ?2, ?3, ?4)",
                params![scene_run_id, ev.event_id, ev.fingerprint, crate::protocol::now_rfc3339()],
            )?;

            if inserted == 0 {
                let prev: Option<String> = tx
                    .query_row(
                        "SELECT fingerprint FROM seen_event WHERE scene_run_id = ?1 AND event_id = ?2",
                        params![scene_run_id, ev.event_id],
                        |r| r.get(0),
                    )
                    .optional()?;
                match prev {
                    Some(p) if p == ev.fingerprint => {
                        out.duplicates.push(ev.event_id.clone());
                        continue;
                    }
                    Some(p) => {
                        // 整批回滚：前项副作用不能留。
                        return Err(StoreError::EventIdConflict {
                            event_id: ev.event_id.clone(),
                            old: p,
                            new: ev.fingerprint.clone(),
                        });
                    }
                    None => {
                        return Err(StoreError::Corrupt(format!(
                            "事件 {} 插入后查不到",
                            ev.event_id
                        )));
                    }
                }
            }

            if let Some(snap) = &ev.snapshot {
                let player = serde_json::to_string(&snap.player)
                    .map_err(|e| StoreError::Corrupt(format!("player 序列化失败：{e}")))?;
                let chars = serde_json::to_string(&snap.characters)
                    .map_err(|e| StoreError::Corrupt(format!("characters 序列化失败：{e}")))?;
                tx.execute(
                    r#"INSERT INTO scene_snapshot (scene_run_id, scene_seq, player_json, chars_json, updated_at)
                       VALUES (?1, ?2, ?3, ?4, ?5)
                       ON CONFLICT(scene_run_id) DO UPDATE SET
                         scene_seq=excluded.scene_seq,
                         player_json=excluded.player_json,
                         chars_json=excluded.chars_json,
                         updated_at=excluded.updated_at"#,
                    params![
                        scene_run_id,
                        snap.scene_seq as i64,
                        player,
                        chars,
                        crate::protocol::now_rfc3339()
                    ],
                )?;
            }

            // 这条事件产生的宿主历史，与去重记录、快照同事务。
            for (character_id, seq, body_json) in &ev.history {
                tx.execute(
                    r#"INSERT INTO host_history
                         (scene_run_id, character_id, seq, event_id, body_json, time)
                       VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                       ON CONFLICT(scene_run_id, character_id, seq) DO NOTHING"#,
                    params![
                        scene_run_id,
                        character_id,
                        *seq as i64,
                        ev.event_id,
                        body_json,
                        crate::protocol::now_rfc3339()
                    ],
                )?;
            }

            if let Some(frame) = &ev.frame {
                if let Some(character_id) = Self::complete_frame(&tx, scene_run_id, frame)? {
                    out.captured_frames.push((
                        character_id,
                        frame.command_id.clone(),
                        frame.request_id.clone(),
                    ));
                }
            }
            out.applied.push(ev.event_id.clone());
        }

        tx.commit()?;
        Ok(out)
    }

    fn complete_frame(
        tx: &rusqlite::Transaction<'_>,
        scene_run_id: &str,
        frame: &FrameReceipt,
    ) -> Result<Option<String>> {
        let command: Option<(String, String)> = tx.query_row(
            r#"SELECT json_extract(body_json, '$.body.characterId'), status
               FROM command WHERE scene_run_id = ?1 AND command_id = ?2
                 AND json_extract(body_json, '$.body.kind') = 'capture_frame'
                 AND json_extract(body_json, '$.body.requestId') = ?3"#,
            params![scene_run_id, frame.command_id, frame.request_id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).optional()?;
        let Some((character_id, status)) = command else {
            return Err(StoreError::InvalidFrame("找不到对应的取景指令".into()));
        };
        if !matches!(status.as_str(), "pending" | "accepted" | "started") {
            return Ok(None);
        }
        if !matches!(frame.mime_type.as_str(), "image/jpeg" | "image/png") {
            return Err(StoreError::InvalidFrame("不支持的图片类型".into()));
        }
        let asset_exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM asset WHERE asset_id = ?1 AND scene_run_id = ?2 AND kind = 'image' AND bytes > 0)",
            params![frame.asset_id, scene_run_id],
            |row| row.get(0),
        )?;
        if !asset_exists {
            return Err(StoreError::InvalidFrame("找不到本场景已上传的图片".into()));
        }
        tx.execute(
            r#"UPDATE command SET status = 'done',
                 body_json = json_set(body_json, '$.frame', json_object('assetId', ?3, 'mimeType', ?4))
               WHERE scene_run_id = ?1 AND command_id = ?2"#,
            params![scene_run_id, frame.command_id, frame.asset_id, frame.mime_type],
        )?;
        Ok(Some(character_id))
    }

    pub fn frame_result(
        &self,
        scene_run_id: &str,
        character_id: &str,
        request_id: &str,
    ) -> Result<Option<(String, Option<(String, String)>)>> {
        let row: Option<(String, Option<String>, Option<String>)> = self.conn.query_row(
            r#"SELECT status, json_extract(body_json, '$.frame.assetId'), json_extract(body_json, '$.frame.mimeType')
               FROM command WHERE scene_run_id = ?1
                 AND json_extract(body_json, '$.body.kind') = 'capture_frame'
                 AND json_extract(body_json, '$.body.characterId') = ?2
                 AND json_extract(body_json, '$.body.requestId') = ?3"#,
            params![scene_run_id, character_id, request_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?;
        Ok(row.map(|(status, asset_id, mime_type)| (status, asset_id.zip(mime_type))))
    }

    // -- 指令 --------------------------------------------------------------

    /// 取实例级单调计数器并自增。指令序号用它，**重启后也不复用**。
    ///
    /// 不用「内存计数 + 恢复时 max(1)」那种写法：进程重启后内存清零，
    /// 会从 cmd-1 重新发，Unity 那边就认成没见过的新指令。
    pub fn next_counter(&mut self, scene_run_id: &str, name: &str) -> Result<u64> {
        let tx = self.conn.transaction()?;
        let cur: Option<i64> = tx
            .query_row(
                "SELECT value FROM scene_counter WHERE scene_run_id = ?1 AND name = ?2",
                params![scene_run_id, name],
                |r| r.get(0),
            )
            .optional()?;
        let next = cur.unwrap_or(0) + 1;
        tx.execute(
            r#"INSERT INTO scene_counter (scene_run_id, name, value) VALUES (?1, ?2, ?3)
               ON CONFLICT(scene_run_id, name) DO UPDATE SET value = excluded.value"#,
            params![scene_run_id, name, next],
        )?;
        tx.commit()?;
        Ok(next as u64)
    }

    /// 当前计数器值（不自增）。
    pub fn counter(&self, scene_run_id: &str, name: &str) -> Result<u64> {
        let v: Option<i64> = self
            .conn
            .query_row(
                "SELECT value FROM scene_counter WHERE scene_run_id = ?1 AND name = ?2",
                params![scene_run_id, name],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.unwrap_or(0) as u64)
    }

    /// 记录一条已下发指令。重复 ID 覆盖内容（重连重发同一指令）。
    pub fn upsert_command(
        &self,
        scene_run_id: &str,
        command_id: &str,
        reply_id: Option<&str>,
        body_json: &str,
    ) -> Result<()> {
        self.conn.execute(
            r#"INSERT INTO command (scene_run_id, command_id, reply_id, body_json, status, created_at)
               VALUES (?1, ?2, ?3, ?4, 'pending', ?5)
               ON CONFLICT(scene_run_id, command_id) DO UPDATE SET
                 body_json=excluded.body_json, reply_id=excluded.reply_id"#,
            params![
                scene_run_id,
                command_id,
                reply_id,
                body_json,
                crate::protocol::now_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// 更新指令状态。`done` / `failed` / `cancelled` / `expired` 之后不再重发；
    /// `accepted` / `started` **仍然挂起**，重连要回放。
    ///
    /// 必须带场景：ID 只在场景内唯一，光凭 ID 会改到别的场景的同名指令。
    pub fn set_command_status(
        &self,
        scene_run_id: &str,
        command_id: &str,
        status: &str,
    ) -> Result<()> {
        self.conn.execute(
            "UPDATE command SET status = ?1 WHERE scene_run_id = ?2 AND command_id = ?3",
            params![status, scene_run_id, command_id],
        )?;
        Ok(())
    }

    /// 查一条指令关联的 replyId。**必须在移除指令之前调用**，
    /// 否则拿不到关联关系，播完也不会推进发言状态。
    pub fn command_reply_id(&self, scene_run_id: &str, command_id: &str) -> Result<Option<String>> {
        let v: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT reply_id FROM command WHERE scene_run_id = ?1 AND command_id = ?2",
                params![scene_run_id, command_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.flatten())
    }

    /// 重连时要回放的指令：(commandId, replyId, bodyJson)。
    ///
    /// 判据是**还没到终态**，而不只是 `pending`——
    /// `accepted` 和 `started` 都还没做完，重连必须能续上。
    pub fn pending_commands(
        &self,
        scene_run_id: &str,
    ) -> Result<Vec<(String, Option<String>, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT command_id, reply_id, body_json FROM command
             WHERE scene_run_id = ?1
               AND status NOT IN ('done','failed','cancelled','expired')
             ORDER BY created_at, command_id",
        )?;
        let rows = stmt.query_map(params![scene_run_id], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // -- 请求去重 ----------------------------------------------------------

    /// 写请求的原子提交：回执 + 指令 + 发言，一个事务。
    ///
    /// 要么全部落盘，要么全回滚。成功之后调用方才把东西发布到内存。
    pub fn commit_write(&mut self, w: WriteCommit<'_>) -> Result<()> {
        let tx = self.conn.transaction()?;

        for (command_id, reply_id, body_json) in w.commands {
            tx.execute(
                r#"INSERT INTO command (scene_run_id, command_id, reply_id, body_json, status, created_at)
                   VALUES (?1, ?2, ?3, ?4, 'pending', ?5)
                   ON CONFLICT(scene_run_id, command_id) DO UPDATE SET
                     body_json=excluded.body_json, reply_id=excluded.reply_id"#,
                params![
                    w.scene_run_id,
                    command_id,
                    reply_id,
                    body_json,
                    crate::protocol::now_rfc3339()
                ],
            )?;
        }

        for reply in w.replies {
            let chunks = serde_json::to_string(&reply.chunks)
                .map_err(|e| StoreError::Corrupt(format!("chunks 序列化失败：{e}")))?;
            let targets_json = serde_json::to_string(&reply.targets)
                .map_err(|e| StoreError::Corrupt(format!("targets 序列化失败：{e}")))?;
            tx.execute(
                r#"INSERT INTO reply (reply_id, character_id, text, voice_id, to_id, targets_json, state, chunks_json, ord, created_at)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                   ON CONFLICT(reply_id) DO NOTHING"#,
                params![
                    reply.reply_id,
                    reply.character_id,
                    reply.text,
                    reply.voice_id,
                    reply.to,
                    targets_json,
                    "queued",
                    chunks,
                    reply.order as i64,
                    reply.created_at
                ],
            )?;
        }

        tx.execute(
            r#"INSERT INTO request_receipt
                 (scene_run_id, caller, request_id, fingerprint, response_json, at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               ON CONFLICT(scene_run_id, caller, request_id) DO NOTHING"#,
            params![
                w.scene_run_id,
                w.caller,
                w.request_id,
                w.fingerprint,
                w.response_json,
                crate::protocol::now_rfc3339()
            ],
        )?;

        // 画板跟回执、指令、发言在**同一个事务**里落库（2026-12-14，块 4 前置）。
        if let Some(b) = w.board {
            tx.execute(
                r#"INSERT INTO board (scene_run_id, svg, summary, image_data, image_mime, updated_at, revision, asset_id)
                   VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                   ON CONFLICT(scene_run_id) DO UPDATE SET
                     svg=excluded.svg, summary=excluded.summary,
                     image_data=excluded.image_data, image_mime=excluded.image_mime,
                     updated_at=excluded.updated_at,
                     revision=excluded.revision, asset_id=excluded.asset_id"#,
                params![
                    w.scene_run_id,
                    b.svg,
                    b.summary,
                    b.image_data,
                    b.image_mime,
                    crate::protocol::now_rfc3339(),
                    b.revision as i64,
                    b.asset_id
                ],
            )?;
        }

        tx.commit()?;
        Ok(())
    }

    /// 查这个请求是否受理过。
    ///
    /// 返回 `Some(旧回执)` 表示重复提交：内容指纹一致就复用回执，
    /// 不一致调用方要报 `conflict`。返回 `None` 表示首次。
    pub fn lookup_receipt(
        &self,
        scene_run_id: &str,
        caller: &str,
        request_id: &str,
    ) -> Result<Option<(String, String)>> {
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT fingerprint, response_json FROM request_receipt
                 WHERE scene_run_id = ?1 AND caller = ?2 AND request_id = ?3",
                params![scene_run_id, caller, request_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(row)
    }

    /// 记一条已受理请求的回执。已存在则不覆盖（首次受理才算）。
    pub fn save_receipt(
        &self,
        scene_run_id: &str,
        caller: &str,
        request_id: &str,
        fingerprint: &str,
        response_json: &str,
    ) -> Result<()> {
        self.conn.execute(
            r#"INSERT INTO request_receipt
                 (scene_run_id, caller, request_id, fingerprint, response_json, at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               ON CONFLICT(scene_run_id, caller, request_id) DO NOTHING"#,
            params![
                scene_run_id,
                caller,
                request_id,
                fingerprint,
                response_json,
                crate::protocol::now_rfc3339()
            ],
        )?;
        Ok(())
    }

    // -- 宿主历史与回执游标 ------------------------------------------------

    /// 追加一条该角色可感知的历史。**ACK 不删这里**，
    /// 否则角色以后查历史就查不到自己当年听到过什么。
    pub fn push_history(
        &self,
        scene_run_id: &str,
        character_id: &str,
        seq: u64,
        event_id: &str,
        body_json: &str,
    ) -> Result<()> {
        self.conn.execute(
            r#"INSERT INTO host_history
                 (scene_run_id, character_id, seq, event_id, body_json, time)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               ON CONFLICT(scene_run_id, character_id, seq) DO NOTHING"#,
            params![
                scene_run_id,
                character_id,
                seq as i64,
                event_id,
                body_json,
                crate::protocol::now_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// 读该角色自己的历史。只读自己的，不串别人的。
    pub fn history(
        &self,
        scene_run_id: &str,
        character_id: &str,
        since_seq: Option<u64>,
        limit: usize,
    ) -> Result<Vec<(u64, String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, event_id, body_json FROM host_history
             WHERE scene_run_id = ?1 AND character_id = ?2 AND seq >= ?3
             ORDER BY seq LIMIT ?4",
        )?;
        let rows = stmt.query_map(
            params![
                scene_run_id,
                character_id,
                since_seq.unwrap_or(0) as i64,
                limit as i64
            ],
            |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?, r.get(2)?)),
        )?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// 该角色历史上最大的 seq。没有历史返回 `None`。
    ///
    /// 重启后恢复序号用。**别用 `history(limit:1).last()` 代替**：
    /// 那条 SQL 是升序 + LIMIT，拿到的是最小的 seq。
    pub fn max_history_seq(&self, scene_run_id: &str, character_id: &str) -> Result<Option<u64>> {
        let v: Option<i64> = self.conn.query_row(
            "SELECT MAX(seq) FROM host_history WHERE scene_run_id = ?1 AND character_id = ?2",
            params![scene_run_id, character_id],
            |r| r.get(0),
        )?;
        Ok(v.map(|x| x as u64))
    }

    /// 归档旧数据。返回 `(清掉的 seen_event 行数, 清掉的 host_history 行数)`。
    ///
    /// 为什么必须清：`seen_event` 每收一条上报就多一行、`host_history`
    /// 每投递一条就多一行，两者都只增不删——一场几小时的会话下来就是几十万行，
    /// 库文件涨到几百 MB，最后每一次去重查询都要扫一张越来越大的表。
    ///
    /// **清的是哪部分**：
    /// - `seen_event` 只留最近 `keep_events` 条。去重只对「刚刚发生过、可能重发」
    ///   的事件有意义；间隔几万条之后的重发，本来就是两个新事件。
    /// - `host_history` 只清**已回执**的部分，且保留最近 `keep_history` 条。
    ///   未回执的一条都不能删——那是还没送到宿主手里的。
    ///
    /// 删的部分按 `seq < (max_seq - keep_history)` 定位，不看时间戳：
    /// 时间戳来自客户端，可能乱序或造假；seq 是我们自己发的，单调可靠。
    pub fn prune(&self, keep_events: usize, keep_history: usize) -> Result<(usize, usize)> {
        // 两道阈值都不许是 0：那会退化成「全清」，把去重和历史一起抹掉。
        let keep_events = keep_events.max(64);
        let keep_history = keep_history.max(64);

        let tx = self.conn.unchecked_transaction()?;

        // ── seen_event：按插入顺序留最近的 ───────────────────────────
        //
        // 这张表没有自增列，用 rowid 定序：rowed 是 SQLite 的隐式主键，
        // 对「插进来的顺序」忠实。按 (scene_run_id, event_id) 排序反而会
        // 把 ID 里的时间戳当依据，而那是客户端给的。
        let deleted_events = tx.execute(
            r#"DELETE FROM seen_event
               WHERE rowid NOT IN (
                 SELECT rowid FROM seen_event ORDER BY rowid DESC LIMIT ?1
               )"#,
            params![keep_events as i64],
        )?;

        // ── host_history：每个角色各自留最近 N 条已回执的 ────────────
        //
        // 按 (scene_run_id, character_id) 分组算阈值：不同角色的 seq
        // 是各自独立的计数器，拿全局 MAX 当阈值会把活跃角色的历史全删光。
        //
        // 只删 `seq <= acked_seq` 的：没回执的还得投递。
        let deleted_history = tx.execute(
            r#"DELETE FROM host_history
               WHERE (scene_run_id, character_id, seq) IN (
                 SELECT h.scene_run_id, h.character_id, h.seq
                 FROM host_history h
                 JOIN host_cursor c
                   ON c.scene_run_id = h.scene_run_id
                  AND c.character_id = h.character_id
                 WHERE h.seq <= c.acked_seq
                   AND h.seq <= (
                     SELECT MAX(h2.seq) - ?1 FROM host_history h2
                     WHERE h2.scene_run_id = h.scene_run_id
                       AND h2.character_id = h.character_id
                   )
               )"#,
            params![keep_history as i64],
        )?;

        tx.commit()?;
        Ok((deleted_events, deleted_history))
    }

    /// 宿主已处理的最后序号。
    pub fn host_acked_seq(&self, scene_run_id: &str, character_id: &str) -> Result<u64> {
        let v: Option<i64> = self
            .conn
            .query_row(
                "SELECT acked_seq FROM host_cursor WHERE scene_run_id = ?1 AND character_id = ?2",
                params![scene_run_id, character_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(v.unwrap_or(0) as u64)
    }

    /// 推进宿主回执游标。**只动游标，不动历史**。
    pub fn set_host_acked_seq(
        &self,
        scene_run_id: &str,
        character_id: &str,
        acked_seq: u64,
    ) -> Result<()> {
        self.conn.execute(
            r#"INSERT INTO host_cursor (scene_run_id, character_id, acked_seq, updated_at)
               VALUES (?1, ?2, ?3, ?4)
               ON CONFLICT(scene_run_id, character_id) DO UPDATE SET
                 acked_seq=MAX(host_cursor.acked_seq, excluded.acked_seq),
                 updated_at=excluded.updated_at"#,
            params![
                scene_run_id,
                character_id,
                acked_seq as i64,
                crate::protocol::now_rfc3339()
            ],
        )?;
        Ok(())
    }

    // -- 座位 --------------------------------------------------------------

    /// 尝试占座。已被别人占着就返回 `Ok(false)`，调用方回 `seat_occupied`。
    pub fn try_occupy_seat(&self, scene_run_id: &str, seat_id: &str, who: &str) -> Result<bool> {
        // 同一角色重复占同一座位视为成功（幂等）。
        let current: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT occupied_by FROM seat WHERE scene_run_id = ?1 AND seat_id = ?2",
                params![scene_run_id, seat_id],
                |r| r.get(0),
            )
            .optional()?;
        match current {
            Some(Some(occupant)) if occupant != who => Ok(false),
            Some(_) => {
                self.conn.execute(
                    "UPDATE seat SET occupied_by = ?1 WHERE scene_run_id = ?2 AND seat_id = ?3",
                    params![who, scene_run_id, seat_id],
                )?;
                Ok(true)
            }
            None => {
                self.conn.execute(
                    "INSERT INTO seat (scene_run_id, seat_id, occupied_by) VALUES (?1, ?2, ?3)",
                    params![scene_run_id, seat_id, who],
                )?;
                Ok(true)
            }
        }
    }

    /// 释放座位。只有占着的人能释放。
    pub fn release_seat(&self, scene_run_id: &str, seat_id: &str, who: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE seat SET occupied_by = NULL WHERE scene_run_id = ?1 AND seat_id = ?2 AND occupied_by = ?3",
            params![scene_run_id, seat_id, who],
        )?;
        Ok(())
    }

    /// 释放某个角色在本实例占着的所有座位（起身或换座时用）。
    pub fn release_all_seats_of(&self, scene_run_id: &str, who: &str) -> Result<()> {
        self.conn.execute(
            "UPDATE seat SET occupied_by = NULL WHERE scene_run_id = ?1 AND occupied_by = ?2",
            params![scene_run_id, who],
        )?;
        Ok(())
    }

    /// 列出当前实例所有被占用的 `(seat_id, occupied_by)`。
    pub fn all_seats(&self, scene_run_id: &str) -> Result<Vec<(String, String)>> {
        let mut stmt = self.conn.prepare(
            "SELECT seat_id, occupied_by FROM seat WHERE scene_run_id = ?1 AND occupied_by IS NOT NULL ORDER BY seat_id",
        )?;
        let rows = stmt
            .query_map(params![scene_run_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// 保存牌桌整局状态（阶段 B，2026-12-14 加）。
    ///
    /// 整局覆盖写：牌局只有一个当前状态，不存在"追加历史"的需求。
    /// 历史要留的话另开表，别塞进这一列。
    ///
    /// ⚠️ 序列化失败要**返回错误**，不许静默跳过 —— 静默的后果是
    ///    "牌局看起来在跑，重启就没了"，而中间没有任何征兆。
    pub fn save_card_table(&self, scene_run_id: &str, table: &crate::cards::CardTable) -> Result<()> {
        let phase = match table.phase() {
            crate::protocol::CardPhase::Waiting => "waiting",
            crate::protocol::CardPhase::Bidding => "bidding",
            crate::protocol::CardPhase::Playing => "playing",
            crate::protocol::CardPhase::Settled => "settled",
        };
        let state_json = table.to_json();
        // `roundNo` 只用于排障展示（"这是第几局"），不是业务判据 ——
        // 所以从序列化结果里顺手取，取不到写 0，**不因为一个展示字段失败而拒存整局**。
        // ⚠️ 别把它升级成业务判据：`CardTable` 内部才是 `round_no` 的正本，
        //    这里只是抄一份方便 SQL 里排序/看。
        let round_no = serde_json::from_str::<serde_json::Value>(&state_json)
            .ok()
            .and_then(|v| v.get("roundNo").and_then(|n| n.as_i64()))
            .unwrap_or(0);
        self.conn.execute(
            "INSERT INTO card_table (scene_run_id, state_json, phase, round_no, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(scene_run_id) DO UPDATE SET
                state_json = excluded.state_json,
                phase      = excluded.phase,
                round_no   = excluded.round_no,
                updated_at = excluded.updated_at",
            params![
                scene_run_id,
                state_json,
                phase,
                round_no,
                crate::protocol::now_rfc3339(),
            ],
        )?;
        Ok(())
    }

    /// 读回牌桌。没有记录返回 `Ok(None)`（= 这一场还没开过牌局）。
    ///
    /// ⚠️ 反序列化失败**不返回 None**，而是返回详细错误：把它当"没有牌局"处理
    ///    会让一局进行中的牌凭空消失，而且看起来像"这局从来没开过"。
    ///    调用方拿这个错误去决定是重建还是报错，选择权在它手里。
    pub fn load_card_table(&self, scene_run_id: &str) -> Result<Option<crate::cards::CardTable>> {
        let got: Option<String> = self
            .conn
            .query_row(
                "SELECT state_json FROM card_table WHERE scene_run_id = ?1",
                params![scene_run_id],
                |r| r.get(0),
            )
            .optional()?;
        let Some(json) = got else {
            return Ok(None);
        };
        match crate::cards::CardTable::from_json(&json) {
            Ok(t) => Ok(Some(t)),
            Err(e) => Err(StoreError::Corrupt(format!(
                "牌桌状态解析失败（{scene_run_id}）：{e}。库里那一行可能是旧版本或被改坏"
            ))),
        }
    }

    /// 查这个座位现在坐着谁。空椅子或没有这一行都返回 `Ok(None)`。
    /// ⚠️ 2026-12-14 加（阶段 B）：斗地主开局判据是「三把 `card-seat-*` 坐满」，
    ///    而这个判据必须读**库**、不能读内存 —— 内存里只有 Unity 回报的
    ///    `CharacterState::seat_id`，进程重启后要等 Unity 再报一次才有；
    ///    而牌局要在重启后照样能开。`seat` 表是立刻就有且持久的那一份。
    pub fn seat_occupant(&self, scene_run_id: &str, seat_id: &str) -> Result<Option<String>> {
        let got: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT occupied_by FROM seat WHERE scene_run_id = ?1 AND seat_id = ?2",
                params![scene_run_id, seat_id],
                |r| r.get(0),
            )
            .optional()?;
        Ok(got.flatten())
    }

    // -- 角色恢复状态 ------------------------------------------------------

    /// 保存角色离场前的状态。玩家关软件时对仍在场的角色调用。
    /// 写画板内容（整块覆盖）。
    ///
    /// ⚠️ 2026-12-14 加（块 4 前置）。语义是**整块覆盖**而不是增量：
    ///    画板内容由写入方给出完整 svg（前端/调试接口负责合并笔画），
    ///    这里只负责把"当前整块是什么"存下来。做成增量（append path）会让
    ///    "谁在什么基础上加了什么"变成必须逐条回放才能得到当前状态，
    ///    而读的时候（`garden_read(board)`）要的恰恰是**当前**那块。
    ///
    /// `image` 传 `None` ⇒ 清空预览图（不是"保留旧图"）。
    /// 这个选择是有意的：svg 变了而图还是旧的，读的人会看到**对不上的两张画**，
    /// 比没有图糟糕得多。
    pub fn save_board(
        &self,
        scene_run_id: &str,
        summary: &str,
        svg: &str,
        image: Option<(&str, &str)>,
    ) -> Result<()> {
        let (data, mime) = match image {
            Some((d, m)) => (Some(d), Some(m)),
            None => (None, None),
        };
        self.conn.execute(
            r#"INSERT INTO board (scene_run_id, svg, summary, image_data, image_mime, updated_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               ON CONFLICT(scene_run_id) DO UPDATE SET
                 svg=excluded.svg, summary=excluded.summary,
                 image_data=excluded.image_data, image_mime=excluded.image_mime,
                 updated_at=excluded.updated_at"#,
            params![
                scene_run_id,
                svg,
                summary,
                data,
                mime,
                crate::protocol::now_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// 读画板。没画过 ⇒ `None`（调用方据此给空态提示，别自己编一个空板）。
    ///
    /// 返回 `(summary, svg, image)`；`image` 是 `Option<(base64, mime)>`。
    pub fn load_board(
        &self,
        scene_run_id: &str,
    ) -> Result<Option<(String, String, Option<(String, String)>)>> {
        let mut stmt = self.conn.prepare(
            "SELECT summary, svg, image_data, image_mime FROM board WHERE scene_run_id = ?1",
        )?;
        let mut rows = stmt.query(params![scene_run_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let summary: String = row.get(0)?;
        let svg: String = row.get(1)?;
        let data: Option<String> = row.get(2)?;
        let mime: Option<String> = row.get(3)?;
        // ⚠️ 两个都要有才算有图：只有 data 没 mime（或反之）是脏数据，
        //    当成"没有图"处理 —— 拿半个图去拼 MCP image 块会导致宿主渲染失败。
        let image = match (data, mime) {
            (Some(d), Some(m)) if !d.is_empty() && !m.is_empty() => Some((d, m)),
            _ => None,
        };
        Ok(Some((summary, svg, image)))
    }

    /// 画板贴图版本计数器并自增（2026-12-19 加）：写画板时分配新 revision。
    pub fn next_board_revision(&mut self, scene_run_id: &str) -> Result<u64> {
        self.next_counter(scene_run_id, "board-revision")
    }

    /// 读画板贴图信息（2026-12-19 加）：`(asset_id, revision)`。
    ///
    /// 没有画板、或还没渲染出 PNG 贴图（asset_id 为 NULL）时返回 `None`。
    /// connect 回包据此恢复 Unity 画板贴图。
    pub fn load_board_texture(&self, scene_run_id: &str) -> Result<Option<(String, u64)>> {
        let mut stmt = self.conn.prepare(
            "SELECT asset_id, revision FROM board WHERE scene_run_id = ?1",
        )?;
        let mut rows = stmt.query(params![scene_run_id])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let asset_id: Option<String> = row.get(0)?;
        let revision: i64 = row.get(1)?;
        Ok(asset_id
            .filter(|s| !s.is_empty())
            .map(|a| (a, revision.max(0) as u64)))
    }

    pub fn save_restore_state(&self, scene_run_id: &str, ch: &CharacterState) -> Result<()> {
        let json = serde_json::to_string(ch)
            .map_err(|e| StoreError::Corrupt(format!("角色状态序列化失败：{e}")))?;
        self.conn.execute(
            r#"INSERT INTO restore_state (scene_run_id, character_id, state_json, saved_at)
               VALUES (?1, ?2, ?3, ?4)
               ON CONFLICT(scene_run_id, character_id) DO UPDATE SET
                 state_json=excluded.state_json, saved_at=excluded.saved_at"#,
            params![
                scene_run_id,
                ch.character_id,
                json,
                crate::protocol::now_rfc3339()
            ],
        )?;
        Ok(())
    }

    /// 读回角色上次离场时的状态。入场时用来决定落点与姿势。
    pub fn load_restore_state(
        &self,
        scene_run_id: &str,
        character_id: &str,
    ) -> Result<Option<CharacterState>> {
        let json: Option<String> = self
            .conn
            .query_row(
                "SELECT state_json FROM restore_state WHERE scene_run_id = ?1 AND character_id = ?2",
                params![scene_run_id, character_id],
                |r| r.get(0),
            )
            .optional()?;
        match json {
            Some(j) => Ok(Some(serde_json::from_str(&j).map_err(|e| {
                StoreError::Corrupt(format!("角色状态反序列化失败：{e}"))
            })?)),
            None => Ok(None),
        }
    }

    // -- 发言队列 ----------------------------------------------------------

    /// 落一条发言。`ord` 是受理顺序，队列按它排。
    pub fn insert_reply(&self, r: &Reply) -> Result<()> {
        let chunks = serde_json::to_string(&r.chunks)
            .map_err(|e| StoreError::Corrupt(format!("chunks 序列化失败：{e}")))?;
        let targets_json = serde_json::to_string(&r.targets)
            .map_err(|e| StoreError::Corrupt(format!("targets 序列化失败：{e}")))?;
        self.conn.execute(
            r#"INSERT INTO reply (reply_id, character_id, text, voice_id, to_id, targets_json, state, chunks_json, ord, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
               ON CONFLICT(reply_id) DO NOTHING"#,
            params![
                r.reply_id,
                r.character_id,
                r.text,
                r.voice_id,
                r.to,
                targets_json,
                state_str(r.state),
                chunks,
                r.order as i64,
                r.created_at
            ],
        )?;
        Ok(())
    }

    /// 更新一条发言的状态与音频段。
    pub fn update_reply(
        &self,
        reply_id: &str,
        state: ReplyState,
        chunks: &[crate::protocol::AudioChunk],
    ) -> Result<()> {
        let json = serde_json::to_string(chunks)
            .map_err(|e| StoreError::Corrupt(format!("chunks 序列化失败：{e}")))?;
        self.conn.execute(
            "UPDATE reply SET state = ?1, chunks_json = ?2 WHERE reply_id = ?3",
            params![state_str(state), json, reply_id],
        )?;
        Ok(())
    }

    /// 按受理顺序取指定状态的发言。用于「轮到谁合成 / 谁播」。
    pub fn replies_in_state(&self, state: ReplyState) -> Result<Vec<Reply>> {
        let mut stmt = self.conn.prepare(
            "SELECT reply_id, character_id, text, voice_id, to_id, state, chunks_json, ord, created_at, targets_json
             FROM reply WHERE state = ?1 ORDER BY ord",
        )?;
        let rows = stmt.query_map(params![state_str(state)], row_to_reply)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    // -- 资源 --------------------------------------------------------------

    /// 资源落盘路径。调用方先写这个文件，再调 [`Store::insert_asset`]。
    ///
    /// `asset_id` 会做一次清洗：只留字母数字与 `-` `_`。
    /// 不这么做的话，`PUT /v1/assets/..%2F..%2Fescape` 能把文件写到
    /// `data_dir` 外面去——`asset_id` 是来自网络的原样输入。
    pub fn asset_path(&self, asset_id: &str, kind: AssetKind) -> PathBuf {
        let sub = match kind {
            AssetKind::Audio => "audio",
            AssetKind::Speech => "speech",
            AssetKind::Image => "image",
            AssetKind::MotionSource => "motion-source",
            AssetKind::MotionTarget => "motion-target",
        };
        let safe = safe_file_name(asset_id);
        let file_name = if safe == asset_id {
            safe
        } else {
            use sha2::{Digest, Sha256};
            let digest = Sha256::digest(asset_id.as_bytes());
            let mut hex = String::with_capacity(16);
            for b in &digest[..8] {
                use std::fmt::Write as _;
                let _ = write!(&mut hex, "{b:02x}");
            }
            // `.` 不会出现在 `safe_file_name` 的输出中，因此清洗后的 ID 不会与干净 ID 碰撞。
            format!("{safe}.{hex}")
        };
        self.data_dir.join("assets").join(sub).join(file_name)
    }

    /// 写资源字节并登记元数据。**先写文件再登记**。
    ///
    /// ⚠️ 2026-12-15 评审 M3：同步版保留给既有调用方（tools.rs、单元测试）。
    ///    HTTP 上传/下载走 [`Self::record_asset`] + [`Self::get_asset_meta`] 拆开的异步路径，
    ///    不在持 `st.store` 全局锁时做同步磁盘 IO。
    pub fn put_asset(&self, meta: &AssetMeta, bytes: &[u8]) -> Result<PathBuf> {
        let path = self.asset_path(&meta.asset_id, meta.kind);
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        // 先写临时文件再改名，避免读到写了一半的文件。
        let tmp = path.with_extension("part");
        std::fs::write(&tmp, bytes)?;
        std::fs::rename(&tmp, &path)?;
        self.record_asset(meta)?;
        Ok(path)
    }

    /// 只写元数据行（不碰磁盘文件）。给异步资源接口在锁内短调。
    ///
    /// ⚠️ 2026-12-15 评审 M3 拆分：文件 IO 归调用方在锁外做，这里只登记 DB 行。
    pub fn record_asset(&self, meta: &AssetMeta) -> Result<()> {
        let allowed = serde_json::to_string(&meta.allowed_characters)
            .map_err(|e| StoreError::Corrupt(format!("allowed 序列化失败：{e}")))?;
        self.conn.execute(
            r#"INSERT INTO asset (asset_id, kind, bytes, scene_run_id, allowed_json, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6)
               ON CONFLICT(asset_id) DO UPDATE SET
                 kind=excluded.kind, bytes=excluded.bytes, allowed_json=excluded.allowed_json"#,
            params![
                meta.asset_id,
                asset_kind_str(meta.kind),
                meta.bytes as i64,
                meta.scene_run_id,
                allowed,
                meta.created_at
            ],
        )?;
        Ok(())
    }

    /// 只查资源元数据并做白名单校验（不读磁盘文件）。
    ///
    /// ⚠️ 2026-12-15 评审 M3 拆分：HTTP 读资源时先短持锁查这里，释放锁后再异步读文件。
    pub fn get_asset_meta(&self, asset_id: &str, reader: Option<&str>) -> Result<AssetMeta> {
        let meta = self
            .conn
            .query_row(
                "SELECT asset_id, kind, bytes, scene_run_id, allowed_json, created_at FROM asset WHERE asset_id = ?1",
                params![asset_id],
                |r| {
                    let kind: String = r.get(1)?;
                    let allowed: String = r.get(4)?;
                    Ok(AssetMeta {
                        asset_id: r.get(0)?,
                        kind: parse_asset_kind(&kind)?,
                        bytes: r.get::<_, i64>(2)? as u64,
                        scene_run_id: r.get(3)?,
                        allowed_characters: serde_json::from_str(&allowed)
                            .map_err(|e| rusqlite::Error::FromSqlConversionFailure(
                                e.to_string().len(), rusqlite::types::Type::Text, Box::new(e)))?,
                        created_at: r.get(5)?,
                    })
                },
            )
            .optional()?
            .ok_or_else(|| StoreError::AssetNotFound(asset_id.to_string()))?;

        // ⚠️ 原工程用 let-chain（Rust 2024 语法）。本包 2021 edition，拆开写。
        if let Some(who) = reader {
            if !meta.allowed_characters.is_empty()
                && !meta.allowed_characters.iter().any(|c| c == who)
            {
                return Err(StoreError::AssetNotFound(asset_id.to_string()));
            }
        }
        Ok(meta)
    }

    /// 读资源。`reader` 为空表示不校验权限（内部调用）；
    /// 有值时必须是归属实例内的角色且在白名单里（白名单为空即公开）。
    pub fn get_asset(&self, asset_id: &str, reader: Option<&str>) -> Result<(AssetMeta, Vec<u8>)> {
        let meta = self.get_asset_meta(asset_id, reader)?;
        let path = self.asset_path(&meta.asset_id, meta.kind);
        let bytes = std::fs::read(&path)?;
        Ok((meta, bytes))
    }

    // -- 动作索引 ----------------------------------------------------------

    /// 登记一个动作包。同一 ID 重复登记直接忽略（生成是幂等的）。
    pub fn insert_motion(&self, e: &MotionIndexEntry) -> Result<()> {
        let tags = serde_json::to_string(&e.tags)
            .map_err(|err| StoreError::Corrupt(format!("tags 序列化失败：{err}")))?;
        self.conn.execute(
            r#"INSERT INTO motion_index
                 (motion_asset_id, prompt, tags_json, posture, source_skeleton, duration_ms, model_config, created_at)
               VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
               ON CONFLICT(motion_asset_id) DO NOTHING"#,
            params![
                e.motion_asset_id,
                e.prompt,
                tags,
                posture_str(e.posture),
                e.source_skeleton,
                e.duration_ms as i64,
                e.model_config,
                e.created_at
            ],
        )?;
        Ok(())
    }

    pub fn motion_by_id(&self, asset_id: &str) -> Result<Option<MotionIndexEntry>> {
        Ok(self.conn.query_row(
            "SELECT motion_asset_id, prompt, tags_json, posture, source_skeleton, duration_ms, model_config, created_at
             FROM motion_index WHERE motion_asset_id = ?1",
            params![asset_id],
            row_to_motion,
        ).optional()?)
    }

    /// 按动作词与姿态筛已有动作。`tags` 为空表示不限。
    pub fn find_motions(
        &self,
        tags: &[String],
        posture: Option<Posture>,
        limit: usize,
    ) -> Result<Vec<MotionIndexEntry>> {
        let mut stmt = self.conn.prepare(
            "SELECT motion_asset_id, prompt, tags_json, posture, source_skeleton, duration_ms, model_config, created_at
             FROM motion_index
             WHERE (?1 IS NULL OR posture = ?1)
             ORDER BY created_at DESC",
        )?;
        let posture_filter = posture.map(posture_str);
        let rows = stmt.query_map(params![posture_filter], row_to_motion)?;
        let all = rows.collect::<rusqlite::Result<Vec<_>>>()?;
        if tags.is_empty() {
            return Ok(all.into_iter().take(limit).collect());
        }
        Ok(all
            .into_iter()
            .filter(|m| tags.iter().any(|t| m.tags.iter().any(|mt| mt == t)))
            .take(limit)
            .collect())
    }
}

fn state_str(s: ReplyState) -> &'static str {
    match s {
        ReplyState::Queued => "queued",
        ReplyState::Synthesizing => "synthesizing",
        ReplyState::Ready => "ready",
        ReplyState::Playing => "playing",
        ReplyState::Completed => "completed",
        ReplyState::Held => "held",
        ReplyState::Cancelled => "cancelled",
        ReplyState::Failed => "failed",
    }
}

fn asset_kind_str(k: AssetKind) -> &'static str {
    match k {
        AssetKind::Audio => "audio",
        AssetKind::Speech => "speech",
        AssetKind::Image => "image",
        AssetKind::MotionSource => "motion_source",
        AssetKind::MotionTarget => "motion_target",
    }
}

fn parse_asset_kind(s: &str) -> rusqlite::Result<AssetKind> {
    Ok(match s {
        "audio" => AssetKind::Audio,
        "speech" => AssetKind::Speech,
        "image" => AssetKind::Image,
        "motion_source" => AssetKind::MotionSource,
        "motion_target" => AssetKind::MotionTarget,
        other => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                format!("未知资源种类 {other}").into(),
            ));
        }
    })
}

fn posture_str(p: Posture) -> &'static str {
    match p {
        Posture::Standing => "standing",
        Posture::Sitting => "sitting",
        Posture::Walking => "walking",
    }
}

fn parse_posture(s: &str) -> rusqlite::Result<Posture> {
    Ok(match s {
        "standing" => Posture::Standing,
        "sitting" => Posture::Sitting,
        "walking" => Posture::Walking,
        other => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                format!("未知姿态 {other}").into(),
            ));
        }
    })
}

fn parse_reply_state(s: &str) -> rusqlite::Result<ReplyState> {
    Ok(match s {
        "queued" => ReplyState::Queued,
        "synthesizing" => ReplyState::Synthesizing,
        "ready" => ReplyState::Ready,
        "playing" => ReplyState::Playing,
        "completed" => ReplyState::Completed,
        "held" => ReplyState::Held,
        "cancelled" => ReplyState::Cancelled,
        "failed" => ReplyState::Failed,
        other => {
            return Err(rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                format!("未知发言状态 {other}").into(),
            ));
        }
    })
}

fn row_to_reply(r: &rusqlite::Row<'_>) -> rusqlite::Result<Reply> {
    let state: String = r.get(5)?;
    let chunks: String = r.get(6)?;
    let targets_json: String = r.get(9)?;
    Ok(Reply {
        reply_id: r.get(0)?,
        character_id: r.get(1)?,
        text: r.get(2)?,
        voice_id: r.get(3)?,
        to: r.get(4)?,
        targets: serde_json::from_str(&targets_json).unwrap_or_default(),
        state: parse_reply_state(&state)?,
        chunks: serde_json::from_str(&chunks).unwrap_or_default(),
        order: r.get::<_, i64>(7)? as u64,
        created_at: r.get(8)?,
    })
}

fn row_to_motion(r: &rusqlite::Row<'_>) -> rusqlite::Result<MotionIndexEntry> {
    let tags: String = r.get(2)?;
    let posture: String = r.get(3)?;
    Ok(MotionIndexEntry {
        motion_asset_id: r.get(0)?,
        prompt: r.get(1)?,
        tags: serde_json::from_str(&tags).unwrap_or_default(),
        posture: parse_posture(&posture)?,
        source_skeleton: r.get(4)?,
        duration_ms: r.get::<_, i64>(5)? as u64,
        model_config: r.get(6)?,
        created_at: r.get(7)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::{AudioChunk, Vec3};

    fn tmp_store() -> (Store, tempfile::TempDir) {
        let dir = tempfile::TempDir::new().expect("建临时目录");
        let store = Store::open(dir.path()).expect("打开测试库");
        (store, dir)
    }

    fn ev(id: &str, fp: &str) -> EventInput {
        EventInput {
            event_id: id.into(),
            fingerprint: fp.into(),
            snapshot: None,
            history: Vec::new(),
            frame: None,
        }
    }

    #[test]
    fn duplicate_event_is_detected_and_conflicting_content_is_rejected() {
        let (mut s, _d) = tmp_store();
        let first = s.commit_events("g", &[ev("e1", "fp-a")]).unwrap();
        assert_eq!(first.applied, vec!["e1"], "首次应处理");

        let second = s.commit_events("g", &[ev("e1", "fp-a")]).unwrap();
        assert!(second.applied.is_empty());
        assert_eq!(second.duplicates, vec!["e1"], "重复应跳过");

        let err = s.commit_events("g", &[ev("e1", "fp-b")]).unwrap_err();
        assert!(
            matches!(err, StoreError::EventIdConflict { .. }),
            "同 ID 不同内容要报专门的冲突错误，不是数据库故障：{err:?}"
        );
    }

    #[test]
    fn whole_batch_rolls_back_when_a_later_event_conflicts() {
        // 守的正是 codex 指出的那条：批内后项冲突不能把前项的活吞掉。
        let (mut s, _d) = tmp_store();
        // 先留一条已有的
        s.commit_events("g", &[ev("old", "fp-old")]).unwrap();

        // 一批里：新事件 + 冲突事件
        let err = s
            .commit_events("g", &[ev("fresh", "fp-fresh"), ev("old", "fp-different")])
            .unwrap_err();
        assert!(matches!(err, StoreError::EventIdConflict { .. }));

        // 关键：前项 fresh 也必须回滚，否则它会被当"已处理"却从没产生副作用
        let retry = s.commit_events("g", &[ev("fresh", "fp-fresh")]).unwrap();
        assert_eq!(
            retry.applied,
            vec!["fresh"],
            "整批回滚后，单独重试前项必须被当成首次处理而不是重复"
        );
    }

    #[test]
    fn event_commit_is_atomic_with_snapshot() {
        // 守的是「先写 seen_event 再写快照，快照失败就永久丢数据」那个坑。
        let (mut s, _d) = tmp_store();
        let snap = SceneSnapshot {
            scene_seq: 3,
            player: crate::protocol::Transform {
                position: Vec3::new(1.0, 0.0, 0.0),
                yaw: 0.0,
            },
            characters: vec![],
        };
        let input = EventInput {
            event_id: "e1".into(),
            fingerprint: "fp".into(),
            snapshot: Some(snap.clone()),
            history: Vec::new(),
            frame: None,
        };
        let out = s.commit_events("g", &[input]).unwrap();
        assert_eq!(out.applied, vec!["e1"]);
        // 快照与去重记录一起生效
        assert_eq!(s.load_snapshot("g").unwrap().unwrap().scene_seq, 3);

        let again = s
            .commit_events(
                "g",
                &[EventInput {
                    event_id: "e1".into(),
                    fingerprint: "fp".into(),
                    snapshot: Some(snap),
                    history: Vec::new(),
                    frame: None,
                }],
            )
            .unwrap();
        assert_eq!(again.duplicates, vec!["e1"], "重试应认出去重记录");
    }

    #[test]
    fn conflict_leaves_existing_record_intact() {
        let (mut s, _d) = tmp_store();
        s.commit_events("g", &[ev("e1", "fp-a")]).unwrap();
        let err = s.commit_events("g", &[ev("e1", "fp-b")]).unwrap_err();
        assert!(matches!(err, StoreError::EventIdConflict { .. }));
        // 原来的记录不被破坏，原来的内容重试仍然是 Duplicate
        let again = s.commit_events("g", &[ev("e1", "fp-a")]).unwrap();
        assert_eq!(again.duplicates, vec!["e1"]);
    }

    #[test]
    fn old_schema_is_migrated_and_data_preserved() {
        // 守的正是 codex 指出的那条：旧库主键不对，新代码 ON CONFLICT 找不到约束就 500。
        let dir = tempfile::TempDir::new().expect("临时目录");
        // ⚠️ 必须用 `DB_FILE`（`garden.db`），不能写死旧名。
        //    写死的话 `Store::open` 打开的是 garden.db（新建的空库），
        //    手工造的那个「旧库」根本没人读，测试会变成「新库能迁移」的假绿。
        let db = dir.path().join(DB_FILE);

        // 手工造一个"旧版"库：command 表主键只有 command_id，user_version = 0
        {
            let conn = rusqlite::Connection::open(&db).expect("建旧库");
            conn.execute_batch(
                r#"
                CREATE TABLE command (
                    command_id   TEXT PRIMARY KEY,
                    scene_run_id TEXT NOT NULL,
                    reply_id     TEXT,
                    body_json    TEXT NOT NULL,
                    status       TEXT NOT NULL,
                    created_at   TEXT NOT NULL
                );
                INSERT INTO command (command_id, scene_run_id, reply_id, body_json, status, created_at)
                VALUES ('cmd-1', 'garden-old', 'fish::r1', '{}', 'pending', '2026-11-25T10:00:00+08:00');
                PRAGMA user_version = 0;
                "#,
            )
            .unwrap();
        }

        // 用新版打开：应该自动迁移
        let s = Store::open(dir.path()).expect("新版打开旧库");

        // 旧数据还在
        let pending = s.pending_commands("garden-old").unwrap();
        assert_eq!(pending.len(), 1, "旧指令不能丢");
        assert_eq!(pending[0].0, "cmd-1");
        assert_eq!(pending[0].1.as_deref(), Some("fish::r1"));

        // 新版主键生效：同一 command_id 在两个场景可以共存
        s.upsert_command("garden-a", "cmd-1", None, "{}").unwrap();
        s.upsert_command("garden-b", "cmd-1", None, "{}").unwrap();
        assert_eq!(s.pending_commands("garden-a").unwrap().len(), 1);
        assert_eq!(s.pending_commands("garden-b").unwrap().len(), 1);

        // 迁移后版本号已更新
        let version: i64 = s
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 6, "user_version 该升到 6");
        let has_rw_table: i64 = s
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'random_wake_state'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_rw_table, 1, "迁移后 random_wake_state 表必须存在");
    }

    #[test]
    fn migration_is_idempotent_across_reopens() {
        let dir = tempfile::TempDir::new().expect("临时目录");
        let path = dir.path().to_path_buf();

        {
            let s = Store::open(&path).expect("首次");
            s.upsert_command("g", "cmd-1", None, "{}").unwrap();
        }
        // 反复开关不能把数据搞丢，也不能报错
        for round in 0..3 {
            let s = Store::open(&path).unwrap_or_else(|e| panic!("第 {round} 次重开失败：{e}"));
            assert_eq!(
                s.pending_commands("g").unwrap().len(),
                1,
                "第 {round} 次重开后指令还在"
            );
        }
    }

    #[test]
    fn fresh_db_lands_on_latest_version() {        let (s, _d) = tmp_store();
        let version: i64 = s
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 6, "新库也要直接是 v6，不能停在旧版本");
        let has_rw_table: i64 = s
            .conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'random_wake_state'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_rw_table, 1, "新库 random_wake_state 表必须存在");
    }

    #[test]
    fn counter_is_monotonic_across_reopen() {
        // 重启后指令 ID 不能从头再来。
        let dir = tempfile::TempDir::new().expect("临时目录");
        let path = dir.path().to_path_buf();
        {
            let mut s = Store::open(&path).expect("打开");
            assert_eq!(s.next_counter("g", "command").unwrap(), 1);
            assert_eq!(s.next_counter("g", "command").unwrap(), 2);
        }
        // 关掉重开，模拟进程重启
        let mut s = Store::open(&path).expect("重开");
        assert_eq!(
            s.next_counter("g", "command").unwrap(),
            3,
            "重启后必须接着走，不能回到 1"
        );
        assert_eq!(s.counter("g", "command").unwrap(), 3);
    }

    #[test]
    fn receipts_are_per_caller_and_scene() {
        let (s, _d) = tmp_store();
        assert!(s.lookup_receipt("g", "fish", "r1").unwrap().is_none());
        s.save_receipt("g", "fish", "r1", "fp", "{\"ok\":1}")
            .unwrap();
        assert_eq!(
            s.lookup_receipt("g", "fish", "r1").unwrap(),
            Some(("fp".to_string(), "{\"ok\":1}".to_string()))
        );
        // 换角色就是另一条记录，不能串
        assert!(s.lookup_receipt("g", "cat", "r1").unwrap().is_none());
        // 换场景也是另一条
        assert!(s.lookup_receipt("g2", "fish", "r1").unwrap().is_none());
    }

    #[test]
    fn history_is_per_character_and_survives_ack() {
        let (s, _d) = tmp_store();
        s.push_history("g", "fish", 0, "e0", "\"a\"").unwrap();
        s.push_history("g", "fish", 1, "e1", "\"b\"").unwrap();
        s.push_history("g", "cat", 0, "e2", "\"c\"").unwrap();

        // ACK 只推游标
        s.set_host_acked_seq("g", "fish", 1).unwrap();
        assert_eq!(s.host_acked_seq("g", "fish").unwrap(), 1);

        // 历史还在，且只有自己的
        let fish = s.history("g", "fish", None, 10).unwrap();
        assert_eq!(fish.len(), 2, "ACK 不能删历史");
        let cat = s.history("g", "cat", None, 10).unwrap();
        assert_eq!(cat.len(), 1, "只该读到自己的");
        assert_eq!(cat[0].1, "e2");
    }

    #[test]
    fn acked_seq_never_goes_backwards() {
        let (s, _d) = tmp_store();
        s.set_host_acked_seq("g", "fish", 5).unwrap();
        s.set_host_acked_seq("g", "fish", 3).unwrap();
        assert_eq!(
            s.host_acked_seq("g", "fish").unwrap(),
            5,
            "乱序回执不能把游标退回去"
        );
    }

    #[test]
    fn seat_is_exclusive_but_reentrant_for_same_character() {
        let (s, _d) = tmp_store();
        assert!(s.try_occupy_seat("g", "seat-1", "fish").unwrap());
        assert!(
            s.try_occupy_seat("g", "seat-1", "fish").unwrap(),
            "同角色重复占座应幂等"
        );
        assert!(
            !s.try_occupy_seat("g", "seat-1", "cat").unwrap(),
            "别人占了应失败"
        );
        s.release_seat("g", "seat-1", "fish").unwrap();
        assert!(
            s.try_occupy_seat("g", "seat-1", "cat").unwrap(),
            "释放后应能占"
        );
    }

    #[test]
    fn asset_is_readable_only_by_allowed_character() {
        let (s, _d) = tmp_store();
        let meta = AssetMeta {
            asset_id: "a1".into(),
            kind: AssetKind::Image,
            bytes: 3,
            scene_run_id: "g".into(),
            allowed_characters: vec!["fish".into()],
            created_at: crate::protocol::now_rfc3339(),
        };
        s.put_asset(&meta, b"abc").unwrap();
        assert_eq!(s.get_asset("a1", Some("fish")).unwrap().1, b"abc");
        assert!(s.get_asset("a1", Some("cat")).is_err(), "无权限应报错");
    }

    #[test]
    fn pending_commands_survive_accepted_and_started_but_drop_after_terminal() {
        let (s, _d) = tmp_store();
        s.upsert_command("g", "c1", Some("r1"), "{}").unwrap();
        s.upsert_command("g", "c2", None, "{}").unwrap();
        assert_eq!(s.pending_commands("g").unwrap().len(), 2);

        // accepted / started 还没做完，必须继续挂起供重连回放。
        s.set_command_status("g", "c1", "accepted").unwrap();
        assert_eq!(
            s.pending_commands("g").unwrap().len(),
            2,
            "accepted 不能从挂起列表消失"
        );
        s.set_command_status("g", "c1", "started").unwrap();
        assert_eq!(
            s.pending_commands("g").unwrap().len(),
            2,
            "started 也不能消失"
        );

        // 终态才移除
        s.set_command_status("g", "c1", "done").unwrap();
        let left = s.pending_commands("g").unwrap();
        assert_eq!(left.len(), 1);
        assert_eq!(left[0].0, "c2");
    }

    #[test]
    fn command_reply_id_is_readable_before_removal() {
        // 守的是「先移除再查 replyId，结果拿不到」那个顺序 bug。
        let (s, _d) = tmp_store();
        s.upsert_command("g", "c1", Some("r1"), "{}").unwrap();
        assert_eq!(
            s.command_reply_id("g", "c1").unwrap().as_deref(),
            Some("r1")
        );
        s.upsert_command("g", "c2", None, "{}").unwrap();
        assert_eq!(s.command_reply_id("g", "c2").unwrap(), None);
        assert_eq!(s.command_reply_id("g", "nope").unwrap(), None);
    }

    #[test]
    fn replies_are_ordered_by_acceptance() {
        let (s, _d) = tmp_store();
        for (i, id) in ["r3", "r1", "r2"].iter().enumerate() {
            s.insert_reply(&Reply {
                reply_id: (*id).into(),
                character_id: "fish".into(),
                text: "hi".into(),
                voice_id: None,
                to: None,
                targets: vec![],
                state: ReplyState::Queued,
                chunks: vec![],
                order: i as u64,
                created_at: crate::protocol::now_rfc3339(),
            })
            .unwrap();
        }
        let queued = s.replies_in_state(ReplyState::Queued).unwrap();
        assert_eq!(
            queued
                .iter()
                .map(|r| r.reply_id.as_str())
                .collect::<Vec<_>>(),
            ["r3", "r1", "r2"]
        );
    }

    #[test]
    fn motion_search_filters_by_tag_and_posture() {
        let (s, _d) = tmp_store();
        let mk = |id: &str, tag: &str, p: Posture| MotionIndexEntry {
            motion_asset_id: id.into(),
            prompt: format!("{tag} action"),
            tags: vec![tag.to_string()],
            posture: p,
            source_skeleton: "soma77".into(),
            duration_ms: 2000,
            model_config: None,
            created_at: crate::protocol::now_rfc3339(),
        };
        s.insert_motion(&mk("m1", "wave", Posture::Standing))
            .unwrap();
        s.insert_motion(&mk("m2", "sit_down", Posture::Sitting))
            .unwrap();
        let waves = s.find_motions(&["wave".into()], None, 10).unwrap();
        assert_eq!(waves.len(), 1);
        assert_eq!(waves[0].motion_asset_id, "m1");
        let sitting = s.find_motions(&[], Some(Posture::Sitting), 10).unwrap();
        assert_eq!(sitting.len(), 1);
        assert_eq!(sitting[0].motion_asset_id, "m2");
    }

    /// 牌桌整局存进去再读回来，必须一模一样（阶段 B，2026-12-14）。
    ///
    /// # 这条守的是什么
    ///
    /// 「打一半关控制台、明天接着打」——任务书明确要求牌局落盘。
    /// 不落盘的表现是：重开控制台后牌桌回到 `Waiting`，而 AI 那边
    /// **还记得自己手上有什么牌**，于是它按旧牌出，被裁判判非法，双方都懵。
    ///
    /// 所以这条测的不是「序列化能跑」，而是「重启后同一批手牌还在」。
    #[test]
    fn card_table_survives_a_reopen() {
        let (s, d) = tmp_store();
        let mut t = crate::cards::CardTable::new("garden-cards");
        // 三把椅子坐满 ⇒ 自动发牌
        let seats = vec![
            ("card-seat-1".to_string(), Some("near".to_string())),
            ("card-seat-2".to_string(), Some("mid".to_string())),
            ("card-seat-3".to_string(), Some("far".to_string())),
        ];
        assert!(t.try_start_at(&seats, 1000), "三椅坐满该自动开局");
        let before = t.view_for("near", 2000);
        assert_eq!(before.hand.len(), 17, "开局每人 17 张");

        s.save_card_table("garden-cards", &t).expect("落盘该成功");
        drop(s);
        drop(t);

        // 「重启」：同一个 data_dir 重新打开
        let s2 = Store::open(d.path()).expect("重开库");
        let restored = s2
            .load_card_table("garden-cards")
            .expect("读牌桌不该报错")
            .expect("牌桌必须还在");
        let after = restored.view_for("near", 2000);

        assert_eq!(
            after.hand, before.hand,
            "重启后手牌必须一模一样（丢了就是白打半小时）"
        );
        assert_eq!(after.phase, before.phase, "阶段也要恢复");
        assert_eq!(after.turn, before.turn, "轮到谁也要恢复");
        assert_eq!(after.multiplier, before.multiplier);
        assert_eq!(after.seats.len(), 3);
    }

    /// 没开过牌局 ⇒ `Ok(None)`，不是错误。
    ///
    /// 把「没有」当成错误会让「第一次读牌桌」直接 500，而它其实完全正常。
    #[test]
    fn missing_card_table_reads_as_none_not_an_error() {
        let (s, _d) = tmp_store();
        let got = s.load_card_table("never-played").expect("不该报错");
        assert!(got.is_none(), "没开过牌局该是 None");
    }

    /// 库里那一行被改坏 ⇒ **报错**，不许当成「没有牌局」。
    ///
    /// ⚠️ 这条是关键判据：静默当 None 的后果是一局进行中的牌凭空消失，
    ///    而且看起来像"这局从来没开过"—— 排查时根本找不到方向。
    #[test]
    fn corrupt_card_table_row_is_reported_not_silently_dropped() {
        let (s, _d) = tmp_store();
        s.conn
            .execute(
                "INSERT INTO card_table (scene_run_id, state_json, phase, round_no, updated_at)
                 VALUES ('bad', '{ this is not json', 'playing', 1, '2026-12-14T00:00:00+08:00')",
                [],
            )
            .unwrap();
        let err = s
            .load_card_table("bad")
            .expect_err("坏行必须报错，不能当成没有牌局");
        let msg = err.to_string();
        assert!(msg.contains("解析失败"), "原因要说清是解析失败：{msg}");
    }

    /// 同一场再存一次是**覆盖**，不是追加两行。
    ///
    /// 主键 `scene_run_id`。漏了唯一约束的话，每次出牌都插一行，
    /// 读的时候拿到哪一行全看运气。
    #[test]
    fn saving_the_same_scene_twice_overwrites() {
        let (s, _d) = tmp_store();
        let mut t = crate::cards::CardTable::new("g");
        s.save_card_table("g", &t).unwrap();
        // 再存一次（模拟又过了一轮）
        t.reset_to_waiting();
        s.save_card_table("g", &t).unwrap();
        let n: i64 = s
            .conn
            .query_row(
                "SELECT COUNT(*) FROM card_table WHERE scene_run_id = 'g'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(n, 1, "同一场只能有一行");
    }

    #[test]
    fn snapshot_roundtrips() {
        let (s, _d) = tmp_store();
        let snap = SceneSnapshot {
            scene_seq: 7,
            player: crate::protocol::Transform {
                position: Vec3::new(1.0, 0.0, 2.0),
                yaw: 90.0,
            },
            characters: vec![CharacterState {
                character_id: "fish".into(),
                present: true,
                transform: crate::protocol::Transform {
                    position: Vec3::new(2.0, 0.0, 3.0),
                    yaw: 0.0,
                },
                posture: Posture::Standing,
                seat_id: None,
                playing_reply_id: None,
            }],
        };
        s.save_snapshot("g", &snap).unwrap();
        assert_eq!(s.load_snapshot("g").unwrap().unwrap(), snap);
    }

    #[test]
    fn chunks_survive_reply_update() {
        let (s, _d) = tmp_store();
        s.insert_reply(&Reply {
            reply_id: "r1".into(),
            character_id: "fish".into(),
            text: "hello".into(),
            voice_id: None,
            to: None,
            targets: vec![],
            state: ReplyState::Queued,
            chunks: vec![],
            order: 1,
            created_at: crate::protocol::now_rfc3339(),
        })
        .unwrap();
        let chunks = vec![AudioChunk {
            chunk_index: 0,
            asset_id: "a1".into(),
            duration_ms: 500,
        }];
        s.update_reply("r1", ReplyState::Ready, &chunks).unwrap();
        let ready = s.replies_in_state(ReplyState::Ready).unwrap();
        assert_eq!(ready[0].chunks, chunks);
    }

    #[test]
    fn reply_targets_persist_and_roundtrip() {
        // 2026-12-23 审查 M2：structured targets 与 to 一并持久化、读回一致。
        let (s, _d) = tmp_store();
        s.insert_reply(&Reply {
            reply_id: "r-multi".into(),
            character_id: "fish".into(),
            text: "hello".into(),
            voice_id: None,
            to: Some("fish,antigravity".into()),
            targets: vec!["fish".into(), "antigravity".into()],
            state: ReplyState::Queued,
            chunks: vec![],
            order: 1,
            created_at: crate::protocol::now_rfc3339(),
        })
        .unwrap();
        let queued = s.replies_in_state(ReplyState::Queued).unwrap();
        assert_eq!(queued[0].targets, vec!["fish".to_string(), "antigravity".to_string()]);
        assert_eq!(queued[0].to.as_deref(), Some("fish,antigravity"), "旧 to 字段保留");
    }

    // ── 旧数据清理 ────────────────────────────────────────────────────

    fn count_rows(s: &Store, table: &str) -> i64 {
        s.conn
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            .unwrap()
    }

    #[test]
    fn prune_keeps_the_newest_seen_events_and_drops_the_rest() {
        let (mut s, _d) = tmp_store();
        // 写 200 条，超过下限 64。
        for i in 0..200 {
            s.commit_events("g", &[ev(&format!("e{i}"), &format!("fp{i}"))])
                .unwrap();
        }
        assert_eq!(count_rows(&s, "seen_event"), 200);

        let (deleted, _) = s.prune(100, 100).unwrap();
        assert_eq!(deleted, 100, "该正好删掉多出来的 100 条");
        assert_eq!(count_rows(&s, "seen_event"), 100);

        // 关键：留下的是**最新的**。最近那条必须还在，最早那条必须没了。
        let recent = s.commit_events("g", &[ev("e199", "fp199")]).unwrap();
        assert!(
            recent.duplicates.len() == 1,
            "最新的 e199 该还在，重发应被认成重复"
        );
        let oldest = s.commit_events("g", &[ev("e0", "fp0")]).unwrap();
        assert_eq!(
            oldest.applied,
            vec!["e0"],
            "最早的 e0 已被清掉，同 ID 再来应算新事件"
        );
    }

    #[test]
    fn prune_never_deletes_unacked_history() {
        let (s, _d) = tmp_store();
        // 写 200 条历史，只回执到第 150 条。
        for i in 1..=200u64 {
            s.push_history("g", "fish", i, &format!("h{i}"), r#"{"kind":"heard"}"#)
                .unwrap();
        }
        s.set_host_acked_seq("g", "fish", 150).unwrap();

        // 留最近 100 条。删的是「已回执 且 落在 200-100=100 之前」的部分，
        // 即 1..=100 这 100 条。
        let (_, deleted) = s.prune(1000, 100).unwrap();
        assert_eq!(deleted, 100, "该删掉 1..=100 这 100 条已回执的旧历史");

        // 未回执的 151..=200 一条都不能少。
        let unacked = s.history("g", "fish", Some(151), 1000).unwrap();
        assert_eq!(unacked.len(), 50, "未回执的 50 条必须全在");

        // 总共留 101..=200 这 100 条。
        let all = s.history("g", "fish", Some(1), 1000).unwrap();
        assert_eq!(all.len(), 100);
        assert_eq!(all[0].0, 101, "留下的是 101..=200");
    }

    #[test]
    fn prune_uses_per_character_thresholds() {
        // 守的是「拿全局 MAX 当阈值」那个坑：两个角色 seq 各自独立，
        // 拿全局最大值当阈值会把量少的那个角色的历史全删光。
        let (s, _d) = tmp_store();
        for i in 1..=200u64 {
            s.push_history("g", "a", i, &format!("a{i}"), r#"{"k":1}"#)
                .unwrap();
        }
        for i in 1..=500u64 {
            s.push_history("g", "b", i, &format!("b{i}"), r#"{"k":1}"#)
                .unwrap();
        }
        s.set_host_acked_seq("g", "a", 200).unwrap();
        s.set_host_acked_seq("g", "b", 500).unwrap();

        s.prune(1000, 100).unwrap();

        let rows_a = s.history("g", "a", Some(1), 1000).unwrap();
        assert_eq!(rows_a.len(), 100, "a 该留 100 条");
        assert_eq!(rows_a[0].0, 101, "留的是最新的 101..=200");

        let rows_b = s.history("g", "b", Some(1), 1000).unwrap();
        assert_eq!(rows_b.len(), 100, "b 也该留 100 条");
        assert_eq!(rows_b[0].0, 401, "留的是最新的 401..=500");
    }

    #[test]
    fn prune_clamps_zero_to_a_floor_instead_of_wiping_everything() {
        // keep = 0 如果照字面执行就是「全清」，会把去重和历史一起抹掉。
        let (mut s, _d) = tmp_store();
        for i in 0..200 {
            s.commit_events("g", &[ev(&format!("e{i}"), &format!("fp{i}"))])
                .unwrap();
        }
        let (deleted, _) = s.prune(0, 0).unwrap();
        assert_eq!(
            count_rows(&s, "seen_event"),
            64,
            "0 该被夹到下限 64，不是全清"
        );
        assert_eq!(deleted, 136);
    }
}
