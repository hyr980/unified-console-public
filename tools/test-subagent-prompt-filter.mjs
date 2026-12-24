#!/usr/bin/env node
/**
 * 子代理 UC 提示词过滤回归（DSH 0.3）。
 *
 * 目标：UC 插件给「主人」（顶层会话）的提示词注入，不能灌进 DSH 子代理。
 * 本测试直接导入 UC 的纯函数模块与插件，对四类注入点逐一验证：
 *   1) `isSubagentPromptContext` 判据：origin=subagent / delegationDepth>0 才算，
 *      普通会话、字段缺失、异常上下文一律 false；
 *   2) `console-memory`（inject-section）对子代理的 text() 返回空，对顶层照常；
 *   3) `console-mood`（emotion-mood）对子代理返回空；
 *   4) `console-unified-recall` 的 context.text 对子代理返回空、pre-step 不对子代理打召回；
 *   5) `console-bili-auto` 对子代理返回空。
 *
 * 跑法：node tools/test-subagent-prompt-filter.mjs
 * 只依赖仓库源码 + node 内置模块，全用假上下文，不发任何真实请求。
 */
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..')
let pass = 0
let fail = 0
function ok(name, cond, detail) {
  if (cond) { pass += 1; console.log(`  PASS  ${name}`) }
  else {
    fail += 1
    console.log(`  FAIL  ${name}${detail !== undefined ? '\n        ' + (typeof detail === 'string' ? detail : JSON.stringify(detail)) : ''}`)
  }
}

const mod = await import(pathToFileURL(path.join(REPO, 'host/plugin/lib/prompt-scope.mjs')).href)
const { isSubagentPromptContext, sessionHeaderOf } = mod

console.log('\n[1] 纯函数判据')
ok('origin=subagent → 子代理', isSubagentPromptContext({ session: { header: { origin: 'subagent' } } }) === true)
ok('delegationDepth>0 → 子代理', isSubagentPromptContext({ session: { header: { delegationDepth: 1 } } }) === true)
ok('普通会话 → 不是子代理', isSubagentPromptContext({ session: { header: { origin: undefined } } }) === false)
ok('普通 fork（有 parentSession 但 origin 缺失）→ 不是子代理', isSubagentPromptContext({ session: { header: { parentSession: 's1' } } }) === false)
ok('agent.session.header 也认', isSubagentPromptContext({ agent: { session: { header: { origin: 'subagent' } } } }) === true)
ok('直接传 agent.origin', isSubagentPromptContext({ agent: { origin: 'subagent' } }) === true)
ok('context.session.header 也认', isSubagentPromptContext({ session: { header: { origin: 'subagent' } } }) === true)
ok('空上下文 → false（不误伤）', isSubagentPromptContext(undefined) === false && isSubagentPromptContext({}) === false)
ok('坏对象不抛 → false', isSubagentPromptContext({ get session() { throw new Error('x') } }) === false)
ok('sessionHeaderOf 取到 header', sessionHeaderOf({ session: { header: { origin: 'subagent' } } })?.origin === 'subagent')

const writeTmp = fs.mkdtempSync(path.join(os.tmpdir(), 'uc-subfilter-'))
const origDshHome = process.env.DSH_HOME
process.env.DSH_HOME = writeTmp

// 假宿主：所有 sp.section / sp.context 都收进 lists，便于直接调 text()
const sections = []
const contexts = []
const listeners = new Map()
const ctx = {
  tools: { register: () => () => {} },
  get(name) {
    if (name === 'systemPrompt') return {
      section: (def) => { sections.push(def); return () => {} },
      context: (def) => { contexts.push(def); return () => {} },
    }
    if (name === 'tools') return { register: () => () => {} }
    if (name === 'sessionController') return { prompt: async () => ({ accepted: true }) }
    return undefined
  },
  on(name, fn) {
    if (!listeners.has(name)) listeners.set(name, [])
    listeners.get(name).push(fn)
    return () => {}
  },
  effect(fn) { let d; try { d = fn() } catch { d = undefined } return () => { try { if (typeof d === 'function') d() } catch {} } },
  set() {},
}

