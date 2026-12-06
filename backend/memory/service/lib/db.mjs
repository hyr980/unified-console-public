// 存储层：node:sqlite（Node 22 内置，零依赖）
// 四张表：items（条目）/ vectors（向量）/ heat（记忆强度）/ events（事件流水）
import { DatabaseSync } from 'node:sqlite'
import { existsSync, mkdirSync } from 'node:fs'
import { dirname } from 'node:path'
import { createHash } from 'node:crypto'
import { dbPath as dbPathDefault } from './paths.mjs'

const DEFAULT_DB = null   // 由 paths.mjs 决定

let _db = null

// ⚠️ 2026-11-02 导出：交接库（handover.db）要复用**完全同一套表结构**，
//    否则搬过去之后 items 的列对不上，读写会一个字段一个字段地出问题。
//    「同一套 SCHEMA」是分库能安全落地的前提，不是偷懒。
export const SCHEMA = `
CREATE TABLE IF NOT EXISTS items (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  rel         TEXT NOT NULL UNIQUE,      -- 稳定标识（迁移来源的路径）
  title       TEXT NOT NULL,
  category    TEXT NOT NULL,
  tag         TEXT,                       -- 常规 / 历史
  mtime       TEXT,                       -- 条目日期（YYYY-MM-DD）
  aliases     TEXT,                       -- JSON 数组：现象别名
  summary     TEXT,                       -- 一句话摘要（检索时露出的就是它）
  body        TEXT,                       -- 正文（Markdown，可长）
  keywords    TEXT,                       -- JSON 数组：自动提取的关键词
  status      TEXT NOT NULL DEFAULT 'active',  -- active / superseded / archived
  version     INTEGER NOT NULL DEFAULT 1,
  source      TEXT,                       -- 手工 / 子代理 / 自动提炼 / 迁移
  summary_head TEXT,                      -- 摘要头：检索第一层只露这一句（完整摘要在 summary）
  verified_at INTEGER,                    -- 最后一次「我核过它还算数」的时间戳(ms)；没有＝没核过
  file_mtime  INTEGER,                    -- 记忆文件的最后修改时间（**文件系统给的**，用户要求时间表读文件）
  file_atime  INTEGER,                    -- 文件系统的最后读取（⚠️ 任何工具 stat 一下就会刷，不能当"我读过"）
  file_path   TEXT,                       -- 上面两个时间取自哪个文件
  read_at     INTEGER,                    -- ⭐ 真正的「最后读取日期」：后端把**正文**交出去时才更新
  read_count  INTEGER DEFAULT 0,          -- 正文被读了几次
  indexed_at  INTEGER NOT NULL,
  -- ⭐ 4.0 作者字段（见下面 NEW_COLUMNS 里那段说明）。
  --    ⚠️ 新库要在 CREATE 里就有，只加到 NEW_COLUMNS 会让新库缺列 —— 2026-11-02 踩过一次。
  author_id   TEXT,                       -- 谁写的（稳定 agent ID：fish / codex / antigravity）
  author_name TEXT                        -- 写那一刻的显示名（历史留痕，昵称改了不回溯）
);

CREATE TABLE IF NOT EXISTS vectors (
  item_id     INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  dim         INTEGER NOT NULL,
  vec         BLOB NOT NULL,              -- Float32Array 的原始字节
  -- ⭐ 2026-11-15 加 text_hash：这条向量是按哪一版文本算的（sha256 前 16 位）。
  --    没有它就查不出「正文改了、向量还是旧的」—— 检索照样有结果，只是按旧语义找的。
  text_hash   TEXT
);

CREATE TABLE IF NOT EXISTS heat (
  item_id     INTEGER PRIMARY KEY REFERENCES items(id) ON DELETE CASCADE,
  stability   REAL NOT NULL DEFAULT 0,    -- FSRS 的记忆强度
  difficulty  REAL NOT NULL DEFAULT 0,    -- FSRS 的难度
  last_review INTEGER,                    -- 上次被召回的时间戳（ms）
  review_cnt  INTEGER NOT NULL DEFAULT 0, -- 被召回次数
  hits        INTEGER NOT NULL DEFAULT 0, -- 召回后确实被用到的次数
  -- ⭐ 2026-11-01 加：D1/D4 用的「被看见」三字段（**里程口径**，不是墙钟）
  seen_uptime_ms    INTEGER,              -- 上次被看见时的里程读数（对应 service.uptime_total_ms）
  last_seen_session TEXT,                 -- 上次被看见发生在哪场会话
  last_seen_depth   INTEGER               -- 该次看见的深度：1=标题 / 2=摘要 / 3=正文（0=未看见，不记）
);

CREATE TABLE IF NOT EXISTS events (
  id       INTEGER PRIMARY KEY AUTOINCREMENT,
  ts       INTEGER NOT NULL,
  type     TEXT NOT NULL,                 -- recall / save / observe / decay ...
  payload  TEXT                           -- JSON
);

-- 附件：文件存在 data/attachments/<item_id>/ 里，库里只登记元数据
CREATE TABLE IF NOT EXISTS attachments (
  id        INTEGER PRIMARY KEY AUTOINCREMENT,
  item_id   INTEGER NOT NULL REFERENCES items(id) ON DELETE CASCADE,
  filename  TEXT NOT NULL,                -- 存储用的安全文件名
  orig_name TEXT,                         -- 原始文件名（人认得出来的那个）
  caption   TEXT,                         -- 说明：这是什么、干什么用
  mime      TEXT,                         -- 后缀（不带点）
  size      INTEGER,                      -- 字节
  sha256    TEXT,
  added_at  INTEGER,
  UNIQUE(item_id, filename)
);

-- 类目：每个类目一个**稳定编号**（用户 2026-10-31 定：光看条目编号不知道是哪类，
-- 要能「id + 类目编号」一眼定位；编号一旦定了不许重排，新类目往后加）
CREATE TABLE IF NOT EXISTS categories (
  seq         INTEGER PRIMARY KEY,      -- 01, 02 … 稳定不变
  name        TEXT NOT NULL UNIQUE,     -- 类目全名（含反斜杠的子类目，如 交接\my-project）
  description TEXT,                     -- 「这个类装什么」——从 2.0 的 _说明.md 继承
  created_at  INTEGER
);

CREATE INDEX IF NOT EXISTS idx_items_cat ON items(category);
CREATE INDEX IF NOT EXISTS idx_heat_review ON heat(last_review);
CREATE INDEX IF NOT EXISTS idx_events_ts ON events(ts);
CREATE INDEX IF NOT EXISTS idx_attach_item ON attachments(item_id);

-- ⭐ 2026-11-01 新增：全局单行状态（「行驶里程表」，见说明书 4.1）
CREATE TABLE IF NOT EXISTS service (
  id               INTEGER PRIMARY KEY CHECK (id = 1),
  first_started_at INTEGER NOT NULL,             -- 里程表起点（第一次正式启动：2026-09-26）
  uptime_total_ms  INTEGER NOT NULL DEFAULT 0,   -- 累计里程（后端在跑才涨）
  started_at       INTEGER,                      -- 本次启动时刻（ms），用于算本次涨了多少
  last_beat_at     INTEGER                       -- 最后心跳（每 60 秒写；被强杀后靠它补算崩溃段）
);

-- ⭐ 2026-11-01 新增：会话台账（有效里程 = 各会话时长之和，见说明书 4.1.1）
CREATE TABLE IF NOT EXISTS sessions (
  id              TEXT PRIMARY KEY,              -- 会话 id（来自宿主）
  started_at      INTEGER NOT NULL,              -- 墙钟起点（ms）
  ended_at        INTEGER,                       -- 墙钟终点（ms），进行中为 NULL
  uptime_at_start INTEGER,                       -- 开始时的里程读数
  uptime_at_end   INTEGER,                       -- 结束时的里程读数
  source          TEXT                           -- 来源：host / manual / test
);
CREATE INDEX IF NOT EXISTS idx_sessions_start ON sessions(started_at);
`

