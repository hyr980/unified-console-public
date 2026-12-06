// 压「维护通知的领取／回执／退避」——纯数据库层，不需要服务在跑。
//
// ⚠️ 为什么单独写这一套（2026-11-18 GPT 评审第 3、4 条）：
//    原来 pending 是"还没投过的全给我"，谁来看都拿到同一份；
//    失败只记 attempts+1，下一轮轮询立刻重试（没有退避）；
//    成功但回执丢了，下一轮又投一遍（认不出"这一笔是我领的"）。
//    这三条的共同点是：**单进程手工点不出来**，必须在库里把状态摆出来验。
//
// 判据（每条都能区分正反答案）：
//   ① 看一眼（pending）不能改状态 —— 否则查询动作本身就把通知锁走了
//   ② 领了之后再查，别人领不到（租约生效）—— 这是"不会重复投"的根
//   ③ 回执凭据对不上要拒（不能覆盖别人的进度）
//   ④ 回执成功后不再 pending
//   ⑤ 失败要排下次时间（退避），退避期内领不到
//   ⑥ 失败次数到顶要停下等人（paused），别每轮捶坏宿主
//   ⑦ 人工恢复后能重新领
//
// 跑法：node tools/test-notify-lease.mjs

import { DatabaseSync } from 'node:sqlite'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { rmSync } from 'node:fs'
import {
  ensureTasks, pendingNotifications, claimNotifications, markNotified, pauseNotification,
  NOTIFY_MAX_ATTEMPTS, NOTIFY_BACKOFF_STEPS_MS,
} from '../backend/memory/service/lib/protocol/tasks.mjs'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const DBP = join(tmpdir(), `notify-lease-${process.pid}-${Date.now()}.db`)
const db = new DatabaseSync(DBP)
ensureTasks(db)

let seq = 0
function seed() {
  seq += 1
  db.exec('DELETE FROM maint_notify')
  const taskId = `dream-test-${seq}`
  db.prepare('INSERT INTO maint_tasks (id, kind, state, candidates, total, created_at, updated_at) VALUES (?,?,?,?,?,?,?)')
    .run(taskId, 'dream', 'claimable', '[]', 0, Date.now(), Date.now())
  db.prepare('INSERT INTO maint_notify (task_id, kind, created_at) VALUES (?,?,?)').run(taskId, 'dream', Date.now())
  return db.prepare('SELECT * FROM maint_notify ORDER BY id DESC LIMIT 1').get().id
}

// ─────────── ① 看一眼不改状态 ───────────
{
  const id = seed()
  const before = db.prepare('SELECT * FROM maint_notify WHERE id=?').get(id)
  const seen = pendingNotifications(db)
  const after = db.prepare('SELECT * FROM maint_notify WHERE id=?').get(id)
  rec('①-a pending 能查到这一条', seen.some((x) => x.id === id), `共 ${seen.length} 条`)
  rec('①-b 看一眼之后 notify_token 仍是空的（查询不等于领取）',
    after.notify_token === null && after.lease_until === null,
    `token=${after.notify_token} until=${after.lease_until}`)
  rec('①-c 看一眼也不改 attempts', Number(after.attempts) === Number(before.attempts),
    `${before.attempts} -> ${after.attempts}`)
}

for (const state of ['done', 'cancelled', 'failed', 'pending_apply']) {
  const id = seed()
  db.prepare('UPDATE maint_tasks SET state = ? WHERE id = (SELECT task_id FROM maint_notify WHERE id = ?)').run(state, id)
  rec(`状态 ${state} 的任务不会再投递`,
    pendingNotifications(db).length === 0 && claimNotifications(db, { owner: 'host-A' }).length === 0)
}

{
  const id = seed()
  const now = Date.now()
  db.prepare(`UPDATE maint_tasks SET state = 'in_progress', lease_until = ?
    WHERE id = (SELECT task_id FROM maint_notify WHERE id = ?)`).run(now + 1000, id)
  rec('任务有人持有时暂不投递，任务租约到期后可投递',
    claimNotifications(db, { owner: 'host-A', now }).length === 0
      && claimNotifications(db, { owner: 'host-A', now: now + 1001 }).some((row) => row.id === id))
}

// ─────────── ② 领取是原子的：第二次领不到 ───────────
{
  const id = seed()
  const first = claimNotifications(db, { owner: 'host-A' })
  const mine = first.find((x) => x.id === id)
  rec('②-a 第一次领到了，且带回 notify_token', !!mine && !!mine.notify_token, mine ? mine.notify_token : '没领到')

  const second = claimNotifications(db, { owner: 'host-B' })
  rec('②-b 别人再领领不到同一条（租约生效）', !second.some((x) => x.id === id), `第二次领到 ${second.length} 条`)

  // 租约到期后能被别人抢
  const later = claimNotifications(db, { owner: 'host-B', now: Date.now() + 11 * 60_000 })
  rec('②-c 租约到期后别人能领（不会永久卡死）', later.some((x) => x.id === id), `领到 ${later.length} 条`)
}

