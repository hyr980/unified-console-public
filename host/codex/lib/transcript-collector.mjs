/**
 * Codex 会话增量白名单采集器（对话记忆升级 · 第二阶段，2026-12-23 fish）
 *
 * 数据源：
 *   - 会话发现（只读）：`<codexHome>/state_5.sqlite` 的 `threads` 表（+ `projects` / `project_roots` 归属工作区）。
 *   - 原文件源：`threads.rollout_path`（JSONL rollout 文件，剥离 Windows `\\?\` 前缀）。
 *
 * 规则（对齐派工单 seq 1882）：
 *   - 会话级过滤：跳过 attached_thread_parent_id 非空、source 以 `{"subagent"` 开头、
 *     thread_source IN ('subagent','guardian_review')、source === 'exec'、originator === 'codex_exec'、
 *     以及 cwd 命中 maintenance 维护目录（防维护套娃）。allowAllCwds 可注入供测试。
 *   - 冷启动基线：存量会话当前末尾「最后一个完整 \n 偏移」记 baselinePos，不回填；
 *     增量只解析到最后一个 \n（半行留待下轮）；文件变小时从 baselinePos 重扫并带 truncateAfterSeq: maxOrdinal。
 *   - 归档/删除：threads.archived != 0 → 先补采 rollout 剩余增量再 session-status archived；
 *     threads 表与磁盘均消失的已跟踪会话 → session-status deleted。
 *   - 严格消息白名单（仅 response_item:message）：
 *     · 跳过 compacted / replacement_history / reasoning / function_call* / custom_tool_call* / developer。
 *     · User：payload.role==='user'，仅拼 content 里 type==='input_text' 的 .text（不 trim）；
 *       过 isInjectionFence（含 Codex 专有系统块抬头，已在共享围栏并入）；
 *       msgSeq = Number.isFinite(entry.ordinal) ? entry.ordinal : lineIndex；
 *       msgUid = `ord:<msgSeq>:id:<payload.id>`。
 *     · Assistant：payload.role==='assistant' 且 (phase==='final_answer' || !phase)（剔除 commentary）；
 *       仅拼 content 里 type==='output_text' || type==='text' 的 .text（不 trim，纯空跳过）。
 *   - 检查点铁律：HTTP 200 且 ok===true 才推进游标；失败/超时下次重推。
 *
 * 所有路径/地址/时钟/HTTP 可注入（隔离测试用）。不依赖宿主运行时。
 */
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'

import {
  loadState, saveState, postIngest, postSessionStatus, isInjectionFence,
  parseCursor, stringifyCursor, INGEST_BATCH_MAX,
} from '../../../shared/transcript/client.mjs'

const HOST = 'codex'

function asAbs(p) {
  try { return path.resolve(String(p || '')) } catch { return String(p || '') }
}

function normalizeCwd(raw) {
  let s = String(raw || '').trim()
  if (s.startsWith('\\\\?\\')) s = s.slice(4)
  return s.replace(/[\\/]+$/, '')
}

function normalizePath(p) {
  return normalizeCwd(p).replace(/\\/g, '/').toLowerCase()
}

function isExcludedCwd(cwd, excludes, maintenanceWorkspace) {
  const norm = normalizePath(cwd)
  if (!norm) return false
  if (maintenanceWorkspace) {
    const mw = normalizePath(maintenanceWorkspace)
    if (mw && (norm === mw || norm.startsWith(mw + '/'))) return true
  }
  for (const pat of excludes || []) {
    const p = String(pat || '').trim().toLowerCase()
    if (p && norm.includes(p)) return true
  }
  return false
}

/** 提取 content 里 type 属于 allow 的 .text 原样拼接（不 trim）。 */
function extractTexts(content, allowTypes) {
  if (!Array.isArray(content)) return ''
  const parts = []
  for (const block of content) {
    if (block && allowTypes.includes(block.type) && typeof block.text === 'string') parts.push(block.text)
  }
  return parts.join('')
}

function hasValidOrdinal(v) {
  return v !== undefined && v !== null && v !== '' && Number.isFinite(Number(v))
}

/**
 * 过滤一行 rollout entry → 0/1 条 message。
 * @param {object} entry
 * @param {number} fallbackSeq 文件内字节偏移（ordinal 缺失时作单调递增 msgSeq，避免增量重扫从 0 撞键）
 * @param {number} fileMtime
 */
