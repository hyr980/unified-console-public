// 在线判据：presence ∪ MCP 活动（2026-11-17 用户拍板「把 MCP 连接当在线证据」）。
//
// ⚠️ 这一套要压的是**判据本身**，不是"整条链路恰好通了"。
//    联调脚本（`real-host-e2e`）只证明"某一刻能派活"，证明不了：
//      · 人为踢下线之后，MCP 还活着能不能被翻回在线（不许）
//      · MCP 活动过期之后还算不算在线（不许）
//      · 老链路的 presence=online 还认不认（要认，别把老的弄丢）
//      · 可派发名单和派发判据**是不是同一个判据**（必须同源）
//
// 跑法：node tools/smoke-online.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const OFFICE = 'http://127.0.0.1:27887'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const H = { 'content-type': 'application/json', 'x-console-internal': TOKEN }
const post = async (url, body) => {
  const r = await fetch(url, { method: 'POST', headers: H, body: JSON.stringify(body), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}
const officeCall = (memberId, tool, args) => post(`${OFFICE}/api/call`, { memberId, tool, args })

const tag = Date.now().toString(36)
const A = `online-${tag}`

try {
  // ── 0. 造一个有卡、有会话的成员 ──
  //
  // ⚠️⚠️ **不能用 `register`**（2026-11-17 实撞）：`register` 内部会
  //    `status.receiveHeartbeat()`，而 `attachAlive`／`register` 这条老链路
  //    会让 `presence` 走到 online（或者至少让它看起来"刚报到过"）。
  //    这一套要验的是"**没有 presence、只有 MCP 活动**"那一档，所以得用一个
  //    **从没报到过**的成员 —— 用 `open_account`（只建卡，不碰在线状态，第四轮为它专门做的）。
  const reg = await officeCall(A, 'open_account', {
    memberId: A, nick: '在线判据测试', model: 'x', host: '127.0.0.1:59999',
  })
  rec('前置：成员建成（open_account，不碰在线状态）', reg.body?.ok === true,
    JSON.stringify(reg.body?.data?.card || reg.body).slice(0, 160))

  // ⚠️⚠️ 这一步**没法**验"刚建卡时不在线"（2026-11-17 我自己写错过两次）：
  //    建卡这件事**必须由它自己来调**（`open_account` 只能给自己开户），
  //    而那次调用**本身就是一次 MCP 活动** —— 建完就已经有活动时间戳了。
  //    ⇒ 想验"没有活动 ⇒ 不在线"，只能验**活动过期之后**那一档（下面的第 5 步）。
  //    这里改成验一件真正成立的事：建完卡立刻就能被算成在线（因为刚活动过）。
  {
    const list = await officeCall('boss', 'list_members', { byMemberId: 'boss' })
    const ids = (list.body?.data || []).map((m) => m.id)
    rec('刚开完户（那次调用本身就是 MCP 活动）⇒ 已在名单', ids.includes(A),
      ids.length ? `名单：${ids.join(',')}` : '名单是空的')
  }

  // ── 1. MCP 活动 ⇒ 算在线（这是这一轮的正题）──
  //    ⚠️ 用带凭条的工具调用模拟"MCP 来调过一次" —— 那正是 `bridge.invokeTool` 记活动的入口。
  {
    const r = await officeCall(A, 'get_member', { memberId: A })
    rec('（经 MCP 调一次工具）', r.body?.ok === true, '')
    const list = await officeCall('boss', 'list_members', { byMemberId: 'boss' })
    const ids = (list.body?.data || []).map((m) => m.id)
    rec('MCP 调过工具 ⇒ 进可派发名单', ids.includes(A), `名单：${ids.join(',')}`)
    // 卡上的 presence 不许跟着变（不伪造显示状态）
    const cards = await officeCall('boss', 'get_members', {})
    const me = ((cards.body?.data?.members) || []).find((m) => m.id === A)
    rec('卡上 presence 仍是 offline（活动只作判据）', me?.presence === 'offline', `presence=${me?.presence}`)
  }

  // ── 2. 派发判据与名单**同源** ──
  //    ⚠️ 这两处如果各写一份，会出现"名单里没有他、派发却说可以"这种分裂。
  //    做法：往他身上派一件（他此刻在线且空闲）⇒ 必须收下；这是 canAssign 走的 `isOnline()`。
  {
    const mainId = `onlinetask-${tag}`
    const subId = `${mainId}-1`
    const sent = await officeCall('boss', 'send_message', {
      memberId: 'boss',
      envelope: {
        id: `online-assign-${tag}`, source: 'boss', specversion: '1.0', type: 'task.assign',
        to: [A], time: new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14),
        data: { task: mainId, title: '在线判据', note: 'x', subtasks: [{ id: subId, to: A, timeout: 10, note: 'x' }] },
      },
    })
    rec('名单里有他时，派发也判他在线（两处同源）', sent.body?.ok !== false,
      JSON.stringify(sent.body?.data || sent.body?.error).slice(0, 180))

    // 收口，别把"一次只跑一包"留给后面的套件
    await officeCall('boss', 'send_message', {
      memberId: 'boss',
      envelope: {
        id: `online-done-${tag}`, source: 'boss', specversion: '1.0', type: 'task.status',
        to: [A], time: new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14),
        data: { task: subId, state: 'done' },
      },
    })
    const o = await officeCall('boss', 'over', { memberId: 'boss', taskId: mainId })
    rec('（顺手收口，不留"一次只跑一包"给后面）', o.body?.ok !== false, String(o.body?.error || 'ok').slice(0, 100))
  }

  // ── 3. 踢下线 ⇒ 当场离线 ──
  //
  // ⚠️ 判据只到"踢完当场掉出名单"为止（2026-11-17 用户：「我没事踢下线干什么，不用判那么绝」）：
  //    **不**再验"它之后又调了工具还能不能回来" —— 那是为一个很少用到的动作定义的额外规矩，
  //    而且真还在跑的话，算回在线也不算错。
  {
    const before = await officeCall('boss', 'list_members', { byMemberId: 'boss' })
    rec('前置：踢之前他在名单里', (before.body?.data || []).some((m) => m.id === A))

    const kick = await officeCall('boss', 'kick_member', { memberId: 'boss', id: A })
    rec('踢下线成功（"只有 MCP 活动"的人也踢得掉）', kick.body?.ok === true,
      JSON.stringify(kick.body?.data || kick.body?.error).slice(0, 140))

    const after = await officeCall('boss', 'list_members', { byMemberId: 'boss' })
    rec('踢完当场掉出名单', !(after.body?.data || []).some((m) => m.id === A),
      `名单：${(after.body?.data || []).map((m) => m.id).join(',') || '(空)'}`)
  }

  // ── 4. 老链路仍然认：presence=online ⇒ 在线（别把老的弄丢）──
  {
    const on = await officeCall(A, 'presence', { memberId: A, presence: 'online' })
    rec('显式上线（老链路）仍然生效', on.body?.ok === true, JSON.stringify(on.body?.data || on.body?.error).slice(0, 140))
    const list = await officeCall('boss', 'list_members', { byMemberId: 'boss' })
    rec('presence=online ⇒ 在名单里', (list.body?.data || []).some((m) => m.id === A),
      `名单：${(list.body?.data || []).map((m) => m.id).join(',')}`)
    // 收尾：自己下线，别留一个在线的人给后面的套件
    await officeCall(A, 'presence', { memberId: A, presence: 'offline' })
  }

  // ── 5. 活动过期 ⇒ 不再算在线（"超时是唯一的'它走了'信号"）──
  //
  // ⚠️ 这一条才是"没有活动 ⇒ 不在线"的那个判据 —— 第 0 步验不了（见那里的注释）。
  //    做法：把活动时限调到 0.01 秒、等一等，它就该掉出名单。
  //    ⚠️ 这里动的是**后端进程里的** `mcpAliveMs`，不是测试自己的变量 ——
  //       所以必须有专门的口能设它（否则这条验不了，只能靠"等 15 分钟"）。
  {
    const set = await officeCall('boss', 'set_mcp_alive_ms', { memberId: 'boss', ms: 10 })
    rec('能把 MCP 活动时限调到 10ms（为了验过期）', set.body?.ok === true,
      JSON.stringify(set.body?.data || set.body?.error).slice(0, 140))
    await new Promise((r) => setTimeout(r, 200))
    const list = await officeCall('boss', 'list_members', { byMemberId: 'boss' })
    rec('活动过期后掉出名单（超时即"它走了"）', !(list.body?.data || []).some((m) => m.id === A),
      `名单：${(list.body?.data || []).map((m) => m.id).join(',') || '(空)'}`)
    // 恢复默认，别把后面的套件弄成"人人 10ms 过期"
    const back = await officeCall('boss', 'set_mcp_alive_ms', { memberId: 'boss', ms: 0 })
    rec('时限恢复默认', back.body?.ok === true, JSON.stringify(back.body?.data || back.body?.error).slice(0, 120))
  }
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
