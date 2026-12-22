/**
 * DSH 原生会话增量白名单采集器（对话记忆升级 · 第一阶段，2026-12-23 老大授权派工）
 *
 * 数据源：`<sessionsRoot>/<wsDir>/<sessionId>/session.v4.jsonl.zstd`（多帧 zstd，每帧若干 JSONL 事件）
 *
 * 规则（与派工单 seq 1880 逐条对齐）：
 *   1. 会话级过滤：frame 0 元数据里 `origin === 'subagent'`、有 `parentSession`、或 `cwd` 属于
 *      maintenance 工作区 / DEFAULT_TRANSCRIPT_EXCLUDES 的直接跳过。
 *   2. 冷启动旧账不回填：状态文件不存在 ⇒ 记录 initializedAt，把当时磁盘上已存在会话的文件末尾
 *      记为 baselinePos（frameCount + byteOffset），不读存量历史；此后新建会话从头全采，存量会话
 *      续聊只采 baselinePos 之后新追加的帧。
 *   3. 增量与半帧保护：按 zstd 魔数扫描帧；已采过的帧不重解压；最后一帧正在落盘解压失败时，
 *      游标停在最后一个成功解压帧的末尾，不报错不跳过，留待下一轮补采。
 *   4. 严格白名单：
 *      - user: `user/message` 且 `data.source.kind === 'user'`；剔除 rpcId 以 `console-` 开头；
 *        再经通用注入围栏过滤；正文仅取字符串/text 块原样拼接（不 trim）。
 *      - assistant: `assistant/message` 且 `data.message.role === 'assistant'` 且
 *        `data.message.source.replayState.response.stopReason === 'stop'`；仅取 text 块
 *        （reasoning / tool-call 块整块丢弃）；正文原样不 trim。
 *   5. 分支编辑：任何事件 `surfaceOp.op === 'replace'`（有数字 startSeq/endSeq）记入
 *      `branchReplaces: [{startSeq, endSeq, bySeq: event.seq}]` 随本批上报。
 *   6. 归档 vs 删除：在 archivedSessionIds 或 archive 目录中的会话上报 archived（先补采增量再标）；
 *      已跟踪的会话文件从磁盘消失且不在 archive 目录 ⇒ POST /transcript/session-status deleted。
 *   7. 检查点铁律：只有 POST /transcript/ingest 返回 HTTP 200 且 ok===true 才推进本地游标；
 *      失败/超时不推进，下次扫描幂等重推；单批 >100 条自动分批，按批推进游标。
 *
 * 本文件只做「采集 + 上报」，不碰任何宿主运行时状态；所有路径/地址/时钟/HTTP 均可注入（隔离测试用）。
 */

import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import zlib from 'node:zlib'

import { DEFAULT_TRANSCRIPT_EXCLUDES } from './session-utils.mjs'
import {
  loadState, saveState, postIngest, postSessionStatus, isInjectionFence,
  parseCursor, stringifyCursor, INGEST_BATCH_MAX,
} from '../../../shared/transcript/client.mjs'

const ZSTD_MAGIC = Buffer.from([0x28, 0xb5, 0x2f, 0xfd])
const HOST = 'dsh'

// ── 路径小工具 ─────────────────────────────────────────────────────────────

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

// ── zstd 帧解析 ────────────────────────────────────────────────────────────

/** 用 Buffer.indexOf 找所有魔数位置（含 0）。 */
function findMagicOffsets(buf, from = 0) {
  const out = []
  let i = buf.indexOf(ZSTD_MAGIC, Math.max(0, from))
  while (i !== -1) {
    out.push(i)
    i = buf.indexOf(ZSTD_MAGIC, i + 1)
  }
  return out
}

/**
 * 尝试解压 buf[start..end) 的单个 zstd 帧；成功返回 utf8 文本，失败返回 null。
 */
function tryDecompressFrame(buf, start, end) {
  if (!(end > start)) return null
  try {
    return zlib.zstdDecompressSync(buf.subarray(start, end)).toString('utf8')
  } catch {
    return null
  }
}

