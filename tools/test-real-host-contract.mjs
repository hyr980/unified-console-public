// 用**真宿主的类型声明**核对插件假设 —— 不需要真宿主在跑，也不是我凭记忆断言。
//
// ⚠️ 这个脚本解决什么问题（2026-11-18 GPT 评审第 6 条）：
//    「真宿主契约未验证」一直挂着。假 ctx 只能证明"我按自己的假设写对了"，
//    证明不了"我的假设跟真宿主一致"。
//    但本机的宿主是打包好的 asar —— 里面的 `src/*.ts` 就是真宿主的类型正本。
//    ⇒ 直接把它拆出来、逐条比对，这就不是假设了：
//      宿主哪天改了签名，这个测试会红，而不是等装了插件才发现。
//
// ⚠️ 判据只认「字段/方法名真的出现在那段类型里」和「运行时形状能过」两件事。
//    不做模糊匹配：类型文本查不到就是查不到，不许用正则凑。
//
// 跑法：node tools/test-real-host-contract.mjs
//      （找不到 app.asar 时明确跳过并说明原因，不当成功）

import { readFileSync, existsSync } from 'node:fs'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
function skip(name, why) { out.push({ name, ok: true }); console.log(`⏭️  ${name}  ${why}`) }

const ASAR = '<DSH_INSTALL>/resources/app.asar'
if (!existsSync(ASAR)) {
  console.log('找不到宿主 app.asar（这台机器上没装桌面端？）—— 这套没法验，不算通过也不算失败')
  process.exit(0)
}

// ─────────── 拆 asar ───────────
const buf = readFileSync(ASAR)
const jsonLen = buf.readUInt32LE(12)
const tree = JSON.parse(buf.slice(16, 16 + jsonLen).toString('utf8'))
const DATA = 8 + buf.readUInt32LE(4)

function nodeAt(path) {
  let cur = tree
  for (const p of path.split('/')) {
    if (!cur.files || !cur.files[p]) return null
    cur = cur.files[p]
  }
  return cur && !cur.files ? cur : null
}
function readAsarText(path) {
  const n = nodeAt(path)
  if (!n) return null
  const off = DATA + Number(n.offset)
  return buf.slice(off, off + n.size).toString('utf8')
}

const P_SC = 'dsh/node_modules/@deepseek-ai/dsh-api-session-controller/src'
const P_SP = 'dsh/node_modules/@deepseek-ai/dsh-system-prompt/src'
const P_TOOLS = 'dsh/node_modules/@deepseek-ai/dsh-tools/src'

const scTypes = readAsarText(`${P_SC}/types.ts`)
const scIndex = readAsarText(`${P_SC}/index.ts`)
const spIndex = readAsarText(`${P_SP}/index.ts`)
const toolEvents = readAsarText(`${P_TOOLS}/events.ts`)
const toolContracts = readAsarText(`${P_TOOLS}/contracts.ts`)

/**
 * 宿主里**所有** .ts 源码（路径 + 文本）。
 *
 * ⚠️ 为什么需要它（2026-11-18 修 ③-f）：
 *    宿主的类型是**多处声明、`declare module` 拼起来**的 ——
 *    只读某一个包的那个文件，会得出"没有某个字段"的错误结论
 *    （`AssembleContext.agent` 就是这样被漏掉的）。
 */
const hostSources = (() => {
  const out = []
  const walk = (node, prefix) => {
    for (const [k, v] of Object.entries(node.files || {})) {
      const p = prefix ? `${prefix}/${k}` : k
      if (v.files) walk(v, p)
      else if (v.size && /^dsh\/node_modules\/@deepseek-ai\/.*\.ts$/.test(p)) {
        const off = DATA + Number(v.offset)
        out.push({ path: p, t: buf.slice(off, off + v.size).toString('utf8') })
      }
    }
  }
  walk(tree, '')
  return out
})()

rec('⓪-a 能从 app.asar 里读到宿主的会话控制器类型', !!scTypes, scTypes ? `${scTypes.length} 字符` : '读不到')
rec('⓪-b 能读到 systemPrompt 的类型', !!spIndex, spIndex ? `${spIndex.length} 字符` : '读不到')
rec('⓪-c 能读到 tools 的事件契约', !!toolEvents && !!toolContracts,
  `${(toolEvents || '').length} / ${(toolContracts || '').length} 字符`)

if (!scTypes || !spIndex || !toolEvents) {
  console.log('\n宿主源码读不全，后面的比对没有意义，就此打住')
  process.exit(1)
}