// ─────────── ③ 回执凭据要对得上 ───────────
{
  const id = seed()
  claimNotifications(db, { owner: 'host-A' })
  const wrong = markNotified(db, id, { ok: true, notifyToken: 'nt-假的' })
  rec('③-a 凭据对不上的回执被拒（不覆盖别人进度）', wrong.ok === false && wrong.code === 'stale-lease',
    JSON.stringify(wrong))
  const row = db.prepare('SELECT * FROM maint_notify WHERE id=?').get(id)
  rec('③-b 被拒的回执没改动状态（还是没投成功）', row.delivered_at === null, `delivered_at=${row.delivered_at}`)
}

// ─────────── ④ 成功回执：清租约、不再 pending ───────────
{
  const id = seed()
  const claimed = claimNotifications(db, { owner: 'host-A' }).find((x) => x.id === id)
  const r = markNotified(db, id, { ok: true, notifyToken: claimed.notify_token })
  const row = db.prepare('SELECT * FROM maint_notify WHERE id=?').get(id)
  rec('④-a 回执成功被接受', r.ok === true, JSON.stringify(r))
  rec('④-b delivered_at 有了（不会再被领）', row.delivered_at !== null, `delivered_at=${row.delivered_at}`)
  rec('④-c 租约被清掉（不占着位置）', row.notify_token === null && row.lease_until === null,
    `token=${row.notify_token}`)
  rec('④-d 它不再出现在 pending 里', !pendingNotifications(db).some((x) => x.id === id), '')
}

// ─────────── ⑤ 失败要退避 ───────────
{
  const id = seed()
  const claimed = claimNotifications(db, { owner: 'host-A' }).find((x) => x.id === id)
  const now = Date.now()
  const r = markNotified(db, id, { ok: false, error: '宿主没起', errorCode: 'host-down', notifyToken: claimed.notify_token, now })
  const row = db.prepare('SELECT * FROM maint_notify WHERE id=?').get(id)
  rec('⑤-a 失败记了 attempts', Number(row.attempts) === 1, `attempts=${row.attempts}`)
  rec('⑤-b 记了结构化 error_code（不是只有一个字符串）', row.error_code === 'host-down', `code=${row.error_code}`)
  rec('⑤-c 记了 last_attempt_at', row.last_attempt_at === now, `=${row.last_attempt_at}`)
  rec('⑤-d 排了 next_attempt_at（不再是"下一轮立刻重试"）', row.next_attempt_at === now + NOTIFY_BACKOFF_STEPS_MS[0],
    `+${Math.round((row.next_attempt_at - now) / 1000)}s`)
  rec('⑤-e 退避期内查不到它（不会被 60 秒轮询立刻捶一遍）',
    !pendingNotifications(db, { now: now + 1000 }).some((x) => x.id === id), '')
  rec('⑤-f 退避期过后又能被领到', pendingNotifications(db, { now: now + NOTIFY_BACKOFF_STEPS_MS[0] + 1 }).some((x) => x.id === id), '')
}

// ─────────── ⑥ 次数到顶停下等人 ───────────
{
  const id = seed()
  let paused = false
  let now = Date.now()
  for (let i = 0; i < NOTIFY_MAX_ATTEMPTS; i += 1) {
    const c = claimNotifications(db, { owner: 'host-A', now }).find((x) => x.id === id)
    if (!c) break
    const r = markNotified(db, id, { ok: false, error: `第${i + 1}次失败`, errorCode: 'host-down', notifyToken: c.notify_token, now })
    paused = !!r.paused
    now += (NOTIFY_BACKOFF_STEPS_MS[Math.min(i, NOTIFY_BACKOFF_STEPS_MS.length - 1)] || 60_000) + 1000
  }
  const row = db.prepare('SELECT * FROM maint_notify WHERE id=?').get(id)
  rec('⑥-a 试满上限后自动 paused（不再捶坏宿主）', Number(row.paused) === 1 && paused, `paused=${row.paused} attempts=${row.attempts}`)
  rec('⑥-b paused 的领不到', !claimNotifications(db, { owner: 'host-A', now: now + 10 * 60_000 }).some((x) => x.id === id), '')

  // ─────────── ⑦ 人工恢复 ───────────
  const back = pauseNotification(db, id, false)
  rec('⑦-a 人工恢复成功', back.ok === true, JSON.stringify(back))
  const row2 = db.prepare('SELECT * FROM maint_notify WHERE id=?').get(id)
  rec('⑦-b 恢复后 paused 清零且 next_attempt_at 清空（立刻可试）',
    Number(row2.paused) === 0 && row2.next_attempt_at === null, `paused=${row2.paused} next=${row2.next_attempt_at}`)
  rec('⑦-c 恢复后能重新被领到', claimNotifications(db, { owner: 'host-A' }).some((x) => x.id === id), '')
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
try { db.close() } catch {}
try { rmSync(DBP, { force: true }) } catch {}
process.exit(pass === out.length ? 0 : 1)