export function open(dbPath) {
  if (!dbPath) dbPath = dbPathDefault()
  if (_db) return _db
  const dir = dirname(dbPath)
  if (!existsSync(dir)) mkdirSync(dir, { recursive: true })
  _db = new DatabaseSync(dbPath)
  _db.exec('PRAGMA journal_mode = WAL')
  _db.exec('PRAGMA foreign_keys = ON')
  // 2026-11-01 第 0 步：并发写前置。SQLite 官方文档：busy_timeout 参数 <= 0 会
  // **关掉所有 busy handler**（不是「等 0 毫秒」），所以必须给正数，否则并发写立刻 SQLITE_BUSY。
  _db.exec('PRAGMA busy_timeout = 5000')
  _db.exec(SCHEMA)
  migrate(_db)
  return _db
}

/** 老库升级：SQLite 的 ALTER TABLE 只支持加列，所以逐列检查后补 */
const NEW_COLUMNS = [
  ['summary', 'TEXT'],
  ['body', 'TEXT'],
  ['keywords', 'TEXT'],
  ["status", "TEXT NOT NULL DEFAULT 'active'"],
  ['version', 'INTEGER NOT NULL DEFAULT 1'],
  ['source', 'TEXT'],
  // 2026-10-31 加：摘要头（检索第一层只露这一句）＋ 时间表（用户定的：后端去读文件的修改/读取时间）
  ['summary_head', 'TEXT'],
  ['verified_at', 'INTEGER'],
  ['file_mtime', 'INTEGER'],   // 记忆文件的最后修改时间（文件系统给的，不是库里编的）
  ['file_atime', 'INTEGER'],   // 文件系统层面的最后读取（⚠️ 任何工具碰一下都会变，不可信，别拿它当"我读过"）
  ['file_path', 'TEXT'],       // 上面两个时间是哪个文件上的
  // ⭐ 真正的「最后读取日期」：只有后端把**正文**交出去时才更新（查列表、看卡片都不算）
  ['read_at', 'INTEGER'],
  ['read_count', 'INTEGER'],
  // ⭐ 双轨 × 双层（2026-10-31 用户定：照 dsh-memento 的做法改）
  //    track: user=关于用户这个人 / agent=关于世界和机器
  //    scope: user-global=跨工作区成立 / workspace=只在某个工作区成立
  ['track', "TEXT NOT NULL DEFAULT 'agent'"],
  ['scope', "TEXT NOT NULL DEFAULT 'user-global'"],
  ['workspace_key', 'TEXT'],   // scope=workspace 时，这条属于哪个工作区（规范化绝对路径）
  ['agent_key', "TEXT NOT NULL DEFAULT ''"],  // ''=共享；否则绑某个 agentPreset（照 memento 的语义）
  // ⭐ 域（2026-10-31 用户定：「交接单独建一个类目…所有交接单独建索引，不要跟记忆的混一起」）
  //    memory   = 记忆（稳定知识，检索主体）
  //    handover = 交接（每天的流水账，2.0 那边还在写，价值随时间衰减）
  //    ⇒ 检索默认只查 memory；交接要显式要。索引与导出也各出一份，互不混排。
  ['domain', "TEXT NOT NULL DEFAULT 'memory'"],
  // ⭐ 2026-11-01 第 1 步（记忆库 3.0 施工）：D1–D5 需要的两个字段
  //    importance: 1–5；D3 用它（<=2 才允许再衰减），也进注入打分
  //    tier: dynamic / buffer / hot / cold —— 层间流动只改这个值，不搬数据
  ['importance', 'INTEGER NOT NULL DEFAULT 3'],
  ['tier', "TEXT NOT NULL DEFAULT 'dynamic'"],
  // ⚠️⚠️ 2026-11-02 补漏（建交接库时实撞）：这四列是**当初用脚本直接 ALTER 加到主库的**，
  //    既没进 SCHEMA、也没进这份升级清单 ⇒ **任何新建的库都造不出它们**，
  //    于是「按 SCHEMA 建一个新库再把条目搬过去」会在插入时炸
  //    `table items has no column named inject_kind`（本次就是）。
  //    教训：加列只能走这一份清单，不许再写临时脚本 ALTER —— 否则新库永远缺列。
  //    这四列是「放进哪一层」的核心字段（3.0 分层全靠它们），缺了新库等于废掉。
  ['inject_kind', "TEXT NOT NULL DEFAULT 'none'"],
  ['origin', 'TEXT'],
  ['section', 'TEXT'],
  ['pinned', 'INTEGER NOT NULL DEFAULT 0'],
  // ⭐ 2026-11-02 用户定：竞争档改成「有格式的短条目」，多两列
  //    event_kind: 事件类别（受控枚举 rule/pitfall/fact/todo/work/said，见 lib/pool.mjs）
  //    event_at:   进入时间（写入那一刻，后端填，不让人填）
  //    ⚠️ 故意不给 DEFAULT：存量 1732 条就该是 NULL = "这条没有新格式"，
  //       检索默认只认 event_kind 非空的（存量要显式带 legacy=1 才看得到）。
  ['event_kind', 'TEXT'],
  ['event_at', 'INTEGER'],
  // ⭐⭐ 4.0（2026-11-17）：作者字段 —— 「这条是谁写的」，与 source 分开。
  //    ⚠️ 为什么必须另加，不能拿现成的两列顶：
  //      · source：存的是**来源类型**（迁移／api／pool／填表:cli …），实测活跃 2554 条里
  //        655 是 pool、619 是迁移、600 是 digest —— 它是"从哪条路进来的"，不是"谁命名的"。
  //      · agent_key：本意是「''＝共享；否则绑某个 agentPreset」，实测 3870/3874 是空串，
  //        而且它的语义是"这条**属于**谁"（可见性），不是"谁**写的**"。
  //      ⇒ 4.0 要的是「多个 agent 一起写、事后翻账分得清」，那是一个独立的作者维度。
  //    架构 §3 定的口径：作者 ID 稳定（fish/codex/antigravity），显示名可跟着昵称变，
  //    所以**两者都存**：author_id 是判据，author_name 是当时那一刻的显示名（历史留痕）。
  //    ⚠️ 存量条目一律 NULL = "3.0 时代的，没有作者记录"，不是"作者不详"要补猜；
  //       迁移时 3.0 搬来的统一署 fish／维护 Agent（架构 §3），那条在迁移脚本里做，不在这里猜测。
  ['author_id', 'TEXT'],
  ['author_name', 'TEXT'],
]

