#!/usr/bin/env node
// Historical Node host regression reference; not a v2 runtime acceptance test.
// 对话记忆升级第二阶段 · 真后端隔离 E2E（2026-12-23 fish）
// 起隔离 console-memory.exe / console-mcp.exe（临时数据目录 + 随机端口），
// 用三端合成源（DSH zstd / AGY transcript_full.jsonl + SQLite / Codex rollout.jsonl + SQLite）
// 走完整采集→入库→检索→维护提炼闭环。
// 绝不碰正式端口 19391/19395 与生产 local/data；finally 强杀所有子进程并删临时目录。
import assert from 'node:assert/strict'
import { randomBytes } from 'node:crypto'
import { spawn, execFileSync } from 'node:child_process'
import fs from 'node:fs'
import http from 'node:http'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'
import zlib from 'node:zlib'
import { DatabaseSync } from 'node:sqlite'
import { pathToFileURL } from 'node:url'

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')), '..')
const TEST_BIN = process.env.UC_TEST_BIN_DIR || path.join(ROOT, 'rust', 'target', 'debug')
const MEM_EXE = path.join(TEST_BIN, 'console-memory.exe')
const MCP_EXE = path.join(TEST_BIN, 'console-mcp.exe')

let passes = 0
let failures = 0
function ok(name, cond, detail) {
  if (cond) { passes++; console.log('  PASS ' + name) }
  else { failures++; console.log('  FAIL ' + name + (detail !== undefined ? ' | ' + JSON.stringify(detail).slice(0, 400) : '')) }
}

// ── 空闲端口 ───────────────────────────────────────────────────────────────
function freePort() {
  return new Promise((resolve, reject) => {
    const s = net.createServer()
    s.once('error', reject)
    s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => resolve(p)) })
  })
}

const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-transcript-e2e-'))
const dataRoot = path.join(tmpRoot, 'data')
fs.mkdirSync(path.join(dataRoot, 'memory'), { recursive: true })
const maintToken = randomBytes(32).toString('hex')
fs.writeFileSync(path.join(dataRoot, 'maintenance-auth.json'), JSON.stringify({agentId: 'dot', token: maintToken}), {mode: 0o600})
const memoryPort = await freePort()
const memoryUrl = `http://127.0.0.1:${memoryPort}`

const children = []
function killTree(child) {
  try { child.kill() } catch { /* ignore */ }
  if (process.platform === 'win32' && child.pid) {
    try {
      execFileSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], { stdio: 'ignore' })
    } catch { /* ignore */ }
  }
}

let memProc = null
let mcpProc = null

async function waitHttp(url, timeoutMs = 30000) {
  const t0 = Date.now()
  while (Date.now() - t0 < timeoutMs) {
    try {
      const r = await fetch(url, { signal: AbortSignal.timeout(2000) })
      if (r.ok || r.status === 400 || r.status === 404) return true
      if (r.status === 401 || r.status === 403) return true // listening
    } catch { /* retry */ }
    await new Promise((r) => setTimeout(r, 250))
  }
  return false
}

async function httpJson(url, { method = 'GET', body, headers } = {}) {
  const r = await fetch(url, {
    method,
    headers: { ...(body !== undefined ? { 'content-type': 'application/json' } : {}), ...(headers || {}) },
    body: body !== undefined ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(30000),
  })
  let j = null
  try { j = await r.json() } catch { j = null }
  return { status: r.status, body: j }
}

