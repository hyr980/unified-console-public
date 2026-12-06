// 插件冒烟：不开宿主，直接给插件喂一个假 ctx，验证三件事在不依赖宿主时也成立。
//
// ⚠️ 为什么值得这么测：插件的失败模式分两类 ——
//   ① 逻辑不对（该报的没报、该判的判错）—— 假 ctx 能测出来；
//   ② 宿主契约不对（`ctx.get('sessionController')` 拿不到、`prompt` 签名不对）—— 测不出来，
//      那只能装进真宿主验证。
//    先测①，把②留成一条明确的"未验证项"，而不是混在一起当"都测过了"。
//
// 跑法：node tools/smoke-host.mjs

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const PLUGIN = join(REPO, 'host', 'plugin', 'lib', 'index.js')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ── 造一个最小的假宿主 ctx ──
const registeredTools = []
const prompts = []
const disposers = []
/** 插件把状态挂到 ctx.set('consoleHost', {status}) —— 这里接住它，好读真实门牌号 */
let consoleHost = null

const ctx = {
  tools: {
    register(def) {
      registeredTools.push(def)
      return () => { /* unregister */ }
    },
  },
  on(event, fn) {
    if (event === 'tools/pre-execute') {
      // 记下来，后面手工触发
      ctx.__preExecute = fn
    }
    return () => { /* off */ }
  },
  effect(fn) {
    const d = fn()
    if (typeof d === 'function') disposers.push(d)
    return () => { if (typeof d === 'function') d() }
  },
  set(key, value) {
    if (key === 'consoleHost') consoleHost = value
  },
  get(name) {
    if (name === 'sessionController') {
      return {
        async prompt(req, signal) {
          if (!signal) throw new Error('契约要求位置参数 signal')
          prompts.push(req)
          return { ok: true }
        },
      }
    }
    return undefined
  },
}

const mod = await import(pathToFileURL(PLUGIN).href)
rec('插件能 import', typeof mod.apply === 'function', `name=${mod.name}`)

mod.apply(ctx, {
  consoleUrl: 'http://127.0.0.1:29395',
  port: 19397,
  agentId: 'fish',
  nick: '维护 Agent',
  autoEnsure: true,
  verbose: false,
})

// 等它把端点起起来、ensure 跑完
await new Promise((r) => setTimeout(r, 6000))

rec('注册了工具', registeredTools.length >= 3, registeredTools.map((t) => t.name).join(', '))
const names = registeredTools.map((t) => t.name)
rec('三个工具齐', ['console_status', 'console_ensure', 'console_bind_current'].every((n) => names.includes(n)), names.join(','))

// ── 每个工具定义都要有 output.schema 与 render（少了注册会失败，那是宿主侧的判据）──
const shapeOk = registeredTools.every((t) => t.output && t.output.schema && typeof t.output.render === 'function')
rec('工具定义形状合规', shapeOk, shapeOk ? '' : '缺 output.schema 或 render')

// ── 触发一次"工具调用"，看它会不会上报会话 ──
if (typeof ctx.__preExecute === 'function') {
  await ctx.__preExecute({ agent: { session: 'sess-host-test-1' } })
  await new Promise((r) => setTimeout(r, 800))
}

// ── 直接读控制面，核对会话真上报了 ──
try {
  const r = await fetch('http://127.0.0.1:29395/sessions?agentId=fish', { signal: AbortSignal.timeout(5000) })
  const d = await r.json()
  const hit = (d.sessions || []).some((s) => s.sessionId === 'sess-host-test-1')
  rec('会话上报到控制面', hit, hit ? 'sess-host-test-1' : `现有 ${(d.sessions || []).length} 条`)
} catch (e) {
  rec('会话上报到控制面', false, String(e.message || e))
}

// ── 唤醒端点：推一次，看会不会真递进会话 ──
// ⚠️ 端口从插件状态里读，不能写死：19397 被占时插件会退回随机端口（那是设计里的降级），
//    写死就会把"降级成功"误测成"端点坏了"。
const statusFn = () => (consoleHost && typeof consoleHost.status === 'function' ? consoleHost.status() : null)
let actualPort = ''
try {
  const st = statusFn()
  if (st && st.hostPort) actualPort = String(st.hostPort).split(':').pop()
} catch { /* 拿不到就用默认 */ }
if (!actualPort) actualPort = '19397'
const hostPort = `http://127.0.0.1:${actualPort}`
console.log(`   （实测门牌号 ${actualPort}）`)

try {
  const r = await fetch(`${hostPort}/console/wake`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ agentId: 'fish', eventId: 'evt-1', text: '测试唤醒' }),
    signal: AbortSignal.timeout(5000),
  })
  const d = await r.json()
  rec('唤醒端点接得住', d.ok === true, JSON.stringify(d))
  rec('唤醒真的递进了会话', prompts.length >= 1, prompts.length ? JSON.stringify(prompts[prompts.length - 1]).slice(0, 120) : '没有 prompt 调用')
} catch (e) {
  rec('唤醒端点接得住', false, String(e.message || e))
}

// ── 幂等：同一个 eventId 推两次，只叫一次 ──
{
  const before = prompts.length
  try {
    await fetch(`${hostPort}/console/wake`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ agentId: 'fish', eventId: 'evt-1', text: '重复推送' }),
      signal: AbortSignal.timeout(5000),
    })
    rec('重复 eventId 去重', prompts.length === before, `prompt 次数 ${before} → ${prompts.length}`)
  } catch (e) {
    rec('重复 eventId 去重', false, String(e.message || e))
  }
}

// ── 别人的唤醒不该进我这个会话 ──
{
  const before = prompts.length
  try {
    const r = await fetch(`${hostPort}/console/wake`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ agentId: 'codex', eventId: 'evt-other', text: '给别人的' }),
      signal: AbortSignal.timeout(5000),
    })
    const d = await r.json()
    rec('别人的唤醒被拒', d.ok === false && prompts.length === before, JSON.stringify(d).slice(0, 100))
  } catch (e) {
    rec('别人的唤醒被拒', false, String(e.message || e))
  }
}

// 收尾
for (const d of disposers) { try { d() } catch { /* 已释放 */ } }
await new Promise((r) => setTimeout(r, 300))

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
