// 竞争档：专门用来**写 / 读 / 搜**那一池短期记忆（2026-11-02 用户定）
//
// 为什么要单独一支：
//   旧的 `/tree?path=dynamic/compete` 只是个视图，它的 where 是
//   `inject_kind='index' AND tier='dynamic'` —— 实测全库 1732 条里只有人设卡是 always，
//   其余 1731 条全是 inject_kind='none' ⇒ 那个目录**恒为空**（2026-11-02 实测 total:0）。
//   而 `/write` 那套只认 text/title/category，**没有工作区、没有事件类别**，填出来的还是自由文本。
//   所以竞争档需要一条自己的入口，把「进池子必须带的格子」在写入这一刻校验掉。
//
// 用户 2026-11-02 定的规矩（照抄，别改口径）：
//   ① 进竞争档必须有格式：工作区来源、事件类别、进入时间、正文。
//      进入时间由后端自动填（不是人填，所以**不占"必填格"**）。
//   ② 工作区来源与事件类别**两格都要有值**；跨工作区通用的经验填「通用」。
//   ③ 竞争档**不写标题**，只有正文。标题是摘要，摘要该去静态层。
//   ④ 一条只写一件事：要写第二件事就再提交一条。
//   ⑤ 检索：按「工作区＋事件类别」过滤，**按进入时间倒序**（新的在前）；
//      热度不参与排名，只决定「会不会沉进缓冲区（<30%）」、沉下去就搜不到了。
//      不用语义向量（短期记忆有明确归属，向量反而把不相干的捞进来）。
//   ⑥ 事件类别六种，是**受控枚举**，写别的值直接拒（不然迟早长出同义词）：
//      rule 规则 / pitfall 坑 / fact 事实 / todo 待办 / work 干活 / said 他说过的话
//      判据：下次照着做=rule，下次别这么做=pitfall，下次要去查=fact，
//            下次接着做=todo，只是留个痕=work，他确实说过这句=said
//
// ⚠️ 跟存量分开：老的 1732 条没有 event_kind（2.0 搬进来的），
//    默认搜不到它们（`event_kind IS NOT NULL`）。要看存量带 legacy=1。
//    这样「以后进池子的」和「以前塞进来的」不会混在一张单子里。

// ⚠️ 循环依赖检查：lifecycle.mjs 不 import pool.mjs（它只碰 items/heat/events），
//    所以这里 import 它不会成环。
import * as lifecycle from './protocol/lifecycle.mjs'
import { parseDateIntent, rangeToEpoch } from './dateintent.mjs'

/** 事件类别：代码 → 中文名。**顺序就是展示顺序** */
export const EVENT_KINDS = {
  rule: '规则',
  pitfall: '坑',
  fact: '事实',
  todo: '待办',
  work: '干活',
  said: '他说过的话',
}

/** 中文名 → 代码（允许直接传中文，也允许传代码） */
export const KIND_BY_LABEL = Object.fromEntries(
  Object.entries(EVENT_KINDS).map(([code, label]) => [label, code]),
)

/** 跨工作区通用的那一格 */
export const WS_ANY = '通用'

/**
 * 竞争档「被搜到」一次加多少热度（2026-11-03）。
 * ⚠️ 别改成 lifecycle 默认那套「补满到 100」：池子初值 40~90 是按工作区拉开的，
 *    补满等于一次抹平组内区分度。3 点 ≈ 半衰期(90有效小时)下往回拉 ~3.9 有效小时。
 *    这个数是起点，跑几天看分布再定，**不是定论**。
 */
export const POOL_HEAL_DELTA = 3

/**
 * 新写入的池子条目，heat_pct 起点（2026-11-03 加）。
 *
 * ⚠️ 为什么必须有这张表：`poolSearch` 的排序是 `COALESCE(h.heat_pct, 0) DESC`，
 *    而在此之前 `poolWrite` 只往 items 插、**不建 heat 行** ⇒ 新条目 COALESCE 成 0 分，
 *    在池子里永远排最末（实测 #3095 排 2458/2458）。这跟「刚记的该先被看见」正相反。
 * 口径与 2026-11-03 上午给存量做初值的那套一致（同一张工作区表），不另起一套。
 * 表里没有的工作区落 POOL_INIT_FALLBACK（中间偏低，不至于一进来就压住主工作区）。
 */
