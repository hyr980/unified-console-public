// 检索：向量召回（第一版只做这个，先跟 2.0 对表）
// 后续再加 BM25 / RRF / MMR —— 一步一验，别一次堆上去看不出是哪步出的问题。
import { blobToVec } from './db.mjs'
import { embed } from './embed.mjs'
import { searchBM25, rrf, mmr } from './hybrid.mjs'
import { isFactQuery } from './factindex.mjs'
import { activeReviveIds, REVIVE_BOOST } from './protocol/revive.mjs'

let _cache = null

/** 把全库向量读进内存（499 条 × 512 维 ≈ 1MB，常驻完全没压力） */
export function loadVectors(db) {
  // ⚠️ 归档的条目不进检索（status='archived'）。
  //
  // ⚠️⚠️ 2026-11-19 修（合并完发现的真缺陷）：`superseded` 原来**既不过滤也不降权**。
  //    架构说明书 7.6.4 第 2 条写的是「`status='superseded'` 只影响默认检索排序、**不过滤**；
  //    `/find` 仍能命中，靠 `latest_only` 开关区分」—— 而这两件事代码里**一件都没做**：
  //    既没有降权，也没有 `latest_only` 开关，连回执里都不带 `status`
  //    ⇒ 调用方**根本看不出某条已经被合并取代了**。
  //    实测（2026-11-19）：把 227+229 合并成 4048、把 257+259 合并成 4049 之后，
  //    搜「git 绝对路径」第一条仍是**已被取代的 227**，排在 4048 前面 —— 合并等于白做。
  //
  //    ⇒ 现在按架构做：**降权不剔除**（原文永不销毁那条规矩仍然成立）。
  //      具体在 applySupersededRank() 里，和回升加成同一个收口。
  // ⭐ 2026-11-03 加：**竞争档（origin='pool'）不进向量池**。三个库的分工是用户定的：
  //    静态层＝向量＋关键词、交接＝时间＋关键词、**竞争档＝只用关键词**。
  //    理由：池子正文随时改／删，向量建下去就是过期快照，语义检索反而召回死内容。
  //    这里在「读向量」这一处掐掉，是唯一的收口——searchVector / searchHybrid 都走它，
  //    漏在别处也没用。⚠️ 历史包袱：库里还有 1339 条 pool 向量（迁移时一次性全量补算留下的），
  //    物理上没删（删数据要用户点头），但它们**一条也进不来这里**了。
  const n = db.prepare(`
    SELECT COUNT(*) AS n FROM vectors v JOIN items i ON i.id = v.item_id
    WHERE i.status != 'archived' AND COALESCE(i.origin, '') <> 'pool'
  `).get().n
  if (_cache && _cache.count === n) return _cache
  const rows = db.prepare(`
    SELECT v.item_id AS id, v.dim AS dim, v.vec AS vec, i.title AS title, i.category AS cat,
           i.rel AS rel, COALESCE(i.summary_head, '') AS head, i.verified_at AS verifiedAt, c.seq AS catSeq,
           COALESCE(i.domain, 'memory') AS domain, COALESCE(i.track,'agent') AS track, COALESCE(i.scope,'user-global') AS scope,
           COALESCE(i.status,'active') AS status
    FROM vectors v JOIN items i ON i.id = v.item_id
    LEFT JOIN categories c ON c.name = i.category
    WHERE i.status != 'archived' AND COALESCE(i.origin, '') <> 'pool'
  `).all()
  const ids = []
  const titles = []
  const cats = []
  const catSeqs = []
  const rels = []
  const vecs = []
  // ⭐ 只带「摘要头」，不带完整摘要 —— 第一层就该这么短（用户 2026-10-31 定）
  const heads = []
  const verifies = []
  const domains = []
  const tracks = []
  const scopes = []
  const statuses = []
  let dim = 0
  for (const r of rows) {
    ids.push(r.id)
    titles.push(r.title)
    cats.push(r.cat)
    catSeqs.push(r.catSeq ?? null)
    rels.push(r.rel)
    heads.push(r.head || '')
    verifies.push(r.verifiedAt ?? null)
    domains.push(r.domain || 'memory')
    tracks.push(r.track || 'agent')
    scopes.push(r.scope || 'user-global')
    statuses.push(r.status || 'active')
    const v = blobToVec(r.vec)
    dim = v.length
    vecs.push(v)
  }
  _cache = { ids, titles, cats, catSeqs, rels, vecs, heads, verifies, domains, tracks, scopes, statuses, dim, count: rows.length }
  return _cache
}

