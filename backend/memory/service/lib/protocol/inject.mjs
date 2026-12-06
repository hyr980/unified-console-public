// 会话注入：给定上下文，算出这一次该注入哪几条
//
// ⭐ 用户 2026-10-31 定：「比较固定的东西会话开始注入一次」⇒ 按会话算一次、之后冻结
//    （不按轮变，保前缀缓存）。
//
// ⭐⭐ 2026-11-01 第 2 步大改（说明书 5.1 / 5.2）：**改成三档**
//    ① 永久档：pinned=1 或 inject_kind='always' → **无条件全给**，不参与打分竞争，但**计入总量**
//    ② 竞争档：其余 active 条目 → 按「stability ＋ importance ＋ 最近被用」打分，填满剩余额度
//    ③ 不给：inject_kind='none' **且非 pinned/always** → 只靠检索
//    ⚠️ 优先级：pinned / always **优先于** none（存量大半是 none，人设类正踩这个组合）
//
// ⭐ 预算口径（2026-11-01 修订）：8,000 是**总量报警线**，不是硬预算。
//    永久档先全给 → 竞争档用 max(0, 8000 − 永久档已用) → 剩余为 0 就**只报警、绝不截断**。
//
// ⚠️ 5.2「不分工作区」：这里**不再按 workspace 过滤**，全库对任何会话可见；
//    agentKey 过滤保留（共享层 '' 或等于本会话）。
import { workspaceKey } from './visibility.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../../../shared/address.mjs'

/** 默认注入预算（字符）——总量报警线，不是墙 */
export const DEFAULT_INJECT_CHARS = 8000

/** 一个条目渲染成一行要多少字 */
function lineOf(e, maxItem = 110) {
  let sm = String(e.summary || e.title || '').replace(/\s+/g, ' ').trim()
  if ([...sm].length > maxItem) sm = [...sm].slice(0, maxItem).join('') + '…'
  const idTag = e.id != null ? `#${String(e.id).padStart(4, '0')} ` : ''
  return `- ${idTag}${sm}`
}

/**
 * 竞争档打分：stability（里程/热度）＋ importance ＋ 最近被用 ＋ 类目分散
 * 每一条都要能说出理由（reasons），说不清的不该占预算。
 */
function scoreCompeting(e, now) {
  const imp = Number(e.importance || 3)
  const stab = Number(e.stability || 0)
  const readCount = Number(e.readCount || 0)
  const lastReview = Number(e.lastReview || 0)
  const reasons = []
  let score = 0

  // importance 是主权重（1–5），一个档差 10 分，保证高重要度不会被低分条目挤掉
  score += imp * 10
  reasons.push(`importance=${imp}`)

  // stability：FSRS 稳定性，越大越该留（封顶防霸榜）
  if (stab > 0) {
    const s = Math.min(stab, 30)
    score += s * 2
    reasons.push(`stability=${stab.toFixed(1)}`)
  }

  // 最近被用：7 天内加 6，30 天内加 3
  if (lastReview > 0) {
    const days = Math.floor((now - lastReview) / 86400000)
    if (days <= 7) { score += 6; reasons.push('近 7 天用过') }
    else if (days <= 30) { score += 3; reasons.push('近 30 天用过') }
  }

  // 读得多：小幅加分（封顶）
  if (readCount > 0) {
    score += Math.min(readCount, 10)
    reasons.push(`读过 ${readCount} 次`)
  }

  return { score, reasons }
}

/**
 * ⭐ 4.0（2026-11-18）：**注入按身份隔离**（生产串注修复）。
 *
 * ⚠️⚠️ 原来那行判据是 `if (!(aKey === '' || aKey === ctxKey))` —— **空 agent_key
 *    无条件对所有人生效**。而存量常驻项（#1938 人设、#3550 固定约束）的 agent_key
 *    全是空串 ⇒ 任何 agent 来注入都会拿到我的人设卡和红线。
 *    这是"谁都能读到别人的永久层"，比"读不到"严重得多，而且**不报错**：
 *    返回的是一段合法文本，只是内容不属于读它的那个人。
 *
 * ⚠️ 为什么不能简单改成 `aKey === ctxKey`：那样会**一刀切掉所有存量共享条目**
 *    （空键条目在库里占绝大多数），从"全串"直接跳到"全空"，同样是错的。
 *    ⇒ 把"空键"这个历史包袱显式化成两种语义：
 *      · 条目**声明了 owner**（author_id 有值）⇒ 空键的意思是「只给这个作者自己的身份」
 *      · 条目**没有 owner**（author_id 空）⇒ 空键才是真的「大家共享」
 *    这样存量里"我写的那些人设/红线"自然只归我，而"真正共享的常识"仍然给所有人。
 *
 * @param entry 主库行（要有 agentKey 与 authorKey）
 * @param ctxAgentId 这次注入是谁在读（规范化后的 agent id，**不许是空串**）
 * @returns {boolean} 这条该不该进这次注入的候选
 */
