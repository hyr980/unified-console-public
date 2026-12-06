// 冻结快照渲染 —— 会话启动时注入一次，之后即使记忆变了也不重渲染
//
// ⭐ 冻结的**理由**来自 memento（`lib/snapshot.mjs`）：注入内容在 request/header.system 里，
//    会话内改它 ＝ 改前缀 ⇒ 每一轮都要重算整个前缀，钱全烧在这上面。
//    冻结 ＝ 前缀稳定 ＝ 便宜。
//
// ⚠️ 但**渲染方式不照搬**：memento 的条目是一句话短事实，按 (track,scope) 四桶各有
//    2000/4000 硬上限；3.0 的条目带长正文，按桶算会得出 68 万字符这种没意义的数字。
//    ⇒ 这里只报**实际字符数**，不加假的限额；真正的成本闸门在 budget.mjs 的
//      「单次检索进多少字」那一层。
import { visibleEntries, groupByTrackScope } from './visibility.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
// ⚠️ 只换中文「值」，左边的存储键（'user/user-global'）一个字都不能动，改了就读不到老数据
import { addressTemplate } from '../../../../../shared/address.mjs'

/** 分组标题 */
const GROUP_TITLES = {
  'user/user-global': addressTemplate('{user}的偏好（跨项目通用）'),
  'user/workspace': addressTemplate('{user}的偏好（本项目）'),
  'agent/user-global': '环境与知识（跨项目通用）',
  'agent/workspace': '环境与知识（本项目）',
}

const HEADER = `<memory-snapshot note="会话启动时的冻结快照；会话内变更不刷新（保前缀缓存稳定）">`

/** 一条在快照里占多少字（只算摘要，正文不进快照） */
function itemChars(e, maxItem) {
  let sm = String(e.summary || e.title || '').replace(/\s+/g, ' ').trim()
  if (sm.length > maxItem) sm = sm.slice(0, maxItem) + '…'
  const idTag = e.id != null ? `#${String(e.id).padStart(4, '0')} ` : ''
  return `- ${idTag}${sm}`.length + 1
}

/**
 * 渲染冻结快照。
 * @param entries 全量条目 [{id,title,summary,track,scope,workspaceKey,agentKey,verifiedAt,indexedAt}]
 * @param ctx {workspaceKey, agentKey}
 * @param opts {maxItemChars, maxTotalChars}
 */
export function renderSnapshot(entries, ctx = {}, opts = {}) {
  const maxItem = Number.isFinite(opts.maxItemChars) ? opts.maxItemChars : 160
  const maxTotal = Number.isFinite(opts.maxTotalChars) ? opts.maxTotalChars : 0   // 0 = 不限

  const visible = visibleEntries(entries, ctx)
  if (!visible.length) return ''

  const groups = groupByTrackScope(visible)
  const sections = []
  let total = 0
  let omitted = 0

  for (const key of Object.keys(GROUP_TITLES)) {
    const list = groups.get(key)
    if (!list || !list.length) continue
    const lines = []
    let used = 0
    for (const e of list) {
      const cost = itemChars(e, maxItem)
      if (maxTotal && total + cost > maxTotal) { omitted++; continue }
      let sm = String(e.summary || e.title || '').replace(/\s+/g, ' ').trim()
      if (sm.length > maxItem) sm = sm.slice(0, maxItem) + '…'
      const idTag = e.id != null ? `#${String(e.id).padStart(4, '0')} ` : ''
      lines.push(`- ${idTag}${sm}`)
      used += cost
      total += cost
    }
    if (lines.length) sections.push(`## ${GROUP_TITLES[key]} — ${used} 字符\n${lines.join('\n')}`)
  }
  if (!sections.length) return ''
  const tail = omitted ? `\n（还有 ${omitted} 条没进快照 —— 超了字符上限）` : ''
  return [HEADER, ...sections].join('\n\n') + tail
}

/** 各组实际字符数（**不加假限额**，就是报数） */
export function snapshotUsage(entries, ctx = {}, opts = {}) {
  const maxItem = Number.isFinite(opts.maxItemChars) ? opts.maxItemChars : 160
  const visible = visibleEntries(entries, ctx)
  const groups = groupByTrackScope(visible)
  const rows = []
  for (const key of Object.keys(GROUP_TITLES)) {
    const list = groups.get(key) || []
    const [track, scope] = key.split('/')
    rows.push({
      track, scope, title: GROUP_TITLES[key],
      count: list.length,
      chars: list.reduce((a, e) => a + itemChars(e, maxItem), 0),
    })
  }
  return { rows, totalChars: rows.reduce((a, r) => a + r.chars, 0), visibleCount: visible.length }
}

/** 「哪些条目吃字数最多」—— 排障用 */
export function budgetHogs(entries, ctx = {}, limit = 10) {
  const visible = visibleEntries(entries, ctx)
  return visible
    .map(e => ({
      id: e.id, title: e.title, track: e.track, scope: e.scope,
      chars: String(e.summary || e.title || '').length,
    }))
    .sort((a, b) => b.chars - a.chars)
    .slice(0, limit)
}
