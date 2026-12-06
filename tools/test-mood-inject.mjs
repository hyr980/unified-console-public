// 情绪注入段（console-mood）——
//
// 用户方向：「能做到上报跟自动注入就行了」。
//
// 压的是「算出来的情绪有没有真回到上下文」：
//   ① 段注册了、名字/order/不插值对不对
//   ② 同一会话两次组装一字不差（前缀缓存的前提）
//   ③ 拿得到情绪时，文本是**人话**（副词＋情绪名＋原因，不是分数表）
//   ④ 后端挂了 ⇒ 返回空串，不抛（情绪是锦上添花，不能挡住对话）
//   ⑤ injectMood=false ⇒ 不注册这段
//
// ⚠️ 需要开发实例在跑（29395/29391）。没有就只跑 ⑤ 那种不需要后端的。

import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/** 假 ctx：只挂插件真正用到的那些（照 smoke-plugin-inject-emotion 的写法） */
function fakeCtx({ withSystemPrompt = true } = {}) {
  const sections = []
  const contexts = []
  const handlers = new Map()
  const tools = []
  const disposers = []
  const ctx = {
    tools: { register: (spec) => { tools.push(spec); return () => {} } },
    on: (evt, fn) => {
      if (!handlers.has(evt)) handlers.set(evt, [])
      handlers.get(evt).push(fn)
      const d = () => {}
      disposers.push(d)
      return d
    },
    get: (name) => {
      if (name === 'systemPrompt') {
        if (!withSystemPrompt) return undefined
        return {
          section: (spec) => { sections.push(spec); const d = () => {}; disposers.push(d); return d },
          context: (spec) => { contexts.push(spec); const d = () => {}; disposers.push(d); return d },
        }
      }
      return undefined
    },
    set: () => {},
    effect: (fn) => { try { const d = fn(); if (typeof d === 'function') disposers.push(d) } catch (e) { throw e } },
  }
  return {
    ctx, sections, contexts, tools, disposers,
    emit: async (evt, ...args) => { for (const fn of handlers.get(evt) || []) await fn(...args) },
    hasHandler: (evt) => (handlers.get(evt) || []).length > 0,
  }
}

const { apply, renderMoodText } = await import(pathToFileURL(join(REPO, 'host', 'plugin', 'lib', 'index.js')).href)

// ─────────── ⓪ 渲染逻辑（纯函数，喂假数据 —— 不依赖后端有没有情绪）
//
// ⚠️ 为什么单独测这一段：第一版只靠"起假宿主、等后端返回"来验，而测试环境的
//    情绪库是空的 ⇒ 永远走不到渲染 items 那条分支。把副词换成裸分数它照样全绿
//    —— 那是假绿。提到模块顶层就是为了能这么测。
{
  const empty = renderMoodText({ empty: true })
  rec('⓪-a 空状态 ⇒ 空串（什么都不注入）', empty === '', JSON.stringify(empty))

  const onlyMood = renderMoodText({ empty: false, mood: { label: '底子偏暖' }, episodes: { items: [] } })
  rec('⓪-b 只有心境、没有活跃片段 ⇒ 只报底色（不拿上一轮硬撑）',
    onlyMood === '心境：底子偏暖', JSON.stringify(onlyMood))

  const withItems = renderMoodText({
    empty: false,
    mood: { label: '底子偏暖' },
    episodes: {
      items: [
        { zh: '懊悔', intensity: 0.55, ageH: 2, sourceText: '验收脚本是假绿' },
        { zh: '认可', intensity: 0.2, ageH: 5 },
      ],
    },
  })
  rec('⭐⭐ ⓪-c 强度用副词不用数字（0.55⇒很、0.2⇒挺，且不出现小数）',
    /很懊悔/.test(withItems) && /挺认可/.test(withItems) && !/\d\.\d/.test(withItems),
    JSON.stringify(withItems))
  rec('⓪-d 原因只给最响的那一条（第二条没有括号）',
    (withItems.match(/（/g) || []).length === 1, JSON.stringify(withItems))
  rec('⓪-e 带心境尾巴', /｜\s*心境：底子偏暖/.test(withItems))

  // ⭐ 2026-11-19 加：原因优先取中文 `causeZh`，没有才退回 `sourceText`。
  //    ⚠️ 上面 ⓪-c/⓪-d 用的**只有 sourceText**，走的正是退路那条分支；
  //    这里补的是「两个都在 ⇒ 必须选中文」—— 少了这条，把优先级写反也照样全绿。
  const both = renderMoodText({
    empty: false,
    episodes: {
      items: [{
        zh: '认可', intensity: 0.6, ageH: 1,
        causeZh: '这一轮磨了很久，最后办成了',
        sourceText: 'Round ?: 235 steps, 3 tool calls, 0 failures.',
      }],
    },
  })
  rec('⭐ ⓪-h 中文原因优先（两个都在时不许吐英文日志）',
    both.includes('这一轮磨了很久，最后办成了') && !both.includes('Round ?'),
    JSON.stringify(both))
  rec('⓪-i 只有英文时仍退回 sourceText（不许把原因弄丢）',
    renderMoodText({ empty: false, episodes: { items: [{ zh: '认可', intensity: 0.6, ageH: 1, sourceText: 'only-english-cause' }] } })
      .includes('only-english-cause'))

  const noZh = renderMoodText({ empty: false, episodes: { items: [{ en: 'joy', intensity: 0.8, ageH: 0.5 }] } })
  rec('⓪-f 没有中文名就显示英文（宁可显示英文，也别把情绪弄丢）',
    noZh.includes('joy'), JSON.stringify(noZh))

  // 四档副词边界
  const adv = (v) => renderMoodText({ empty: false, episodes: { items: [{ zh: 'X', intensity: v, ageH: 0 }] } })
  rec('⓪-g 四档副词边界对（0.75 特别 / 0.5 很 / 0.25 挺 / 0.1 有一点）',
    /特别X/.test(adv(0.75)) && /很X/.test(adv(0.5)) && /挺X/.test(adv(0.25)) && /有一点X/.test(adv(0.1)),
    [adv(0.75), adv(0.5), adv(0.25), adv(0.1)].join(' | '))
}

