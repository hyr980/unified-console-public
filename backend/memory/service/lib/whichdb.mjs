// 「这条在哪个库」——分库之后所有读接口的唯一判据（2026-11-02）
//
// 背景：交接已经搬到独立的 handover.db。写的时候好办（路径/域决定落哪），
// 但**读**的时候调用方往往只给一个 id 或一个类目名，不知道它在哪个库。
//
// ⚠️ 为什么单独一个模块：分库前有 7 处路由各写各的 `getItem(db, ...)`。
//    如果每处都加三行「是交接就换库」，就是 7 份会各自腐烂的拷贝。
//    这里只回答一个问题，所有读接口都问它。
//
// ⚠️ id 归属靠**试查**而不是靠范围猜：
//    交接库的新 id 从 100 万起（见 ensureHandoverIdFloor），但老条目是 67~1963，
//    跟主库区间重叠。所以不能按「> 1000000 就是交接」判 —— 老条目会被判错。
//    正确做法：先查主库，查不到再查交接库。两库 id 现在不冲突（已实测），
//    将来新 id 也不冲突（110 万 vs 2000），所以「先主后交接」永远只命中一个。

import { existsSync } from 'node:fs'

/**
 * @param {object} ctx  { db, handoverDb }
 * @param {string} domain  'memory' | 'handover' | 'all'
 * @returns {{db:object, name:string}}  选中的库；handover 库没打开时退回主库并标注
 */
export function dbForDomain(ctx, domain) {
  const d = String(domain || 'memory')
  if (d === 'handover') {
    if (!ctx.handoverDb) return { db: ctx.db, name: 'mem.db', missing: 'handover' }
    return { db: ctx.handoverDb, name: 'handover.db' }
  }
  return { db: ctx.db, name: 'mem.db' }
}

/**
 * 按 id 找一条 —— 先主库、再交接库。
 * @returns {{row:object|null, db:object, name:string}}  row=null 表示两边都没有
 */
export function findByIdEitherDb(ctx, id) {
  const n = Number(id)
  if (!Number.isFinite(n)) return { row: null, db: ctx.db, name: 'mem.db' }
  const a = ctx.db.prepare('SELECT * FROM items WHERE id = ?').get(n)
  if (a) return { row: a, db: ctx.db, name: 'mem.db' }
  if (ctx.handoverDb) {
    const b = ctx.handoverDb.prepare('SELECT * FROM items WHERE id = ?').get(n)
    if (b) return { row: b, db: ctx.handoverDb, name: 'handover.db' }
  }
  return { row: null, db: ctx.db, name: 'mem.db' }
}

/**
 * 按标题找一条 —— 同样先主后交接。
 */
export function findByTitleEitherDb(ctx, title) {
  const a = ctx.db.prepare('SELECT * FROM items WHERE title = ?').get(title)
  if (a) return { row: a, db: ctx.db, name: 'mem.db' }
  if (ctx.handoverDb) {
    const b = ctx.handoverDb.prepare('SELECT * FROM items WHERE title = ?').get(title)
    if (b) return { row: b, db: ctx.handoverDb, name: 'handover.db' }
  }
  return { row: null, db: ctx.db, name: 'mem.db' }
}

/**
 * 保证交接库的自增 id 从 100 万起 —— 防止跟主库撞号。
 *
 * ⚠️ 这是**止损**，不是洁癖：分库那天实测过，交接库下一个 id 是 1964，
 *    而 mem.db 里 1964 已经存在（情绪系统那条）。再写一条交接就撞上了，
 *    同一个 #1964 会指向两个不同的东西，`mem3 get 1964` 到底该给哪个说不清。
 *    把交接库的新号抬到 100 万，主库就算涨到 100 万也要很多年。
 *
 * ⚠️⚠️ 2026-11-18 补（实撞）：**空库这条会失效**。
 *    原实现是"有 `sqlite_sequence` 行才抬"，可**全新的空表根本没有那一行**
 *    （SQLite 只在第一次 INSERT 之后才写 sqlite_sequence）⇒ 直接 return 0，
 *    下限一条都没设 ⇒ 第一条交接拿到 **id=1**，正好撞上 mem.db 的 id=1。
 *    症状极隐蔽：`GET /get?id=1&domain=handover` 返回的是主库那条，
 *    而两个域各自的写入/列表都正常 —— 只有"按 id 取"会串。
 *    ⇒ 没有那行就**主动造一行**（写进 floor），别让它只是"看起来有保护"。
 *
 * @returns {number} 现在的 seq
 */
export function ensureHandoverIdFloor(hdb, floor = 1000000) {
  try {
    const row = hdb.prepare("SELECT seq FROM sqlite_sequence WHERE name='items'").get()
    if (!row) {
      // 空库：没有任何自增记录 ⇒ 插一行把起点定在 floor。
      // ⚠️ 必须在**第一次 INSERT 之前**做，否则下一条就已经是 1 了。
      hdb.prepare("INSERT INTO sqlite_sequence (name, seq) VALUES ('items', ?)").run(floor)
      return floor
    }
    if (Number(row.seq) < floor) {
      hdb.prepare("UPDATE sqlite_sequence SET seq=? WHERE name='items'").run(floor)
      return floor
    }
    return Number(row.seq)
  } catch {
    // sqlite_sequence 不存在（表没用 AUTOINCREMENT）⇒ 无需处理
    return 0
  }
}

/** 交接库文件在不在（给启动日志和 /health 用） */
export function handoverDbExists(p) {
  try { return existsSync(p) } catch { return false }
}
