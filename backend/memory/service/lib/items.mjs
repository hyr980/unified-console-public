// 条目读写：save / get / list —— 对应 2.0 的 记.mjs、看.mjs
import { join } from 'node:path'
import { existsSync, statSync, rmSync } from 'node:fs'
import { upsertItem, putVector, ensureHeat, logEvent, logEventAs, hashIndexText } from './db.mjs'
import { embed } from './embed.mjs'
import { auditWrite } from './audit.mjs'
import { indexText, extractFields, makeSummaryHead } from './text.mjs'
import { attachMany, listAttachments, attachmentsIndexText, renderAttachmentsMd, itemDir } from './attachments.mjs'
import { exportsDir } from './paths.mjs'
import { itemFolderName, categoryFolderName, categorySeq } from './exports.mjs'
import { touchHeat } from './heat.mjs'

/** 列出全部类目（带条**和类目编号**）—— 等价 2.0 的 `看.mjs --类别` */
export function listCategories(db, domain = 'memory') {
  // ⭐ 分域（用户 2026-10-31：交接独立成域）—— 默认只列记忆的类目
  const filter = domain === 'all' ? '' : `AND COALESCE(i.domain,'memory') = ?`
  const params = domain === 'all' ? [] : [domain]
  return db.prepare(`
    SELECT i.category AS category, COUNT(*) AS n, c.seq AS seq
    FROM items i LEFT JOIN categories c ON c.name = i.category
    WHERE i.status != 'archived' ${filter}
    GROUP BY i.category ORDER BY n DESC
  `).all(...params)
}

/** 列某类目下的条目（只看名字，最省）—— 等价 2.0 的 `看.mjs --类` */
export function listByCategory(db, category, limit = 200, domain = null) {
  const filter = domain ? `AND COALESCE(domain,'memory') = ?` : ''
  const params = domain ? [category, domain, limit] : [category, limit]
  return db.prepare(`
    SELECT id, title, category, summary, tag, mtime, status FROM items
    WHERE category = ? AND status != 'archived' ${filter}
    ORDER BY mtime DESC, id DESC LIMIT ?
  `).all(...params)
}

/** 按标题模糊找 —— 等价 2.0 的 `看.mjs <关键词>`（按文件名找那一层） */
export function findByTitle(db, keyword, limit = 20) {
  return db.prepare(`
    SELECT id, title, category, summary, tag, mtime FROM items
    WHERE title LIKE ? AND status != 'archived'
    ORDER BY LENGTH(title) ASC, id ASC LIMIT ?
  `).all('%' + keyword + '%', limit)
}

/**
 * 从正文里取「最后被提到的日期」—— 用来判断这条内容有多旧。
 * ⭐ 为什么不信 mtime：2026-10-31 实测，**290 条（58%）的 mtime 都是 2026-10-07**，
 *    那是批量导入时统一打的日期，没有区分度。而正文里写的「2026-10-28 实测」才是真实时点。
 * ⚠️ 局限：正文里的日期有时是「引用别处的日期」，不是本条的最后验证时间；只能当近似。
 */
export function lastMentionedDate(text) {
  const m = String(text || '').match(/\b20\d{2}-\d{2}-\d{2}\b/g)
  if (!m) return null
  m.sort()
  return m[m.length - 1]
}

/**
 * 找「老条目」—— 用来主动发现过期记忆。
 * ⭐ 用户 2026-10-31 要的：翻到过期的就该去改，所以得能先把老的捞出来。
 * 排序依据优先用**正文里最后提到的日期**，取不到才退回 mtime（mtime 大面积不可信，见上）。
 * @param opts.days  只返回「距今超过 N 天」的
 * @param opts.category 只看某个类目
 * @param opts.status 默认排除 archived
 */
export function listStale(db, { limit = 20, category = null, days = null, includeArchived = false, domain = 'memory' } = {}) {
  const where = [includeArchived ? '1=1' : "status != 'archived'"]
  const args = []
  // ⭐ 分域：默认只查记忆（交接是流水账，天天在变，不该混进"过期条目"）
  if (domain && domain !== 'all') { where.push("COALESCE(domain,'memory') = ?"); args.push(domain) }
  if (category) { where.push('category = ?'); args.push(String(category)) }
  const rows = db.prepare(`
    SELECT id, title, category, tag, mtime, summary, status, body
    FROM items WHERE ${where.join(' AND ')}
  `).all(...args)

  const today = new Date()
  const dayOf = (s) => {
    const t = new Date(String(s).slice(0, 10) + 'T00:00:00')
    return Number.isNaN(t.getTime()) ? null : Math.floor((today - t) / 86400000)
  }

  const scored = rows.map(r => {
    const inText = lastMentionedDate((r.title || '') + ' ' + (r.body || ''))
    // ⭐ 优先用正文里提到的日期；正文没日期才退回 mtime。
    //    ⚠️ 别取「两者里较新的」—— mtime 最早也是导入那天，永远压过正文里的老日期，等于白算（我踩过）。
    //    ⚠️ 仍不精确：正文里的日期可能是「引用别处的日期」。所以这个接口只是**给候选**，
    //       到底算不算过期，得我读一眼正文自己判断。
    const contentDate = inText || r.mtime || null
    return {
      id: r.id, title: r.title, category: r.category, tag: r.tag,
      status: r.status, summary: r.summary,
      mtime: r.mtime, contentDate,
      dateFrom: inText ? '正文' : 'mtime',
      ageDays: contentDate ? dayOf(contentDate) : null,
    }
  })

  let out = scored
    .filter(s => days == null || (s.ageDays != null && s.ageDays >= Number(days)))
    .sort((a, b) => {
      if (a.contentDate == null && b.contentDate == null) return a.id - b.id
      if (a.contentDate == null) return 1
      if (b.contentDate == null) return -1
      return a.contentDate < b.contentDate ? -1 : a.contentDate > b.contentDate ? 1 : a.id - b.id
    })
  return out.slice(0, Math.min(Number(limit) || 20, 500))
}

