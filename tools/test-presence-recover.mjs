// 在线状态：系统判掉的能自己回来，人为说过的别动它。
//
// ⚠️ 这一套压的是 **2026-11-19 实测撞到的一条**（用户：「让 mcp 发信号吧」）：
//    4.0 的 agent 全走 stdio MCP：不挂 SSE ⇒ 从不发心跳、只有 `mcpAlive()`（15 分钟窗口）撑着。
//    而 `sweepOffline` 原来**只判下去、不捞回来** —— `presence` 一旦变 offline，
//    只有人点「上线」才能回来。症状：卡片自己变成 `offline/heartbeat`，
//    再发心跳也没用（`receiveHeartbeat` 按 2026-10-04 的规矩"只更新时间戳、不改状态"）。
//
// 判据（必须能区分正反，四条都要能分开）：
//   ① `heartbeat` 这一档（系统判的）⇒ 心跳回来了 / MCP 活了 ⇒ **恢复 online**
//   ② `kick`（用户手动踢）           ⇒ **不许**被恢复
//   ③ `self`（自己下线）             ⇒ **不许**被恢复
//   ④ `disconnect`（真断）           ⇒ **不许**被恢复
// 外加：
//   ⑤ 原来"判下去"那半边不能被这次改动弄坏（心跳真过期 + MCP 也过期 ⇒ 照旧判离线）
//   ⑥ heartbeat 档恢复之后，忙闲要按账本重判（跟 `setPresence('online')` 那条一致）
//
// 跑法：node tools/test-presence-recover.mjs（纯逻辑，不需要服务在跑）

import { resolve, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createRequire } from 'node:module'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const require = createRequire(import.meta.url)
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

// status.js 是 CommonJS（办公室后端），createStatus 可注入，正好拿来隔离测试
const statusMod = require(join(REPO, 'backend', 'office', 'status.js'))

const MEMBERS = ['boss', 'fish', 'codex']
/**
 * 造一个隔离实例：成员名单注入，账本用一个"什么都不知道"的桩。
 * ⚠️ `createStatus(dl)` 的第一个参数是数据层（账本），`currentBusy` 会去问它；
 *    测试里给个空桩就行 —— 这一套测的是在线判定，不是忙闲怎么算出来的。
 */
function makeStatus() {
  const dlStub = {
    readMessages: () => [],
    listTasks: () => [],
    getTask: () => null,
  }
  const s = statusMod.createStatus(dlStub)
  s.setMembers(MEMBERS)
  return s
}

const HB = 10 * 1000        // 超过 offlineAfterMs(2s)，但远小于 mcpAliveMs(15min) —— 这样才能分别验两条来源
const NOW = 1_700_000_000_000   // 只当基准偏移用；实际扫描用 Date.now() + 偏移

// ─────────── ① heartbeat 档：证据回来了就该恢复 ───────────
{
  const s = makeStatus()
  s.receiveHeartbeat('fish')                       // 有过心跳
  s.setPresence('fish', 'online')
  // 先让它被判离线（心跳过期 + MCP 也不活）
  s.sweepOffline(Date.now() + HB)
  const after = s.listMembers().find((m) => m.id === 'fish')
  rec('①-a 前置：心跳过期且 MCP 不活 ⇒ 判离线（原来那半边没坏）',
    after.presence === 'offline' && after.offlineReason === 'heartbeat',
    `presence=${after.presence} reason=${after.offlineReason}`)

  // 心跳回来了 ⇒ 该恢复
  s.receiveHeartbeat('fish')
  s.sweepOffline(Date.now())
  const back = s.listMembers().find((m) => m.id === 'fish')
  rec('⭐⭐ ①-b heartbeat 档：心跳回来后自动恢复 online（这是这次修的主症状）',
    back.presence === 'online' && back.offlineReason === null,
    `presence=${back.presence} reason=${back.offlineReason}`)
}

// ─────────── ①-c 同一条，走"MCP 活了"那一路 ───────────
{
  const s = makeStatus()
  s.receiveHeartbeat('fish')
  s.setPresence('fish', 'online')
  s.sweepOffline(Date.now() + HB)                         // 判离线
  s.noteMcpActivity('fish')                        // MCP 又来调工具了（心跳不补）
  s.sweepOffline(Date.now())
  const back = s.listMembers().find((m) => m.id === 'fish')
  rec('⭐ ①-c heartbeat 档：MCP 活动回来也能恢复（不只认心跳）',
    back.presence === 'online', `presence=${back.presence}`)
}

// ─────────── ②③④ 人为的三档：一律不许被恢复 ───────────
{
  const cases = [
    ['kick', 'kickMember', '② 用户手动踢下线'],
    ['self', 'selfOffline', '③ 自己下线'],
    ['disconnect', 'disconnect', '④ 被断开连接'],
  ]
  for (const [reason, act, label] of cases) {
    const s = makeStatus()
    s.receiveHeartbeat('fish')
    s.setPresence('fish', 'online')
    // 用对应的官方动作把它弄成那一档
    if (act === 'kickMember') s.kickMember('fish')
    else if (act === 'selfOffline') s.setPresence('fish', 'offline')
    else s.disconnect('fish', 'test')
    const mid = s.listMembers().find((m) => m.id === 'fish')
    const reasonNow = mid.offlineReason
    // 给足证据：心跳 + MCP 都活着
    s.receiveHeartbeat('fish')
    s.noteMcpActivity('fish')
    s.sweepOffline(Date.now())
    const after = s.listMembers().find((m) => m.id === 'fish')
    rec(`⭐⭐ ${label} ⇒ 心跳/MCP 再活也不许被恢复`,
      after.presence === 'offline' && after.offlineReason === reasonNow,
      `reason=${after.offlineReason}（应仍为 ${reasonNow}）`)
  }
}

