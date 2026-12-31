/**
 * Antigravity 会话增量白名单采集器（对话记忆升级 · 第二阶段，2026-12-23 fish）
 *
 * 数据源：
 *   - 会话发现（只读）：`<summariesDbPath>`（默认 ~/.gemini/antigravity/conversation_summaries.db），
 *     读 `conversation_summaries`（会话元数据/归档/删除）与 `conversation_parents`（子代理）。
 *   - 原文件源：`<brainRoot>/<conversation_id>/.system_generated/logs/transcript_full.jsonl`
 *     （**必须 transcript_full，严禁 transcript.jsonl**——后者有截断）。
 *
 * 规则（对齐派工单 seq 1882）：
 *   - 会话级过滤：parent_conversation_id 非空 / conversation_parents 命中 ⇒ 子代理跳过；
 *     killed != 0 ⇒ 已删除（已跟踪则同步 deleted）；conversations_fts.archived != 0 ⇒ archived；
 *     workspace_uris 解码 file:/// 为工作区路径。
 *   - 冷启动基线：首次初始化时把存量会话当前末尾「最后一个完整 \n 偏移」记为 baselinePos，不回填；
 *     此后新建会话从头全采，存量会话续聊只采 baselinePos 之后的新增；行只解析到最后一个 \n
 *     （尾部半行留待下轮）。
 *   - 截断回退：fileSize < cursor.byteOffset ⇒ 从 baselinePos 重扫并带 truncateAfterSeq。
 *   - 严格白名单：
 *     · User：type==='USER_INPUT' && source==='USER_EXPLICIT'；从 content 用
 *       /<USER_REQUEST>...<\\/USER_REQUEST>/ 取内部正文（无标签跳过），过滤纯 /compact 与注入围栏；
 *       内部正文不 trim（纯空跳过）。msgSeq=step_index，msgUid=`step:<step_index>`。
 *     · Assistant：type==='PLANNER_RESPONSE' && source==='MODEL' 且 tool_calls 为空/缺失；
 *       取 content 原样（纯空跳过）。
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

const HOST = 'antigravity'
const USER_REQUEST_RE = /<USER_REQUEST>(?:\r?\n)?([\s\S]*?)(?:\r?\n)?<\/USER_REQUEST>/

function asAbs(p) {
  try { return path.resolve(String(p || '')) } catch { return String(p || '') }
}

function normalizePath(p) {
  return asAbs(p).replace(/\\/g, '/').toLowerCase()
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

/** 解 workspace_uris（JSON 数组字符串）里的 file:///… 为本地路径；取第一个。 */
export function decodeWorkspaceUris(raw) {
  if (!raw) return ''
  let arr = raw
  if (typeof raw === 'string') {
    try { arr = JSON.parse(raw) } catch { arr = [raw] }
  }
  if (!Array.isArray(arr)) return ''
  for (const u of arr) {
    const s = String(u || '').trim()
    if (!s) continue
    let t = s
    if (t.startsWith('file:///')) {
      const p = t.slice('file:///'.length)
      try { t = decodeURIComponent(p) } catch { /* keep */ }
      // /d:/x → D:/x
      if (/^[a-zA-Z]:\//.test(t)) t = t[0].toUpperCase() + t.slice(1)
      return t.replace(/\//g, '\\')
    }
    return t
  }
  return ''
}

/** 提取 <USER_REQUEST> 内部正文；无标签返回 null。不 trim。 */
export function extractUserRequest(content) {
  const s = String(content == null ? '' : content)
  const m = USER_REQUEST_RE.exec(s)
  if (!m) return null
  return m[1]
}

/**
 * 判断一行是否「系统/工具噪音」，对 AGY 白名单事件返回 message 或 null。
 * @param {object} entry jsonl 解析后的对象
 * @param {number} fileMtime
 */
export function filterAgyEntry(entry, fileMtime) {
  if (!entry || typeof entry !== 'object') return null
  if (entry.type === 'USER_INPUT' && entry.source === 'USER_EXPLICIT') {
    const inner = extractUserRequest(entry.content)
    if (inner == null) return null
    if (inner.trim().length === 0) return null
    // 过滤纯 /compact 命令（带或不带空白）
    if (/^\s*\/compact\s*$/.test(inner)) return null
    if (isInjectionFence(inner)) return null
    const seq = Number(entry.step_index)
    if (!Number.isFinite(seq)) return null
    const parsed = Date.parse(entry.created_at)
    return {
      role: 'user',
      body: inner, // 严禁 trim
      tsMs: Number.isFinite(parsed) ? parsed : (Number(fileMtime) || 0),
      msgSeq: seq,
      msgUid: `step:${seq}`,
      meta: { kind: 'user' },
    }
  }
  if (entry.type === 'PLANNER_RESPONSE' && entry.source === 'MODEL') {
    const tc = entry.tool_calls
    if (Array.isArray(tc) && tc.length > 0) return null
    const body = typeof entry.content === 'string' ? entry.content : ''
    if (body.trim().length === 0) return null
    const seq = Number(entry.step_index)
    if (!Number.isFinite(seq)) return null
    const parsed = Date.parse(entry.created_at)
    return {
      role: 'assistant',
      body, // 原样保留；不取 thinking 字段
      tsMs: Number.isFinite(parsed) ? parsed : (Number(fileMtime) || 0),
      msgSeq: seq,
      msgUid: `step:${seq}`,
      meta: { kind: 'assistant' },
    }
  }
  // GENERIC / SYSTEM_MESSAGE / CHECKPOINT / ERROR_MESSAGE / COMPACTED 等在白名单外
  return null
}

/** 解析字节缓冲：只按完整行（到最后一个 \n）解析；返回 {messages, lastLineEnd, partial}。 */
function parseJsonlSlice(buf, fileMtime) {
  const lastNl = buf.lastIndexOf(0x0a)
  if (lastNl < 0) return { messages: [], lastLineEnd: 0, partial: buf.length > 0 }
  const text = buf.subarray(0, lastNl + 1).toString('utf8')
  const messages = []
  for (const line of text.split('\n')) {
    if (!line) continue
    let entry
    try { entry = JSON.parse(line) } catch { continue }
    const m = filterAgyEntry(entry, fileMtime)
    if (m) messages.push(m)
  }
  return { messages, lastLineEnd: lastNl + 1, partial: lastNl + 1 < buf.length }
}

/** 最后一行是否以 \n 结束；返回末尾「最后一个完整行」的字节偏移（冷启动基线与解析共用）。 */
export function lastCompleteLineOffset(buf) {
  const lastNl = buf.lastIndexOf(0x0a)
  return lastNl < 0 ? 0 : lastNl + 1
}

/**
 * @param {object} opts
 * @param {string} [opts.agentId]
 * @param {string} opts.memoryUrl
 * @param {() => Promise<string>|string} [opts.resolveMemoryUrl]
 * @param {string} [opts.summariesDbPath]
 * @param {string} [opts.brainRoot]
 * @param {string} [opts.stateFile]
 * @param {string} [opts.maintenanceWorkspace]
 * @param {string[]} [opts.excludes]
 * @param {number} [opts.scanMs]
 * @param {(m:string,err?:any)=>void} [opts.warn]
 * @param {Function} [opts.fetchImpl]
 */
export function createAgyTranscriptCollector(opts = {}) {
  const agentId = String(opts.agentId || 'antigravity')
  const log = typeof opts.warn === 'function' ? opts.warn : () => {}
  const fetchImpl = opts.fetchImpl || fetch
  const home = os.homedir()
  const summariesDbPath = asAbs(opts.summariesDbPath || path.join(home, '.gemini', 'antigravity', 'conversation_summaries.db'))
  const brainRoot = asAbs(opts.brainRoot || path.join(home, '.gemini', 'antigravity', 'brain'))
  const stateFile = asAbs(opts.stateFile || (process.env.DSH_HOME
    ? path.join(process.env.DSH_HOME, 'console-host', 'ag-transcript-collector-state.json')
    : path.join(home, '.dsh', 'console-host', 'ag-transcript-collector-state.json')))
  const excludes = Array.isArray(opts.excludes) && opts.excludes.length ? opts.excludes : ['schoolforbots', 'maintenance', '维护区']
  const maintenanceWorkspace = opts.maintenanceWorkspace || ''
  const scanMs = Number(opts.scanMs) || 0
  const isStopped = typeof opts.isStopped === 'function' ? opts.isStopped : () => false
  const now = typeof opts.now === 'function' ? opts.now : () => Date.now()
  let timer = null
  let scanning = false

  function transcriptPath(conversationId) {
    return path.join(brainRoot, String(conversationId), '.system_generated', 'logs', 'transcript_full.jsonl')
  }

  /** 只读查询 summaries db → [{conversationId, workspace, archived, killed, parent, title}] */
  function listSummaries() {
    const out = []
    if (!fs.existsSync(summariesDbPath)) return out
    let db = null
    try {
      db = new DatabaseSync(summariesDbPath, { readOnly: true })
      const rows = db.prepare(
        `SELECT s.conversation_id, s.title, s.workspace_uris, s.killed,
                COALESCE(s.parent_conversation_id,'') AS parent
           FROM conversation_summaries s`
      ).all()
      // conversations_fts 是按 chunk_index 切多块的 FTS5 虚表（conversation_id 为 UNINDEXED），
      // 直接 LEFT JOIN 会导致长会话产出多条重复行并触发全表嵌套扫描；改为单次聚合 Map。
      const archivedMap = new Map()
      try {
        for (const f of db.prepare(
          `SELECT conversation_id, MAX(CAST(COALESCE(archived,0) AS INTEGER)) AS archived
             FROM conversations_fts
            GROUP BY conversation_id`
        ).all()) {
          const fc = String(f.conversation_id || '').trim()
          if (fc) archivedMap.set(fc, Number(f.archived || 0) !== 0)
        }
      } catch { /* conversations_fts may not exist */ }
      const parentIds = new Set()
      try {
        for (const p of db.prepare('SELECT conversation_id FROM conversation_parents').all()) parentIds.add(String(p.conversation_id))
      } catch { /* table may not exist */ }
      for (const r of rows) {
        const cid = String(r.conversation_id || '').trim()
        if (!cid) continue
        const isSub = String(r.parent || '').trim() !== '' || parentIds.has(cid)
        out.push({
          conversationId: cid,
          title: String(r.title || ''),
          workspace: decodeWorkspaceUris(r.workspace_uris),
          killed: Number(r.killed || 0) !== 0,
          archived: archivedMap.get(cid) === true,
          subagent: isSub,
        })
      }
    } catch { /* read fails: return what we have */ } finally {
      try { if (db) db.close() } catch { /* ignore */ }
    }
    return out
  }

  /** 冷启动基线：把所有存量会话末尾完整行偏移记为 baselinePos（只 stat/扫末尾 \n）。 */
  function buildBaselineState() {
    const state = { version: 1, initializedAt: now(), sessions: {} }
    for (const s of listSummaries()) {
      if (s.subagent) continue
      if (isExcludedCwd(s.workspace, excludes, maintenanceWorkspace)) continue
      const filePath = transcriptPath(s.conversationId)
      let st = null
      try { st = fs.statSync(filePath) } catch { continue }
      if (!st.isFile()) continue
      const off = lastCompleteLineOffset(fs.readFileSync(filePath))
      state.sessions[s.conversationId] = {
        cursor: stringifyCursor({ byteOffset: off }),
        baselinePos: stringifyCursor({ byteOffset: off }),
        sourcePath: filePath,
        workspace: s.workspace,
        title: s.title,
        status: s.archived ? 'archived' : 'active',
        fileSize: st.size,
        fileMtimeMs: st.mtimeMs,
      }
    }
    return state
  }

  async function processSession(state, sum, memoryUrl) {
    const sid = sum.conversationId
    if (sum.subagent) return { skipped: true, reason: 'subagent' }
    if (isExcludedCwd(sum.workspace, excludes, maintenanceWorkspace)) return { skipped: true, reason: 'excluded' }
    const filePath = transcriptPath(sid)
    const tracked = state.sessions[sid]
    const exists = fs.existsSync(filePath)
    let st = null
    try { st = exists ? fs.statSync(filePath) : null } catch { st = null }

    // 录音文件在磁盘消失：如已跟踪且未归档，删除同步由外层处理
    if (!exists || !st || !st.isFile()) {
      return { missing: true }
    }

    const isNew = !tracked
    const prevStatusAtEntry = tracked ? tracked.status : 'active'
    let baselinePos = isNew ? { byteOffset: 0 } : (parseCursor(tracked.baselinePos) || { byteOffset: 0 })
    let cursor = isNew ? { byteOffset: 0 } : (parseCursor(tracked.cursor) || baselinePos)
    const fileMtime = st.mtimeMs
    const fileSize = st.size

    if (!isNew && tracked.fileSize === fileSize && tracked.fileMtimeMs === st.mtimeMs
        && tracked.status === (sum.killed ? 'deleted' : sum.archived ? 'archived' : 'active')) {
      return { skipped: true, reason: 'unchanged' }
    }

    let buf
    try { buf = fs.readFileSync(filePath) } catch { return { skipped: true, reason: 'read-failed' } }

    // 截断回退：文件变小，或 cursor 偏移处不是行起点（无法判断）→ 从 baselinePos 重扫并带 truncateAfterSeq
    let truncateAfterSeq = null
    let startOffset = cursor.byteOffset || 0
    let truncated = false
    if (!isNew && (fileSize < startOffset)) {
      truncated = true
      startOffset = (baselinePos.byteOffset || 0) <= fileSize ? (baselinePos.byteOffset || 0) : 0
      cursor = { ...baselinePos }
    }
    if (startOffset > fileSize) startOffset = fileSize

    // 初始状态里的基线（存量旧会话 cursor===baselinePos）：续聊时从 baselinePos 开始读新增
    // —— 与「新建会话从 0」天然一致（baselinePos.byteOffset=0）。
    const slice = buf.subarray(startOffset)
    const parsed = parseJsonlSlice(slice, fileMtime)
    // 截断重写时需让后端把大于「重写文件里最大 step」的旧消息置 superseded_branch
    if (truncated) {
      let maxStep = -1
      for (const m of parsed.messages) if (Number.isFinite(m.msgSeq)) maxStep = Math.max(maxStep, m.msgSeq)
      // 整份重写后的文件里所有 step 的最大值（包括非白名单行里的 step_index）
      try {
        const fullText = buf.subarray(0, parsed.lastLineEnd).toString('utf8')
        for (const line of fullText.split('\n')) {
          if (!line) continue
          try { const e = JSON.parse(line); if (Number.isFinite(Number(e.step_index))) maxStep = Math.max(maxStep, Number(e.step_index)) } catch { /* skip */ }
        }
      } catch { /* ignore */ }
      truncateAfterSeq = maxStep
    }

    const newMessages = parsed.messages
    const latestCursor = { byteOffset: startOffset + parsed.lastLineEnd }
    const statusNow = sum.killed ? 'deleted' : sum.archived ? 'archived' : 'active'

    if (isNew) {
      state.sessions[sid] = {
        cursor: stringifyCursor(cursor),
        baselinePos: stringifyCursor(baselinePos),
        sourcePath: filePath,
        workspace: sum.workspace,
        title: sum.title,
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
        const groupCursor = isLast ? latestCursor : { byteOffset: startOffset + 0 } // 中间批停在起点（保守，重扫同文件幂等）
        const payload = {
          host: HOST,
          agentId,
          sessionId: sid,
          workspace: sum.workspace,
          title: sum.title,
          sourcePath: filePath,
          status: statusNow === 'deleted' ? 'active' : statusNow, // deleted 由 session-status 同步，ingest 阶段按 active/archived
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
        rec.sourcePath = filePath
        rec.workspace = sum.workspace
        rec.title = sum.title
        if (!sum.killed) rec.status = sum.archived ? 'archived' : 'active'
        saveState(stateFile, state)
      }
    } else if (parsed.lastLineEnd > 0 || truncated) {
      // 只有被过滤的帧也没关系：推进游标到最新完整行
      rec.cursor = stringifyCursor(latestCursor)
    }

    if (!parsed.partial) {
      rec.fileSize = fileSize
      rec.fileMtimeMs = st.mtimeMs
    }
    rec.workspace = sum.workspace
    rec.title = sum.title
    rec.sourcePath = filePath
    if (!sum.killed) rec.status = sum.archived ? 'archived' : 'active'
    saveState(stateFile, state)

    // 归档：先把增量采完（上面已采），再同步 archived
    if (sum.archived && !sum.killed && prevStatusAtEntry !== 'archived') {
      const r2 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: 'archived', host: HOST, fetchImpl })
      if (r2.ok) { rec.status = 'archived'; saveState(stateFile, state) }
    }
    // killed：已删除同步
    if (sum.killed && (!tracked || tracked.status !== 'deleted')) {
      const r3 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: 'deleted', host: HOST, fetchImpl })
      if (r3.ok) { rec.status = 'deleted'; saveState(stateFile, state) }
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

      const sums = listSummaries()
      const seen = new Set()
      for (const sum of sums) {
        if (isStopped()) break
        if (sum.subagent) continue
        seen.add(sum.conversationId)
        try {
          const r = await processSession(state, sum, memoryUrl)
          if (r && r.error) summary.errors.push({ sessionId: sum.conversationId, error: r.error })
          if (r && Number.isFinite(r.sent)) summary.ingested += r.sent
          if (r && Number.isFinite(r.batches)) summary.batches += r.batches
          summary.sessions++
        } catch (e) {
          summary.errors.push({ sessionId: sum.conversationId, error: String((e && e.message) || e) })
        }
      }
      // 已跟踪但 DB 或磁盘消失：归档 → archived，否则 → deleted
      const archivedBySum = new Map(sums.map((s) => [s.conversationId, s.archived]))
      for (const [sid, rec] of Object.entries(state.sessions)) {
        if (seen.has(sid)) continue
        if (rec.status === 'deleted' || rec.status === 'archived' && archivedBySum.get(sid)) continue
        const fileGone = !fs.existsSync(rec.sourcePath || transcriptPath(sid))
        if (!fileGone && archivedBySum.get(sid) === undefined) continue // DB 没这条但文件还在：跳过保守
        const want = archivedBySum.get(sid) ? 'archived' : 'deleted'
        if (rec.status === want) continue
        const r2 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: want, host: HOST, fetchImpl })
        if (r2.ok) { rec.status = want; saveState(stateFile, state); summary.statuses++ }
        else summary.errors.push({ sessionId: sid, error: r2.error || `${want} status failed` })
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
    const tick = () => { if (isStopped()) return; scanOnce().catch((e) => log('agy transcript scan failed', e)) }
    timer = setInterval(tick, Math.max(1000, scanMs || 30000))
    if (typeof timer.unref === 'function') timer.unref()
    const t0 = setTimeout(tick, 50); if (t0.unref) t0.unref()
  }
  function stop() { if (timer) { clearInterval(timer); timer = null } }

  return { scanOnce, start, stop, _paths: { summariesDbPath, brainRoot, stateFile } }
}