// 2026-11-01 加：heat 表的新列（老库也要能补上，所以单独一份清单）
const NEW_HEAT_COLUMNS = [
  ['seen_uptime_ms', 'INTEGER'],
  ['last_seen_session', 'TEXT'],
  ['last_seen_depth', 'INTEGER'],
  // ⭐ 2026-11-01 定稿：沉降用「热度」这一个数 —— 指数衰减 + 命中回血。
  //    （FSRS 那套 stability/difficulty 是给闪卡测试效应标定的，读一遍远没那么强，
  //     实测看一次正文 S 会从 2.3 天涨到 59 天，所以不用它做判据；
  //     字段留在表里不吃亏，将来要换模型再说。）
  //    ⚠️ 故意**不给 DEFAULT**：带 DEFAULT 的加列会把老行一次全填成同一个值，
  //    initSeen 就分不出「这条还没定过初值」，配置换协议时要重排也做不了。
  ['heat_pct', 'REAL'],
]

// 2026-11-15 加：vectors 表的新列（老库也要能补上）
const NEW_VECTOR_COLUMNS = [
  // ⭐ text_hash：这条向量是按哪一版索引文本算的。没有它，正文改了而向量没跟上时
  //    检索照样返回结果、只是按旧语义找的 —— 静默错误，最难发现。
  //    ⚠️ 故意不给 DEFAULT：NULL ＝「不知道按哪版算的（加列前的老数据）」，
  //       体检时应该能把它跟"算过但过期"分开报。
  ['text_hash', 'TEXT'],
]
export function migrate(db) {
  // 2026-11-01 通用化：原来只处理 items，heat 的新列永远加不上（老库会缺列）。
  const added = []
  const ensure = (table, cols) => {
    const have = new Set(db.prepare(`PRAGMA table_info(${table})`).all().map(r => r.name))
    for (const [name, type] of cols) {
      if (!have.has(name)) {
        db.exec(`ALTER TABLE ${table} ADD COLUMN ${name} ${type}`)
        added.push(`${table}.${name}`)
      }
    }
  }
  ensure('items', NEW_COLUMNS)
  ensure('heat', NEW_HEAT_COLUMNS)
  ensure('vectors', NEW_VECTOR_COLUMNS)
  return added
}

