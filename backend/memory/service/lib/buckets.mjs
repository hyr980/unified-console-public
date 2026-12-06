// 三桶里的「永久层」两个库：user（关于用户）／agent（关于我自己）
// 2026-11-01 用户定：**物理分开**，不参与主索引、不参与遗忘曲线、不建向量，检索走纯关键词。
//
// 设计铁律：
//   · 主库（events）是证据库，几万条都无所谓；这两个库是「每轮在场」的，必须小而精
//   · 查法是 LIKE '%词%'，有就是有没有就是没有，不做语义近似 —— 量级小，不需要 FTS5 分词
//   · 「当下心情」不属于这里（那是 emo_state，短时状态，不进记忆）

import { DatabaseSync } from 'node:sqlite'
import { userDbPath } from './paths.mjs'
import { agentDbPath, normalizeAgentId, DEFAULT_AGENT, ensureAgentDir } from './agents.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../../shared/address.mjs'

const SCHEMA = `
CREATE TABLE IF NOT EXISTS memos (
  id            INTEGER PRIMARY KEY AUTOINCREMENT,
  topic         TEXT NOT NULL,            -- 身份 / 偏好 / 习惯 / 关系 / 设备 / 约定 / 性格 / 能力 / 风格
  content       TEXT NOT NULL,            -- 一句话，第一人称或"他…"
  detail        TEXT,                     -- 可空的补充
  keywords      TEXT,                     -- 空格分隔，给 LIKE 加命中率
  source_item_id INTEGER,                 -- 从主库哪条抽出来的（origin 链）
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER,
  status        TEXT NOT NULL DEFAULT 'active',  -- active / superseded
  -- ⭐ 4.0（2026-11-18）：版本号。改一次 +1，恢复旧版也 +1（恢复是"又一次改动"，不是时光倒流）
  version       INTEGER NOT NULL DEFAULT 1,
  -- ⭐⭐ 4.0（2026-11-18，生产串注修复）：**这条归谁**。
  --
  -- ⚠️ 为什么加在表里而不是靠"哪个文件"区分：agent 桶本来就是一人一个文件，
  --    但 **user 桶只有一份文件**（见 fileOf 的注释：分开才是事故）。
  --    ⇒ 「关于用户」里哪几条对所有 agent 成立、哪几条只对我成立，只能记在行上。
  --    ⚠️ 空串＝**未声明归属**（老数据或没带身份写进来的）。判据见 visibleInUserBucket：
  --      空归属**不放给任何具名身份**，只在"没有身份"的那条路上可见 ——
  --      宁可少给它，也不能把"不知道归谁"当成"大家共享"。
  owner_agent   TEXT NOT NULL DEFAULT '',
  -- ⭐ 4.0：显式标了「对所有 agent 都成立」的才共享（架构：user 桶只跨 Agent 注入明确通用的偏好）
  shared        INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_memos_topic ON memos(topic, status);
-- ⭐ 4.0（2026-11-18）：**永久层留档**（架构 §5「可恢复的内容按永久层的三版规则保留」）。
--
-- ⚠️ 为什么要留**正文**而不是只记"改过"：这一层装的是红线与人设，
--    改错了会直接改掉我的行为。只留审计指纹（主库 audit 那样）能证明"改过"，
--    但恢复不回来 —— 恢复需要的正是那一段原文。
--
-- ⚠️ 为什么最多留两版而不是无限留：架构写的是"当前版 + 前两版"。
--    无限留的代价很具体：这层每轮要读，库越小越好；而且旧版本多了，
--    界面上"该恢复到哪一版"就没法选了。
CREATE TABLE IF NOT EXISTS memos_history (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  memo_id     INTEGER NOT NULL,
  version     INTEGER NOT NULL,          -- 这份是第几个版本
  topic       TEXT NOT NULL,
  content     TEXT NOT NULL,
  detail      TEXT,
  keywords    TEXT,
  status      TEXT NOT NULL,             -- 当时的状态（恢复时一起回去）
  archived_at INTEGER NOT NULL,          -- 什么时候被顶下来
  -- 谁顶的：'edit' = 有人改了；'restore' = 有人恢复过一版；'supersede' = 被取代
  reason      TEXT
);
CREATE INDEX IF NOT EXISTS idx_memos_hist ON memos_history(memo_id, version DESC);
-- ⭐ 4.0（2026-11-18）：这个 agent 自己的设置（目前只有注入预算）。
-- ⚠️ 为什么放在**永久层这个库**里、而不是主库或控制面：
--    这是「这个 agent 自己的东西」（跟人设卡同一个主人），换库/换机器该跟着它走；
--    放进主库就得再开一张按 agent 分行的表，等于把"按文件分红"这个前提拆掉。
CREATE TABLE IF NOT EXISTS settings (
  key        TEXT PRIMARY KEY,
  value      TEXT NOT NULL,
  updated_at INTEGER
);
`

