//! Codex workspace and active-thread discovery (mirrors `host/codex/lib/workspaces.mjs`).

use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub fn normalize_cwd(raw: &str) -> String {
    let mut s = raw.trim();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        s = stripped;
    }
    s.trim_end_matches(|c| c == '\\' || c == '/').to_string()
}

pub fn norm_key(p: &str) -> String {
    normalize_cwd(p).replace('\\', "/").to_ascii_lowercase()
}

fn workspace_name(ws_path: &str) -> String {
    let clean = normalize_cwd(ws_path);
    if clean.is_empty() {
        return "未分组工作区".to_string();
    }
    Path::new(&clean)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or(clean)
}

#[derive(Clone)]
struct ProjectEntry {
    path: String,
    name: String,
    updated_at: i64,
    sessions: Vec<Value>,
}

struct RootMatcher {
    project_id: String,
    root_norm: String,
    legacy: bool,
}

fn table_columns(conn: &Connection, table: &str) -> HashSet<String> {
    let mut cols = HashSet::new();
    let sql = format!("PRAGMA table_info({table})");
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |row| row.get::<_, String>(1)) {
            for r in rows.flatten() {
                cols.insert(r);
            }
        }
    }
    cols
}

pub fn collect_codex_workspaces(codex_home: &Path) -> Vec<Value> {
    let db_path = codex_home.join("state_5.sqlite");
    if !db_path.is_file() {
        return Vec::new();
    }
    let Ok(conn) = Connection::open_with_flags(
        &db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return Vec::new();
    };
    let _ = conn.busy_timeout(std::time::Duration::from_millis(1500));

    let mut project_map: HashMap<String, ProjectEntry> = HashMap::new();
    let mut root_matchers: Vec<RootMatcher> = Vec::new();
    let mut legacy_to_project: HashMap<String, String> = HashMap::new();
    let mut thread_assignments: HashMap<String, String> = HashMap::new();

    let project_cols = table_columns(&conn, "projects");
    if project_cols.contains("id") {
        let name_col = if project_cols.contains("name") {
            "name"
        } else {
            "NULL AS name"
        };
        let meta_col = if project_cols.contains("metadata") {
            "metadata"
        } else {
            "NULL AS metadata"
        };
        let pos_col = if project_cols.contains("position") {
            "position"
        } else {
            "0 AS position"
        };
        let upd_col = if project_cols.contains("updated_at_ms") {
            "updated_at_ms"
        } else {
            "0 AS updated_at_ms"
        };
        let sql_ordered = format!(
            "SELECT id, {name_col}, {meta_col}, {pos_col}, {upd_col} FROM projects ORDER BY position ASC, updated_at_ms DESC"
        );
        let sql_fallback = format!(
            "SELECT id, {name_col}, NULL AS metadata, 0 AS position, 0 AS updated_at_ms FROM projects"
        );
        let mut projects: Vec<(String, String, String, i64)> = Vec::new();
        let query_ok = conn
            .prepare(&sql_ordered)
            .and_then(|mut s| {
                let rows = s.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0).unwrap_or_default(),
                        r.get::<_, Option<String>>(1).ok().flatten().unwrap_or_default(),
                        r.get::<_, Option<String>>(2).ok().flatten().unwrap_or_default(),
                        r.get::<_, Option<i64>>(4).ok().flatten().unwrap_or(0),
                    ))
                })?;
                Ok(rows.flatten().collect::<Vec<_>>())
            });
        match query_ok {
            Ok(list) => projects = list,
            Err(_) => {
                if let Ok(mut s) = conn.prepare(&sql_fallback) {
                    if let Ok(rows) = s.query_map([], |r| {
                        Ok((
                            r.get::<_, String>(0).unwrap_or_default(),
                            r.get::<_, Option<String>>(1).ok().flatten().unwrap_or_default(),
                            String::new(),
                            0i64,
                        ))
                    }) {
                        projects = rows.flatten().collect();
                    }
                }
            }
        }

        let mut root_by_proj: HashMap<String, String> = HashMap::new();
        if let Ok(mut stmt) = conn.prepare(
            "SELECT project_id, path, position FROM project_roots ORDER BY position ASC",
        ) {
            if let Ok(rows) = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0).unwrap_or_default(),
                    r.get::<_, String>(1).unwrap_or_default(),
                ))
            }) {
                for (pid, raw_path) in rows.flatten() {
                    let p = normalize_cwd(&raw_path);
                    if pid.is_empty() || p.is_empty() {
                        continue;
                    }
                    root_by_proj.entry(pid.clone()).or_insert_with(|| p.clone());
                    root_matchers.push(RootMatcher {
                        project_id: pid,
                        root_norm: norm_key(&p),
                        legacy: false,
                    });
                }
            }
        }

        for (pid, name, meta_str, updated_at) in projects {
            if pid.is_empty() {
                continue;
            }
            let Some(root_path) = root_by_proj.get(&pid).cloned() else {
                continue;
            };
            let display = if name.trim().is_empty() {
                workspace_name(&root_path)
            } else {
                name.trim().to_string()
            };
            project_map.insert(
                pid.clone(),
                ProjectEntry {
                    path: root_path,
                    name: display,
                    updated_at,
                    sessions: Vec::new(),
                },
            );
            if !meta_str.is_empty() {
                if let Ok(meta) = serde_json::from_str::<Value>(&meta_str) {
                    if let Some(local_pid) = meta
                        .get("codex.localProjectId")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        legacy_to_project.insert(local_pid.to_string(), pid);
                    }
                }
            }
        }

        // Supplement manual assignments & legacy roots from `.codex-global-state.json`.
        let gs_path = codex_home.join(".codex-global-state.json");
        if let Ok(raw) = std::fs::read_to_string(&gs_path) {
            if let Ok(gs) = serde_json::from_str::<Value>(&raw) {
                if let Some(by_host) = gs
                    .get("app-server-project-id-by-legacy-project-id-by-host")
                    .and_then(Value::as_object)
                {
                    for map_val in by_host.values() {
                        if let Some(map_obj) = map_val.as_object() {
                            for (legacy_id, sqlite_pid_val) in map_obj {
                                if let Some(sqlite_pid) = sqlite_pid_val.as_str() {
                                    if project_map.contains_key(sqlite_pid) {
                                        legacy_to_project
                                            .insert(legacy_id.clone(), sqlite_pid.to_string());
                                    }
                                }
                            }
                        }
                    }
                }
                if let Some(local_projects) = gs.get("local-projects").and_then(Value::as_object) {
                    for (legacy_id, lp) in local_projects {
                        let Some(sqlite_pid) = legacy_to_project.get(legacy_id).cloned() else {
                            continue;
                        };
                        if !project_map.contains_key(&sqlite_pid) {
                            continue;
                        }
                        if let Some(roots) = lp.get("rootPaths").and_then(Value::as_array) {
                            for raw_root in roots {
                                let Some(r_str) = raw_root.as_str() else {
                                    continue;
                                };
                                let rn = norm_key(r_str);
                                if rn.is_empty()
                                    || root_matchers.iter().any(|m| m.root_norm == rn)
                                {
                                    continue;
                                }
                                root_matchers.push(RootMatcher {
                                    project_id: sqlite_pid.clone(),
                                    root_norm: rn,
                                    legacy: true,
                                });
                            }
                        }
                    }
                }
                if let Some(assignments) =
                    gs.get("thread-project-assignments").and_then(Value::as_object)
                {
                    for (tid, info) in assignments {
                        let Some(raw_pid) = info
                            .get("projectId")
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let resolved = if project_map.contains_key(raw_pid) {
                            Some(raw_pid.to_string())
                        } else {
                            legacy_to_project.get(raw_pid).cloned()
                        };
                        if let Some(pid) = resolved {
                            if project_map.contains_key(&pid) {
                                thread_assignments.insert(tid.clone(), pid);
                            }
                        }
                    }
                }
            }
        }

        root_matchers.sort_by(|a, b| {
            a.legacy
                .cmp(&b.legacy)
                .then_with(|| b.root_norm.len().cmp(&a.root_norm.len()))
        });
    }

    let thread_cols = table_columns(&conn, "threads");
    let has_project_id = thread_cols.contains("project_id");
    let has_attached = thread_cols.contains("attached_thread_parent_id");
    let project_col = if has_project_id {
        "COALESCE(project_id, '')"
    } else {
        "''"
    };
    let where_attached = if has_attached {
        "AND COALESCE(attached_thread_parent_id, '') = ''"
    } else {
        ""
    };
    let sql = format!(
        "SELECT id,
                COALESCE(NULLIF(TRIM(name), ''), NULLIF(TRIM(title), ''), TRIM(first_user_message), id) AS title,
                cwd,
                {project_col} AS project_id,
                COALESCE(updated_at_ms, updated_at * 1000, 0) AS updated_ms,
                COALESCE(created_at_ms, created_at * 1000, 0) AS created_ms
         FROM threads
         WHERE COALESCE(archived, 0) = 0 {where_attached}
         ORDER BY updated_ms DESC
         LIMIT 300"
    );

    let mut fallback: HashMap<String, ProjectEntry> = HashMap::new();
    if let Ok(mut stmt) = conn.prepare(&sql) {
        if let Ok(rows) = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0).unwrap_or_default(),
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, Option<String>>(2).ok().flatten().unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, i64>(4).unwrap_or(0),
                r.get::<_, i64>(5).unwrap_or(0),
            ))
        }) {
            for (sid_raw, title_raw, cwd_raw, pid, updated_at, created_at_raw) in rows.flatten() {
                let sid = sid_raw.trim().to_string();
                if sid.is_empty() {
                    continue;
                }
                let cwd = normalize_cwd(&cwd_raw);
                let cwd_norm = norm_key(&cwd);
                let created_at = if created_at_raw > 0 {
                    created_at_raw
                } else {
                    updated_at
                };
                let title = title_raw
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(120)
                    .collect::<String>();
                let title = if title.is_empty() { sid.clone() } else { title };
                let session_obj = json!({
                    "sessionId": sid,
                    "title": title,
                    "createdAt": created_at,
                    "updatedAt": updated_at,
                });

                if !project_map.is_empty() {
                    let assigned = thread_assignments.get(&sid).map(String::as_str);
                    let target_key = if !pid.is_empty() && project_map.contains_key(&pid) {
                        Some(pid)
                    } else if let Some(a) = assigned {
                        project_map.contains_key(a).then(|| a.to_string())
                    } else if !cwd_norm.is_empty() {
                        root_matchers
                            .iter()
                            .find(|m| {
                                cwd_norm == m.root_norm
                                    || cwd_norm.starts_with(&format!("{}/", m.root_norm))
                            })
                            .map(|m| m.project_id.clone())
                    } else {
                        None
                    };
                    let Some(k) = target_key else {
                        continue;
                    };
                    if let Some(proj) = project_map.get_mut(&k) {
                        proj.sessions.push(session_obj);
                        if updated_at > proj.updated_at {
                            proj.updated_at = updated_at;
                        }
                    }
                } else {
                    let ws_path = if cwd.is_empty() {
                        "未分组工作区".to_string()
                    } else {
                        cwd
                    };
                    let key = ws_path.to_ascii_lowercase();
                    let entry = fallback.entry(key).or_insert_with(|| ProjectEntry {
                        name: workspace_name(&ws_path),
                        path: ws_path,
                        updated_at: 0,
                        sessions: Vec::new(),
                    });
                    entry.sessions.push(session_obj);
                    if updated_at > entry.updated_at {
                        entry.updated_at = updated_at;
                    }
                }
            }
        }
    }

    let mut list: Vec<ProjectEntry> = if !project_map.is_empty() {
        project_map.into_values().collect()
    } else {
        fallback.into_values().collect()
    };
    for ws in &mut list {
        ws.sessions.sort_by(|a, b| {
            let ta = a.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
            let tb = b.get("updatedAt").and_then(Value::as_i64).unwrap_or(0);
            tb.cmp(&ta)
        });
    }
    list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    list.into_iter()
        .map(|ws| {
            json!({
                "path": ws.path,
                "name": ws.name,
                "updatedAt": ws.updated_at,
                "sessions": ws.sessions,
            })
        })
        .collect()
}