export function close() {
  if (_db) { try { _db.close() } catch {} _db = null }
}

/** 向量 ↔ BLOB */
export function vecToBlob(v) { return Buffer.from(v.buffer, v.byteOffset, v.byteLength) }
export function blobToVec(b) {
  // node:sqlite 返回 Uint8Array；复制到对齐的 ArrayBuffer 再当 Float32Array 读
  const copy = new Uint8Array(b.length)
  copy.set(b)
  return new Float32Array(copy.buffer)
}

/**
 * 索引文本的指纹（sha256 前 16 位）—— 记在 vectors.text_hash 上。
 *
 * 为什么这么短就够：它只用来判「跟算向量时那版是否一致」，不是安全用途。
 * 16 位十六进制＝64 bit，本库几千条撞车概率可忽略。
 * ⚠️ 必须与算向量时**同一段文本**（indexText 的输出），否则永远是"不一致"。
 */
export function hashIndexText(text) {
  return createHash('sha256').update(String(text ?? ''), 'utf8').digest('hex').slice(0, 16)
}

/** 插/更新一条条目，返回 item id（新增字段都可选，不传就保持原值/默认） */
export function upsertItem(db, it) {
  const { rel, title, category, tag, mtime, aliases, summary, summaryHead, body, keywords, source, status, verifiedAt, origin, domain,
          track, scope, section, injectKind, tier, authorId, authorName } = it
  // ⭐⭐ 乐观锁（2026-11-18）：`expectedVersion` 给了就拼进 WHERE —— **检查和写入是同一条 SQL**。
  //
  // ⚠️⚠️ 为什么不能"先 SELECT 比版本、再 UPDATE"（我第一版就是这么写的，被并发测试当场抓破）：
  //    两个请求都读到 v1、都通过检查、然后**都写成功**（实测 200/200，两笔都落库）——
  //    因为 node 的 sqlite 是同步的，但两个 HTTP 请求的"读 → 写"之间仍然会交错。
  //    这把锁要挡的正是这件事，而"先查后写"在并发下等于没锁。
  //    ⇒ 把版本条件放进 UPDATE 的 WHERE，让数据库自己保证原子：
  //      条件不满足 ⇒ `changes === 0` ⇒ 调用方知道这版已经过期了。
  //    ⚠️ 这里**不抛异常**（抛了就分不清"没匹配"和"数据库出错"）：
  //      返回 `changes` 让 editItem 去判，判据落在"几行被改了"这个事实上。
  const expectV = (it.expectedVersion === undefined || it.expectedVersion === null)
    ? null : Number(it.expectedVersion)
  // ⭐ 五字段透传（2026-10-31 加，堵交接里的 A-1）：track／scope／pinned／section／inject_kind
  //    原先五列库里都有、检索与注入也在按它们过滤，但写入路径压根不传 ⇒ 新条目一律落默认值。
  //    pinned 列是 INTEGER，调用方可能传布尔 ⇒ 这里统一转 0／1；null＝这次没传＝保持原值。
  //
  // ⚠️⚠️ 2026-11-09 补 tier（第六个漏网的）：`/buffer/digested` 一直在传
  //    `tier: keep==='rule' ? 'dynamic' : 'hot'`，但 upsertItem **根本不认这个字段、
  //    也不写这一列** ⇒ 消化出来的"静态层成品"全部落列默认值 `dynamic`。
  //    实测：127 条新写条目 100% 是 tier='dynamic'（本该 event→hot）。
  //    危害不致命但真实：① 检索加权 BOOST 给 dynamic 1.0 而非 hot 0.9（排序偏高）；
  //    ② lifecycle.scan 得一条条把它们从 dynamic 挪到 hot，而 runCap=6/次 ⇒ 要跑 20 多轮。
  //    ⇒ 现在 tier 也走 COALESCE 透传，null/undefined＝没传＝保持原值。
  const tierVal = (tier === undefined || tier === null || tier === '') ? null : String(tier)
  const pinned = (it.pinned === undefined || it.pinned === null) ? null : (it.pinned ? 1 : 0)
  const now = Date.now()
  // ⚠️ 约定：null/undefined =「这次没传，保持库里原值」。
  // 曾经写成 JSON.stringify(aliases || []) —— 没传就落 '[]'，把别名抹干净（2026-10-31 实测踩过）。
  const aliasesJson = (aliases === undefined || aliases === null) ? null : JSON.stringify(aliases)
  const keywordsJson = keywords ? JSON.stringify(keywords) : null
  const row = db.prepare('SELECT id FROM items WHERE rel = ?').get(rel)
  if (row) {
    // 更新：所有可选字段一律 COALESCE(新值, 原值)；只有真传了才改
    //
    // ⚠️ 带 `expectedVersion` 时，版本条件进 WHERE（见上面那段说明）——
    //    没匹配上行数就是 0，调用方据此判"这版过期了"，不是靠回读比较。
    const where = expectV === null ? 'WHERE id=?' : 'WHERE id=? AND version=?'
    const params = [title, category, tag ?? null, mtime ?? null, aliasesJson, now,
      summary ?? null, summaryHead ?? null, body ?? null, keywordsJson,
      status ?? null, source ?? null, verifiedAt ?? null, origin ?? null, domain ?? null,
      track ?? null, scope ?? null, pinned, section ?? null, injectKind ?? null,
      tierVal, row.id]
    if (expectV !== null) params.push(expectV)
    const info = db.prepare(`UPDATE items SET title=?, category=?,
                tag=COALESCE(?, tag), mtime=COALESCE(?, mtime),
                aliases=COALESCE(?, aliases), indexed_at=?,
                summary=COALESCE(?, summary), summary_head=COALESCE(?, summary_head),
                body=COALESCE(?, body), keywords=COALESCE(?, keywords),
                status=COALESCE(?, status), source=COALESCE(?, source),
                verified_at=COALESCE(?, verified_at), origin=COALESCE(?, origin),
                domain=COALESCE(?, domain),
                track=COALESCE(?, track), scope=COALESCE(?, scope),
                pinned=COALESCE(?, pinned), section=COALESCE(?, section),
                inject_kind=COALESCE(?, inject_kind), tier=COALESCE(?, tier),
                version=version+1 ${where}`)
      .run(...params)
    // ⚠️⚠️ 返回值契约**不许改**：这个函数一直被当成"给我 id"用的
    //    （`items.mjs` 里 `const id = upsertItem(...)`、`import-pool.mjs` 同样）。
    //    所以 `changes` 走**出参**，不从返回值里挤 —— 我第一版直接返回 `row` 对象，
    //    等于把两个调用方的 id 变成 `[object Object]`。
    if (it.__result && typeof it.__result === 'object') {
      it.__result.changes = Number(info.changes)
    }
    return row.id
  }
  const info = db.prepare(`INSERT INTO items (rel,title,category,tag,mtime,aliases,indexed_at,
                           summary,summary_head,body,keywords,status,source,verified_at,origin,domain,
                           track,scope,pinned,section,inject_kind,tier,author_id,author_name)
                           VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)`)
    .run(rel, title, category, tag ?? null, mtime ?? null, aliasesJson ?? '[]', now,
         summary ?? null, summaryHead ?? null, body ?? null, keywordsJson,
         status || 'active', source ?? null, verifiedAt ?? null, origin ?? null, domain ?? 'memory',
         track || 'agent', scope || 'user-global', pinned ?? 0, section ?? null, injectKind || 'none',
         tierVal || 'dynamic',
         // ⚠️ 只在新写入时落作者。更新分支**故意不动**这两列 ——
         //    "改写"是另一件事，记在 audit.actor 里；把署名改成"最后改的人"
         //    会让原作者消失，历史就追不回来了。
         (authorId === undefined || authorId === null || authorId === '') ? null : String(authorId),
         (authorName === undefined || authorName === null) ? null : String(authorName))
  return Number(info.lastInsertRowid)
}

