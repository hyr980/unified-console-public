// Historical Node host regression reference; not a v2 runtime acceptance test.
import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { createServer } from 'node:http'
import { once } from 'node:events'
import { mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import test from 'node:test'
import { fileURLToPath } from 'node:url'

import {
  classifySubagentSession as classifyAgy,
  isSubagentSession as isAgySubagent,
  shouldSkipSubagentPrompt as shouldSkipAgy,
} from '../host/legacy-node-antigravity/lib/prompt-scope.mjs'
import { loadConfig as loadAgyConfig } from '../host/legacy-node-antigravity/lib/config.mjs'
import {
  classifySubagentSession as classifyCodex,
  isSubagentSession as isCodexSubagent,
  shouldSkipSubagentPrompt as shouldSkipCodex,
} from '../host/legacy-node-codex/lib/prompt-scope.mjs'
import { isSubagentPromptContext as isDshSubagent } from '../host/plugin/lib/prompt-scope.mjs'
import { loadConfig as loadCodexConfig } from '../host/legacy-node-codex/lib/codex-config.mjs'
import { handleHandoverHook } from '../host/legacy-node-codex/handover-hook.mjs'

const agyHookScript = fileURLToPath(new URL('../host/legacy-node-antigravity/hooks/hook.mjs', import.meta.url))
const codexOpeningScript = fileURLToPath(new URL('../host/legacy-node-codex/opening-hook.mjs', import.meta.url))
const codexEmotionScript = fileURLToPath(new URL('../host/legacy-node-codex/emotion-hook.mjs', import.meta.url))

function runHookProcess(script, input, extraEnv = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [script], {
      env: { ...process.env, ...extraEnv },
      windowsHide: true,
    })
    let stdout = ''
    let stderr = ''
    child.stdout.setEncoding('utf8')
    child.stderr.setEncoding('utf8')
    child.stdout.on('data', (c) => { stdout += c })
    child.stderr.on('data', (c) => { stderr += c })
    child.on('error', reject)
    child.on('close', (code) => {
      if (code !== 0) return reject(new Error(`hook exited ${code}: ${stderr}`))
      try {
        resolve(JSON.parse(stdout.trim() || '{}'))
      } catch (e) {
        reject(new Error(`invalid json: ${stdout} (${e.message})`))
      }
    })
    child.stdin.end(JSON.stringify(input))
  })
}

function createAgySummariesDb(dir) {
  const dbPath = join(dir, 'conversation_summaries.db')
  const db = new DatabaseSync(dbPath)
  db.exec(`
    CREATE TABLE conversation_summaries (
      conversation_id TEXT PRIMARY KEY,
      title TEXT,
      workspace_uris TEXT,
      killed INTEGER DEFAULT 0,
      parent_conversation_id TEXT DEFAULT ''
    );
    CREATE TABLE conversation_parents (
      conversation_id TEXT PRIMARY KEY,
      parent_id TEXT
    );
  `)
  db.prepare('INSERT INTO conversation_summaries VALUES (?, ?, ?, 0, ?)').run('top-conv', 'Main', '', '')
  db.prepare('INSERT INTO conversation_summaries VALUES (?, ?, ?, 0, ?)').run('sub-by-col', 'Sub1', '', 'top-conv')
  db.prepare('INSERT INTO conversation_summaries VALUES (?, ?, ?, 0, ?)').run('sub-by-table', 'Sub2', '', '')
  db.prepare('INSERT INTO conversation_parents VALUES (?, ?)').run('sub-by-table', 'top-conv')
  db.close()
  return dbPath
}

function createCodexStateDb(dir) {
  const dbPath = join(dir, 'state_5.sqlite')
  const db = new DatabaseSync(dbPath)
  db.exec(`
    CREATE TABLE threads (
      id TEXT PRIMARY KEY,
      source TEXT DEFAULT '',
      thread_source TEXT DEFAULT '',
      originator TEXT DEFAULT '',
      attached_thread_parent_id TEXT DEFAULT ''
    );
  `)
  db.prepare('INSERT INTO threads VALUES (?, ?, ?, ?, ?)').run('top-thread', 'cli', 'user', 'codex_cli_rs', '')
  db.prepare('INSERT INTO threads VALUES (?, ?, ?, ?, ?)').run('exec-thread', 'exec', 'user', 'codex_exec', '')
  db.prepare('INSERT INTO threads VALUES (?, ?, ?, ?, ?)').run('sub-parent', 'cli', 'user', 'codex_cli_rs', 'top-thread')
  db.prepare('INSERT INTO threads VALUES (?, ?, ?, ?, ?)').run('sub-source', '{"subagent":{"thread_spawn":{"parent_thread_id":"top-thread"}}}', '', '', '')
  db.prepare('INSERT INTO threads VALUES (?, ?, ?, ?, ?)').run('sub-ts', 'cli', 'subagent', '', '')
  db.prepare('INSERT INTO threads VALUES (?, ?, ?, ?, ?)').run('sub-guardian', 'cli', 'guardian_review', '', '')
  db.close()
  return dbPath
}