/**
 * 解析「从 startOffset 起」的所有完整帧。
 * 返回 { frames:[{index,start,end,text}], nextFrameIndex, lastGoodEnd, partial:boolean }
 * - 第一帧起点 startOffset 必须是魔数起点（或 EOF 无帧）。
 * - 尾部最后一帧解压失败 ⇒ partial=true， frames 只含成功帧。
 * - 假魔数（压缩数据里偶然出现的魔数）导致的单帧解压失败：尝试把 end 延到下一个候选点再解。
 */
function scanFramesFrom(buf, startOffset, frameIndexBase) {
  const frames = []
  if (startOffset >= buf.length) {
    return { frames, nextFrameIndex: frameIndexBase, lastGoodEnd: startOffset, partial: false }
  }
  if (!(buf[startOffset] === 0x28 && buf[startOffset + 1] === 0xb5 && buf[startOffset + 2] === 0x2f && buf[startOffset + 3] === 0xfd)) {
    // 起点不是魔数（文件被重写/错位）——由调用方决定重扫
    return { frames, nextFrameIndex: frameIndexBase, lastGoodEnd: startOffset, partial: true, misaligned: true }
  }
  const offsets = findMagicOffsets(buf, startOffset)
  let idx = 0
  let frameIndex = frameIndexBase
  let lastGoodEnd = startOffset
  let partial = false
  while (idx < offsets.length) {
    const start = offsets[idx]
    if (start < startOffset) { idx++; continue }
    // 依次尝试最近的候选终点；成功即一帧
    let ok = false
    for (let j = idx + 1; j <= offsets.length; j++) {
      const end = j < offsets.length ? offsets[j] : buf.length
      const text = tryDecompressFrame(buf, start, end)
      if (text != null) {
        frames.push({ index: frameIndex, start, end, text })
        lastGoodEnd = end
        frameIndex++
        idx = j
        ok = true
        break
      }
    }
    if (!ok) {
      // 尾部帧不完整（正在落盘）或损坏：停在这里
      partial = true
      break
    }
  }
  return { frames, nextFrameIndex: frameIndex, lastGoodEnd, partial }
}

/** 仅统计帧数 + 末字节偏移（冷启动建立 baselinePos，不解压）。 */
function countFramesOnly(filePath) {
  let fd
  try {
    fd = fs.openSync(filePath, 'r')
    const st = fs.fstatSync(fd)
    const size = st.size
    const CHUNK = 1 << 20
    const buf = Buffer.allocUnsafe(CHUNK)
    let count = 0
    let lastCounted = -1
    let pos = 0
    while (pos < size) {
      const n = fs.readSync(fd, buf, 0, Math.min(CHUNK, size - pos), pos)
      if (n <= 0) break
      const chunk = buf.subarray(0, n)
      let i = chunk.indexOf(ZSTD_MAGIC)
      while (i !== -1) {
        const abs = pos + i
        if (abs > lastCounted) { count++; lastCounted = abs }
        i = chunk.indexOf(ZSTD_MAGIC, i + 1)
      }
      // 为跨块魔数留 3 字节重叠：下一块从 pos+n-3 读
      pos += n
      if (pos < size) pos -= 3
    }
    return { frameCount: count, byteOffset: size }
  } catch {
    return { frameCount: 0, byteOffset: 0 }
  } finally {
    try { if (fd != null) fs.closeSync(fd) } catch { /* ignore */ }
  }
}

/** 读 frame 0 元数据（只读头部有限字节，不解全文件）。 */
function readSessionMeta(filePath) {
  let fd
  try {
    fd = fs.openSync(filePath, 'r')
    const st = fs.fstatSync(fd)
    const cap = Math.min(st.size, 256 * 1024)
    const buf = Buffer.allocUnsafe(cap)
    const n = fs.readSync(fd, buf, 0, cap, 0)
    const data = buf.subarray(0, n)
    const offsets = findMagicOffsets(data, 0)
    if (!offsets.length || offsets[0] !== 0) return null
    let text = null
    for (let j = 1; j <= offsets.length; j++) {
      const end = j < offsets.length ? offsets[j] : data.length
      const t = tryDecompressFrame(data, 0, end)
      if (t != null) { text = t; break }
      if (j === offsets.length && end >= st.size) {
        // 文件本身只有一帧且未完整：尝试整段
        const t2 = tryDecompressFrame(data, 0, data.length)
        if (t2 != null) { text = t2; break }
      }
    }
    if (text == null) return null
    const firstLine = text.split('\n').find((l) => l.trim())
    if (!firstLine) return null
    const meta = JSON.parse(firstLine)
    return meta && typeof meta === 'object' ? meta : null
  } catch {
    return null
  } finally {
    try { if (fd != null) fs.closeSync(fd) } catch { /* ignore */ }
  }
}