/** 按任意一种方式定位一条：id / rel / title+category / title */
export function findAny(db, { id, rel, title, category } = {}) {
  if (id != null) return db.prepare('SELECT * FROM items WHERE id = ?').get(Number(id)) || null
  if (rel) return db.prepare('SELECT * FROM items WHERE rel = ?').get(String(rel)) || null
  if (title && category) return db.prepare('SELECT * FROM items WHERE title = ? AND category = ?').get(String(title), String(category)) || null
  if (title) return db.prepare('SELECT * FROM items WHERE title = ?').get(String(title)) || null
  return null
}

export const VALID_STATUS = ['active', 'superseded', 'archived']

/**
 * 多久没核过就算「老条目」—— 超过这个天数，后端会主动提醒「别盲信」。
 * 用户 2026-10-31 定：历史条目不可能一条条核，基准日定在今天；
 * 之后遇到哪条要补再 /edit {verified:true} 刷新，没碰到的一直留着，**但必须提示它老了**。
 */
export const STALE_DAYS = Number(process.env.MEM3_STALE_DAYS || 30)

/** 这条记忆"老不老"——给调用方的判断提示，不是自动作废 */
export function staleInfo(row) {
  const v = row?.verified_at
  if (!v) return { stale: true, ageDays: null, note: '从没核过（没有验证时间），用前先判断' }
  const days = Math.floor((Date.now() - Number(v)) / 86400000)
  const stale = days >= STALE_DAYS
  return {
    stale,
    ageDays: days,
    verifiedAt: new Date(Number(v)).toLocaleString('zh-CN', { hour12: false }),
    note: stale
      ? `这条 ${days} 天没核过了 —— 用之前先判断现在还成不成立；确认没问题就 /edit {verified:true} 刷新`
      : null,
  }
}

/**
 * 就地改一条记忆 —— 不用把整篇正文再传一遍。
 * ⭐ 存在理由（用户 2026-10-31 定）：翻到一条过期的记忆，得能当场改掉、标掉，而不是重录一遍。
 *
 * 支持三种正文改动，**按这个顺序执行**：
 *   ① body     整篇重写（少用；大改才用）
 *   ② replace  [{find, with}] 片段替换，find 必须能命中，否则报错（防静默改错）
 *   ③ append   往末尾追加一段（最常用：补充新发现）
 * 还能改：summary / status（active·superseded·archived）/ aliases / note
 *
 * ⚠️ 摘要不会被自动重算 —— 现在摘要是精心写的，正文小改不该把它冲掉；要改就显式传 summary。
 */
