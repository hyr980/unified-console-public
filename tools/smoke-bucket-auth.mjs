// 永久层的**读写权限**与**注入读的是谁**（2026-11-18）。
//
// ⚠️ 这一套压两个真事故，都不是"设计上的讲究"，是我实测撞出来的：
//   ① **越权写**：用 `fish` 的身份 `POST /bucket/agent/save?agentId=codex` ⇒ 原来回 ok:true
//      真的写进了 codex 的永久层。永久层里放的是红线和人设 —— 谁都能改别人的人设，
//      那"别人的得问她们自己"这句话在后端根本不存在。
//   ② **注入读错人**：`/inject` 的 `extraSections` 两处 `renderInject` **都没传 agentId**
//      ⇒ 不管谁在注入，读到的都是默认 agent 那份空人设卡。agent 分库做了三周，
//      注入这条路一直没接上，而且不报错（空文本是合法结果）。
//
// ⚠️ 判据不能只看"接口回了 403"：
//    - ①要验**磁盘上真没写进去**（回执拒了但副作用落地，是这类 bug 的常见形态）；
//    - ②要验**两个人读到的内容不同**（都读到空也会"看起来对"，但那是另一个 bug）。
//
// 跑法：node tools/smoke-bucket-auth.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const DATA_ROOT = st.dataRoot
const TOKEN = readFileSync(join(DATA_ROOT, 'control', 'internal.token'), 'utf8').trim()
const ADMIN = { 'content-type': 'application/json', 'x-console-internal': TOKEN }
const asAgent = (id) => ({ 'content-type': 'application/json', 'x-mem3-agent': id })

async function call(url, { method = 'GET', headers = ADMIN, body } = {}) {
  const r = await fetch(url, {
    method, headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(30000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

const tag = Date.now().toString(36)
const A = `bkt-a-${tag}`
const B = `bkt-b-${tag}`
const MARK = `隔离标记-${tag}`

try {
  // ── 0. 前置：两个人的永久层都先建出来（用管理端那条路，带凭条）──
  {
    const a = await call(`${MEMORY}/account/open?agent=${A}`, { method: 'POST', body: {} })
    const b = await call(`${MEMORY}/account/open?agent=${B}`, { method: 'POST', body: {} })
    rec('前置：两个人的永久层都建好了', a.body?.ok === true && b.body?.ok === true,
      `A=${a.body?.agentId} B=${b.body?.agentId}`)
  }

  // ── 1. 越权写必须拒，且磁盘上真没写 ──
  {
    // ① 带 A 的身份，点名写 B
    const r = await call(`${MEMORY}/bucket/agent/save?agentId=${B}`, {
      method: 'POST', headers: asAgent(A),
      body: { topic: '红线', content: `${MARK}（不该写进 B）` },
    })
    rec('⭐ 用 A 的身份点名写 B ⇒ 403（不再是 ok:true）',
      r.status === 403 && r.body?.code === 'internal-token-required',
      `HTTP ${r.status} code=${r.body?.code}`)

    // ② 判据落在磁盘：B 的库里一条都不许有
    const bFind = await call(`${MEMORY}/bucket/agent/find?agentId=${B}&q=${encodeURIComponent(MARK)}`, { headers: ADMIN })
    rec('⭐ 被拒那次磁盘上真没写进 B（不只是回执拒了）',
      (bFind.body?.count ?? -1) === 0, `B 里命中 ${bFind.body?.count} 条`)

    // ③ 用 body 里的 agentId 冒充也不行（原来 body.agentId 优先级更高）
    const r2 = await call(`${MEMORY}/bucket/agent/save`, {
      method: 'POST', headers: asAgent(A),
      body: { agentId: B, topic: '红线', content: `${MARK}（body 冒充）` },
    })
    rec('用 body 里的 agentId 冒充别人 ⇒ 写到的是自己（不是别人）',
      r2.status === 200 && r2.body?.agentId === A, `实际写给了 ${r2.body?.agentId}`)
    const bFind2 = await call(`${MEMORY}/bucket/agent/find?agentId=${B}&q=${encodeURIComponent(MARK)}`, { headers: ADMIN })
    rec('那次 body 冒充也没写进 B', (bFind2.body?.count ?? -1) === 0, `B 里命中 ${bFind2.body?.count} 条`)
  }

  // ── 2. 匿名读也不行（永久层里是红线，不该有匿名读）──
  {
    const r = await call(`${MEMORY}/bucket/agent/list`, { headers: { 'content-type': 'application/json' } })
    rec('不带身份读永久层 ⇒ 400 no-identity', r.status === 400 && r.body?.code === 'no-identity',
      `HTTP ${r.status} code=${r.body?.code}`)
  }

  // ── 3. 带凭条点别人 ⇒ 允许（界面/管理端要能看）──
  {
    const r = await call(`${MEMORY}/bucket/agent/stats?agentId=${B}`, { headers: ADMIN })
    rec('带内部凭条能读别人的永久层统计（界面用这条路）', r.status === 200 && r.body?.ok === true,
      `HTTP ${r.status}`)
  }

  // ── 4. 注入读的是**谁**：两个人读到的必须不同 ──
  //
  // ⚠️ 这是第二个事故的判据。只验"注入里有内容"不够 —— 都读到同一个人也会"有内容"。
  {
    // 给 A 写一条独特的，B 不写
    const w = await call(`${MEMORY}/bucket/agent/save`, {
      method: 'POST', headers: asAgent(A), body: { topic: '红线', content: `${MARK}-只属于A` },
    })
    rec('（前置）给 A 写了一条独有的', w.status === 200 && w.body?.ok === true, `id=${w.body?.id}`)

    const injA = await call(`${MEMORY}/inject?ws=D:/smoke-bucket&since=`, { headers: asAgent(A) })
    const injB = await call(`${MEMORY}/inject?ws=D:/smoke-bucket&since=`, { headers: asAgent(B) })

    rec('⭐ 注入回执明说读的是谁的永久层', injA.body?.budgetInfo?.agentId === A,
      `A 那次 agentId=${injA.body?.budgetInfo?.agentId}`)
    rec('⭐ A 的注入里有自己那条', String(injA.body?.text || '').includes(`${MARK}-只属于A`),
      `永久层 ${injA.body?.permanentChars} 字符`)
    rec('⭐ B 的注入里**没有** A 那条（不串库）', !String(injB.body?.text || '').includes(`${MARK}-只属于A`),
      `永久层 ${injB.body?.permanentChars} 字符`)
    rec('两个人读到的永久层字符数不同（确实读的不是同一份）',
      Number(injA.body?.permanentChars) !== Number(injB.body?.permanentChars),
      `A=${injA.body?.permanentChars} B=${injB.body?.permanentChars}`)

    // 预算的主人跟人设卡的主人必须是同一个（一套接口里不能有两个"我"）
    rec('预算的主人 === 人设卡的主人', injA.body?.budgetInfo?.agentId === A,
      `budgetInfo.agentId=${injA.body?.budgetInfo?.agentId}`)
  }

  // ── 5. 收尾说明 ──
  {
    rec('（说明）测试留下的两个永久层库不删：后端持连接时 Windows 上删不掉',
      true, `${A} / ${B}`)
  }
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
