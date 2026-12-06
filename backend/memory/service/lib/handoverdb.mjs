// 交接库（handover.db）：和 mem.db 物理分开的第二个库
//
// 为什么非分不可（用户 2026-11-02 原话）：
//   「你不分库的话在同一个库你索引有可能会搜到交接文件的」
//
// 这不是理论风险，实测就发生过两回：
//   ① `remember` 判重时没传 domains ⇒ 交接条目在候选池里，新知识被并进交接条目（2026-11-02 修）
//   ② 交接那 115 条全都带向量，占了检索候选名额，把真答案挤到 60 名开外
// 靠 `domain` 字段过滤是**约定**，靠分库才是**保证** —— 约定总会被漏掉的调用点破掉。
//
// 设计：
//   · 表结构与 mem.db **完全一致**（复用 db.mjs 的 SCHEMA），这样搬条目时一个字段都不会丢
//   · id 保留原值（显式插入），`#1963` 这类引用继续有效
//   · 这个库**只存交接**，不做融合检索，不参与注入竞争
//   · 自己的 heat / vectors 表保持空（交接不需要记忆强度与向量）

import { DatabaseSync } from 'node:sqlite'
import { existsSync, mkdirSync } from 'node:fs'
import { dirname } from 'node:path'
import { SCHEMA, migrate } from './db.mjs'
import { handoverDbPath } from './paths.mjs'

let _db = null

/** 打开（或新建）交接库。跟 mem.db 同一套表结构。 */
export function openHandover(file) {
  if (_db) return _db
  const p = file || handoverDbPath()
  const dir = dirname(p)
  if (!existsSync(dir)) mkdirSync(dir, { recursive: true })
  _db = new DatabaseSync(p)
  _db.exec('PRAGMA journal_mode = WAL')
  _db.exec('PRAGMA busy_timeout = 5000')
  _db.exec(SCHEMA)          // 复用主库的建表语句 —— 结构必须一致
  migrate(_db)              // 老库升级同理
  return _db
}

export function closeHandover() {
  if (_db) { try { _db.close() } catch {} _db = null }
}

/** 交接库里有几条（只读探一下，不开就返回 null） */
export function handoverCount(file) {
  const p = file || handoverDbPath()
  if (!existsSync(p)) return null
  let db = null
  try {
    db = new DatabaseSync(p, { readOnly: true })
    return db.prepare("SELECT COUNT(*) AS n FROM items WHERE status='active'").get().n
  } catch {
    return null
  } finally { try { if (db) db.close() } catch {} }
}
