// 常驻层寿命分析 —— 给 memento / core 里的条目算「该不该沉进池子」
//
// ⭐ 用户的要求（2026-10-31）：「memento 的条目也得加遗忘曲线，到了差不多的时候提醒
//    我放进库里、不要再进常驻上下文」—— 意思是常驻层（每轮注入、吃 8000 字符硬限）
//    要能自己吐出过期的条目，而不是永远堆在那里。
//
// ⚠️⚠️ **先说一个必须说清的坑**：memento 的 `recall_count` / `last_recalled`
//     是**注入次数**，不是真实使用次数 —— 它每轮全量注入，所以每轮所有条目都 +1。
//     实测：15 条全是「召回 27~31 次、最后 0.3 天前」，只有一个例外是 316 次（那是
//     创建得早、累计轮次多）。**这个数字对"还需不需要"零信息量**，不能拿它算遗忘曲线。
//
// ⇒ 所以这里改用**四个能分辨的判据**（每个都能被证伪）：
//   ① **有没有下家**：池子里有没有能覆盖它的条目？有 ⇒ 沉下去零损失，最该沉
//   ② **多久没改过**：`updated_at` 距今多久。长期不动的条目，内容多半已稳定或已过期
//   ③ **占多少预算**：字符数。越大越值得优先腾地方
//   ④ **内容时效**：正文里最后一个日期距今多久。全是陈年日期的，多半已被后来的事实推翻
//
// 这四项加起来算一个「沉底分」，**不是概率、不是遗忘曲线**，就是一个排序依据。
// 老实说：常驻层没有真正的"遗忘"可言（它每轮都在我眼前），能问的只是"它还在挣它的位置吗"。
import { statSync } from 'node:fs'

const DAY = 86400000

/** 从正文里抠出最后一个 YYYY-MM-DD 日期 */
function lastDateIn(text) {
  const m = String(text || '').match(/(20\d{2})[-/年](\d{1,2})[-/月](\d{1,2})/g)
  if (!m || !m.length) return null
  let best = null
  for (const s of m) {
    const p = s.match(/(20\d{2})[-/年](\d{1,2})[-/月](\d{1,2})/)
    if (!p) continue
    const t = Date.UTC(+p[1], +p[2] - 1, +p[3])
    if (!best || t > best) best = t
  }
  return best
}

/** 从 `【xxx】` 或首行抠关键词，用于在池子里找下家 */
function keyOf(text) {
  const t = String(text || '').trim()
  const m = /^【(.+?)】/.exec(t)
  if (m) return m[1].split(/[·、,／/]/)[0].trim()
  // 没有【】：取第一句里的第一个词组（到标点为止）
  const first = t.split(/[。；\n]/)[0]
  return first.slice(0, 12)
}

/**
 * 分析 memento 的每个条目。
 * @param mementoDb 打开的 memento 库（只读）
 * @param poolDb 打开的 3.0 池子库（只读）
 * @param opts.staleDays 多久没改算"陈"（默认 30）
 */
export function analyzeResident(mementoDb, poolDb, opts = {}) {
  const staleDays = Number(opts.staleDays || 30)
  const now = Date.now()

  const entries = mementoDb.prepare(`
    SELECT id, track, scope, workspace_key, agent_key, text, created_at, updated_at,
           last_recalled, recall_count
    FROM entries
  `).all()

  // 池子里的候选（只取可能当"下家"的字段）
  const pool = poolDb.prepare('SELECT id, title, summary, category FROM items WHERE status != \'archived\'').all()

  const rows = []
  for (const e of entries) {
    const chars = String(e.text || '').length
    const key = keyOf(e.text)
    const daysSinceUpdate = Math.floor((now - Number(e.updated_at || e.created_at || now)) / DAY)
    const ld = lastDateIn(e.text)
    const daysSinceDate = ld == null ? null : Math.floor((now - ld) / DAY)

    // ① 找下家：池子里标题/摘要/类目含这个关键词的
    const matches = key
      ? pool.filter(p =>
          String(p.title || '').includes(key) ||
          String(p.summary || '').includes(key) ||
          String(p.category || '').includes(key))
      : []

    let score = 0
    const reasons = []
    if (matches.length) {
      score += 40
      reasons.push(`池子里有 ${matches.length} 条相关（可沉底）`)
    } else {
      reasons.push('池子里没有对应条目（要先投进去才能沉）')
    }
    if (daysSinceUpdate >= staleDays * 2) { score += 20; reasons.push(`${daysSinceUpdate} 天没改过`) }
    else if (daysSinceUpdate >= staleDays) { score += 10; reasons.push(`${daysSinceUpdate} 天没改过`) }
    if (chars >= 600) { score += 20; reasons.push(`占 ${chars} 字符（较大）`) }
    else if (chars >= 350) { score += 10; reasons.push(`占 ${chars} 字符`) }
    if (daysSinceDate != null && daysSinceDate > 60) {
      score += 20
      reasons.push(`正文最新日期已是 ${daysSinceDate} 天前`)
    }

    rows.push({
      id: e.id,
      track: e.track, scope: e.scope, agentKey: e.agent_key || '',
      chars,
      daysSinceUpdate,
      daysSinceDate,
      // ⚠️ 明确标注这两个数字「不是使用次数」，防止以后被误读
      recallCount: e.recall_count,
      recallCountNote: '注入次数，不是真实使用次数（每轮全量注入 ⇒ 每条都在涨）',
      poolMatches: matches.slice(0, 5).map(m => ({ id: m.id, title: m.title, category: m.category })),
      demoteScore: score,
      reasons,
    })
  }
  rows.sort((a, b) => b.demoteScore - a.demoteScore)
  return rows
}

/**
 * 沉底提醒：分数过线的那些。
 * @param threshold 默认 50 分（＝有下家 + 至少一个别的理由）
 */
export function residentReminders(mementoDb, poolDb, opts = {}) {
  const threshold = Number(opts.threshold || 50)
  const rows = analyzeResident(mementoDb, poolDb, opts)
  const due = rows.filter(r => r.demoteScore >= threshold)
  return {
    threshold,
    count: due.length,
    // 分两类给建议：能直接沉的 vs 要先投池子才能沉的
    canDemoteNow: due.filter(r => r.poolMatches.length > 0),
    needSubmitFirst: due.filter(r => r.poolMatches.length === 0 && r.demoteScore >= threshold),
    all: due,
    note: '「可以沉」＝池子里已有对应条目，删掉常驻这份不丢信息；「要先投」＝池子里没有，得先写进池子再删',
  }
}

/**
 * 把提醒渲染成一行文本（挂到 /checkup 或 /remind 上用）
 */
export function renderResidentHint(result) {
  if (!result || !result.count) return null
  const lines = [`常驻层有 ${result.count} 条建议沉底（省额度）`]
  if (result.canDemoteNow.length) {
    lines.push(`  · 可直接沉（池子已有）：${result.canDemoteNow.map(r => r.id.slice(0, 8)).join('、')}`)
  }
  if (result.needSubmitFirst.length) {
    lines.push(`  · 要先投进池子：${result.needSubmitFirst.map(r => r.id.slice(0, 8)).join('、')}`)
  }
  return lines.join('\n')
}
