// 永久层的**预算**：写完之后这条到底会不会被注入（2026-11-18，用户「超了别静默」）。
//
// ⚠️ 这一套压的是「静默丢条目」这个真毛病：
//    `renderInject` 装不下就跳过这条（截半句的红线比没有更危险，所以绝不截断），
//    但原来**谁被跳过没人知道** —— 红线一旦因为预算不够被跳过，我的行为就悄悄少一条，
//    而库里看着完全正常。
//    ⇒ 判据不是"接口回了 200"，而是：**写完之后回执里说没说清这条被装进去了没有**。
//
// ⚠️ 另外压两条边界：
//    ② 预算够的时候不许谎报（不能永远说"被挤掉了"）；
//    ③ 挤掉的是**按顺序**挤（先装优先级高的 topic），不是随机挑一条丢。
//
// 跑法：node tools/smoke-bucket-budget.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const ADMIN = { 'content-type': 'application/json', 'x-console-internal': TOKEN }

const tag = Date.now().toString(36)
const A = `bgt-${tag}`
const H = { 'content-type': 'application/json', 'x-mem3-agent': A }

async function call(url, { method = 'GET', headers = H, body } = {}) {
  const r = await fetch(url, {
    method, headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(20000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}
const B = (p) => `${MEMORY}/bucket/agent${p}`

try {
  // ── ① 空层：写完第一条就回执里说清"装进去了" ──
  {
    const r = await call(B('/save'), { method: 'POST', body: { topic: '红线', content: '预算够的时候这条要装得进去' } })
    rec('写一条 ⇒ 回执带 budget 报告', r.status === 200 && typeof r.body?.budget === 'object',
      JSON.stringify(r.body?.budget).slice(0, 160))
    rec('⭐ 它明说这条装进注入了', r.body?.budget?.inThisRender === true,
      `inThisRender=${r.body?.budget?.inThisRender}`)
    rec('这一层现在完整可见（没有条目被挤掉）', r.body?.budget?.complete === true,
      `dropped=${r.body?.budget?.dropped}`)
    rec('报告里带预算分母（前端要显示 已用/预算）',
      typeof r.body?.budget?.budget === 'number' && typeof r.body?.budget?.chars === 'number',
      `${r.body?.budget?.chars}/${r.body?.budget?.budget}`)
  }

  // ── ② 预算挤满：再写的那些要**明确说被挤掉了** ──
  //
  // ⚠️ 怎么造"挤满"：这个 agent 的预算是可自定义的（/agent/budget）。
  //    把预算调到下限 500，然后写几条长文 —— 比慢慢写到 8000 快得多，也不留一堆测试条目。
  {
    await call(`${MEMORY}/agent/budget?agent=${A}`, { method: 'POST', headers: ADMIN, body: { chars: 500 } })
    const b = await call(`${MEMORY}/agent/budget?agent=${A}`, { headers: ADMIN })
    rec('（前置）把这个 agent 的预算压到 500', b.body?.chars === 500, `chars=${b.body?.chars}`)

    // 写一条很长的：500 装不下它
    const long = '这一条很长。'.repeat(80)   // ≈ 480 字，加上标题和格式超过 500
    const r = await call(B('/save'), { method: 'POST', body: { topic: '毛病', content: long } })
    rec('写一条超预算的 ⇒ 保存成功（不拒绝写入）', r.status === 200 && r.body?.ok === true,
      `HTTP ${r.status}`)
    rec('⭐⭐ 但回执明说它没进注入（这是这条链的核心）',
      r.body?.budget?.inThisRender === false, `inThisRender=${r.body?.budget?.inThisRender}`)
    rec('回执还给了警告文字（不是只给一个 false）',
      typeof r.body?.budget?.warning === 'string' && r.body.budget.warning.includes('没被装进注入'),
      r.body?.budget?.warning?.slice(0, 50))
    rec('这一层不再完整（有${n}条没装进去）', r.body?.budget?.complete === false,
      `dropped=${r.body?.budget?.dropped}`)
  }

  // ── ③ 查这一层的预算现状（界面上要显示"有几条被挤掉了"）──
  {
    const r = await call(B('/budget'))
    rec('查这一层的预算现状 ⇒ 带 已用/预算/挤掉几条',
      r.status === 200 && typeof r.body?.chars === 'number' && typeof r.body?.dropped === 'number',
      `${r.body?.chars}/${r.body?.budget}，挤掉 ${r.body?.dropped} 条`)
    rec('被挤掉时也给警告', r.body?.complete === false && typeof r.body?.warning === 'string',
      r.body?.warning?.slice(0, 40))

    // 问具体某一条：它现在会不会被渲染
    const list = await call(B('/list'))
    const someId = (list.body?.items || [])[0]?.id
    const one = await call(B(`/budget?id=${someId}`))
    rec('问具体某一条 ⇒ 明说它在不在注入里',
      typeof one.body?.inThisRender === 'boolean', `id=${someId} inThisRender=${one.body?.inThisRender}`)
  }

  // ── ④ 按顺序挤：先装优先级高的 topic，不是随机丢 ──
  //
  // ⚠️ 这条是"顶端规则"的判据：`TOPIC_ORDER` 里「红线」排在「毛病」前面。
  //    预算紧的时候，红线必须还在、毛病可以被挤掉 —— 反过来就是"红线被挤掉、毛病留着"，
  //    那这一层等于失效。
  {
    // 换一个干净的 agent，专门验顺序
    const C = `bgo-${tag}`
    const HC = { 'content-type': 'application/json', 'x-mem3-agent': C }
    await call(`${MEMORY}/agent/budget?agent=${C}`, { method: 'POST', headers: ADMIN, body: { chars: 500 } })
    // 先写"毛病"（优先级低），再写"红线"（优先级高）—— 刻意让低优先级那条在库里更早
    //
    // ⚠️ 长度必须真的超预算（2026-11-18 实撞）：第一版只写了 180 字，500 的预算装得下两条
    //    ⇒ "毛病被挤掉"那条断言红，而代码其实没错 —— 是**测试数据没造够**。
    //    这里按 60 遍 ≈ 540 字写，确保红线（约 22 字）装进去、毛病装不下。
    await call(`${MEMORY}/bucket/agent/save`, { method: 'POST', headers: HC, body: { topic: '毛病', content: '毛病这条优先级低。'.repeat(60) } })
    const redline = await call(`http://127.0.0.1:29391/bucket/agent/save`, { method: 'POST', headers: HC, body: { topic: '红线', content: '红线这条必须留下' } })

    const inj = await call(`${MEMORY}/bucket/agent/inject`, { headers: HC })
    const text = String(inj.body?.text || '')
    rec('⭐ 预算紧时红线仍然在注入里（优先级高的先装）', text.includes('红线这条必须留下'),
      `红线在=${text.includes('红线这条必须留下')}`)
    rec('低优先级的「毛病」被挤掉了', !text.includes('毛病这条优先级低'),
      `毛病在=${text.includes('毛病这条优先级低')}`)
  }

  // ── ⑤ 收尾：把预算恢复默认（别给这个假 agent 留个 500 的设置）──
  {
    await call(`${MEMORY}/agent/budget?agent=${A}`, { method: 'POST', headers: ADMIN, body: { reset: true } })
    const b = await call(`${MEMORY}/agent/budget?agent=${A}`, { headers: ADMIN })
    rec('（收尾）预算恢复默认', b.body?.chars === 8000, `chars=${b.body?.chars}`)
  }

  rec('（说明）测试库留在开发数据根里，后端持连接时删不掉', true, A)
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