export async function editItem(db, opts = {}) {
  const cur = findAny(db, opts)
  if (!cur) throw new Error('条目不存在（给 id / rel / title+category 之一）')

  // ⭐ 4.0（2026-11-18）：乐观锁 —— 提交时带读到的 version，对不上就拒。
  //
  // ⚠️ 为什么这条必须有（交接第八节第 3 项）：
  //    改的语义是「**基于我刚读到的那一版**做替换／追加」。两个人（或两场会话）
  //    同时改一条时，后到的那个是拿**旧正文**算出来的结果去覆盖 —— 前一个人的改动
  //    直接消失，而两边都收到了 `ok:true`。这种丢失**事后查不出来**：审计里只有两笔
  //    edit，看不出中间那版被吃掉了。
  //    ⚠️ 而且 `replace` 这条路更隐蔽：`find` 在旧正文里命中、在别人改过的新正文里
  //       可能已经不存在了 —— 那时候它反而会报「片段没找到」，看起来像"条目坏了"。
  //
  // 判据就一条：`expectedVersion` 给了就必须等于库里当前的 version。
  //   · 不给 ⇒ 保持老行为（CLI 的 `edit <id> --append` 这类单发编辑不受影响）；
  //   · 给了且对得上 ⇒ 正常写，`upsertItem` 里 `version=version+1`；
  //   · 给了但对不上 ⇒ **一个字节都不写**，把当前版本回给调用方。
  //
  // ⚠️ 为什么用 `!= null` 判「给了」而不是 truthy：version 从 1 起，
  //    真传 0 是"算不出版本"的错，不该被当成"没给"悄悄放行。
  // ⚠️ 这里这次预检**只是为了让冲突早一点报出来、带的信息多一点**（当前正文是旧的，
  //    所以 replace 的 `find` 可能压根找不到 —— 那种误报很难懂）。
  //    ⚠️⚠️ **真正挡并发的是下面 upsertItem 里那条带版本条件的 UPDATE**，
  //    不是这一段：两个请求可能都读过 `cur`（都是 v1）、都通过这里，然后一起去写。
  //    我第一版只有这一段，被并发测试当场抓破（两笔都 200、两笔都落库）。
  if (opts.expectedVersion !== undefined && opts.expectedVersion !== null) {
    const want = Number(opts.expectedVersion)
    const have = Number(cur.version ?? 1)
    if (!Number.isFinite(want)) {
      throw Object.assign(new Error(`expectedVersion 要是数字，收到 ${JSON.stringify(opts.expectedVersion)}`),
        { code: 'bad-expected-version', httpStatus: 400 })
    }
    if (want !== have) {
      throw Object.assign(
        new Error(`这条被改过了（版本冲突）：现在是 v${have}，你提交的是 v${want}。`
          + '重新 /get 看一眼当前正文再改 —— 你手上那版可能已经被别人改过，照它写会把别人的改动冲掉。'),
        {
          code: 'version-conflict',
          httpStatus: 409,
          current: { id: cur.id, title: cur.title, version: have },
        },
      )
    }
  }

  let body = String(cur.body || '')
  const changed = []

  // ① 整篇重写
  if (opts.body != null) {
    body = String(opts.body)
    changed.push('body')
  }

  // ② 片段替换
  if (Array.isArray(opts.replace) && opts.replace.length) {
    for (const r of opts.replace) {
      const find = String(r?.find ?? '')
      if (!find) continue
      const hits = body.split(find).length - 1
      if (hits === 0) throw new Error(`要替换的片段没找到：「${find.slice(0, 50)}」—— 先 /get 看一眼当前正文`)
      body = body.split(find).join(String(r.with ?? ''))
      changed.push(`replace×${hits}`)
    }
  }

  // ③ 追加
  if (opts.append != null && String(opts.append).trim()) {
    body = body.replace(/\s+$/, '') + '\n\n' + String(opts.append).trim() + '\n'
    changed.push('append')
  }

  if (opts.status != null) {
    const s = String(opts.status)
    if (!VALID_STATUS.includes(s)) throw new Error(`status 只能是 ${VALID_STATUS.join(' / ')}`)
    if (s !== cur.status) changed.push(`status→${s}`)
  }
  if (opts.summary != null) changed.push('summary')
  if (Array.isArray(opts.aliases)) changed.push('aliases')
  // ⚠️ 2026-10-31 修：origin／domain 也要计入 changed，否则只改这两个字段时下面那句
  //    「没给任何要改的东西」会把请求直接拦掉（值传下去了但校验没跟上，测试 t6 第 7 项抓出来的）
  if (opts.origin != null) changed.push('origin')
  if (opts.domain != null) changed.push('domain')
  if (opts.newTitle != null) changed.push('title')
  // ⚠️ 2026-11-16：类目也要能改（以前漏了 ⇒ 只传 category 会被下面「没给任何要改的东西」拦掉）
  if (opts.category != null && String(opts.category).trim()) changed.push('category')
  if (opts.verified) changed.push('verified')     // 核过了：只更新时间戳，正文一个字不动
  // ⭐ 五字段（2026-10-31 加）：以前 /edit 认不出这几个键 ⇒ 传了也当"没给任何要改的东西"拦掉
  //    pinned 用 != null 判，false 也要算"给了"（取消置顶）；section 允许显式给空串表达"清空"由调用方负责
  if (opts.track != null) changed.push('track')
  if (opts.scope != null) changed.push('scope')
  if (opts.pinned != null) changed.push('pinned')
  if (opts.section != null) changed.push('section')
  if (opts.inject_kind != null || opts.injectKind != null) changed.push('inject_kind')

  if (!changed.length) {
    throw new Error('没给任何要改的东西：body / replace / append / status / summary / aliases / verified 至少给一个')
  }

  const bodyTouched = changed.some(c => c === 'body' || c === 'append' || c.startsWith('replace'))

  await saveItem(db, {
    // ⭐ 4.0（2026-11-18）：把版本条件透到写库那一层 —— 那才是真正挡并发的地方。
    expectedVersion: (opts.expectedVersion === undefined || opts.expectedVersion === null)
      ? null : Number(opts.expectedVersion),
    rel: cur.rel,
    title: opts.newTitle ? String(opts.newTitle) : cur.title,
    // ⚠️⚠️ 2026-11-16 修：这里原来写死 `category: cur.category` ⇒ **/edit 根本改不了类目**。
    //    实撞：整理 1280 条批量导入条目时要给它们归 24 个类目，/edit 传什么都被忽略，
    //    只能改用 /save 带 rel 绕过去。
    //    ⇒ 改成 `opts.category ?? cur.category`：不传＝保持原值（老行为），传了才改。
    //    category 的变化也要计入 changed（否则只改类目会被"没给任何要改的东西"拦掉）。
    category: (opts.category != null && String(opts.category).trim()) ? String(opts.category).trim() : cur.category,
    body: bodyTouched ? body : undefined,
    summary: opts.summary != null ? String(opts.summary) : undefined,
    summaryHead: opts.summaryHead != null ? String(opts.summaryHead) : undefined,
    aliases: Array.isArray(opts.aliases) ? opts.aliases : undefined,
    status: opts.status != null ? String(opts.status) : undefined,
    verified: !!opts.verified,
    // ⭐ 2026-10-31 补：/edit 也要能改 origin／domain（原来只有 /save 能，改来源与域只能重建条目）
    origin: opts.origin != null ? String(opts.origin) : undefined,
    domain: opts.domain != null ? String(opts.domain) : undefined,
    // ⭐ 五字段透传（2026-10-31 加）：/edit 也要能改层，否则标错层的条目只能重建
    track: opts.track != null ? String(opts.track) : undefined,
    scope: opts.scope != null ? String(opts.scope) : undefined,
    pinned: opts.pinned != null ? opts.pinned : undefined,
    section: opts.section != null ? String(opts.section) : undefined,
    inject_kind: (opts.inject_kind != null) ? String(opts.inject_kind)
      : (opts.injectKind != null ? String(opts.injectKind) : undefined),
    // 审计要记得住「谁改的、为什么」⇒ by/note 得透下去
    by: opts.by || opts.actor,
    note: opts.note,
    source: `编辑:${opts.by || 'api'}`,
  })

  logEventAs(db, 'edit', {
    id: cur.id, title: cur.title.slice(0, 40), changed,
    note: opts.note ? String(opts.note).slice(0, 200) : null,
  })

  // ⚠️ track:false —— 这是「改完看一眼结果」，不是真的去读它，不能把最后读取时间刷掉
  const after = getItem(db, { id: cur.id, track: false })
  return {
    id: cur.id, title: after.title, category: after.category,
    changed, status: after.status,
    bodyLength: (after.body || '').length, summary: after.summary,
    version: after.version,
  }
}

