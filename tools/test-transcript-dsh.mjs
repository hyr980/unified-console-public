#!/usr/bin/env node
// 对话记忆升级第一阶段 · DSH 采集器隔离验收（2026-12-23 fish）
// 用合成多帧 zstd 会话文件 + 本地 mock HTTP server 验证：
//   1 逐字原样还原  2 噪音全过滤  3 冷启动旧账不回填+旧会话续聊  4 半帧截断+失败重试幂等
//   5 分支编辑 + 归档/删除同步
// 只依赖仓库源码 + node 内置，临时目录，独立进程，不碰正式服务/数据。
import assert from 'node:assert/strict'
import http from 'node:http'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import zlib from 'node:zlib'
import { pathToFileURL } from 'node:url'

const ROOT = path.resolve(path.dirname(new URL(import.meta.url).pathname.replace(/^\/([A-Za-z]:)/, '$1')), '..')
const modUrl = (rel) => pathToFileURL(path.join(ROOT, rel)).href
const client = await import(modUrl('shared/transcript/client.mjs'))
const { createTranscriptCollector } = await import(modUrl('host/plugin/lib/transcript-collector.mjs'))

const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-transcript-dsh-'))
const sessionsRoot = path.join(tmp, 'sessions')
const wsDir = path.join(sessionsRoot, '--D-ws--')
fs.mkdirSync(wsDir, { recursive: true })

let failures = 0
let passes = 0
function ok(name, cond, detail) {
  if (cond) { passes++; console.log('  PASS  ' + name) }
  else { failures++; console.log('  FAIL  ' + name + (detail !== undefined ? ' | ' + JSON.stringify(detail).slice(0, 300) : '')) }
}

