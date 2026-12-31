// Historical Node host regression reference; not a v2 runtime acceptance test.
// Hermetic regression: only fake input/config and temporary local files, no live workspaces or model calls.
import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, rmSync, readFileSync, writeFileSync, existsSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { tmpdir } from 'node:os'
import { fileURLToPath } from 'node:url'
import { execFileSync } from 'node:child_process'
import { handleHandoverHook } from '../host/legacy-node-codex/handover-hook.mjs'
import { withHandoverState, handoverRound } from '../host/legacy-node-codex/lib/bili-auto.mjs'

const root = fileURLToPath(new URL('../', import.meta.url))
const host = join(root,'host','legacy-node-codex')
const dir = mkdtempSync(join(tmpdir(), 'uc-codex-handover-'))
const cwd = join(dir, 'workspace')
const stateDir = join(dir, 'state')
const cfg = {stateDir,biliAutoSwitch:true}
const base = {cwd,session_id:'s1',turn_id:'t1'}
let launches = []
const run = (input, options = {}) => handleHandoverHook(input, {
  config: () => cfg, launch: (...args) => launches.push(args), ...options
})
const tool = extra => ({ ...base,hook_event_name:'PostToolUse',tool_use_id:'tool1',
  tool_name:'mcp__unified_console_v4__memory_write',
  tool_input:{domain:'handover',workspace:cwd},
  tool_response:{structuredContent:{ok:true,id:42}},...extra})
const stop = extra => ({...base,hook_event_name:'Stop',stop_hook_active:false,...extra})
const marker = '已结束\n【Codex 换会话】'
try {
  mkdirSync(cwd,{recursive:true})
  mkdirSync(stateDir,{recursive:true})
  const configFile = join(dir,'host-config.json')
  writeFileSync(configFile,JSON.stringify({stateDir,biliAutoSwitch:true,transcriptIngestEnabled:true}))
  const legacyDb = join(stateDir,'wrapup.db')
  writeFileSync(legacyDb,'old state must be ignored')
  // Re-enabling obsolete env/config cannot restore periodic wrap-up.
  const env={...process.env,CODEX_HOME:dir,CONSOLE_CODEX_STATE_DIR:stateDir,CONSOLE_DATA_ROOT:dir,
    CONSOLE_CODEX_CONFIG:configFile,CONSOLE_CODEX_WRAPUP:'1',CONSOLE_HOST:'127.0.0.1',MEM3_PORT:'1'}
  const hook = (script,input) => JSON.parse(execFileSync(process.execPath,
    ['--no-warnings',join(host,script)],{env,input:JSON.stringify(input),encoding:'utf8'}))
  for (const script of ['handover-hook.mjs','wrapup-hook.mjs']) {
    assert.deepEqual(hook(script,tool({tool_name:'unrelated_read'})),{})
    assert.deepEqual(hook(script,stop({turn_id:'fake-no-handover'})),{})
  }
  const emotionHint = hook('emotion-hook.mjs',{...base,hook_event_name:'UserPromptSubmit',prompt:'test'})
  assert.equal(emotionHint.hookSpecificOutput?.hookEventName,'UserPromptSubmit')
  assert.match(emotionHint.hookSpecificOutput?.additionalContext || '',/s1/)
  assert.equal(readFileSync(legacyDb,'utf8'),'old state must be ignored')
  assert.equal(existsSync(join(stateDir,'bili-handover.db')),true)
  assert.deepEqual(run(tool({tool_name:'mcp__unified_console_v4__memory_call'})),{})
  assert.deepEqual(run(tool({tool_input:{domain:'memory',workspace:cwd}})),{})
  assert.deepEqual(run(tool({tool_response:{isError:true,structuredContent:{ok:true,id:42}}})),{})
  assert.deepEqual(run(tool({tool_response:{structuredContent:{ok:true,id:42,dryRun:true}}})),{})
  assert.deepEqual(run(tool({tool_input:{domain:'handover',workspace:'relative'}})),{})
  assert.equal(handoverRound(cfg,'s1'),undefined)
  assert.deepEqual(run(tool()),{})
  assert.equal(handoverRound(cfg,'s1').handover,42)
  run(stop())
  run(stop({turn_id:'other',last_assistant_message:marker}))
  run(stop({stop_hook_active:true,last_assistant_message:marker}))
  run(stop({last_assistant_message:marker}),{config:()=>({...cfg,biliAutoSwitch:false})})
  assert.deepEqual(launches,[])
  run(stop({last_assistant_message:marker}))
  assert.deepEqual(launches,[['s1','t1']])
  withHandoverState(cfg,db=>db.prepare('UPDATE handover_round SET switched=? WHERE session=?').run('new','s1'))
  run(stop({last_assistant_message:marker}))
  assert.equal(launches.length,1)
  withHandoverState(cfg,db=>db.prepare('INSERT OR REPLACE INTO handover_round VALUES (?,?,?,?,?,?)')
    .run('s1',process.platform==='win32'?cwd.toLowerCase():cwd,'t1','event-id',null,null))
  run(tool())
  run(stop())
  assert.deepEqual(launches,[['s1','t1'],['s1','t1']])
  console.log('PASS archived Node wrapup inert; handover and switch. V2 installer checks are in installed-host.test.mjs.')
} finally {
  rmSync(dir,{recursive:true,force:true})
}