/** 取一个 interface 的正文（从 `interface X {` 到配对的 `}`） */
function block(src, head) {
  const i = src.indexOf(head)
  if (i < 0) return null
  let depth = 0
  let started = false
  for (let j = i; j < src.length; j += 1) {
    if (src[j] === '{') { depth += 1; started = true }
    else if (src[j] === '}') {
      depth -= 1
      if (started && depth === 0) return src.slice(i, j + 1)
    }
  }
  return null
}

// ─────────── ① sessionController.prompt 的真实签名 ───────────
{
  const req = block(scTypes, 'export interface SessionPromptRequest')
  rec('①-a 真宿主有 SessionPromptRequest', !!req, '')
  const need = ['requestId', 'sessionId', 'mode', 'content', 'clientTimeZone']
  const missing = req ? need.filter((k) => !new RegExp(`\\b${k}\\b`).test(req)) : need
  rec('①-b 插件发的五个字段全在真类型里（多一个少一个都不行）', req && !missing.length,
    missing.length ? `缺 ${missing.join('/')}` : need.join(', '))
  rec("①-c mode 的合法值是 'queue' | 'steer'（插件用的是 queue）",
    !!req && /mode:\s*'queue'\s*\|\s*'steer'/.test(req), req ? (req.match(/mode:[^;]*;/) || [''])[0].trim() : '')

  const val = block(scTypes, 'export interface SessionPromptValue')
  rec('①-d 回执是 { accepted: true }（插件不该去读别的字段）',
    !!val && /accepted:\s*true/.test(val), val ? val.replace(/\s+/g, ' ').slice(0, 80) : '')

  // prompt 方法的第二个参数必须是 AbortSignal —— 插件传的是 AbortSignal.timeout(...)
  const pm = scIndex ? (scIndex.match(/async prompt\([^)]*\)[^{]*/) || [''])[0] : ''
  rec('①-e prompt 的第二个参数是 AbortSignal（插件传的就是它）',
    /signal:\s*AbortSignal/.test(pm), pm.replace(/\s+/g, ' ').trim().slice(0, 90))
}

// ─────────── ② sessionController.create 的真实签名 ───────────
{
  const req = block(scTypes, 'export interface SessionCreateRequest')
  rec('②-a 真宿主有 SessionCreateRequest，且接受 cwd（插件传的就是 cwd）',
    !!req && /\bcwd\?/.test(req), req ? (req.match(/cwd\?:[^;]*;/) || [''])[0].trim() : '')
  const val = block(scTypes, 'export interface SessionCreateValue')
  rec('②-b 创建回执的字段名是 sessionId（插件读的就是它）',
    !!val && /\bsessionId:/.test(val), val ? val.replace(/\s+/g, ' ').slice(0, 90) : '')
}

