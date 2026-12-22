//! Session injection selection & identity-scoped content version fingerprint.
//! Matches `backend/memory/service/lib/protocol/inject.mjs` & `lib/injectmeta.mjs`:
//!   - Permanent tier (`pinned=1 || inject_kind='always'`) filtered by `visible_to_agent`
//!   - Competing tier is SHARED across agents (author_id does NOT filter competing tier; only explicit `agent_key` does)
//!   - `inject_version` SHA-1 (12 hex chars) hashes ONLY visible content (never heat/timestamps/read_count)
//!   - Handover items live in `handover.db` and NEVER enter `/inject`!

use crate::buckets::{self, canonical_agent, DEFAULT_INJECT_BUDGET};
use crate::db::MemoryPaths;
use chrono::Utc;
use console_shared::address::address_template;
use rusqlite::Connection;
use serde_json::{json, Value};
use sha1::{Digest, Sha1};
use std::collections::BTreeMap;

/// Built-in, read-only shared opening prompt compiled directly from Git (`prompts/opening.md`).
/// Always injected at the top of the permanent layer for every agent and excluded from inject budget.
pub const BUILTIN_OPENING_PROMPT: &str = include_str!("../../../../prompts/opening.md");
pub const BUILTIN_OPENING_SOURCE: &str = "prompts/opening.md";

#[derive(Debug, Clone)]
pub struct CandidateItem {
    pub id: i64,
    pub title: String,
    pub summary: String,
    pub summary_head: String,
    pub body: String,
    pub category: String,
    pub track: String,
    pub pinned: i64,
    pub inject_kind: String,
    pub importance: i64,
    pub agent_key: String,
    pub author_id: String,
    pub stability: f64,
    pub last_review: i64,
    pub read_count: i64,
    pub verified_at: i64,
}

/// Exact visibility rule for permanent tier items (2026-11-18 production isolation fix):
///   1. Explicit `agent_key` non-empty -> only that agent
///   2. Empty `agent_key` + non-empty `author_id` -> only that author
///   3. Empty `agent_key` + empty `author_id` -> true shared item
pub fn visible_to_agent(agent_key: &str, author_id: &str, ctx_agent_id: &str) -> bool {
    if !agent_key.is_empty() {
        return agent_key == ctx_agent_id;
    }
    if !author_id.is_empty() {
        return author_id == ctx_agent_id;
    }
    true
}

pub fn load_inject_candidates(db: &Connection) -> Vec<CandidateItem> {
    let sql = r#"
        SELECT i.id, i.title, COALESCE(i.summary,''), COALESCE(i.summary_head,''), COALESCE(i.body,''),
               i.category, COALESCE(i.track,'agent'), COALESCE(i.pinned,0), COALESCE(i.inject_kind,'none'),
               COALESCE(i.importance,3), COALESCE(i.agent_key,''), COALESCE(i.author_id,''),
               COALESCE(h.stability,0), COALESCE(h.last_review,0), COALESCE(i.read_count,0), COALESCE(i.verified_at,0)
        FROM items i
        LEFT JOIN heat h ON h.item_id = i.id
        WHERE i.status = 'active' AND COALESCE(i.domain,'memory') = 'memory'
        ORDER BY i.id ASC
    "#;
    let Ok(mut stmt) = db.prepare(sql) else {
        return Vec::new();
    };
    stmt.query_map([], |r| {
        Ok(CandidateItem {
            id: r.get(0)?,
            title: r.get(1)?,
            summary: r.get(2)?,
            summary_head: r.get(3)?,
            body: r.get(4)?,
            category: r.get(5)?,
            track: r.get(6)?,
            pinned: r.get(7)?,
            inject_kind: r.get(8)?,
            importance: r.get(9)?,
            agent_key: r.get(10)?,
            author_id: r.get(11)?,
            stability: r.get(12)?,
            last_review: r.get(13)?,
            read_count: r.get(14)?,
            verified_at: r.get(15)?,
        })
    })
    .map(|rows| rows.flatten().collect())
    .unwrap_or_default()
}

