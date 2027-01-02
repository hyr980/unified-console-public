use rusqlite::Connection;

use crate::error::Result;

pub fn configure(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "
        PRAGMA journal_mode=WAL;
        PRAGMA synchronous=NORMAL;
        PRAGMA foreign_keys=ON;
        PRAGMA secure_delete=ON;
        PRAGMA busy_timeout=15000;
        ",
    )?;
    Ok(())
}

pub fn init_core(conn: &Connection) -> Result<()> {
    configure(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS allocator_state (
            id INTEGER PRIMARY KEY CHECK (id = 1),
            hwm_established INTEGER NOT NULL,
            issued_total INTEGER NOT NULL,
            next_internal_id INTEGER NOT NULL,
            store_id TEXT NOT NULL DEFAULT ''
        );

        CREATE TABLE IF NOT EXISTS allocator_mirror (
            minute_key TEXT PRIMARY KEY,
            last_seq INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS issued_ids (
            internal_id INTEGER PRIMARY KEY,
            display_id TEXT NOT NULL,
            prefix TEXT NOT NULL,
            minute_key TEXT NOT NULL,
            seq INTEGER NOT NULL,
            issued_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS content_objects (
            internal_id INTEGER PRIMARY KEY,
            display_id TEXT NOT NULL UNIQUE,
            prefix TEXT NOT NULL,
            body TEXT,
            heat REAL NOT NULL DEFAULT 0,
            deleted INTEGER NOT NULL DEFAULT 0,
            forgotten INTEGER NOT NULL DEFAULT 0,
            current_version_internal_id INTEGER,
            content_revision INTEGER NOT NULL DEFAULT 0,
            event_time_ms INTEGER,
            created_at_ms INTEGER NOT NULL,
            modified_at_ms INTEGER NOT NULL,
            original_created_at_ms INTEGER,
            original_created_source TEXT,
            original_created_quality TEXT,
            earliest_create_audit_ms INTEGER,
            earliest_create_audit_source TEXT,
            earliest_create_audit_quality TEXT,
            earliest_traceable_version_ms INTEGER,
            earliest_traceable_version_source TEXT,
            earliest_traceable_version_quality TEXT,
            reliable_index_time_ms INTEGER,
            reliable_index_source TEXT,
            reliable_index_quality TEXT,
            sort_modified_at_ms INTEGER,
            sort_modified_source TEXT,
            sort_modified_quality TEXT,
            migration_time_ms INTEGER,
            migration_time_source TEXT,
            migration_time_quality TEXT
        );

        CREATE TABLE IF NOT EXISTS display_aliases (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            internal_id INTEGER NOT NULL,
            old_display_id TEXT NOT NULL UNIQUE,
            new_display_id TEXT NOT NULL,
            changed_at_ms INTEGER NOT NULL,
            reason TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS commits (
            internal_id INTEGER PRIMARY KEY,
            display_id TEXT NOT NULL UNIQUE,
            created_at_ms INTEGER NOT NULL,
            note TEXT,
            undone INTEGER NOT NULL DEFAULT 0
        );

        CREATE TABLE IF NOT EXISTS versions (
            internal_id INTEGER PRIMARY KEY,
            display_id TEXT NOT NULL UNIQUE,
            object_internal_id INTEGER NOT NULL,
            version_no INTEGER NOT NULL,
            body TEXT,
            created_at_ms INTEGER NOT NULL,
            commit_internal_id INTEGER NOT NULL,
            event_time_ms INTEGER
        );

        CREATE TABLE IF NOT EXISTS commit_items (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            commit_internal_id INTEGER NOT NULL,
            object_internal_id INTEGER NOT NULL,
            version_internal_id INTEGER NOT NULL,
            previous_version_internal_id INTEGER,
            previous_body TEXT,
            previous_deleted INTEGER NOT NULL DEFAULT 0,
            created_object INTEGER NOT NULL DEFAULT 0,
            revision_after INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS sources (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            object_internal_id INTEGER,
            commit_internal_id INTEGER,
            source_kind TEXT NOT NULL,
            source_ref TEXT NOT NULL,
            note TEXT,
            created_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS task_credentials (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            commit_internal_id INTEGER,
            object_internal_id INTEGER,
            task_id TEXT NOT NULL,
            actor TEXT NOT NULL,
            credential TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS read_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            object_internal_id INTEGER NOT NULL,
            read_at_ms INTEGER NOT NULL,
            reader TEXT
        );

        CREATE TABLE IF NOT EXISTS forget_records (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            object_internal_id INTEGER NOT NULL UNIQUE,
            display_id_at_forget TEXT NOT NULL,
            authorized_by TEXT NOT NULL,
            forgotten_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS cross_db_pending (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            commit_internal_id INTEGER,
            target_db TEXT NOT NULL,
            status TEXT NOT NULL,
            payload_ref TEXT,
            updated_at_ms INTEGER NOT NULL
        );

        CREATE TABLE IF NOT EXISTS import_records (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            job_id INTEGER,
            source_db TEXT,
            started_at_ms INTEGER,
            finished_at_ms INTEGER,
            status TEXT,
            provenance TEXT,
            note TEXT
        );

        CREATE TABLE IF NOT EXISTS migration_jobs (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            job_kind TEXT NOT NULL,
            status TEXT NOT NULL,
            created_at_ms INTEGER,
            updated_at_ms INTEGER,
            detail TEXT
        );

        CREATE TABLE IF NOT EXISTS provenance (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            object_internal_id INTEGER,
            origin_db TEXT,
            origin_kind TEXT,
            origin_ref TEXT,
            recorded_at_ms INTEGER,
            detail TEXT
        );

        CREATE TABLE IF NOT EXISTS utterance_origin (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            transcript_internal_id INTEGER,
            classification TEXT NOT NULL CHECK (
                classification IN (
                    'explicit_source',
                    'unknown_purpose',
                    'actual_speech',
                    'machine_injection'
                )
            ),
            source_label TEXT,
            recorded_at_ms INTEGER
        );

        CREATE INDEX IF NOT EXISTS idx_utterance_origin_transcript_internal_id
            ON utterance_origin(transcript_internal_id);

        CREATE TABLE IF NOT EXISTS offline_id_map (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            source_db TEXT NOT NULL,
            item_type TEXT NOT NULL,
            member TEXT NOT NULL DEFAULT '',
            workspace TEXT NOT NULL DEFAULT '',
            old_id TEXT NOT NULL,
            new_internal_id INTEGER,
            new_display_id TEXT,
            UNIQUE (source_db, item_type, member, workspace, old_id)
        );
        "#,
    )?;
    // 兼容早先已创建的表结构（补列 store_id）
    let has_store_id: bool = {
        let mut stmt = conn.prepare("PRAGMA table_info(allocator_state)")?;
        let cols: Vec<String> = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        cols.iter().any(|c| c == "store_id")
    };
    if !has_store_id {
        conn.execute(
            "ALTER TABLE allocator_state ADD COLUMN store_id TEXT NOT NULL DEFAULT ''",
            [],
        )?;
    }
    // 第二阶段：兼容补齐 cross_db_pending 幂等补写列
    let pending_cols: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(cross_db_pending)")?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        cols
    };
    let ensure_pending_col = |name: &str, def: &str| -> Result<()> {
        if !pending_cols.iter().any(|c| c == name) {
            conn.execute(
                &format!("ALTER TABLE cross_db_pending ADD COLUMN {name} {def}"),
                [],
            )?;
        }
        Ok(())
    };
    ensure_pending_col("idempotency_key", "TEXT")?;
    ensure_pending_col("op_kind", "TEXT NOT NULL DEFAULT ''")?;
    ensure_pending_col("object_internal_id", "INTEGER")?;
    ensure_pending_col("payload_body", "TEXT")?;
    ensure_pending_col("payload_meta", "TEXT")?;
    ensure_pending_col("attempts", "INTEGER NOT NULL DEFAULT 0")?;
    ensure_pending_col("last_error", "TEXT")?;
    conn.execute(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_cross_db_pending_idem
         ON cross_db_pending(idempotency_key)
         WHERE idempotency_key IS NOT NULL",
        [],
    )?;

    // 第三阶段（合成范围）：层级归属、情景证据、主题事件关联。
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS memory_layer_scope (
            object_internal_id INTEGER PRIMARY KEY,
            layer TEXT NOT NULL,
            member TEXT NOT NULL,
            workspace TEXT NOT NULL DEFAULT '',
            updated_at_ms INTEGER NOT NULL
        );
        CREATE TABLE IF NOT EXISTS episodic_evidence (
            episode_internal_id INTEGER NOT NULL,
            transcript_internal_id INTEGER NOT NULL,
            linked_at_ms INTEGER NOT NULL,
            PRIMARY KEY (episode_internal_id, transcript_internal_id)
        );
        CREATE TABLE IF NOT EXISTS topic_event_links (
            event_internal_id INTEGER PRIMARY KEY,
            topic_internal_id INTEGER NOT NULL,
            linked_at_ms INTEGER NOT NULL
        );",
    )?;

    // R2 #187：合成迁移稳定幂等键的预留状态（与 offline_id_map 同一组键列）。
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS migration_source_keys (
            source_db TEXT NOT NULL,
            item_type TEXT NOT NULL,
            member TEXT NOT NULL DEFAULT '',
            workspace TEXT NOT NULL DEFAULT '',
            old_id TEXT NOT NULL,
            kind TEXT NOT NULL,
            content_fingerprint TEXT NOT NULL,
            reserved_internal_id INTEGER NOT NULL,
            reserved_display_id TEXT NOT NULL,
            version_internal_id INTEGER,
            version_display_id TEXT,
            commit_internal_id INTEGER,
            commit_display_id TEXT,
            state TEXT NOT NULL,
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (source_db, item_type, member, workspace, old_id)
        );",
    )?;

    conn.execute(
        "INSERT OR IGNORE INTO allocator_state (id, hwm_established, issued_total, next_internal_id, store_id)
         VALUES (1, 0, 0, 1, '')",
        [],
    )?;
    // R2 migration projection is keyed by source for audit, but online
    // scope/thermal checks look up target IDs. Add the covering index once at
    // open for already-migrated stores, never during a graph/read request.
    let has_read_projection: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='lane4_read_projection')",
        [], |r| r.get(0),
    )?;
    if has_read_projection {
        conn.execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_lane4_read_projection_target_kind_state
             ON lane4_read_projection(target_internal_id,projection_kind,state);"
        )?;
    }
    crate::effective_time::init_core(conn)?;
    Ok(())
}