// ── 内容提取 ──────────────────────────────────────────────────────────────

/** 从 content（数组或字符串）里按序拼接字符串 / type=text 的 .text；不改正文。 */
function extractUserBody(content) {
  if (typeof content === 'string') return content
  if (!Array.isArray(content)) return ''
  const parts = []
  for (const block of content) {
    if (typeof block === 'string') parts.push(block)
    else if (block && block.type === 'text' && typeof block.text === 'string') parts.push(block.text)
  }
  return parts.join('')
}

/** 从 assistant message.content 仅提取 type=text 块（丢 reasoning/tool-call），原样拼接。 */
function extractAssistantBody(content) {
  if (!Array.isArray(content)) return ''
  const parts = []
  for (const block of content) {
    if (block && block.type === 'text' && typeof block.text === 'string') parts.push(block.text)
  }
  return parts.join('')
}

function uidOf(ev) {
  const data = ev && ev.data
  return `seq:${ev.seq}:id:${(data && data.id) || (data && data.message && data.message.id) || ''}`
}

function tsOf(ev, fileMtime) {
  const t = ev && ev.time
  const parsed = typeof t === 'string' && !/^\d+(\.\d+)?$/.test(t) ? Date.parse(t) : NaN
  if (Number.isFinite(parsed)) return parsed
  const num = Number(t)
  if (Number.isFinite(num) && num > 0) return num
  return Number(fileMtime) || 0
}

/**
 * 过滤单个事件 → 0 或 1 条 message。
 * @returns {{message?:object, replace?:{startSeq:number,endSeq:number,bySeq:number}}}
 */
function filterEvent(ev, fileMtime) {
  if (!ev || typeof ev !== 'object') return {}
  const out = {}
  // 分支编辑（任何事件都可能带）
  const so = ev.surfaceOp
  if (so && typeof so === 'object' && so.op === 'replace' && Number.isFinite(so.startSeq) && Number.isFinite(so.endSeq)) {
    out.replace = { startSeq: Number(so.startSeq), endSeq: Number(so.endSeq), bySeq: Number(ev.seq) }
  }
  if (ev.type === 'user/message') {
    const data = ev.data || {}
    const src = data.source || {}
    if (src.kind !== 'user') return out
    if (String(src.rpcId || '').startsWith('console-')) return out
    const body = extractUserBody(data.content)
    if (body.trim().length === 0) return out
    if (isInjectionFence(body)) return out
    const msg = {
      role: 'user',
      body,
      tsMs: tsOf(ev, fileMtime),
      meta: {
        kind: 'user',
      },
      msgSeq: Number(ev.seq),
      msgUid: uidOf(ev),
    }
    if (typeof ev.seq === 'number' && Number.isFinite(ev.seq)) msg.msgSeq = ev.seq
    out.message = msg
    return out
  }
  if (ev.type === 'assistant/message') {
    const data = ev.data || {}
    const message = data.message || {}
    if (message.role !== 'assistant') return out
    const stopReason = message.source && message.source.replayState && message.source.replayState.response && message.source.replayState.response.stopReason
    if (stopReason !== 'stop') return out
    const body = extractAssistantBody(message.content)
    if (body.trim().length === 0) return out
    const msg = {
      role: 'assistant',
      body,
      tsMs: tsOf(ev, fileMtime),
      msgSeq: Number(ev.seq),
      msgUid: uidOf(ev),
      meta: { kind: 'assistant' },
    }
    out.message = msg
    return out
  }
  return out
}

// ── 采集器主体 ────────────────────────────────────────────────────────────