/** 最多留几版（架构 §5：当前版 + 前两版） */
const KEEP_VERSIONS = 2

const ALLOWED = new Set(['user', 'agent'])

/**
 * 桶 → 库文件。
 * ⚠️ 3.1 起 `agent` 桶不再只有一份：每个 agent 一份人设卡（见 lib/agents.mjs 文件头）。
 *    user 桶仍然是**唯一一份**——「关于用户」对谁都一样，分开了才是事故：
 *    两个 agent 对同一个人的身份说法不一样，跟他说话就会精神分裂。
 */
function fileOf(which, agentId) {
  if (!ALLOWED.has(which)) throw new Error(`不认识这个桶：${which}（只允许 user / agent）`)
  if (which === 'user') return userDbPath()
  return agentDbPath(agentId)
}

const _conns = new Map()

/**
 * 迁移：老库的 memos 表没有 version 列（4.0 之前没有版本概念）。
 * ⚠️ 只在真缺的时候 ALTER，而且给默认值 1 —— 老条目的"第 1 版"就是它现在这个样子。
 *
 * ⭐ 4.0（2026-11-18，生产串注修复）：补 `owner_agent` / `shared` 两列。
 *
 * ⚠️⚠️ 存量怎么填 —— 这一步填错等于没修：
 *    `user.db` 里的 20 条是**我（fish）自己攒的**，里面既有「用户身份类」（谁看了都该知道），
 *    也有「我和用户的关系」（那是我的关系，不是别人的）。
 *    按这次交接第 2 条的口径：**归属未确认的存量暂不向新 Agent 注入**。
 *    ⇒ 迁移把 user 存量一律标成 `owner_agent='fish'`、`shared=0`：
 *      我是唯一持有者，读到的还是全部（行为不变）；新身份读到 0 条，直到逐条确认哪些该共享。
 *    ⚠️ 不给 `agent` 桶做这件事：那个库本来就是一人一个文件，行上不需要归属。
 */
function migrate(db, { which, agentId }) {
  try {
    const cols = db.prepare('PRAGMA table_info(memos)').all().map((c) => c.name)
    if (!cols.includes('version')) db.exec('ALTER TABLE memos ADD COLUMN version INTEGER NOT NULL DEFAULT 1')
    if (!cols.includes('owner_agent')) {
      db.exec("ALTER TABLE memos ADD COLUMN owner_agent TEXT NOT NULL DEFAULT ''")
    }
    if (!cols.includes('shared')) db.exec('ALTER TABLE memos ADD COLUMN shared INTEGER NOT NULL DEFAULT 0')
    // ⚠️⚠️ 回填**不能**塞在「列是刚加的那个 if 里」（2026-11-18 自查，差点埋雷）：
    //    万一 ALTER 成功、回填那一步失败（库忙／只读快照／进程被杀），
    //    下次开库时 `cols` 已经包含 owner_agent ⇒ 那条 if 不再进 ⇒ **永远不回填**
    //    ⇒ 21 条存量 owner 为空 ⇒ `visibleInUserBucket` 判定"谁都不给" ⇒ **连我自己也读不到**，
    //    而且没有任何报错，只是注入里的「关于用户」整段消失。
    //    ⇒ 判据改成**看数据本身**：只要还有 owner 为空的 user 条目就回填，每次开库都试。
    //      新写的条目 save() 一定会写 owner（见 save 的注释），所以这条 UPDATE 平时影响 0 行。
    if (which === 'user') {
      const stamped = db.prepare("UPDATE memos SET owner_agent = ? WHERE owner_agent = ''").run(LEGACY_USER_OWNER)
      if (stamped.changes) {
        console.log(`[memory3] user 桶存量 ${stamped.changes} 条标为 ${LEGACY_USER_OWNER} 专属（暂不向新 Agent 注入）`)
      }
    }
  } catch { /* 表还没有（刚 open 时由 SCHEMA 建好了，走不到这里） */ }
}

/**
 * 「关于用户」那 20 条存量的归属默认值。
 * ⚠️ 这是**迁移的一次性口径**，不是运行时判据 —— 运行时只看行上的 owner_agent / shared。
 *    改这个常量不会影响已经迁移过的库。
 */
const LEGACY_USER_OWNER = 'fish'

/** 打开（或复用）某个桶的库。agent 桶的缓存键带 agentId，否则会串库 */
export function open(which, agentId = DEFAULT_AGENT) {
  const key = which === 'agent' ? `agent:${normalizeAgentId(agentId)}` : which
  if (_conns.has(key)) return _conns.get(key)
  // ⚠️ 先建目录再开库：node:sqlite 不会替你建父目录，
  //    数据目录不存在时报的是「unable to open database file」，看不出缺的是目录。
  if (which === 'agent') ensureAgentDir(agentId)
  const db = new DatabaseSync(fileOf(which, agentId))
  db.exec('PRAGMA journal_mode = wal')
  db.exec('PRAGMA synchronous = 2')
  db.exec('PRAGMA busy_timeout = 5000')
  db.exec(SCHEMA)
  migrate(db, { which, agentId })
  _conns.set(key, db)
  return db
}

