// 一屏看全 `/overview`（2026-11-18）。
//
// ⚠️ 为什么要有这条口（原来前端自己拼 5 个接口）：
//    概览页要 `/status`＋`/agents`＋`/bindings`＋办公室`/health`＋记忆库`/health`，
//    5 条请求、5 个失败分支，**而且"哪个断了显示什么"的降级逻辑写在前端** ——
//    那是最难测的一段：只能靠停服务去试。收成一条之后，降级判断在后端，
//    而且这一套能把它压住。
//
// ⚠️ 判据不是"回执有 ok:true"，是这三件：
//    ① 一个分块断了**不影响别的分块**（记忆库挂了不该让整页空白）
//    ② 每个 agent 的绑定/会话数真按 agent 对上（不是全库随便数一个）
//    ③ 提示只说**已确定的事实**，不猜原因（猜错会让人去查错方向）
//
// 跑法：node tools/smoke-overview.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const ADMIN = { 'content-type': 'application/json', 'x-console-internal': TOKEN }

async function call(url, { method = 'GET', headers = ADMIN, body } = {}) {
  const r = await fetch(url, {
    method, headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(20000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

const tag = Date.now().toString(36)
const A = `ovw-a-${tag}`
const B = `ovw-b-${tag}`

try {
  // ── 前置：造两个 agent，一个有绑定、一个没有 ──
  await call(`${CONTROL}/agents`, { method: 'POST', body: { id: A, displayName: '概览测试甲', model: 'm-a' } })
  await call(`${CONTROL}/agents`, { method: 'POST', body: { id: B, displayName: '概览测试乙', model: 'm-b' } })
  // 甲登记两个会话并绑上办公室
  for (const s of [`${A}-s1`, `${A}-s2`]) {
    await call(`${CONTROL}/sessions`, { method: 'POST', body: { agentId: A, sessionId: s, host: '127.0.0.1:1' } })
  }
  const bind = await call(`${CONTROL}/bindings`, { method: 'POST', body: { agentId: A, purpose: 'office', sessionId: `${A}-s1` } })
  rec('（前置）两个 agent ＋ 一个绑定都建好了', bind.body?.ok !== false, `bind=${JSON.stringify(bind.body).slice(0, 80)}`)

  // ── ① 一条请求拿全 ──
  const r = await call(`${CONTROL}/overview`)
  rec('一条请求就拿到 overview', r.status === 200 && r.body?.ok === true, `HTTP ${r.status}`)

  const need = ['status', 'agents', 'backends']
  rec('⭐ 五个接口的内容都在里面（status/agents/backends）',
    need.every((k) => r.body?.[k] != null), need.join(' / '))

  rec('status 里两个服务都在', !!r.body?.status?.services?.office && !!r.body?.status?.services?.memory,
    Object.keys(r.body?.status?.services || {}).join(','))
  rec('backends 两块各自带 ok（不是合成一个总开关）',
    typeof r.body?.backends?.office?.ok === 'boolean' && typeof r.body?.backends?.memory?.ok === 'boolean',
    `office=${r.body?.backends?.office?.ok} memory=${r.body?.backends?.memory?.ok}`)

  // ── ② 每个 agent 的绑定/会话数真按 agent 对上 ──
  {
    const a = (r.body?.agents || []).find((x) => x.id === A)
    const b = (r.body?.agents || []).find((x) => x.id === B)
    rec('甲在列表里', !!a, `id=${A}`)
    rec('乙在列表里', !!b, `id=${B}`)
    rec('⭐ 甲的会话数只数甲自己的（= 2）', a?.sessions === 2, `甲的 sessions=${a?.sessions}`)
    rec('⭐ 乙的会话数是 0（不是把甲的也数进去）', b?.sessions === 0, `乙的 sessions=${b?.sessions}`)
    rec('⭐ 甲有办公室绑定（带 sessionId 与 version）',
      !!a?.officeBinding?.sessionId && typeof a.officeBinding.version === 'number',
      JSON.stringify(a?.officeBinding))
    rec('⭐ 乙没有绑定（是 null 而不是漏字段）', b?.officeBinding === null, JSON.stringify(b?.officeBinding))
    rec('绑定指向的是甲那个会话', String(a?.officeBinding?.sessionId || '').startsWith(A), a?.officeBinding?.sessionId)
  }

  // ── ③ 提示只说事实 ──
  {
    rec('hints 是数组（没有要说的就是空数组，不是缺字段）', Array.isArray(r.body?.hints),
      JSON.stringify(r.body?.hints))
    // ⚠️ 这条压的是"不猜原因"：提示里不该出现推断词
    const guessy = ['可能', '也许', '大概', '应该', '疑似']
    const bad = (r.body?.hints || []).filter((h) => guessy.some((w) => String(h).includes(w)))
    rec('⭐ 提示里没有猜原因的措辞（"可能/也许/大概"）', bad.length === 0, bad.join(' / ') || '干净')

    if (!r.body?.status?.allReady) {
      rec('有服务没就绪时提示说了这件事', (r.body?.hints || []).some((h) => String(h).includes('没就绪')),
        JSON.stringify(r.body?.hints))
    } else {
      rec('（两个都就绪时没有"没就绪"提示）', !(r.body?.hints || []).some((h) => String(h).includes('没就绪')),
        JSON.stringify(r.body?.hints))
    }
  }

  // ── ④ 只读：调它不该改任何东西 ──
  {
    const before = await call(`${CONTROL}/agents`)
    const beforeCount = (before.body?.agents || []).length
    await call(`${CONTROL}/overview`)
    await call(`${CONTROL}/overview`)
    const after = await call(`${CONTROL}/agents`)
    rec('⭐ 反复调不产生副作用（agent 数不变）',
      (after.body?.agents || []).length === beforeCount, `${beforeCount} → ${(after.body?.agents || []).length}`)
  }

  // ── ⑤ 一个后端挂了不影响别的块 ──
  //
  // ⚠️⚠️ 这条改过两次，每次都是"判据在两种答案下读数相同"，值得记下来：
  //   ① 第一版只验"回 200 且分块里有 ok 字段"—— 那时两个后端都活得好好的
  //      （office=true memory=true）⇒ **降级逻辑坏掉时照样绿**。
  //   ② 第二版改成直接 `taskkill /PID <backendPid>`。这次真的降级了，但**留下了孤儿进程**：
  //      壳跟着退出，托管重启壳时撞上并发 startService —— 新一轮看到端口已就绪，
  //      就走了"外部实例认领"那条分支（只记 backendPid、`pid` 留成 null）⇒
  //      壳从此没人管，而 `/stop` 只杀 `s.child`，杀不到它。
  //      后果：下一轮 run-all 头两套（托管层／停止后端口释放）全红。
  //      ⚠️ 这也暴露了托管的真 bug（并发 startService 会把自己的子进程当"外部"认领），
  //        但那是另一件事，测试不该靠踩它来验自己的判据。
  //   ③ 现在这版：只走**官方启停**（`/stop` ＋ `/ensure`），不直接杀 pid。
  //      两个后端一起停 ⇒ 两块都 ok:false，验的是"分块各自降级、页面不崩、agents 还在"；
  //      恢复也走 `/ensure`，结束状态干净（不留孤儿）。
  {
    const beforeAgents = (r.body?.agents || []).length

    const stopRes = await call(`${CONTROL}/stop`, { method: 'POST', body: {} })
    rec('（前置）/stop 成功（官方路径，不直接杀 pid）', stopRes.status === 200, `HTTP ${stopRes.status}`)
    await sleep(1500)

    const down = await call(`${CONTROL}/overview`)
    rec('⭐ 后端都停了 ⇒ overview 仍然 200（不是整条 500）',
      down.status === 200 && down.body?.ok === true, `HTTP ${down.status}`)
    rec('⭐⭐ 两个后端分块都被标成 ok:false（真的降级了，不是"看起来还好"）',
      down.body?.backends?.office?.ok === false && down.body?.backends?.memory?.ok === false,
      `office=${down.body?.backends?.office?.ok} memory=${down.body?.backends?.memory?.ok}`)
    rec('⭐⭐ agent 列表还在（后端全停不该让整页空白）',
      (down.body?.agents || []).length >= beforeAgents,
      `${beforeAgents} → ${(down.body?.agents || []).length}`)
    rec('提示里说了两个后端都不可达（说事实、不猜原因）',
      (down.body?.hints || []).some((h) => String(h).includes('办公室后端不可达'))
      && (down.body?.hints || []).some((h) => String(h).includes('记忆库后端不可达')),
      JSON.stringify(down.body?.hints))
    rec('hints 里仍然没有猜原因的措辞',
      !(down.body?.hints || []).some((h) => ['可能', '也许', '大概', '应该', '疑似'].some((w) => String(h).includes(w))),
      JSON.stringify(down.body?.hints))

    // 恢复：走官方 /ensure
    await fetch(`${CONTROL}/ensure`, { method: 'POST', signal: AbortSignal.timeout(60000) }).catch(() => {})
    await sleep(2500)
    const back = await call(`${CONTROL}/overview`)
    rec('（收尾）拉回来之后两块都恢复 ok:true',
      back.body?.backends?.office?.ok === true && back.body?.backends?.memory?.ok === true,
      `office=${back.body?.backends?.office?.ok} memory=${back.body?.backends?.memory?.ok}`)
    rec('（收尾）拉回来之后不可达提示都清了',
      !(back.body?.hints || []).some((h) => String(h).includes('后端不可达')),
      JSON.stringify(back.body?.hints))
    // ⚠️ 收尾还要确认"壳的句柄没丢"：pid 为 null 就是孤儿的前兆（详见上面第 ② 条）
    rec('（收尾）两块的壳 pid 都在（没变成孤儿）',
      typeof back.body?.status?.services?.office?.pid === 'number'
      && typeof back.body?.status?.services?.memory?.pid === 'number',
      `office.pid=${back.body?.status?.services?.office?.pid} memory.pid=${back.body?.status?.services?.memory?.pid}`)
  }

  rec('（说明）测试 agent 留在开发数据根里（生产库不受影响）', true, `${A} / ${B}`)
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
