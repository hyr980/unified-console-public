// 情绪状态的落点：**每个 agent 一个库文件**（2026-11-18，4.0 §6）。
//
// ⚠️ 为什么按文件分，而不是同一张表加 `agent_id` 列（跟 `lib/agents.mjs` 同一条理由）：
//    情绪这张表里 "取最近一条" 是主要读法 —— `SELECT * FROM emo2_mood ORDER BY id DESC LIMIT 1`。
//    靠 `WHERE agent_id = ?` 过滤的话，**任何一处漏写那个 WHERE，A 的心境就变成 B 的心境**，
//    而且结果看起来完全正常（就是一条普通的心情读数），事后也分不出来。
//    实测过这类事故的代价：2026-11-02 `remember` 漏传 domains，交接条目被并进记忆检索。
//    ⇒ 分文件之后，"读错库" 这件事从结构上就不成立：路径是算出来的，谁的就是谁的。
//
// ⚠️ 为什么不塞进 `agent.db`（那个也是每人一份）：
//    那份是「每轮在场」的永久层，只有几十条、要小而精，插件每轮只读它；
//    情绪是**高写入量的事件流**（实测 4.0 之前 699 条片段/两周，轮次更多）。
//    混在一起会让 WAL 一直被情绪写操作占着，而读它的人正是每轮都要注入的那个进程。
//    ⇒ 同一把锁上挂两件速度差三个数量级的事，没必要。
//
// 落点：`<dataRoot>/emotion/<agentId>.db`（dataRoot 走 `dataDir()`，`MEM3_DATA_DIR` 能覆盖）
//   · 默认 agent（`unclaimed`）也是同一个形状 —— 不做特例。特例就是分支，分支就会有一条没测到。

import { DatabaseSync } from 'node:sqlite'
import { dirname, join } from 'node:path'
import { existsSync, mkdirSync, readdirSync } from 'node:fs'
import { dataDir } from '../paths.mjs'
import { DEFAULT_AGENT, normalizeAgentId } from '../agents.mjs'
import { SANE_ROUND_SQL } from './rounds.mjs'

/** 情绪库里只放这四张表（engine / episodes 各自建，这里只列出来给体检和统计用） */
export const EMOTION_TABLES = ['emo2_rounds', 'emo2_mood', 'emo2_relation', 'emo2_episodes']

/** 这个 agent 的情绪库文件在哪（**只算路径，不建目录、不开库**） */
export function emotionDbFile(agentId = DEFAULT_AGENT) {
  const id = normalizeAgentId(agentId)
  return join(dataDir(), 'emotion', `${id}.db`)
}

/** 这个 agent 有没有情绪记录（问路径有没有文件，不问「库空不空」） */
export function emotionDbExists(agentId = DEFAULT_AGENT) {
  try { return existsSync(emotionDbFile(agentId)) } catch { return false }
}

const _conns = new Map()

/**
 * 打开（或复用）某个 agent 的情绪库 —— **会建目录和文件**。
 * 只给"确定要写"的路用；纯读请用 `openEmotionIfExists`，
 * 否则界面上翻一圈下拉框就会凭空造出一堆空库（那是谁都看得见、又不该出现的文件）。
 */
export function openEmotion(agentId = DEFAULT_AGENT) {
  const id = normalizeAgentId(agentId)
  if (_conns.has(id)) return _conns.get(id)
  const file = emotionDbFile(id)
  mkdirSync(dirname(file), { recursive: true })
  const db = new DatabaseSync(file)
  // 与主库同一套并发设置（见 lib/db.mjs 那条 busy_timeout 注释：<=0 等于关掉 busy handler）
  db.exec('PRAGMA journal_mode = WAL')
  db.exec('PRAGMA synchronous = 2')
  db.exec('PRAGMA busy_timeout = 5000')
  _conns.set(id, db)
  return db
}

/** 读之前用：文件不存在就返回 null，**不创建任何东西** */
export function openEmotionIfExists(agentId = DEFAULT_AGENT) {
  if (!emotionDbExists(agentId)) return null
  return openEmotion(agentId)
}

