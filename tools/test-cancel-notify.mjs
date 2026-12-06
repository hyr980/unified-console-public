// 给 cancelTask 的"通知一并了结"补验收 —— 判据落在磁盘（maint_notify 那张表），不看接口回显
import { DatabaseSync } from 'node:sqlite'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import {
  ensureTasks, createTask, cancelTask, pendingNotifications, claimNotifications, markNotified,
} from '../backend/memory/service/lib/protocol/tasks.mjs'

let pass = 0, fail = 0
const rec = (name, ok, extra = '') => {
  if (ok) { pass++; console.log(`✅ ${name}`) }
  else { fail++; console.log(`❌ ${name}  ${extra}`) }
}

const dir = mkdtempSync(join(tmpdir(), 'dsh-cancel-notify-'))
const db = new DatabaseSync(join(dir, 't.db'))
db.exec('PRAGMA busy_timeout = 5000')
ensureTasks(db)

const cands = (n) => Array.from({ length: n }, (_, i) => ({ id: 1000 + i, version: 1 }))

// ① 基线：新建任务必须带一条通知
{
  const r = createTask(db, { kind: 'dream', candidates: cands(2), now: Date.now() })
  const rows = db.prepare('SELECT * FROM maint_notify WHERE task_id = ?').all(r.task.id)
  rec('建任务会带一条通知', rows.length === 1 && rows[0].delivered_at === null, `rows=${rows.length}`)
  rec('新通知在 pending 里看得见', pendingNotifications(db, { now: Date.now() }).some((n) => n.task_id === r.task.id))
}

// ② 取消后：通知不许再出现在 pending（这是这一次修的核心）
{
  const r = createTask(db, { kind: 'dream', candidates: cands(3), now: Date.now() })
  const id = r.task.id
  const beforePending = pendingNotifications(db, { now: Date.now() }).filter((n) => n.task_id === id)
  rec('（前置）取消前这条通知是在 pending 里的', beforePending.length === 1, `n=${beforePending.length}`)

  const c = cancelTask(db, { taskId: id, reason: '验收：取消', now: Date.now() })
  rec('取消成功', c.ok === true && c.task.state === 'cancelled', JSON.stringify(c.task?.state))

  const afterPending = pendingNotifications(db, { now: Date.now() }).filter((n) => n.task_id === id)
  rec('⭐ 取消后这条通知不再出现在 pending', afterPending.length === 0, `n=${afterPending.length}`)

  const row = db.prepare('SELECT * FROM maint_notify WHERE task_id = ?').get(id)
  rec('⭐ 取消后通知被标成已了结（delivered_at 有值）', row.delivered_at != null, `delivered_at=${row.delivered_at}`)
  rec('取消后不留领取凭据', row.notify_token == null && row.lease_owner == null && row.lease_until == null,
    `token=${row.notify_token} owner=${row.lease_owner}`)
  rec('取消后不再排期重试', row.next_attempt_at == null, `next=${row.next_attempt_at}`)
}

// ③ 反向验证：别的地方不许被误伤 —— 取消 A 不能动 B 的通知
// ⚠️ B 必须用**另一个 kind**：`createTask` 的规则是「同一类型同时只留一件开着的」，
//    同 kind 再建会被去重并**直接返回 A**（第一版就是这么写错的，B 其实还是 A）。
{
  const a = createTask(db, { kind: 'dream', candidates: [{ id: 2001, version: 1 }, { id: 2002, version: 1 }], now: Date.now() })
  const b = createTask(db, { kind: 'digest', candidates: [{ id: 2003, version: 1 }, { id: 2004, version: 1 }], now: Date.now() })
  rec('（前置）两件是不同任务', a.task.id !== b.task.id, `A=${a.task.id} B=${b.task.id}`)
  cancelTask(db, { taskId: a.task.id, reason: '验收：只取消 A', now: Date.now() })
  const bRow = db.prepare('SELECT * FROM maint_notify WHERE task_id = ?').get(b.task.id)
  rec('⭐ 取消 A 不动 B 的通知', bRow.delivered_at == null, `B.delivered_at=${bRow.delivered_at}`)
}

// ④ 已被领走的通知，取消时也要收回凭据（否则旧 token 还能回来交差）
{
  const t = createTask(db, { kind: 'dream', candidates: [{ id: 3001, version: 1 }, { id: 3002, version: 1 }], now: Date.now() })
  const got = claimNotifications(db, { limit: 5, owner: 'tester', now: Date.now() })
  const mine = got.find((n) => n.task_id === t.task.id)
  rec('（前置）这条通知能被领走', !!mine && !!mine.notify_token, `token=${mine?.notify_token}`)

  cancelTask(db, { taskId: t.task.id, reason: '验收：取消已领取的', now: Date.now() })
  const row = db.prepare('SELECT * FROM maint_notify WHERE task_id = ?').get(t.task.id)
  rec('⭐ 取消已领取的通知 ⇒ 凭据被收回', row.notify_token == null, `token=${row.notify_token}`)
  rec('取消已领取的通知 ⇒ 标成已了结', row.delivered_at != null)
}

// ⑤ 取消不存在的/已完成的任务，不许把别人的通知弄脏
{
  const t = createTask(db, { kind: 'dream', candidates: [{ id: 4001, version: 1 }, { id: 4002, version: 1 }], now: Date.now() })
  db.prepare("UPDATE maint_tasks SET state='done' WHERE id=?").run(t.task.id)
  const bad = cancelTask(db, { taskId: t.task.id, reason: '验收：已完成不该被取消', now: Date.now() })
  rec('已完成的不许取消', bad.ok === false && bad.code === 'bad-state')
  const row = db.prepare('SELECT * FROM maint_notify WHERE task_id = ?').get(t.task.id)
  rec('⭐ 取消被拒时通知一个字节都不动', row.delivered_at == null, `delivered_at=${row.delivered_at}`)
}

db.close()
try { rmSync(dir, { recursive: true, force: true }) } catch {}
console.log(`\n${pass} 通过 / ${fail} 失败`)
process.exit(fail ? 1 : 0)