test('Antigravity prompt-scope detects subagents from DB and payload without false positives', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'uc-agy-sub-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const dbPath = createAgySummariesDb(dir)
  const cfg = { summariesDbPath: dbPath, subagentPromptFilter: true }

  assert.equal(isAgySubagent({ conversationId: 'top-conv' }, cfg), false)
  assert.equal(isAgySubagent({ conversationId: 'unknown-conv' }, cfg), false)
  assert.equal(isAgySubagent({ conversationId: 'sub-by-col' }, cfg), true)
  assert.equal(isAgySubagent({ conversationId: 'sub-by-table' }, cfg), true)
  assert.equal(isAgySubagent({ conversationId: 'top-conv', isSubagent: true }, cfg), true)
  assert.equal(isAgySubagent({ conversationId: 'top-conv', parentConversationId: 'p1' }, cfg), true)
  assert.equal(isAgySubagent({ conversationId: 'top-conv', delegationDepth: 1 }, cfg), true)
  assert.equal(isAgySubagent({ conversationId: 'sub-by-col' }, { summariesDbPath: join(dir, 'missing.db') }), false)

  assert.equal(shouldSkipAgy({ conversationId: 'sub-by-col' }, cfg), true)
  assert.equal(shouldSkipAgy({ conversationId: 'sub-by-col' }, { ...cfg, subagentPromptFilter: false }), false)

  const loadedDefault = loadAgyConfig({}, { CONSOLE_ANTIGRAVITY_SUMMARIES_DB: dbPath })
  assert.equal(loadedDefault.subagentPromptFilter, true)
  assert.equal(loadedDefault.summariesDbPath, dbPath)
  const loadedDisabled = loadAgyConfig({}, { CONSOLE_SUBAGENT_PROMPT_FILTER: '0' })
  assert.equal(loadedDisabled.subagentPromptFilter, false)
})

test('Antigravity hook.mjs skips all UC injections and backend calls for subagent sessions', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'uc-agy-hook-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  const dbPath = createAgySummariesDb(dir)

  let hits = 0
  const server = createServer((_req, res) => {
    hits++
    res.writeHead(200, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ ok: true }))
  })
  server.listen(0, '127.0.0.1')
  t.after(() => server.close())
  await once(server, 'listening')
  const port = String(server.address().port)

  const env = {
    CONSOLE_HOST: '127.0.0.1',
    CONSOLE_PORT: port,
    OFFICE_PORT: port,
    MEM3_PORT: port,
    CONSOLE_DATA_ROOT: dir,
    CONSOLE_ANTIGRAVITY_DATA: join(dir, 'plugin-data'),
    CONSOLE_ANTIGRAVITY_SUMMARIES_DB: dbPath,
    CONSOLE_UNIFIED_RECALL: '1',
  }

  const startRes = await runHookProcess(agyHookScript, {
    hookEventName: 'SessionStart',
    conversationId: 'sub-by-col',
    workspacePaths: [dir],
  }, env)
  assert.deepEqual(startRes, {})

  const preRes = await runHookProcess(agyHookScript, {
    hookEventName: 'PreInvocation',
    conversationId: 'sub-by-table',
    workspacePaths: [dir],
    lastUserInput: '请帮我查一下记忆库配置',
    invocationNum: 0,
  }, env)
  assert.deepEqual(preRes, {})
  assert.equal(hits, 0)
})

