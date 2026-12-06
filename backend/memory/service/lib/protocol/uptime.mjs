// 行驶里程（2026-11-01 第 3 步）：后端在跑才涨，关了就停。
//
// ⭐ 用户原话：「相当于我汽车的行驶里程，只有车动了才算，车没动虽然他还在但是没有启动」
// ⭐ 为什么不用墙钟：后端关一个月再打开，按墙钟算所有记忆都该沉底；按里程算，这一个月
//    「车没动」，谁也没欠谁。沉降只该反映我用了多少，不该反映我电脑关着。
//
// 实现要点：
//   · service 表只有一行（id=1）
//   · uptime_total_ms 累计里程；心跳每 60 秒把「上次心跳到现在」的增量加上
//   · 被强杀时最后 ≤60 秒丢弃 —— 够用，不必更准（崩溃时无任何收尾机会）
//   · 起点 first_started_at = 2026-09-26（用户定的：从下载 DSH 那天开始算）

import { DatabaseSync } from 'node:sqlite'

export const EPOCH_START_MS = Date.UTC(2026, 8, 26, 0, 0, 0) // 2026-09-26 00:00 UTC
export const BEAT_MS = 60 * 1000

let _db = null
let _timer = null

function row(db) {
  return db.prepare('SELECT * FROM service WHERE id = 1').get()
}

/** 确保 service 表里有那一行（不动已有数据） */
export function ensure(db) {
  const r = row(db)
  if (r) return r
  const now = Date.now()
  db.exec('BEGIN IMMEDIATE')
  try {
    db.prepare(`INSERT INTO service (id, first_started_at, uptime_total_ms, started_at, last_beat_at)
                VALUES (1, ?, 0, ?, ?)`).run(EPOCH_START_MS, now, now)
    db.exec('COMMIT')
  } catch (e) {
    db.exec('ROLLBACK')
    // 并发下别人先插了，重读即可
  }
  return row(db)
}

/** 心跳：把「上次心跳到现在」的增量加进累计里程 */
export function beat(db) {
  const r = row(db)
  const now = Date.now()
  if (!r) return ensure(db)
  const last = Number(r.last_beat_at || now)
  const delta = Math.max(0, now - last)
  db.prepare('UPDATE service SET uptime_total_ms = uptime_total_ms + ?, last_beat_at = ? WHERE id = 1').run(delta, now)
  return { added: delta, total: Number(r.uptime_total_ms || 0) + delta }
}

/** 读当前里程（ms） */
export function uptime(db) {
  const r = row(db)
  return r ? Number(r.uptime_total_ms || 0) : 0
}

/** 启动：初始化 + 立刻心跳一次 + 挂 60 秒定时器 */
export function start(db) {
  ensure(db)
  beat(db)
  if (_timer) clearInterval(_timer)
  _db = db
  _timer = setInterval(() => {
    try { beat(_db) } catch (e) { /* 心跳失败不该影响服务 */ }
  }, BEAT_MS)
  if (typeof _timer.unref === 'function') _timer.unref()  // 不阻止进程退出
  return { uptimeMs: uptime(db), epoch: EPOCH_START_MS }
}

/** 停心跳（测试用） */
export function stop() {
  if (_timer) { clearInterval(_timer); _timer = null }
}

export default { ensure, beat, uptime, start, stop, EPOCH_START_MS, BEAT_MS }