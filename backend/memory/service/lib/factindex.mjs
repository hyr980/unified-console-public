// 查询路由（2026-11-02）：概念索引完全不动，另建一个只装 body 的事实索引
//
// 为什么需要它（实测链条见 调研\13、15 号报告）：
//   只用 title+aliases 的 BM25，事实式查询只找回 26.1% —— 正文里的 73.9% 事实
//   （`DSH_HOME`、`/setup/state`、`EPERM` 这类）用它自己的原文都召不回所属条目。
//
// 为什么不能直接把 body 塞进原索引：
//   实测三条路全死（15 号报告）——
//     ① 直接加 body 字段：BM25 单路 @1 34→37，但**混合检索退步** @1 44→43、@5 50→49
//     ② 扫 body 权重 0~0.7：没有任何一个能打平基线
//     ③ 双索引直接 RRF 合并：概念题 @1 崩到 25/50
//   根因：body 进同一索引会改变 BM25 的文档长度归一化（|d| 与 avgdl），
//   权重改的是算分加成、长度改的是分母，所以权重救不了。
//
// 本模块的做法：**概念索引一个字节都不改**，另建独立 facts 索引；
// 只有"看起来像事实式查询"的问题才走 facts 索引，其余完全走原路 —— 概念侧零损失。
//
// ⚠️ 当前状态：只接入 searchBM25 单路（2026-11-02 实测通过）。
//    接入 searchHybrid（向量＋BM25 RRF 融合层）是下一步，需另验。
import MiniSearch from 'minisearch'

/** 中文 2-gram 切分（与 hybrid.mjs 保持同一口径，别各写一套） */
function tokenize(text) {
  const s = String(text || '').toLowerCase()
  const out = []
  for (const m of s.matchAll(/[a-z0-9_]+/g)) if (m[0].length >= 2) out.push(m[0])
  const zh = s.replace(/[^\u4e00-\u9fa5]/g, '')
  for (let i = 0; i < zh.length - 1; i++) out.push(zh.slice(i, i + 2))
  if (zh.length === 1) out.push(zh)
  return out
}

let _facts = null
let _factsCount = 0
let _factsSumLen = 0

/** 建/重建事实索引（只装 body）。判据与 buildBM25 一致：条数＋正文总长都变才重建 */
export function buildFactsIndex(db) {
  // ⭐ 2026-11-03 与 buildBM25 同口径：竞争档（origin='pool'）不进事实索引。
  //    三条路（向量／BM25／facts）只要有一条漏了，池子就还能从那个口子挤进静态层检索。
  const where = "status != 'archived' AND COALESCE(origin, '') <> 'pool'"
  const row = db.prepare(
    `SELECT COUNT(*) AS n, COALESCE(SUM(LENGTH(body)),0) AS sumLen FROM items WHERE ${where}`).get()
  if (_facts && _factsCount === row.n && _factsSumLen === row.sumLen) return _facts
  const rows = db.prepare(
    `SELECT id, title, body, COALESCE(domain,'memory') AS domain FROM items WHERE ${where}`
  ).all()
  const mini = new MiniSearch({
    idField: 'id',
    fields: ['body'],
    storeFields: ['title', 'domain'],
    tokenize,
    searchOptions: { tokenize, fuzzy: false, prefix: false },
  })
  mini.addAll(rows.map(r => ({ id: r.id, title: r.title, domain: r.domain, body: String(r.body || '') })))
  _facts = mini
  _factsCount = row.n
  _factsSumLen = row.sumLen
  return mini
}

export function invalidateFacts() { _facts = null; _factsCount = 0; _factsSumLen = 0 }

/**
 * 判断一个查询是不是"事实式"（要找的是某个具体标识符，不是概念）。
 *
 * 判据来源：实测语料里事实式查询的形态（调研\13 号报告）
 *   ① 文件路径        <DSH_HOME>/dsh/data
 *   ② 反引号包着的     `DSH_HOME`
 *   ③ 纯 ASCII        DSH_HOME / EPERM / cordis_inspect_query
 *   ④ 全大写标识      EPERM / CS0246
 *   ⑤ 分层路径形态    a/b/c
 *
 * ⚠️ 保守原则：**宁可不走路由，也别误伤概念查询**。
 *    所以只认这几种"不像人话"的形态；任何含中文的正常问句都不路由。
 */
export function isFactQuery(query) {
  const s = String(query || '').trim()
  if (!s) return false
  if (/[A-Za-z]:\\/.test(s)) return true          // ① Windows 路径
  if (/`[^`]+`/.test(s)) return true              // ② 反引号
  if (/\b[A-Z][A-Z0-9_]{2,}\b/.test(s)) return true  // ④ 可先于③判，容忍混中文
  if (/[/\\][\w.\-]+[/\\]/.test(s)) return true   // ⑤ a/b/c
  // ③ 纯 ASCII：整体不含中文，且有 ≥2 个字母数字组成的 token
  if (!/[\u4e00-\u9fa5]/.test(s)) {
    const toks = s.match(/[A-Za-z0-9_]{2,}/g)
    if (toks && toks.length >= 1) return true
  }
  return false
}

/** 事实索引检索，返回与 searchBM25 同形状 [{id, score, rank}] */
export function searchFacts(db, query, topK = 20, opts = {}) {
  const mini = buildFactsIndex(db)
  const domains = Array.isArray(opts.domains) && opts.domains.length ? new Set(opts.domains) : null
  let hits = []
  try { hits = mini.search(query, { tokenize }) } catch { hits = [] }
  if (domains) hits = hits.filter(h => domains.has(h.domain || 'memory'))
  return hits.slice(0, topK).map((h, i) => ({ id: h.id, score: h.score, rank: i + 1 }))
}
