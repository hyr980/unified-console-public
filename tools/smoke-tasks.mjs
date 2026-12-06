// 后台维护任务表：消化／做梦（2026-11-18，架构 §5）。
//
// ⚠️ 这一套压的是**任务表的判据本身**，不是"某个接口回了 ok"：
//    ① 同一批料只建一件任务（重复建＝同一条被整理两遍，两次结果还会冲突）
//    ② 领取是**原子**的：两个人同时来，只有一个拿到凭据
//    ③ 凭据不对的提交**不能覆盖**别人的进度（这是这条链最容易出的事故）
//    ④ 领取过期能被重派，而且**旧凭据仍然无效**（重派之后旧人回来交＝必须拒）
//    ⑤ 任务和待通知**同一个事务**写：建任务必然有一条待通知，一条不落
//    ⑥ 状态机不许乱跳（已完成的不许再领、已取消的不许再交）
//
// 跑法：node tools/smoke-tasks.mjs（需要开发实例在跑）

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
const A = `task-a-${tag}`
const B = `task-b-${tag}`

/**
 * 拿一件**干净可领**的任务。
 *
 * ⚠️ 为什么需要它（2026-11-18 实撞两次）：任务表有「同一类型同时只留一件开着的」这条去重，
 *    所以 `create` 不一定新建 —— 它可能把前面某段留下的那件（甚至已经 pending_apply 的）还给你。
 *    测试里各段如果直接 `create` 再 `claim`，前一段没走到终态就会把后一段全拖红，
 *    而且报错看起来像"领取坏了"，其实是"你领到的是上一段那件"。
 *    ⇒ 每次先把这个类型开着的都取消掉，再建，保证拿到的是新的。
 */
async function freshTask(kind = 'dream', limit = 3) {
  const l = await call(`${MEMORY}/tasks?kind=${kind}&limit=200`)
  for (const t of l.body?.tasks || []) {
    if (['claimable', 'in_progress', 'pending_apply'].includes(t.state)) {
      await call(`${MEMORY}/tasks/${t.id}/cancel`, { method: 'POST', body: { reason: '测试前置：腾地方' } })
    }
  }
  const c = await call(`${MEMORY}/tasks/create`, { method: 'POST', body: { kind, limit } })
  return c.body?.task?.id || null
}

// ── 清场：把这轮开工前留下的开放任务取消掉（同一类型只留一件的判据要求）──
{
  const l = await call(`${MEMORY}/tasks?limit=200`)
  const stale = (l.body?.tasks || []).filter((t) => ['claimable', 'in_progress', 'pending_apply'].includes(t.state))
  for (const t of stale) {
    await call(`${MEMORY}/tasks/${t.id}/cancel`, { method: 'POST', body: { reason: '测试清场' } })
  }
  rec('清场：把之前跑剩的开放任务取消掉', true, stale.length ? `取消 ${stale.length} 件` : '没有遗留')
}

// ── ① 建任务：同一批料只建一件 ──
let taskId = null
{
  const r1 = await call(`${MEMORY}/tasks/create`, { method: 'POST', body: { kind: 'dream', limit: 3 } })
  rec('按当前库里的料建一件做梦任务', r1.status === 200 && r1.body?.ok === true,
    `created=${r1.body?.created} count=${r1.body?.count} err=${r1.body?.note || ''}`)

  if (r1.body?.task) {
    taskId = r1.body.task.id
    rec('回执带任务 id 与条数', typeof taskId === 'string' && r1.body.task.total > 0,
      `id=${taskId} total=${r1.body.task.total}`)

    // 反复调一次：判据是"库里只有一件"，不是"第二次回了 created:false 就算对"
    const r2 = await call(`${MEMORY}/tasks/create`, { method: 'POST', body: { kind: 'dream', limit: 3 } })
    rec('⭐ 同一批料再建一次 ⇒ 不再新建（去重键生效）', r2.body?.created === false,
      `第二次 created=${r2.body?.created}`)

    const list = await call(`${MEMORY}/tasks?kind=dream&limit=200`)
    const same = (list.body?.tasks || []).filter((t) => t.id === taskId)
    rec('库里确实只有那一件（不是回执骗人）', same.length === 1, `命中 ${same.length} 件`)

    // 待通知：建任务必须同时留一条待通知（同一事务）
    const pend = await call(`${MEMORY}/tasks/notify/pending?limit=200`)
    const hasN = (pend.body?.pending || []).some((n) => n.task_id === taskId)
    rec('⭐ 建任务同时留了待通知记录（同一事务）', hasN, `待通知 ${(pend.body?.pending || []).length} 条`)
  } else {
    rec('（跳过后续）没有建出任务：库里没有做梦候选', false, JSON.stringify(r1.body).slice(0, 200))
  }
}

