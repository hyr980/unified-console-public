#!/usr/bin/env node
// UC 生命周期钩子（Qoder 插件版）：stdin JSON 进、stdout JSON 出，无宿主 SDK 依赖。
// 覆盖四类事件：
//   - SessionStart       会话登记（沿用原 session-hook 的逻辑）
//   - UserPromptSubmit   首轮 /inject 记忆注入 + inbox 排队唤醒注入
//   - PostToolUse        记录一次工具调用（供情绪聚合）
//   - Stop               聚合本轮工具调用，POST /emotion2/round 上报
// 状态落在一个 JSON 文件（原子写），不依赖 node:sqlite —— Qoder 自带 node 版本未知，
// 用 node:sqlite 在 22.5~23.3 需要 --experimental-sqlite，会在 import 阶段静默挂掉。
// 任何异常都吞掉并 exit 0，绝不拦宿主会话。
import { existsSync, mkdirSync, readFileSync, renameSync, writeFileSync } from 'node:fs'
import { join } from 'node:path'
import { buildToolCheckEvent, hashWorkspaceKey, renderMoodInjection } from './emotion.mjs'
import { loadConfig, log } from './lib.mjs'
import { sessionFile } from './sessions.mjs'

const cfg = loadConfig()

function readStdin(timeoutMs = 1500) {
  return new Promise((resolve) => {
    let buf = ''
    const done = (v) => { clearTimeout(timer); resolve(v) }
    const timer = setTimeout(() => done(buf), timeoutMs)
    process.stdin.setEncoding('utf8')
    process.stdin.on('data', (c) => { buf += c })
    process.stdin.on('end', () => done(buf))
    process.stdin.on('error', () => done(buf))
  })
}

function field(obj, keys, depth = 0) {
  if (!obj || typeof obj !== 'object') return ''
  for (const k of keys) {
    const v = obj[k]
    if (typeof v === 'string' && v.trim()) return v.trim()
  }
  if (depth >= 2) return ''
  for (const v of Object.values(obj)) {
    if (v && typeof v === 'object') {
      const hit = field(v, keys, depth + 1)
      if (hit) return hit
    }
  }
  return ''
}

const SESSION_KEYS = ['session_id', 'sessionId', 'conversation_id', 'conversationId', 'chatSessionId']
const CWD_KEYS = ['cwd', 'workspace', 'workspacePath', 'project_dir', 'projectDir', 'workingDirectory', 'directory']
const PROMPT_KEYS = ['prompt', 'message', 'text', 'user_prompt']

function additional(event, text) {
  if (!text || !text.trim()) return {}
  return { hookSpecificOutput: { hookEventName: event, additionalContext: text.trim() } }
}

// Qoder 用 Claude 风格工具名（Write/Read/Bash…），emotion.mjs 的收集认的是
// write_file/read_file/bash 这类下划线名。不映射会全落到「具名 MCP」兜底，
// checkKey 质量变差。这里只做名字映射，参数（file_path/command）原样透传。
const TOOL_NAME_MAP = {
  Write: 'write_file', Edit: 'edit_file', NotebookEdit: 'edit_file', MultiEdit: 'edit_file',
  Read: 'read_file', Glob: 'glob', Grep: 'grep_search', LS: 'list_dir',
  Bash: 'bash', Shell: 'shell', PowerShell: 'powershell',
}
function normalizeToolName(name) {
  const s = String(name || '').trim()
  return TOOL_NAME_MAP[s] || s
}

// ── 状态：单 JSON 文件，读-改-写 + 原子 rename ──────────────────────
function stateDir() {
  return join(cfg.stateDir, 'emotion')
}
function stateFile() {
  return join(stateDir(), 'state.json')
}
function emptyState() {
  return { turns: {}, tools: {}, flushed: {}, injections: {}, mood: {}, prompts: {} }
}
function loadState() {
  const base = emptyState()
  try {
    const raw = readFileSync(stateFile(), 'utf8')
    const s = JSON.parse(raw)
    for (const k of Object.keys(base)) {
      if (s[k] && typeof s[k] === 'object' && !Array.isArray(s[k])) base[k] = s[k]
    }
  } catch { /* 没有或损坏都按空状态，绝不拦会话 */ }
  return base
}
function saveState(s) {
  try {
    mkdirSync(stateDir(), { recursive: true })
    const tmp = `${stateFile()}.${process.pid}.tmp`
    writeFileSync(tmp, JSON.stringify(s), 'utf8')
    renameSync(tmp, stateFile())
  } catch (e) {
    log('state-save-failed', { error: String(e?.message || e) })
  }
}