pub fn init_transcript(conn: &Connection) -> Result<()> {
    configure(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS transcript_entries (
            internal_id INTEGER PRIMARY KEY,
            display_id TEXT UNIQUE,
            body TEXT,
            event_time_ms INTEGER,
            created_at_ms INTEGER,
            modified_at_ms INTEGER,
            origin_classification TEXT CHECK (
                origin_classification IS NULL OR origin_classification IN (
                    'explicit_source',
                    'unknown_purpose',
                    'actual_speech',
                    'machine_injection'
                )
            ),
            capture_mode TEXT NOT NULL DEFAULT 'active' CHECK (
                capture_mode IN ('active', 'raw')
            ),
            source_label TEXT,
            forgotten INTEGER NOT NULL DEFAULT 0
        );
        "#,
    )?;
    let tx_cols: Vec<String> = {
        let mut stmt = conn.prepare("PRAGMA table_info(transcript_entries)")?;
        let cols = stmt
            .query_map([], |row| row.get::<_, String>(1))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        cols
    };
    if !tx_cols.iter().any(|c| c == "capture_mode") {
        conn.execute(
            "ALTER TABLE transcript_entries ADD COLUMN capture_mode TEXT NOT NULL DEFAULT 'active'",
            [],
        )?;
    }
    if !tx_cols.iter().any(|c| c == "source_label") {
        conn.execute(
            "ALTER TABLE transcript_entries ADD COLUMN source_label TEXT",
            [],
        )?;
    }
    if !tx_cols.iter().any(|c| c == "forgotten") {
        conn.execute(
            "ALTER TABLE transcript_entries ADD COLUMN forgotten INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    // 正式采集接口的合成结构：来源身份字段与“提交确认后才前移”的 cursor。
    conn.execute_batch(
        "CREATE TABLE IF NOT EXISTS formal_capture_sources (
            transcript_internal_id INTEGER PRIMARY KEY,
            display_id TEXT NOT NULL,
            host TEXT NOT NULL,
            member TEXT NOT NULL,
            workspace TEXT NOT NULL,
            session_id TEXT NOT NULL,
            source_uid TEXT NOT NULL,
            role TEXT NOT NULL,
            sequence INTEGER,
            source_offset INTEGER,
            source_version TEXT NOT NULL,
            source_status TEXT NOT NULL CHECK (source_status IN ('active','superseded','deleted','truncated')),
            event_time_ms INTEGER,
            time_source TEXT,
            body_hash TEXT NOT NULL,
            recorded_at_ms INTEGER NOT NULL,
            UNIQUE (host, member, workspace, session_id, source_uid, source_version)
        );
        CREATE TABLE IF NOT EXISTS capture_cursors (
            host TEXT NOT NULL,
            member TEXT NOT NULL,
            workspace TEXT NOT NULL,
            session_id TEXT NOT NULL,
            committed_offset INTEGER,
            pending_offset INTEGER,
            updated_at_ms INTEGER NOT NULL,
            PRIMARY KEY (host, member, workspace, session_id)
        );
        CREATE TABLE IF NOT EXISTS formal_capture_outbox (
            transcript_internal_id INTEGER PRIMARY KEY,
            host TEXT NOT NULL,
            member TEXT NOT NULL,
            workspace TEXT NOT NULL,
            session_id TEXT NOT NULL,
            origin_classification TEXT NOT NULL,
            source_label TEXT,
            status TEXT NOT NULL CHECK (status IN ('pending','applied')),
            created_at_ms INTEGER NOT NULL,
            updated_at_ms INTEGER NOT NULL
        );",
    )?;
    crate::effective_time::init_transcript(conn)?;
    Ok(())
}

pub fn init_runtime(conn: &Connection) -> Result<()> {
    configure(conn)?;
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS runtime_kv (
            key TEXT PRIMARY KEY,
            value TEXT,
            updated_at_ms INTEGER
        );
        CREATE TABLE IF NOT EXISTS debug_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            created_at_ms INTEGER,
            message TEXT
        );
        "#,
    )?;
    Ok(())
}