/// Content-only 12-char hex SHA-1 version fingerprint scoped strictly to `agent_id`.
pub fn inject_version(db: &Connection, paths: &MemoryPaths, agent_id: &str) -> String {
    let who = canonical_agent(Some(agent_id));
    let mut h = Sha1::new();

    // Include compiled-in opening prompt (rendered with user address) so Git or address updates trigger reinject.
    let builtin = address_template(&paths.data_root, BUILTIN_OPENING_PROMPT.trim());
    h.update(format!("builtin-opening|{}\n", builtin).as_bytes());

    let sql = r#"
        SELECT id, COALESCE(summary_head,''), COALESCE(body,''), COALESCE(importance,3),
               COALESCE(inject_kind,'none'), COALESCE(pinned,0), COALESCE(agent_key,''), COALESCE(author_id,'')
        FROM items
        WHERE status = 'active' AND COALESCE(domain,'memory') = 'memory'
          AND (pinned = 1 OR inject_kind = 'always')
        ORDER BY id ASC
    "#;
    if let Ok(mut stmt) = db.prepare(sql) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, i64>(5)?,
                r.get::<_, String>(6)?,
                r.get::<_, String>(7)?,
            ))
        }) {
            for r in rows.flatten() {
                if !visible_to_agent(&r.6, &r.7, &who) {
                    continue;
                }
                h.update(format!("{}|{}|{}|{}|{}|{}\n", r.0, r.3, r.5, r.4, r.1, r.2).as_bytes());
            }
        }
    }

    let own = buckets::render_inject(paths, "agent", &who, None);
    h.update(format!("agent|{}|{}", own.chars, own.text).as_bytes());
    let usr = buckets::render_inject(paths, "user", &who, None);
    h.update(format!("user|{}|{}", usr.chars, usr.text).as_bytes());

    let digest = hex::encode(h.finalize());
    digest.chars().take(12).collect()
}

pub fn decide_reinject(
    since: &str,
    version: &str,
    ctx_tokens: u64,
    prev_ctx_tokens: u64,
    shrink_ratio: f64,
) -> Value {
    if since.is_empty() {
        return json!({ "needInject": true, "reason": "first", "version": version });
    }
    if since != version {
        return json!({ "needInject": true, "reason": "version-changed", "version": version });
    }
    if prev_ctx_tokens > 0 && ctx_tokens > 0 && (ctx_tokens as f64) < (prev_ctx_tokens as f64) * shrink_ratio {
        let shrink = ((ctx_tokens as f64 / prev_ctx_tokens as f64) * 1000.0).round() / 1000.0;
        return json!({ "needInject": true, "reason": "compressed", "version": version, "shrink": shrink });
    }
    json!({ "needInject": false, "reason": "unchanged", "version": version })
}

fn line_of(e: &CandidateItem, max_item: usize) -> String {
    let raw = if !e.summary.trim().is_empty() {
        e.summary.as_str()
    } else {
        e.title.as_str()
    };
    let clean: String = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let sm = if clean.chars().count() > max_item {
        format!("{}…", clean.chars().take(max_item).collect::<String>())
    } else {
        clean
    };
    format!("- #{:04} {sm}", e.id)
}

fn score_competing(e: &CandidateItem, now_ms: i64) -> (f64, Vec<String>) {
    let mut score = (e.importance as f64) * 10.0;
    let mut reasons = vec![format!("importance={}", e.importance)];
    if e.stability > 0.0 {
        let s = e.stability.min(30.0);
        score += s * 2.0;
        reasons.push(format!("stability={:.1}", e.stability));
    }
    if e.last_review > 0 {
        let days = (now_ms - e.last_review) / 86_400_000;
        if days <= 7 {
            score += 6.0;
            reasons.push("近 7 天用过".into());
        } else if days <= 30 {
            score += 3.0;
            reasons.push("近 30 天用过".into());
        }
    }
    if e.read_count > 0 {
        score += (e.read_count.min(10)) as f64;
        reasons.push(format!("读过 {} 次", e.read_count));
    }
    (score, reasons)
}

