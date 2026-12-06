// 注入成本 —— 3.0 自己的模型（不照搬 memento 的桶预算）
//
// ⭐ 为什么不能照搬 memento（这是实测撞出来的，不是推测）：
//    memento 的前提是「所有条目**每轮全量注入**」⇒ 每条都必须极短，所以它按
//    (track, scope) 四个桶各设 2000/4000 字符硬上限，写满报错。
//
//    3.0 的前提完全不同：**按需检索**。499 条正文合计 122.9 万字，但一次检索只交出
//    topK 条、每条只给摘要头（默认 40 字）。正文要 /get 才取、一次只取一条。
//    ⇒ 照搬桶预算算出来 agent 桶 680019/4000（爆 170 倍），那个数字毫无意义 ——
//      它量的是"库里有多少字"，不是"这一轮我吃进去多少字"。
//
// ⇒ 3.0 真正该控的是**三件事，各有各的闸门**：
//    ① 单次检索：topK × 摘要头长度 ≤ maxInlineChars（默认 1200）
//       —— 这是唯一真正进上下文的部分，也是最容易失控的（topK 开大就爆）
//    ② 单次取正文：一条正文 ≤ maxBodyChars（默认 12000）
//       —— 防止某条 3 万字的交接流水一次灌满
//    ③ 注入块硬顶：整个 <memory> 块 ≤ maxBlockChars（默认 2000）
//       —— 这是最后一道，超了截断并明确标注"还有 N 条没显示"
//
// ⚠️ 判据：**"这一轮进了多少字"必须能算出来**。算不出来的预算等于没有。

/** 3.0 的注入限额（都可用环境变量覆盖） */
export const DEFAULT_LIMITS = {
  maxInlineChars: 1200,   // 一次检索进上下文的字符上限
  maxBodyChars: 12000,    // 单次 /get 拿的正文上限
  maxBlockChars: 2000,    // 注入块整个的硬顶
  defaultTopK: 5,         // 默认返回几条
  maxTopK: 20,            // topK 天花板
  summaryHeadChars: 40,   // 每条只给这么长的摘要头
}

export function limitsFromEnv() {
  const L = { ...DEFAULT_LIMITS }
  const map = {
    MEM3_MAX_INLINE: 'maxInlineChars',
    MEM3_MAX_BODY: 'maxBodyChars',
    MEM3_MAX_BLOCK: 'maxBlockChars',
    MEM3_TOP_K: 'defaultTopK',
  }
  for (const [env, key] of Object.entries(map)) {
    const v = Number(process.env[env])
    if (Number.isFinite(v) && v > 0) L[key] = v
  }
  return L
}

/**
 * 估算一次检索要进多少字符。
 * 用于**检索前**预判，超了就少给几条，而不是先烧完再截。
 *
 * @param hits [{ id, title, head }]
 * @param opts.summaryHeadChars 每条摘要头的长度（默认 40）
 * @param opts.overhead 每条的格式开销（`[01 类目] 0431 标题 —— ` 大约 20 字符）
 */
export function estimateRecallChars(hits, opts = {}) {
  const head = Number(opts.summaryHeadChars ?? DEFAULT_LIMITS.summaryHeadChars)
  const overhead = Number(opts.overhead ?? 20)
  let total = 0
  for (const h of hits) {
    const titleChars = [...String(h.title || '')].length
    const headChars = [...String(h.head || '')].slice(0, head).length
    total += titleChars + headChars + overhead
  }
  return total
}

/**
 * 按字符预算**装填**结果：从前往后装，装不下的丢掉。
 * ⚠️ 丢掉的必须**明确报数**（`omitted`），绝不静默截断 —— 我要是不知道有东西被丢了，
 *    就会以为"检索就这几条"，这是最坏的一种错。
 *
 * @returns {kept, omitted, chars, limit, full}
 */
export function packByBudget(hits, limit, opts = {}) {
  const kept = []
  let chars = 0
  for (const h of hits) {
    const one = estimateRecallChars([h], opts)
    if (chars + one > limit) break
    kept.push(h)
    chars += one
  }
  return {
    kept,
    omitted: hits.length - kept.length,
    chars,
    limit,
    full: kept.length < hits.length,
  }
}

/**
 * 渲染注入块（`<memory>` 段），硬顶 maxBlockChars。
 *
 * 格式（用户定的三层取用的第一层）：
 *   [01 硬件] 0431 标题 —— 摘要头
 *
 * ⭐ 超顶时：**截断 + 明说还有几条**，不做无声省略。
 */
export function renderMemoryBlock(hits, opts = {}) {
  const limits = limitsFromEnv()
  const maxBlock = Number(opts.maxChars ?? limits.maxBlockChars)
  const headChars = Number(opts.summaryHeadChars ?? limits.summaryHeadChars)

  if (!Array.isArray(hits) || !hits.length) return ''

  const rows = []
  let used = 0
  let omitted = 0
  for (const h of hits) {
    let head = String(h.head || h.summary || '').replace(/\s+/g, ' ').trim()
    if ([...head].length > headChars) head = [...head].slice(0, headChars).join('') + '…'
    const seq = h.categorySeq != null ? String(h.categorySeq).padStart(2, '0') : '--'
    const idn = h.id != null ? String(h.id).padStart(4, '0') : '????'
    const line = `[${seq} ${h.category || ''}] ${idn} ${h.title}${head ? ' —— ' + head : ''}`
    const cost = [...line].length + 1
    if (used + cost > maxBlock) { omitted++; continue }
    rows.push(line)
    used += cost
  }
  if (!rows.length) return ''
  const tail = omitted ? `\n（还有 ${omitted} 条没显示 —— 预算满了，要看得缩小 topK 或加关键词）` : ''
  return `<memory>\n${rows.join('\n')}${tail}\n</memory>`
}

/** 用量报表：这是 3.0 真正的"水位" */
export function limitsReport(hits, opts = {}) {
  const limits = limitsFromEnv()
  const estimate = estimateRecallChars(hits, opts)
  return {
    limits,
    estimate,
    ratio: +(estimate / limits.maxInlineChars).toFixed(3),
    verdict: estimate > limits.maxInlineChars ? `超了 ${estimate - limits.maxInlineChars} 字符，会被截断` : '装得下',
  }
}
