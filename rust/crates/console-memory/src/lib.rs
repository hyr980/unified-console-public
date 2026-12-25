// 批量补向量 / 重建索引缓存（正本 `lib/backfill.mjs` + `index.mjs` 的 /embed/backfill、/reload）
pub mod attachments;
pub mod backfill;
pub mod buckets;
pub mod budget;
pub mod buffer;
// 云同步（正本 lib/cloudsync.mjs）—— /cloudsync/*
pub mod cloudsync;
pub mod consolidate;
pub mod db;
pub mod db_admin;
pub mod domain;
pub mod item_history;
pub mod emotion;
pub mod emotion_engine;
pub mod encoder;
pub mod embedding_migration;
pub mod episodic;
pub mod episodic_draft;
// 热度与遗忘曲线（正本 `lib/heat.mjs`）—— /heat、/forgetting
pub mod exports;
pub mod find;
pub mod heat;
pub mod http_api;
pub mod inject;
// 与 Node 对齐的 JS 语义小工具（日期格式、Number()、padStart）—— 只读接口用
pub mod jscompat;
pub mod lifecycle;
// 变更审计（正本 lib/audit.mjs）与 /remember 判重语义（正本 lib/remember.mjs）2026-12-14 补
pub mod audit;
pub mod remember;
// 多维度检索（正本 `lib/multi.mjs` + `hybrid.mjs` + `factindex.mjs`）—— /multi
pub mod listing;
pub mod marvis;
pub mod multi;
// 系统通知（正本 `lib/protocol/tasks.mjs` 的 agent_notices 那一段）—— /notices/*
pub mod notices;
pub mod pending;
pub mod pool;
pub mod readonly;
pub mod recall_config;
pub mod recall_host_settings;
// 维护提醒（正本 `lib/remind.mjs`）—— /remind
pub mod remind;
// 真删／分类试算／域同步（正本 index.mjs + lib/items.mjs / lib/remember.mjs / lib/domain.mjs）
pub mod removal;
// 真删／分类试算／域同步（正本 `index.mjs` + `lib/items.mjs` / `lib/remember.mjs` / `lib/domain.mjs`）
// SHA-256（只为 `text_hash` 用；见文件头说明为什么不加 sha2 依赖）
pub mod resident;
pub mod scheduler;
pub mod sha256;
// 冻结快照（正本 `lib/protocol/snapshot.mjs` + `lib/protocol/visibility.mjs`）—— /snapshot
pub mod snapshot;
pub mod statsmod;
pub mod static_categories;
pub mod stale;
pub mod static_merge;
pub mod tasks;
// 对话原话库（transcript.db）与 Claude Auto-Dream 式增量提炼（extract）
pub mod transcript;
// 工具调用留痕 + 工具经验候选（正本 `lib/toolcalls.mjs` + `lib/lessons.mjs`）
pub mod toolcalls;
pub mod treeview;
pub mod unified_recall;
pub mod uptime;
pub mod vector;