export function closeAll() {
  for (const [, db] of _conns) { try { db.close() } catch {} }
  _conns.clear()
}

/**
 * 「关于用户」里这一条，**该不该给这个身份看**（2026-11-18 生产串注修复）。
 *
 * 判据三条，按顺序：
 *   ① 显式共享（`shared=1`）⇒ 任何身份都看得到。这是唯一"跨 Agent"的通道，
 *      对应架构那句「user.db 只跨 Agent 注入**明确适用于所有 Agent** 的用户偏好」。
 *   ② 有归属（`owner_agent` 非空）⇒ 只有归属者本人看得到。
 *   ③ 没归属（空串，老数据或没带身份写的）⇒ **谁都不给**（具名身份一律看不到）。
 *      ⚠️ 为什么是"谁都不给"而不是"大家都给"：
 *         空归属代表**没人声明过它归谁**。按"大家都给"处理就是这次事故的成因——
 *         `agent_key` 空串被当成万能通配，于是所有人的注入里都出现了我的人设。
 *         宁可暂时少给（少给是可见的缺），不能多给（多给是看不见的泄漏）。
 *
 * ⚠️ 没有身份的那条路（`agentId` 为空 ⇒ `unclaimed`）也走同一套：
 *    `unclaimed` 是个具名 id，所以它只能看到 `shared=1` 的条目和它自己的。
 */
export function visibleInUserBucket(row, agentId) {
  if (Number(row.shared) === 1) return true
  const owner = String(row.owner_agent || '')
  const me = String(normalizeAgentId(agentId) || DEFAULT_AGENT)
  if (owner) return owner === me
  return false
}

/** 写一条。同内容（去掉空白后相同）且 active 的就不重复写，返回 idempotent:true */
export function save(which, { topic, content, detail = null, keywords = null, sourceItemId = null, shared = null } = {}, agentId = DEFAULT_AGENT) {
  const t = String(topic || '').trim()
  const c = String(content || '').trim()
  if (!t) throw new Error('topic 必填')
  if (!c) throw new Error('content 必填')
  const db = open(which, agentId)
  const now = Date.now()

  const dup = db.prepare(`SELECT id FROM memos WHERE status='active' AND topic=? AND content=?`).get(t, c)
  if (dup) return { id: dup.id, version: 1, idempotent: true, budget: budgetReport(which, agentId) }

  // ⭐ 4.0（2026-11-18）：写进来的那条**默认归写入者**。
  //   ⚠️ user 桶要写 owner_agent：那条既可能只对某个用户成立（他的关系、他的脾气），
  //      也可能对所有 agent 成立（用户身份类事实）。默认按"只对他成立"存，
  //      要共享必须显式 `shared:true` —— 默认共享是把"没想清楚"变成"对外公开"。
  const owner = String(normalizeAgentId(agentId) || '')
  const isShared = which === 'user' && shared === true ? 1 : 0
  const info = db.prepare(`
    INSERT INTO memos (topic, content, detail, keywords, source_item_id, created_at, updated_at, version, owner_agent, shared)
    VALUES (?,?,?,?,?,?,?,1,?,?)
  `).run(t, c, detail, keywords, sourceItemId, now, now, which === 'user' ? owner : '', isShared)
  const id = Number(info.lastInsertRowid)
  return { id, version: 1, idempotent: false, shared: isShared === 1, ownerAgent: which === 'user' ? owner : '', budget: budgetReport(which, agentId, { id }) }
}

/**
 * 这个桶**实际**能装多少字符。
 *
 * ⚠️ 两个数不是一回事（2026-11-18 撞出来的分歧）：
 *   · **桶自己的上限**：agent 2000 / user 1500 —— 这一层"小而精"的规矩；
 *   · **这个 agent 的总预算**：默认 8000、可自定义 —— 整段注入（含竞争档）的上限。
 *   原来 `/bucket/.../inject` 只认前者、`budgetReport` 只认后者 ⇒ 同一个 agent，
 *   一个说"装得下"、一个说"被挤掉了"，两条路给出相反的答案。
 *   ⇒ 判据统一成 **min(桶上限, 总预算)**：总预算比桶上限还小的时候，桶当然只能装那么多。
 */
export function bucketCap(which, agentId = DEFAULT_AGENT) {
  const own = which === 'user' ? 1500 : 2000
  const total = getInjectBudget(agentId).chars
  return Math.min(own, total)
}