// ─────────── ⑤ 判下去那半边不能被弄坏 ───────────
{
  const s = makeStatus()
  s.receiveHeartbeat('fish')
  s.setPresence('fish', 'online')
  const kicked = s.sweepOffline(Date.now() + HB)          // 心跳过期 + 无 MCP
  rec('⑤-a 心跳真过期且 MCP 不活 ⇒ 照旧判离线（没被修坏）',
    kicked.some((k) => k.id === 'fish'),
    `kicked=${JSON.stringify(kicked.map((k) => k.id))}`)

  const s2 = makeStatus()
  s2.receiveHeartbeat('fish')
  s2.setPresence('fish', 'online')
  s2.noteMcpActivity('fish')
  const k2 = s2.sweepOffline(Date.now() + HB)             // 心跳过期 **但** MCP 活着
  rec('⑤-b 心跳过期但 MCP 活着 ⇒ 不判离线（4.0 那条老规矩仍在）',
    !k2.some((k) => k.id === 'fish'),
    `kicked=${JSON.stringify(k2.map((k) => k.id))}`)
}

// ─────────── ⑥ 恢复后忙闲要重判 ───────────
{
  const s = makeStatus()
  s.receiveHeartbeat('fish')
  s.setPresence('fish', 'online')
  s.sweepOffline(Date.now() + HB)
  s.receiveHeartbeat('fish')
  s.sweepOffline(Date.now())
  const back = s.listMembers().find((m) => m.id === 'fish')
  rec('⑥-a 恢复之后忙闲有值（不是 null —— 那会变成"在线但状态不显示"）',
    back.presence === 'online' && back.busy != null, `busy=${back.busy}`)
}

// ─────────── ⑦ 从没报到过的人不该被误判成离线 ───────────
{
  const s = makeStatus()
  // 不调用任何上线/心跳，直接扫
  const kicked = s.sweepOffline(Date.now() + HB)
  rec('⑦-a 从没报到过的成员不被判离线（"没来过"和"走掉了"是两件事）',
    !kicked.some((k) => k.id === 'fish'),
    `kicked=${JSON.stringify(kicked.map((k) => k.id))}`)
}

// ─────────── ⑧ 后端重启后的初始态（`offlineReason: null`）也要能恢复 ───────────
//
// ⚠️ 这一段是 2026-11-19 实测撞到才补的：
//    `states` 是内存的，办公室后端一重启就全空，`ensureState` 重建出来的是
//    `{ presence:'offline', offlineReason: null }` —— **不是 'heartbeat'**。
//    而第一版恢复逻辑只认 `'heartbeat'` ⇒ 重启之后**永远恢复不了**。
//    实测症状：心跳打了、`aliveViaMcp` 也是 true，卡片还是灰的。
{
  const s = makeStatus()
  // 模拟"重启后的初始态"：只碰一下成员（ensureState 会建出 offline/null）
  const st0 = s.listMembers().find((m) => m.id === 'fish')
  rec('⑧-a 前置：新实例里这个成员是 offline 且 reason 为 null（重启后的样子）',
    st0.presence === 'offline' && st0.offlineReason === null,
    `presence=${st0.presence} reason=${st0.offlineReason}`)

  // 给证据：心跳
  s.receiveHeartbeat('fish')
  s.sweepOffline(Date.now())
  const back = s.listMembers().find((m) => m.id === 'fish')
  rec('⭐⭐ ⑧-b 重启后的初始态 + 心跳回来 ⇒ 自动恢复 online（第一版漏的就是这条）',
    back.presence === 'online' && back.offlineReason === null,
    `presence=${back.presence} reason=${back.offlineReason}`)
}

// ─────────── ⑧-c 同一条，走"MCP 活了"那一路 ───────────
{
  const s = makeStatus()
  // ⚠️ 先 listMembers() 触发 `ensureState` —— 这也是现实里必然发生的
  //    （界面一直轮询成员卡）。没有 state 记录的人 `sweepOffline` 会直接跳过（⑦-a 那条口径），
  //    所以"能恢复"的前提是"它有过状态"。
  s.listMembers()
  s.noteMcpActivity('fish')
  s.sweepOffline(Date.now())
  const back = s.listMembers().find((m) => m.id === 'fish')
  rec('⭐ ⑧-c 重启后的初始态 + MCP 活动 ⇒ 也能恢复（不只要心跳）',
    back.presence === 'online', `presence=${back.presence}`)
}

// ─────────── ⑧-d 但"没证据"的必须留在离线（别把 ⑧ 改过头） ───────────
{
  const s = makeStatus()
  s.listMembers()                       // 触发 ensureState，但什么都不报
  s.sweepOffline(Date.now() + HB)
  const stay = s.listMembers().find((m) => m.id === 'fish')
  rec('⭐⭐ ⑧-d 初始态但**没有任何证据**（没心跳、没 MCP）⇒ 必须留在离线',
    stay.presence === 'offline', `presence=${stay.presence}`)
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
