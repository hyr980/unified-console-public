// 多维度检索：一次返回四组，每组只给「标题+类目+摘要头」，要细节再 /get
// ⭐ 用户 2026-10-31 定的分层：这一层绝不给正文，也不给完整摘要。
import { searchHybrid, searchVector } from './recall.mjs'
import { makeSummaryHead } from './text.mjs'

const HEAD = (r) => {
  let h = r.summary_head
  if (!h) h = makeSummaryHead(r.summary)
  return String(h || '').replace(/\s+/g, ' ').trim()
}

// 统一成「给人扫一眼」的形态
function brief(db, ids, scoreOf = null) {
  if (!ids.length) return []
  const ph = ids.map(() => '?').join(',')
  const rows = db.prepare(`
    SELECT i.id, i.title, i.category, i.summary, i.summary_head, i.mtime, i.verified_at, c.seq AS catSeq
    FROM items i LEFT JOIN categories c ON c.name = i.category
    WHERE i.id IN (${ph})
  `).all(...ids)
  const byId = new Map(rows.map(r => [r.id, r]))
  return ids.map(id => {
    const r = byId.get(id)
    if (!r) return null
    const days = r.verified_at == null ? null : Math.floor((Date.now() - Number(r.verified_at)) / 86400000)
    return {
      id: r.id,
      catSeq: r.catSeq ?? null,
      category: r.category,
      title: r.title,
      head: HEAD(r),
      // ⭐ 老条目提示：别把过期结论当现在的事实用
      stale: r.verified_at == null || days >= 30,
      staleAgeDays: days,
      ...(scoreOf ? { score: +scoreOf(id).toFixed(4) } : {}),
    }
  }).filter(Boolean)
}

/**
 * 多维度检索
 * @param opts.perGroup 每组取几条（默认 5）
 * @param opts.domain   域（默认 memory；交接是流水账，不该混进日常检索）
 */
export async function searchMulti(db, query, { perGroup = 5, categoryHint = null, domain = 'memory' } = {}) {
  const t0 = Date.now()
  // ⭐ 分域条件（用户 2026-10-31：交接独立成域，不跟记忆混）
  const domFilter = domain === 'all' ? '' : `AND COALESCE(domain,'memory') = ?`
  const domParam = domain === 'all' ? [] : [domain]
  // ⭐ 域过滤下推进召回层（2026-10-31）：原先是"多取 4 倍再 filter"，
  //    实测 handover 有 102 条带向量，它们会占掉那 4 倍名额 ⇒ 本域该回来的反而没进候选。
  const domains = domain === 'all' ? null : [domain]

  // ① 相关：向量 + BM25 + RRF（域已在召回层筛掉，这里只截断）
  const relRaw = await searchHybrid(db, query, perGroup * 4, { domains })
  const rel = relRaw.filter(x => domain === 'all' || (x.domain || 'memory') === domain).slice(0, perGroup)
  const relIds = rel.map(x => x.id)
  const relScore = new Map(rel.map(x => [x.id, x.score || 0]))

  // ② 多样：MMR 去冗余（避免返回一堆几乎一样的条目）
  const divRaw = await searchHybrid(db, query, perGroup * 4, { useMMR: true, lambda: 0.7, domains })
  const div = divRaw.filter(x => domain === 'all' || (x.domain || 'memory') === domain)
  const divIds = div.slice(0, perGroup).map(x => x.id)

  // ③ 最近：最近写库/更新的（不是"最像"，是"最近动过"）
  const recentRows = db.prepare(`
    SELECT id FROM items WHERE status != 'archived' ${domFilter}
    ORDER BY COALESCE(verified_at, indexed_at) DESC, id DESC LIMIT ?
  `).all(...domParam, perGroup)
  const recentIds = recentRows.map(r => r.id)

  // ④ 同类：向量检索里最像的那条的类目，再把这个类目里的其它条目列出来
  //    ⚠️ 这是"顺着一条线索往旁边看"，不是"最像的那几条"
  let sameCat = []
  let sameCatName = categoryHint
  if (!sameCatName && rel.length) sameCatName = rel[0].category
  if (sameCatName) {
    const rows = db.prepare(`
      SELECT id FROM items WHERE category = ? AND status != 'archived' ${domFilter}
      ORDER BY COALESCE(verified_at, indexed_at) DESC, id DESC LIMIT ?
    `).all(sameCatName, ...domParam, perGroup + relIds.length)
    // 排掉已经在 related 里出现过的，避免四组全是同几条
    sameCat = rows.map(r => r.id).filter(id => !relIds.includes(id)).slice(0, perGroup)
  }

  const sameItems = brief(db, sameCat)
  return {
    query,
    tookMs: Date.now() - t0,
    related: brief(db, relIds, id => relScore.get(id) || 0),
    diverse: brief(db, divIds),
    recent: brief(db, recentIds),
    sameCategory: {
      category: sameCatName,
      categorySeq: sameItems[0]?.catSeq ?? null,
      items: sameItems,
    },
    note: '每组只给标题+类目+摘要头；要看完整摘要 /card?id=，要看正文 /get?id=',
  }
}