/**
 * 这一层现在离预算还有多少，以及**某一条会不会被丢掉**（2026-11-18）。
 *
 * ⭐ 为什么这件事必须写进回执（用户定「超了别静默」）：
 *    `renderInject` 的规则是"装不下就跳过这条、试试下一条"——那条规则本身是对的
 *    （绝不把一句话截半句，截半句的红线比没有更危险）。但副作用是：
 *    **谁被跳过了没人知道**。红线一旦因为预算不够被跳过，我的行为就悄悄少一条，
 *    而库里看着完全正常。
 *    ⇒ 写完就把这几个数交回去：用掉多少、预算多少、**刚写的这条在不在里面**。
 *
 * ⚠️ 不在这里拒绝写入：8000 是留冗余的线，正常写不到（用户 2026-11-18 原话）。
 *    硬拒绝会把"想把话说清楚"变成"得删别人的话腾地方"。
 *
 * @param {object} opts {id} 给了就额外回答"这条会不会被渲染出来"
 */
export function budgetReport(which, agentId = DEFAULT_AGENT, { id = null } = {}) {
  const budget = getInjectBudget(agentId).chars
  const cap = bucketCap(which, agentId)
  const r = renderInject(which, { maxChars: cap, agentId, withIds: true })
  const out = {
    chars: r.chars,
    // ⚠️ 这两个数都交出去，别只给一个：bucketCap 是"这一层能装多少"，
    //    budget 是"这个 agent 整段注入的上限"。桶上限比总预算小时，两者不等。
    cap,
    budget,
    over: Math.max(0, r.chars - cap),
    kept: r.kept,
    dropped: r.dropped,
    // 预算够、而且一条都没被丢 ⇒ 这一层现在是完整可见的
    complete: r.dropped === 0,
  }
  if (id != null) {
    out.inThisRender = !(r.droppedIds || []).includes(Number(id))
    if (!out.inThisRender) {
      out.warning = `这一条没被装进注入（这一层最多 ${cap} 字符，已满）—— 它在库里、但每轮读不到。要么调大这个 agent 的预算，要么把这条压缩一下。`
    }
  } else if (!out.complete) {
    out.warning = `这一层有 ${r.dropped} 条没装进注入（最多 ${cap} 字符，已满）—— 它们在库里、但每轮读不到。`
  }
  return out
}

/** 关键词检索：content / detail / keywords 三个字段 LIKE，有就是有 */
export function find(which, q, { limit = 20, agentId = DEFAULT_AGENT } = {}) {
  const db = open(which, agentId)
  const kw = String(q || '').trim()
  if (!kw) {
    return db.prepare(`SELECT * FROM memos WHERE status='active' ORDER BY id LIMIT ?`).all(limit)
  }
  const like = `%${kw.replace(/[%_]/g, (m) => '\\' + m)}%`
  return db.prepare(`
    SELECT * FROM memos
    WHERE status='active'
      AND (content LIKE ? ESCAPE '\\' OR COALESCE(detail,'') LIKE ? ESCAPE '\\' OR COALESCE(keywords,'') LIKE ? ESCAPE '\\')
    ORDER BY updated_at DESC, id DESC
    LIMIT ?
  `).all(like, like, like, limit)
}

// ───────────────────────── 改一条 / 版本留档 / 恢复（2026-11-18） ─────────────────────────
//
// 设计正本：架构 §5「可恢复的内容按永久层的三版规则保留」。
//
// ⚠️ 为什么改一条要单独一个函数（原来只有 save/ supersede，没有 update）：
//    红线写错一个字就改掉我的行为，而"改"这件事在这层原来**根本不存在**
//    —— 只能新增一条再 supersede 旧的。那意味着**没有"同一句话被改过"的历史**，
//    恢复旧版无从谈起。⇒ 加 `update`：原地改 + 把旧的那份存进 memos_history。

/** 把某个版本的正文存进历史表（只在**改**或**恢复**时调） */
function archiveVersion(db, row, reason, now) {
  db.prepare(`
    INSERT INTO memos_history (memo_id, version, topic, content, detail, keywords, status, archived_at, reason)
    VALUES (?,?,?,?,?,?,?,?,?)
  `).run(Number(row.id), Number(row.version || 1), row.topic, row.content, row.detail ?? null,
    row.keywords ?? null, row.status, now, String(reason || 'edit'))
  // 只留「当前版 + 前两版」：多出来的从最老的开始删
  db.prepare(`
    DELETE FROM memos_history WHERE id IN (
      SELECT id FROM memos_history WHERE memo_id = ?
      ORDER BY version DESC, id DESC LIMIT -1 OFFSET ?
    )
  `).run(Number(row.id), KEEP_VERSIONS)
}

/**
 * 改一条。**会留旧版**（最多两版）。
 *
 * ⭐ 4.0（2026-11-18）：也能改**归属**（user 桶的 `owner_agent` / `shared`）。
 *    为什么必须能改：那 21 条存量是迁移一键标成 fish 专属的，
 *    逐条核对之后「该共享的」得有路把它改成 shared —— 否则只能删了重写，
 *    而"删了重写"会丢版本史，跟架构 §5 那套三版规则冲突。
 *
 * @returns {{ok:true, id:number, version:number, previous:number}|{ok:false, code:string}}
 */