export const POOL_INIT_PCT = {
  // ⚠️ 这是一张**可覆盖的业务权重表**，不是路径依赖。
  //    发行版留通用条目；每台机器可把自己的工作区加进去（或用 POOL_INIT_PCT 环境变量传 JSON 覆盖）。
  '通用': 70,
}
/** 表外工作区的起点 */
export const POOL_INIT_FALLBACK = 60

/** 工作区 → 新条目热度起点 */
export function poolInitPct(ws) {
  if (!ws) return POOL_INIT_FALLBACK
  const hit = POOL_INIT_PCT[ws]
  if (hit != null) return hit
  const low = String(ws).toLowerCase()
  for (const [k, v] of Object.entries(mergedTable())) if (k.toLowerCase() === low) return v
  return POOL_INIT_FALLBACK
}

/**
 * 默认表 + 环境变量覆盖（`POOL_INIT_PCT='{"d:/my/workspace":90}'`）。
 * 这样每台机器能调自己的权重，不用改源码。
 */
function mergedTable() {
  if (!process.env.POOL_INIT_PCT) return POOL_INIT_PCT
  try {
    const extra = JSON.parse(process.env.POOL_INIT_PCT)
    if (extra && typeof extra === 'object') return { ...POOL_INIT_PCT, ...extra }
  } catch { /* 环境变量写坏了就当没设，不抛 */ }
  return POOL_INIT_PCT
}

/** 竞争档条目的类目名（topic 类目那一列仍要有个合法值；竞争档统一用这个） */
export const POOL_CATEGORY = '竞争档'

/**
 * 工作区规范化：统一成 `d:/workspace` 这种形状。
 * ⚠️ 存量里同一个工作区有 `d:/workspace` 和 `D:/workspace` 两套写法（实测 472 条空 + 大小写重叠），
 *    不统一就会「搜得到一半、搜不到另一半」。
 */
export function normWorkspace(s) {
  let v = String(s == null ? '' : s).trim()
  if (!v) return ''
  if (v === WS_ANY || v === '全球' || v === 'global' || v === '*') return WS_ANY
  v = v.replace(/\\/g, '/').replace(/\/+$/, '')
  // ⚠️ 2026-11-03：原来只把盘符小写 ⇒ `D:/workspace` 与 `d:/workspace` 落成两个 key
  //    （实测池子里 8 条 vs 796 条），搜一个漏一个。Windows 路径不分大小写，整串小写才安全。
  v = v.toLowerCase()
  return v
}

/** 事件类别解析：认代码也认中文；认不出来返回 null（由调用方决定报错还是回显可选值） */
export function normKind(s) {
  const v = String(s == null ? '' : s).trim()
  if (!v) return null
  const low = v.toLowerCase()
  if (EVENT_KINDS[low]) return low
  if (KIND_BY_LABEL[v]) return KIND_BY_LABEL[v]
  return null
}

const KIND_HINT = '可选：' + Object.entries(EVENT_KINDS).map(([c, l]) => `${c}=${l}`).join('、')

/**
 * 竞争档要用的两列（event_kind / event_at）在不在。
 * ⚠️ 加列只在 `service/lib/db.mjs` 的 NEW_COLUMNS 那一份清单里加（见那份注释的教训：
 *    临时脚本 ALTER 会让新建的库永远缺列）。这里**只读不写**，检查一下就好。
 */
export function ensurePoolColumn(db) {
  const cols = new Set(db.prepare('PRAGMA table_info(items)').all().map(r => r.name))
  if (!cols.has('event_kind')) {
    throw new Error('items 缺 event_kind 列 —— 请重启后端（open() 里的 migrate 会补），不要手工 ALTER')
  }
}

/** 类目表里确保有「竞争档」这一行（`categories` 是独立表，42 行，不是从 items 派生的） */
function ensurePoolCategory(db) {
  const has = db.prepare('SELECT COUNT(*) n FROM categories WHERE name = ?').get(POOL_CATEGORY).n
  if (!has) {
    db.prepare('INSERT INTO categories (name, description, created_at) VALUES (?,?,?)')
      .run(POOL_CATEGORY, '竞争档：短期记忆池（工作区＋事件类别＋正文，无标题）', Date.now())
  }
}