/** 余弦（两边都已归一化，点积即余弦） */
function dot(a, b) {
  let s = 0
  for (let i = 0; i < a.length; i++) s += a[i] * b[i]
  return s
}

/**
 * 纯向量检索
 * @param opts.domains  数组＝只在这些域里召回（如 ['memory']）；空／不传＝全要。
 *                      ⭐ 过滤在**取前 topK 的时候跳过**，不是召回完再砍 ——
 *                      实测 `handover` 域有 102 条带着向量，事后砍会让它们**白占名额**、
 *                      把 memory 的候选挤出去（用户 2026-10-31 定的分域，这一层才落地）。
 * @returns {{ id, title, category, rel, score }[]}
 */
export async function searchVector(db, query, topK = 20, opts = {}) {
  const store = loadVectors(db)
  // ⚠️ 向量模型是可选依赖（发行版不随包分发 ONNX 权重）。
  //    模型缺失时这里必须**返回空**，让混合检索自动退化成纯 BM25，
  //    而不是把整个检索炸掉 —— 否则首次部署的人一个查询都发不出去。
  let qv
  try {
    ;[qv] = await embed([query])
  } catch {
    return []
  }
  const domains = Array.isArray(opts.domains) && opts.domains.length ? new Set(opts.domains) : null
  const scored = new Array(store.vecs.length)
  for (let i = 0; i < store.vecs.length; i++) {
    scored[i] = { i, score: dot(qv, store.vecs[i]) }
  }
  scored.sort((a, b) => b.score - a.score)
  const out = []
  for (let k = 0; k < scored.length && out.length < topK; k++) {
    const { i, score } = scored[k]
    const domain = store.domains?.[i] || 'memory'
    if (domains && !domains.has(domain)) continue
    out.push({
      id: store.ids[i], title: store.titles[i], category: store.cats[i],
      categorySeq: store.catSeqs[i], rel: store.rels[i], head: store.heads[i],
      verifiedAt: store.verifies[i], score,
      domain,
      track: store.tracks?.[i] || 'agent',
      scope: store.scopes?.[i] || 'user-global',
      // ⚠️ 必须带 status：不带的话调用方看不出这条**已经被合并取代**了
      status: store.statuses?.[i] || 'active',
    })
  }
  // 纯向量路也要吃 superseded 降权（事实查询走 BM25、概念走融合，这里是最容易漏的第三处）
  return applySupersededRank(out, opts)
}

export function invalidateCache() { _cache = null }