/**
 * 写/覆盖一条向量。
 * @param textHash 可选：这条向量按哪一版索引文本算的（sha256 前 16 位）。
 *   ⚠️ 不传就保持库里原值（COALESCE 语义），**不会**把已有的 hash 抹成 NULL。
 *   换代时（文本真的变了）必须传新的，否则体检会继续把这条当"跟上版本"。
 */
export function putVector(db, itemId, vec, textHash = null) {
  const blob = vecToBlob(vec)
  const exists = db.prepare('SELECT item_id FROM vectors WHERE item_id = ?').get(itemId)
  if (exists) {
    db.prepare('UPDATE vectors SET dim=?, vec=?, text_hash=COALESCE(?, text_hash) WHERE item_id=?')
      .run(vec.length, blob, textHash, itemId)
  } else {
    db.prepare('INSERT INTO vectors (item_id,dim,vec,text_hash) VALUES (?,?,?,?)')
      .run(itemId, vec.length, blob, textHash)
  }
}

export function ensureHeat(db, itemId, { heatPct = null, now = null } = {}) {
  const r = db.prepare('SELECT item_id FROM heat WHERE item_id = ?').get(itemId)
  if (!r) {
    // ⚠️ 2026-11-03 修：原来只 `INSERT INTO heat (item_id)`，heat_pct 留 NULL。
    //    而所有判热度的地方都写 `COALESCE(h.heat_pct, 0)` ⇒ NULL 被当 0 分，
    //    新写入的条目**立刻满足「热度<30」**，被当成缓冲区里的待消化垃圾（实测踩到）。
    //      · 检索排序：永远垫底
    //      · 缓冲区统计：刚写的条目算"凉透了"
    //    ⇒ 新建 heat 行时就把起点热度写进去。
    const pct = heatPct == null ? 100 : Number(heatPct)
    db.prepare('INSERT INTO heat (item_id, heat_pct, last_review) VALUES (?, ?, ?)')
      .run(itemId, pct, now == null ? Date.now() : Number(now))
  }
}