pub fn select_injections(
    db: &Connection,
    paths: &MemoryPaths,
    agent_id: &str,
    budget_override: Option<usize>,
) -> Value {
    let who = canonical_agent(Some(agent_id));
    let budget = budget_override.unwrap_or_else(|| {
        buckets::get_inject_budget(paths, &who)
            .get("chars")
            .and_then(|v| v.as_u64())
            .unwrap_or(DEFAULT_INJECT_BUDGET as u64) as usize
    });
    let max_item = 110usize;
    let per_cat_cap = 4usize;
    let now_ms = Utc::now().timestamp_millis();

    let candidates = load_inject_candidates(db);
    let mut permanent = Vec::new();
    let mut competing = Vec::new();
    let mut excluded_count = 0usize;
    let mut agent_filtered = 0usize;

    for e in candidates {
        let is_perm = e.pinned == 1 || e.inject_kind == "always";
        if is_perm {
            if !visible_to_agent(&e.agent_key, &e.author_id, &who) {
                agent_filtered += 1;
                continue;
            }
            permanent.push(e);
            continue;
        }
        if e.inject_kind == "none" {
            excluded_count += 1;
            continue;
        }
        // Competing tier is SHARED: only explicit agent_key filters it, NOT author_id!
        if !e.agent_key.is_empty() && e.agent_key != who {
            agent_filtered += 1;
            continue;
        }
        competing.push(e);
    }

    let mut scored: Vec<(CandidateItem, f64, Vec<String>)> = competing
        .into_iter()
        .map(|e| {
            let (s, r) = score_competing(&e, now_ms);
            (e, s, r)
        })
        .collect();
    scored.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| b.0.verified_at.cmp(&a.0.verified_at))
    });

    let mut cat_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut picked = Vec::new();
    for item in scored {
        let cnt = cat_counts.entry(item.0.category.clone()).or_insert(0);
        if *cnt >= per_cat_cap {
            continue;
        }
        *cnt += 1;
        picked.push(item);
    }

    let header = "<memory-session note=\"会话开头注入一次，之后冻结；要更多请用检索工具\">";
    let tail = "</memory-session>";
    let mut used = header.chars().count() + tail.chars().count() + 8;

    let track_rank = |t: &str| match t {
        "persona" => 0,
        "agent" => 1,
        "user" => 2,
        _ => 3,
    };
    permanent.sort_by(|a, b| {
        track_rank(&a.track)
            .cmp(&track_rank(&b.track))
            .then_with(|| b.importance.cmp(&a.importance))
    });

    let mut perm_lines: Vec<String> = Vec::new();
    let mut chose: Vec<Value> = Vec::new();
    let mut cur_track: Option<&str> = None;
    let user_heading = address_template(&paths.data_root, "## 关于{user}");

    for e in &permanent {
        let t = match e.track.as_str() {
            "persona" => "persona",
            "agent" => "agent",
            "user" => "user",
            _ => "other",
        };
        if cur_track != Some(t) {
            if cur_track.is_some() {
                perm_lines.push(String::new());
            }
            let title = match t {
                "persona" => "## 我是谁",
                "agent" => "## 我该怎么做",
                "user" => user_heading.as_str(),
                _ => "## 其余常驻判据",
            };
            perm_lines.push(title.to_string());
            cur_track = Some(t);
        }
        perm_lines.push(line_of(e, max_item));
        chose.push(json!({
            "id": e.id,
            "title": e.title,
            "category": e.category,
            "tier": "permanent",
            "track": e.track,
        }));
    }

    let own_sec = buckets::render_inject(paths, "agent", &who, None);
    if !own_sec.text.is_empty() {
        perm_lines.push(String::new());
        for l in own_sec.text.lines() {
            perm_lines.push(l.to_string());
        }
    }
    let usr_sec = buckets::render_inject(paths, "user", &who, None);
    if !usr_sec.text.is_empty() {
        perm_lines.push(String::new());
        for l in usr_sec.text.lines() {
            perm_lines.push(l.to_string());
        }
    }

    let mut lines = Vec::new();
    let builtin_text = address_template(&paths.data_root, BUILTIN_OPENING_PROMPT.trim());
    let builtin_chars = if builtin_text.is_empty() {
        0
    } else {
        builtin_text.chars().count()
    };
    let mut builtin_prompts: Vec<Value> = Vec::new();
    if !builtin_text.is_empty() {
        for l in builtin_text.lines() {
            lines.push(l.to_string());
        }
        lines.push(String::new());
        builtin_prompts.push(json!({
            "id": "builtin:opening",
            "title": "开场与协作规矩",
            "source": BUILTIN_OPENING_SOURCE,
            "locked": true,
            "countsAgainstBudget": false,
            "chars": builtin_chars,
            "content": builtin_text,
        }));
    }

    let mut permanent_chars = 0usize;
    if !perm_lines.is_empty() {
        let title = "## 永久层（每轮必给，不截断）";
        lines.push(title.to_string());
        permanent_chars += title.chars().count() + 1;
        for l in &perm_lines {
            permanent_chars += l.chars().count() + 1;
            lines.push(l.clone());
        }
        lines.push(String::new());
        used += permanent_chars;
    }

    let remaining_before = budget.saturating_sub(used);
    let mut comp_lines = Vec::new();
    let mut comp_chars = 0usize;
    let mut skipped = 0usize;
    for (e, score, reasons) in &picked {
        let line = line_of(e, max_item);
        let cost = line.chars().count() + 1;
        if comp_chars + cost > remaining_before {
            skipped += 1;
            continue;
        }
        comp_lines.push(line);
        comp_chars += cost;
        chose.push(json!({
            "id": e.id,
            "title": e.title,
            "category": e.category,
            "tier": "competing",
            "score": score,
            "reasons": reasons,
        }));
    }
    if !comp_lines.is_empty() {
        let title = if skipped > 0 {
            format!("## 竞争档（{}／候选 {} 条）", comp_lines.len(), picked.len())
        } else {
            format!("## 竞争档（{} 条）", comp_lines.len())
        };
        lines.push(title);
        lines.extend(comp_lines);
        lines.push(String::new());
    }

    let text = if lines.is_empty() {
        String::new()
    } else {
        format!("{header}\n{}\n{tail}", lines.join("\n").trim())
    };
    let chars = text.chars().count();
    let over = used > budget;

    json!({
        "text": text,
        "chars": chars,
        "builtinChars": builtin_chars,
        "builtinPrompts": builtin_prompts,
        "budget": budget,
        "permanentChars": permanent_chars,
        "competingChars": comp_chars,
        "remaining": budget.saturating_sub(used + comp_chars),
        "over": over,
        "chose": chose,
        "excludedCount": excluded_count,
        "agentFiltered": agent_filtered,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::open_sqlite;
    use tempfile::TempDir;

    #[test]
    fn permanent_layer_isolated_while_competing_tier_shared() {
        let tmp = TempDir::new().unwrap();
        let paths = MemoryPaths::new(tmp.path().join("memory"), tmp.path().to_path_buf());
        let db = open_sqlite(&paths.main_db()).unwrap();

        db.execute(
            "INSERT INTO items (rel, title, summary, category, domain, pinned, inject_kind, track, author_id, indexed_at)
             VALUES ('p1', 'fish人设', '我是维护Agent fish', '人设', 'memory', 1, 'always', 'persona', 'fish', 1)",
            [],
        ).unwrap();
        db.execute(
            "INSERT INTO items (rel, title, summary, category, domain, pinned, inject_kind, importance, author_id, indexed_at)
             VALUES ('c1', '共享经验', '竞争档共享经验', '方法论', 'memory', 0, 'index', 4, 'fish', 2)",
            [],
        ).unwrap();

        let fish_inj = select_injections(&db, &paths, "fish", None);
        let codex_inj = select_injections(&db, &paths, "codex", None);

        let fish_txt = fish_inj["text"].as_str().unwrap();
        let codex_txt = codex_inj["text"].as_str().unwrap();
        assert!(fish_txt.contains("我是维护Agent fish"));
        assert!(!codex_txt.contains("我是维护Agent fish"), "codex must NOT see fish permanent item");
        assert!(codex_txt.contains("竞争档共享经验"), "codex MUST see shared competing item authored by fish");

        let v_fish = inject_version(&db, &paths, "fish");
        let v_codex = inject_version(&db, &paths, "codex");
        assert_ne!(v_fish, v_codex, "version fingerprints must differ per identity");

        // Builtin opening prompt is always injected for every agent, renders {user}, and is excluded from budget.
        assert!(fish_txt.contains("开场与协作规矩（系统内置 · 只读）"));
        assert!(fish_txt.contains("不需要每轮自动收尾或重复提炼"));
        assert!(!fish_txt.contains("收尾提醒必须自觉执行"), "retired wrap-up instruction must not be injected");
        assert!(!fish_txt.contains("{user}"), "placeholder {{user}} must be rendered via address_template");
        assert!(codex_txt.contains("开场与协作规矩（系统内置 · 只读）"));
        let builtin_chars = fish_inj["builtinChars"].as_u64().unwrap();
        assert!(builtin_chars > 100);
        assert_eq!(fish_inj["builtinPrompts"][0]["locked"], true);
        assert_eq!(fish_inj["builtinPrompts"][0]["countsAgainstBudget"], false);
        // Budget remaining should NOT be reduced by builtin_chars.
        let budget = fish_inj["budget"].as_u64().unwrap();
        let perm_chars = fish_inj["permanentChars"].as_u64().unwrap();
        let comp_chars = fish_inj["competingChars"].as_u64().unwrap();
        let remaining = fish_inj["remaining"].as_u64().unwrap();
        assert!(
            budget.saturating_sub(perm_chars + comp_chars) >= remaining
                && remaining > budget.saturating_sub(perm_chars + comp_chars + builtin_chars),
            "builtin opening prompt must not consume inject budget"
        );
    }
}