/**
 * 写一条进竞争档。
 * @param {{workspace:string, kind:string, body:string, by?:string, saidAt?:string|number, dryRun?:boolean,
 *          authorId?:string, authorName?:string}} opts
 *   ⚠️ `authorId` / `authorName` **由路由从请求头解出来传进来**（`resolveAuthor`），
 *      不从 body 认 —— body 里的字段谁都能填，那等于允许给他人署名。
 */
export function poolWrite(db, opts = {}) {
  ensurePoolColumn(db)
  const body = String(opts.body ?? opts.text ?? '').trim()
  const ws = normWorkspace(opts.workspace ?? opts.workspace_key ?? opts['工作区'])
  const kind = normKind(opts.kind ?? opts.event_kind ?? opts['事件类别'])

  // ---- 校验：两格都要有值，正文不能空（没标题，正文就是全部） ----
  if (!ws) return { ok: false, error: '工作区来源必填（跨工作区通用的写「通用」）' }
  if (!kind) return { ok: false, error: `事件类别必填且必须是六种之一。${KIND_HINT}` }
  if (!body) return { ok: false, error: '正文必填：竞争档没有标题，正文就是这条记忆的全部内容' }

  const warn = []
  if (body.length > 300) warn.push(`正文 ${body.length} 字，偏长——一条只写一件事，装不下就再提交一条`)
  if (opts.title != null && String(opts.title).trim() !== '') {
    warn.push('竞争档不写标题，传进来的 title 已忽略（标题＝摘要，该放静态层）')
  }

  const now = Date.now()
  // ⚠️ 2026-11-15 修：原来是 `new Date(now).toISOString().slice(0,10)` —— 那是 **UTC 日期**。
  //    本机东八区 ⇒ 凌晨 00:00~08:00 写进池子的条目，mtime 会落成**前一天**
  //    （实测：本地 2026-11-16 02:00 写，mtime 记成 2026-11-15）。
  //    日期过滤现在走 event_at 不受影响，但这列是给人看的「进入日期」，错一天就是错一天。
  const d = new Date(now)
  const today = `${d.getFullYear()}-${String(d.getMonth() + 1).padStart(2, '0')}-${String(d.getDate()).padStart(2, '0')}`
  const rel = `pool://${ws}/${kind}/${now}-${Math.random().toString(36).slice(2, 7)}`

  const row = {
    rel,
    title: '',                       // ⭐ 竞争档不写标题
    category: POOL_CATEGORY,
    tag: '常规',
    mtime: today,                    // 进入时间（后端自动填，不让人填）
    body,
    indexed_at: now,                 // ⚠️ NOT NULL 且无默认值，漏了就炸（2026-11-02 实测）
    summary_head: body.length > 60 ? body.slice(0, 60) : body,
    status: 'active',
    version: 1,
    source: String(opts.by || 'pool'),
    track: 'agent',
    scope: ws === WS_ANY ? 'user-global' : 'workspace',
    workspace_key: ws,
    domain: 'memory',
    importance: 3,
    tier: 'dynamic',                 // 在竞争档里
    // ⚠️ 2026-11-03 改：原来写 'index'，而 inject.mjs 把 index 当「进竞争档、参与每轮注入」⇒
    //    池子 2459 条全被塞进常量注入（实测注入里冒出「## 竞争档（4 条）」）。
    //    「在池子里」的标记改成 event_kind（见 tree.mjs 的 dynamic/compete），inject_kind 一律 none。
    inject_kind: 'none',
    origin: 'pool',
    event_kind: kind,
    event_at: now,
    // ⭐ 4.0 署名（2026-11-19 补）：这两格原来**整个缺着**，于是竞争档写出来的条目
    //    `author_id` / `author_name` 恒为 null，只有 source 里一串自由文本。
    //    后果很具体：三家共用一个池子，事后翻账分不出谁写的 ——
    //    而"分得出谁写的"正是 4.0 加 `items.author_id` 的初衷。
    //    ⚠️ 值**只从请求头解**（路由里 `resolveAuthor`），不从 body 认：
    //      body 谁都能填，那等于允许给他人署名（架构 §3 明令避免）。
    //    ⚠️ 没有身份头时写 null 而不是空串：空串会让「有作者但没名字」和
    //      「压根没身份」在库里长得一样（实测存量里 pool 那 1198 条是空串）。
    author_id: opts.authorId || null,
    author_name: opts.authorName || null,
  }

  if (opts.dryRun === true) {
    return { ok: true, dryRun: true, wouldInsert: row, warn, note: '预览，没写库' }
  }

  ensurePoolCategory(db)
  const keys = Object.keys(row)
  const sql = `INSERT INTO items (${keys.join(',')}) VALUES (${keys.map(() => '?').join(',')})`
  const info = db.prepare(sql).run(...keys.map(k => row[k]))
  const id = Number(info.lastInsertRowid)

  // ⭐ 2026-11-03 加：写完立刻建 heat 行，给它一个工作区起点。
  //   ⚠️ 不建的话 `poolSearch` 的 `COALESCE(h.heat_pct,0)` 会把它当 0 分，
  //      新条目在池子里永远排最末（实测 #3095 排 2458/2458）——跟「刚记的该先被看见」正相反。
  //   OR IGNORE：万一哪天别的路径也建了行，不覆盖已有的。
  const initPct = poolInitPct(ws)
  try {
    db.prepare(`INSERT OR IGNORE INTO heat (item_id, stability, difficulty, last_review, review_cnt, hits, heat_pct)
                VALUES (?, 0, 0, ?, 0, 0, ?)`).run(id, now, initPct)
  } catch (e) {
    warn.push(`heat 行没建成（不影响正文）：${String(e && e.message).slice(0, 60)}`)
  }

  return { ok: true, id, kind, kindLabel: EVENT_KINDS[kind], workspace: ws, heat: initPct, warn, entry: { id, ...row } }
}