export function update(which, { id, topic, content, detail, keywords, status, ownerAgent, owner_agent, shared } = {}, agentId = DEFAULT_AGENT, { now = Date.now(), reason = 'edit' } = {}) {
  const db = open(which, agentId)
  const row = db.prepare('SELECT * FROM memos WHERE id = ?').get(Number(id))
  if (!row) return { ok: false, code: 'no-memo', error: `没有这一条：${id}` }
  // ⚠️ 两种写法都收：接口/界面的 JSON 习惯 camelCase，直接看库的人习惯下划线。
  //    只认一种就会变成"传了没生效、也不报错"（这类静默失效在本项目反复出现过）。
  const wantOwner = ownerAgent !== undefined ? ownerAgent : owner_agent

  // ⚠️ 先留档再改：顺序反过来的话，中途失败就把旧版丢了（那正是"恢复"要用的东西）
  db.exec('BEGIN')
  try {
    archiveVersion(db, row, reason, now)
    const next = Number(row.version || 1) + 1
    db.prepare(`
      UPDATE memos SET topic = ?, content = ?, detail = ?, keywords = ?, status = ?, updated_at = ?, version = ?,
                       owner_agent = ?, shared = ?
       WHERE id = ?
    `).run(
      topic == null ? row.topic : String(topic).trim(),
      content == null ? row.content : String(content).trim(),
      detail === undefined ? row.detail : detail,
      keywords === undefined ? row.keywords : keywords,
      status == null ? row.status : String(status),
      now, next,
      // ⚠️ 这两个只在 user 桶有意义；agent 桶本来一人一个文件，行上的归属是空的
      which === 'user'
        ? (wantOwner === undefined ? String(row.owner_agent || '') : String(wantOwner || ''))
        : String(row.owner_agent || ''),
      shared === undefined ? Number(row.shared || 0) : (shared === true || Number(shared) === 1 ? 1 : 0),
      Number(row.id),
    )
    db.exec('COMMIT')
    return { ok: true, id: Number(row.id), version: next, previous: Number(row.version || 1) }
  } catch (e) {
    try { db.exec('ROLLBACK') } catch { /* 已回滚 */ }
    return { ok: false, code: 'update-failed', error: String(e?.message || e) }
  }
}

/** 某一条的版本史（当前版排第一，然后是留档，最新在前） */
export function versions(which, id, agentId = DEFAULT_AGENT) {
  const db = open(which, agentId)
  const row = db.prepare('SELECT * FROM memos WHERE id = ?').get(Number(id))
  if (!row) return { ok: false, code: 'no-memo', error: `没有这一条：${id}` }
  const hist = db.prepare('SELECT * FROM memos_history WHERE memo_id = ? ORDER BY version DESC, id DESC').all(Number(id))
  return {
    ok: true,
    id: Number(row.id),
    current: { version: Number(row.version || 1), topic: row.topic, content: row.content, detail: row.detail, keywords: row.keywords, status: row.status, updatedAt: Number(row.updated_at || row.created_at) },
    history: hist.map((h) => ({
      version: Number(h.version), topic: h.topic, content: h.content, detail: h.detail, keywords: h.keywords,
      status: h.status, archivedAt: Number(h.archived_at), reason: h.reason || null,
    })),
    keep: KEEP_VERSIONS,
    note: '只留当前版与前两版；再老的已经删掉了（要更长历史请走主库 audit）',
  }
}

/**
 * 恢复到某一版。
 *
 * ⚠️ 恢复**不是时光倒流**：它把那一版的内容写回当前版，版本号继续往前 +1
 *    （所以"恢复"本身也会被记住，也能再被恢复回去）。
 *    如果版本号往回减，会跟历史表里的版本撞号，"我手上是第几版"就没法说了。
 */
export function restore(which, { id, version } = {}, agentId = DEFAULT_AGENT, { now = Date.now() } = {}) {
  const db = open(which, agentId)
  const row = db.prepare('SELECT * FROM memos WHERE id = ?').get(Number(id))
  if (!row) return { ok: false, code: 'no-memo', error: `没有这一条：${id}` }
  const want = Number(version)
  if (!Number.isFinite(want)) return { ok: false, code: 'bad-version', error: '要恢复的版本号必须是数字' }
  if (want === Number(row.version || 1)) {
    return { ok: false, code: 'already-current', error: `它现在就是第 ${want} 版，不用恢复` }
  }
  const h = db.prepare('SELECT * FROM memos_history WHERE memo_id = ? AND version = ? ORDER BY id DESC LIMIT 1').get(Number(row.id), want)
  if (!h) return { ok: false, code: 'no-such-version', error: `没有第 ${want} 版的留档（只留当前版与前两版）` }

  // 走 update 那条路：它自己会把"当前这一版"也存进历史 ⇒ 恢复之后还能再恢复回来
  const r = update(which, {
    id: Number(row.id), topic: h.topic, content: h.content, detail: h.detail, keywords: h.keywords, status: h.status,
  }, agentId, { now, reason: `restore:v${want}` })
  if (!r.ok) return r
  return { ok: true, id: Number(row.id), restoredFrom: want, version: r.version, previous: r.previous }
}

