// 「命名」：一簇具象 → 一句抽象规律（说明书 7.5 / 7.5.1 / 7.6.2）
//
// 这是「做梦/命名提示词」待办的落地。nightly.mjs 的 clusterAndLink 只负责
// 「哪几条在说同一件事」并落 same_cluster 链；本模块负责下一步——把这一簇
// 命名成一句规律，并**事后向量验**这条规律有没有跑偏。
//
// ⚠️ 分工硬边界（说明书 7.0）：
//   · 抽象化（具象 → 规律）**永远由 Lead 写** —— 需要判断"什么才是真正的规律"，
//     外部模型没有这个上下文，抽错一次会污染整层。
//   · 所以本模块**绝不自动命名**：buildNamePrompt 只产「指令」，verifyAbstraction 只「验」，
//     中间那一句规律，是人（Lead）写出来的。
//
// 三条笼头（说明书 7.5，缺一不可）：
//   ① 输入是「一簇具象 ＋ 明确指令」，不是"你自己看看该总结啥"；
//   ② 输出写死：一句规律，祈使句、不带日期、不带案例、≤40 字，超了退回重写；
//   ③ 事后向量验：拿规律跟簇内每条算距离，离群太远的说明簇里有异类，拆开重来。

import { embed, init } from './embed.mjs'
import { blobToVec } from './db.mjs'

/** 摘要头／摘要／标题里取一个能看的，截短防刷屏 */
function shortLine(it) {
  const s = String(it.summary_head || it.summary || it.title || '').replace(/\s+/g, ' ').trim()
  return [...s].slice(0, 120).join('') || '(空)'
}

/**
 * 命名指令模板：给 Lead 自己看（照着写），或贴给 Marvis 出草稿。
 * @param {Array<{id:number,title:string,summary_head?:string,summary?:string}>} items
 * @returns {string} 一段明确指令
 */
export function buildNamePrompt(items) {
  const listed = items
    .map((it, i) => `[${i + 1}] #${it.id} ${it.title}\n    ${shortLine(it)}`)
    .join('\n')
  return [
    '以下是同一件事的几条具象记录（由聚类挑出）。请把它们命名成**一条抽象规律**。',
    '',
    listed,
    '',
    '要求（三条笼头，缺一不可）：',
    '1. 只输出一句话：祈使句（"要…／别…／先…／凡…就…"开头），是一条能执行的规律，不是对这几条的复述；',
    '2. 不带日期、不带具体案例、不带人名／路径／具体值（这些留在原文里，不丢）；≤40 字，超了算不合格；',
    '3. 规律必须能覆盖下面每一条——哪条覆盖不住，说明它不该在这簇里，单独列进 outliers。',
    '',
    '输出格式（JSON）：',
    '{"rule":"一句≤40字祈使句规律","covers":[被覆盖的 ids],"outliers":[覆盖不住的 ids],"note":"可选：为什么这几条算一类"}',
  ].join('\n')
}

/**
 * 事后向量验：拿写好的规律跟簇内每条算余弦距离。
 * 只报数，不替人拆簇、不替人下结论。
 * @param db             SQLite 连接（只读即可）
 * @param {string} ruleText   Lead 写好的那句规律
 * @param {number[]} ids      簇内条目 id
 * @returns {{rule, distances:Array<{id,title,cos}>, avg, min, max}}
 */
export async function verifyAbstraction(db, ruleText, ids) {
  await init()
  const [rv] = await embed([ruleText])
  const distances = []
  for (const id of ids) {
    const r = db.prepare(`
      SELECT v.vec AS vec, i.title AS title
      FROM vectors v JOIN items i ON i.id = v.item_id
      WHERE v.item_id = ?
    `).get(Number(id))
    if (!r) {
      distances.push({ id: Number(id), title: '(无向量)', cos: null })
      continue
    }
    const v = blobToVec(r.vec)
    let dot = 0
    for (let d = 0; d < v.length; d++) dot += rv[d] * v[d]
    distances.push({ id: Number(id), title: String(r.title), cos: +dot.toFixed(3) })
  }
  const nums = distances.filter((d) => d.cos != null).map((d) => d.cos)
  const avg = nums.length ? nums.reduce((a, b) => a + b, 0) / nums.length : 0
  return {
    rule: ruleText,
    distances,
    avg: +avg.toFixed(3),
    min: nums.length ? Math.min(...nums) : null,
    max: nums.length ? Math.max(...nums) : null,
    note: '余弦越接近 1 越覆盖得住；明显低于同簇平均（min 远小于 avg）的那条，可能是簇里的异类，该拆出去。',
  }
}

export default { buildNamePrompt, verifyAbstraction }