/**
 * 已被合并/取代的条目**降到 active 之后**（架构说明书 7.6.4 第 2 条）。
 *
 * ⚠️ 为什么是降序、不是过滤（2026-11-19）：
 *    架构原文写着「`status='superseded'` 只影响默认检索排序、**不过滤**；
 *    `/find` 仍能命中，靠 `latest_only` 开关区分」。
 *    **原文永不销毁**那条规矩也要求它可被找回（`/get` 照样能读）。
 *    ⇒ 所以这里把它压到后面，而不是从结果里剔掉。
 *
 * ⚠️⚠️ 为什么用「分区」而不是「乘一个系数」（第一版是系数，实测算错了）：
 *    三种检索路的**分数尺度完全不同**：向量是余弦 0~1、RRF 融合约 0.03、BM25 是 0~250。
 *    一个固定倍数不可能在这三种尺度上都是"刚好压到后面一点"。
 *    实测打脸：把 227+229 合并成 4048 之后搜「git 绝对路径」，
 *    这个查询被路由成事实式（含路径）⇒ 只走 BM25。而 BM25 按长度归一化，
 *    **227 才 230 字 ⇒ 226.79 分**；4048 是 1106 字 ⇒ **20.30 分**。
 *    乘 0.5 之后 227 还有 113.4，照样把 20.3 的 4048 压在后面 ⇒ **合并等于白做**。
 *
 *    ⇒ 改成**按名次分区**：先按原分排一遍，再把 superseded 整体挪到末尾（组内保持原序）。
 *      这与分数尺度无关，且**幂等**（调两次结果一样；系数法调两次会变成 0.25）。
 *
 * ⚠️ 为什么要抽成函数、在三处都调：
 *    检索有三个入口（纯向量 searchVector / 事实查询只走 BM25 / 概念查询走融合），
 *    漏掉任何一个都会让降权在那条路上静默失效 —— 表象只是"合并了还是先看到旧的"。
 *
 * ⚠️ `opts.latestOnly === true` 时**直接剔除**（这是架构说的那个开关）。
 * ⚠️ 任何异常都吞掉：排序修正不能把检索带崩。
 */
function applySupersededRank(list, opts = {}) {
  if (!list.length) return list
  const latestOnly = opts.latestOnly === true
  try {
    const actives = []
    const olds = []
    for (const o of list) {
      const st = String(o.status || 'active')
      if (st !== 'superseded') { actives.push(o); continue }
      if (latestOnly) continue                       // 显式要"只要最新的" ⇒ 剔掉
      olds.push({ ...o, superseded: true })          // 标出来，让调用方看得见
    }
    actives.sort((a, b) => b.score - a.score)
    olds.sort((a, b) => b.score - a.score)
    return [...actives, ...olds]                     // 先 active，再已被取代
  } catch { return list }
}

/**
 * 给一批命中乘回升加成。
 *
 * ⚠️ 抽成函数是因为它有**两个入口**（事实查询只走 BM25、概念查询走融合），
 *    漏掉任何一个都会让"回升"在那条路上静默失效 —— 而静默失效最难发现
 *    （表象只是"捞回来的东西还是排不上来"）。
 *
 * ⚠️⚠️ **它不排序**（2026-11-19 改）。原来这里最后有一句 `sort((a,b)=>b.score-a.score)`，
 *    而调用方把 `applySupersededRank` 排在它前面 ⇒ **刚分区好的结果被重排回原样**，
 *    实测：227（已被取代）照样压在 4048 前面，白改一场。
 *    ⇒ 排序职责**只留一处**（`applySupersededRank` 最后调），这个函数只改分数。
 *      两者都是"改分数 + 重排"，但顺序有语义：**分区必须发生在所有分数调整之后**。
 * ⚠️ 任何异常都吞掉：回升是加成，不是主路，不能因为它把检索带崩。
 */
function applyReviveBoost(db, list, opts = {}) {
  if (opts.reviveBoost === false || !list.length) return list
  try {
    const revived = activeReviveIds(db)
    if (!revived.size) return list
    return list.map(o => (revived.has(Number(o.id))
      ? { ...o, score: o.score * REVIVE_BOOST, revived: true }
      : o))
  } catch { return list }
}

/**
 * 混合检索：向量 + BM25 双路召回 → RRF 融合
 * @param opts.useMMR  是否再用 MMR 去冗余（默认关，先单独验融合的效果）
 * @param opts.domains 域过滤，**两路都下推**（向量路跳过非目标域、BM25 路同样）
 */
