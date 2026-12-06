// 域（domain）：记忆 memory ／ 交接 handover 的分家规则
//
// ⭐ 用户的要求（2026-10-31）：「交接单独建一个类目，里面照工作区分类，
//    所有交接单独建索引，不要跟记忆的混一起」
//
// 为什么要分家（他说得对，我一开始搬错了）：
//   · **记忆** = 稳定知识（坑、判据、手法、术语），价值随时间缓慢衰减，是检索主体
//   · **交接** = 每天的流水账，**2.0 那边还在写**，只要那边在用就会一直长
//     ⇒ 搬过来必然分叉、而且是会过期的那种分叉
//   ⇒ 所以：检索默认只查 memory；索引导出也各出一份，互不混排。
//
// ⚠️ 判据：**"这条明天还成立吗？"** 成立 ⇒ memory；只对那天有意义 ⇒ handover。
import { DatabaseSync } from 'node:sqlite'

export const DOMAINS = ['memory', 'handover']

/**
 * 交接类目的根名。
 *
 * ⚠️ **裸「交接」不是合法终态**（2026-11-19 修）：
 *    类目的唯一职责就是标出「这条属于哪个工作区」，而裸「交接」一个工作区都没说
 *    ⇒ 导出时全落进「未分类」那一节，正是用户说的「混在一起」。
 *    实测当时交接库 8 条里有 6 条是裸「交接」（只有 2 条带了工作区），
 *    根因是 `remember` 的兜底类目写死成 `交接\DSH-data`，
 *    而那个字面量里 `\D` 不是合法转义 ⇒ 实际变成 `交接DSH-data`（连反斜杠都没了），
 *    类目不存在 ⇒ 又被别的兜底接走。见 remember.mjs 那段注释。
 */
export const HANDOVER_ROOT = '交接'

/** 没有工作区信息时落这个类目（明确写出来，别让它悄悄变成别的东西） */
export const HANDOVER_UNKNOWN = '未分类'

/** 类目名 → 域。`交接\*` 与裸 `交接` 都是 handover，其余全是 memory */
export function domainOfCategory(category) {
  const c = String(category || '')
  if (c === HANDOVER_ROOT || c.startsWith(HANDOVER_ROOT + '\\') || c.startsWith(HANDOVER_ROOT + '/')) return 'handover'
  return 'memory'
}

/** 这条类目是不是裸「交接」（缺工作区，属于要修的数据） */
export function isBareHandoverCategory(category) {
  return String(category || '').trim() === HANDOVER_ROOT
}

/**
 * 交接类目的**唯一构造入口**：`交接\<工作区短名>`。
 *
 * ⚠️ 调用方不许自己拼这个字符串。2026-11-19 之前有四处各拼各的，
 *    其中一处把 `\D` 写成了坏转义、一处写死了 `DSH-data` 不管实际是哪个工作区
 *    ⇒ 同一个库出现三种写法（`交接`、`交接\DSH-data`、`交接DSH-data`）。
 *    路径拼错不报错、只是分家，这种错最难发现。
 *
 * @param {string} workspace 工作区路径或短名；空 ⇒ `交接\未分类`
 */
export function handoverCategory(workspace) {
  const w = String(workspace || '').trim()
  if (!w) return `${HANDOVER_ROOT}\\${HANDOVER_UNKNOWN}`
  return `${HANDOVER_ROOT}\\${handoverWorkspaceLabel(w)}`
}

/** 给库里所有条目重算 domain（幂等，跑几次都一样） */
export function syncDomain(db, { write = true } = {}) {
  const rows = db.prepare('SELECT id, category, domain FROM items').all()
  const upd = db.prepare('UPDATE items SET domain = ? WHERE id = ?')
  let changed = 0
  let handover = 0
  for (const r of rows) {
    const d = domainOfCategory(r.category)
    if (d === 'handover') handover++
    if (r.domain !== d) { changed++; if (write) upd.run(d, r.id) }
  }
  return { total: rows.length, changed, handover, memory: rows.length - handover, wrote: write }
}

/**
 * 交接归属的工作区（用户要「里面照工作区分类」）。
 * 优先用条目自己的 workspace_key；没有就从类目名推。
 */
export function handoverWorkspace(row) {
  if (row.workspace_key) return row.workspace_key
  const c = String(row.category || '')
  const m = /^交接[\\/](.+)$/.exec(c)
  return m ? m[1] : '未分类'
}

/** 交接工作区的短名（给人看的目录名用） */
export function handoverWorkspaceLabel(ws) {
  if (!ws) return '未分类'
  const s = String(ws)
  // <workspace>/my-project → my-project
  const parts = s.replace(/\\/g, '/').split('/').filter(Boolean)
  const last = parts[parts.length - 1] || s
  return last
}