/** 一条记忆在文件系统里的位置（用户 2026-10-31 要的：得能查到记忆文件的目录路径） */
export function itemPaths(db, row) {
  const seq = categorySeq(db, row.category)
  const catDir = categoryFolderName(row.category, seq)
  const dir = itemFolderName(row)
  const expRoot = exportsDir()
  const exportDir = join(expRoot, catDir, dir)
  return {
    id: row.id,                                    // 条目编号
    categorySeq: seq,                              // 类目编号（01..42）
    attachDir: itemDir(row.id),                    // 附件真身：data/attachments/<id>/
    exportDir,                                     // 导出的条目文件夹
    indexMd: join(exportDir, 'index.md'),          // 导出的正文（视图，不是真相）
    categoryDir: join(expRoot, catDir),
  }
}

/**
 * 时间表 —— 这条记忆「什么时候改的、我什么时候真读过、核过没有」。
 * ⭐ 用户 2026-10-31 定：**修改时间由后端去读文件**，不是库里编的。
 * ⭐ 「最后读取」＝后端把**正文**交出去的那一刻才算（查列表/看卡片不算），后端自己记。
 * ⚠️ 别用 file_atime 当读取时间：它在 Windows 上任何工具 stat 一下就会被刷（实测：git-bash 的 stat 就会）。
 *    node 的 fs.stat 不刷新，所以这里实时读文件是安全的。
 * ⚠️ mtime 字段是导入那天统一打的（290 条都是 2026-10-07），只能当"进库日期"，别当内容日期。
 */
export function itemTimeline(db, row) {
  const fmt = (ms) => (ms ? new Date(Number(ms)).toLocaleString('zh-CN', { hour12: false }) : null)

  // 修改时间：直接读文件（文件被外部改过也能反映出来）
  let fileMtime = row.file_mtime ?? null
  let fileStale = true
  if (row.file_path && existsSync(row.file_path)) {
    try { fileMtime = Math.round(statSync(row.file_path).mtimeMs); fileStale = false } catch {}
  }

  // 正文里最后提到的日期（近似「内容时点」）
  let contentDate = null
  const m = String((row.title || '') + ' ' + (row.body || '')).match(/\b20\d{2}-\d{2}-\d{2}\b/g)
  if (m) { m.sort(); contentDate = m[m.length - 1] }

  const hist = db.prepare(`
    SELECT ts, type, payload FROM events
    WHERE type IN ('save','edit','read') AND json_extract(payload,'$.id') = ?
    ORDER BY ts ASC LIMIT 50
  `).all(row.id)

  return {
    fileModified: fmt(fileMtime),          // ⭐ 记忆文件的最后修改时间（读文件得来的）
    fileModifiedLive: !fileStale,          // true=刚读过文件；false=文件不在，用的是库里存的值
    filePath: row.file_path || null,
    lastRead: fmt(row.read_at),            // ⭐ 最后一次读正文（后端记的，不是文件系统）
    readCount: row.read_count || 0,
    contentDate,                            // 正文里最后提到的日期
    importedAt: row.mtime,                  // ⚠️ 进库日期（导入时统一打的，别当内容日期）
    updatedAt: fmt(row.indexed_at),         // 最后一次写库
    verifiedAt: fmt(row.verified_at),       // 最后一次「核过它还算数」
    version: row.version,
    history: hist.map(h => {
      let p = {}
      try { p = JSON.parse(h.payload || '{}') } catch {}
      return { at: fmt(h.ts), type: h.type, changed: p.changed || null, note: p.note || null }
    }),
  }
}

/**
 * 取单条完整内容（含正文、附件清单、正文尾的附件说明、时间表、文件路径）
 * @param track true（默认）= 这是**真把正文读出去**了，记一次「最后读取」。
 *              内部调用（比如 editItem 想看改完的样子）必须传 false，否则自己把自己的读取时间刷掉。
 */
export function getItem(db, { id, title, track = true }) {
  let row = null
  if (id != null) row = db.prepare('SELECT * FROM items WHERE id = ?').get(Number(id))
  else if (title) row = db.prepare('SELECT * FROM items WHERE title = ?').get(title)
  if (!row) return null

  // ⭐ 「最后读取日期」只在真把正文交出去时更新
  if (track) {
    const now = Date.now()
    db.prepare('UPDATE items SET read_at=?, read_count=COALESCE(read_count,0)+1 WHERE id=?').run(now, row.id)
    row.read_at = now
    row.read_count = (row.read_count || 0) + 1
    try { logEventAs(db, 'read', { id: row.id, title: String(row.title).slice(0, 40) }) } catch {}
    // ⭐ 热度：真读一次正文 = 这条记忆"被用了一次"，稳定性加分（见 heat.mjs 的取舍说明）
    try { touchHeat(db, row.id) } catch {}
  }

  // JSON 字段解成数组，省得调用方再 parse
  const parse = (s) => { try { return JSON.parse(s || '[]') } catch { return [] } }
  const atts = listAttachments(db, row.id)
  const body = String(row.body || '')
  // ⭐ 正文尾拼附件说明（用户 2026-10-31 要的）：库里存的 body 保持干净，这里是**读的时候拼**
  const bodyWithAttachments = atts.length ? body + '\n' + renderAttachmentsMd(atts) : body
  return {
    ...row,
    aliases: parse(row.aliases),
    keywords: parse(row.keywords),
    attachments: atts,
    bodyWithAttachments,
    timeline: itemTimeline(db, row),
    paths: itemPaths(db, row),
    stale: staleInfo(row),        // ⭐ 这条老不老 —— 后端主动提示，别盲目相信
  }
}

/**
 * 卡片（第二层）—— **只给完整摘要 + 附件清单 + 时间表，不给正文**。
 * 用户 2026-10-31 定的分层：检索看摘要头 → 卡片看完整摘要和"带了什么东西" → 确认没问题才读正文。
 * ⚠️ 附件的类型由后端按后缀填好，调用方不用管。
 */
