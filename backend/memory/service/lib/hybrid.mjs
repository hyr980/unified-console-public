// 混合检索：BM25（minisearch）+ 向量 双路召回 → RRF 融合 → MMR 去冗余
import MiniSearch from 'minisearch'
import { sectionTitles, sectBm25On } from './text.mjs'
import { isFactQuery, searchFacts } from './factindex.mjs'

/**
 * 中文 2-gram 切分：minisearch 默认按空格分词，中文没空格会整个当一个词。
 * 短条目检索用 bigram 足够，不引 jieba（多一层依赖、还得加载词典）。
 */
function tokenize(text) {
  const s = String(text || '').toLowerCase()
  const out = []
  // 英文/数字按词
  for (const m of s.matchAll(/[a-z0-9_]+/g)) if (m[0].length >= 2) out.push(m[0])
  // 中文按 bigram
  const zh = s.replace(/[^\u4e00-\u9fa5]/g, '')
  for (let i = 0; i < zh.length - 1; i++) out.push(zh.slice(i, i + 2))
  if (zh.length === 1) out.push(zh)
  return out
}

let _mini = null
let _miniCount = 0
let _miniSumLen = 0

/** 建/重建 BM25 索引 */
export function buildBM25(db) {
  // 与向量路保持同一口径：归档条目不进索引
  // ⭐ 2026-11-03 加：**竞争档（origin='pool'）不进 BM25 索引**。三个库的分工用户定死了：
  //    静态层＝向量＋关键词、交接＝时间＋关键词、**竞争档＝只有关键词**（走 /pool 那条道）。
  //    ⚠️ 这条不加的后果比向量那条更严重：池子 2462 条占全库 83%，
  //    实测搜「沙箱 schannel HTTPS 失败」，top-8 **全是池子条目**，静态层的真答案一条进不来。
  //    池子要关键词搜就走 /pool?q=（它按工作区＋事件类别＋热度排），不跟静态层抢这张索引。
  const where = "status != 'archived' AND COALESCE(origin, '') <> 'pool'"
  const row = db.prepare(
    `SELECT COUNT(*) AS n, COALESCE(SUM(LENGTH(body)),0) AS sumLen FROM items WHERE ${where}`).get()
  // ⚠️ 判据必须是「条数 ＋ 正文总长」两个一起（用户 2026-10-31 定）：
  //    只看条数的话，`/edit append` 往已有条目尾部并回一节，条数不变 ⇒ **索引永不重建**，
  //    并回去的事实关键词层面完全够不着（这是"尾部小节检索不到"的另一半真因）。
  if (_mini && _miniCount === row.n && _miniSumLen === row.sumLen) return _mini
  const rows = db.prepare(
    `SELECT id, title, category, rel, aliases, body, COALESCE(domain,'memory') AS domain FROM items WHERE ${where}`
  ).all()
  const mini = new MiniSearch({
    idField: 'id',
    // 别名也进 BM25：现象词能直接打到条目上；小节标题权重略高于别名（它是结构线索，不是凑的词）
    fields: ['title', 'aliases', 'sections'],
    storeFields: ['title', 'category', 'rel', 'domain'],
    tokenize,
    searchOptions: { tokenize, boost: { title: 1.5, aliases: 1, sections: 1.2 }, fuzzy: false, prefix: false },
  })
  mini.addAll(rows.map(r => {
    let al = ''
    try { al = JSON.parse(r.aliases || '[]').join(' ') } catch { al = '' }
    return {
      id: r.id, title: r.title, aliases: al, category: r.category, rel: r.rel, domain: r.domain,
      // ⭐ 只把抽出来的小节标题进索引，正文本身不进（口径与 indexText 一致，共用 sectionTitles）
      //    MEM3_SECT_BM25=0 可单独关掉这一路做归因实验（见 lib/text.mjs 的开关说明）
      sections: sectBm25On() ? sectionTitles(r.body).join(' ') : '',
    }
  }))
  _mini = mini
  _miniCount = row.n
  _miniSumLen = row.sumLen
  return mini
}

export function invalidateBM25() { _mini = null; _miniCount = 0; _miniSumLen = 0 }

