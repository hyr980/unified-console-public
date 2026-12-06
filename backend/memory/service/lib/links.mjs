// 记忆之间的相关性（2026-11-01 第 6 步）—— 见说明书 6.4
//
// ⭐ 只做「直接相关」，不做「多级联想」：
//    直接相关（A—B 一跳）要召回「讲同一件事但用词完全不同」的两条，这是向量抓不到的；
//    多级联想（A→B→C→D 无限扩散）噪音指数扩散，明确不做。
//
// 四种 kind，三种是既有机制的免费副产品：
//   abstract_of   抽象条目 → 它覆盖的具象条目   （7.5 命名时写，origin 的图版）
//   supersedes    新条目推翻旧条目              （写入时判 UPDATE/DELETE 自动写）
//   same_cluster  同一次聚类出的簇成员          （夜间整理聚类时写）
//   same_incident 同一次事故／同一个坑          （写入时由 Lead 判，不额外调模型）
//
// ⚠️ 边界：links **只用于检索召回**，不参与 D1–D5 的沉降判定 —— 别让它变成隐性的权重传播。

export const KINDS = ['abstract_of', 'supersedes', 'same_cluster', 'same_incident']

export const SCHEMA_LINKS = `
CREATE TABLE IF NOT EXISTS links (
  src        INTEGER NOT NULL,
  dst        INTEGER NOT NULL,
  kind       TEXT NOT NULL,
  created_at INTEGER,
  PRIMARY KEY (src, dst, kind)
);
CREATE INDEX IF NOT EXISTS idx_links_src ON links(src);
CREATE INDEX IF NOT EXISTS idx_links_dst ON links(dst);
`

/** 建/修表（幂等；不应在服务启动的 hot path 里频繁调） */
export function ensureLinks(db) {
  db.exec(SCHEMA_LINKS)
}

/** 加一条无向链接（两个方向都写，方便两侧都能一跳展开） */
export function addLink(db, a, b, kind, now = Date.now()) {
  const x = Number(a), y = Number(b)
  if (!Number.isFinite(x) || !Number.isFinite(y) || x === y) return 0
  if (!KINDS.includes(kind)) throw new Error(`未知 kind: ${kind}`)
  const stmt = db.prepare('INSERT OR IGNORE INTO links (src, dst, kind, created_at) VALUES (?, ?, ?, ?)')
  const r1 = Number(stmt.run(x, y, kind, now).changes || 0)
  const r2 = Number(stmt.run(y, x, kind, now).changes || 0)
  return r1 + r2
}

/** 批量加（同一簇内的两两相连，簇大小要限，别炸） */
export function linkCluster(db, ids, kind = 'same_cluster', maxMembers = 12, now = Date.now()) {
  const list = [...new Set(ids.map(Number).filter(Number.isFinite))].slice(0, maxMembers)
  let n = 0
  for (let i = 0; i < list.length; i++) {
    for (let j = i + 1; j < list.length; j++) n += addLink(db, list[i], list[j], kind, now)
  }
  return { members: list.length, links: n }
}

/**
 * 一跳扩展：给定一批已命中的 id，返回它们的**直接邻居**，不含自己、不含已命中的。
 * ⚠️ 绝不递归（邻居的邻居不展开）。
 * @returns Map<neighborId, {via: 源 id, kind}>
 */
export function expandOneHop(db, ids, { limit = 5, kinds = KINDS } = {}) {
  const seeds = [...new Set(ids.map(Number).filter(Number.isFinite))]
  if (!seeds.length) return new Map()
  const seedSet = new Set(seeds)
  const ph = seeds.map(() => '?').join(',')
  const kph = kinds.map(() => '?').join(',')
  const rows = db.prepare(`
    SELECT src, dst, kind FROM links
    WHERE src IN (${ph}) AND kind IN (${kph})
    ORDER BY src, kind
  `).all(...seeds, ...kinds)

  const out = new Map()
  for (const r of rows) {
    const n = Number(r.dst)
    if (seedSet.has(n) || out.has(n)) continue
    out.set(n, { via: Number(r.src), kind: r.kind })
    if (out.size >= limit) break
  }
  return out
}

/** 取几条邻居的展示信息（给检索结果补元数据用） */
export function neighborMeta(db, idMap) {
  const ids = [...idMap.keys()]
  if (!ids.length) return []
  const ph = ids.map(() => '?').join(',')
  const rows = db.prepare(`
    SELECT i.id, i.title, i.category, COALESCE(i.summary_head,'') AS head, i.tier,
           c.seq AS categorySeq
    FROM items i LEFT JOIN categories c ON c.name = i.category
    WHERE i.id IN (${ph})
  `).all(...ids)
  return rows.map(r => ({ ...r, linkedVia: idMap.get(r.id) }))
}

/** 统计（放到 /stats 或健康检查里看有没有真在建） */
export function linkStats(db) {
  try {
    const total = db.prepare('SELECT COUNT(*) c FROM links').get().c
    const byKind = db.prepare('SELECT kind, COUNT(*) n FROM links GROUP BY kind').all()
    return { total, byKind: byKind.map(x => `${x.kind}=${x.n}`).join(' ') }
  } catch {
    return { total: 0, byKind: '', note: 'links 表还没建' }
  }
}

export default { ensureLinks, addLink, linkCluster, expandOneHop, neighborMeta, linkStats, KINDS }