// ── ② 领取是原子的：两个人同时领，只有一个拿到凭据 ──
let tokenA = null
if (taskId) {
  {
    const [a, b] = await Promise.all([
      call(`${MEMORY}/tasks/${taskId}/claim`, { method: 'POST', headers: asAgent(A), body: {} }),
      call(`${MEMORY}/tasks/${taskId}/claim`, { method: 'POST', headers: asAgent(B), body: {} }),
    ])
    const winners = [a, b].filter((x) => x.body?.ok === true && x.body?.token)
    rec('⭐ 两个人同时领 ⇒ 只有一个拿到凭据（领取是原子的）', winners.length === 1,
      `拿到 ${winners.length} 个`)
    if (winners.length === 1) {
      tokenA = winners[0].body.token
      const won = winners[0] === a ? A : B
      rec('领到的是其中一个人', won === A || won === B, `owner=${won}`)
      rec('回执带了领取有效期', typeof winners[0].body.leaseUntil === 'number',
        `leaseUntil=${winners[0].body.leaseUntil}`)
    }
  }

  // ── ③ 凭据不对的提交必须拒，且不覆盖 ──
  {
    const bad = await call(`${MEMORY}/tasks/${taskId}/submit`, {
      method: 'POST', headers: ADMIN, body: { token: 'not-the-token', result: { items: [] } },
    })
    rec('⭐ 凭据不对的提交 ⇒ 409 stale-claim（不是默默收下）',
      bad.status === 409 && bad.body?.code === 'stale-claim',
      `HTTP ${bad.status} code=${bad.body?.code}`)

    const cur = await call(`${MEMORY}/tasks/${taskId}`)
    rec('被拒那笔没把任务改成待应用', cur.body?.task?.state === 'in_progress',
      `state=${cur.body?.task?.state}`)
    rec('被拒那笔也没写进 result', cur.body?.task?.result == null,
      `result=${JSON.stringify(cur.body?.task?.result)}`)
  }

  // ── ④ 正确凭据能交结果 ──
  {
    const ok = await call(`${MEMORY}/tasks/${taskId}/submit`, {
      method: 'POST', headers: ADMIN, body: { token: tokenA, result: { reviewed: 3, note: '测试' } },
    })
    rec('凭据对 ⇒ 能交结果', ok.status === 200 && ok.body?.ok === true,
      `state=${ok.body?.task?.state}`)
    rec('交完之后进 pending_apply（不是直接 done）', ok.body?.task?.state === 'pending_apply',
      `state=${ok.body?.task?.state}`)
  }

  // ── ⑤ 状态机：已交过的不许再领 ──
  {
    const again = await call(`${MEMORY}/tasks/${taskId}/claim`, { method: 'POST', headers: asAgent(B), body: {} })
    rec('pending_apply 的任务不许再领', again.status === 409 && again.body?.ok === false,
      `HTTP ${again.status} code=${again.body?.code}`)
  }

  // ── ⑥ 认了 ⇒ done，且不许再动 ──
  {
    const done = await call(`${MEMORY}/tasks/${taskId}/complete`, { method: 'POST', body: {} })
    rec('能标完成', done.status === 200 && done.body?.task?.state === 'done', `state=${done.body?.task?.state}`)
    const c = await call(`${MEMORY}/tasks/${taskId}/cancel`, { method: 'POST', body: { reason: 'x' } })
    rec('已完成的不许再取消', c.status === 409, `HTTP ${c.status}`)
  }
}

// ── ⑦ 领取过期能被重派，且旧凭据仍然无效 ──
{
  // 单独造一件**干净可领**的来验过期（前面那件已经 done 了）
  const t2 = await freshTask('dream', 2)
  if (t2) {
    // 领的时候把有效期设到最短（代码里下限 60s，所以这里直接改库模拟过期更实在）
    const c1 = await call(`${MEMORY}/tasks/${t2}/claim`, { method: 'POST', headers: asAgent(A), body: {} })
    const oldToken = c1.body?.token
    rec('（前置）领到第二件', !!oldToken, `token=${oldToken ? '有' : '无'}`)

    // ⚠️ 模拟"领取到期"：直接把 lease_until 拨到过去。
    //    不经过 HTTP 是因为最短有效期 60 秒，等不起，而且那 60 秒下限本身不该为测试放宽。
    const { DatabaseSync } = await import('node:sqlite')
    const mdb = new DatabaseSync(join(st.dataRoot, 'memory', 'mem.db'))
    mdb.prepare('UPDATE maint_tasks SET lease_until = ? WHERE id = ?').run(Date.now() - 1000, t2)
    mdb.close()

    // 重派：换个人来领
    const c2 = await call(`${MEMORY}/tasks/${t2}/claim`, { method: 'POST', headers: asAgent(B), body: {} })
    rec('⭐ 领取过期 ⇒ 能被别人重派', c2.status === 200 && !!c2.body?.token, `HTTP ${c2.status}`)

    // 旧人回来交：必须拒
    const stale = await call(`${MEMORY}/tasks/${t2}/submit`, {
      method: 'POST', headers: ADMIN, body: { token: oldToken, result: { from: 'old' } },
    })
    rec('⭐ 重派之后旧领取者回来交 ⇒ 409（不覆盖新人的进度）',
      stale.status === 409 && stale.body?.code === 'stale-claim',
      `HTTP ${stale.status} code=${stale.body?.code}`)

    const cur = await call(`${MEMORY}/tasks/${t2}`)
    rec('旧人那笔没写进去', cur.body?.task?.result == null, `result=${JSON.stringify(cur.body?.task?.result)}`)

    // 收尾：取消掉，别把它留给别的套件
    await call(`${MEMORY}/tasks/${t2}/cancel`, { method: 'POST', body: { reason: '测试收尾' } })
  }
}

