// 每 agent 的注入预算（2026-11-18）。用户定：「预算跟现在的 8000 统一，能自定义」。
//
// ⚠️ 这一套要压两件事，**分开压**：
//   ① 纯函数层：`selectInjections` 传不同 budget ⇒ **真能装进不同条数**。
//      这是判据的本质 —— 预算不决定装多少条，那它就只是个显示用的数字。
//      ⚠️ 不能只验"接口回显了 12000"：回显是 echo，跟"装进去几行"是两回事。
//   ② 接口层：`/inject` 的 budget **是按 agent 取的**，不是全局一个值；
//      且"显式传 budget"能一次性覆盖（测试/试算要靠它，但不能改库）。
//
// ⚠️ 为什么必须造数据：开发库里没有 pinned/always 条目时
//    `chars=0`，不同预算下**什么都是 0** —— 那种情况下差值验不出来（我第一版就是这么白跑的）。
//
// 跑法：node tools/smoke-budget.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { readFileSync } from 'node:fs'
import { spawn } from 'node:child_process'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

/** 统一 MCP 客户端：真起一个 stdio 进程走完握手（跟 real-host-e2e 同一套写法） */
function mcpClient() {
  const child = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
    env: {
      ...process.env,
      CONSOLE_PORT: '29395', OFFICE_PORT: '27887', MEM3_PORT: '29391',
      CONSOLE_AGENT_ID: 'fish', CONSOLE_LOG_STDOUT: '0',
    },
    stdio: ['pipe', 'pipe', 'inherit'],
    windowsHide: true,
  })
  let buf = ''
  const pending = new Map()
  let nextId = 1
  child.stdout.on('data', (b) => {
    buf += b.toString('utf8')
    const lines = buf.split('\n'); buf = lines.pop() || ''
    for (const line of lines) {
      if (!line.trim()) continue
      let m; try { m = JSON.parse(line) } catch { continue }
      if (m.id !== undefined && pending.has(m.id)) {
        const { res, rej } = pending.get(m.id); pending.delete(m.id)
        m.error ? rej(new Error(m.error.message)) : res(m.result)
      }
    }
  })
  const rpc = (method, params) => new Promise((res, rej) => {
    const id = nextId++
    pending.set(id, { res, rej })
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时 ' + method)) } }, 30000)
  })
  return {
    async init() {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'budget', version: '0' } })
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
    },
    async call(name, args = {}) {
      const r = await rpc('tools/call', { name, arguments: args })
      const t = (r.content && r.content[0] && r.content[0].text) || ''
      let d; try { d = JSON.parse(t) } catch { d = t }
      return { isError: r.isError === true, data: d }
    },
    close() { child.stdin.end(); setTimeout(() => child.kill(), 300) },
  }
}

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const H = { 'content-type': 'application/json', 'x-console-internal': TOKEN }
const getJson = async (url, headers = H) => {
  const r = await fetch(url, { headers, signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}
const postJson = async (url, body) => {
  const r = await fetch(url, { method: 'POST', headers: H, body: JSON.stringify(body), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}

// ── ① 纯函数层：预算真的决定装几条 ──
const { selectInjections, DEFAULT_INJECT_CHARS } = await import(
  pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'lib', 'protocol', 'inject.mjs')).href
)

/**
 * 造 n 条竞争档候选（每条摘要约 100 字 ⇒ 一条约 110 字符）
 *
 * ⚠️⚠️ 类目必须**分散**（2026-11-18 实撞）：`selectInjections` 有 `perCategoryCap`
 *    （默认每类最多 4 条）。我第一版把 200 条全塞进同一个类目 ⇒ 不管预算多大
 *    都只装 4 条 ⇒ "预算不决定装几条"看着红，其实是**测试数据把闸门焊死了**。
 *    ⇒ 按 i%50 分类目：50 个类目 × 4 条 = 能装 200 条，预算才是唯一变量。
 */
function fakeCompeting(n) {
  const rows = []
  for (let i = 0; i < n; i++) {
    rows.push({
      id: 1000 + i,
      title: `候选条目 ${i}`,
      summary: '这一条是拿来量预算的测试摘要，'.repeat(6),   // ≈ 96 字
      category: `预算验收-${i % 50}`,
      // ⚠️⚠️ 三档的分法（`inject.mjs` 第 90–93 行）：
      //    pinned=1 或 injectKind='always' ⇒ **永久档**（不截断、也不计入剩余额度）
      //    injectKind='none'              ⇒ **排除**，只靠检索
      //    其余（实际用 'index'）          ⇒ **竞争档**，才受预算约束
      //    我第一版填了 'none' ⇒ 全部被排除 ⇒ 装进去 0 条，
      //    于是"预算不决定装几条"这条断言**看着红、其实是我数据造错了**。
      pinned: 0,
      injectKind: 'index',
      importance: 5,          // 让它们都足够高分，能被优先挑中
      agentKey: '',
      stability: 10,
      lastReview: Date.now(),
      readCount: 5,
    })
  }
  return rows
}

try {
  // ── 0. 默认值仍然是 8000（不要因为这次改动把默认值变了）──
  rec('默认注入预算仍是 8000', DEFAULT_INJECT_CHARS === 8000, `DEFAULT_INJECT_CHARS=${DEFAULT_INJECT_CHARS}`)

  // ── 1. 小预算 vs 大预算：装进去的条数必须不同 ──
  {
    const rows = fakeCompeting(200)
    const small = selectInjections(rows, { workspaceKey: '', agentKey: '' }, { budgetChars: 2000 })
    const large = selectInjections(rows, { workspaceKey: '', agentKey: '' }, { budgetChars: 12000 })
    const nSmall = small.chose.filter((c) => c.tier === 'competing').length
    const nLarge = large.chose.filter((c) => c.tier === 'competing').length

    rec('预算 12000 比 2000 装进更多条（预算真的在起作用）', nLarge > nSmall,
      `2000→${nSmall} 条／12000→${nLarge} 条`)
    rec('装的字符数也没超出各自预算', small.chars <= 2000 + 200 && large.chars <= 12000 + 200,
      `2000 档实占 ${small.chars}；12000 档实占 ${large.chars}`)
    // ⚠️ 这条防的是"两个预算都装了全部 200 条"那种假通过
    rec('小预算确实被卡住了（不是全装）', nSmall < 200, `装 ${nSmall}/200 条`)
  }

  // ── 2. 预算越大装得越多（单调性，别是巧合）──
  {
    const rows = fakeCompeting(200)
    const counts = [2000, 4000, 8000, 12000].map((b) =>
      selectInjections(rows, { workspaceKey: '', agentKey: '' }, { budgetChars: b })
        .chose.filter((c) => c.tier === 'competing').length)
    const mono = counts.every((c, i) => i === 0 || c >= counts[i - 1])
    rec('预算递增 ⇒ 装填条数不减少（单调）', mono, `2000/4000/8000/12000 → ${counts.join('/')}`)
    rec('8000 与 12000 的装填确实不同（差值不是 0）', counts[2] !== counts[3],
      `8000→${counts[2]}，12000→${counts[3]}`)
  }

  // ── 3. 接口层：预算按 agent 取，不是全局一个值 ──
  const A = 'fish'
  const B = `budget-${Date.now().toString(36)}`
  let savedA = null
  let savedASource = null
  {
    const before = await getJson(`${MEMORY}/agent/budget?agent=${A}`)
    savedA = before.body?.chars ?? null
    savedASource = before.body?.source ?? null
    rec('读得到 fish 的当前预算', before.status === 200 && typeof before.body?.chars === 'number',
      `chars=${before.body?.chars} source=${before.body?.source}`)

    // 给 A 设一个明显不同的值
    const set = await postJson(`${MEMORY}/agent/budget?agent=${A}`, { chars: 12000 })
    rec('能把 fish 设成 12000', set.status === 200 && set.body?.chars === 12000, `chars=${set.body?.chars}`)

    // ⭐ 关键：另一个人**不该**跟着变
    const other = await getJson(`${MEMORY}/agent/budget?agent=${B}`)
    rec('另一个人不会跟着变（预算确实是每人一份）', other.body?.chars === 8000, `${B}=${other.body?.chars}`)

    // 注入时拿到的分母也各自不同
    const injA = await getJson(`${MEMORY}/inject?agent=${A}&since=`)
    const injB = await getJson(`${MEMORY}/inject?agent=${B}&since=`)
    rec('注入时 A 用的是 12000', injA.body?.budget === 12000, `A budget=${injA.body?.budget}`)
    rec('注入时 B 用的是 8000', injB.body?.budget === 8000, `B budget=${injB.body?.budget}`)
    rec('注入回执说清了预算从哪来', injA.body?.budgetInfo?.source === 'custom' && injB.body?.budgetInfo?.source === 'default',
      `A source=${injA.body?.budgetInfo?.source} B source=${injB.body?.budgetInfo?.source}`)
  }

  // ── 4. 显式传 budget 能一次性覆盖，而且**不该改库** ──
  {
    const inj = await getJson(`${MEMORY}/inject?agent=${A}&since=&budget=3000`)
    rec('显式 budget 能覆盖一次', inj.body?.budget === 3000, `budget=${inj.body?.budget}`)
    rec('显式覆盖时回执说 source=request', inj.body?.budgetInfo?.source === 'request',
      `source=${inj.body?.budgetInfo?.source}`)

    const after = await getJson(`${MEMORY}/agent/budget?agent=${A}`)
    rec('显式覆盖没有改掉库里的预算（一次性，不落盘）', after.body?.chars === 12000,
      `库里仍是 ${after.body?.chars}`)
  }

  // ── 5. 边界：太小／太大／垃圾都要拒，且说清范围 ──
  {
    const tooSmall = await postJson(`${MEMORY}/agent/budget?agent=${A}`, { chars: 100 })
    rec('太小 ⇒ 400 且说清下限', tooSmall.status === 400 && tooSmall.body?.range?.min === 500,
      `HTTP ${tooSmall.status} min=${tooSmall.body?.range?.min}`)

    const tooBig = await postJson(`${MEMORY}/agent/budget?agent=${A}`, { chars: 999999 })
    rec('太大 ⇒ 400 且说清上限', tooBig.status === 400 && tooBig.body?.range?.max === 200000,
      `HTTP ${tooBig.status} max=${tooBig.body?.range?.max}`)

    const junk = await postJson(`${MEMORY}/agent/budget?agent=${A}`, { chars: 'abc' })
    rec('垃圾值 ⇒ 400（不是悄悄当 0）', junk.status === 400, `HTTP ${junk.status}`)

    const after = await getJson(`${MEMORY}/agent/budget?agent=${A}`)
    rec('被拒那几次没有改动库', after.body?.chars === 12000, `仍是 ${after.body?.chars}`)
  }

  // ── 6. 重置回默认 ──
  {
    const r = await postJson(`${MEMORY}/agent/budget?agent=${A}`, { reset: true })
    rec('能恢复默认 8000', r.status === 200 && r.body?.chars === 8000, `chars=${r.body?.chars}`)
    rec('恢复后 source 回到 default', r.body?.source === 'default', `source=${r.body?.source}`)
  }

  // ── 7. 身份：不能不带身份就改别人的预算 ──
  {
    // 不带 x-mem3-agent、不带 ?agent= ⇒ 拒（不能默默落到默认 agent）
    const noId = await fetch(`${MEMORY}/agent/budget`, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ chars: 9000 }), signal: AbortSignal.timeout(10000),
    })
    const nb = await noId.json().catch(() => null)
    rec('不带身份 ⇒ 拒（不许默默改默认 agent 的预算）', noId.status === 400 && nb?.code === 'no-identity',
      `HTTP ${noId.status} code=${nb?.code}`)

    // 带 ?agent= 但没凭条 ⇒ 拒
    const noTok = await fetch(`${MEMORY}/agent/budget?agent=fish`, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ chars: 9000 }), signal: AbortSignal.timeout(10000),
    })
    const nt = await noTok.json().catch(() => null)
    rec('用 ?agent= 管别人的预算要凭条', noTok.status === 403 && nt?.code === 'internal-token-required',
      `HTTP ${noTok.status} code=${nt?.code}`)
  }

  // ── 8. agent 自己能用（走统一 MCP，不是直接打 HTTP）──
  //
  // ⚠️ 这一条压的是"预算**接进了 agent 的入口**"：前面 1–7 全是直接打 HTTP，
  //    那样验的是后端有这个能力，验不到 agent 手上有没有这个工具
  //    （`memory_budget` 不存在的时候，前面全过，agent 照样改不了自己的预算）。
  {
    const mcp = await mcpClient()
    await mcp.init()

    // 读：不带参数就是读自己的
    const read = await mcp.call('memory_budget', {})
    rec('经 MCP 能读自己的预算', read.data?.ok === true && typeof read.data?.chars === 'number',
      `chars=${read.data?.chars} source=${read.data?.source}`)

    // 改：设成 9000
    const set = await mcp.call('memory_budget', { newChars: 9000 })
    rec('经 MCP 能改自己的预算', set.data?.ok === true && set.data?.chars === 9000,
      `chars=${set.data?.chars}`)

    // 复核（经 HTTP 读，证明真落盘了，不是只回显）
    const after = await getJson(`${MEMORY}/agent/budget?agent=${A}`)
    rec('经 MCP 改的预算真落盘了', after.body?.chars === 9000, `库里 ${after.body?.chars}`)

    // 越界要走正常失败回执（带范围），不是抛成"工具坏了"
    const bad = await mcp.call('memory_budget', { newChars: 100 })
    rec('经 MCP 越界时回正常失败并带范围', bad.data?.ok === false && bad.data?.range?.min === 500,
      `ok=${bad.data?.ok} min=${bad.data?.range?.min}`)

    // 恢复默认
    const reset = await mcp.call('memory_budget', { reset: true })
    rec('经 MCP 能恢复默认', reset.data?.ok === true && reset.data?.chars === 8000,
      `chars=${reset.data?.chars}`)

    mcp.close()
  }

  // ── 9. 收尾：把 A 的预算还原成开工前的**状态**（不只是数字）──
  //
  // ⚠️ 只记数字是不够的（2026-11-18 实撞）：开工前它是 `source=default`（8000，没设过），
  //    我却按"数字 12000"还原 ⇒ 给一个本来没设过预算的人**写了一条 12000 的自定义设置**，
  //    测试把自己的痕迹留在了库里。判据是**source**：default 就该 delete，custom 才该写值。
  if (savedASource === 'custom' && savedA != null) {
    await postJson(`${MEMORY}/agent/budget?agent=${A}`, { chars: savedA })
    const back = await getJson(`${MEMORY}/agent/budget?agent=${A}`)
    rec('（收尾）把 fish 还原成开工前的自定义值',
      back.body?.chars === savedA && back.body?.source === 'custom',
      `回到 ${savedA}（source=${back.body?.source}）`)
  } else {
    await postJson(`${MEMORY}/agent/budget?agent=${A}`, { reset: true })
    const back = await getJson(`${MEMORY}/agent/budget?agent=${A}`)
    rec('（收尾）fish 开工前没有自定义预算 ⇒ 清掉测试留下的设置',
      back.body?.chars === 8000 && back.body?.source === 'default',
      `chars=${back.body?.chars} source=${back.body?.source}`)
  }
} catch (e) {
  rec('执行中断', false, String(e?.message || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