// 后端在不在
let backendUp = false
try {
  const r = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(3000) })
  backendUp = r.ok
} catch { backendUp = false }
console.log(`开发实例：${backendUp ? '在跑' : '没起'}（${CONTROL}）\n`)

const execOf = (sid) => ({ agent: { session: { id: sid } } })

// ─────────── ① 注册与形状 ───────────
{
  const box = fakeCtx()
  apply(box.ctx, { agentId: 'fish', consoleUrl: CONTROL, port: 0, autoEnsure: false, autoStartSupervisor: false })
  await sleep(300)

  const mood = box.contexts.find((c) => c.name === 'console-mood')
  rec('①-a 注册了情绪注入段（context，不是 section）', !!mood, `contexts=${box.contexts.map((c) => c.name).join(',')}`)
  rec('①-b 段名是 console-mood（不跟 3.0 的 memory3:mood 撞车）', mood && mood.name === 'console-mood')
  rec('①-c order 在注入段(-100)、提醒段(303) 之后', mood && Number(mood.order) > 303, `order=${mood && mood.order}`)
  rec('①-d interpolate=false（内容原样进去）', mood && mood.interpolate === false)

  // 预热 + 触发一次工具结束，让它去拉
  await box.emit('tools/result', execOf('sess-mood-A'), { isError: false })
  await sleep(1500)

  const t1 = mood ? String(mood.text({ agent: { session: { id: 'sess-mood-A' } } }) || '') : ''
  const t2 = mood ? String(mood.text({ agent: { session: { id: 'sess-mood-A' } } }) || '') : ''
  rec('①-e 两次组装一字不差（前缀缓存的前提）', t1 === t2, `len=${t1.length}`)

  if (backendUp) {
    rec('①-f 拿到了非空的情绪文本', t1.length > 0, `len=${t1.length} 内容=${t1.slice(0, 60)}`)
    rec('⭐⭐ ①-g 是**人话**不是分数表（含「我的情绪」或「心境」，且不含裸数字权重）',
      /我的情绪|心境/.test(t1) && !/\d\.\d/.test(t1), t1.slice(0, 70))
  } else {
    console.log('  （开发实例没起，①-f/①-g 跳过）')
  }
}

// ─────────── ④ 后端连不上 ⇒ 空串不抛 ───────────
{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: 'http://127.0.0.1:1', port: 0,
    autoEnsure: false, autoStartSupervisor: false, ensureRetries: 1,
  })
  await sleep(300)
  const mood = box.contexts.find((c) => c.name === 'console-mood')
  let got = null
  let threw = false
  try { got = mood ? mood.text({ agent: { session: { id: 'x' } } }) : null } catch { threw = true }
  rec('④-a 后端连不上时情绪段返回空串（不抛）', !threw && got === '', `threw=${threw} got=${JSON.stringify(got)}`)
}

// ─────────── ⑤ 开关关掉 ───────────
{
  const box = fakeCtx()
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: CONTROL, port: 0,
    autoEnsure: false, autoStartSupervisor: false, injectMood: false,
  })
  await sleep(300)
  const mood = box.contexts.find((c) => c.name === 'console-mood')
  rec('⑤-a injectMood=false ⇒ 不注册情绪段', !mood, `contexts=${box.contexts.map((c) => c.name).join(',')}`)
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
