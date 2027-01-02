//! Unified Console 记忆系统 2.0 —— 第一/二阶段可编译存储内核。
//!
//! 依据 `docs/memory-2.0/PLAN.md` 与 `docs/memory-2.0/CONTRACT.md`（R2 定稿）。
//! 本 crate 不接入日用宿主，不读取旧 `mem.db`、旧 `transcript.db` 或快照。
//! 数据根由调用方传入，应当是隔离目录。

extern crate self as console_memory_v2;

mod alloc;
mod error;
mod capture;
mod migration;
mod phase3;
mod phase2;
mod schema;
mod store;
mod workspace_path;
mod effective_time;

pub use alloc::{format_display_id, parse_display_id, Clock, IssuedId, Prefix, SystemClock};
pub use capture::{CaptureCursor, FormalCaptureInput, FormalCaptureOutcome, SourceStatus};
pub use phase3::{EmotionRecord, MemoryLayer, RecallHit, RecallQuery, Temperature, EMOTION_DB_FILE};
pub use error::{MemoryError, Result};
pub use phase2::{
    resolve_sort_time, CaptureMode, ImportRecordEntry, MigrationJobRecord, OfflineIdMapping,
    OutboxReconcileReport, PayloadExclusionKind, ResolvedSortTime, SortTimeCandidate,
    SortTimeInputs, SortTimeTier, SyntheticObjectMigrationInput,
    SyntheticTranscriptMigrationInput, TimeQuality, TranscriptCaptureInput, TranscriptEntry,
    UtteranceOrigin, FORMAL_ACTIVATION_BEIJING_MS,
};
pub use store::{
    BatchOp, CommitOutcome, ConflictReport, ContentObject, ExportedObject, ForgetAuthorization,
    MemoryStore, SourceInput, StoreDiagnostics, TaskCredentialInput, UndoOutcome, VersionRecord,
    WriteContext,
};

/// 独立发号高水位文件名。它不在 core.db 内，业务事务回滚或 core.db 被恢复时不会一起回退。
pub const HIGHWATER_FILE: &str = "id-highwater.db";
/// 独立发号见证库文件名。建立后缺失或损坏必须停号。
pub const WITNESS_FILE: &str = "id-witness.db";
/// 外部单调锚点目录的环境变量覆盖项（必须位于可回滚数据根之外）。
pub const ANCHOR_DIR_ENV: &str = "UC_MEMORY_V2_ANCHOR_DIR";
pub const CORE_FILE: &str = "core.db";
pub const TRANSCRIPT_FILE: &str = "transcript.db";
pub const RUNTIME_FILE: &str = "runtime.db";
pub const EMOTION_DIR: &str = "emotion";

pub mod recall_ext;
pub mod phase4;
pub mod compat;
pub mod lane1_vector_model;
pub mod lane1_topic_event;
pub mod lane1_resident_budget;
pub mod lane1_transcript_search;
pub mod lane1_full_recall;
pub mod lane2_maint;
pub mod lane2_workspace_chain;
pub mod lane2_auto_handover;
pub mod lane2_service_support;
pub mod lane4_json;
pub mod lane4_legacy_migration;
pub mod lane4_category_projection;
pub mod lane4_host_capture;
pub mod recall_service_scope;
pub mod zstd_frames;
pub mod host_capture_adapter;
pub mod lane_onnx;
pub mod offline_migrate;

pub mod st_semantic_guard;

mod native_history;
pub use native_history::VerifiedHistoryRow;