/**
 * 搜竞争档。
 * 过滤：工作区（本条工作区 ＋ 通用）＋ 事件类别；默认只搜**有新格式的**（event_kind 非空）。
 * 排序：热度降序，持平按进入时间降序（用户定的：热度优先，热度不行退回时间）。
 */
export function poolSearch(db, opts = {}) {
  ensurePoolColumn(db)
  const ws = normWorkspace(opts.workspace ?? opts.workspace_key ?? opts['工作区'])
  const kind = opts.kind || opts.event_kind ? normKind(opts.kind ?? opts.event_kind ?? opts['事件类别']) : null
  if ((opts.kind || opts.event_kind) && !kind) {
    return { ok: false, error: `事件类别认不出来。${KIND_HINT}` }
  }
  const q = String(opts.q ?? opts.query ?? '').trim()
  const limit = Math.max(1, Math.min(50, Number(opts.limit || 5)))
  const legacy = opts.legacy === true || opts.legacy === 1

  // ⭐⭐ 2026-11-03 用户定：检索只看 `active`，`superseded` 不许再被搜出来。
  //    旧写法是 `status != 'archived'` —— 那把 superseded 也放进来了。
  //    实撞：3 条 superpowers 的方法论条目已被提炼进永久层（agent 桶 #149/#150/#151），
  //    状态置了 superseded，但搜池子照样能撞见 —— 等于给我看已经作废的原文。
  //    （做法同 `find`/`multi`：那两条路也是 `status != 'archived'`，
  //      但静态层的 superseded 是"合并后的源条目"，语义不同，这轮只动竞争档。）
  const where = ["i.status = 'active'", "COALESCE(i.tier,'dynamic') = 'dynamic'"]
  const args = []
  if (legacy) {
    // 存量：2.0 搬进来的，没有 event_kind
    if (ws) { where.push('(i.workspace_key = ? OR i.workspace_key = ? OR i.workspace_key IS NULL)'); args.push(ws, WS_ANY) }
  } else {
    where.push('i.event_kind IS NOT NULL')
    if (ws) { where.push('(i.workspace_key = ? OR i.workspace_key = ?)'); args.push(ws, WS_ANY) }
  }
  if (kind) { where.push('i.event_kind = ?'); args.push(kind) }

  // ⭐ 2026-11-15 加：**日期意图**（用户 14:25 定：只加在竞争档这一层，静态层不加）。
  //    口径＝`event_at`（进入时间，后端写入时自动填），**不是 mtime、更不是 indexed_at**：
  //      · 竞争档每条都有 event_at（写入即填，实测 2478 条全有）
  //      · 静态层 mtime 大面积不可信（207 条都是导入日 2026-10-07），所以那层不加
  //    ⚠️ 日期片语必须**从检索词里剔掉**：池子里大量正文写着「今天/昨天」，
  //       原样丢给 LIKE 会靠这两个字匹配上一批跟那天无关的条目（实测踩到）。
  //    关掉：`date=0`（想跨全部时间搜时用）。
  const dateOn = !(opts.date === 0 || opts.date === '0' || opts.date === false)
  const dateIntent = dateOn ? parseDateIntent(q) : null
  // ⚠️ legacy（存量、event_kind 为空）那批**没有 event_at 也没有 mtime**（实测 2478 条 event_at
  //    全在有 event_kind 的条目上）⇒ 按日期过滤必然是 0 条。这不是 bug，是那批料本来就没时间戳。
  //    与其静默回 0，不如把它当成"看不懂的请求"退回给调用方说清楚。
  const dateUsable = dateIntent && !legacy
  if (dateIntent && legacy) {
    return {
      ok: false,
      error: `存量条目（legacy=1）没有进入时间，按日期「${dateIntent.matched}」筛不了 —— 去掉日期词或去掉 legacy=1`,
      dateRange: { from: dateIntent.from, to: dateIntent.to, matched: dateIntent.matched },
    }
  }
  if (dateUsable) {
    // ⚠️ 时区换算在 JS 里做（rangeToEpoch），SQL 只比数字 ——
    //    别在 SQL 里写 'unixepoch','+8 hours'：那是把东八区硬编码进去，
    //    换台机器/改时区就悄悄错一天，而且不报错。
    const { fromMs, toMs } = rangeToEpoch(dateIntent)
    where.push('i.event_at BETWEEN ? AND ?')
    args.push(fromMs, toMs)
  }
  // 剔除日期片语后剩下的词才是真检索词；剔完为空就不加 LIKE（只想看那天有什么）
  const qCore = dateUsable ? String(dateIntent.stripQuery || '').trim() : q
  if (qCore) { where.push('i.body LIKE ?'); args.push(`%${qCore}%`) }

  // ⭐ 2026-11-03 排序改为**按时间**（用户定）。原先是 heat_pct DESC 优先，
  //    现在热度**只**决定「这条会不会沉到 30% 以下进缓冲区」，不再影响在同一档里谁排前面。
  //    理由（用户原话）：「热度只影响单条目是否进入 30% 以下的缓冲区」，不是排名。
  //    ⇒ 同一档内一律按进入时间倒序（新的在前），最久没写的自然排到最后。
  const sql = `
    SELECT i.id, i.body, i.event_kind, i.workspace_key, i.mtime, i.event_at,
           COALESCE(h.heat_pct, 0) AS heat, COALESCE(h.hits, 0) AS hits
      FROM items i LEFT JOIN heat h ON h.item_id = i.id
     WHERE ${where.join(' AND ')}
     ORDER BY COALESCE(i.event_at, 0) DESC, i.id DESC
     LIMIT ?`
  const rows = db.prepare(sql).all(...args, limit)

  // 命中即记一笔「被搜到过」：这是热度真正的分子（不碰 FSRS 那套 stability）
  //   ⚠️ 必须 upsert：新条目在 heat 表里还没有行，只 UPDATE 会 0 行受影响（2026-11-02 实测踩到）。
  //   ⚠️ stability/difficulty/review_cnt/hits 都是 NOT NULL 且无默认值，插入时得给全。
  //
  // ⭐ 2026-11-03 改：原来这里只加 hits、**不动 heat_pct**，而排序读的是 heat_pct
  //    ⇒ 「搜一百次排序一点不变」，等沉降放开后池子只会往下沉、永远不上浮。
  //    现在接上 lifecycle.reinforce 的真回血，但**用固定加点**（healDelta）而不是默认的
  //    「补满到 100」：池子初值 40~90 是按工作区故意拉开的，补满就把区分度一次抹平。
  //    bumpHits=false ⇒ hits 仍由下面这条 upsert 记（不重复加）。
  //    被搜到一次 = +POOL_HEAL_DELTA（默认 3 点）。按半衰期 90 有效小时算，
  //    约等于把这条往回拉了 ~3.9 个有效小时 —— 搜一次抵掉小半天的自然衰减。
  if (rows.length) {
    const now = Date.now()
    const bump = db.prepare(`
      INSERT INTO heat (item_id, stability, difficulty, review_cnt, hits) VALUES (?, 0, 0, 0, 1)
      ON CONFLICT(item_id) DO UPDATE SET hits = COALESCE(heat.hits, 0) + 1`)
    for (const r of rows) {
      bump.run(r.id)
      // ⚠️ 回血失败不能拖垮检索：整个 try 包住（与 index.mjs 的 recordSightings 同口径）
      try {
        lifecycle.reinforce(db, r.id, 1, { now, healDelta: POOL_HEAL_DELTA, bumpHits: false })
      } catch { /* 回血失败不影响本次检索结果 */ }
    }
  }

  // ⚠️ 2026-11-03：加这条 —— 原来查一个不存在的工作区也回 200 + 几条「通用」条目，
  //    看着像查到了（实测 workspace=<nonexistent> 照样 count=3）。把「本工作区有几条」单列出来。
  const wsHits = ws && ws !== WS_ANY
    ? db.prepare(`SELECT COUNT(*) n FROM items WHERE status='active' AND event_kind IS NOT NULL AND workspace_key = ?`).get(ws).n
    : null

  return {
    ok: true,
    count: rows.length,
    workspace: ws || null,
    workspaceHits: wsHits,          // 本工作区自己的条数（不含下面并入的「通用」）
    ...(wsHits === 0 ? { warn: '这个工作区在池子里一条都没有 —— 下面返回的是「通用」的条目' } : {}),
    kind: kind || null,
    q: q || null,
    legacy: !!legacy,
    // ⭐ 2026-11-15：日期意图回读。**空结果时必须能分清"那天没记"和"这词没有"**，
    //    否则我会以为没记过而重记一遍（这是真实会发生的浪费）。
    ...(dateUsable ? {
      dateRange: { from: dateIntent.from, to: dateIntent.to, matched: dateIntent.matched, kind: dateIntent.kind },
      qAfterStrip: qCore || null,
      ...(rows.length === 0
        ? { dateNote: `按日期「${dateIntent.matched}」限定 ${dateIntent.from}${dateIntent.from === dateIntent.to ? '' : ' ~ ' + dateIntent.to}（按进入时间 event_at 算），这几天里没有符合条件的 —— 不是"这词搜不到"，也不是"根本没记"。跨全部时间搜：加 date=0` }
        : {}),
    } : {}),
    items: rows.map(r => ({
      id: r.id,
      kind: r.event_kind,
      kindLabel: EVENT_KINDS[r.event_kind] || null,
      workspace: r.workspace_key,
      date: r.mtime,
      heat: Math.round((r.heat || 0) * 10) / 10,
      hits: r.hits,
      body: r.body,                 // 竞争档没有标题，直接给正文
    })),
  }
}

