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
  isSubagentSession as isAgySubagent,
  shouldSkipSubagentPrompt as shouldSkipAgy,
} from '../host/antigravity/lib/prompt-scope.mjs'
import { loadConfig as loadAgyConfig } from '../host/antigravity/lib/config.mjs'
import {
  isSubagentSession as isCodexSubagent,
  shouldSkipSubagentPrompt as shouldSkipCodex,
} from '../host/codex/lib/prompt-scope.mjs'
import { loadConfig as loadCodexConfig } from '../host/codex/lib/codex-config.mjs'
import { handleHandoverHook } from '../host/codex/handover-hook.mjs'

const agyHookScript = fileURLToPath(new URL('../host/antigravity/hooks/hook.mjs', import.meta.url))
const codexOpeningScript = fileURLToPath(new URL('../host/codex/opening-hook.mjs', import.meta.url))
const codexEmotionScript = fileURLToPath(new URL('../host/codex/emotion-hook.mjs', import.meta.url))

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