export function cardItem(db, q = {}) {
  const row = findAny(db, q)
  if (!row) return null
  const atts = listAttachments(db, row.id)
  return {
    id: row.id,
    categorySeq: categorySeq(db, row.category),   // 类目编号：光看条目编号不知道是哪类
    title: row.title,
    category: row.category,
    tag: row.tag,
    status: row.status,
    summary: row.summary || '',
    summaryHead: row.summary_head || makeSummaryHead(row.summary),
    aliases: (() => { try { return JSON.parse(row.aliases || '[]') } catch { return [] } })(),
    attachments: atts.map(a => ({
      filename: a.filename, type: a.type, size: a.size, caption: a.caption, path: a.path,
    })),
    attachmentCount: atts.length,
    hasBody: !!(row.body && String(row.body).length),
    bodyLength: (row.body || '').length,
    timeline: itemTimeline(db, row),
    paths: itemPaths(db, row),
    stale: staleInfo(row),        // ⭐ 这条老不老 —— 后端主动提示，别盲目相信
    hint: '要看正文调 /get?id=' + row.id,
  }
}

/**
 * 写入/更新一条
 * ⭐ 语义（2026-10-31 定）：**没传的字段一律保持库里的原值**，只有真传了才改。
 *    起因：只传 summary 改摘要时，旧实现把 body 和 aliases 一起清空了（实测 body 941→0、别名 8→0）。
 * @param opts.createCategory 类目不存在时是否新建（等价 2.0 记.mjs --create）
 */