/** 池子体检：每个「工作区 × 事件类别」多少条，以及有多少存量还没归格 */
export function poolStats(db) {
  ensurePoolColumn(db)
  // ⭐ 2026-11-03：口径与 poolSearch 对齐 —— 只数 `active`。
  //    否则体检说"有 N 条"、真去搜只出来 N-3 条（superseded 那几条），账对不上。
  const byKind = db.prepare(`
    SELECT event_kind k, COUNT(*) n FROM items
     WHERE status='active' AND COALESCE(tier,'dynamic')='dynamic' AND event_kind IS NOT NULL
     GROUP BY event_kind ORDER BY n DESC`).all()
  const byWs = db.prepare(`
    SELECT COALESCE(workspace_key,'(空)') w, COUNT(*) n FROM items
     WHERE status='active' AND COALESCE(tier,'dynamic')='dynamic' AND event_kind IS NOT NULL
     GROUP BY workspace_key ORDER BY n DESC LIMIT 20`).all()
  const legacyN = db.prepare(`
    SELECT COUNT(*) n FROM items
     WHERE status='active' AND COALESCE(tier,'dynamic')='dynamic' AND event_kind IS NULL`).get().n
  const newN = db.prepare(`
    SELECT COUNT(*) n FROM items
     WHERE status='active' AND COALESCE(tier,'dynamic')='dynamic' AND event_kind IS NOT NULL`).get().n
  return {
    ok: true,
    total: newN + legacyN,
    formatted: newN,        // 有新格式的
    legacy: legacyN,        // 存量待整理
    byKind: byKind.map(r => ({ code: r.k, label: EVENT_KINDS[r.k] || r.k, n: r.n })),
    byWorkspace: byWs.map(r => ({ workspace: r.w, n: r.n })),
    kinds: EVENT_KINDS,
  }
}