/**
 * @param {object} opts
 * @param {string} opts.agentId
 * @param {string} [opts.memoryUrl] 固定 memory 地址；空则用 resolveMemoryUrl()
 * @param {() => Promise<string>|string} [opts.resolveMemoryUrl]
 * @param {string} [opts.sessionsRoot] 默认 env DSH_SESSIONS_DIR 或 ~/.dsh/sessions
 * @param {string} [opts.stateFile] 默认 $DSH_HOME/console-host/transcript-collector-state.json
 * @param {string} [opts.archiveDir] 默认 ~/.dsh/dsh-session-archive
 * @param {string} [opts.workspaceStorageFile] 默认 ~/.dsh/storages/workspace.json
 * @param {string} [opts.maintenanceWorkspace] maintenance 工作区路径前缀（额外排除）
 * @param {string[]} [opts.excludes] 默认 DEFAULT_TRANSCRIPT_EXCLUDES
 * @param {number} [opts.scanMs] 轮询间隔；0 不 auto
 * @param {(m:string,err?:any)=>void} [opts.warn]
 * @param {Function} [opts.fetchImpl]
 * @param {() => boolean} [opts.isStopped]
 */
export function createTranscriptCollector(opts = {}) {
  const agentId = String(opts.agentId || '')
  const log = typeof opts.warn === 'function' ? opts.warn : () => {}
  const fetchImpl = opts.fetchImpl || fetch
  const home = os.homedir()
  const defaultDshHome = path.join(home, '.dsh')
  const sessionsRoot = asAbs(opts.sessionsRoot || process.env.DSH_SESSIONS_DIR || path.join(defaultDshHome, 'sessions'))
  const stateFile = asAbs(
    opts.stateFile ||
    (process.env.DSH_HOME
      ? path.join(process.env.DSH_HOME, 'console-host', 'transcript-collector-state.json')
      : path.join(defaultDshHome, 'console-host', 'transcript-collector-state.json'))
  )
  const archiveDir = asAbs(opts.archiveDir || path.join(defaultDshHome, 'dsh-session-archive'))
  const workspaceStorageFile = asAbs(opts.workspaceStorageFile || path.join(defaultDshHome, 'storages', 'workspace.json'))
  const excludes = Array.isArray(opts.excludes) && opts.excludes.length ? opts.excludes : DEFAULT_TRANSCRIPT_EXCLUDES
  const maintenanceWorkspace = opts.maintenanceWorkspace || ''
  const scanMs = Number(opts.scanMs) || 0
  const isStopped = typeof opts.isStopped === 'function' ? opts.isStopped : () => false
  const now = typeof opts.now === 'function' ? opts.now : () => Date.now()

  let timer = null
  let scanning = false

  // 诊断用快照（最近一次 scan 的摘要）
  const last = { at: 0, incoming: 0, ingested: 0, batches: 0, errors: [], baselineCreated: false }

  async function getMemoryUrl() {
    if (opts.memoryUrl) return String(opts.memoryUrl).trim()
    if (typeof opts.resolveMemoryUrl === 'function') {
      try { return String((await opts.resolveMemoryUrl()) || '').trim() } catch { return '' }
    }
    return ''
  }

  function archivedIdsNow() {
    const ids = new Set()
    try {
      if (fs.existsSync(workspaceStorageFile)) {
        const parsed = JSON.parse(fs.readFileSync(workspaceStorageFile, 'utf8'))
        const list = parsed && parsed.global && parsed.global.archivedSessionIds
        if (Array.isArray(list)) for (const id of list) if (typeof id === 'string' && id.trim()) ids.add(id.trim())
      }
    } catch { /* ignore */ }
    try {
      if (fs.existsSync(archiveDir)) {
        for (const name of fs.readdirSync(archiveDir)) {
          const m = name.match(/session-[0-9a-zA-Z_-]{8,}/)
          if (m) ids.add(m[0])
        }
      }
    } catch { /* ignore */ }
    return ids
  }

  /** 枚举磁盘上所有会话目录 → [{sessionId(dirName), filePath, wsDir}] */
  function listSessionFiles() {
    const out = []
    if (!fs.existsSync(sessionsRoot)) return out
    let wsEnts = []
    try { wsEnts = fs.readdirSync(sessionsRoot, { withFileTypes: true }) } catch { return out }
    for (const wsEnt of wsEnts) {
      if (!wsEnt.isDirectory()) continue
      const wsDir = path.join(sessionsRoot, wsEnt.name)
      let sessionEnts = []
      try { sessionEnts = fs.readdirSync(wsDir, { withFileTypes: true }) } catch { continue }
      for (const sEnt of sessionEnts) {
        if (!sEnt.isDirectory()) continue
        const filePath = path.join(wsDir, sEnt.name, 'session.v4.jsonl.zstd')
        if (!fs.existsSync(filePath)) continue
        out.push({ dirName: sEnt.name, filePath })
      }
    }
    return out
  }

  /** 冷启动：把所有现有会话的当前末尾记为 baselinePos，不读历史。 */
  function buildBaselineState() {
    const state = { version: 1, initializedAt: now(), sessions: {} }
    for (const { dirName, filePath } of listSessionFiles()) {
      let meta = null
      try { meta = readSessionMeta(filePath) } catch { meta = null }
      if (!meta) continue
      if (meta.origin === 'subagent' || meta.parentSession) continue
      if (isExcludedCwd(meta.cwd, excludes, maintenanceWorkspace)) continue
      const sid = String(meta.id || dirName)
      let st = null
      try { st = fs.statSync(filePath) } catch { continue }
      const { frameCount, byteOffset } = countFramesOnly(filePath)
      state.sessions[sid] = {
        cursor: stringifyCursor({ frameCount, byteOffset }),
        baselinePos: stringifyCursor({ frameCount, byteOffset }),
        sourcePath: filePath,
        workspace: String(meta.cwd || '').trim(),
        title: '',
        status: 'active',
        fileSize: st.size,
        fileMtimeMs: st.mtimeMs,
      }
    }
    return state
  }

  /**
   * 处理单个会话文件：解析增量帧，产出待上报批次并逐批 POST。
   * 只有每批 POST 成功才落盘推进该批 cursor。
   */
  async function processSessionImpl(state, sid, filePath, { archived, memoryUrl }) {
    const tracked = state.sessions[sid]
    const isNew = !tracked
    let baselinePos = isNew ? { frameCount: 0, byteOffset: 0 } : (parseCursor(tracked.baselinePos) || { frameCount: 0, byteOffset: 0 })
    // 存量旧会话（冷启动基线里已登记，cursor 停在 baselinePos）：续聊时只采 baselinePos 之后追加的帧。
    let cursor = isNew ? { frameCount: 0, byteOffset: 0 } : (parseCursor(tracked.cursor) || baselinePos)
    let st
    try { st = fs.statSync(filePath) } catch { return { skipped: true, reason: 'stat-failed' } }
    const fileMtime = st.mtimeMs
    const fileSize = st.size

    // 已跟踪且文件未变：跳过（但归档状态变化仍要走 session-status）
    if (!isNew && tracked.fileSize === fileSize && tracked.fileMtimeMs === st.mtimeMs && tracked.status === (archived ? 'archived' : 'active')) {
      return { skipped: true, reason: 'unchanged' }
    }

    let buf
    try { buf = fs.readFileSync(filePath) } catch { return { skipped: true, reason: 'read-failed' } }

    // 首次跟踪（新建会话）或已跟踪：解析 meta（标题/工作区）
    let meta = null
    try { meta = readSessionMeta(filePath) } catch { meta = null }
    if (meta) {
      if (meta.origin === 'subagent' || meta.parentSession) return { skipped: true, reason: 'subagent' }
      if (isExcludedCwd(meta.cwd, excludes, maintenanceWorkspace)) return { skipped: true, reason: 'excluded' }
    }

    const prevStatus = tracked ? tracked.status : 'active'
    let startOffset = cursor.byteOffset || 0
    // 文件被重写/变小/错位：从 baselinePos 重扫（依赖 msgUid 幂等去重）
    // 存量旧会话（baselinePos.byteOffset>0）被重写时也不能回填基线前的旧账——回到 baseline 起扫。
    const baseOffset = baselinePos.byteOffset || 0
    let rewritten = false
    if (!isNew) {
      const magicAt = buf.length >= startOffset + 4 &&
        buf[startOffset] === 0x28 && buf[startOffset + 1] === 0xb5 && buf[startOffset + 2] === 0x2f && buf[startOffset + 3] === 0xfd
      if (buf.length < startOffset || (startOffset > 0 && startOffset < buf.length && !magicAt)) {
        rewritten = true
        startOffset = baseOffset <= buf.length ? baseOffset : 0
        cursor = { ...baselinePos, lastSeq: cursor.lastSeq }
      }
    }
    // 如果 startOffset === buf.length（无新帧）也不是重写
    if (startOffset > buf.length) { startOffset = buf.length }

    const scan = scanFramesFrom(buf, startOffset, startOffset === baseOffset ? (baselinePos.frameCount || 0) : (cursor.frameCount || 0))
    // 若起点错位（rewritten 后从0开始应该对齐；若仍 misaligned 说明文件头坏了）
    if (scan.misaligned) {
      return { skipped: true, reason: 'misaligned' }
    }

    // 逐帧解析事件 → 消息 + branchReplaces + title
    const newMessages = [] // 每条带 __frameInfo（所在帧的 index/start/end）与该条在该帧内是否最后一条
    const replaces = []
    let title = tracked ? tracked.title || '' : ''
    let workspace = (meta && meta.cwd) || (tracked && tracked.workspace) || ''
    let frameCursor = { frameCount: cursor.frameCount || 0, byteOffset: cursor.byteOffset || 0, lastSeq: cursor.lastSeq }
    let lastSeq = cursor.lastSeq

    for (const frame of scan.frames) {
      frameCursor = { frameCount: frame.index + 1, byteOffset: frame.end, lastSeq }
      let frameLastMsg = null
      for (const line of frame.text.split('\n')) {
        if (!line) continue
        let ev
        try { ev = JSON.parse(line) } catch { continue }
        if (ev && ev.type === 'session/title' && ev.data && ev.data.title) {
          title = String(ev.data.title).trim()
        }
        const f = filterEvent(ev, fileMtime)
        if (f.replace) replaces.push(f.replace)
        if (f.message) {
          if (Number.isFinite(f.message.msgSeq)) lastSeq = f.message.msgSeq
          frameLastMsg = f.message
          // 每条消息记录所在帧的起止：批次若未到该帧最后一条消息，
          // 游标只能停在「该帧起点」（frameCount=frame.index, byteOffset=frame.start），
          // 下轮重扫同帧（后端按 msgUid 幂等去重）绝不漏掉同帧后段消息。
          f.message.__frameInfo = {
            frameIndex: frame.index,
            frameStart: frame.start,
            frameEnd: frame.end,
            frameEndCursor: { frameCount: frame.index + 1, byteOffset: frame.end, lastSeq },
          }
          newMessages.push(f.message)
        }
      }
      // 本帧最后一条消息（若有）才是「可推进到 frame.end」的那条
      if (frameLastMsg && frameLastMsg.__frameInfo) frameLastMsg.__frameInfo.isFrameLast = true
    }
    for (const m of newMessages) {
      if (!m.__frameInfo) continue
      if (!m.__frameInfo.isFrameLast) m.__frameInfo.frameEndCursor = null
    }

    const latestCursor = { ...frameCursor }
    const isArchivedNow = archived === true
    const statusForPayload = isArchivedNow ? 'archived' : 'active'

    // 标题兜底：首条 user 消息 body 截前 60 字
    if (!title) {
      const firstUser = newMessages.find((m) => m.role === 'user')
      if (firstUser) title = firstUser.body.replace(/\s+/g, ' ').trim().slice(0, 60)
    }

    if (isNew && !tracked) {
      state.sessions[sid] = {
        cursor: stringifyCursor(cursor),
        baselinePos: stringifyCursor(baselinePos),
        sourcePath: filePath,
        workspace,
        title,
        status: prevStatus === 'deleted' ? 'deleted' : 'active',
        fileSize: isNew ? 0 : (tracked ? tracked.fileSize : 0),
        fileMtimeMs: isNew ? 0 : (tracked ? tracked.fileMtimeMs : 0),
      }
    }
    const rec = state.sessions[sid]

    // 上报
    let sent = 0
    let batches = 0
    let lastOkCursor = null
    if (newMessages.length > 0 || replaces.length > 0 || isNew) {
      // 分批（≤100）。branchReplaces 仅第 1 批携带（后续批传 []）。
      const groups = []
      for (let i = 0; i < Math.max(1, Math.ceil(newMessages.length / INGEST_BATCH_MAX)); i++) {
        groups.push(newMessages.slice(i * INGEST_BATCH_MAX, (i + 1) * INGEST_BATCH_MAX))
      }
      for (let gi = 0; gi < groups.length; gi++) {
        const g = groups[gi]
        const isLast = gi === groups.length - 1
        // 批次游标：只有该批最后一条消息是它所在帧的最后一条（或整轮最后一批）时，
        // 才可推进到该帧末尾；否则停在「该帧起点」（保守），下轮重扫同帧由后端 msgUid 幂等去重。
        let groupCursor
        if (!g.length) {
          groupCursor = latestCursor
        } else {
          const lastMsg = g[g.length - 1]
          const info = lastMsg.__frameInfo
          if (info && (info.isFrameLast || isLast)) {
            groupCursor = info.frameEndCursor || { frameCount: info.frameIndex + 1, byteOffset: info.frameEnd, lastSeq: Number(lastMsg.msgSeq) }
          } else if (info) {
            groupCursor = { frameCount: info.frameIndex, byteOffset: info.frameStart, lastSeq: Number(lastMsg.msgSeq) }
          } else {
            groupCursor = latestCursor
          }
        }
        const payload = {
          host: HOST,
          agentId,
          sessionId: sid,
          workspace,
          title,
          sourcePath: filePath,
          status: statusForPayload,
          cursor: stringifyCursor(groupCursor),
          baselinePos: stringifyCursor(baselinePos),
          branchReplaces: gi === 0 ? replaces : [],
          truncateAfterSeq: null,
          messages: g.map(({ __frameInfo, ...m }) => m),
        }
        const r = await postIngest({ memoryUrl, agentId, payload, fetchImpl })
        batches++
        if (!r.ok) {
          // 已成功的前序批次游标已推进；失败批次不推进
          if (lastOkCursor) {
            rec.cursor = stringifyCursor(lastOkCursor)
            rec.fileSize = 0 // 强制下轮重读
            rec.fileMtimeMs = 0
            saveState(stateFile, state)
          }
          return { sent, batches, error: r.error || 'ingest failed', status: r.status, lastOkCursor }
        }
        lastOkCursor = groupCursor
        sent += g.length
        // 每批成功即推进游标并落盘
        rec.cursor = stringifyCursor(groupCursor)
        rec.baselinePos = stringifyCursor(baselinePos)
        rec.sourcePath = filePath
        rec.workspace = workspace
        rec.title = title
        rec.status = isArchivedNow ? 'archived' : rec.status === 'deleted' ? 'deleted' : 'active'
        saveState(stateFile, state)
      }
    } else if (rewritten || scan.frames.length > 0) {
      // 无新消息/无 replace，但有新帧（如纯工具帧 tool/call 等全被过滤）：
      // 推进游标到最新完整帧末尾，避免下轮重复解压已扫过的纯工具帧。
      rec.cursor = stringifyCursor(latestCursor)
      saveState(stateFile, state)
    }

    // 记录文件指纹（下次未变则跳过）—— 只有本轮无半帧/无错误时才记；
    // 半帧或失败时文件指纹保持旧值，下一轮仍会重读该文件并补采。
    if (!scan.partial) {
      rec.fileSize = fileSize
      rec.fileMtimeMs = st.mtimeMs
    }
    rec.workspace = workspace
    rec.title = title
    rec.sourcePath = filePath
    if (!isArchivedNow && rec.status !== 'deleted') rec.status = 'active'
    saveState(stateFile, state)

    // 归档：补采完增量后再发 session-status
    if (isArchivedNow && prevStatus !== 'archived') {
      const r2 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: 'archived', host: HOST, fetchImpl })
      if (r2.ok) {
        rec.status = 'archived'
        saveState(stateFile, state)
      }
    }
    return { sent, batches, lastOkCursor, cursor: latestCursor, partial: scan.partial }
  }

  async function scanOnce() {
    if (scanning) return { skipped: true, reason: 'scanning' }
    scanning = true
    const summary = { at: now(), incoming: 0, ingested: 0, batches: 0, errors: [], baselineCreated: false, sessions: 0 }
    try {
      const memoryUrl = await getMemoryUrl()
      if (!memoryUrl) {
        summary.errors.push('memoryUrl 未就绪')
        return summary
      }
      let state = loadState(stateFile)
      if (!state) {
        // 冷启动：建立基线（存量旧账不回填）
        state = buildBaselineState()
        state.initializedAt = now()
        saveState(stateFile, state)
        summary.baselineCreated = true
        summary.sessions = Object.keys(state.sessions).length
        last.baselineCreated = true
        last.at = summary.at
        return summary
      }
      if (!state.sessions) state.sessions = {}
      if (!state.initializedAt) state.initializedAt = now()

      const archivedIds = archivedIdsNow()
      const files = listSessionFiles()
      const seen = new Set()
      for (const { dirName, filePath } of files) {
        if (isStopped()) break
        let meta = null
        try { meta = readSessionMeta(filePath) } catch { meta = null }
        if (!meta) continue
        if (meta.origin === 'subagent' || meta.parentSession) continue
        if (isExcludedCwd(meta.cwd, excludes, maintenanceWorkspace)) continue
        const sid = String(meta.id || dirName)
        seen.add(sid)
        const archived = archivedIds.has(sid)
        try {
          const r = await processSessionImpl(state, sid, filePath, { archived, memoryUrl })
          if (r && r.error) summary.errors.push({ sessionId: sid, error: r.error })
          if (r && Number.isFinite(r.sent)) summary.ingested += r.sent
          if (r && Number.isFinite(r.batches)) summary.batches += r.batches
          summary.sessions++
        } catch (e) {
          summary.errors.push({ sessionId: sid, error: String((e && e.message) || e) })
        }
      }
      // 归档但文件已不在磁盘（archive 目录会移走文件）：仅对已跟踪且未标 archived 的发 session-status archived；其它消失的标 deleted
      for (const [sid, rec] of Object.entries(state.sessions)) {
        if (seen.has(sid)) continue
        if (rec.status === 'deleted' || rec.status === 'archived') continue
        if (archivedIds.has(sid)) {
          const r2 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: 'archived', host: HOST, fetchImpl })
          if (r2.ok) { rec.status = 'archived'; saveState(stateFile, state) }
          else summary.errors.push({ sessionId: sid, error: r2.error || 'archived status failed' })
        } else {
          const r2 = await postSessionStatus({ memoryUrl, agentId, sessionId: sid, status: 'deleted', host: HOST, fetchImpl })
          if (r2.ok) { rec.status = 'deleted'; saveState(stateFile, state) }
          else summary.errors.push({ sessionId: sid, error: r2.error || 'deleted status failed' })
        }
      }
      last.at = summary.at
      last.incoming = summary.ingested
      last.ingested += summary.ingested
      last.batches += summary.batches
      if (summary.errors.length) last.errors = summary.errors.slice(-5)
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
    const tick = () => {
      if (isStopped()) return
      scanOnce().catch((e) => log('transcript-collector scan failed', e))
    }
    // 首轮稍后执行，避免阻塞插件启动
    timer = setInterval(tick, Math.max(1000, scanMs || 30000))
    if (typeof timer.unref === 'function') timer.unref()
    setTimeout(tick, 50).unref?.()
  }

  function stop() {
    if (timer) { clearInterval(timer); timer = null }
  }

  return { scanOnce, start, stop, getLastSummary: () => ({ ...last }), _paths: { sessionsRoot, stateFile, archiveDir, workspaceStorageFile } }
}