export async function saveItem(db, opts) {
  const title = String(opts.title || '').trim()
  const category = String(opts.category || '').trim()
  // ⚠️⚠️ 2026-11-11 修：「title 必填」原来在这里无条件抛，**把竞争档变成了只读**。
  //    竞争档（event_kind 非空）的 title 按设计就是空串（2478/2478 实测），
  //    editItem 第 217 行把 cur.title 原样传下来 ⇒ 对任何竞争档调 /edit 一律回
  //    {"error":"title 必填"}，条目明明存在却改不了。整理时踩到：55 条待办只能绕过 /edit 直改 SQL。
  //    ⇒ 判据改成「**只有新建才要 title**」：调用方传了 rel ＝ 在定位一条已存在的条目，
  //      标题为空是合法的（竞争档就是这样）。判断要等 cur 查出来（下面 421 行），
  //      因为「新建 vs 更新」取决于库里有没有这个 rel。
  //    ⚠️ 不要用 rel 去兜底 title —— upsertItem 的 UPDATE 里 `title=?` 是直接赋值不是 COALESCE，
  //      兜底会把原文的空标题改写成 rel，污染数据。
  if (!category) throw new Error('category 必填')

  // 类目检查
  const exists = db.prepare("SELECT COUNT(*) AS n FROM items WHERE category = ?").get(category).n
  if (!exists && !opts.createCategory) {
    throw new Error(`类目「${category}」不存在。要新建请传 createCategory: true`)
  }

  const has = (k) => opts[k] !== undefined && opts[k] !== null
  const parseJ = (s) => { try { return JSON.parse(s || '[]') } catch { return [] } }
  const today = new Date().toISOString().slice(0, 10)

  const rel = opts.rel || ('mem://' + category + '/' + title)   // 新条目用可读的稳定键
  // 先读库里现值：既要判断「是不是更新」，也要拿它算合并后的向量
  const cur = db.prepare('SELECT * FROM items WHERE rel = ?').get(rel) || null

  // ⚠️ 2026-11-11：「title 必填」只在**新建**时要求（见函数头那段说明）。
  //    cur 存在 ＝ 更新一条已有条目，标题空是合法的（竞争档本来就没有标题）。
  if (!title && !cur) throw new Error('title 必填（新建条目必须给标题；改已有条目走 /edit 或带 rel）')

  // ⚠️ 2026-11-02 补（实测撞到）：saveItem **之前完全不认 dryRun** ——
  //    调用方传 dryRun:true 以为只是看一眼，结果条目真写进库了（探针 id=1971 就是这么来的）。
  //    这比没有 dryRun 更糟：**给了开关却不生效，是在骗人**。
  //    现在：dryRun 时只回报「会写成什么样」，一个字节都不落库。
  if (opts.dryRun === true) {
    return {
      ok: true,
      dryRun: true,
      wouldWrite: {
        rel, title, category,
        mode: cur ? 'update' : 'create',
        bodyChars: (has('body') ? String(opts.body) : (cur?.body || '')).length,
        summaryChars: (has('summary') ? String(opts.summary) : (cur?.summary || '')).length,
        attachmentCount: Array.isArray(opts.attachments) ? opts.attachments.length : 0,
        categoryExists: exists > 0,
      },
      note: '这是预览，没写也没改。确认真写请再发一次并去掉 dryRun',
    }
  }

  // 这次要落库的值：null = 没传 = 保持原值
  let body = has('body') ? String(opts.body) : null
  let summary = has('summary') ? String(opts.summary) : null
  let summaryHead = has('summaryHead') ? String(opts.summaryHead) : null
  let keywords = Array.isArray(opts.keywords) ? opts.keywords : null
  const aliases = Array.isArray(opts.aliases) ? opts.aliases : null

  // 派生字段：只在「新条目」时自动补，更新时不悄悄覆盖已有摘要（子代理写好的摘要不能被机器覆盖）
  if (!cur && body && (!summary || !keywords)) {
    const f = extractFields(body, title)
    if (!summary) summary = f.summary
    if (!keywords) keywords = f.keywords
  }

  // 摘要头：显式给了就用；否则只要这次动了摘要就自动切一个（检索第一层靠它）
  if (!summaryHead && summary != null) summaryHead = makeSummaryHead(summary)

  // ⭐ 4.0（2026-11-18）：把写入行数接出来 —— `upsertItem` 的返回值是 id（契约不能改），
  //    所以行数走这个出参对象。`changes === 0` ＝ 版本条件没命中 ＝ 这版已经过期。
  const writeResult = { changes: null }
  const id = upsertItem(db, {
    __result: writeResult,
    // ⭐ 乐观锁：只有 /edit 那条路会带它；/save 不传 ⇒ null ⇒ UPDATE 不带版本条件（老行为）
    expectedVersion: (opts.expectedVersion === undefined || opts.expectedVersion === null)
      ? null : Number(opts.expectedVersion),
    rel, title, category,
    tag: has('tag') ? opts.tag : (cur ? null : '常规'),
    mtime: has('mtime') ? opts.mtime : (cur ? null : today),
    aliases, summary, summaryHead, body, keywords,
    status: has('status') ? String(opts.status) : (cur ? null : 'active'),
    source: has('source') ? opts.source : (cur ? null : 'api'),
    // ⭐ origin：这条**从哪一处记忆搬来的**（六处统一用的追溯字段，形如 `merged:memoir-lessons#g1`）。
    //    没传就保持库里的原值；只有 /save 显式给了才写。
    origin: has('origin') ? String(opts.origin) : null,
    // ⭐ domain：'memory'／'handover'。⚠️ 调用方要清楚——`/recall` 目前**不按 domain 过滤向量池**，
    //    把交接流水塞成 memory 就会污染记忆检索（2026-10-31 定：写 handover 一律显式传）。
    domain: has('domain') ? String(opts.domain) : null,
    // ⭐ 五字段透传（2026-10-31 加）：不传＝null＝保持库里原值（upsertItem 里 COALESCE）。
    //    列默认值：track='agent'、scope='user-global'、inject_kind='none'、pinned=0、section=NULL。
    //    pinned 接受布尔或 0/1；注意 false 也算"给了"，能用来取消置顶。
    track: has('track') ? String(opts.track) : null,
    scope: has('scope') ? String(opts.scope) : null,
    pinned: has('pinned') ? opts.pinned : null,
    section: has('section') ? String(opts.section) : null,
    injectKind: has('inject_kind') ? String(opts.inject_kind)
      : (has('injectKind') ? String(opts.injectKind) : null),
    // ⭐ 2026-11-09 补：tier 也要透传。`/buffer/digested` 一直在传 tier（rule→dynamic / event→hot），
    //    但这条链路断在 upsertItem 里没认这个字段 ⇒ 消化成品全落列默认值 'dynamic'。
    //    实测：127 条新条目 100% 是 dynamic（本该 event→hot）。
    tier: has('tier') ? String(opts.tier) : null,
    // verified: true ⇒ 记下「这条我核过了，还算数」（时间表里会显示）
    verifiedAt: opts.verified ? Date.now() : null,
    // ⭐ 4.0：作者字段只走新建（upsertItem 的 UPDATE 分支故意不动它）
    authorId: opts.authorId,
    authorName: opts.authorName,
  })

  // ⭐ 4.0（2026-11-18）：版本条件没命中 ⇒ **立刻停手，后面的副作用一个都不许发生**。
  //
  // ⚠️ 这一步必须紧跟在 upsertItem 后面、在附件／向量／热度／审计之前：
  //    那些都是"跟着这次写入走"的副作用。要是等它们都做完再判冲突，
  //    就会出现「正文没改、向量却已经按新正文重建了」—— 库里正文和向量对不上，
  //    而这种不一致**比写错正文更难发现**（检索结果会按没写进去的内容召回）。
  if (writeResult.changes === 0) {
    // ⚠️ 这里要**回读当前版本**再报：并发那一路的冲突是数据库挡下来的，
    //    此刻想知道"现在到底第几版"只能重新读一次（这一读是安全的：写已经失败，没人会被它影响）。
    //    回执形状必须跟预检那一路**一模一样** —— 否则调用方得按两种形状写两个分支，
    //    而它多半只会写一个（然后拿到 undefined 的 current）。
    let nowV = null
    try {
      const fresh = db.prepare('SELECT version FROM items WHERE rel = ?').get(rel)
      if (fresh) nowV = Number(fresh.version)
    } catch { /* 读不到就不带，至少冲突本身要说清 */ }
    throw Object.assign(
      new Error(`这条被改过了（版本冲突）：现在是 v${nowV ?? '?'}，你提交的是 v${opts.expectedVersion}。`
        + '重新 /get 看一眼当前正文再改 —— 你手上那版可能已经被别人改过，照它写会把别人的改动冲掉。'),
      {
        code: 'version-conflict',
        httpStatus: 409,
        current: nowV == null ? undefined : { id: cur?.id ?? null, title: cur?.title ?? null, version: nowV },
      },
    )
  }

  // 附件：先挂文件（拷贝进 data/attachments/<id>/），再算向量 —— 附件说明要进索引文本
  let attachResult = null
  if (Array.isArray(opts.attachments) && opts.attachments.length) {
    attachResult = attachMany(db, id, opts.attachments, { replace: !!opts.replaceAttachments })
  }
  const atts = listAttachments(db, id)
  const attText = attachmentsIndexText(atts)

  // 向量：先删旧的再算新的 —— ⭐ 必须按「合并后的有效内容」算，
  // 否则只改摘要时向量会按一句话重建，检索质量直接崩。
  const effBody = body ?? (cur?.body ?? '')
  const effSummary = summary ?? (cur?.summary ?? '')
  const effAliases = aliases ?? parseJ(cur?.aliases)
  // ⭐ 只有「进索引文本的东西」真的变了才重算，否则纯浪费：
  //    摘要不进索引（indexText 用 title + 正文首段 + 关键词 + 别名），所以批量改摘要时一次也不用算。
  const indexChanged = !cur
    || title !== cur.title
    || (body !== null && String(body) !== String(cur.body ?? ''))
    || (aliases !== null && JSON.stringify(aliases) !== String(cur.aliases ?? '[]'))
    || (attachResult && (attachResult.done.length > 0))
  // ⭐ 2026-11-03 加：竞争档（origin='pool'）**一律不建向量**，用户原话
  //    「竞争档本来就不能弄向量，经常变动的怎么建向量」——
  //    池子正文随时改／删，向量建下去就是过期快照，语义检索反而召回死内容。
  //    这里要两条都管：① 已经是 pool 的更新别再算；② 这次被改成 pool 的，把旧向量删掉
  //    （否则带过来一个再也不会更新的死向量）。
  const effOrigin = has('origin') ? String(opts.origin) : (cur ? (cur.origin ?? '') : '')
  const isPool = effOrigin === 'pool'
  if (isPool) {
    db.prepare('DELETE FROM vectors WHERE item_id = ?').run(id)
  } else if (indexChanged) {
    db.prepare('DELETE FROM vectors WHERE item_id = ?').run(id)
    const text = indexText(title, effBody || effSummary || title,
      attText ? [...effAliases, attText] : effAliases)
    const [vec] = await embed([text])
    // ⭐ 2026-11-15：连指纹一起存 —— 事后才能查出「正文改了、向量没跟上」
    putVector(db, id, vec, hashIndexText(text))
  }
  ensureHeat(db, id)

  // ⭐ 审计（2026-10-31 加）：谁把这条从什么样改成了什么样。
  //    正文只存 sha256 前 16 位＋长度（全文靠 备份\记忆库3.0\ 的 VACUUM 快照回滚），避免库被审计撑爆。
  try {
    const changed = []
    if (!cur) changed.push('create')
    else {
      if (title !== cur.title) changed.push('title')
      if (category !== cur.category) changed.push('category')
      if (body != null && String(body) !== String(cur.body ?? '')) changed.push('body')
      if (summary != null && String(summary) !== String(cur.summary ?? '')) changed.push('summary')
      if (summaryHead != null && String(summaryHead) !== String(cur.summary_head ?? '')) changed.push('summaryHead')
      if (aliases !== null) changed.push('aliases')
      if (keywords != null) changed.push('keywords')
      if (opts.status != null && String(opts.status) !== cur.status) changed.push('status')
      if (opts.domain != null && String(opts.domain) !== String(cur.domain ?? 'memory')) changed.push('domain')
      if (opts.origin != null && String(opts.origin) !== String(cur.origin ?? '')) changed.push('origin')
      if (opts.verified) changed.push('verified')
    }
    if (changed.length) {
      auditWrite(db, {
        actor: opts.by || opts.actor || String(opts.source || 'api'),
        itemId: id,
        action: !cur ? 'create'
          : (changed.length === 1 && changed[0] === 'status') ? 'status' : 'update',
        fields: changed,
        before: cur,
        after: { body: body ?? cur?.body, summary: summary ?? cur?.summary },
        version: db.prepare('SELECT version FROM items WHERE id=?').get(id)?.version ?? null,
        note: opts.note ? String(opts.note) : null,
      })
    }
  } catch { /* 审计写失败绝不把正文写入带崩 */ }

  logEventAs(db, 'save', { id, title: title.slice(0, 40), category, created: !cur, attachments: atts.length })
  return {
    id, title, category, createdCategory: !exists, updated: !!cur,
    attachments: atts,
    ...(attachResult ? { attached: attachResult.done, skippedAttachments: attachResult.skipped } : {}),
  }
}

