// 导出与索引：catalog（总索引）/ export（导出 md）/ describe（类目说明）
// ⚠️ 定位：这些产物是**给人看的、给向量图谱显示的**；
//    我（模型）读内容一律走 /get，不直接读文件。
import { writeFileSync, mkdirSync, existsSync, readdirSync, unlinkSync, rmdirSync, copyFileSync } from 'node:fs'
import { join } from 'node:path'
import { PATHS } from './paths.mjs'
import { listAttachments, renderAttachmentsMd } from './attachments.mjs'
import { handoverWorkspace, handoverWorkspaceLabel } from './domain.mjs'

/** 文件名安全化：Windows 不允许 \ / : * ? " < > |，标题里常见 */
function safeName(s) {
  return String(s)
    .replace(/[\\/:*?"<>|]/g, '_')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, 80) || 'untitled'
}

function parseArr(s) {
  try { return JSON.parse(s || '[]') } catch { return [] }
}

/** 生成总索引文本（等价 2.0 的 索引.mjs 产出 _总索引.md） */
export function buildCatalog(db, opts = {}) {
  // ⭐ 2026-10-31 用户定：「所有交接单独建索引，不要跟记忆的混一起」
  //    ⇒ 默认只出**记忆**的索引；交接走 buildHandoverCatalog（单独一份）。
  const domain = opts.domain || 'memory'
  const rows = db.prepare(`
    SELECT id, title, category, tag, mtime, summary, aliases, domain
    FROM items WHERE status != 'archived' AND COALESCE(domain,'memory') = ?
    ORDER BY category, mtime DESC, id DESC
  `).all(domain)
  const byCat = new Map()
  for (const r of rows) {
    if (!byCat.has(r.category)) byCat.set(r.category, [])
    byCat.get(r.category).push(r)
  }

  const lines = []
  lines.push('# 记忆库 3.0 · 总索引')
  lines.push('')
  lines.push(`> 自动生成，别手改。生成时间：${new Date().toLocaleString('zh-CN')}`)
  lines.push(`> 共 **${rows.length}** 条 / **${byCat.size}** 个类目`)
  lines.push('> ⚠️ 这里只有**记忆**；交接在 `交接/_交接索引.md`，两套分开。')
  lines.push('')
  lines.push('## 类目一览')
  lines.push('')
  lines.push('| 类目 | 条数 |')
  lines.push('|---|---|')
  const cats = Array.from(byCat.entries()).sort((a, b) => b[1].length - a[1].length)
  for (const [cat, list] of cats) lines.push(`| ${cat} | ${list.length} |`)
  lines.push('')

  for (const [cat, list] of cats) {
    lines.push(`## ${cat}（${list.length}）`)
    lines.push('')
    for (const it of list) {
      const sm = it.summary ? '：' + String(it.summary).replace(/\s+/g, ' ').slice(0, 60) : ''
      lines.push(`- **${it.title}**${sm}`)
    }
    lines.push('')
  }
  return { text: lines.join('\n'), count: rows.length, categories: byCat.size }
}

/**
 * 交接的独立索引 —— **按工作区分组**（用户要「里面照工作区分类」）。
 * 结构：先一张工作区总表，再按工作区分节、节内按日期倒序。
 */
export function buildHandoverCatalog(db) {
  const rows = db.prepare(`
    SELECT id, title, category, tag, mtime, summary, workspace_key
    FROM items WHERE status != 'archived' AND COALESCE(domain,'memory') = 'handover'
    ORDER BY mtime DESC, id DESC
  `).all()

  const byWs = new Map()
  for (const r of rows) {
    const ws = handoverWorkspaceLabel(handoverWorkspace(r))
    if (!byWs.has(ws)) byWs.set(ws, [])
    byWs.get(ws).push(r)
  }

  const lines = []
  lines.push('# 记忆库 3.0 · 交接索引')
  lines.push('')
  lines.push(`> 自动生成，别手改。生成时间：${new Date().toLocaleString('zh-CN')}`)
  lines.push(`> 共 **${rows.length}** 条 / **${byWs.size}** 个工作区`)
  lines.push('> ⚠️ 交接是**流水账**，2.0 池子那边还在写，随时会追加。记忆在 `_总索引.md`，两套分开。')
  lines.push('')
  lines.push('## 工作区一览')
  lines.push('')
  lines.push('| 工作区 | 条数 | 最新日期 |')
  lines.push('|---|---|---|')
  const wss = Array.from(byWs.entries()).sort((a, b) => b[1].length - a[1].length)
  for (const [ws, list] of wss) {
    const newest = list[0]?.mtime || '-'
    lines.push(`| ${ws} | ${list.length} | ${newest} |`)
  }
  lines.push('')

  for (const [ws, list] of wss) {
    lines.push(`## ${ws}（${list.length}）`)
    lines.push('')
    for (const it of list) {
      const sm = it.summary ? '：' + String(it.summary).replace(/\s+/g, ' ').slice(0, 60) : ''
      lines.push(`- **${it.mtime || '-'}** —— **${it.title}**${sm}`)
    }
    lines.push('')
  }
  return { text: lines.join('\n'), count: rows.length, workspaces: byWs.size }
}

/**
 * 把整库导出成 md 文件夹。
 * ⭐ 结构（2026-10-31 用户定：**有没有附件都要有文件夹**）：
 *   exports/<类目>/[常规]标题/index.md   ← 正文
 *   exports/<类目>/[常规]标题/<附件文件> ← 附件（从 data/attachments/<id>/ 拷过来）
 *
 * ⭐⭐ 2026-10-31 用户追加：「交接单独建一个类目，里面照工作区分类，
 *     所有交接单独建索引，不要跟记忆的混一起」
 *   ⇒ **交接走另一套目录**：`exports/交接/<工作区>/<日期-标题>/index.md`，
 *     不进 `exports/` 的类目编号序列；索引也各出一份（`_总索引.md` vs `交接\_交接索引.md`）。
 */
export function exportAll(db, outDir, opts = {}) {
  if (!existsSync(outDir)) mkdirSync(outDir, { recursive: true })
  const domain = opts.domain || 'memory'   // memory | handover | all
  const rows = db.prepare(`
    SELECT id, title, category, tag, mtime, summary, summary_head, body, aliases, keywords, version, source, status, domain, workspace_key
    FROM items WHERE status != 'archived'
    ${domain === 'all' ? '' : `AND COALESCE(domain,'memory') = ?`}
    ORDER BY category, id
  `).all(...(domain === 'all' ? [] : [domain]))

  let written = 0, copied = 0, withAttach = 0
  const usedDirs = new Set()
  const seqMap = loadCategorySeq(db)
  for (const r of rows) {
    // ⭐ 交接走另一套目录：exports/交接/<工作区>/<条目>
    //    记忆走原来的：exports/<NN_类目>/<条目>
    const isHandover = (r.domain || 'memory') === 'handover'
    const catDir = isHandover
      ? join(outDir, '交接', handoverWorkspaceLabel(handoverWorkspace(r)))
      : join(outDir, categoryFolderName(r.category, seqMap.get(r.category)))
    if (!existsSync(catDir)) mkdirSync(catDir, { recursive: true })

    // 条目文件夹：用统一的 itemFolderName（带编号 id），同名再加序号，避免互相覆盖
    const base = itemFolderName(r)
    let dirName = base
    let n = 2
    while (usedDirs.has(catDir + '\\' + dirName)) dirName = base + '_' + (n++)
    usedDirs.add(catDir + '\\' + dirName)
    const itemDir = join(catDir, dirName)
    if (!existsSync(itemDir)) mkdirSync(itemDir, { recursive: true })

    const aliases = parseArr(r.aliases)
    const keywords = parseArr(r.keywords)
    const meta = [
      `- **编号**：${r.id}`,                        // ⭐ 编号写在正文里，万一文件夹被改名也找得回来
      `- **类目**：${r.category}`,
      `- **日期**：${r.mtime || '-'}`,
      `- **状态**：${r.status || 'active'}　**版本**：${r.version || 1}　**来源**：${r.source || '-'}`,
    ]
    if (r.summary_head) meta.push(`- **摘要头**：${String(r.summary_head).replace(/\s+/g, ' ')}`)
    if (r.summary) meta.push(`- **摘要**：${String(r.summary).replace(/\s+/g, ' ')}`)
    if (aliases.length) meta.push(`- **现象别名**：${aliases.join(' / ')}`)
    if (keywords.length) meta.push(`- **关键词**：${keywords.join(' / ')}`)

    // 附件：库里的清单 → 拷真身进条目文件夹
    const atts = listAttachments(db, r.id)
    if (atts.length) withAttach++
    for (const a of atts) {
      const src = a.path   // listAttachments 已经带绝对路径
      try { if (src && existsSync(src)) { copyFileSync(src, join(itemDir, a.filename)); copied++ } } catch {}
    }

    const md = [
      `# ${r.tag === '历史' ? '[历史]' : '[常规]'}${r.title}`,
      '',
      ...meta,
      '',
      '---',
      '',
      r.body || '',
      ...(atts.length ? ['', renderAttachmentsMd(atts)] : []),
      '',
      '---',
      `> 由记忆库 3.0 导出 · id=${r.id} · 生成于 ${new Date().toLocaleString('zh-CN')}`,
      '> ⚠️ 这是**导出的视图**，真相在库里；要改内容请走接口，别直接改本文件。',
      '',
    ].join('\n')

    writeFileSync(join(itemDir, 'index.md'), md, 'utf8')
    written++
  }
  return { written, copied, withAttach, outDir }
}

/**
 * 条目的文件夹名 —— exportAll 和 describeCategory 必须用同一套规则，否则链接点不进去。
 * ⭐ 2026-10-31 用户定：**每个记忆文件都带编号 id**（后端自动给），
 *    这样光看文件路径就知道是第几号记忆，能直接 /get?id=123，系统也排得稳。
 *    形如：0001-[常规]Start-Process 的两个坑
 */
export function itemFolderName(r) {
  const id = String(r.id ?? 0).padStart(4, '0')
  return `${id}-${r.tag === '历史' ? '[历史]' : '[常规]'}${safeName(r.title)}`
}

/** 类目编号（01..42）—— 用户要求：光看条目编号不知道是哪类，得「类目编号 + 条目编号」一起看 */
export function categorySeq(db, name) {
  try {
    const r = db.prepare('SELECT seq FROM categories WHERE name = ?').get(String(name))
    return r ? r.seq : null
  } catch { return null }
}

export function loadCategorySeq(db) {
  try {
    return new Map(db.prepare('SELECT seq, name FROM categories').all().map(r => [r.name, r.seq]))
  } catch { return new Map() }
}

export function categoryFolderName(category, seq = null) {
  const base = safeName(String(category).replace(/\\/g, '_'))
  return seq != null ? `${String(seq).padStart(2, '0')}_${base}` : base
}

/** 生成某类目的 _说明.md（等价 2.0 的 修说明.mjs） */
export function describeCategory(db, category, existingText = '') {
  const rows = db.prepare(`
    SELECT id, title, summary, tag FROM items
    WHERE category = ? AND status != 'archived'
    ORDER BY mtime DESC, id DESC
  `).all(category)
  if (!rows.length) return { text: '', count: 0 }

  const lines = []
  // ⭐ 2026-10-31：旧正文里如果自带一级标题（2.0 的 `_说明.md` 有 `# 判据`），
  //    就别再顶一个 `# 类目\子类目`，否则出现**两个 h1**（我踩过，渲染出来很难看）。
  const hasH1 = /^\s*#\s+\S/m.test(existingText || '')
  if (!hasH1) {
    lines.push(`# ${category}`)
    lines.push('')
  }
  if (existingText) {
    // 保留原有正文（去掉旧的链接区），只重写条目列表
    const cleaned = existingText
      .split('\n')
      .filter(l => !/^\s*-\s*\[\[.*\]\].*$/.test(l))
      .join('\n')
      .replace(/\n{3,}/g, '\n\n')
      .trim()
    if (cleaned) { lines.push(cleaned); lines.push('') }
  }
  lines.push(`> 共 **${rows.length}** 条 · 自动生成于 ${new Date().toLocaleString('zh-CN')}`)
  lines.push('')
  const catDir = categoryFolderName(category, categorySeq(db, category))
  for (const r of rows) {
    const sm = r.summary ? '：' + String(r.summary).replace(/\s+/g, ' ').slice(0, 70) : ''
    // 条目在 <类目>/<文件夹>/index.md ⇒ 链接要带路径，否则 Obsidian 里几十个 index 分不清
    lines.push(`- [[${catDir}/${itemFolderName(r)}/index|${r.title}]]${sm}`)
  }
  lines.push('')
  return { text: lines.join('\n'), count: rows.length }
}

/** 清空导出目录（重导出前用，避免残留旧文件） */
export function clearDir(dir) {
  if (!existsSync(dir)) return 0
  let n = 0
  for (const e of readdirSync(dir, { withFileTypes: true })) {
    const p = join(dir, e.name)
    if (e.isDirectory()) {
      n += clearDir(p)
      try { if (!readdirSync(p).length) rmdirSync(p) } catch {}   // 目录要用 rmdir，unlink 删不掉
    } else { try { unlinkSync(p); n++ } catch {} }
  }
  return n
}
