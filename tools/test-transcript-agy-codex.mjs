#!/usr/bin/env node
// Historical Node host regression reference; not a v2 runtime acceptance test.
// 对话记忆升级第二阶段 · AGY + Codex 采集器隔离测试（2026-12-23 fish）
// 合成 SQLite（conversation_summaries / conversations_fts / conversation_parents；state_5 / threads）
// + 合成 transcript_full.jsonl / rollout.jsonl + 本地 mock HTTP server。
// 只读隔离目录，不碰正式服务/数据。
import http from 'node:http'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import { pathToFileURL } from 'node:url'

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')), '..')
const agy = await import(pathToFileURL(path.join(ROOT, 'host/legacy-node-antigravity/lib/transcript-collector.mjs')).href)
const codex = await import(pathToFileURL(path.join(ROOT, 'host/legacy-node-codex/lib/transcript-collector.mjs')).href)

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-transcript-agy-codex-'))
let passes = 0, failures = 0
function ok(name, cond, detail) {
  if (cond) { passes++; console.log('  PASS  ' + name) }
  else { failures++; console.log('  FAIL  ' + name + (detail !== undefined ? ' | ' + JSON.stringify(detail).slice(0, 260) : '')) }
}

// mock server
let received = [], statusCalls = []
const server = http.createServer((req, res) => {
  const chunks = []
  req.on('data', (c) => chunks.push(c))
  req.on('end', () => {
    const body = JSON.parse(Buffer.concat(chunks).toString('utf8') || '{}')
    if (req.url === '/transcript/ingest') {
      received.push({ body, agent: req.headers['x-mem3-agent'] })
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ data: { ok: true }, ok: true }))
    } else if (req.url === '/transcript/session-status') {
      statusCalls.push({ body, agent: req.headers['x-mem3-agent'] })
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ data: { ok: true }, ok: true }))
    } else { res.writeHead(404); res.end('{}') }
  })
})
await new Promise((r) => server.listen(0, '127.0.0.1', r))
const memoryUrl = `http://127.0.0.1:${server.address().port}`