// ─────────── ③ systemPrompt.section 的真实形状 ───────────
{
  const sec = block(spIndex, 'export interface PromptSection')
  rec('③-a 真宿主有 PromptSection', !!sec, '')
  const need = ['name', 'order', 'text', 'interpolate']
  const missing = sec ? need.filter((k) => !new RegExp(`\\b${k}\\b`).test(sec)) : need
  rec('③-b 插件给的四个字段真存在', sec && !missing.length, missing.length ? `缺 ${missing.join('/')}` : need.join(', '))
  rec('③-c text 可以是函数（插件用它按会话取缓存）',
    !!sec && /text:\s*string\s*\|\s*\(\(context/.test(sec.replace(/\s+/g, ' ')), '')

  const asm = block(spIndex, 'export interface AssembleContext')
  rec('③-g 提示词组装事件是可等待的 presentation waterfall',
    /'system-prompt\/assemble'\([^\n]+next: \(\) => Promise<PromptPresentation>\): Promise<PromptPresentation>/.test(spIndex))
  rec('③-d 真宿主有 AssembleContext', !!asm, '')
  // ⚠️⚠️ 这条**原来核错了**（2026-11-18 修）：只看 `dsh-system-prompt/src/index.ts` 这个 base 接口，
  //    就断言「AssembleContext 里没有 agent 字段」—— 而 `dsh-agent/src/runtime-types.ts`
  //    用 `declare module` 给它**补上了 `agent?: Agent`**，`assembleContextFor` 返回的是
  //    `{ agent, scope: agent, ... }`，**两个都填**。
  //    ⇒ 原判据只会让人得出"插件首选分支永远走不到"这个错误结论（它其实两条路都通）。
  //      判据改成**在宿主所有 .ts 里找 augmentation**：找得到 agent 就说明首选分支有效。
  const augmentations = hostSources.filter((s) => /declare module '@deepseek-ai\/dsh-system-prompt'/.test(s.t)
    && /interface AssembleContext/.test(s.t))
  const agentAugmented = augmentations.some((s) => /\bagent\?\s*:\s*Agent/.test(s.t))
  const hasAgentInBase = asm ? /\bagent\?/.test(asm) : false
  rec('③-e AssembleContext 里有 scope（插件读它取会话 id）', /scope\?/.test(asm || ''),
    asm ? asm.replace(/\s+/g, ' ').slice(0, 80) : '')
  rec('③-f AssembleContext 的 agent 字段由宿主 augmentation 补上（插件首选 context.agent 是有效的）',
    hasAgentInBase || agentAugmented,
    agentAugmented
      ? `augmentation 在 ${augmentations.map((s) => s.path.split('/').slice(-2).join('/')).join(', ')}`
      : (hasAgentInBase ? 'base 接口里就有' : '两处都没有 —— 插件只能靠 scope 退路'))
  // ⭐ 再加一条：真宿主的构造函数就是 `{ agent, scope: agent }`，
  //    拿它当判据能挡住"哪天改成只填一个"的回归。
  //    ⚠️ 不能只取**第一个**提到 assembleContextFor 的文件 —— 先命中的往往是
  //       `dsh-agent/src/agent.ts` 那种 re-export 壳子（里面只有 import/export，没有函数体），
  //       拿它当判据会假红。⇒ 在全部源里找，有一个真写着 `return { agent, scope: agent }` 就算过。
  const ctor = hostSources.find((s) => /return\s*\{\s*agent\s*,\s*scope\s*:\s*agent/.test(s.t.replace(/\s+/g, ' ')))
  rec('③-f2 assembleContextFor 真的同时填了 agent 与 scope',
    !!ctor, ctor ? ctor.path.split('/').slice(-2).join('/') : '找不到那个 return')
}

// ─────────── ④ tools 两个钩子的真实契约 ───────────
{
  const pre = (toolEvents.match(/'tools\/pre-execute'\([^)]*\)[^\n]*/) || [''])[0]
  rec('④-a tools/pre-execute 的签名是 (exec, next) 并返回 PreToolDecision',
    /tools\/pre-execute/.test(pre) && /next:\s*\(\)\s*=>\s*Promise<PreToolDecision>/.test(pre),
    pre.replace(/\s+/g, ' ').slice(0, 100))
  rec('④-b 它在文档里被标成 waterfall（所以必须 return 或调 next）',
    /@mode waterfall/.test(toolEvents.slice(Math.max(0, toolEvents.indexOf("'tools/pre-execute'") - 1200), toolEvents.indexOf("'tools/pre-execute'"))),
    '')

  const kinds = ['allow', 'deny', 'cancel', 'ask']
  const missing = kinds.filter((k) => !new RegExp(`kind:\\s*'${k}'`).test(toolContracts))
  rec('④-c PreToolDecision 的四种 kind 都在（插件必须原样穿透，不改写）',
    !missing.length, missing.length ? `缺 ${missing.join('/')}` : kinds.join(' / '))

  const res = (toolEvents.match(/'tools\/result'\([^)]*\)[^\n]*/) || [''])[0]
  rec('④-d tools/result 返回 undefined（emit 型，返回值没人看）',
    /tools\/result/.test(res) && /:\s*undefined/.test(res), res.replace(/\s+/g, ' ').slice(0, 100))
}

// ─────────── ④-b 收尾提醒依赖的两个契约（2026-11-19 加）───────────
//
// ⚠️ 这一节压的是「我不能凭文档印象写代码」：
//    自动收尾提醒用 `agent/turn-stopping` 当轮次边界、用 `systemPrompt.context`
//    当注入位 —— 两者要是签名不对，提醒要么永不结算、要么递不上去，
//    而**两种情况下都只是"不提醒"**，跟"本来就不需要提醒"长得一模一样。
{
  const agentSources = hostSources.filter((s) => /dsh\/node_modules\/@deepseek-ai\/dsh-agent\/src\//.test(s.path))
  const turnEvent = agentSources
    .map((s) => ({ path: s.path, m: (s.t.match(/'agent\/turn-stopping'\([^)]*\)[^\n]*/g) || []) }))
    .find((x) => x.m.length)

  rec('④-e 真宿主有 agent/turn-stopping 事件（这就是轮次边界）',
    !!turnEvent, turnEvent ? `${turnEvent.path.split('/').slice(-2).join('/')} 里 ${turnEvent.m.length} 处声明` : '没找到')

  const sig = turnEvent ? turnEvent.m[0] : ''
  rec('④-f 它的 payload 带 agent 与 turn（插件两个都要读）',
    /payload:\s*\{[^}]*agent/.test(sig) && /payload:\s*\{[^}]*turn/.test(sig),
    sig.replace(/\s+/g, ' ').slice(0, 120))

  // ⚠️ 判据不是"这段里出现了 @mode serial" —— 紧邻的上一个事件注释块里
  //    也有一行 `@mode emit`（assistant-stream），任何一条都会让它假过。
  //    取**最后一个** @mode，那才是这个事件自己的（注释总是紧跟声明）。
  const srcText = turnEvent ? agentSources.find((s) => s.path === turnEvent.path).t : ''
  const at = srcText.indexOf("'agent/turn-stopping'")
  const comment = at >= 0 ? srcText.slice(Math.max(0, at - 1500), at) : ''
  const modes = [...comment.matchAll(/@mode\s+(\w+)/g)].map((m) => m[1])
  const ownMode = modes.length ? modes[modes.length - 1] : ''
  rec('④-g 它是 serial 型（宿主会 await 我，不是 emit）',
    ownMode === 'serial', `最后一个 @mode = ${ownMode || '(没写着)'}（这段共 ${modes.length} 个）`)

  // systemPrompt.context：Plugin 的注入位
  const ctxM = (spIndex.match(/context\(context:\s*PromptContext\)[^\n]*/) || [''])[0]
  rec('④-h systemPrompt.context 接受 PromptContext 并返回 disposer',
    /context\(context:\s*PromptContext\)/.test(ctxM) && /\(\)\s*=>\s*void/.test(ctxM),
    ctxM.replace(/\s+/g, ' ').slice(0, 110))

  const pc = (spIndex.match(/interface PromptContext\s*\{[\s\S]*?\n\}/) || [''])[0]
  const pcFields = ['name', 'order', 'text', 'interpolate', 'required']
  const pcMissing = pcFields.filter((f) => !new RegExp(`\\b${f}\\??:`).test(pc))
  rec('④-i PromptContext 的字段都在（插件用 name/order/text/interpolate）',
    !!pc && !pcMissing.length, pcMissing.length ? `缺 ${pcMissing.join('/')}` : pcFields.join(', '))
  rec('④-j text 可以是函数（收尾提醒按会话现算，必须允许函数）',
    /text:\s*string\s*\|\s*\(\(context:\s*AssembleContext\)\s*=>\s*string\)/.test(pc),
    (/text:[^\n]*/.exec(pc) || [''])[0].replace(/\s+/g, ' ').slice(0, 110))
}

// ─────────── ⑤ 运行时：用真宿主的形状喂插件，看能不能读出会话 id ───────────
//
// 这一步是"模拟真宿主"的实质部分：不是拿我编的 exec 去喂，而是按真宿主的
// 构造方式造对象（Agent.id ＝ SessionId；Agent.session.id 也在；
// AssembleContext 只有 scope，scope 就是 Agent 本身）。
{
  const { apply } = await import('../host/plugin/lib/index.js')
  const handlers = new Map()
  let sectionDef = null
  let fetchedSessionId = null
  let injectCalls = 0

  const fakeSession = { id: 'real-shape-sess-1' }
  const realAgent = { id: 'real-shape-sess-1', session: fakeSession }

  // 假后端：只回注入文本，顺便把"插件认为的会话 id"记下来
  const http = await import('node:http')
  const srv = http.createServer((req, res) => {
    const u = new URL(req.url, 'http://x')
    const json = (o) => { res.writeHead(200, { 'content-type': 'application/json' }); res.end(JSON.stringify(o)) }
    if (u.pathname === '/ensure') return json({ ok: true, services: { memory: { port: PORT } } })
    if (u.pathname === '/inject') { injectCalls += 1; fetchedSessionId = req.headers['x-mem3-agent'] || null; return json({ ok: true, text: '## 真宿主形状\n- x' }) }
    if (u.pathname === '/agents') return json({ ok: true })
    if (u.pathname === '/bindings') return json({ ok: true, bindings: [] })
    if (u.pathname === '/tasks/notify/claim') return json({ ok: true, claimed: [] })
    if (u.pathname === '/sessions') return json({ ok: true })
    if (u.pathname === '/emotion/report') return json({ ok: true })
    res.writeHead(404); res.end('{}')
  })
  const PORT = await new Promise((r) => srv.listen(0, '127.0.0.1', () => r(srv.address().port)))

  apply({
    get: (n) => {
      if (n === 'systemPrompt') return { section: (def) => { sectionDef = def; return () => {} }, context: () => () => {} }
      if (n === 'sessionController') return undefined
      return undefined
    },
    tools: { register: () => () => {} },
    on: (e, f) => { if (!handlers.has(e)) handlers.set(e, []); handlers.get(e).push(f); return () => {} },
    set: () => {}, effect: (f) => f(),
  }, {
    agentId: 'fish', consoleUrl: `http://127.0.0.1:${PORT}`, port: 0,
    autoEnsure: false, autoStartSupervisor: false, maintenancePollMs: 0,
  })

  await new Promise((r) => setTimeout(r, 800))

  rec('⑤-a 注册出了注入段', !!sectionDef, sectionDef ? sectionDef.name : '')

  // 真宿主的 AssembleContext：只有 scope，且 scope 就是 Agent
  const ctxReal = { scope: realAgent }
  let textA = ''
  try { textA = sectionDef.text(ctxReal) } catch (e) { textA = `THREW: ${e.message}` }
  rec('⑤-b 用真宿主的 AssembleContext（只有 scope）调 text 不抛',
    !textA.startsWith('THREW'), textA.startsWith('THREW') ? textA : `${textA.length} 字符`)

  // 触发一次预热，让插件真去请求，然后看它带没带身份头
  const pre = (handlers.get('tools/pre-execute') || [])[0]
  const execReal = { callId: 'c1', name: 'x', arguments: {}, agent: realAgent, signal: new AbortController().signal }
  await pre(execReal, async () => ({ kind: 'allow' }))
  await new Promise((r) => setTimeout(r, 900))

  // ⚠️ 这一条是关键：插件必须从 scope（＝Agent）里把会话 id 读出来，
  //    读不出来就等于"注入了但每个会话共用一份"——前缀缓存直接废掉。
  //
  // ⚠️⚠️ 判据必须是**会区分正反答案**的（2026-11-18 自查）：
  //    只看"有文本"不行 —— 开机那份也是同样的文本，读不读得出会话 id 都过。
  //    能区分的是**请求次数**：新会话若被正确识别，会再发一次 /inject；
  //    若识别不出来（sessionId=null），走的是 injectBoot 缓存，一个请求都不会发。
  const beforeNew = injectCalls
  const anotherAgent = { id: 'real-shape-sess-2', session: { id: 'real-shape-sess-2' } }
  await pre({ callId: 'c2', name: 'x', arguments: {}, agent: anotherAgent, signal: new AbortController().signal }, async () => ({ kind: 'allow' }))
  await new Promise((r) => setTimeout(r, 900))
  rec('⑤-c 换了会话会真的再拉一次（说明会话 id 真从 Agent 里读出来了）',
    injectCalls === beforeNew + 1, `新增 ${injectCalls - beforeNew} 次 /inject`)

  // 反过来：同一个会话再来一次，一个请求都不该发（缓存命中）
  const beforeSame = injectCalls
  await pre(execReal, async () => ({ kind: 'allow' }))
  await new Promise((r) => setTimeout(r, 400))
  rec('⑤-c2 同一会话再来一次不再请求（会话内冻结生效）',
    injectCalls === beforeSame, `新增 ${injectCalls - beforeSame} 次`)

  const textB = sectionDef.text({ scope: realAgent })
  rec('⑤-c3 两个会话都取得到文本', !!textB && textB.length > 0, `${textB.length} 字符`)
  rec('⑤-d 身份头带的是 agentId（真宿主按进程名推导，不会撒谎）',
    fetchedSessionId === 'fish', `x-mem3-agent=${fetchedSessionId}`)

  // 没有 scope 的装配（理论上不该出现，但绝不能抛）
  let textC = ''
  try { textC = sectionDef.text({}) } catch (e) { textC = `THREW: ${e.message}` }
  rec('⑤-e 没有 scope 时也不抛（退回开机那份，可能是空串）',
    !textC.startsWith('THREW'), textC.startsWith('THREW') ? textC : `${textC.length} 字符`)

  try { srv.close() } catch {}
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