export function logEvent(db, type, payload) {
  db.prepare('INSERT INTO events (ts,type,payload) VALUES (?,?,?)').run(Date.now(), type, JSON.stringify(payload ?? null))
}

/**
 * 当前请求的「谁在调用」。
 *
 * ⭐ 2026-11-02 用户要求：他在 CLI 里要能看到我这一天调了什么。
 * 设计要点（**判据由程序定，不由我申报**）：
 *   · 默认 `agent`  —— 我（插件/脚本/HTTP）调用时什么都不用说，自动记成我
 *   · 只有 CLI 会主动带 `x-mem3-who: user` 头 —— 那是用户在敲
 * 为什么反过来（默认 agent 而不是默认 user）：
 *   我要是想隐瞒，得**主动伪造 CLI 的请求头**；比"让我自己填 who=user"难得多，
 *   也不会顺手发生。（原先设想的 `who` 参数由我自己填 —— 那等于自述，已否掉。）
 */
let _who = 'agent'
export function setWho(who) { _who = who === 'user' ? 'user' : 'agent' }
export function getWho() { return _who }

/** 带 who 的写流水（新代码用这个；logEvent 保留给不关心来源的场合） */
export function logEventAs(db, type, payload) {
  logEvent(db, type, { ...(payload || {}), who: _who })
}