export function list(which, { limit = 500, agentId = DEFAULT_AGENT } = {}) {
  return open(which, agentId).prepare(`SELECT * FROM memos WHERE status='active' ORDER BY topic, id LIMIT ?`).all(limit)
}

/** 新旧矛盾：新的上来，旧的标 superseded（不删，但不再进注入） */
export function supersede(which, oldId, newId = null, agentId = DEFAULT_AGENT) {
  const db = open(which, agentId)
  const r = db.prepare(`UPDATE memos SET status='superseded', updated_at=? WHERE id=? AND status='active'`)
    .run(Date.now(), Number(oldId))
  return { superseded: Number(r.changes || 0), byId: newId }
}

/**
 * 拼成注入块。**上限 maxChars**：超了按 topic 优先级截断（见 TOPIC_ORDER）。
 * 用户定：user 1,500 字；agent **2,000 字**（2026-11-01 用户：「把你的上限提到 2000，没必要束手束脚的」）。
 */
/**
 * ⭐ topic 的固定顺序 —— 它是**取舍优先级，不是展示顺序**（2026-11-18 用户定）。
 *
 * 两者的区别在桶满时才显出来，而且行为相反：
 *   · 取舍优先级 → 排后面的先被丢掉；
 *   · 展示顺序   → 排后面的只是排在后面，一条都不少。
 * 这里的作用是前者：`renderInject` 装不下就跳过那一条（不截半句 —— 截半句的红线比没有更危险）。
 * ⇒ 改这个数组＝改「哪类规矩最不该被丢掉」，不是改「哪类先显示」。
 *
 * ⚠️⚠️ 2026-11-18 修（从 3.0 一起搬过来的同一个 bug）：
 *    表里原写的是 `'能力传说'` —— **memos 表里根本没有这个 topic**（实际是 `'能力'`，
 *    见 write.mjs 的白名单），于是「能力」落到 rank 99；`'演化'`、`'输出'` 也不在表里，同样 99。
 *    后果：这几类排最后，桶一满就**按 id 从后往前被静默跳过**（renderInject 装不下就 continue）。
 *    3.0 实测：agent 桶 1999/2000 时被丢掉的是演化规则和「能力」，
 *    而低优先的却全保住了 —— 因为**排序压根不读 prio**。
 *    排序意图：红线最先；做事/思考/毛病是高频判据紧随；输出管「我怎么说」，也在高频里；
 *    演化（长期规律，偶尔回看）与交接靠后；能力垫底。
 *
 * ⚠️ 关于 `prio`（2026-11-18 用户定：**先不加**）：
 *    4.0 的 `memos` 表没有 prio 列，写入路径（write.mjs 白名单）也没有它 ⇒
 *    现在没有任何地方会给它赋值。加列要同时动表、写入白名单、版本恢复、注入读四处，
 *    加一个没人赋值的字段只是多一处要维护的空壳。
 *    ⇒ 现阶段就是**只按 topic 排**；`renderInject` 里那段探测保留着，
 *      老库（3.0）真有 prio 列时仍然按它做同档内的第二维，不报错也不静默变空。
 *    ⚠️ 这意味着**同一档内部没有次序**：桶满时按 id 顺序丢，后进来的先死。
 *      现在离满还远（agent 桶 1548/2000），真到线了再一起动那四处。
 */
const TOPIC_ORDER = {
  user: ['身份', '专业', '能力', '标准', '方式', '偏好', '关系', '设备', '兴趣'],
  // ⚠️⚠️ 2026-11-18 修（从 3.0 一起搬过来的同一个 bug）：
  //    表里原写的是 `'能力传说'` —— **memos 表里根本没有这个 topic**（实际是 `'能力'`，
  //    见 write.mjs 的白名单），于是「能力」落到 rank 99；`'演化'`、`'输出'` 也不在表里，同样 99。
  //    后果：这几类排最后，桶一满就**按 id 从后往前被静默跳过**（renderInject 装不下就 continue）。
  //    3.0 实测：agent 桶 1999/2000 时被丢掉的是 prio=90 的演化规则和「能力」，
  //    而低优先的却全保住了 —— 因为**排序压根不读 prio**。
  //    排序意图：红线最先；做事/思考/毛病是高频判据紧随；输出管「我怎么说」，也在高频里；
  //    演化（长期规律，偶尔回看）与交接靠后；能力垫底。
  // ⚠️⚠️ 2026-11-18 第二修（**人设卡搬迁的前置条件**）：
  //    原表里没有「身份」这一档 —— 而 `write.mjs` 的白名单是允许 `'身份'` 的
  //    （`TOPICS` 里有它），3.0 的人设条目就用这个 topic。
  //    后果（实测推算，不是猜）：一旦把主库的人设卡（#1938）搬进 fish 私有桶，
  //    它 rank=99、排在「能力」后面；桶满时 `renderInject` 跳过装不下的条目
  //    ⇒ **人设是第一个被丢的**，而它恰恰是"永不沉降"那一档。
  //    ⇒ 「身份」排到最前：人设卡必须是我醒过来第一眼看到的东西，也是最后被挤掉的东西。
  //    ⚠️ 别把它并进「红线」：身份说"我是谁"，红线说"我不许做什么"，
  //      桶满时两者的取舍优先级不一样（宁可先丢一条红线，也不能丢"我是谁"）。
  agent: ['身份', '红线', '做事', '思考', '毛病', '输出', '演化', '交接', '能力'],
}