export function filterCodexEntry(entry, fallbackSeq, fileMtime) {
  if (!entry || typeof entry !== 'object') return null
  if (entry.type === 'compacted') return null // 严禁读 replacement_history
  if (entry.type !== 'response_item') return null
  const payload = entry.payload || {}
  if (payload.type !== 'message') return null
  const tsMs = (() => {
    const parsed = Date.parse(entry.timestamp)
    if (Number.isFinite(parsed)) return parsed
    return Number(fileMtime) || 0
  })()
  const seq = hasValidOrdinal(entry.ordinal) ? Number(entry.ordinal) : Number(fallbackSeq)
  const id = payload.id || ''
  const uid = `ord:${seq}:id:${id}`
  if (payload.role === 'user') {
    const body = extractTexts(payload.content, ['input_text'])
    if (body.trim().length === 0) return null
    if (isInjectionFence(body)) return null
    return {
      role: 'user',
      body, // 不 trim
      tsMs,
      msgSeq: seq,
      msgUid: uid,
      meta: { kind: 'user' },
    }
  }
  if (payload.role === 'assistant') {
    const phase = payload.phase
    if (!(phase === 'final_answer' || !phase)) return null // 剔除 commentary 等中间进度
    const body = extractTexts(payload.content, ['output_text', 'text'])
    if (body.trim().length === 0) return null
    return {
      role: 'assistant',
      body, // 不 trim
      tsMs,
      msgSeq: seq,
      msgUid: uid,
      meta: { kind: 'assistant' },
    }
  }
  // developer / system 等全部跳过
  return null
}

/** 解析字节缓冲：只按完整行（到最后一个 \n）解析。baseByteOffset 保证无 ordinal 旧日志增量续采单调不撞键。 */
function parseJsonlSlice(buf, fileMtime, baseByteOffset = 0) {
  const lastNl = buf.lastIndexOf(0x0a)
  if (lastNl < 0) return { messages: [], lastLineEnd: 0, partial: buf.length > 0, lineCount: 0 }
  const messages = []
  let lineCount = 0
  let pos = 0
  while (pos <= lastNl) {
    const nl = buf.indexOf(0x0a, pos)
    if (nl < 0 || nl > lastNl) break
    const lineStart = baseByteOffset + pos
    const line = buf.subarray(pos, nl).toString('utf8')
    pos = nl + 1
    lineCount++
    if (!line) continue
    let entry
    try { entry = JSON.parse(line) } catch { continue }
    const m = filterCodexEntry(entry, lineStart, fileMtime)
    if (m) messages.push(m)
  }
  return { messages, lastLineEnd: lastNl + 1, partial: lastNl + 1 < buf.length, lineCount }
}

/** 最后一个完整行的字节偏移（冷启动基线）。 */
export function lastCompleteLineOffset(buf) {
  const lastNl = buf.lastIndexOf(0x0a)
  return lastNl < 0 ? 0 : lastNl + 1
}

/**
 * @param {object} opts
 * @param {string} [opts.agentId]
 * @param {string} opts.memoryUrl
 * @param {() => Promise<string>|string} [opts.resolveMemoryUrl]
 * @param {string} [opts.codexHome]
 * @param {string} [opts.stateFile]
 * @param {boolean} [opts.allowAllCwds] 测试用：允许所有 cwd（跳过 projects/project_roots 归属）
 * @param {string} [opts.maintenanceWorkspace]
 * @param {string[]} [opts.excludes]
 * @param {number} [opts.scanMs]
 * @param {(m:string,err?:any)=>void} [opts.warn]
 * @param {Function} [opts.fetchImpl]
 */