export function stats(db) {
  const items = db.prepare('SELECT COUNT(*) AS n FROM items').get().n
  const vecs = db.prepare('SELECT COUNT(*) AS n FROM vectors').get().n
  const cats = db.prepare('SELECT COUNT(DISTINCT category) AS n FROM items').get().n
  // ⭐ 补充状态分档：导出/检索都只算非归档的，报总数不给归档数会让人对不上账
  const archived = db.prepare("SELECT COUNT(*) AS n FROM items WHERE status = 'archived'").get().n
  const superseded = db.prepare("SELECT COUNT(*) AS n FROM items WHERE status = 'superseded'").get().n
  // ⭐ 再分域（用户 2026-10-31：交接独立成域）—— 导出口径是「非归档的某一域」
  const handover = db.prepare("SELECT COUNT(*) AS n FROM items WHERE COALESCE(domain,'memory')='handover'").get().n
  const memArchived = db.prepare("SELECT COUNT(*) AS n FROM items WHERE status='archived' AND COALESCE(domain,'memory')='memory'").get().n
  return {
    items, vectors: vecs, categories: cats, archived, superseded, active: items - archived,
    handover,
    memory: items - handover,
    // 导出 memory 域时的对账数（非归档的记忆条目）—— 测试与外部核对都用这个
    memoryActive: items - handover - memArchived,
  }
}