export function renderInject(which, { maxChars = null, agentId = DEFAULT_AGENT, title: titleOverride, withIds = false } = {}) {
  // ⚠️ 不传 maxChars 就用 `bucketCap`（桶上限与总预算取小的那个），
  //    别在这里各写一份数字 —— 那正是"两条路答案相反"的来源。
  const cap = maxChars == null ? bucketCap(which, agentId) : Number(maxChars)
  const db = open(which, agentId)
  // ⚠️ `prio` 是 3.0 后期加的列、4.0 的 SCHEMA 里没有 ⇒ 先探测再查，
  //    没有这一列就退回「只按 topic 排」的老行为（不报错、不静默变空）。
  let hasPrio = false
  try { hasPrio = db.prepare('PRAGMA table_info(memos)').all().some(c => c.name === 'prio') } catch {}
  // ⭐ 4.0（2026-11-18，生产串注修复）：user 桶按身份筛，**在 SQL 里就筛掉**，
  //    不留到最后拼文本时再跳 —— 那样预算和 dropped 统计都会算到不该给这个身份的条目上。
  let rows
  if (which === 'user') {
    const all = db.prepare(
      `SELECT id, topic, content${hasPrio ? ', prio' : ''}, owner_agent, shared
       FROM memos WHERE status='active' ORDER BY id`
    ).all()
    rows = all.filter(r => visibleInUserBucket(r, agentId))
  } else {
    rows = db.prepare(
      `SELECT id, topic, content${hasPrio ? ', prio' : ''} FROM memos WHERE status='active' ORDER BY id`
    ).all()
  }
  if (!rows.length) return { text: '', chars: 0, cap, kept: 0, dropped: 0, droppedIds: withIds ? [] : undefined }

  const order = TOPIC_ORDER[which] || []
  const rank = (t) => { const i = order.indexOf(t); return i < 0 ? 99 : i }
  // ⭐ **topic 为主、prio 为次**（2026-11-18 改）：
  //    原来完全不看 prio，同一类里高优先和低优先一起排队，桶满时按 id 从后往前砍 ⇒ 高优先先死。
  //    ⚠️ 但 4.0 的表里没有 prio ⇒ 这条第二维现在**是空的**，实际只有 topic 一维；
  //      老库（3.0）有这一列时才生效。别把这里读成"已经能分优先级了"。
  const prio = (r) => (r.prio == null ? -1 : Number(r.prio))
  rows.sort((a, b) => (rank(a.topic) - rank(b.topic)) || (prio(b) - prio(a)))

  // ⚠️ 3.1：标题可以覆盖。多个 agent 共存时，「## 我该怎么做」这句话对谁都成立，
  //    但读的人分不清这是谁的规矩 —— 调用方给 title 就用它的（例如「## 我该怎么做（codex）」）。
  const title = titleOverride || (which === 'user' ? addressTemplate('## 关于{user}') : '## 我该怎么做')
  const lines = [title]
  const droppedIds = []
  let used = title.length
  let kept = 0
  for (const r of rows) {
    const line = `- [${r.topic}] ${r.content}`
    // 超了就跳过这条，试试下一条（**不整段截断**：截半句的红线比没有更危险）
    if (used + line.length + 1 > cap) { droppedIds.push(Number(r.id)); continue }
    lines.push(line)
    used += line.length + 1
    kept++
  }
  // ⭐ 2026-11-18：**需要的总字数 vs 上限**也一起回。
  //    `dropped>0` 只说明「有东西被跳过」，但不说明「是排序没排好」还是「根本装不下」——
  //    这两个得分开看：overflow=0 却 still dropped ⇒ 排序/规则问题；
  //    overflow>0 ⇒ 容量问题，改排序只能决定谁先死，救不回来。
  const needed = rows.reduce((n, r) => n + (`- [${r.topic}] ${r.content}`).length + 1, title.length)
  return {
    text: lines.join('\n'), chars: used, cap, kept,
    dropped: rows.length - kept,
    needed, overflow: Math.max(0, needed - cap),
    droppedIds: withIds ? droppedIds : undefined,
  }
}

/** 统计（给状态页/体检用） */
export function stats(which, agentId = DEFAULT_AGENT) {
  const db = open(which, agentId)
  const all = db.prepare(`SELECT COUNT(*) c FROM memos`).get().c
  const act = db.prepare(`SELECT COUNT(*) c FROM memos WHERE status='active'`).get().c
  return { total: all, active: act, superseded: all - act }
}