// Qoder 的 hook 载荷里没有稳定轮次号。用计数器：UserPromptSubmit 时 +1，
// PostToolUse / Stop 读当前值，保证同一轮的工具调用归到同一 turn。
function currentTurn(s, session) {
  return String(s.turns[session] || 0)
}
function bumpTurn(s, session) {
  const n = Number(currentTurn(s, session)) + 1
  s.turns[session] = n
  return String(n)
}

async function fetchOpening() {
  const url = `${cfg.memoryUrl}/inject?budget=8000`
  try {
    const r = await fetch(url, {
      headers: { 'x-mem3-agent': cfg.agentId },
      signal: AbortSignal.timeout(1500),
    })
    if (!r.ok) return ''
    const d = await r.json()
    if (d?.ok === true && typeof d.text === 'string' && d.text.trim()) return d.text.trim()
  } catch { /* 记忆后端失败不拦会话 */ }
  return ''
}

async function fetchMood() {
  try {
    const r = await fetch(`${cfg.memoryUrl}/emotion2/state?view=items&maxItems=2`, {
      headers: { 'x-mem3-agent': cfg.agentId },
      signal: AbortSignal.timeout(1200),
    })
    if (!r.ok) return ''
    const d = await r.json()
    if (d?.ok !== true) return ''
    return renderMoodInjection(d) || ''
  } catch {
    return ''
  }
}

// 心境只在变化时注入一次；同一文案不重复刷屏。
function claimMood(s, session, mood) {
  if (!session) return ''
  const old = String(s.mood[session] || '')
  if (mood === old) return ''
  s.mood[session] = mood
  return mood
}

// 首轮注入按会话冻结：拿到非空文本才冻，失败不冻（下次重试），避免后端抖动把空串冻死。
function claimOpening(s, session) {
  if (!session) return ''
  return String(s.injections[session] || '')
}
function freezeOpening(s, session, text) {
  if (!session || !text) return
  s.injections[session] = text
}

// inbox 排队唤醒：仅注入本会话还没清掉的那几条，正文按 seq 让会话自己用 office_call 读。
function queuedWakes(session) {
  const dir = cfg.inboxDir
  if (!session || !existsSync(join(dir, `${session}.jsonl`))) return ''
  let lines = []
  try {
    lines = readFileSync(join(dir, `${session}.jsonl`), 'utf8').split('\n').filter(Boolean).map((l) => {
      try { return JSON.parse(l) } catch { return null }
    }).filter(Boolean)
  } catch { return '' }
  const recent = lines.slice(-10)
  if (!recent.length) return ''
  const tips = recent.map((l) => {
    const seq = Number(l.seq) > 0 ? `（seq ${l.seq}）` : ''
    return l.text ? `${l.text}${seq}` : `办公室有新消息${seq}`
  })
  return ['【办公室排队提醒】这些提醒已到但还没被读走：', ...tips.map((t) => `- ${t}`), '请用 office_call(read_messages) 按 seq 读取正文并处理。'].join('\n')
}

async function postEmotionRound(payload) {
  try {
    await fetch(`${cfg.memoryUrl}/emotion2/round`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'x-mem3-agent': cfg.agentId },
      body: JSON.stringify(payload),
      signal: AbortSignal.timeout(2000),
    })
  } catch { /* 上报失败不拦会话 */ }
}