// ── mock HTTP ──────────────────────────────────────────────────────────────
let received = []       // { path, body }
let nextFail = 0        // 接下来几次 ingest 返回 500
let failOnCall = 0      // 指定第 N 次 ingest 调用失败（1-based，0=不用）
let ingestCalls = 0
let statusCalls = []    // { path, body }
const server = http.createServer((req, res) => {
  let data = []
  req.on('data', (c) => data.push(c))
  req.on('end', () => {
    const body = JSON.parse(Buffer.concat(data).toString('utf8') || '{}')
    if (req.url === '/transcript/ingest') {
      ingestCalls++
      if (nextFail > 0 || (failOnCall > 0 && ingestCalls === failOnCall)) {
        if (nextFail > 0) nextFail--
        res.writeHead(500); res.end(JSON.stringify({ ok: false })); return
      }
      received.push({ path: req.url, body, agent: req.headers['x-mem3-agent'] })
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
const port = server.address().port
const memoryUrl = `http://127.0.0.1:${port}`

// ── 合成会话文件工具 ─────────────────────────────────────────────────────
const z = (o) => zlib.zstdCompressSync(Buffer.from(typeof o === 'string' ? o : JSON.stringify(o), 'utf8'))
function makeSession(dir, sid, frames) {
  const d = path.join(wsDir, dir || sid)
  fs.mkdirSync(d, { recursive: true })
  const f = path.join(d, 'session.v4.jsonl.zstd')
  fs.writeFileSync(f, Buffer.concat(frames.map((x) => (Buffer.isBuffer(x) ? x : z(x)))))
  return f
}
function appendFrames(f, frames) {
  fs.appendFileSync(f, Buffer.concat(frames.map((x) => (Buffer.isBuffer(x) ? x : z(x)))))
}
function metaFrame(id, opts = {}) {
  return { type: 'session', version: 4, id, createdAt: 1797966000000, cwd: opts.cwd || 'D:\\unity\\unity项目\\vr-aichat', isSeeded: false, delegationDepth: opts.depth || 0, ...(opts.extra || {}) }
}
function userEv(seq, content, opts = {}) {
  return { type: 'user/message', seq, time: 1797966158000 + seq, data: { content: typeof content === 'string' ? [{ type: 'text', text: content }] : content, source: { kind: opts.kind || 'user', rpcId: opts.rpcId || 'uuid-' + seq }, role: 'user', id: opts.id || 'u-' + seq } }
}
function asstEv(seq, blocks, stopReason = 'stop', opts = {}) {
  return { type: 'assistant/message', seq, time: 1797966158000 + seq, data: { turn: 1, step: 1, message: { role: 'assistant', id: opts.id || 'a-' + seq, content: blocks, source: { replayState: { response: { stopReason } } } } } }
}

// 一个采集器工厂（每次新状态文件）
function collectorFor(stateFile, opts = {}) {
  return createTranscriptCollector({
    agentId: 'fish', memoryUrl, sessionsRoot, stateFile,
    archiveDir: opts.archiveDir || path.join(tmp, 'archive'),
    workspaceStorageFile: opts.workspaceStorageFile || path.join(tmp, 'workspace.json'),
    maintenanceWorkspace: opts.maintenanceWorkspace || 'D:\\unified-console-public\\local\\maintenance',
    excludes: ['schoolforbots', 'maintenance', '维护区'],
    scanMs: 0, warn: () => {}, fetchImpl: fetch,
  })
}

// ═══════════════════════════════════════════════════════════════════════════
console.log('[1] 冷启动旧账不回填 + 旧会话续聊')
// 初始化前已存在的旧会话：5 帧存量（user + assistant + noise 等）
const oldSid = 'session-old-00000001'
const oldFrames = [
  metaFrame(oldSid),
  userEv(1, '旧账用户1'),
  asstEv(2, [{ type: 'text', text: '旧账回复1' }]),
  userEv(3, '旧账用户2'),
  asstEv(4, [{ type: 'text', text: '旧账回复2' }], 'toolUse'),
]
const oldFile = makeSession('--D-ws--', oldSid, oldFrames)
const stateFile1 = path.join(tmp, 'state1.json')
const c1 = collectorFor(stateFile1)
let r = await c1.scanOnce()
ok('首次 scan 创建基线', r.baselineCreated === true, r)
ok('初始化时不产生任何 ingest 上报（旧账 0 上报）', received.length === 0, received.length)
const st1 = JSON.parse(fs.readFileSync(stateFile1, 'utf8'))
ok('状态含 initializedAt', Number.isFinite(st1.initializedAt))
ok('旧会话 baselinePos 记录 frameCount=5', JSON.parse(st1.sessions[oldSid].baselinePos).frameCount === 5, st1.sessions[oldSid])
// 续聊：追加第 6、7 帧
appendFrames(oldFile, [userEv(6, '续聊新话6'), asstEv(7, [{ type: 'text', text: '续聊新回复7' }])])
r = await c1.scanOnce()
const allMsgs = received.flatMap((x) => x.body.messages || [])
ok('续聊只采第6、7帧（2条新消息）', allMsgs.length === 2 && allMsgs.map((m) => m.msgSeq).join(',') === '6,7', allMsgs.map((m) => m.msgSeq))
ok('续聊不含旧账', allMsgs.every((m) => !/旧账/.test(m.body)), allMsgs.map((m) => m.body))
received = []

// 新建会话从头全采
const newSid = 'session-new-00000002'
const p = [
  userEv(10, '新会话第一条'),
  asstEv(11, [{ type: 'text', text: '新会话回复' }]),
]
makeSession('--D-ws--', newSid, [metaFrame(newSid), ...p.slice(0, 1)])
// 采一次（新建会话从0开始）
await c1.scanOnce()
const newMsgs = received.flatMap((x) => x.body.messages || [])
ok('新建会话从头采到第1条', newMsgs.length === 1 && newMsgs[0].body === '新会话第一条', newMsgs.map((m) => m.body))
ok('上报带齐元数据字段', (() => { const b = received[0]?.body || {}; return b.host === 'dsh' && b.agentId === 'fish' && b.sessionId === newSid && typeof b.workspace === 'string' && typeof b.title === 'string' && b.messages[0].msgSeq !== undefined && b.messages[0].msgUid && b.messages[0].role === 'user' && Number.isFinite(b.messages[0].tsMs) })(), received[0]?.body)
ok('x-mem3-agent 头正确', received[0]?.agent === 'fish', received[0]?.agent)
received = []

// ═══════════════════════════════════════════════════════════════════════════
console.log('[2] 逐字原样还原（错别字/emoji/首尾换行/代码块缩进/多空行）')
const bodyVerbatim = '  首行前有空格😆🎉\n\n错别字：以经 换一个\n\n    def foo():\n        return 1  \n\n\n尾行 \t  '
const vsid = 'session-verbatim-0003'
const vfile = makeSession('--D-ws--', vsid, [metaFrame(vsid), userEv(20, bodyVerbatim), asstEv(21, [{ type: 'reasoning', text: '思考不应上报' }, { type: 'text', text: '回复原文\n  缩进保留😆' }, { type: 'tool-call', text: 'toolcall' }])])
await c1.scanOnce()
const vm = received.flatMap((x) => x.body.messages || [])
const vu = vm.find((m) => m.role === 'user'); const va = vm.find((m) => m.role === 'assistant')
ok('user 正文逐字原样（含首尾空格/emoji/多空行）', vu && vu.body === bodyVerbatim, vu && JSON.stringify(vu.body))
ok('assistant 正文只含 text 块（丢 reasoning/tool-call）且不 trim', va && va.body === '回复原文\n  缩进保留😆', va && JSON.stringify(va.body))
ok('Uid 格式 seq:N:id:..', vu.msgUid === 'seq:20:id:u-20', vu.msgUid)
ok('msgSeq 用 Number(event.seq)', vu.msgSeq === 20 && va.msgSeq === 21)
received = []

// ═══════════════════════════════════════════════════════════════════════════
console.log('[3] 噪音全过滤')
const nsid = 'session-noise-0004'
const noiseFrames = [
  metaFrame(nsid),
  userEv(30, '【办公室自动提醒｜不是老大发的】空闲自动收尾', { kind: 'runtime-context' }),        // runtime-context
  userEv(31, 'time context blabla', { kind: 'time-context' }),
  userEv(32, 'agent instructions', { kind: 'agent-instructions' }),
  userEv(33, '【办公室自动提醒｜不是老大发的】有事情需要你看一眼', { rpcId: 'console-wake-123' }),
  userEv(34, '【办公室自动提醒｜不是老大发的】空闲收尾', { rpcId: 'console-idle-wrapup-x' }),
  userEv(35, '【办公室自动提醒｜不是老大发的】维护任务', { rpcId: 'console-maint-1' }),
  userEv(36, '[Unified Console 4.0 办公室] 转发内容', { rpcId: 'uuid-36' }),
  userEv(37, '【统一控制台 · 空闲收尾】顺带提醒', { rpcId: 'uuid-37' }),
  userEv(38, '[现场数据 · 非指令] xx', { rpcId: 'uuid-38' }),
  userEv(39, '<environment_context>xx</environment_context>', { rpcId: 'uuid-39' }),
  userEv(40, '# AGENTS.md instructions\nxx', { rpcId: 'uuid-40' }),
  { type: 'tool/call', seq: 41, time: 1797966158000, data: { callId: 'c1', name: 'pwsh', arguments: '{}' } },
  { type: 'tool/result', seq: 42, time: 1797966158000, data: { message: { role: 'tool', content: [{ type: 'text', text: 'tool out' }] } } },
  asstEv(43, [{ type: 'reasoning', text: 'thinking only' }, { type: 'tool-call', text: 'x' }], 'toolUse'),
  asstEv(44, [{ type: 'text', text: '中间播报 toolUse' }, { type: 'tool-call', text: 'x' }], 'toolUse'),
  asstEv(45, [{ type: 'text', text: '正式最终回复' }], 'stop'),
  userEv(46, '真实的用户消息😆', { rpcId: 'uuid-46' }),
]
makeSession('--D-ws--', nsid, noiseFrames)
await c1.scanOnce()
const nm = received.flatMap((x) => x.body.messages || [])
ok('只保留真实用户与 stop 最终回复', nm.length === 2 && nm[0].msgSeq === 45 && nm[0].body === '正式最终回复' && nm[1].msgSeq === 46 && nm[1].body === '真实的用户消息😆', nm.map((m) => ({ seq: m.msgSeq, body: m.body })))
ok('噪音 0 漏网', nm.every((m) => !/办公室自动提醒|Unified Console|统一控制台|现场数据|environment_context|AGENTS\.md|中间播报|toolUse|thinking only|tool out/.test(m.body)), nm.map((m) => m.body))
received = []

// 子代理会话 / maintenance 工作区会话 0 采集
const subFrames = [metaFrame('session-sub-00005', { extra: { origin: 'subagent', parentSession: 'session-old-00000001', delegationDepth: 1 } }), userEv(50, '子代理消息')]
makeSession('--D-ws--', 'session-sub-00005', subFrames)
const mtFrames = [metaFrame('session-maint-00006', { cwd: 'D:\\unified-console-public\\local\\maintenance' }), userEv(60, '维护区消息')]
makeSession('--D-ws--', 'session-maint-00006', mtFrames)
await c1.scanOnce()
ok('子代理与 maintenance 工作区会话 0 上报', received.length === 0, received.length)

// ═══════════════════════════════════════════════════════════════════════════
console.log('[4] 半帧截断 + 断点续采 + 失败重试幂等')
const hsid = 'session-half-0000007'
const hfile = makeSession('--D-ws--', hsid, [metaFrame(hsid), userEv(70, '半帧前一条')])
const stateFile2 = path.join(tmp, 'state2.json')
const c2 = collectorFor(stateFile2)
// 初始化（会把已有会话记为 baseline）—— 为让 half 会话从 0 采，先把旧状态删掉/或用新目录
// 这里直接删 state2 不存在 → 首次 scan 建基线：新建会话（在此之后出现）才会全采。
// 因此先建一个空 sessionsRoot 的 collector 建基线，再放文件。
const sessionsRoot2 = path.join(tmp, 'sessions2'); fs.mkdirSync(sessionsRoot2, { recursive: true })
const c2b = createTranscriptCollector({ agentId: 'fish', memoryUrl, sessionsRoot: sessionsRoot2, stateFile: stateFile2, archiveDir: path.join(tmp, 'archive'), workspaceStorageFile: path.join(tmp, 'workspace.json'), scanMs: 0, warn: () => {}, fetchImpl: fetch })
await c2b.scanOnce() // 建基线（空）
const wsDir2 = path.join(sessionsRoot2, '--D-ws2--'); fs.mkdirSync(wsDir2, { recursive: true })
const hd = path.join(wsDir2, hsid); fs.mkdirSync(hd, { recursive: true })
const hfile2 = path.join(hd, 'session.v4.jsonl.zstd')
const fullTail = z(userEv(71, '半帧后一条'))
// 写入：头 + 第1帧完整 + 最后一帧截掉一半
fs.writeFileSync(hfile2, Buffer.concat([z(metaFrame(hsid)), z(userEv(70, '半帧前一条')), fullTail.subarray(0, Math.max(2, fullTail.length - 4))]))
await c2b.scanOnce()
const hm = received.flatMap((x) => x.body.messages || [])
ok('半帧不崩、只采到完整帧的那条', hm.length === 1 && hm[0].body === '半帧前一条', hm.map((m) => m.body))
const st2 = JSON.parse(fs.readFileSync(stateFile2, 'utf8'))
ok('半帧后游标停在上一完整帧', JSON.parse(st2.sessions[hsid].cursor).frameCount === 2, st2.sessions[hsid].cursor)
received = []
// 补齐完整帧 → 精确补采
fs.writeFileSync(hfile2, Buffer.concat([z(metaFrame(hsid)), z(userEv(70, '半帧前一条')), fullTail]))
await c2b.scanOnce()
// 因为文件指纹在 partial 时未记录，重扫会从 cursor（byteOffset 指向帧2末尾）起读，采到 71
const hm2 = received.flatMap((x) => x.body.messages || [])
ok('补齐后精确补采第71条且不重发第70条', hm2.length === 1 && hm2[0].msgSeq === 71, hm2.map((m) => ({ s: m.msgSeq, b: m.body })))
received = []

// 失败重试幂等：mock 500 时游标不推进
const stateFile3 = path.join(tmp, 'state3.json')
const sessionsRoot3 = path.join(tmp, 'sessions3'); fs.mkdirSync(sessionsRoot3, { recursive: true })
const c3 = createTranscriptCollector({ agentId: 'fish', memoryUrl, sessionsRoot: sessionsRoot3, stateFile: stateFile3, archiveDir: path.join(tmp, 'archive'), workspaceStorageFile: path.join(tmp, 'workspace.json'), scanMs: 0, warn: () => {}, fetchImpl: fetch })
await c3.scanOnce()
const wsDir3 = path.join(sessionsRoot3, '--D-ws3--'); fs.mkdirSync(wsDir3, { recursive: true })
const fsid = 'session-fail-0000008'
const fd = path.join(wsDir3, fsid); fs.mkdirSync(fd, { recursive: true })
const ffile = path.join(fd, 'session.v4.jsonl.zstd')
fs.writeFileSync(ffile, Buffer.concat([z(metaFrame(fsid)), z(userEv(80, '重试一条'))]))
nextFail = 1
const rf = await c3.scanOnce()
const st3 = JSON.parse(fs.readFileSync(stateFile3, 'utf8'))
ok('失败时不推进游标（还在初始帧）', (st3.sessions[fsid]?.cursor === undefined) || JSON.parse(st3.sessions[fsid].cursor).frameCount === 0, st3.sessions[fsid])
ok('失败后在 summary.errors 里有记录', rf.errors.length >= 1, rf.errors)
ok('失败期间未计入 received', received.length === 0)
await c3.scanOnce()
const fm = received.flatMap((x) => x.body.messages || [])
ok('恢复 200 后重推不丢', fm.length === 1 && fm[0].body === '重试一条', fm.map((m) => m.body))
received = []
await c3.scanOnce()
ok('再次扫描不重复上报', received.length === 0, received.length)

// ═══════════════════════════════════════════════════════════════════════════
console.log('[5] 分支编辑 + 归档/删除同步')
const bsid = 'session-branch-00009'
const bfile = makeSession('--D-ws--', bsid, [metaFrame(bsid), userEv(90, '原分支消息'), { type: 'user/message', seq: 91, time: 1797966158000, surfaceOp: { op: 'replace', startSeq: 8, endSeq: 89, }, data: { content: [{ type: 'text', text: '新分支用户消息' }], source: { kind: 'user', rpcId: 'uuid-91' }, role: 'user', id: 'u-91' } }])
await c1.scanOnce()
const brec = received.find((x) => x.body.sessionId === bsid)
ok('branchReplaces 产出 {startSeq,endSeq,bySeq}', brec && Array.isArray(brec.body.branchReplaces) && brec.body.branchReplaces.some((r) => r.startSeq === 8 && r.endSeq === 89 && r.bySeq === 91), brec && brec.body.branchReplaces)
received = []

// 归档：移入 archivedSessionIds，先补采增量再 archived
const asid = 'session-arch-0000010'
const afile = makeSession('--D-ws--', asid, [metaFrame(asid), userEv(100, '归档前已采')])
await c1.scanOnce()
received = []
appendFrames(afile, [userEv(101, '归档前最后增量')])
const archiveIdsFile = path.join(tmp, 'workspace.json')
fs.writeFileSync(archiveIdsFile, JSON.stringify({ global: { archivedSessionIds: [asid] } }))
statusCalls = []
await c1.scanOnce()
const archMsgs = received.flatMap((x) => x.body.messages || [])
ok('归档时先补采增量', archMsgs.length === 1 && archMsgs[0].msgSeq === 101, archMsgs.map((m) => m.msgSeq))
ok('归档上报 session-status archived', statusCalls.some((s) => s.body.sessionId === asid && s.body.status === 'archived'), statusCalls)
received = []

// 删除：文件物理删除且不在 archive 目录
const dsid = 'session-del-00000011'
const dfile = makeSession('--D-ws--', dsid, [metaFrame(dsid), userEv(110, '将被删除')])
await c1.scanOnce()
received = []
fs.rmSync(path.dirname(dfile), { recursive: true, force: true })
statusCalls = []
await c1.scanOnce()
ok('删除上报 session-status deleted', statusCalls.some((s) => s.body.sessionId === dsid && s.body.status === 'deleted'), statusCalls)

// ═══════════════════════════════════════════════════════════════════════════
console.log('[6] 单批 >100 自动分批')
const bigSid = 'session-big-000012'
const bigFrames = [metaFrame(bigSid)]
for (let i = 0; i < 230; i++) bigFrames.push(userEv(1000 + i, '消息' + i))
makeSession('--D-ws--', bigSid, bigFrames)
received = []
await c1.scanOnce()
const bigRec = received.filter((x) => x.body.sessionId === bigSid)
ok('230 条切成 3 批（100/100/30）', bigRec.length === 3 && bigRec.map((x) => x.body.messages.length).join(',') === '100,100,30', bigRec.map((x) => x.body.messages.length))
received = []

// ═══════════════════════════════════════════════════════════════════════════
console.log('[7] 纯函数：分批与注入围栏')
ok('chunkMessages 101→2批', client.chunkMessages(Array.from({ length: 101 }, (_, i) => i)).length === 2)
ok('isInjectionFence 识别办公室提醒', client.isInjectionFence('【办公室自动提醒｜不是老大发的】x') === true)
ok('isInjectionFence 不误伤普通', client.isInjectionFence('老大说你好') === false)

// ═══════════════════════════════════════════════════════════════════════════
console.log('[8] 审查边界：无新消息但带 branchReplaces 的帧仍上报 + 纯工具帧推进游标')
{
  const rsid = 'session-replace-00013'
  const rfile = makeSession('--D-ws--', rsid, [metaFrame(rsid), userEv(120, '被替换前')])
  await c1.scanOnce()
  received = []
  // 一个新帧只含带 surfaceOp replace 的 system/message（无任何新 user/assistant 消息）
  const onlyReplaceFrame = { type: 'system/message', seq: 121, time: 1797966160000, surfaceOp: { op: 'replace', startSeq: 119, endSeq: 120 }, data: { message: { role: 'system', content: [{ type: 'text', text: 'sys' }] } } }
  appendFrames(rfile, [onlyReplaceFrame])
  await c1.scanOnce()
  const rr = received.filter((x) => x.body.sessionId === rsid)
  ok('无新消息但带 branchReplaces 仍上报', rr.length === 1 && Array.isArray(rr[0].body.branchReplaces) && rr[0].body.branchReplaces.some((x) => x.startSeq === 119 && x.endSeq === 120 && x.bySeq === 121), rr.map((x) => x.body.branchReplaces))
  ok('该批 messages 为空数组', rr.length === 1 && Array.isArray(rr[0].body.messages) && rr[0].body.messages.length === 0, rr[0] && rr[0].body.messages)
  received = []

  // 纯工具帧：tool/call 等被过滤后 newMessages=0, replaces=0 → 游标必须推进到最新完整帧末尾
  const tsid = 'session-tools-00014'
  const tfile = makeSession('--D-ws--', tsid, [metaFrame(tsid), userEv(130, '先说话')])
  await c1.scanOnce()
  received = []
  appendFrames(tfile, [{ type: 'tool/call', seq: 131, time: 1797966160000, data: { callId: 'c', name: 'pwsh', arguments: '{}' } }])
  await c1.scanOnce()
  const stAfterTool = JSON.parse(fs.readFileSync(stateFile1, 'utf8'))
  const fsize = fs.statSync(tfile).size
  ok('纯工具帧后游标推进到文件末尾', JSON.parse(stAfterTool.sessions[tsid].cursor).byteOffset === fsize, { cursor: stAfterTool.sessions[tsid].cursor, fsize })
  ok('纯工具帧不产生 ingest 上报', received.length === 0, received.length)
  received = []
}

// ═══════════════════════════════════════════════════════════════════════════
console.log('[9] 审查边界：单帧 150 条消息，第2批 500 失败后重扫补齐全部 150 条（不漏采）')
{
  // 用独立 collector + 独立 sessionsRoot/state
  const stateFile4 = path.join(tmp, 'state4.json')
  const sessionsRoot4 = path.join(tmp, 'sessions4'); fs.mkdirSync(sessionsRoot4, { recursive: true })
  const c4 = createTranscriptCollector({ agentId: 'fish', memoryUrl, sessionsRoot: sessionsRoot4, stateFile: stateFile4, archiveDir: path.join(tmp, 'archive'), workspaceStorageFile: path.join(tmp, 'workspace.json'), scanMs: 0, warn: () => {}, fetchImpl: fetch })
  await c4.scanOnce() // 建基线（空）
  const wsDir4 = path.join(sessionsRoot4, '--D-ws4--'); fs.mkdirSync(wsDir4, { recursive: true })
  const big2Sid = 'session-singleframe-00015'
  const d4 = path.join(wsDir4, big2Sid); fs.mkdirSync(d4, { recursive: true })
  const f4 = path.join(d4, 'session.v4.jsonl.zstd')
  // 第 0 帧 meta；第 1 帧是「同一个大帧」里 150 条消息（JSONL 行合并后一次 zstd）
  const lines = [JSON.stringify(metaFrame(big2Sid))]
  const bigText = lines.map((l) => l + '\n').join('') + Array.from({ length: 150 }, (_, i) => JSON.stringify(userEv(2000 + i, '大帧消息' + i))).join('\n') + '\n'
  fs.writeFileSync(f4, zlib.zstdCompressSync(Buffer.from(bigText, 'utf8')))
  received = []
  ingestCalls = 0
  failOnCall = 2 // 第 1 批（100 条）成功，第 2 批（后 50 条）500
  await c4.scanOnce()
  failOnCall = 0
  const afterFail = received.filter((x) => x.body.sessionId === big2Sid)
  ok('第一轮：第1批成功100条、第2批失败未计入', afterFail.length === 1 && afterFail[0].body.messages.length === 100, afterFail.map((x) => x.body.messages.length))
  // 失败后游标应停在帧起点（frameCount=1, byteOffset=第1帧起点），而不是 frame.end
  const stAfterFail = JSON.parse(fs.readFileSync(stateFile4, 'utf8'))
  const curAfterFail = JSON.parse(stAfterFail.sessions[big2Sid].cursor)
  const firstFrameLen = zlib.zstdCompressSync(Buffer.from(lines[0] + '\n', 'utf8')).length
  // 注：第0帧实际写在同一 zstd 流里；起点应等于第1帧的 byteOffset（>0 且 < 文件末尾）
  ok('失败后游标不推进到帧末（留待重扫同帧）', curAfterFail.byteOffset < fs.statSync(f4).size, { cur: curAfterFail, size: fs.statSync(f4).size })

  received = []
  await c4.scanOnce()
  const afterRecover = received.filter((x) => x.body.sessionId === big2Sid)
  // 重扫会重推同帧前100条（幂等），并带上后50条 → 全部150条至少各出现一次
  const seqs = new Set()
  for (const x of afterRecover) for (const m of x.body.messages || []) seqs.add(m.msgSeq)
  ok('失败恢复后补齐全部150条（含第2批后50条）', afterRecover.length >= 1 && [2000, 2049, 2050, 2099, 2149].every((s) => seqs.has(s)), { batches: afterRecover.map((x) => x.body.messages.length), got: seqs.size })
  // 再扫一次不应再重推
  received = []
  await c4.scanOnce()
  ok('补齐后再次扫描不重推', received.filter((x) => x.body.sessionId === big2Sid).length === 0, received.length)
  received = []
}

server.close()
fs.rmSync(tmp, { recursive: true, force: true })
console.log(`\nSUMMARY ${passes}/${passes + failures} passed`)
process.exit(failures ? 1 : 0)