export async function searchHybrid(db, query, topK = 20, opts = {}) {
  const store = loadVectors(db)
  const idxOf = new Map()
  for (let i = 0; i < store.ids.length; i++) idxOf.set(store.ids[i], i)

  // ⭐ 2026-11-02：查询路由**默认开**（opts.routeFacts !== false）
  //    依据：实测接进本融合层后，概念题 50/70 题 @1/@5/MRR **完全零变化**，
  //    事实题找回率 46.5% → 86.7%（见 调研\21 号报告）。
  //    因为概念侧零损失，所以不需要用户显式开启；要关掉做归因实验传 routeFacts:false。
  const routeFacts = opts.routeFacts !== false

  // ⭐ 2026-11-02 二次修正：**事实式查询跳过向量路**。
  //    实测被路由的 710 个事实题：
  //      仅 BM25（含 facts 路由）  @5 74.1%  MRR 0.5739
  //      仅向量路                  @5 19.7%  MRR 0.1434
  //      两者 RRF（原实现）        @5 61.8%  MRR 0.4582  ← 比只用 BM25 还差
  //    根因：向量只编码「标题＋首段160字＋≤12个关键词」，**正文事实根本没进去**，
  //    所以对事实查询它给的全是语义相似的噪声，RRF 一混就把真正命中正文的那条挤下去。
  //    ⇒ 事实查询只走 BM25 那条路（它内部已含 facts 索引）。
  //    概念查询**完全不受影响**（照旧两路融合，实测零变化）。
  const factQuery = routeFacts && isFactQuery(query)

  if (factQuery) {
    const bmHitsOnly = searchBM25(db, query, Math.max(topK, 20), { ...opts, routeFacts: true })
    const rows = bmHitsOnly.length ? db.prepare(`
      SELECT i.id, i.title, i.category, i.rel, COALESCE(i.summary_head,'') AS head, c.seq AS catSeq,
             COALESCE(i.domain,'memory') AS domain, COALESCE(i.track,'agent') AS track, COALESCE(i.scope,'user-global') AS scope,
             COALESCE(i.status,'active') AS status
      FROM items i LEFT JOIN categories c ON c.name = i.category
      WHERE i.id IN (${bmHitsOnly.map(() => '?').join(',')})
    `).all(...bmHitsOnly.map(h => h.id)) : []
    const metaMap = new Map(rows.map(r => [r.id, {
      id: r.id, title: r.title, category: r.category, categorySeq: r.catSeq ?? null,
      rel: r.rel, head: r.head || '', domain: r.domain || 'memory',
      track: r.track || 'agent', scope: r.scope || 'user-global',
      status: r.status || 'active',
    }]))
    const out = bmHitsOnly.map(h => {
      const m = metaMap.get(h.id) || { id: h.id, title: '?', category: '?' }
      return { ...m, score: h.score, sources: [h.rank] }
    })
    // ⭐ 两条排序修正在这条路上也要生效（事实查询只走 BM25，别让它成为唯一漏掉的入口）
    // ⚠️ 顺序有语义：**先加成、后分区**。反过来的话分区会被排序冲掉。
    return applySupersededRank(applyReviveBoost(db, out, opts), opts).slice(0, topK)
  }

  // ① 向量路
  const vecHits = await searchVector(db, query, Math.max(topK, 20), opts)
  const vecList = vecHits.map((h, i) => ({ id: h.id, rank: i + 1 }))

  // ② BM25 路（事实式查询会在这一路内部再合并 facts 索引）
  const bmHits = searchBM25(db, query, Math.max(topK, 20), { ...opts, routeFacts })
  const bmList = bmHits.map(h => ({ id: h.id, rank: h.rank }))

  // ③ RRF 融合
  const fused = rrf([vecList, bmList])

  // ④ 补元数据
  const meta = new Map()
  for (const h of vecHits) meta.set(h.id, h)
  if (meta.size < fused.length) {
    const miss = fused.filter(f => !meta.has(f.id)).map(f => f.id)
    if (miss.length) {
      const rows = db.prepare(`
        SELECT i.id, i.title, i.category, i.rel, COALESCE(i.summary_head,'') AS head, c.seq AS catSeq,
               COALESCE(i.domain,'memory') AS domain, COALESCE(i.track,'agent') AS track, COALESCE(i.scope,'user-global') AS scope,
               COALESCE(i.status,'active') AS status
        FROM items i LEFT JOIN categories c ON c.name = i.category
        WHERE i.id IN (${miss.map(() => '?').join(',')})
      `).all(...miss)
      for (const r of rows) meta.set(r.id, {
        id: r.id, title: r.title, category: r.category, categorySeq: r.catSeq ?? null,
        rel: r.rel, head: r.head || '', score: 0,
        domain: r.domain || 'memory', track: r.track || 'agent', scope: r.scope || 'user-global',
        status: r.status || 'active',
      })
    }
  }

  let out = fused.map(f => {
    const m = meta.get(f.id) || { id: f.id, title: '?', category: '?', rel: '?' }
    return { ...m, score: f.score, sources: f.sources }
  })

  // ⑤ 回升加成（架构 §5「值得回来的静态条目进入动态召回窗口」）
  //
  // ⚠️ 为什么加在这里、而不是改 tier：
  //    架构原文写着「窗口到期回归静态排序，**条目不进入竞争档缓冲区**」——
  //    回升不是搬家，只是给排序打一段时间的标记。所以 tier / event_kind / inject_kind 一个都不动，
  //    过期自然失效（判据是 `until > now`，不删行）。
  // ⚠️ 为什么只乘分数、不在函数里重排来源：
  //    乘分能保证"同一条在向量路和 BM25 路的名次同时往前"，而不是把只有一路命中的条目硬提上来。
  // ⚠️ 关掉的办法：传 `opts.reviveBoost === false`（做归因实验时用）。
  out = applyReviveBoost(db, out, opts)

  // ⑥ superseded 分区（架构说明书 7.6.4 第 2 条：影响排序但不过滤）
  //
  // ⚠️⚠️ **必须放在回升加成之后**（2026-11-19 实撞）：
  //    两个函数都会重排，而分区必须是**最后一道**。先分区再加成、加法又带排序的话，
  //    分好的区会被冲掉 —— 实测就是"227 照样压在新条目前面"。
  //    现在 `applyReviveBoost` 只改分数不排序，排序职责全在这个函数里。
  out = applySupersededRank(out, opts)

  // ⑦ 可选 MMR（用向量余弦做条目间相似度）
  if (opts.useMMR && out.length > 1) {
    const qv = (await embed([query]))[0]
    const simOf = (a, b) => {
      const ia = idxOf.get(a), ib = idxOf.get(b)
      if (ia === undefined || ib === undefined) return 0
      return dot(store.vecs[ia], store.vecs[ib])
    }
    const cands = out.map(o => {
      const ia = idxOf.get(o.id)
      const sim = ia === undefined ? 0 : dot(qv, store.vecs[ia])
      return { id: o.id, sim, _o: o }
    })
    const picked = mmr(cands, simOf, opts.lambda ?? 0.7, topK)
    out = picked.map(p => p._o)
  }

  return out.slice(0, topK)
}

/**
 * 测试用导出（2026-11-19 加）。
 *
 * ⚠️ 为什么要把私有函数暴露出来：`applySupersededRank` 是模块内部的，
 *    而"已被取代的要排到最后"这条判据**没法从公开接口稳定验**——
 *    `searchVector` / `searchHybrid` 都要先过 `embed()` 拿真模型，
 *    而且召回窗口（topK*3）会把要测的那条挤在外面（实测：superseded 在向量里排第 39，
 *    而 topK 上限 20 ⇒ 永远够不着，测出来是"开关没生效"的假红）。
 *    ⇒ 只导出给 `tools/test-superseded-rank.mjs` 用，**业务代码别调它**。
 * ⚠️ 名字带 `__test__` 前缀就是为了让它显眼地不像生产接口。
 */
export const __test__ = {
  applySupersededRank,
  // 把回升函数的源码交出去，让测试能检查它**没有**偷偷排序
  // （实撞过：它末尾有 sort，会把已经分区好的结果重排回原样）
  reviveSource: applyReviveBoost.toString(),
}