/** BM25 检索，返回 [{id, score, rank}]；opts.domains＝只在指定域里召回
 *
 * ⭐ 2026-11-02 加查询路由（opts.routeFacts，默认关）：
 *   概念查询 → 完全走原索引（一个字节都没改，概念侧零损失）；
 *   事实查询 → 额外走 facts 索引（只装 body），两路 RRF 合并。
 *
 *   为什么做成开关默认关：接入 searchHybrid 融合层还没验（见 lib/factindex.mjs 头注释），
 *   先把单路验透、默认不改变现有行为，验过了再打开。
 */
export function searchBM25(db, query, topK = 20, opts = {}) {
  const mini = buildBM25(db)
  const domains = Array.isArray(opts.domains) && opts.domains.length ? new Set(opts.domains) : null
  const runQuery = (engine) => {
    let hits = []
    try { hits = engine.search(query, { tokenize }) } catch { hits = [] }
    if (domains) hits = hits.filter(h => domains.has(h.domain || 'memory'))
    return hits
  }

  let hits = runQuery(mini)

  // 事实式查询：概念路 ＋ facts 路按 RRF 合并，**facts 路权重 50**。
  //
  // ⚠️ 2026-11-02 二次调参（初版用等权 1，实测偏低）：被路由的 710 个事实题上扫权重——
  //    权重 1 → @5 57.5% / MRR 0.4488；5 → 71.1% / 0.5019；20 → 73.5% / 0.5523；
  //    50 → 74.1% / 0.5740；只走 facts → 73.7% / 0.5771。
  //    ⇒ **概念路在事实查询时基本是拖累**（它拿不到正文，只会往里塞噪声）。
  //    选 50 而不是"只走 facts"：两者效果几乎一样（差 0.4pp），但留一点概念路
  //    能保住那 0.4% 只有概念路找得到的（实测 3/710，如 `<workspace>`、`DSH` 这类
  //    标题里就有、正文里反而没有的短标识）。
  if (opts.routeFacts && isFactQuery(query)) {
    const W = 50
    const factHits = searchFacts(db, query, Math.max(topK, 50), opts)
    const byId = new Map()
    hits.slice(0, Math.max(topK, 50)).forEach((h, i) => byId.set(h.id, { h, rr: 1 / (60 + i + 1) }))
    factHits.forEach((h) => {
      const cur = byId.get(h.id)
      if (cur) cur.rr += W / (60 + h.rank)
      else byId.set(h.id, { h: { id: h.id, score: h.score }, rr: W / (60 + h.rank) })
    })
    hits = [...byId.values()].sort((a, b) => b.rr - a.rr).map(x => x.h)
  }

  return hits.slice(0, topK).map((h, i) => ({ id: h.id, score: h.score, rank: i + 1 }))
}

/**
 * RRF（倒数排名融合）：score = Σ 1/(k + rank_i)
 * k 取 60 是论文推荐值（Cormack et al. 2009, SIGIR）；不需要归一化，两路分数尺度不同也不会被压倒。
 */
export function rrf(lists, k = 60) {
  const acc = new Map()
  for (const list of lists) {
    for (const item of list) {
      const prev = acc.get(item.id) || { id: item.id, score: 0, sources: [] }
      prev.score += 1 / (k + item.rank)
      prev.sources.push(item.rank)
      acc.set(item.id, prev)
    }
  }
  return Array.from(acc.values()).sort((a, b) => b.score - a.score)
}

/**
 * MMR（最大边际相关）：λ·sim(q,d) − (1−λ)·max sim(d, 已选)
 * 防止返回一堆几乎一样的条目。算法出自 Carbonell & Goldstein 1998, SIGIR。
 * @param candidates [{id, sim}]  已按向量相似度排好
 * @param simFn (idA, idB) => number   两条之间的相似度
 */
export function mmr(candidates, simFn, lambda = 0.7, topK = 5) {
  const selected = []
  const pool = candidates.slice()
  while (selected.length < topK && pool.length) {
    let bestIdx = 0
    let bestScore = -Infinity
    for (let i = 0; i < pool.length; i++) {
      const c = pool[i]
      let maxSim = 0
      for (const s of selected) {
        const v = simFn(c.id, s.id)
        if (v > maxSim) maxSim = v
      }
      const score = lambda * c.sim - (1 - lambda) * maxSim
      if (score > bestScore) { bestScore = score; bestIdx = i }
    }
    selected.push(pool[bestIdx])
    pool.splice(bestIdx, 1)
  }
  return selected
}

