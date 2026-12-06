// 压「任务被退回可领时，它的通知要一起重开」——纯数据库层，不需要服务在跑。
//
// ⚠️ 为什么单独写这一套（2026-11-26 / 竞争档 #4131）：
//    `expireLeases` 原来只把 `maint_tasks` 放回 claimable，完全不碰 `maint_notify`。
//    而那行通知早在任务第一次建出来时就 `delivered_at` 了 ⇒ 退回之后：
//      ① 没有任何通道会告诉任何人"这件又能领了"；
//      ② `createTask` 判「这一类还有开着的」⇒ 只要它躺着，同类新任务一件也建不出来。
//    生产库实测：dream-20261123212416-3tn227 11-24 06:24 退回后卡了两天，
//    11-26 01:19 的 nightly 明明跑了却一件做梦任务都没建到，**静默无报错**。
//
// 判据（每条都能区分正反答案）：
//   ① 过期退回 ⇒ 通知重开（delivered_at 回到 NULL）
//   ② 历史上已经卡住的（claimable + 通知已 delivered）⇒ 同一套对账也能捞回来
//      —— 只补"刚退回的那几件"会漏掉这条，而它正是生产上真实存在的形态
//   ③ ⭐ 重开之后**真的能被领到**（只验 delivered_at 为 NULL 是假判据：
//      字段对了但 pendingNotifications 的 JOIN 条件不成立，照样投不出去）
//   ④ in_progress 未过期 ⇒ 一个字节都不动（那是有人正在干）
//   ⑤ pending_apply / done / failed / cancelled ⇒ 不动
//   ⑥ paused=1（人工叫停）⇒ 不动，那是人的决定
//   ⑦ attempts 不清（它不是"投递失败"，清掉等于把坏宿主洗白）
//   ⑧ 次数耗尽的过期件收成 failed ⇒ 通知不重开（没有以后了）
//
// 跑法：node tools/test-reopen-notify.mjs

import { DatabaseSync } from 'node:sqlite'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { rmSync } from 'node:fs'
import {
  ensureTasks, expireLeases, pendingNotifications, claimNotifications, markNotified, MAX_ATTEMPTS,
} from '../backend/memory/service/lib/protocol/tasks.mjs'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const DBP = join(tmpdir(), `reopen-notify-${process.pid}-${Date.now()}.db`)
const db = new DatabaseSync(DBP)
ensureTasks(db)

let seq = 0
/**
 * 摆一件任务 + 它的通知。
 * @param {object} o
 * @param {string} o.state     任务状态
 * @param {boolean} o.delivered 通知是否已投递过
 * @param {number} o.leaseAgo   租约到期时刻相对现在的偏移（负数＝已过期）
 * @param {number} o.attempts   任务 attempts
 * @param {number} o.notifyAttempts 通知 attempts
 * @param {number} o.paused     通知是否被人工叫停
 */
function seed({ state = 'claimable', delivered = true, leaseAgo = -60_000, attempts = 1, notifyAttempts = 1, paused = 0, kind = 'dream' } = {}) {
  seq += 1
  const now = Date.now()
  const taskId = `${kind}-test-${seq}`
  const leaseUntil = state === 'in_progress' ? now + leaseAgo : null
  db.prepare(`INSERT INTO maint_tasks (id, kind, state, candidates, total, lease_owner, lease_token, lease_until, attempts, created_at, updated_at)
              VALUES (?,?,?,?,?,?,?,?,?,?,?)`)
    .run(taskId, kind, state, '[]', 0, state === 'in_progress' ? 'someone' : null,
      state === 'in_progress' ? 'tok-old' : null, leaseUntil, attempts, now, now)
  db.prepare(`INSERT INTO maint_notify (task_id, kind, created_at, delivered_at, attempts, last_error, error_code, notify_token, lease_until, next_attempt_at, paused)
              VALUES (?,?,?,?,?,?,?,?,?,?,?)`)
    .run(taskId, kind, now, delivered ? now - 3600_000 : null, notifyAttempts,
      delivered ? '上次投过' : null, delivered ? 'host-down' : null,
      delivered ? null : 'nt-stale', delivered ? null : now + 600_000,
      delivered ? null : now + 600_000, paused)
  const notifyId = db.prepare('SELECT id FROM maint_notify WHERE task_id = ?').get(taskId).id
  return { taskId, notifyId }
}

const row = (id) => db.prepare('SELECT * FROM maint_notify WHERE id = ?').get(id)
const task = (id) => db.prepare('SELECT * FROM maint_tasks WHERE id = ?').get(id)

// ─────────── ① 过期退回 ⇒ 通知重开 ───────────
{
  const { taskId, notifyId } = seed({ state: 'in_progress', leaseAgo: -60_000 })
  const r = expireLeases(db)
  rec('①-a 过期件真被放回了 claimable', task(taskId).state === 'claimable', `state=${task(taskId).state}`)
  rec('①-b ⭐ 它的通知被重开（delivered_at 回到 NULL）', row(notifyId).delivered_at === null,
    `delivered_at=${row(notifyId).delivered_at}`)
  rec('①-c 回执里报了 reopened（不是悄悄改）', Number(r.reopened) >= 1, `reopened=${r.reopened}`)
}

// ─────────── ② 历史卡件（这就是生产上那个形态）───────────
{
  const { taskId, notifyId } = seed({ state: 'claimable', delivered: true, leaseAgo: null })
  // 这件不是在这次 tick 里退回的 —— 它早就躺在 claimable 上等，通知也早就 delivered 了。
  const before = row(notifyId).delivered_at
  expireLeases(db)
  rec('②-a 前提：它本来就在 claimable 上、通知已了结', task(taskId).state === 'claimable' && before !== null, '')
  rec('②-b ⭐ 历史卡件也能被同一套对账捞回来', row(notifyId).delivered_at === null,
    `delivered_at=${row(notifyId).delivered_at}`)
}