async function handleHook(input) {
  const event = String(input?.hook_event_name || input?.event || '')
  const session = field(input, SESSION_KEYS)
  const cwd = field(input, CWD_KEYS)
  if (!event || !session) return {}

  if (event === 'SessionStart') {
    // 保留原 session-hook 的登记语义：把会话快照写下来，由守护进程上报。
    try {
      mkdirSync(cfg.sessionsDir, { recursive: true })
      const file = sessionFile(cfg, session)
      let prev = {}
      if (existsSync(file)) {
        try { prev = JSON.parse(readFileSync(file, 'utf8')) } catch { prev = {} }
      }
      writeFileSync(file, JSON.stringify({
        sessionId: session,
        title: prev.title || field(input, ['title', 'session_title', 'name']) || session,
        workspace: cwd || prev.workspace || '',
        createdAt: prev.createdAt || Date.now(),
        updatedAt: Date.now(),
      }, null, 2), 'utf8')
    } catch (e) {
      log('hook-session-register-failed', { error: String(e?.message || e) })
    }
    return {}
  }

  const s = loadState()
  try {
    if (event === 'UserPromptSubmit') {
      bumpTurn(s, session)
      const prompt = field(input, PROMPT_KEYS)
      if (prompt) s.prompts[session] = prompt

      const opening = claimOpening(s, session) || await fetchOpening()
      if (opening) freezeOpening(s, session, opening)

      const mood = await fetchMood()
      const moodText = claimMood(s, session, mood)
      const wakes = queuedWakes(session)
      const parts = [opening, moodText, wakes].filter(Boolean)
      saveState(s)
      return additional(event, parts.join('\n\n'))
    }

    if (event === 'PostToolUse' || event === 'PostToolUseFailure') {
      const turn = currentTurn(s, session)
      const ev = buildToolCheckEvent({
        toolName: normalizeToolName(field(input, ['tool_name', 'toolName'])),
        toolInput: input.tool_input || input.toolInput || null,
        isError: event === 'PostToolUseFailure' || Boolean(input.tool_response?.isError),
        errorCode: input.errorCode || input.tool_response?.errorCode || input.tool_response?.code || null,
        cwd,
        workspace: cwd,
      })
      const call = field(input, ['tool_use_id', 'toolUseId']) || `${Date.now()}-${Math.random().toString(16).slice(2)}`
      if (!s.tools[session]) s.tools[session] = {}
      if (!s.tools[session][turn]) s.tools[session][turn] = []
      const arr = s.tools[session][turn]
      if (!arr.some((x) => x.call === call)) {
        const cutoff = Date.now() - 7 * 86400000
        const fresh = arr.filter((x) => Number(x.seen) >= cutoff)
        fresh.push({
          call,
          is_error: ev.ok ? 0 : 1,
          seen: Date.now(),
          tool_name: ev.tool,
          check_key: ev.checkKey,
          check_label: ev.checkLabel,
          error_code: ev.errorCode,
        })
        s.tools[session][turn] = fresh.slice(-64)
      }
      saveState(s)
      return {}
    }

    if (event === 'Stop') {
      const turn = currentTurn(s, session)
      const flushed = s.flushed[session] || []
      if (!flushed.includes(turn)) {
        const arr = (s.tools[session] && s.tools[session][turn]) || []
        flushed.push(turn)
        s.flushed[session] = flushed.slice(-64)
        // 只清本轮工具，并做 7 天兜底清理
        if (s.tools[session]) {
          delete s.tools[session][turn]
          const cutoff = Date.now() - 7 * 86400000
          for (const t of Object.keys(s.tools[session])) {
            if ((s.tools[session][t] || []).every((x) => Number(x.seen) < cutoff)) delete s.tools[session][t]
          }
        }
        saveState(s)
        if (arr.length > 0) {
          const toolFails = arr.reduce((n, x) => n + (Number(x.is_error) ? 1 : 0), 0)
          const toolEvents = arr.slice(0, 32).map((x) => ({
            tool: String(x.tool_name || ''),
            checkKey: x.check_key || null,
            checkLabel: x.check_label || null,
            ok: !Number(x.is_error),
            errorCode: x.error_code || null,
          }))
          await postEmotionRound({
            roundId: turn,
            sessionId: session,
            workspaceKey: hashWorkspaceKey(cwd),
            steps: arr.length,
            toolCalls: arr.length,
            toolFails,
            wallAt: Date.now(),
            toolEvents,
          })
        }
      }
      return {}
    }
  } catch (e) {
    log('hook-event-failed', { event, error: String(e?.message || e) })
  }

  return {}
}

let output = {}
try {
  output = await handleHook(JSON.parse(await readStdin()))
} catch (e) {
  log('hook-failed', { error: String(e?.message || e) })
}
process.stdout.write(JSON.stringify(output) + '\n')
