// 检索 Provider 注册表 —— 把「怎么检索」抽成可插拔的
//
// ⭐ 照搬 dsh-memento 的三角色 seam（`lib/retrieval.mjs` 读过后确认；
//    PerryLink/dsh-memento，Apache-2.0，仅采纳结构与降级语义，代码为独立实现）：
//    · Service Definition：RetrievalProvider 契约 + Registry
//    · Provider：内置的实现（substring 降级 / vector 语义）
//    · Consumer：调用方（recall / multi）
//
// ⭐ 核心价值＝**优雅降级**：向量模型加载不了、或者向量库里没这条的向量时，
//    自动退回子串匹配，而不是整个检索崩掉。memento 就是这么做的
//    （"经探测 embedding provider 可用才启用，否则优雅降级回 substring"）。
//
// 为什么这很重要：我这套依赖 onnxruntime + 23MB 模型，换台机器、模型文件缺了、
// CPU 不支持，都可能起不来。**检索是记忆库的命根子，不能因为"增强项"挂掉就全废。**

/** 内置的 substring 检索器（零依赖，永远可用） */
export class SubstringRetriever {
  constructor() {
    this.id = 'substring'
    this.name = '子串匹配'
    this.description = '大小写不敏感子串过滤，按热度排序（零依赖兜底）'
    this.kind = 'substring'
  }
  /**
   * @param query 检索词
   * @param candidates [{id, text, readCount?, verifiedAt?}]
   * @returns 命中（按热度排序，不截断）
   */
  retrieve(query, candidates) {
    const q = String(query || '').toLowerCase().trim()
    if (!q) return []
    return candidates
      .filter(c => String(c.text || '').toLowerCase().includes(q))
      .sort(rankOrder)
  }
}

/** 向量检索器（消费现成的向量库，不自己算） */
export class VectorRetriever {
  /**
   * @param opts.search 一个 (query, topK) => [{id, score}] 的函数（由调用方注入，
   *                    这样这个模块不 import embed/recall，保持零依赖、可单测）
   */
  constructor(opts = {}) {
    if (typeof opts.search !== 'function') throw new Error('VectorRetriever 需要一个 search 函数')
    this.search = opts.search
    this.id = 'vector'
    this.name = '向量语义'
    this.description = '把查询与条目编码到同空间，按余弦相似度召回（语义匹配）'
    this.kind = 'vector'
  }
  async retrieve(query, candidates) {
    const hits = await this.search(query, Math.max(candidates.length, 20))
    const scoreOf = new Map(hits.map(h => [h.id, h.score]))
    // 只保留候选里有的（保证可见性/状态过滤已生效）
    return candidates
      .filter(c => scoreOf.has(c.id))
      .map(c => ({ ...c, score: scoreOf.get(c.id) }))
      .sort((a, b) => (b.score || 0) - (a.score || 0))
  }
}

/** 稳定排序：读过次数降序 → 更新时间降序 → id 升序（与 memento 的 rankOrder 同） */
export function rankOrder(a, b) {
  return (b.readCount ?? 0) - (a.readCount ?? 0)
    || (b.verifiedAt ?? 0) - (a.verifiedAt ?? 0)
    || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0)
}

/** 注册表 */
export class RetrievalRegistry {
  constructor() {
    this.providers = new Map()
  }
  register(provider) {
    if (!provider || typeof provider.id !== 'string' || typeof provider.retrieve !== 'function') {
      throw new Error('provider 必须有 id 和 retrieve()')
    }
    this.providers.set(provider.id, provider)
    return this
  }
  get(id) { return this.providers.get(id) || null }
  list() {
    return [...this.providers.values()].map(p => ({
      id: p.id, name: p.name, description: p.description, kind: p.kind,
    }))
  }
  /**
   * 降级取用：要的那个不在，就退到 substring（**永远不返回 null**）
   * @returns {provider, degraded, note}
   */
  pick(id) {
    const want = id || 'vector'
    const hit = this.providers.get(want)
    if (hit) return { provider: hit, degraded: false, note: null }
    const fallback = this.providers.get('substring')
    if (!fallback) throw new Error('连 substring 兜底检索器都没注册 —— 这是配置错误')
    return { provider: fallback, degraded: true, note: `检索器 '${want}' 不可用，已降级到子串匹配` }
  }
}

/** 建一个带内置兜底的注册表（调用方可再注册自己的） */
export function createRegistry({ vectorSearch = null } = {}) {
  const reg = new RetrievalRegistry()
  reg.register(new SubstringRetriever())
  if (typeof vectorSearch === 'function') {
    reg.register(new VectorRetriever({ search: vectorSearch }))
  }
  return reg
}