/**
 * 真删一条（2026-10-31 加，堵交接里的 A-2）。
 *
 * ⚠️ 安全设计（删是不可逆的，所以每一道都宁可啰嗦）：
 *   ① **默认 dryRun**：不带 confirm:true 时只回报"会删掉什么"，一个字节都不动。
 *   ② 删之前把「会删什么」逐项列出来（items / vectors / attachments / heat 各几条）。
 *   ③ **audit 记录不删** —— 删了正文也要留得住"谁在什么时候删了什么"，否则回溯断链。
 *   ④ 只按 id / rel / title+category 定位，找不到就抛错，绝不"模糊匹配顺手删"。
 *
 * 软删（status='archived'）仍走 /edit，这条路是给"确实要清掉"用的。
 */
export function removeItem(db, opts = {}) {
  const cur = findAny(db, opts)
  if (!cur) throw new Error('条目不存在（给 id / rel / title+category 之一）')

  const vecN = db.prepare('SELECT COUNT(*) n FROM vectors WHERE item_id=?').get(cur.id).n
  const attRows = db.prepare('SELECT filename FROM attachments WHERE item_id=?').all(cur.id)
  const heatRow = db.prepare('SELECT item_id FROM heat WHERE item_id=?').get(cur.id)
  let auditN = null
  try { auditN = db.prepare('SELECT COUNT(*) n FROM audit WHERE item_id=?').get(cur.id).n } catch {}

  const wouldDelete = { items: 1, vectors: vecN, attachments: attRows.length, heat: heatRow ? 1 : 0 }
  const dir = itemDir(cur.id)

  if (!opts.confirm) {
    return {
      dryRun: true,
      id: cur.id, title: cur.title, category: cur.category, status: cur.status,
      wouldDelete,
      keeps: {
        audit: auditN == null ? '未统计' : auditN + ' 条（审计留痕，不删）',
        attachmentDir: existsSync(dir) ? dir + '（会一起删）' : '（无目录）',
      },
      note: '这是预览，什么都没删。确认真删请再发一次并带 confirm:true',
    }
  }

  // 真删：文件 → 关联表 → 主表。顺序上先删文件，避免留下孤儿目录
  let filesRemoved = false
  try { if (existsSync(dir)) { rmSync(dir, { recursive: true, force: true }); filesRemoved = true } } catch {}

  const tx = db.prepare('DELETE FROM attachments WHERE item_id=?')
  tx.run(cur.id)
  db.prepare('DELETE FROM vectors WHERE item_id=?').run(cur.id)
  try { db.prepare('DELETE FROM heat WHERE item_id=?').run(cur.id) } catch {}
  db.prepare('DELETE FROM items WHERE id=?').run(cur.id)

  // ⚠️ audit 表**有意不删**：删掉正文之后，这条审计记录是唯一还能证明"它存在过、被谁删了"的东西
  try {
    auditWrite(db, {
      actor: opts.by || opts.actor || 'api',
      itemId: cur.id,
      action: 'remove',
      fields: ['remove'],
      before: cur,
      after: null,
      version: cur.version ?? null,
      note: opts.note ? String(opts.note) : null,
    })
  } catch {}

  logEventAs(db, 'remove', {
    id: cur.id, title: String(cur.title || '').slice(0, 40), category: cur.category,
    removed: wouldDelete, filesRemoved,
  })

  return {
    ok: true, dryRun: false,
    id: cur.id, title: cur.title, category: cur.category,
    removed: { ...wouldDelete, attachmentFiles: filesRemoved },
    note: '已真删。audit 里留了痕，正文若要找回只能靠 备份\\记忆库3.0\\ 的库快照',
  }
}