test('Codex prompt-scope detects subagents from state_5.sqlite, transcript head, and payload', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'uc-codex-sub-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  createCodexStateDb(dir)
  const cfg = { codexHome: dir, subagentPromptFilter: true }

  assert.equal(isCodexSubagent({ session_id: 'top-thread' }, cfg), false)
  assert.equal(isCodexSubagent({ session_id: 'exec-thread' }, cfg), false)
  assert.equal(isCodexSubagent({ session_id: 'unknown-thread' }, cfg), false)
  assert.equal(isCodexSubagent({ session_id: 'sub-parent' }, cfg), true)
  assert.equal(isCodexSubagent({ session_id: 'sub-source' }, cfg), true)
  assert.equal(isCodexSubagent({ session_id: 'sub-ts' }, cfg), true)
  assert.equal(isCodexSubagent({ session_id: 'sub-guardian' }, cfg), true)
  assert.equal(isCodexSubagent({ session_id: 'top-thread', is_subagent: true }, cfg), true)
  assert.equal(isCodexSubagent({ session_id: 'top-thread', parent_session_id: 'p1' }, cfg), true)

  const rolloutSub = join(dir, 'rollout-sub.jsonl')
  writeFileSync(rolloutSub, JSON.stringify({
    type: 'session_meta',
    payload: { id: 'fresh-sub', source: { subagent: { thread_spawn: { parent_thread_id: 'top-thread' } } } },
  }) + '\n')
  assert.equal(isCodexSubagent({ session_id: 'fresh-sub', transcript_path: rolloutSub }, cfg), true)

  const rolloutMain = join(dir, 'rollout-main.jsonl')
  writeFileSync(rolloutMain, JSON.stringify({
    type: 'session_meta',
    payload: { id: 'fresh-main', source: 'cli' },
  }) + '\n')
  assert.equal(isCodexSubagent({ session_id: 'fresh-main', transcript_path: rolloutMain }, cfg), false)

  assert.equal(shouldSkipCodex({ session_id: 'sub-parent' }, cfg), true)
  assert.equal(shouldSkipCodex({ session_id: 'sub-parent' }, { ...cfg, subagentPromptFilter: false }), false)

  const loadedDefault = loadCodexConfig({}, { CODEX_HOME: dir })
  assert.equal(loadedDefault.subagentPromptFilter, true)
  const loadedDisabled = loadCodexConfig({}, { CODEX_HOME: dir, CONSOLE_SUBAGENT_PROMPT_FILTER: 'false' })
  assert.equal(loadedDisabled.subagentPromptFilter, false)
})

test('Codex opening-hook, emotion-hook, and handover-hook skip subagent sessions', async (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'uc-codex-hook-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))
  createCodexStateDb(dir)

  let hits = 0
  const server = createServer((_req, res) => {
    hits++
    res.writeHead(200, { 'Content-Type': 'application/json' })
    res.end(JSON.stringify({ ok: true, agentId: 'codex', text: 'opening' }))
  })
  server.listen(0, '127.0.0.1')
  t.after(() => server.close())
  await once(server, 'listening')
  const port = String(server.address().port)

  const env = {
    CONSOLE_HOST: '127.0.0.1',
    CONSOLE_AGENT_ID: 'codex',
    MEM3_PORT: port,
    CODEX_HOME: dir,
    CONSOLE_CODEX_STATE_DIR: join(dir, 'state'),
    CONSOLE_UNIFIED_RECALL: '1',
  }

  const openRes = await runHookProcess(codexOpeningScript, {
    hook_event_name: 'SessionStart',
    source: 'startup',
    session_id: 'sub-source',
  }, env)
  assert.deepEqual(openRes, {})

  const emoRes = await runHookProcess(codexEmotionScript, {
    hook_event_name: 'UserPromptSubmit',
    session_id: 'sub-parent',
    turn_id: 't1',
    cwd: dir,
    prompt: '检查一下记忆库状态',
  }, env)
  assert.deepEqual(emoRes, {})
  assert.equal(hits, 0)

  let launched = false
  const handRes = handleHandoverHook(
    { hook_event_name: 'Stop', stop_hook_active: false, session_id: 'sub-ts', turn_id: 't1', cwd: dir, last_assistant_message: '完成【Codex 换会话】' },
    {
      config: () => ({ codexHome: dir, biliAutoSwitch: true, subagentPromptFilter: true }),
      getRound: () => ({ turn: 't1', handover: 1, switched: false, event: 'e1' }),
      launch: () => { launched = true },
    },
  )
  assert.deepEqual(handRes, {})
  assert.equal(launched, false)
})

