#!/usr/bin/env node
// SessionStart 钩子：把 Qoder 给的原始载荷记下来，并尽力登记当前会话。
// 载荷契约未核实，所以只做两件不会出错的事：落日志、按常见字段名找会话 ID 与目录。
// 无论如何都 exit 0，绝不拦会话。
import { appendFileSync, existsSync, mkdirSync, readFileSync, statSync, writeFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { loadConfig, log } from './lib.mjs'
import { sessionFile } from './sessions.mjs'

const event = process.argv[2] || 'SessionStart'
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

const SESSION_KEYS = ['session_id', 'sessionId', 'conversation_id', 'conversationId', 'chatSessionId']
const CWD_KEYS = ['cwd', 'workspace', 'workspacePath', 'project_dir', 'projectDir', 'workingDirectory', 'directory']
const TITLE_KEYS = ['title', 'session_title', 'sessionTitle', 'name']

function pick(obj, keys) {
  if (!obj || typeof obj !== 'object') return ''
  for (const k of keys) {
    const v = obj[k]
    if (typeof v === 'string' && v.trim()) return v.trim()
  }
  return ''
}

function find(obj, keys, depth = 0) {
  const direct = pick(obj, keys)
  if (direct || depth >= 2 || !obj || typeof obj !== 'object') return direct
  for (const v of Object.values(obj)) {
    if (v && typeof v === 'object') {
      const hit = find(v, keys, depth + 1)
      if (hit) return hit
    }
  }
  return ''
}

function recordHook(payload, raw) {
  mkdirSync(dirname(cfg.hookLog), { recursive: true })
  if (existsSync(cfg.hookLog) && statSync(cfg.hookLog).size > 512 * 1024) {
    const keep = readFileSync(cfg.hookLog, 'utf8').split('\n').filter(Boolean).slice(-200)
    writeFileSync(cfg.hookLog, keep.join('\n') + '\n', 'utf8')
  }
  appendFileSync(cfg.hookLog, JSON.stringify({
    at: new Date().toISOString(),
    event,
    payloadKeys: payload && typeof payload === 'object' ? Object.keys(payload) : null,
    raw: String(raw || '').slice(0, 4000),
  }) + '\n', 'utf8')
}

try {
  const raw = await readStdin()
  let payload = null
  try {
    payload = raw ? JSON.parse(raw) : null
  } catch {
    payload = null
  }
  recordHook(payload, raw)

  const sessionId = find(payload, SESSION_KEYS)
  const workspace = find(payload, CWD_KEYS)
  const title = find(payload, TITLE_KEYS)
  if (!sessionId) {
    log('hook-no-session-id', { event, keys: payload && typeof payload === 'object' ? Object.keys(payload) : null })
    process.exit(0)
  }

  mkdirSync(cfg.sessionsDir, { recursive: true })
  const file = sessionFile(cfg, sessionId)
  let prev = {}
  if (existsSync(file)) {
    try {
      prev = JSON.parse(readFileSync(file, 'utf8'))
    } catch {
      prev = {}
    }
  }
  const next = {
    sessionId,
    title: prev.title || title || sessionId,
    workspace: workspace || prev.workspace || '',
    createdAt: prev.createdAt || Date.now(),
    updatedAt: Date.now(),
  }
  writeFileSync(file, JSON.stringify(next, null, 2), 'utf8')
  log('hook-session-registered', { event, sessionId, workspace: next.workspace })
} catch (e) {
  log('hook-failed', { event, error: String(e?.message || e) })
}
process.exit(0)