export function visibleToAgent(entry, ctxAgentId) {
  const aKey = String(entry.agentKey || '')
  const me = String(ctxAgentId || '')
  // ① 条目点了名 ⇒ 只给被点名的那个人（点名优先于一切，包括作者）
  if (aKey) return aKey === me
  // ② 条目没点名：看它有没有主人
  const owner = String(entry.authorKey || '')
  if (owner) return owner === me          // 我的空键条目 ⇒ 只给我；别人的 ⇒ 不给我
  return true                             // 真·共享条目（没主人也没点名）
}

/**
 * 算出这个会话该注入什么。
 * @param entries 候选条目（需含 id/title/summary/category/pinned/injectKind/importance/agentKey/authorKey/stability/lastReview/readCount）
 * @param ctx {agentKey, agentId, workspaceKey}  ⚠️ `agentId` 是**身份**（永久层库的主人），
 *        `agentKey` 是宿主 agentPreset 名 —— 两者不是一回事，见 index.mjs `/inject` 那段注释。
 *        身份缺失时按「谁都读不到专属条目」处理（**绝不回退成"全给"**）。
 * @param opts {budgetChars, maxItemChars, perCategoryCap}
 */
export function selectInjections(entries, ctx = {}, opts = {}) {
  const budget = Number(opts.budgetChars || DEFAULT_INJECT_CHARS)
  const maxItem = Number(opts.maxItemChars || 110)
  const perCategoryCap = Number(opts.perCategoryCap || 4)
  const now = Date.now()
  /** 读的人是谁。⚠️ 给空就是"不明身份" —— 那种情况只放行真·共享条目 */
  const ctxAgentId = String(ctx.agentId || '')

  // ---- ① 分档 ----
  const permanent = []
  const competing = []
  let excludedCount = 0
  let agentFiltered = 0
  for (const e of entries || []) {
    const isPermanent = Number(e.pinned) === 1 || e.injectKind === 'always'
    // ⚠️⚠️ 2026-11-18 修（GPT 评审指出，架构 §「动态层及以下共用」）：
    //    **身份过滤只对永久档生效，别套到竞争档上**。
    //    我第一版把 `visibleToAgent` 放在分档**之前**，于是竞争档也被按作者筛掉 ——
    //    后果：`agent_key` 为空、署名是我的那些普通竞争条目，**再也进不了别人的竞争池**。
    //    而竞争档按架构是**共用**的（第 10 条「动态层及以下共用，条目分别署名」），
    //    署名只用于事后分账，不是可见性判据。
    //    ⇒ 永久档（pinned / always）走 `visibleToAgent`；
    //      竞争档不受作者过滤，但**显式点名**（agent_key 非空）仍然生效 ——
    //      那是有人明确写了"这条只给谁"，比"没写"更该被尊重。
    if (isPermanent) {
      if (!visibleToAgent(e, ctxAgentId)) { agentFiltered++; continue }
      permanent.push(e)                                    // 优先级最高
      continue
    }
    if (e.injectKind === 'none') { excludedCount++; continue }   // 只靠检索
    // 竞争档：只拦显式点名给别人的，不拦"没点名但作者是我"
    const aKey = String(e.agentKey || '')
    if (aKey && aKey !== ctxAgentId) { agentFiltered++; continue }
    competing.push(e)
  }

  // ---- ② 竞争档打分 + 类目分散 ----
  const scored = competing.map(e => ({ e, ...scoreCompeting(e, now) }))
  scored.sort((a, b) => b.score - a.score || (b.e.verifiedAt || 0) - (a.e.verifiedAt || 0))
  const catCount = new Map()
  const picked = []
  for (const s of scored) {
    const cat = s.e.category || '?'
    const used = catCount.get(cat) || 0
    if (used >= perCategoryCap) continue
    catCount.set(cat, used + 1)
    picked.push(s)
  }

  // ---- ③ 装填：永久档先全给，竞争档用剩余额度 ----
  const HEADER = `<memory-session note="会话开头注入一次，之后冻结；要更多请用检索工具">`
  const TAIL = `</memory-session>`
  const reserved = HEADER.length + TAIL.length + 8

  const lines = []
  const chose = []
  let used = reserved

  // 永久档：不截断、不因预算被砍
  // ⚠️ 顺序很重要（用户 2026-11-01 定）：**人设卡必须排第一，是我醒过来第一眼看到的东西**，
  //    然后是「我该怎么做事」（agent 桶），再是「关于用户」（user 桶），最后才是其余常驻判据。
  //    组内按 importance 降序。
  const TRACK_ORDER = { persona: 0, agent: 1, user: 2 }
  const SECTION_TITLE = {
    persona: '## 我是谁',
    agent: '## 我该怎么做',
    user: addressTemplate('## 关于{user}'),
    other: '## 其余常驻判据',
  }
  const permSorted = [...permanent].sort((a, b) => {
    const ta = TRACK_ORDER[a.track] ?? 3
    const tb = TRACK_ORDER[b.track] ?? 3
    if (ta !== tb) return ta - tb
    return (Number(b.importance) || 0) - (Number(a.importance) || 0)
  })

  const permLines = []
  let curTrack = null
  for (const e of permSorted) {
    const t = TRACK_ORDER[e.track] != null ? e.track : 'other'
    if (t !== curTrack) {
      if (curTrack !== null) permLines.push('')
      permLines.push(SECTION_TITLE[t])
      curTrack = t
    }
    permLines.push(lineOf(e, maxItem))
    chose.push({
      id: e.id, title: e.title, category: e.category,
      tier: 'permanent', track: e.track || '',
      reasons: [Number(e.pinned) === 1 ? 'pinned' : "inject_kind='always'"],
    })
  }
  // ⭐ 2026-11-01：外部注入块（agent 库 / user 库）。
  //    它们跟主库物理分开，这里只把拼好的文本接进来，**不参与竞争档打分**。
  //    顺序就是用户定的：人设卡（上面）→ 我该怎么做（agent）→ 关于用户（user）。
  const extraSections = Array.isArray(opts.extraSections) ? opts.extraSections : []
  for (const sec of extraSections) {
    if (!sec || !sec.text) continue
    permLines.push('')
    for (const line of String(sec.text).split('\n')) permLines.push(line)
  }

  let permanentChars = 0
  if (permLines.length) {
    const title = '## 永久层（每轮必给，不截断）'
    lines.push(title)
    lines.push(...permLines)
    lines.push('')
    permanentChars = [...title, ...permLines, '', ''].reduce((s, x) => s + x.length + 1, 0)
    used += permanentChars
  }

  // 竞争档：用 max(0, budget − 已用) 装，装不下就停（但绝不裁已装进来的）
  const remaining = Math.max(0, budget - used)
  const compLines = []
  let compChars = 0
  let skipped = 0
  for (const s of picked) {
    const line = lineOf(s.e, maxItem)
    const cost = [...line].length + 1
    if (compChars + cost > remaining) { skipped++; continue }
    compLines.push(line)
    compChars += cost
    chose.push({
      id: s.e.id, title: s.e.title, category: s.e.category,
      tier: 'competing', score: s.score, reasons: s.reasons,
    })
  }
  if (compLines.length) {
    const title = `## 竞争档（${compLines.length}${skipped ? `／候选 ${picked.length}` : ''} 条）`
    lines.push(title)
    lines.push(...compLines)
    lines.push('')
  }

  const text = lines.length ? `${HEADER}\n${lines.join('\n').trim()}\n${TAIL}` : ''
  const chars = text.length
  const totalCandidates = permanent.length + competing.length

  // 报警：总量超线（只看永久档就已经超，是当前的真实状态）
  const over = used > budget
  const note = [
    `候选 ${totalCandidates} 条（永久 ${permanent.length}／竞争 ${competing.length}）`,
    `只剩检索的 ${excludedCount} 条`,
    agentFiltered ? `agentKey 不匹配跳过 ${agentFiltered} 条` : '',
    `永久档 ${permanentChars} 字符 ／ 竞争档 ${compChars} 字符 ／ 剩余额度 ${Math.max(0, remaining)}`,
    over ? `⚠️ 已超总量报警线（${used}/${budget}），按规矩不截断、只报警` : '',
  ].filter(Boolean).join('；')

  return {
    text, chars, budget,
    permanentChars, competingChars: compChars,
    // ⚠️ 2026-11-01 修：原来这里给的是**装填前**的剩余额度（永久档已用 4033 却报剩余 3895），
    //    必须按装填后的真实占用算，否则验收数会自相矛盾。
    remaining: Math.max(0, budget - used - compChars),
    over,
    chose,
    groups: [
      { key: 'permanent', count: permLines.length, total: permanent.length },
      { key: 'competing', count: compLines.length, total: competing.length, skipped },
    ],
    omitted: totalCandidates - chose.length,
    note,
  }
}

/** 统计用的一行摘要 */
export function summaryLine(chose, tookMs) {
  return `${chose.length} 条 / ${tookMs}ms / top=${chose[0]?.title?.slice(0, 24) || '-'}`
}