test('M4 & L-T2: SQLITE_BUSY returns unknown (safe no-inject) without blocking verified main sessions, >16KB rollout & DSH string depth work', (t) => {
  const dir = mkdtempSync(join(tmpdir(), 'uc-busy-sub-'))
  t.after(() => rmSync(dir, { recursive: true, force: true }))

  // 1) Antigravity SQLITE_BUSY: verify top-conv first (cached main), then hold EXCLUSIVE lock
  const agyDbPath = createAgySummariesDb(dir)
  const agyCfg = { summariesDbPath: agyDbPath, subagentPromptFilter: true, sqliteBusyTimeoutMs: 20 }
  assert.equal(classifyAgy({ conversationId: 'top-conv' }, agyCfg).status, 'main')
  assert.equal(shouldSkipAgy({ conversationId: 'top-conv' }, agyCfg), false)

  const agyLocker = new DatabaseSync(agyDbPath)
  agyLocker.exec('BEGIN EXCLUSIVE')
  try {
    // Unverified session during DB lock -> unknown -> safe no-inject (true)
    const unknownVerdict = classifyAgy({ conversationId: 'unverified-busy-conv' }, agyCfg)
    assert.equal(unknownVerdict.status, 'unknown')
    assert.equal(unknownVerdict.reason, 'sqlite-busy')
    assert.equal(shouldSkipAgy({ conversationId: 'unverified-busy-conv' }, agyCfg), true)
    // Previously verified normal main session is NOT blocked by transient lock
    const cachedMain = classifyAgy({ conversationId: 'top-conv' }, agyCfg)
    assert.equal(cachedMain.status, 'main')
    assert.equal(shouldSkipAgy({ conversationId: 'top-conv' }, agyCfg), false)
  } finally {
    agyLocker.exec('ROLLBACK')
    agyLocker.close()
  }

  // 2) Codex SQLITE_BUSY + >16KB rollout head fallback
  const codexDbPath = createCodexStateDb(dir)
  const codexCfg = { codexHome: dir, subagentPromptFilter: true, sqliteBusyTimeoutMs: 20 }
  assert.equal(classifyCodex({ session_id: 'top-thread' }, codexCfg).status, 'main')

  const bigRolloutSub = join(dir, 'rollout-big-sub.jsonl')
  writeFileSync(bigRolloutSub, JSON.stringify({
    type: 'session_meta',
    payload: {
      id: 'big-sub',
      padding: 'x'.repeat(24000),
      source: { subagent: { thread_spawn: { parent_thread_id: 'top-thread' } } },
    },
  }) + '\n')
  assert.equal(isCodexSubagent({ session_id: 'big-sub', transcript_path: bigRolloutSub }, codexCfg), true)

  const bigRolloutMain = join(dir, 'rollout-big-main.jsonl')
  writeFileSync(bigRolloutMain, JSON.stringify({
    type: 'session_meta',
    payload: { id: 'big-main', padding: 'y'.repeat(24000), source: 'cli' },
  }) + '\n')

  const codexLocker = new DatabaseSync(codexDbPath)
  codexLocker.exec('BEGIN EXCLUSIVE')
  try {
    // Unverified thread with no transcript during lock -> unknown -> safe no-inject
    const lockedUnknown = classifyCodex({ session_id: 'unverified-busy-thread' }, codexCfg)
    assert.equal(lockedUnknown.status, 'unknown')
    assert.equal(shouldSkipCodex({ session_id: 'unverified-busy-thread' }, codexCfg), true)

    // Verified normal main thread stays main even during transient lock
    assert.equal(shouldSkipCodex({ session_id: 'top-thread' }, codexCfg), false)

    // Main thread with readable rollout head resolves to main even while DB is locked
    const byTranscript = classifyCodex({ session_id: 'big-main', transcript_path: bigRolloutMain }, codexCfg)
    assert.equal(byTranscript.status, 'main')
    assert.equal(shouldSkipCodex({ session_id: 'big-main', transcript_path: bigRolloutMain }, codexCfg), false)
  } finally {
    codexLocker.exec('ROLLBACK')
    codexLocker.close()
  }

  // 3) DSH string delegationDepth and flattened origin
  assert.equal(isDshSubagent({ origin: 'subagent' }), true)
  assert.equal(isDshSubagent({ delegationDepth: '2' }), true)
  assert.equal(isDshSubagent({ delegationDepth: '0' }), false)
  assert.equal(isDshSubagent({ session: { header: { delegationDepth: '1' } } }), true)
})