try {
  // ── 起 console-memory ───────────────────────────────────────────────────
  const memLog = fs.openSync(path.join(tmpRoot, 'memory.log'), 'w')
  memProc = spawn(MEM_EXE, [], {
    cwd: ROOT,
    env: {
      ...process.env,
      CONSOLE_DATA_ROOT: dataRoot,
      MEM3_PORT: String(memoryPort),
      MEM3_EMBED: '0',
      CONSOLE_INTERNAL_TOKEN: '',
    },
    stdio: ['ignore', memLog, memLog],
    windowsHide: true,
  })
  children.push(memProc)
  const up = await waitHttp(`${memoryUrl}/stats`)
  if (!up) throw new Error('console-memory 未就绪；日志：' + fs.readFileSync(path.join(tmpRoot, 'memory.log'), 'utf8').slice(-800))
  ok('console-memory 隔离实例就绪（port ' + memoryPort + '）', true)

  // ══════════════════════════════════════════════════════════════════════
  // 准备三端合成源
  // ══════════════════════════════════════════════════════════════════════
  const ws1 = 'D:\\e2e\\proj 一字不差工作区' // 带中文/空格
  const src = path.join(tmpRoot, 'sources')
  fs.mkdirSync(src, { recursive: true })

  // DSH：sessions/<ws>/<sid>/session.v4.jsonl.zstd
  const dshRoot = path.join(src, 'dshSessions'); const dshWs = path.join(dshRoot, '--D-e2e--')
  function dshFile(sid, frames) {
    const d = path.join(dshWs, sid); fs.mkdirSync(d, { recursive: true })
    const f = path.join(d, 'session.v4.jsonl.zstd')
    fs.writeFileSync(f, Buffer.concat(frames.map((x) => (Buffer.isBuffer(x) ? x : zlib.zstdCompressSync(Buffer.from(typeof x === 'string' ? x : JSON.stringify(x), 'utf8'))))))
    return f
  }
  const dshMeta = (id) => ({ type: 'session', version: 4, id, createdAt: 1797966000000, cwd: ws1, isSeeded: false, delegationDepth: 0 })
  const dshUser = (seq, text, opts = {}) => ({ type: 'user/message', seq, time: 1797966158000 + seq, data: { content: [{ type: 'text', text }], source: { kind: opts.kind || 'user', rpcId: opts.rpcId || 'rpc-' + seq }, role: 'user', id: 'du-' + seq } })
  const dshAsst = (seq, text, stopReason = 'stop', phaseOpts = {}) => ({ type: 'assistant/message', seq, time: 1797966158000 + seq, data: { turn: 1, step: 1, message: { role: 'assistant', id: 'da-' + seq, content: [{ type: 'reasoning', text: 'r' }, ...(text != null ? [{ type: 'text', text }] : []), { type: 'tool-call', text: 't' }], source: { replayState: { response: { stopReason } } } } } })
  const dshOld = 'session-e2e-dsh-old-01'
  const dshOldF = dshFile(dshOld, [dshMeta(dshOld), dshUser(1, 'DSH旧账'), dshAsst(2, '旧账回复')])
  const dshNew = 'session-e2e-dsh-new-02'

  // AGY：conversation_summaries.db + brain/<cid>/.system_generated/logs/transcript_full.jsonl
  const agyRoot = path.join(src, 'agy'); fs.mkdirSync(agyRoot, { recursive: true })
  const agyDb = path.join(agyRoot, 'conversation_summaries.db')
  {
    const db = new DatabaseSync(agyDb)
    db.exec(`CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', workspace_uris TEXT NOT NULL DEFAULT '', parent_conversation_id TEXT NOT NULL DEFAULT '', killed INTEGER NOT NULL DEFAULT 0)`)
    db.exec(`CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL)`)
    db.exec(`CREATE TABLE conversations_fts (conversation_id TEXT, archived INTEGER NOT NULL DEFAULT 0)`)
    const uri = JSON.stringify([`file:///${ws1.replace(/\\/g, '/').replace(':', '%3A')}`])
    db.prepare('INSERT INTO conversation_summaries VALUES (?,?,?,?,?)').run('conv-e2e-agy-old-01', 'AGY旧', uri, '', 0)
    db.prepare('INSERT INTO conversations_fts VALUES (?,0)').run('conv-e2e-agy-old-01')
    db.prepare('INSERT INTO conversation_summaries VALUES (?,?,?,?,?)').run('conv-e2e-agy-sub-02', '子代理', uri, 'conv-e2e-agy-old-01', 0)
    db.prepare('INSERT INTO conversations_fts VALUES (?,0)').run('conv-e2e-agy-sub-02')
    db.close()
  }
  function agyFile(cid, entries) {
    const d = path.join(agyRoot, 'brain', cid, '.system_generated', 'logs'); fs.mkdirSync(d, { recursive: true })
    const f = path.join(d, 'transcript_full.jsonl')
    fs.writeFileSync(f, entries.map((e) => JSON.stringify(e)).join('\n') + '\n'); return f
  }
  agyFile('conv-e2e-agy-old-01', [{ step_index: 1, source: 'USER_EXPLICIT', type: 'USER_INPUT', content: '<USER_REQUEST>\nAGY旧账\n</USER_REQUEST>' }])
  function agyDbAdd(id, parent = '') {
    const db = new DatabaseSync(agyDb)
    const uri = JSON.stringify([`file:///${ws1.replace(/\\/g, '/').replace(':', '%3A')}`])
    db.prepare('INSERT INTO conversation_summaries VALUES (?,?,?,?,?)').run(id, 'AGY新', uri, parent, 0)
    db.prepare('INSERT INTO conversations_fts VALUES (?,0)').run(id)
    db.close()
  }

  // Codex：state_5.sqlite + rollout jsonl
  const codexHome = path.join(src, 'codex'); fs.mkdirSync(codexHome, { recursive: true })
  const codexDb = path.join(codexHome, 'state_5.sqlite')
  {
    const db = new DatabaseSync(codexDb)
    db.exec(`CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, cwd TEXT, archived INTEGER DEFAULT 0, title TEXT, name TEXT, first_user_message TEXT, source TEXT, thread_source TEXT, originator TEXT, attached_thread_parent_id TEXT, project_id TEXT)`)
    db.exec(`CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT, position INTEGER, updated_at_ms INTEGER)`)
    db.exec(`CREATE TABLE project_roots (project_id TEXT, path TEXT, position INTEGER)`)
    db.prepare("INSERT INTO projects VALUES ('p1','E2E','0',0)").run()
    db.prepare('INSERT INTO project_roots VALUES (?,?,0)').run('p1', ws1)
    db.close()
  }
  function codexRollout(id, entries) {
    const d = path.join(codexHome, 'sessions'); fs.mkdirSync(d, { recursive: true })
    const f = path.join(d, `rollout-${id}.jsonl`)
    fs.writeFileSync(f, entries.map((e) => JSON.stringify(e)).join('\n') + '\n'); return f
  }
  const cxOld = 'th-e2e-old-01'
  codexRollout(cxOld, [{ timestamp: '2026-12-23T03:00:00Z', ordinal: 1, type: 'response_item', payload: { type: 'message', role: 'user', id: 'u1', content: [{ type: 'input_text', text: 'Codex旧账' }] } }])
  {
    const db = new DatabaseSync(codexDb)
    db.prepare('INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?)').run(cxOld, '\\\\?\\' + path.join(codexHome, 'sessions', `rollout-${cxOld}.jsonl`), ws1, 0, '旧', '', '', 'vscode', 'user', 'Codex Desktop', '', 'p1')
    db.close()
  }
  // 子代理 codex 线程（应跳过）
  codexRollout('th-e2e-sub-02', [{ timestamp: '2026-12-23T03:00:00Z', ordinal: 1, type: 'response_item', payload: { type: 'message', role: 'user', id: 'u1', content: [{ type: 'input_text', text: 'Codex子代理话' }] } }])
  {
    const db = new DatabaseSync(codexDb)
    db.prepare('INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?)').run('th-e2e-sub-02', '\\\\?\\' + path.join(codexHome, 'sessions', 'rollout-th-e2e-sub-02.jsonl'), ws1, 0, '子', '', '', '{"subagent":{"other":"x"}}', 'subagent', 'Codex Desktop', '', 'p1')
    db.close()
  }

  // 三端 collector（共享同一 memoryUrl）
  const dshMod = await import(pathToFileURL(path.join(ROOT, 'host/plugin/lib/transcript-collector.mjs')).href)
  const agyMod = await import(pathToFileURL(path.join(ROOT, 'host/legacy-node-antigravity/lib/transcript-collector.mjs')).href)
  const cxMod = await import(pathToFileURL(path.join(ROOT, 'host/legacy-node-codex/lib/transcript-collector.mjs')).href)
  const dshC = dshMod.createTranscriptCollector({ agentId: 'fish', memoryUrl, sessionsRoot: dshRoot, stateFile: path.join(tmpRoot, 'state-dsh.json'), archiveDir: path.join(tmpRoot, 'dsh-archive'), workspaceStorageFile: path.join(tmpRoot, 'dsh-ws.json'), scanMs: 0, warn: () => {}, fetchImpl: fetch })
  const agyC = agyMod.createAgyTranscriptCollector({ agentId: 'antigravity', memoryUrl, summariesDbPath: agyDb, brainRoot: path.join(agyRoot, 'brain'), stateFile: path.join(tmpRoot, 'state-agy.json'), scanMs: 0, warn: () => {}, fetchImpl: fetch })
  const cxC = cxMod.createCodexTranscriptCollector({ agentId: 'codex', memoryUrl, codexHome, stateFile: path.join(tmpRoot, 'state-codex.json'), scanMs: 0, warn: () => {}, fetchImpl: fetch })

  // ── 冷启动：三端各建基线（旧账 0 上报） ───────────────────────────────
  await dshC.scanOnce(); await agyC.scanOnce(); await cxC.scanOnce()
  let sr = await httpJson(`${memoryUrl}/transcript/search?query=E2E`)
  ok('冷启动后旧账 0 入库（三端都未上报）', (sr.body?.count ?? 0) === 0, sr.body)

  // ── 旧会话续聊 + 新会话全采 ─────────────────────────────────────────────
  // DSH 旧会话续聊
  fs.appendFileSync(dshOldF, Buffer.concat([zlib.zstdCompressSync(Buffer.from(JSON.stringify(dshUser(3, '【E2E-DSH】续聊新话 一字不差😆')) + '\n')), zlib.zstdCompressSync(Buffer.from(JSON.stringify(dshAsst(4, '【E2E-DSH】续聊回复')) + '\n'))]))
  // DSH 新会话（基线之后创建才全采）——含多空行/缩进/被过滤噪音
  dshFile(dshNew, [dshMeta(dshNew), dshUser(10, '【E2E-DSH】旧账不回填后新会话首条😆\n\n  保留缩进'), dshAsst(11, '【E2E-DSH】正式回复\n  缩进  '), dshAsst(12, null, 'toolUse'), dshUser(13, '【办公室自动提醒】x', { rpcId: 'console-wake-1' }), dshUser(14, 'time', { kind: 'time-context' })])
  // AGY 新会话
  agyDbAdd('conv-e2e-agy-new-03')
  agyFile('conv-e2e-agy-new-03', [
    { step_index: 1, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:00Z', content: '<USER_REQUEST>\n【E2E-AGY】新会话用户话😆  \n  缩进保留\n</USER_REQUEST><ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>' },
    { step_index: 2, source: 'MODEL', type: 'PLANNER_RESPONSE', created_at: '2026-12-23T03:00:01Z', content: '【E2E-AGY】正式回复', thinking: '思考' },
    { step_index: 3, source: 'MODEL', type: 'PLANNER_RESPONSE', created_at: '2026-12-23T03:00:02Z', content: '中间带工具', tool_calls: [{ id: 'x' }] },
    { step_index: 4, source: 'SYSTEM_SDK', type: 'SYSTEM_MESSAGE', content: 'system' },
  ])
  // Codex 新会话
  const cxNew = 'th-e2e-new-03'
  codexRollout(cxNew, [
    { timestamp: '2026-12-23T03:00:00Z', ordinal: 1, type: 'response_item', payload: { type: 'message', role: 'user', id: 'u1', content: [{ type: 'input_text', text: '【E2E-CX】新会话用户话😆\n  缩进保留  ' }] } },
    { timestamp: '2026-12-23T03:00:01Z', ordinal: 2, type: 'response_item', payload: { type: 'message', role: 'assistant', id: 'a2', phase: 'commentary', content: [{ type: 'output_text', text: '中间播报' }] } },
    { timestamp: '2026-12-23T03:00:02Z', ordinal: 3, type: 'response_item', payload: { type: 'message', role: 'assistant', id: 'a3', phase: 'final_answer', content: [{ type: 'output_text', text: '【E2E-CX】正式回复\n  带空行😆' }] } },
    { timestamp: '2026-12-23T03:00:03Z', ordinal: 4, type: 'response_item', payload: { type: 'reasoning', content: [{ type: 'text', text: '思考' }] } },
  ])
  {
    const db = new DatabaseSync(codexDb)
    db.prepare('INSERT INTO threads VALUES (?,?,?,?,?,?,?,?,?,?,?,?)').run(cxNew, '\\\\?\\' + path.join(codexHome, 'sessions', `rollout-${cxNew}.jsonl`), ws1, 0, '新', '', '', 'vscode', 'user', 'Codex Desktop', '', 'p1')
    db.close()
  }
  await dshC.scanOnce(); await agyC.scanOnce(); await cxC.scanOnce()

  sr = await httpJson(`${memoryUrl}/transcript/search?query=E2E&limit=50&contextWindow=1`)
  const items = sr.body?.items || []
  const bodies = items.map((i) => i.body)
  ok('三端共入库（>=8 条）', (sr.body?.count || 0) >= 8, { count: sr.body?.count, bodies })
  ok('逐字原样：AGY 用户话保留首尾空格😆/多行', bodies.includes('【E2E-AGY】新会话用户话😆  \n  缩进保留\n') || sr.body.items.some((i) => i.body === '【E2E-AGY】新会话用户话😆  \n  缩进保留'), bodies)
  ok('逐字原样：DSH 新会话保留多空行与缩进', bodies.some((b) => b === '【E2E-DSH】旧账不回填后新会话首条😆\n\n  保留缩进'), bodies)
  ok('逐字原样：Codex 保留首尾空格/多行', bodies.some((b) => b === '【E2E-CX】新会话用户话😆\n  缩进保留  '), bodies)
  ok('旧账 0 泄漏（DSH/AGY/Codex 旧账文本都不在结果里）', !bodies.some((b) => /DSH旧账|AGY旧账|Codex旧账/.test(b)), bodies)
  ok('噪音 0 漏网（提醒/上下文/中间播报/思考/子代理）', !bodies.some((b) => /办公室自动提醒|time-context|中间带工具|中间播报|思考|子代理话|system/.test(b)), bodies)
  ok('子代理 AGY/Codex 会话 0 入库', !bodies.some((b) => /AGY.*子代理|Codex子代理话/.test(b)), bodies)

  // ── 检索与前后文定位（直接用 HTTP 验证，后再经 console-mcp 再验） ─────────
  const hitAgg = sr.body.items.find((i) => i.body.startsWith('【E2E-AGY】新会话用户话'))
  ok('检索命中带 context（同会话前后文）', Array.isArray(hitAgg?.context) && hitAgg.context.some((c) => /正式回复/.test(c.body || '')), hitAgg?.context)
  const ctx = await httpJson(`${memoryUrl}/transcript/context`, { method: 'POST', body: { txId: hitAgg?.txId, window: 2 } })
  ok('transcript/context 按 txId 定位前后文', ctx.status === 200 && ctx.body?.ok === true && Array.isArray(ctx.body?.messages || ctx.body?.context), ctx.body)

  // ── 分支替换（DSH surfaceOp） + 归档 + 删除 ──────────────────────────────
  // 给 DSH 旧会话追加 replace 帧（把 seq 3..4 替换为 seq 5 新分支）
  fs.appendFileSync(dshOldF, zlib.zstdCompressSync(Buffer.from(JSON.stringify({ type: 'user/message', seq: 5, time: 1797966159000, surfaceOp: { op: 'replace', startSeq: 3, endSeq: 4 }, data: { content: [{ type: 'text', text: '【E2E-DSH】分支编辑后的新话' }], source: { kind: 'user', rpcId: 'rpc-5' }, role: 'user', id: 'du-5' } }) + '\n')))
  await dshC.scanOnce()
  sr = await httpJson(`${memoryUrl}/transcript/search?query=${encodeURIComponent('续聊新话')}&limit=10`)
  ok('分支替换后旧分支默认搜不到（superseded_branch）', !(sr.body?.items || []).some((i) => /续聊新话/.test(i.body || '')), sr.body?.items?.map((i) => i.body))
  sr = await httpJson(`${memoryUrl}/transcript/search?query=${encodeURIComponent('分支编辑后的新话')}&limit=10`)
  ok('分支编辑后的新话可搜到', (sr.body?.count ?? 0) >= 1, sr.body)

  // 归档：AGY 某会话 archived=1
  agyDbAdd('conv-e2e-agy-arch-04')
  agyFile('conv-e2e-agy-arch-04', [{ step_index: 1, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:00Z', content: '<USER_REQUEST>\n【E2E-AGY-ARCH】归档会话原话\n</USER_REQUEST>' }])
  await agyC.scanOnce()
  { const db = new DatabaseSync(agyDb); db.prepare('UPDATE conversations_fts SET archived=1 WHERE conversation_id=?').run('conv-e2e-agy-arch-04'); db.close() }
  await agyC.scanOnce()
  sr = await httpJson(`${memoryUrl}/transcript/search?query=${encodeURIComponent('E2E-AGY-ARCH')}&limit=10`)
  ok('归档会话原话仍可搜到（保留可查）', (sr.body?.count ?? 0) >= 1, sr.body)

  // 删除：DSH 一新会话物理删除
  const dshDel = 'session-e2e-dsh-del-05'
  const dshDelF = dshFile(dshDel, [dshMeta(dshDel), dshUser(1, '【E2E-DSH-DEL】将被删除')])
  await dshC.scanOnce()
  sr = await httpJson(`${memoryUrl}/transcript/search?query=${encodeURIComponent('E2E-DSH-DEL')}&limit=10`)
  ok('删除前可搜到', (sr.body?.count ?? 0) >= 1, sr.body)
  fs.rmSync(path.dirname(dshDelF), { recursive: true, force: true })
  await dshC.scanOnce()
  sr = await httpJson(`${memoryUrl}/transcript/search?query=${encodeURIComponent('E2E-DSH-DEL')}&limit=10`)
  ok('删除同步后立即搜不到', (sr.body?.count ?? 0) === 0, sr.body)

  // 截断重写：AGY 会话文件变小重写带 truncateAfterSeq
  const agyTrunc = 'conv-e2e-agy-trunc-06'
  agyDbAdd(agyTrunc)
  const agyTruncF = agyFile(agyTrunc, [
    { step_index: 11, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:00Z', content: '<USER_REQUEST>\n【E2E-AGY-TRUNC】截断前1\n</USER_REQUEST>' },
    { step_index: 12, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:01Z', content: '<USER_REQUEST>\n【E2E-AGY-TRUNC】截断前2\n</USER_REQUEST>' },
    { step_index: 13, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:02Z', content: '<USER_REQUEST>\n【E2E-AGY-TRUNC】截断前3\n</USER_REQUEST>' },
  ])
  await agyC.scanOnce()
  sr = await httpJson(`${memoryUrl}/transcript/search?query=${encodeURIComponent('E2E-AGY-TRUNC')}&limit=10`)
  ok('截断前 3 条可搜', (sr.body?.count ?? 0) >= 3, sr.body)
  // 重写为更小：只有 step 3（小于旧 11-13，旧条应 superseded_branch；新条 3 active）
  fs.writeFileSync(agyTruncF, JSON.stringify({ step_index: 3, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:03Z', content: '<USER_REQUEST>\n【E2E-AGY-TRUNC】重写后新条\n</USER_REQUEST>' }) + '\n')
  await agyC.scanOnce()
  sr = await httpJson(`${memoryUrl}/transcript/search?query=${encodeURIComponent('E2E-AGY-TRUNC')}&limit=10`)
  ok('截断回退后旧条被 superseded_branch（旧 11-13 默认不搜出）', !(sr.body.items || []).some((i) => /截断前/.test(i.body)), sr.body.items?.map((i) => i.body))
  ok('截断重写后新条可搜', (sr.body.items || []).some((i) => /重写后新条/.test(i.body)), sr.body.items?.map((i) => i.body))

  // ── console-mcp.exe JSON-RPC 验证检索/上下文/维护闭环 ─────────────────
  const mcpLog = fs.openSync(path.join(tmpRoot, 'mcp.log'), 'w')
  mcpProc = spawn(MCP_EXE, [], {
    cwd: ROOT,
    env: {
      ...process.env,
      CONSOLE_AGENT_ID: 'dot',
      CONSOLE_MAINTENANCE_TOKEN: maintToken,
      CONSOLE_DATA_ROOT: dataRoot,
      MEM3_PORT: String(memoryPort),
      CONSOLE_PORT: '1', // 不连控制面
      // ⚠️ 关键：禁止 console-mcp 探测不到控制面时自动拉起 release 版 console-supervisor
      //    （2026-12-23 实撞：它会间接启动 release console-memory 并锁住临时数据目录）。
      CONSOLE_NO_AUTO_ENSURE: '1',
    },
    stdio: ['pipe', 'pipe', mcpLog],
    windowsHide: true,
  })
  children.push(mcpProc)
  let mcpBuf = ''
  const mcpWaiters = new Map()
  mcpProc.stdout.on('data', (chunk) => {
    mcpBuf += chunk.toString('utf8')
    let idx
    while ((idx = mcpBuf.indexOf('\n')) >= 0) {
      const line = mcpBuf.slice(0, idx).trim(); mcpBuf = mcpBuf.slice(idx + 1)
      if (!line) continue
      let msg; try { msg = JSON.parse(line) } catch { continue }
      const w = mcpWaiters.get(msg.id)
      if (w) { mcpWaiters.delete(msg.id); w(msg) }
    }
  })
  let rpcId = 0
  function mcpRpc(method, params, timeoutMs = 30000) {
    const id = ++rpcId
    return new Promise((resolve, reject) => {
      const t = setTimeout(() => { mcpWaiters.delete(id); reject(new Error('mcp rpc timeout ' + method)) }, timeoutMs)
      mcpWaiters.set(id, (msg) => { clearTimeout(t); resolve(msg) })
      mcpProc.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    })
  }
  const init = await mcpRpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'transcript-e2e', version: '0' } })
  ok('console-mcp 初始化', Boolean(init?.result), init)
  const callTool = async (name, args) => {
    const r = await mcpRpc('tools/call', { name, arguments: args })
    const content = r?.result?.content || []
    const text = content.map((c) => c.text || '').join('')
    let parsed = null; try { parsed = JSON.parse(text) } catch { parsed = text }
    return { raw: r, parsed }
  }
  // 通过 memory_call 调 transcript_search
  const ts1 = await callTool('memory_call', { tool: 'transcript_search', args: { query: 'E2E-CX', contextWindow: 1, limit: 5 } })
  const p1 = ts1.parsed?.data?.ok === true ? ts1.parsed.data : ts1.parsed
  ok('console-mcp memory_call(transcript_search) 跨端检索命中 Codex 原话', ts1.parsed && (JSON.stringify(ts1.parsed).includes('E2E-CX')), ts1.parsed)
  // 通过 console_tools action=call 调 transcript_context
  const c1 = await callTool('console_tools', { action: 'call', name: 'transcript_context', args: { txId: hitAgg?.txId, window: 2 } })
  ok('console_tools(action=call, transcript_context) 前后文定位成功', c1.parsed && (JSON.stringify(c1.parsed).includes('E2E-AGY')), c1.parsed)

  // ── 维护提炼完整闭环 ──────────────────────────────────────────────────
  // 严格模式：身份头自身不足，其他 agent 即使拿到测试令牌也不可领取。
  const spoofStatus = await httpJson(`${memoryUrl}/maint/status`, { headers: {'x-mem3-agent':'dot'} })
  ok('严格模式拒绝无专用凭据的身份冒充', spoofStatus.status === 403)
  const wrongOwner = await httpJson(`${memoryUrl}/maint/claim`, {method:'POST',body:{kind:'extract',owner:'dot'},headers:{'x-mem3-agent':'fish','x-console-maintenance-token':maintToken}})
  ok('严格模式拒绝其他 agent 和伪造 owner', wrongOwner.status === 403)
  const legacyClaim = await httpJson(`${memoryUrl}/tasks/test-legacy/claim`, {method:'POST',body:{},headers:{'x-mem3-agent':'dot','x-console-maintenance-token':maintToken}})
  ok('严格模式旧 claim 入口退休', legacyClaim.status === 410)

  // 1) maint_status
  const st = await callTool('memory_call', { tool: 'maint_status', args: {} })
  ok('maint_status 返回双门控看盘', st.parsed && (st.parsed.unextractedMessages !== undefined || st.parsed.gate !== undefined || st.parsed.ok === true), st.parsed)

  // 2) 先写一条旧竞争档条目（供后续 correction 纠正）
  const pw = await callTool('memory_call', { tool: 'pool_write', args: { workspace: ws1, kind: 'rule', body: '[2026-12-22] E2E 旧规则：由大肥鱼跑日常维护' } })
  let oldItemId = pw.parsed?.id || pw.parsed?.data?.id
  let oldVersion = pw.parsed?.version ?? pw.parsed?.data?.version ?? 1
  ok('先写一条旧竞争档条目成功', Number.isFinite(Number(oldItemId)), pw.parsed)

  // 3) maint_claim(force:true) 拿齐三端原话与 safetyFence/existingMemories
  const claim = await callTool('memory_call', { tool: 'maint_claim', args: { kind: 'extract', force: true } })
  const cl = claim.parsed?.data?.ok === true ? claim.parsed.data : claim.parsed
  ok('maint_claim(force) 领取成功', cl && cl.claimed === true && cl.token && cl.taskId, cl && { ok: cl.ok, claimed: cl.claimed, taskId: cl.taskId, reason: cl.reason })
  const transcripts = cl?.transcripts || []
  ok('maint_claim 带 safetyFence', typeof cl?.safetyFence === 'string' && cl.safetyFence.length > 0, cl?.safetyFence)
  ok('maint_claim 三端原话齐全（含 dsh/antigravity/codex）', ['dsh', 'antigravity', 'codex'].every((h) => transcripts.some((t) => t.host === h)), transcripts.map((t) => t.host))
  ok('maint_claim 带 existingMemories（含刚写旧条目）', Array.isArray(cl?.existingMemories) && cl.existingMemories.some((m) => Number(m.id) === Number(oldItemId)), cl?.existingMemories?.slice(0, 3))

  // 找一条 user tx 与一条 assistant tx
  const sameWs = t => String(t.workspace || '').replaceAll('\\', '/').toLowerCase() === ws1.replaceAll('\\', '/').toLowerCase()
  const userTx = transcripts.find((t) => sameWs(t) && t.role === 'user' && /E2E-AGY|E2E-CX|E2E-DSH/.test(t.body))
  const asstTx = transcripts.find((t) => sameWs(t) && t.role === 'assistant' && /E2E-/.test(t.body))
  ok('候选含 user 与 assistant 原话', Boolean(userTx && asstTx), { user: userTx?.txId, asst: asstTx?.txId })

  // 4) 故意违规：只引用 assistant txId 的 stance=decision → 必须被 ai-summary-as-user-quote 拦截，检查点 0 推进
  const bad = await callTool('memory_call', { tool: 'maint_apply', args: { taskId: cl.taskId, token: cl.token, op: 'apply', result: { entries: [{ action: 'write', stance: 'decision', eventKind: 'rule', workspace: ws1, body: '[2026-12-23] 伪造决定：拿AI回复冒充用户拍板', sourceTxIds: [asstTx.txId] }] } } })
  const badP = bad.parsed?.data?.ok === false ? bad.parsed.data : bad.parsed
  ok('违规提交被 ai-summary-as-user-quote 拦截', badP && badP.ok === false && badP.code === 'ai-summary-as-user-quote', bad.parsed)
  // 检查点未推进：maint_status unextracted 不变
  const stAfterBad = await callTool('memory_call', { tool: 'maint_status', args: {} })
  const ub = stAfterBad.parsed?.unextractedMessages ?? stAfterBad.parsed?.data?.unextractedMessages ?? stAfterBad.parsed?.extract?.unextractedMessages
  const ub0 = st.parsed?.unextractedMessages ?? st.parsed?.data?.unextractedMessages ?? st.parsed?.extract?.unextractedMessages
  ok('违规提交后 unextractedMessages 检查点未推进', ub0 !== undefined && ub === ub0, { before: ub0, after: ub })

  // 5) 提交合法修订结果：decision + skip_duplicate（对旧条目）+ correction（supersedesItemId + expectedVersion）+ 绝对日期
  const goodResult = {
    entries: [
      { action: 'write', stance: 'decision', eventKind: 'rule', workspace: ws1, body: '[2026-12-23] E2E 用户拍板：对话记忆升级三端采集按白名单执行。', sourceTxIds: [userTx.txId] },
      { action: 'skip_duplicate', existingItemId: Number(oldItemId), sourceTxIds: [userTx.txId] },
      { action: 'write', stance: 'correction', eventKind: 'rule', workspace: ws1, body: '[2026-12-23 纠正] E2E 旧规则改由 Dot 执行日常维护。', sourceTxIds: [userTx.txId, asstTx.txId], supersedesItemId: Number(oldItemId), expectedVersion: Number(oldVersion) },
    ],
    skippedCount: 1,
  }
  const applyRes = await callTool('memory_call', { tool: 'maint_apply', args: { taskId: cl.taskId, token: cl.token, op: 'apply', result: goodResult } })
  const ap = applyRes.parsed?.data?.ok !== undefined ? applyRes.parsed.data : applyRes.parsed
  ok('合法提炼 maint_apply 返回 ok:true', ap && ap.ok === true, ap)
  ok('检查点归零（unextractedMessages=0）', (ap?.checkpointedMessages ?? 0) > 0, ap)

  // 6) memory_get 查回新条目带 sourceRefs；旧条目变 superseded
  const writtenIds = ap?.writtenIds || []
  const newId = writtenIds[0]
  const corrId = writtenIds[1] ?? writtenIds[0]
  ok('写出新条目带 id', Number.isFinite(Number(newId)), writtenIds)
  const got = await callTool('memory_get', { domain: 'memory', id: Number(newId) })
  const gp = got.parsed?.data?.ok !== undefined ? got.parsed.data : got.parsed
  const item = gp?.item || gp
  ok('memory_get 新条目带完整 sourceRefs 原话溯源', Array.isArray(item?.sourceRefs) && item.sourceRefs.length >= 1, { id: newId, sourceRefs: item?.sourceRefs })
  // 纠正条目（writtenIds 第二条）应带 correction stance 的 sourceRefs
  const corrGot = await callTool('memory_get', { domain: 'memory', id: Number(corrId) })
  const cgp = corrGot.parsed?.data?.ok !== undefined ? corrGot.parsed.data : corrGot.parsed
  const corrItem = cgp?.item || cgp
  ok('纠正条目 sourceRefs 含 correction stance', Array.isArray(corrItem?.sourceRefs) && corrItem.sourceRefs.some((r) => r.stance === 'correction'), { id: corrId, sourceRefs: corrItem?.sourceRefs })
  const oldGot = await callTool('memory_get', { domain: 'memory', id: Number(oldItemId) })
  const ogp = oldGot.parsed?.data?.ok !== undefined ? oldGot.parsed.data : oldGot.parsed
  const oldItem = ogp?.item || ogp
  ok('被纠正旧竞争档条目状态变为 superseded', oldItem?.status === 'superseded', { id: oldItemId, status: oldItem?.status })

  const stFinal = await callTool('memory_call', { tool: 'maint_status', args: {} })
  const uf = stFinal.parsed?.unextractedMessages ?? stFinal.parsed?.data?.unextractedMessages ?? stFinal.parsed?.extract?.unextractedMessages
  ok('maint_status 最终检查点 0', uf === 0, { uf, st: stFinal.parsed })
} catch (e) {
  failures++
  console.log('  FAIL(exception) ' + String(e && e.stack || e))
} finally {
  for (const c of children) killTree(c)
  await new Promise((r) => setTimeout(r, 800))
  try { fs.rmSync(tmpRoot, { recursive: true, force: true }) } catch { /* ignore */ }
}
console.log(`\nSUMMARY ${passes}/${passes + failures} passed`)
process.exit(failures ? 1 : 0)