export function closeAllEmotion() {
  for (const [, db] of _conns) { try { db.close() } catch {} }
  _conns.clear()
}

/**
 * 关掉某一个 agent 的连接（**只关不删**）。
 *
 * ⚠️ 为什么要有这个口（2026-11-18 写验收时实撞）：
 *    Windows 上文件被打开的 SQLite 连接占着就删不掉（`rmSync` 抛 EBUSY/EPERM，
 *    被 catch 一吞就变成"删了但其实没删"）。验收收尾、以及管理端真要清某个人的情绪，
 *    都必须先关连接 —— 否则看到的现象是"文件还在但库看起来是空的"，最难查。
 */
export function closeEmotion(agentId = DEFAULT_AGENT) {
  const id = normalizeAgentId(agentId)
  const db = _conns.get(id)
  if (!db) return false
  try { db.close() } catch { /* 关不掉也不影响：下次 open 会复用这个坏句柄，但至少不抛 */ }
  _conns.delete(id)
  return true
}

/**
 * 哪些 agent 有情绪记录 —— 给前端的 Agent 下拉框和 `/emotion2/agents` 用。
 * ⚠️ 读的是**文件系统**（谁是有的这件事不需要开库问），条数才开库数。
 * @returns {Array<{agentId:string, db:string, rounds:number, episodes:number, lastAt:number|null}>}
 */
export function listEmotionAgents({ withCounts = true } = {}) {
  const dir = join(dataDir(), 'emotion')
  let files = []
  try {
    if (!existsSync(dir)) return []
    files = readdirSync(dir).filter((f) => f.endsWith('.db') && !f.endsWith('-wal') && !f.endsWith('-shm'))
  } catch { return [] }

  const out = []
  for (const f of files) {
    const agentId = f.slice(0, -3)
    const row = { agentId, db: join(dir, f), rounds: 0, episodes: 0, lastAt: null }
    if (withCounts) {
      // ⚠️ 数条数**开一条临时只读连接**，不碰缓存里那条（2026-11-18 自己修的）：
      //    缓存那条是正在服务 /emotion2/round 的句柄。这里要是"用完就 close 缓存句柄"，
      //    恰好在写情绪的那一轮就会撞上 "database is not open"。
      //    临时连接用完即关，不留句柄、也不会让文件被长期占着（Windows 上"删不掉"的根因）。
      let tmp = null
      try {
        tmp = new DatabaseSync(row.db, { readOnly: true })
        // ⚠️ 轮数要**剔掉脏行**（2026-11-19）：原来是无条件 COUNT(*)，
        //    实测 fish 库报 4037 轮，其中 2327 条是「0 步却有工具调用」的历史脏行
        //    ⇒ 虚高 58%，前端下拉框直接拿这个数给人看。
        //    判据正本在 `rounds.mjs`，这里只引用，别重写条件。
        row.rounds = Number(tmp.prepare(`SELECT COUNT(*) c FROM emo2_rounds WHERE ${SANE_ROUND_SQL}`).get()?.c || 0)
        row.episodes = Number(tmp.prepare('SELECT COUNT(*) c FROM emo2_episodes').get()?.c || 0)
        // ⚠️ 最近时间同样要剔：脏行的 wall_at 是「重复上报那一刻」，不是真轮结束时刻，
        //    拿它当"这个人最后一次有情绪记录"会把新会话认成旧的。
        const last = tmp.prepare(`SELECT MAX(wall_at) t FROM emo2_rounds WHERE ${SANE_ROUND_SQL}`).get()
        row.lastAt = last?.t == null ? null : Number(last.t)
      } catch { /* 表还没建（刚建了文件但没写过）⇒ 记 0，不抛 */ }
      finally { try { tmp?.close() } catch {} }
    }
    out.push(row)
  }
  return out.sort((a, b) => (b.lastAt || 0) - (a.lastAt || 0))
}

export default {
  EMOTION_TABLES, emotionDbFile, emotionDbExists,
  openEmotion, openEmotionIfExists, closeEmotion, closeAllEmotion, listEmotionAgents,
}