export function createCodexTranscriptCollector(opts = {}) {
  const agentId = String(opts.agentId || 'codex')
  const log = typeof opts.warn === 'function' ? opts.warn : () => {}
  const fetchImpl = opts.fetchImpl || fetch
  const home = os.homedir()
  const codexHome = asAbs(opts.codexHome || process.env.CODEX_HOME || path.join(home, '.codex'))
  const stateFile = asAbs(opts.stateFile || (process.env.DSH_HOME
    ? path.join(process.env.DSH_HOME, 'console-host', 'codex-transcript-collector-state.json')
    : path.join(home, '.dsh', 'console-host', 'codex-transcript-collector-state.json')))
  const excludes = Array.isArray(opts.excludes) && opts.excludes.length ? opts.excludes : ['schoolforbots', 'maintenance', '维护区']
  const maintenanceWorkspace = opts.maintenanceWorkspace || ''
  const allowAllCwds = opts.allowAllCwds === true
  const scanMs = Number(opts.scanMs) || 0
  const isStopped = typeof opts.isStopped === 'function' ? opts.isStopped : () => false
  const now = typeof opts.now === 'function' ? opts.now : () => Date.now()
  let timer = null
  let scanning = false

  /** 只读查询 state_5.sqlite → [{threadId, title, cwd, workspace, archived, rolloutPath}] */
  function listThreads() {
    const out = []
    const dbPath = path.join(codexHome, 'state_5.sqlite')
    if (!fs.existsSync(dbPath)) return out
    let db = null
    try {
      db = new DatabaseSync(dbPath, { readOnly: true })
      // 项目根映射（projects + project_roots）
      let projectRoots = []
      try {
        const roots = db.prepare('SELECT project_id, path, position FROM project_roots ORDER BY position ASC').all()
        for (const r of roots) {
          const pid = String(r.project_id || '').trim()
          const p = normalizeCwd(r.path)
          if (pid && p) projectRoots.push({ projectId: pid, root: p, norm: normalizePath(p) })
        }
        projectRoots.sort((a, b) => b.norm.length - a.norm.length)
      } catch { /* optional */ }
      const hasProjects = projectRoots.length > 0

      const cols = db.prepare('PRAGMA table_info(threads)').all().map((c) => c.name)
      const has = (c) => cols.includes(c)
      const selectCols = [
        'id', 'rollout_path', 'cwd', 'archived', 'title', 'name', 'first_user_message',
        has('source') ? 'source' : `'' AS source`,
        has('thread_source') ? 'thread_source' : `'' AS thread_source`,
        has('originator') ? 'originator' : `'' AS originator`,
        has('attached_thread_parent_id') ? 'attached_thread_parent_id' : `'' AS attached_thread_parent_id`,
        has('project_id') ? 'project_id' : `'' AS project_id`,
      ].join(', ')
      const rows = db.prepare(`SELECT ${selectCols} FROM threads`).all()
      for (const r of rows) {
        const id = String(r.id || '').trim()
        if (!id) continue
        const cwd = normalizeCwd(r.cwd)
        const wsNorm = normalizePath(cwd)
        let workspace = cwd
        if (!allowAllCwds && !wsNorm) continue
        if (!allowAllCwds && hasProjects) {
          // project 归属：优先 project_id，其次按 cwd 前缀匹配
          const pid = String(r.project_id || '').trim()
          let hit = projectRoots.find((p) => p.projectId === pid)
          if (!hit) hit = projectRoots.find((p) => wsNorm === p.norm || wsNorm.startsWith(p.norm + '/'))
          if (hit) workspace = hit.root
          // 不属于任何正式项目也允许采集（按 cwd 归工作区，避免丢真实会话）
        }
        out.push({
          threadId: id,
          title: String(r.name || r.title || r.first_user_message || '').replace(/\s+/g, ' ').trim().slice(0, 120),
          cwd,
          workspace,
          archived: Number(r.archived || 0) !== 0,
          rolloutPath: normalizeCwd(r.rollout_path),
          source: String(r.source || ''),
          threadSource: String(r.thread_source || ''),
          originator: String(r.originator || ''),
          attachedParent: String(r.attached_thread_parent_id || ''),
        })
      }
    } catch { /* read fails */ } finally {
      try { if (db) db.close() } catch { /* ignore */ }
    }
    return out
  }

  function threadSkipped(t) {
    if (t.attachedParent) return true
    if (String(t.source || '').startsWith('{"subagent"')) return true
    if (t.threadSource === 'subagent' || t.threadSource === 'guardian_review') return true
    if (t.source === 'exec') return true
    if (t.originator === 'codex_exec') return true
    if (isExcludedCwd(t.cwd, excludes, maintenanceWorkspace)) return true
    return false
  }

  function buildBaselineState() {
    const state = { version: 1, initializedAt: now(), sessions: {} }
    for (const t of listThreads()) {
      if (threadSkipped(t)) continue
      if (!t.rolloutPath || !fs.existsSync(t.rolloutPath)) continue
      let st = null
      try { st = fs.statSync(t.rolloutPath) } catch { continue }
      if (!st.isFile()) continue
      const off = lastCompleteLineOffset(fs.readFileSync(t.rolloutPath))
      state.sessions[t.threadId] = {
        cursor: stringifyCursor({ byteOffset: off }),
        baselinePos: stringifyCursor({ byteOffset: off }),
        sourcePath: t.rolloutPath,
        workspace: t.workspace,
        title: t.title,
        status: t.archived ? 'archived' : 'active',
        fileSize: st.size,
        fileMtimeMs: st.mtimeMs,
      }
    }
    return state
  }

  async function processThread(state, t, memoryUrl) {
    const sid = t.threadId
    const tracked = state.sessions[sid]
    const rolloutPath = t.rolloutPath
    const exists = rolloutPath && fs.existsSync(rolloutPath)
    let st = null
    try { st = exists ? fs.statSync(rolloutPath) : null } catch { st = null }
    if (!exists || !st || !st.isFile()) return { missing: true }

    const isNew = !tracked
    const prevStatusAtEntry = tracked ? tracked.status : 'active'
    let baselinePos = isNew ? { byteOffset: 0 } : (parseCursor(tracked.baselinePos) || { byteOffset: 0 })
    let cursor = isNew ? { byteOffset: 0 } : (parseCursor(tracked.cursor) || baselinePos)
    const fileMtime = st.mtimeMs
    const fileSize = st.size

    if (!isNew && tracked.fileSize === fileSize && tracked.fileMtimeMs === st.mtimeMs
        && tracked.status === (t.archived ? 'archived' : 'active')) {
      return { skipped: true, reason: 'unchanged' }
    }

    let buf
    try { buf = fs.readFileSync(rolloutPath) } catch { return { skipped: true, reason: 'read-failed' } }

    let truncateAfterSeq = null
    let startOffset = cursor.byteOffset || 0
    let truncated = false
    if (!isNew && fileSize < startOffset) {
      truncated = true
      startOffset = (baselinePos.byteOffset || 0) <= fileSize ? (baselinePos.byteOffset || 0) : 0
      cursor = { ...baselinePos }
    }
    if (startOffset > fileSize) startOffset = fileSize

    const slice = buf.subarray(startOffset)
    const parsed = parseJsonlSlice(slice, fileMtime, startOffset)
    if (truncated) {
      let maxOrdinal = -1
      try {
        const fullEnd = startOffset + parsed.lastLineEnd
        let pos = 0
        while (pos < fullEnd) {
          const nl = buf.indexOf(0x0a, pos)
          if (nl < 0 || nl >= fullEnd) break
          const line = buf.subarray(pos, nl).toString('utf8')
          const lineStart = pos
          pos = nl + 1
          if (!line) continue
          try {
            const e = JSON.parse(line)
            if (hasValidOrdinal(e.ordinal)) maxOrdinal = Math.max(maxOrdinal, Number(e.ordinal))
            else maxOrdinal = Math.max(maxOrdinal, lineStart)
          } catch { /* skip */ }
        }
      } catch { /* ignore */ }
      truncateAfterSeq = maxOrdinal
    }

    const newMessages = parsed.messages
    const latestCursor = { byteOffset: startOffset + parsed.lastLineEnd }
    const statusNow = t.archived ? 'archived' : 'active'

    if (isNew) {
      state.sessions[sid] = {
        cursor: stringifyCursor(cursor),
        baselinePos: stringifyCursor(baselinePos),
        sourcePath: rolloutPath,
        workspace: t.workspace,
        title: t.title,
        status: 'active',
        fileSize: 0,
        fileMtimeMs: 0,
      }
    }
    const rec = state.sessions[sid]

    let sent = 0, batches = 0
    const needPost = newMessages.length > 0 || isNew || truncateAfterSeq != null
    if (needPost) {
      const groups = []
      for (let i = 0; i < Math.max(1, Math.ceil(newMessages.length / INGEST_BATCH_MAX)); i++) {
        groups.push(newMessages.slice(i * INGEST_BATCH_MAX, (i + 1) * INGEST_BATCH_MAX))
      }
      for (let gi = 0; gi < groups.length; gi++) {
        const g = groups[gi]
        const isLast = gi === groups.length - 1
        const groupCursor = isLast ? latestCursor : { byteOffset: startOffset }
        const payload = {
          host: HOST,
          agentId,
          sessionId: sid,
          workspace: t.workspace,
          title: t.title,
          sourcePath: rolloutPath,
          status: statusNow,
          cursor: stringifyCursor(groupCursor),
          baselinePos: stringifyCursor(baselinePos),
          branchReplaces: [],
          truncateAfterSeq: gi === 0 ? truncateAfterSeq : null,
          messages: g,
        }
        const r = await postIngest({ memoryUrl, agentId, payload, fetchImpl })
        batches++
        if (!r.ok) {
          return { sent, batches, error: r.error || 'ingest failed', status: r.status }
        }
        sent += g.length
        rec.cursor = stringifyCursor(groupCursor)
        rec.baselinePos = stringifyCursor(baselinePos)
        rec.sourcePath = rolloutPath
        rec.workspace = t.workspace
        rec.title = t.title
        rec.status = statusNow
        saveState(stateFile, state)
      }
    } else if (parsed.lastLineEnd > 0 || truncated) {
      rec.cursor = stringifyCursor(latestCursor)
    }

    if (!parsed.partial) {
      rec.fileSize = fileSize
      rec.fileMtimeMs = st.mtimeMs
    }
    rec.workspace = t.workspace
    rec.title = t.title
    rec.sourcePath = rolloutPath
    rec.status = statusNow
    saveState(stateFile, state)

    if (t.archived && prevStatusAtEntry !== 'archived') {
      const r2 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: 'archived', host: HOST, fetchImpl })
      if (r2.ok) { rec.status = 'archived'; saveState(stateFile, state) }
    }
    return { sent, batches, partial: parsed.partial }
  }

  async function scanOnce() {
    if (scanning) return { skipped: true, reason: 'scanning' }
    scanning = true
    const summary = { at: now(), ingested: 0, batches: 0, errors: [], baselineCreated: false, sessions: 0, statuses: 0 }
    try {
      let memoryUrl = opts.memoryUrl ? String(opts.memoryUrl).trim() : ''
      if (!memoryUrl && typeof opts.resolveMemoryUrl === 'function') {
        try { memoryUrl = String((await opts.resolveMemoryUrl()) || '').trim() } catch { memoryUrl = '' }
      }
      if (!memoryUrl) { summary.errors.push('memoryUrl 未就绪'); return summary }

      let state = loadState(stateFile)
      if (!state) {
        state = buildBaselineState()
        state.initializedAt = now()
        saveState(stateFile, state)
        summary.baselineCreated = true
        summary.sessions = Object.keys(state.sessions).length
        return summary
      }
      if (!state.sessions) state.sessions = {}
      if (!state.initializedAt) state.initializedAt = now()

      const threads = listThreads()
      const seen = new Set()
      const archivedById = new Map(threads.map((t) => [t.threadId, t.archived]))
      for (const t of threads) {
        if (isStopped()) break
        if (threadSkipped(t)) continue
        seen.add(t.threadId)
        try {
          const r = await processThread(state, t, memoryUrl)
          if (r && r.error) summary.errors.push({ sessionId: t.threadId, error: r.error })
          if (r && Number.isFinite(r.sent)) summary.ingested += r.sent
          if (r && Number.isFinite(r.batches)) summary.batches += r.batches
          summary.sessions++
        } catch (e) {
          summary.errors.push({ sessionId: t.threadId, error: String((e && e.message) || e) })
        }
      }
      // 已跟踪但 threads 表/磁盘均消失 → archived/deleted
      for (const [sid, rec] of Object.entries(state.sessions)) {
        if (seen.has(sid)) continue
        if (rec.status === 'deleted') continue
        const want = archivedById.get(sid) ? 'archived' : 'deleted'
        if (rec.status === want && !archivedById.has(sid)) continue
        if (!fs.existsSync(rec.sourcePath || '')) {
          if (rec.status === want) continue
          const r2 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: want, host: HOST, fetchImpl })
          if (r2.ok) { rec.status = want; saveState(stateFile, state); summary.statuses++ }
          else summary.errors.push({ sessionId: sid, error: r2.error || `${want} status failed` })
        } else if (archivedById.get(sid) && rec.status !== 'archived') {
          // 文件仍在但 DB 标 archived：由 processThread 路径已处理（seen），这里兜底
          const r2 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: 'archived', host: HOST, fetchImpl })
          if (r2.ok) { rec.status = 'archived'; saveState(stateFile, state); summary.statuses++ }
        }
      }
      return summary
    } catch (e) {
      summary.errors.push(String((e && e.message) || e))
      return summary
    } finally {
      scanning = false
    }
  }

  function start() {
    if (timer) return
    const tick = () => { if (isStopped()) return; scanOnce().catch((e) => log('codex transcript scan failed', e)) }
    timer = setInterval(tick, Math.max(1000, scanMs || 30000))
    if (typeof timer.unref === 'function') timer.unref()
    const t0 = setTimeout(tick, 50); if (t0.unref) t0.unref()
  }
  function stop() { if (timer) { clearInterval(timer); timer = null } }

  return { scanOnce, start, stop, _paths: { codexHome, stateFile } }
}