// ─────────── ③ 重开之后真的能被领到（关键判据）───────────
{
  const { taskId, notifyId } = seed({ state: 'claimable', delivered: true, leaseAgo: null })
  expireLeases(db)
  const seen = pendingNotifications(db).filter((x) => x.id === notifyId)
  rec('③-a ⭐ 重开后它出现在 pending 列表里（不是"字段对了但投不出去"）', seen.length === 1, `命中 ${seen.length} 条`)
  const got = claimNotifications(db, { owner: 'host-A' }).filter((x) => x.id === notifyId)
  rec('③-b ⭐ 而且真能被人领走（通知这条路通了）', got.length === 1, `领到 ${got.length} 条`)
  rec('③-c 领到的就是这件任务的通知', String(got[0]?.task_id || '') === taskId, `task_id=${got[0]?.task_id}`)
}

// ─────────── ④ in_progress 未过期 ⇒ 不动 ───────────
{
  const { notifyId } = seed({ state: 'in_progress', delivered: true, leaseAgo: 10 * 60_000 })
  expireLeases(db)
  rec('④ in_progress 还没到期 ⇒ 通知不动（那是有人正在干）', row(notifyId).delivered_at !== null,
    `delivered_at=${row(notifyId).delivered_at}`)
}

// ─────────── ⑤ 别的终态/中间态 ⇒ 不动 ───────────
for (const state of ['pending_apply', 'done', 'failed', 'cancelled']) {
  const { notifyId } = seed({ state, delivered: true, leaseAgo: null })
  expireLeases(db)
  rec(`⑤ ${state} 的任务 ⇒ 通知不重开`, row(notifyId).delivered_at !== null,
    `delivered_at=${row(notifyId).delivered_at}`)
}

// ─────────── ⑥ 人工叫停不动 ───────────
{
  const { notifyId } = seed({ state: 'claimable', delivered: true, leaseAgo: null, paused: 1 })
  expireLeases(db)
  rec('⑥ paused=1（人工叫停）⇒ 不翻回来，那是人的决定', row(notifyId).delivered_at !== null,
    `delivered_at=${row(notifyId).delivered_at} paused=${row(notifyId).paused}`)
}

// ─────────── ⑦ attempts 不清 ───────────
{
  const { notifyId } = seed({ state: 'claimable', delivered: true, leaseAgo: null, notifyAttempts: 4 })
  expireLeases(db)
  rec('⑦ attempts 保持原样（退回可领不是投递失败，不能洗白坏宿主）',
    Number(row(notifyId).attempts) === 4, `attempts=${row(notifyId).attempts}`)
}

// ─────────── ⑧ 次数耗尽收成 failed ⇒ 不重开 ───────────
{
  const { taskId, notifyId } = seed({ state: 'in_progress', leaseAgo: -60_000, attempts: MAX_ATTEMPTS, delivered: true })
  const r = expireLeases(db)
  rec('⑧-a 次数耗尽的过期件收成 failed', task(taskId).state === 'failed', `state=${task(taskId).state} failed=${r.failed}`)
  rec('⑧-b ⭐ 它不会在 claimable↔in_progress 之间空转（这就是原来那条 bug）',
    !pendingNotifications(db).some((x) => x.id === notifyId), '')
}

// ─────────── ⑨ 不重复捶：已经重开过的不会被反复改 ───────────
{
  const { notifyId } = seed({ state: 'claimable', delivered: true, leaseAgo: null })
  expireLeases(db)
  const first = row(notifyId)
  const r2 = expireLeases(db)
  const second = row(notifyId)
  rec('⑨ 第二次 tick 不再动它（只对"已投递的"对账，不会每轮重置租约）',
    second.delivered_at === null && second.notify_token === first.notify_token,
    `token=${String(second.notify_token).slice(0, 12)}… reopened=${r2.reopened}`)
}

// ─────────── ⑩ ⭐ 重投过之后不许再重开（自限，防每 60 秒刷屏）───────────
//
// ⚠️ 这条是**第一版实现被实测打回后补的**：第一版判据是「任务 claimable 且通知已了结 ⇒ 重开」。
//    重开 → 投一次（delivered_at 又被写上）→ 任务**仍然是 claimable** ⇒ 下个 tick 条件再次成立
//    ⇒ 每 60 秒重投一次，把维护会话刷死。实测：连续两次 POST /tasks/expire 第二次仍回 reopened:1。
//    修法是加 `delivered_at < t.updated_at`（陈的才重开）。这条用例就是钉住那个自限。
{
  const { notifyId } = seed({ state: 'claimable', delivered: true, leaseAgo: null })
  expireLeases(db)                                    // 第一次：陈的，重开
  const claimed = claimNotifications(db, { owner: 'host-A' }).find((x) => x.id === notifyId)
  markNotified(db, notifyId, { ok: true, notifyToken: claimed?.notify_token })   // 模拟真投出去了
  const afterDeliver = row(notifyId)
  const r = expireLeases(db)                          // 第二次：这次投递晚于任务变化 ⇒ 不该重开
  const after = row(notifyId)
  rec('⑩-a 前提：它确实被重新投过一次（delivered_at 有新值）', afterDeliver.delivered_at !== null, '')
  rec('⑩-b ⭐ 投过之后的下一个 tick 不重开（不会每 60 秒刷屏）',
    after.delivered_at !== null, `reopened=${r.reopened} delivered_at=${after.delivered_at}`)
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
try { db.close() } catch {}
try { rmSync(DBP, { force: true }) } catch {}
process.exit(pass === out.length ? 0 : 1)