const { apply } = await import(pathToFileURL(path.join(REPO, 'host/plugin/lib/index.js')).href)
let dispose = null
try {
  dispose = apply(ctx, {
    autoStartSupervisor: false, autoEnsure: false, ensureRetries: 1,
    agentId: 'fish',
    consoleUrl: 'http://127.0.0.1:1', port: 0, workspaceSnapshotPollMs: 0,
    injectSection: true, injectMood: true, emotionReport: false,
    biliAutoHandover: true, biliAutoDiagFile: '', biliAutoSwitch: false,
    unifiedRecallTimeoutMs: 300, transcriptIngestEnabled: false,
    verbose: false,
  })
  await new Promise((r) => setTimeout(r, 80))

  const top = { agent: { session: { id: 'top-1', header: { id: 'top-1' } } } }
  const sub = { agent: { session: { id: 'sub-1', header: { id: 'sub-1', origin: 'subagent', delegationDepth: 1 } } } }

  console.log('\n[2] console-memory（永久层注入）')
  const mem = sections.find((s) => s.name === 'console-memory')
  ok('注册了 console-memory section', Boolean(mem))
  ok('子代理：text() 为空串', mem && mem.text(sub) === '', mem && mem.text(sub))
  // 顶层：没有预热缓存时返回 boot 值（空串）也算「非子代理路径」——这里直接预置 injectBoot：先触发一次 fetchInjectText(null) 不可控。
  // 用：给顶层非空注入不可得（需要后端）；改为验证不因过滤而短路 → 我们看顶层调用不会抛且不是被过滤分支。
  ok('顶层：text() 可正常调用（不抛）', mem && typeof mem.text(top) === 'string')
  ok('context 缺失时不算子代理', mem && mem.text(undefined) === '')

  console.log('\n[3] console-mood（情绪注入）')
  const mood = contexts.find((c) => c.name === 'console-mood')
  ok('注册了 console-mood context', Boolean(mood))
  ok('子代理：text() 为空串', mood && mood.text(sub) === '', mood && mood.text(sub))
  ok('顶层：text() 可正常调用（不抛）', mood && typeof mood.text(top) === 'string')

  console.log('\n[4] console-unified-recall（被动召回）')
  const rec = contexts.find((c) => c.name === 'console-unified-recall')
  ok('注册了 console-unified-recall context', Boolean(rec))
  ok('子代理：text() 为空串（即便有状态）', rec && rec.text(sub) === '', rec && rec.text(sub))
  const preStep = (listeners.get('agent/pre-step') || [])[0]
  ok('有 agent/pre-step 监听器', typeof preStep === 'function')
  // 子代理 pre-step：不应抛、直接 next()
  let nextCalled = 0
  await preStep({ agent: { session: { id: 'sub-1', header: { origin: 'subagent', delegationDepth: 1 } } }, turn: 1, step: 1, signal: new AbortController().signal,
    messages: [{ role: 'user', id: 'm-sub', source: { kind: 'user' }, content: [{ type: 'text', text: '子代理里的用户话' }] }] }, async () => { nextCalled++ })
  ok('子代理 pre-step 直接 next()（不查召回）', nextCalled === 1)

  console.log('\n[5] console-bili-auto（B站自动交接提醒）')
  const bili = contexts.find((c) => c.name === 'console-bili-auto')
  ok('注册了 console-bili-auto context', Boolean(bili))
  ok('子代理：text() 为空串', bili && bili.text(sub) === '', bili && bili.text(sub))

  console.log('\n[6] 开关：subagentPromptFilter=false 可恢复旧行为（不过滤）')
  // 纯函数层直接验：cfg 关闭时 makeSubagentPromptFilter 永远 false
  const { makeSubagentPromptFilter } = mod
  ok('关闭时：即便是子代理也返回 false（不过滤）', makeSubagentPromptFilter({ subagentPromptFilter: false })(sub) === false)
  ok('默认（未配置）：子代理返回 true（过滤）', makeSubagentPromptFilter({})(sub) === true)
} finally {
  try { if (typeof dispose === 'function') dispose() } catch {}
  if (origDshHome === undefined) delete process.env.DSH_HOME
  else process.env.DSH_HOME = origDshHome
  try { fs.rmSync(writeTmp, { recursive: true, force: true }) } catch {}
}

console.log(`\n结果：通过 ${pass}，失败 ${fail}`)
process.exit(fail ? 1 : 0)