// ═══════════════════ Antigravity ═══════════════════
console.log('[1] AGY：冷启动基线/旧会话续聊/新会话全采/白名单/半行/截断恢复/归档/删除/子代理')
{
  const agyRoot = path.join(tmp, 'agy')
  const brainRoot = path.join(agyRoot, 'brain')
  fs.mkdirSync(brainRoot, { recursive: true })
  const dbPath = path.join(agyRoot, 'conversation_summaries.db')
  let db = new DatabaseSync(dbPath)
  db.exec(`CREATE TABLE conversation_summaries (conversation_id TEXT PRIMARY KEY, title TEXT NOT NULL DEFAULT '', workspace_uris TEXT NOT NULL DEFAULT '', parent_conversation_id TEXT NOT NULL DEFAULT '', killed INTEGER NOT NULL DEFAULT 0)`)
  db.exec(`CREATE TABLE conversation_parents (conversation_id TEXT PRIMARY KEY, parent_id TEXT NOT NULL)`)
  db.exec(`CREATE TABLE conversations_fts (conversation_id TEXT, archived INTEGER NOT NULL DEFAULT 0)`)
  const addConv = (id, title, uris, parent = '', killed = 0, archived = 0) => {
    db.prepare('INSERT INTO conversation_summaries (conversation_id,title,workspace_uris,parent_conversation_id,killed) VALUES (?,?,?,?,?)').run(id, title, uris, parent, killed)
    db.prepare('INSERT INTO conversations_fts (conversation_id,archived) VALUES (?,?)').run(id, archived)
  }
  function agyFile(cid, entries) {
    const d = path.join(brainRoot, cid, '.system_generated', 'logs')
    fs.mkdirSync(d, { recursive: true })
    const f = path.join(d, 'transcript_full.jsonl')
    fs.writeFileSync(f, entries.map((e) => JSON.stringify(e)).join('\n') + '\n')
    return f
  }
  const userEntry = (step, inner) => ({ step_index: step, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:00Z', content: `<USER_REQUEST>\n${inner}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nx</ADDITIONAL_METADATA>` })
  const asstEntry = (step, content, extra = {}) => ({ step_index: step, source: 'MODEL', type: 'PLANNER_RESPONSE', created_at: '2026-12-23T03:00:01Z', content, thinking: '不应上报的思考', ...extra })

  const wsUri = (p) => JSON.stringify([`file:///${p.replace(/\\/g, '/').replace(':', '%3A')}`])
  // 1) 存量旧会话（初始化前已有）
  const oldId = 'conv-old-0001'
  addConv(oldId, '旧会话', wsUri('D:\\ws\\proj'))
  const oldFile = agyFile(oldId, [
    { step_index: 0, source: 'SYSTEM_SDK', type: 'SYSTEM_MESSAGE', content: '系统注入' },
    userEntry(1, '旧账用户话'),
    asstEntry(2, '旧账回复'),
  ])
  // 2) 子代理（有 parent）→ 跳过
  addConv('conv-sub-0002', '子代理', wsUri('D:\\ws\\proj'), 'conv-old-0001')
  agyFile('conv-sub-0002', [userEntry(1, '子代理用户话')])
  // 3) maintenance 工作区 → 跳过
  addConv('conv-maint-0003', '维护', wsUri('D:\\unified-console-public\\local\\maintenance'))
  agyFile('conv-maint-0003', [userEntry(1, '维护区话')])
  // 注意：保持 db 打开，后续用例还要 addConv；用 collector 的只读连接并存是允许的（SQLite 多连接）

  const stateFile = path.join(tmp, 'agy-state.json')
  const c = agy.createAgyTranscriptCollector({ agentId: 'antigravity', memoryUrl, summariesDbPath: dbPath, brainRoot, stateFile, maintenanceWorkspace: 'D:\\unified-console-public\\local\\maintenance', scanMs: 0, warn: () => {}, fetchImpl: fetch })
  let r = await c.scanOnce()
  ok('AGY 首次 scan 建基线且 0 上报', r.baselineCreated === true && received.length === 0, { r, n: received.length })
  const st1 = JSON.parse(fs.readFileSync(stateFile, 'utf8'))
  ok('AGY 旧会话 baselinePos 记录', JSON.parse(st1.sessions[oldId].baselinePos).byteOffset > 0, st1.sessions[oldId])
  ok('AGY 不记录子代理会话', !st1.sessions['conv-sub-0002'] && !st1.sessions['conv-maint-0003'], Object.keys(st1.sessions))

  // 旧会话续聊：追加新行
  const oldLines = fs.readFileSync(oldFile, 'utf8')
  fs.writeFileSync(oldFile, oldLines + JSON.stringify(userEntry(3, '续聊新用户话  😆\n  缩进')) + '\n' + JSON.stringify(asstEntry(4, '续聊新回复')) + '\n')
  await c.scanOnce()
  const got = received.flatMap((x) => x.body.messages || [])
  ok('AGY 续聊只采新增 2 条', got.length === 2 && got[0].role === 'user' && got[0].body === '续聊新用户话  😆\n  缩进' && got[1].body === '续聊新回复', got.map((m) => ({ r: m.role, b: m.body })))
  ok('AGY 元数据字段齐', (() => { const b = received[0]?.body || {}; return b.host === 'antigravity' && b.agentId === 'antigravity' && b.sessionId === oldId && b.workspace.includes('ws') && b.messages[0].msgSeq === 3 && b.messages[0].msgUid === 'step:3' })(), received[0]?.body)
  received = []

  // 新会话从头全采 + 噪音过滤（CHECKPOINT/GENERIC/带 tool_calls/无 USER_REQUEST 标签/纯 /compact/注入围栏）
  const newId = 'conv-new-0004'
  addConv(newId, '新会话', wsUri('D:\\ws\\proj'))
  agyFile(newId, [
    { step_index: 0, source: 'SYSTEM_SDK', type: 'SYSTEM_MESSAGE', content: '<SYSTEM_MESSAGE>x</SYSTEM_MESSAGE>' },
    userEntry(1, '  新会话首条😆\n\n保留  空格 '),
    asstEntry(2, '新会话正式回复\n  两空格'),
    { step_index: 3, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:00Z', content: '<CONTEXT_SUMMARY>only summary</CONTEXT_SUMMARY>' }, // 无 USER_REQUEST 跳过
    { step_index: 4, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:00Z', content: '<USER_REQUEST>\n/compact\n</USER_REQUEST>' }, // 纯 /compact 跳过
    { step_index: 5, source: 'USER_EXPLICIT', type: 'USER_INPUT', created_at: '2026-12-23T03:00:00Z', content: '<USER_REQUEST>\n【办公室自动提醒｜不是老大发的】空闲</USER_REQUEST>' }, // 围栏跳过
    asstEntry(6, '带工具的中间步骤', { tool_calls: [{ id: 'x' }] }), // 带 tool_calls 跳过
    { step_index: 7, source: 'SYSTEM', type: 'CHECKPOINT', content: 'checkpoint' },
    { step_index: 8, source: 'MODEL', type: 'GENERIC', content: 'generic' },
  ])
  // 需要重新建一个 collector（DB 连接每次 scan 重新读取）
  await c.scanOnce()
  const nm = received.flatMap((x) => x.body.messages || [])
  ok('AGY 新会话从头采、只留白名单 2 条', nm.length === 2 && nm[0].body === '  新会话首条😆\n\n保留  空格 ' && nm[1].body === '新会话正式回复\n  两空格', nm.map((m) => ({ s: m.msgSeq, b: m.body })))
  ok('AGY 噪音 0 漏网', nm.every((m) => !/SYSTEM|summary|compact|办公室自动提醒|工具|checkpoint|generic/i.test(m.body)), nm.map((m) => m.body))
  received = []

  // 半行截断：尾部无 \n 的半行不解析，补齐后补采
  const halfId = 'conv-half-0005'
  addConv(halfId, '半行', wsUri('D:\\ws\\proj'))
  const halfFile = agyFile(halfId, [userEntry(1, '半行前完整')])
  // 直接追加一个不带换行的半行
  const partialLine = JSON.stringify(userEntry(2, '半行后补齐'))
  fs.appendFileSync(halfFile, partialLine.slice(0, 40))
  await c.scanOnce()
  let hm = received.flatMap((x) => x.body.messages || [])
  ok('AGY 半行不崩只采完整那条', hm.length === 1 && hm[0].body === '半行前完整', hm.map((m) => m.body))
  received = []
  // 补齐剩余
  fs.appendFileSync(halfFile, partialLine.slice(40) + '\n')
  await c.scanOnce()
  hm = received.flatMap((x) => x.body.messages || [])
  ok('AGY 补齐后精确补采半行消息', hm.length === 1 && hm[0].body === '半行后补齐', hm.map((m) => m.body))
  received = []

  // 截断回退：文件变小（重写）→ 从 baselinePos 重扫 + truncateAfterSeq
  const truncId = 'conv-trunc-0006'
  addConv(truncId, '截断', wsUri('D:\\ws\\proj'))
  const truncFile = agyFile(truncId, [userEntry(1, '截断前1'), userEntry(2, '截断前2'), asstEntry(3, '截断前3')])
  await c.scanOnce()
  received = []
  // 重写为更小：只剩 step 5 新条
  fs.writeFileSync(truncFile, JSON.stringify(userEntry(5, '重写后新条')) + '\n')
  await c.scanOnce()
  const trBody = received[0]?.body
  ok('AGY 截断回退带 truncateAfterSeq', trBody && Number.isFinite(trBody.truncateAfterSeq) && trBody.truncateAfterSeq === 5, trBody && { t: trBody.truncateAfterSeq, m: trBody.messages })
  ok('AGY 截断重写后采到新条', trBody && trBody.messages.some((m) => m.body === '重写后新条'), trBody && trBody.messages)
  received = []

  // 归档：archived=1，先补采增量再 session-status archived
  const archId = 'conv-arch-0007'
  addConv(archId, '归档', wsUri('D:\\ws\\proj'))
  const archFile = agyFile(archId, [userEntry(1, '归档前')])
  await c.scanOnce()
  received = []; statusCalls = []
  fs.appendFileSync(archFile, JSON.stringify(userEntry(2, '归档最后增量')) + '\n')
  // DB 更新 archived=1
  const db2 = new DatabaseSync(dbPath)
  db2.prepare('UPDATE conversations_fts SET archived=1 WHERE conversation_id=?').run(archId)
  db2.close()
  await c.scanOnce()
  ok('AGY 归档先补采增量', received.some((x) => x.body.messages.some((m) => m.body === '归档最后增量')), received.map((x) => x.body.messages.length))
  ok('AGY 归档发 session-status archived', statusCalls.some((s) => s.body.sessionId === archId && s.body.status === 'archived'), statusCalls)
  received = []; statusCalls = []

  // 删除：killed=1
  const killId = 'conv-kill-0008'
  addConv(killId, '删除', wsUri('D:\\ws\\proj'))
  agyFile(killId, [userEntry(1, '将被杀')])
  await c.scanOnce()
  received = []
  const db3 = new DatabaseSync(dbPath)
  db3.prepare('UPDATE conversation_summaries SET killed=1 WHERE conversation_id=?').run(killId)
  db3.close()
  statusCalls = []
  await c.scanOnce()
  ok('AGY killed=1 发 session-status deleted', statusCalls.some((s) => s.body.sessionId === killId && s.body.status === 'deleted'), statusCalls)
  received = []; statusCalls = []

  // 多分块 conversations_fts（同一 conversation_id 多条 chunk 行）不得产出重复扫描
  const multiId = 'conv-multichunk-0009'
  db.prepare('INSERT INTO conversation_summaries (conversation_id,title,workspace_uris,parent_conversation_id,killed) VALUES (?,?,?,?,?)').run(multiId, '多分块', wsUri('D:\\ws\\proj'), '', 0)
  db.prepare('INSERT INTO conversations_fts (conversation_id,archived) VALUES (?,0)').run(multiId)
  db.prepare('INSERT INTO conversations_fts (conversation_id,archived) VALUES (?,0)').run(multiId)
  db.prepare('INSERT INTO conversations_fts (conversation_id,archived) VALUES (?,1)').run(multiId)
  agyFile(multiId, [userEntry(1, '多分块只采一次')])
  await c.scanOnce()
  const multiIngests = received.filter((x) => x.body.sessionId === multiId)
  ok('AGY conversations_fts 多分块去重（只 ingest 1 次且 MAX(archived)=1 生效）', multiIngests.length === 1 && multiIngests[0].body.status === 'archived', multiIngests.map((x) => ({ n: x.body.messages.length, st: x.body.status })))
  received = []; statusCalls = []
  try { db.close() } catch { /* ignore */ }
}

// ═══════════════════ Codex ═══════════════════
console.log('[2] Codex：SQLite threads 发现/filter/白名单/半行/截断/归档/删除')
{
  const codexHome = path.join(tmp, 'codex')
  fs.mkdirSync(codexHome, { recursive: true })
  const dbPath = path.join(codexHome, 'state_5.sqlite')
  let db = new DatabaseSync(dbPath)
  db.exec(`CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, cwd TEXT, archived INTEGER DEFAULT 0, title TEXT, name TEXT, first_user_message TEXT, source TEXT, thread_source TEXT, originator TEXT, attached_thread_parent_id TEXT, project_id TEXT)`)
  db.exec(`CREATE TABLE projects (id TEXT PRIMARY KEY, name TEXT, position INTEGER, updated_at_ms INTEGER)`)
  db.exec(`CREATE TABLE project_roots (project_id TEXT, path TEXT, position INTEGER)`)
  db.prepare("INSERT INTO projects VALUES ('p1','项目','0',0)").run()
  db.prepare("INSERT INTO project_roots VALUES ('p1','D:\\\\ws\\\\proj',0)").run()
  const rolloutDir = path.join(codexHome, 'sessions')
  function rollout(id, entries) {
    fs.mkdirSync(rolloutDir, { recursive: true })
    const f = path.join(rolloutDir, `rollout-${id}.jsonl`)
    fs.writeFileSync(f, entries.map((e) => JSON.stringify(e)).join('\n') + '\n')
    return f
  }
  const addThread = (id, f, { archived = 0, cwd = 'D:\\ws\\proj', source = 'vscode', threadSource = 'user', originator = 'Codex Desktop', parent = '', projectId = 'p1' } = {}) => {
    db.prepare('INSERT INTO threads (id,rollout_path,cwd,archived,title,source,thread_source,originator,attached_thread_parent_id,project_id) VALUES (?,?,?,?,?,?,?,?,?,?)').run(id, '\\\\?\\' + f, cwd, archived, '标题-' + id, source, threadSource, originator, parent, projectId)
  }
  const u = (ordinal, text, id) => ({ timestamp: '2026-12-23T03:00:00Z', ordinal, type: 'response_item', payload: { type: 'message', role: 'user', id: id || 'u' + ordinal, content: [{ type: 'input_text', text }] } })
  const a = (ordinal, text, phase = 'final_answer', id) => ({ timestamp: '2026-12-23T03:00:01Z', ordinal, type: 'response_item', payload: { type: 'message', role: 'assistant', id: id || 'a' + ordinal, phase, content: [{ type: 'output_text', text }] } })

  // 存量旧会话
  const oldId = 'th-old-0001'
  const oldF = rollout(oldId, [u(1, '旧账用户'), a(2, '旧账回复')])
  addThread(oldId, oldF)
  // 子代理 / guardian / exec / codex_exec 跳过
  const subF = rollout('th-sub-0002', [u(1, '子代理话')]); addThread('th-sub-0002', subF, { source: '{"subagent":{"other":"x"}}' })
  const gF = rollout('th-guard-0003', [u(1, 'guardian话')]); addThread('th-guard-0003', gF, { threadSource: 'guardian_review' })
  const eF = rollout('th-exec-0004', [u(1, 'exec话')]); addThread('th-exec-0004', eF, { source: 'exec', originator: 'codex_exec' })
  const mF = rollout('th-maint-0005', [u(1, '维护话')]); addThread('th-maint-0005', mF, { cwd: 'D:\\unified-console-public\\local\\maintenance' })
  // 保持 db 打开供后续 addThread；collector 只读连接并存允许

  const stateFile = path.join(tmp, 'codex-state.json')
  const c = codex.createCodexTranscriptCollector({ agentId: 'codex', memoryUrl, codexHome, stateFile, maintenanceWorkspace: 'D:\\unified-console-public\\local\\maintenance', scanMs: 0, warn: () => {}, fetchImpl: fetch })
  let r = await c.scanOnce()
  ok('Codex 首次 scan 建基线且 0 上报', r.baselineCreated === true && received.length === 0, { r, n: received.length })
  const st1 = JSON.parse(fs.readFileSync(stateFile, 'utf8'))
  ok('Codex 不记录子代理/guardian/exec/maintenance', !['th-sub-0002', 'th-guard-0003', 'th-exec-0004', 'th-maint-0005'].some((id) => st1.sessions[id]), Object.keys(st1.sessions));

  // 旧会话续聊：追加新行（含半行）
  const full2 = JSON.stringify(u(3, '  续聊用户话😆\n\n保留  ')) + '\n' + JSON.stringify(a(4, '续聊正式回复\n  代码\n   缩进')) + '\n'
  fs.appendFileSync(oldF, full2)
  await c.scanOnce()
  let got = received.flatMap((x) => x.body.messages || [])
  ok('Codex 续聊采到 2 条新消息重放', got.length === 2 && got[0].body === '  续聊用户话😆\n\n保留  ' && got[1].body === '续聊正式回复\n  代码\n   缩进', got.map((m) => ({ r: m.role, b: m.body })))
  ok('Codex 元数据字段齐', (() => { const b = received[0]?.body || {}; return b.host === 'codex' && b.agentId === 'codex' && b.sessionId === oldId && b.messages[0].msgSeq === 3 && b.messages[0].msgUid === 'ord:3:id:u3' && Number.isFinite(b.messages[0].tsMs) })(), received[0]?.body)
  received = []

  // 新会话全采 + 噪音过滤（commentary / reasoning / function_call / developer / compacted / system blocks）
  const newId = 'th-new-0006'
  const newF = rollout(newId, [
    { timestamp: '2026-12-23T03:00:00Z', ordinal: 1, type: 'compacted', payload: { replacement_history: [{ body: '不应读' }] } },
    { timestamp: '2026-12-23T03:00:01Z', ordinal: 2, type: 'response_item', payload: { type: 'reasoning', content: '思考' } },
    { timestamp: '2026-12-23T03:00:02Z', ordinal: 3, type: 'response_item', payload: { type: 'function_call', name: 'x' } },
    u(4, '新会话用户话😆', 'u4'),
    u(5, '<permissions instructions> system block'),
    u(6, '<collaboration_mode> x'),
    u(7, '<turn_aborted> x'),
    u(8, '<subagent_notification> x'),
    u(9, '<system_instruction> x'),
    u(10, '【办公室自动提醒｜不是老大发的】x'),
    a(11, '中间进度播报', 'commentary', 'a11'),
    a(12, '  正式最终回复\n\n带空行😆  ', 'final_answer', 'a12'),
    { timestamp: '2026-12-23T03:00:03Z', ordinal: 13, type: 'response_item', payload: { type: 'message', role: 'assistant', id: 'a13', content: [{ type: 'output_text', text: '无phase也算正式' }] } },
    { timestamp: '2026-12-23T03:00:04Z', ordinal: 14, type: 'response_item', payload: { type: 'message', role: 'developer', id: 'd14', content: [{ type: 'input_text', text: 'dev instructions' }] } },
    { timestamp: '2026-12-23T03:00:05Z', ordinal: 15, type: 'event_msg', payload: { type: 'agent_message', message: 'eventmsg' } },
  ])
  addThread(newId, newF)
  await c.scanOnce()
  got = received.flatMap((x) => x.body.messages || [])
  ok('Codex 新会话只留白名单（user+最终回复+无phase）3 条', got.length === 3 && got[0].body === '新会话用户话😆' && got[1].body === '  正式最终回复\n\n带空行😆  ' && got[2].body === '无phase也算正式', got.map((m) => ({ r: m.role, b: m.body })))
  ok('Codex 噪音 0 漏网', got.every((m) => !/system block|collaboration|turn_aborted|subagent|system_instruction|办公室自动提醒|中间进度|dev instructions|eventmsg|不应读|思考/.test(m.body)), got.map((m) => m.body))
  ok('Codex msgUid 格式 ord:N:id:xxx', got[0].msgUid === 'ord:4:id:u4' && got[1].msgUid === 'ord:12:id:a12', got.map((m) => m.msgUid))
  received = []

  // 半行保护
  fs.appendFileSync(newF, JSON.stringify(u(20, '半行即将补齐', 'u20')).slice(0, 30))
  await c.scanOnce()
  ok('Codex 半行不采（留待补齐）', received.flatMap((x) => x.body.messages || []).length === 0, received.length)
  // 补齐剩余
  const rest = JSON.stringify(u(20, '半行即将补齐', 'u20')).slice(30) + '\n'
  fs.appendFileSync(newF, rest)
  await c.scanOnce()
  got = received.flatMap((x) => x.body.messages || [])
  ok('Codex 补齐半行后精确采到', got.length === 1 && got[0].body === '半行即将补齐', got.map((m) => m.body))
  received = []

  // 归档：threads.archived=1 且追加增量
  const archId = 'th-arch-0007'
  const archF = rollout(archId, [u(1, '归档前', 'u1')])
  addThread(archId, archF)
  await c.scanOnce()
  received = []; statusCalls = []
  fs.appendFileSync(archF, JSON.stringify(u(2, '归档增量', 'u2')) + '\n')
  const db4 = new DatabaseSync(dbPath)
  db4.prepare('UPDATE threads SET archived=1 WHERE id=?').run(archId)
  db4.close()
  await c.scanOnce()
  ok('Codex 归档先补采增量', received.some((x) => x.body.messages.some((m) => m.body === '归档增量')), received.map((x) => x.body.messages.length))
  ok('Codex 归档发 session-status archived', statusCalls.some((s) => s.body.sessionId === archId && s.body.status === 'archived'), statusCalls)
  received = []; statusCalls = []

  // 删除：threads 行与磁盘均消失
  const delId = 'th-del-0008'
  const delF = rollout(delId, [u(1, '将被删', 'u1')])
  addThread(delId, delF)
  await c.scanOnce()
  received = []
  const db5 = new DatabaseSync(dbPath)
  db5.prepare('DELETE FROM threads WHERE id=?').run(delId)
  db5.close()
  fs.rmSync(delF, { force: true })
  statusCalls = []
  await c.scanOnce()
  ok('Codex 删除发 session-status deleted', statusCalls.some((s) => s.body.sessionId === delId && s.body.status === 'deleted'), statusCalls)
  received = []; statusCalls = []

  // 无 ordinal / ordinal:null 旧版 rollout 跨两轮增量续采：msgSeq 按字节偏移单调递增不撞 0
  const noOrdId = 'th-no-ord-0009'
  const noOrdF = rollout(noOrdId, [
    { timestamp: '2026-12-23T03:00:00Z', type: 'response_item', payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: '无ordinal第1条' }] } },
  ])
  addThread(noOrdId, noOrdF)
  await c.scanOnce()
  fs.appendFileSync(noOrdF, JSON.stringify({ timestamp: '2026-12-23T03:00:01Z', ordinal: null, type: 'response_item', payload: { type: 'message', role: 'user', content: [{ type: 'input_text', text: '无ordinal第2条' }] } }) + '\n')
  await c.scanOnce()
  const noOrdMsgs = received.filter((x) => x.body.sessionId === noOrdId).flatMap((x) => x.body.messages || [])
  ok('Codex 缺省/null ordinal 跨轮增量续采 msgSeq 单调递增不撞键', noOrdMsgs.length === 2 && noOrdMsgs[1].msgSeq > noOrdMsgs[0].msgSeq && noOrdMsgs[0].msgUid !== noOrdMsgs[1].msgUid, noOrdMsgs.map((m) => ({ seq: m.msgSeq, uid: m.msgUid })))
  received = []; statusCalls = []
  try { db.close() } catch { /* ignore */ }
}

try { server.close() } catch { /* ignore */ }
fs.rmSync(tmp, { recursive: true, force: true })
console.log(`\nSUMMARY ${passes}/${passes + failures} passed`)
process.exit(failures ? 1 : 0)