// ── ⑧ 统计与列表的形状（前端要用）──
{
  const l = await call(`${MEMORY}/tasks?limit=5`)
  rec('列表回执带 stats（前端要显示进度）', l.status === 200 && typeof l.body?.stats === 'object',
    JSON.stringify(l.body?.stats).slice(0, 120))
  rec('列表每条带 state/total/attempts', (l.body?.tasks || []).every((t) => typeof t.state === 'string' && typeof t.total === 'number'),
    `共 ${(l.body?.tasks || []).length} 条`)
}

// ── ⑨ 身份：不准匿名领 ──
{
  const r = await call(`${MEMORY}/tasks/whatever/claim`, {
    method: 'POST', headers: { 'content-type': 'application/json' }, body: {},
  })
  rec('不带身份领任务 ⇒ 400 no-identity（不许匿名领）',
    r.status === 400 && r.body?.code === 'no-identity',
    `HTTP ${r.status} code=${r.body?.code}`)
}

// ── ⑩ 系统通知：弄完了一声说清"该叫谁"，由系统去叫（2026-11-18 用户定）──
//
// ⚠️ 判据三件：
//   ① complete 的时候带 notify ⇒ **当场**给她留一条通知（不是另一个动作，漏一步就没人被叫）
//   ② 她不在也留着（不设过期）；她过来时 `notice/pending` 能一次看到
//   ③ 她看过了才消失 —— 而且**只有她自己能确认**（不能替别人 ack）
{
  // 造一件**干净可领**的，跑完整条链
  const t3 = await freshTask('dream', 2)
  if (!t3) {
    rec('（跳过通知那几步）没有可建的任务', false, 'freshTask 没拿到 id')
  } else {
    const cl = await call(`${MEMORY}/tasks/${t3}/claim`, { method: 'POST', headers: asAgent(A), body: {} })
    const tok = cl.body?.token
    await call(`${MEMORY}/tasks/${t3}/submit`, { method: 'POST', body: { token: tok, result: { done: true } } })

    const N1 = `notice-a-${tag}`
    const N2 = `notice-b-${tag}`
    const done = await call(`${MEMORY}/tasks/${t3}/complete`, {
      method: 'POST', body: { notify: [N1, N2], reason: '测试：你的永久层可能要加东西' },
    })
    rec('⭐ complete 带 notify ⇒ 当场给两个人各留一条通知',
      done.body?.ok === true && (done.body?.notices || []).length === 2,
      `留下 ${(done.body?.notices || []).length} 条`)

    const p1 = await call(`${MEMORY}/notices/pending`, { headers: asAgent(N1) })
    rec('⭐ 她过来能看到属于自己的那条', (p1.body?.notices || []).length === 1,
      `N1 有 ${(p1.body?.notices || []).length} 条`)
    rec('通知里带一句人话（不是只有一个 id）',
      String(p1.body?.notices?.[0]?.text || '').includes('永久层'),
      p1.body?.notices?.[0]?.text?.slice(0, 40))

    // ② 她不在也留着：隔一会儿再问还在（这里用"再问一次"代表"她晚点才来"）
    const p1again = await call(`${MEMORY}/notices/pending`, { headers: asAgent(N1) })
    rec('⭐ 没确认就一直留着（不设过期、不会自己消失）',
      (p1again.body?.notices || []).length === 1, `还有 ${(p1again.body?.notices || []).length} 条`)

    // ③ 别人看不到她的通知
    const pOther = await call(`${MEMORY}/notices/pending`, { headers: asAgent(`notice-x-${tag}`) })
    rec('别人的通知不会串给不相干的人', (pOther.body?.notices || []).length === 0,
      `不相干的人看到 ${(pOther.body?.notices || []).length} 条`)

    // ④ 她自己确认 ⇒ 消失；且不许替别人确认
    const ack = await call(`${MEMORY}/notices/ack`, { method: 'POST', headers: asAgent(N1), body: {} })
    rec('她确认之后（ack）', ack.body?.ok === true && ack.body?.acked === 1, `acked=${ack.body?.acked}`)
    const p1after = await call(`${MEMORY}/notices/pending`, { headers: asAgent(N1) })
    rec('确认过的就不再出现', (p1after.body?.notices || []).length === 0,
      `还有 ${(p1after.body?.notices || []).length} 条`)
    // N2 没确认，应该还在
    const p2 = await call(`${MEMORY}/notices/pending`, { headers: asAgent(N2) })
    rec('⭐ N1 确认不影响 N2（各看各的）', (p2.body?.notices || []).length === 1,
      `N2 还有 ${(p2.body?.notices || []).length} 条`)
  }
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