/**
 * 多条合一（2026-10-31 加，堵交接里的 A-2 后半）。
 *
 * 与「脚本合并」的区别：这是能力面，不再是一次性脚本。
 * 行为：把 N 条的正文按顺序拼成一条新条目，源条目置 superseded（或 archived）。
 *
 * ⚠️ 安全设计：
 *   ① 默认 **dryRun**（不带 dryRun:false 就只预览），因为合并会改 N 条的 status。
 *   ② **跨类目必须显式给 category** —— 不然会把两个类目的东西悄悄塞进其中一个。
 *   ③ 源条目**不删**，只改 status；随时能 /edit 改回 active。
 *   ④ 新标题默认取第一条的标题，可用 title 覆盖；rel 已存在时 saveItem 会更新那一条（幂等）。
 */
export async function consolidateItems(db, opts = {}) {
  const rawIds = Array.isArray(opts.ids) ? opts.ids : []
  const ids = [...new Set(rawIds.map(Number).filter(n => Number.isFinite(n)))]
  if (ids.length < 2) throw new Error('ids 至少要 2 条（合并单条没有意义）')

  const rows = []
  for (const id of ids) {
    const r = db.prepare('SELECT * FROM items WHERE id=?').get(id)
    if (r) rows.push(r)
  }
  if (rows.length < 2) throw new Error(`按 id 只找到 ${rows.length} 条（给了 ${ids.length} 个）`)

  const statuses = [...new Set(rows.map(r => String(r.status || 'active')))]
  if (statuses.includes('archived') && !opts.includeArchived) {
    throw new Error('这组里有 archived 条目；要连它们一起合并请显式传 includeArchived:true')
  }

  const cats = [...new Set(rows.map(r => r.category))]
  const category = String(opts.category || (cats.length === 1 ? cats[0] : ''))
  if (!category) {
    throw new Error(`这 ${rows.length} 条分属 ${cats.length} 个类目（${cats.join('、')}），合并必须显式给 category`)
  }

  const title = String(opts.title || rows[0].title)
  const body = String(opts.body || rows.map(r => `### ${r.title}\n\n${String(r.body || '').trim()}`).join('\n\n---\n\n'))
  const summary = opts.summary != null ? String(opts.summary) : (rows[0].summary || undefined)
  const mode = String(opts.mode || 'supersede')
  if (!['supersede', 'archive'].includes(mode)) throw new Error('mode 只能是 supersede（置为被取代）或 archive（置为归档）')

  if (opts.dryRun !== false) {
    return {
      dryRun: true,
      wouldCreate: { title, category, bodyChars: [...body].length, summary: summary ?? null },
      wouldMark: { mode, ids: rows.map(r => r.id), titles: rows.map(r => String(r.title).slice(0, 40)) },
      note: '这是预览，没写也没改。要真合并请再发一次并带 dryRun:false',
    }
  }

  const created = await saveItem(db, {
    title, category, body, summary,
    domain: opts.domain || rows[0].domain || 'memory',
    track: opts.track || rows[0].track || undefined,
    scope: opts.scope || rows[0].scope || undefined,
    section: opts.section || undefined,
    inject_kind: opts.inject_kind || undefined,
    source: 'consolidate',
    by: opts.by || opts.actor || 'api',
    note: opts.note || (`合并 ${rows.length} 条：` + rows.map(x => '#' + x.id).join(', ')),
  })
  const nid = created.id

  const marked = []
  for (const row of rows) {
    if (row.id === nid) continue                     // 目标自己那条不再改状态
    try {
      await editItem(db, {
        id: row.id,
        status: mode === 'supersede' ? 'superseded' : 'archived',
        note: `并入 #${nid}`,
        by: opts.by || opts.actor || 'api',
      })
      marked.push(row.id)
    } catch (e) {
      marked.push(`#${row.id} 失败：${e.message}`)
    }
  }

  logEventAs(db, 'consolidate', { target: nid, sources: rows.map(r => r.id), mode, category })
  return {
    ok: true, dryRun: false,
    id: nid, title, category,
    sources: rows.map(r => r.id), marked, mode,
    note: `已合并成 #${nid}；源条目 ${marked.length} 条置为 ${mode === 'supersede' ? 'superseded' : 'archived'}（没删，可 /edit 改回）`,
  }
}
