/**
 * Codex 宿主插件：采集本机 Codex 前端侧栏显示的真实工作区（projects）与未归档会话列表。
 *
 * 读取 <CODEX_HOME>/state_5.sqlite：
 *   - 工作区以 `projects` + `project_roots` 为真相源（名称、顺序与路径和 Codex 前端侧栏一致）
 *   - 仅取 `archived = 0` 且非子线程（`attached_thread_parent_id` 为空）的会话
 *   - 归属顺序：优先 `threads.project_id`，其次按 `cwd` 前缀匹配 `project_roots.path`（自动把子目录归回所属项目，剔除临时测试目录）
 */
import fs from 'node:fs'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'

function normalizeCwd(raw) {
  let s = String(raw || '').trim()
  if (s.startsWith('\\\\?\\')) s = s.slice(4)
  return s.replace(/[\\/]+$/, '')
}

function normKey(p) {
  return normalizeCwd(p).replace(/\\/g, '/').toLowerCase()
}

function workspaceName(wsPath) {
  const clean = normalizeCwd(wsPath)
  if (!clean) return '未分组工作区'
  return path.basename(clean) || clean
}

export function collectCodexWorkspaces(codexHome) {
  if (!codexHome) return []
  const dbPath = path.join(codexHome, 'state_5.sqlite')
  if (!fs.existsSync(dbPath)) return []

  const db = new DatabaseSync(dbPath, { readOnly: true })
  try {
    // 1. 读取 Codex 正式项目（前端侧栏的工作区列表）
    const projectMap = new Map() // project_id -> { id, name, path, position, updatedAt, sessions }
    const rootMatchers = [] // { projectId, rootNorm, legacy }
    const legacyToProjectId = new Map() // legacy localProjectId -> sqlite project_id
    const threadAssignments = new Map() // threadId -> sqlite project_id
    try {
      // Older Codex schemas may lack `metadata` (or newer columns). Probe the real
      // column set first so one missing column never makes the whole query fail and
      // wipe every zero-session project from the list.
      const projectCols = new Set(
        db.prepare(`PRAGMA table_info(projects)`).all().map((c) => String(c.name)),
      )
      if (projectCols.has('id')) {
        const selectCols = [
          'id',
          projectCols.has('name') ? 'name' : 'NULL AS name',
          projectCols.has('metadata') ? 'metadata' : 'NULL AS metadata',
          projectCols.has('position') ? 'position' : '0 AS position',
          projectCols.has('updated_at_ms') ? 'updated_at_ms' : '0 AS updated_at_ms',
        ].join(', ')
        let projects = []
        try {
          projects = db.prepare(`
            SELECT ${selectCols} FROM projects ORDER BY position ASC, updated_at_ms DESC
          `).all()
        } catch {
          // Extremely old schema without position/updated_at_ms: fall back to id/name only.
          projects = db.prepare(`
            SELECT id, ${projectCols.has('name') ? 'name' : 'NULL AS name'}, NULL AS metadata, 0 AS position, 0 AS updated_at_ms
            FROM projects
          `).all()
        }
        const roots = db.prepare(`
          SELECT project_id, path, position FROM project_roots ORDER BY position ASC
        `).all()
      const rootByProj = new Map()
      for (const r of roots) {
        const pid = String(r.project_id || '')
        const p = normalizeCwd(r.path)
        if (!pid || !p) continue
        if (!rootByProj.has(pid)) rootByProj.set(pid, p)
        rootMatchers.push({ projectId: pid, rootNorm: normKey(p), legacy: false })
      }
      for (const p of projects) {
        const pid = String(p.id || '')
        const rootPath = rootByProj.get(pid) || ''
        if (!pid || !rootPath) continue
        projectMap.set(pid, {
          id: pid,
          path: rootPath,
          name: String(p.name || '').trim() || workspaceName(rootPath),
          position: Number(p.position) || 0,
          updatedAt: Number(p.updated_at_ms) || 0,
          sessions: [],
        })
        try {
          const meta = p.metadata ? JSON.parse(String(p.metadata)) : null
          const localPid = String(meta?.['codex.localProjectId'] || '').trim()
          if (localPid) legacyToProjectId.set(localPid, pid)
        } catch { /* ignore */ }
      }
      } // end if (projectCols.has('id'))

      // 补充读取 .codex-global-state.json 里的手动归属与项目改根前的旧 rootPaths（对齐 Codex Desktop 侧栏）
      try {
        const gsPath = path.join(codexHome, '.codex-global-state.json')
        if (fs.existsSync(gsPath)) {
          const gs = JSON.parse(fs.readFileSync(gsPath, 'utf8'))
          const byHost = gs?.['app-server-project-id-by-legacy-project-id-by-host']
          if (byHost && typeof byHost === 'object') {
            for (const mapObj of Object.values(byHost)) {
              if (!mapObj || typeof mapObj !== 'object') continue
              for (const [legacyId, sqlitePid] of Object.entries(mapObj)) {
                if (projectMap.has(String(sqlitePid))) {
                  legacyToProjectId.set(String(legacyId), String(sqlitePid))
                }
              }
            }
          }
          const localProjects = gs?.['local-projects']
          if (localProjects && typeof localProjects === 'object') {
            for (const [legacyId, lp] of Object.entries(localProjects)) {
              const sqlitePid = legacyToProjectId.get(String(legacyId))
              if (!sqlitePid || !projectMap.has(sqlitePid)) continue
              const lpRoots = Array.isArray(lp?.rootPaths) ? lp.rootPaths : []
              for (const rawRoot of lpRoots) {
                const rn = normKey(rawRoot)
                if (!rn) continue
                if (!rootMatchers.some((m) => m.rootNorm === rn)) {
                  rootMatchers.push({ projectId: sqlitePid, rootNorm: rn, legacy: true })
                }
              }
            }
          }
          const assignments = gs?.['thread-project-assignments']
          if (assignments && typeof assignments === 'object') {
            for (const [tid, info] of Object.entries(assignments)) {
              const rawPid = String(info?.projectId || '').trim()
              if (!rawPid) continue
              const resolved = projectMap.has(rawPid) ? rawPid : legacyToProjectId.get(rawPid)
              if (resolved && projectMap.has(resolved)) {
                threadAssignments.set(String(tid), resolved)
              }
            }
          }
        }
      } catch { /* ignore */ }

      // 当前 project_roots 优先于旧 rootPaths，同类内长路径优先，避免父目录抢走子项目
      rootMatchers.sort((a, b) => Number(a.legacy) - Number(b.legacy) || b.rootNorm.length - a.rootNorm.length)
    } catch { /* 老版本无 projects 表时降级按 cwd 分组 */ }

    // 2. 读取所有未归档、非子线程的真实会话
    const rows = db.prepare(`
      SELECT id,
             COALESCE(NULLIF(TRIM(name), ''), NULLIF(TRIM(title), ''), TRIM(first_user_message), id) AS title,
             cwd,
             COALESCE(project_id, '') AS project_id,
             COALESCE(updated_at_ms, updated_at * 1000, 0) AS updated_ms,
             COALESCE(created_at_ms, created_at * 1000, 0) AS created_ms
      FROM threads
      WHERE COALESCE(archived, 0) = 0
        AND COALESCE(attached_thread_parent_id, '') = ''
      ORDER BY updated_ms DESC
      LIMIT 300
    `).all()

    const fallbackByWs = new Map()
    for (const r of rows) {
      const sid = String(r.id || '').trim()
      if (!sid) continue
      const cwd = normalizeCwd(r.cwd)
      const cwdNorm = normKey(cwd)
      const updatedAt = Number(r.updated_ms) || 0
      const createdAt = Number(r.created_ms) || updatedAt
      const title = String(r.title || '').replace(/\s+/g, ' ').trim().slice(0, 120) || sid

      const sessionObj = { sessionId: sid, title, createdAt, updatedAt }

      if (projectMap.size > 0) {
        const assignedPid = threadAssignments.get(sid)
        let targetProj = (r.project_id ? projectMap.get(String(r.project_id)) : null)
          || (assignedPid ? projectMap.get(assignedPid) : null)
        if (!targetProj && cwdNorm) {
          const hit = rootMatchers.find((m) => cwdNorm === m.rootNorm || cwdNorm.startsWith(m.rootNorm + '/'))
          if (hit) targetProj = projectMap.get(hit.projectId) || null
        }
        // 不属于任何正式项目的临时/headless 目录跳过，与 Codex 侧栏保持一致
        if (!targetProj) continue
        targetProj.sessions.push(sessionObj)
        if (updatedAt > targetProj.updatedAt) targetProj.updatedAt = updatedAt
      } else {
        const wsPath = cwd || '未分组工作区'
        const key = wsPath.toLowerCase()
        let group = fallbackByWs.get(key)
        if (!group) {
          group = { path: wsPath, name: workspaceName(wsPath), updatedAt: 0, sessions: [] }
          fallbackByWs.set(key, group)
        }
        group.sessions.push(sessionObj)
        if (updatedAt > group.updatedAt) group.updatedAt = updatedAt
      }
    }

    const workspaces = projectMap.size > 0
      ? [...projectMap.values()].map(({ path: p, name, updatedAt, sessions }) => ({
          path: p,
          name,
          updatedAt,
          sessions,
        }))
      : [...fallbackByWs.values()]

    for (const ws of workspaces) {
      ws.sessions.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
    }
    workspaces.sort((a, b) => (b.updatedAt || 0) - (a.updatedAt || 0))
    return workspaces
  } finally {
    db.close()
  }
}