// ─────────────── 每个 agent 自己的注入预算（2026-11-18） ───────────────
//
// ⭐ 用户定：「预算跟现在的 8000 统一，能自定义」。
//
// 口径（照架构文档 3 节「每个 Agent 设固定预算」）：
//   · **默认 8000**，跟当前全局那条一致 —— 不设就是跟以前一样，不会因为这次改动
//     让任何人的注入突然变多变少；
//   · **每个 agent 一份**，存在它自己的永久层库里（`settings` 表），换库/换机器跟着它走；
//   · 可自定义：给了就用给的，没给就用 8000；给 0/负数/垃圾 ⇒ 拒（不能拿它当"关掉注入"的暗号，
//     要关注入请用 inject_kind，那是另一件事）。
//
// ⚠️ 为什么不写进主库的 items 或者控制面：这是「这个 agent 自己的设置」，
//    主人跟人设卡是同一个。放进别人的库，就变成"谁都能改我的预算"。
// ⚠️ 为什么不直接用环境变量：环境变量是**整个进程**的，多 agent 共用一个后端进程时，
//    一个变量只能表达一个值 —— 那正好是"分库预算"要解决的反面。

/** 默认注入预算（字符）—— 跟全局那条报警线同值，别处不许再写第二个 8000 */
export const DEFAULT_AGENT_BUDGET = 8000

/** 预算的合法范围。上限防手滑（比如多打一个 0），下限防"等于没给" */
export const BUDGET_MIN = 500
export const BUDGET_MAX = 200000

/**
 * 这个 agent 的注入预算。没设过 ⇒ 默认 8000。
 * @returns {{chars:number, source:'custom'|'default', defaultChars:number, updatedAt:number|null}}
 */
export function getInjectBudget(agentId = DEFAULT_AGENT) {
  const db = open('agent', agentId)
  let row = null
  try { row = db.prepare(`SELECT value, updated_at FROM settings WHERE key='inject_budget_chars'`).get() } catch { row = null }
  if (!row) {
    return { chars: DEFAULT_AGENT_BUDGET, source: 'default', defaultChars: DEFAULT_AGENT_BUDGET, updatedAt: null }
  }
  const n = Number(row.value)
  // ⚠️ 库里被人手改坏了也要能起服务：读不出合理值就当没设，**不抛**
  //    （预算读错最多让注入多几条，抛出去会让整个 /inject 死掉）
  if (!Number.isFinite(n) || n < BUDGET_MIN || n > BUDGET_MAX) {
    return { chars: DEFAULT_AGENT_BUDGET, source: 'default', defaultChars: DEFAULT_AGENT_BUDGET, updatedAt: Number(row.updated_at) || null }
  }
  return { chars: n, source: 'custom', defaultChars: DEFAULT_AGENT_BUDGET, updatedAt: Number(row.updated_at) || null }
}

/**
 * 设这个 agent 的注入预算。
 * @param {number|string} chars 要设成多少（500..200000）
 * @returns {{ok:true, chars:number, previous:number}} 或抛（参数不合法）
 */
export function setInjectBudget(agentId = DEFAULT_AGENT, chars) {
  const n = Number(chars)
  if (!Number.isFinite(n)) throw new Error(`预算要是数字，收到 ${JSON.stringify(chars)}`)
  if (!Number.isInteger(n)) throw new Error(`预算要整数，收到 ${JSON.stringify(chars)}`)
  if (n < BUDGET_MIN) throw new Error(`预算太小：${n}（下限 ${BUDGET_MIN} —— 再小就等于关掉注入了，那该用 inject_kind 表达）`)
  if (n > BUDGET_MAX) throw new Error(`预算太大：${n}（上限 ${BUDGET_MAX}，防手滑多打一个 0）`)
  const db = open('agent', agentId)
  const prev = getInjectBudget(agentId).chars
  db.prepare(`
    INSERT INTO settings (key, value, updated_at) VALUES ('inject_budget_chars', ?, ?)
    ON CONFLICT(key) DO UPDATE SET value=excluded.value, updated_at=excluded.updated_at
  `).run(String(n), Date.now())
  return { ok: true, chars: n, previous: prev }
}

/** 清掉自定义预算，回到默认 8000 */
export function clearInjectBudget(agentId = DEFAULT_AGENT) {
  const db = open('agent', agentId)
  const prev = getInjectBudget(agentId).chars
  db.prepare(`DELETE FROM settings WHERE key='inject_budget_chars'`).run()
  return { ok: true, chars: DEFAULT_AGENT_BUDGET, previous: prev }
}

export default {
  open, closeAll, save, find, list, supersede, renderInject, stats,
  update, versions, restore, budgetReport, bucketCap,
  getInjectBudget, setInjectBudget, clearInjectBudget, DEFAULT_AGENT_BUDGET,
}