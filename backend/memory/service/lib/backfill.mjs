// 批量补向量：把「active 且还没有向量」的条目算出来落库
// ⚠️ 默认**只算 memory 域**：`lib/recall.mjs` 的向量池只按 status 过滤、**没有按 domain 过滤**
//    ⇒ 一旦给 handover（交接流水）也算向量，它们就会串进记忆检索里（用户 2026-10-31 定的分域正是要隔离这个）。
import { embed } from './embed.mjs'
import { putVector, logEvent, logEventAs, hashIndexText } from './db.mjs'
import { indexText } from './text.mjs'

const BATCH = 24

/**
 * @param domain        'memory'（默认）／'handover'／'all'
 * @param limit         最多算几条（0＝不限）；分批跑时用
 * @param includeAlways 默认 **false**：`inject_kind='always'`（人设卡／core／memento）**不进向量池** ——
 *                      它们本来就每轮注入，再进检索就是"搜个技术问题召回整张人设卡"那种噪音。
 *                      `index`（topics）要算：正文本来就指望按需检索到。
 * @param includePool   默认 **false**：竞争档（`origin='pool'`）**一律不建向量**。
 *                      ⚠️ 2026-11-03 用户定：「竞争档本来就不能弄向量，经常变动的怎么建向量」
 *                      —— 池子正文随时改／删，向量建下去就是过期快照，语义检索反而召回死内容；
 *                      池子的通道是 /pool（按工作区＋事件类别捞、按热度排），压根不走向量。
 *                      历史包袱：id ≤ 1978 那批 1339 条**确实被算过向量**（迁移后第一次全量补算
 *                      时这个口子还没关），它们白占 1778 里的一大半，且全是死向量。
 * @param force         默认 false＝只补"还没有向量"的。**改 `indexText` 口径时必须传 true**：
 *                      旧版只挑 `v.item_id IS NULL`，已有向量的 1523 条**不会被重算**，
 *                      等于改了口径库里的向量还是旧口径（`putVector` 是 UPDATE-first，覆盖安全）。
 */
export async function backfillVectors(db, { domain = 'memory', limit = 0, dryRun = false, includeAlways = false, includePool = false, force = false } = {}) {
  const rows = db.prepare(`
    SELECT i.id, i.title, i.body, i.summary, i.aliases
    FROM items i LEFT JOIN vectors v ON v.item_id = i.id
    WHERE i.status = 'active'
      ${force ? '' : 'AND v.item_id IS NULL'}
      AND (? = 'all' OR COALESCE(i.domain, 'memory') = ?)
      AND (? = 1 OR COALESCE(i.inject_kind, 'none') <> 'always')
      AND (? = 1 OR COALESCE(i.origin, '') <> 'pool')
    ORDER BY i.id
  `).all(domain, domain, includeAlways ? 1 : 0, includePool ? 1 : 0)

  const todo = limit > 0 ? rows.slice(0, limit) : rows
  const parseJ = (s) => { try { return JSON.parse(s || '[]') } catch { return [] } }
  // 与入库完全同口径：indexText(title, 正文, 别名)
  const texts = todo.map(r => indexText(r.title, r.body || r.summary || r.title, parseJ(r.aliases)))

  const out = {
    domain, candidates: rows.length, planned: todo.length,
    dryRun, chars: texts.reduce((a, t) => a + t.length, 0),
    skippedAlways: includeAlways ? 0 : db.prepare(
      "SELECT COUNT(*) n FROM items WHERE status='active' AND COALESCE(inject_kind,'none')='always'").get().n,
    skippedPool: includePool ? 0 : db.prepare(
      "SELECT COUNT(*) n FROM items WHERE status='active' AND COALESCE(origin,'')='pool'").get().n,
    done: 0, ids: [],
  }
  if (dryRun || !todo.length) return out

  // 按长度排序分批：减少批内 padding 浪费
  const order = texts.map((t, i) => i).sort((a, b) => texts[a].length - texts[b].length)
  await embed(['warmup'])
  for (let s = 0; s < order.length; s += BATCH) {
    const idx = order.slice(s, s + BATCH)
    const vecs = await embed(idx.map(i => texts[i]))
    idx.forEach((i, k) => {
      // ⭐ 2026-11-15：连指纹一起存（与 items.mjs 的写入路径同口径）
      putVector(db, todo[i].id, vecs[k], hashIndexText(texts[i]))
      out.done++; out.ids.push(todo[i].id)
    })
  }
  logEventAs(db, 'embed_backfill', { domain, done: out.done, chars: out.chars, remaining: rows.length - out.done })
  out.remaining = rows.length - out.done
  return out
}

/** 向量覆盖体检：各域各状态有多少条还缺向量 */
export function vectorCoverage(db) {
  return db.prepare(`
    SELECT COALESCE(domain,'memory') d, status, COUNT(*) n,
           SUM(CASE WHEN v.item_id IS NOT NULL THEN 1 ELSE 0 END) hasVec
    FROM items i LEFT JOIN vectors v ON v.item_id = i.id
    GROUP BY 1, 2 ORDER BY 1, 2
  `).all()
}

/**
 * 向量陈旧体检（2026-11-15 加）：正文/标题/别名改过，但向量还是按旧文本算的。
 *
 * ⭐ 为什么必须有（这是本条的唯一理由）：
 *   `items.mjs` 靠 `indexChanged` 的**布尔判断**来决定重算，逻辑本身对；
 *   但那是一道"前门"—— 只要哪天有人绕过它（直接 SQL UPDATE、或某个新写的
 *   导入脚本忘了走 saveItem），正文变了而向量不变，**检索照样返回结果**，
 *   只是按旧语义找的。这种错不报、不崩、结果看着正常，是最难发现的一类。
 *   有了 text_hash，就能在体检时把"算过但过期"和"根本没算"分开报。
 *
 * @returns {{total:number, unknown:number, stale:number, ok:number, sample:Array}}
 *   unknown = 加列前的老向量（text_hash 为 NULL），**不代表错**，只是没法核对
 *   stale   = 有 hash 但跟当前索引文本对不上 ⇒ 真陈旧
 * ⚠️ 只算 memory 域、非竞争档、active：另两类本来就不该有向量（竞争档明确不建）。
 */
export function vectorStaleness(db, { limit = 10 } = {}) {
  const rows = db.prepare(`
    SELECT i.id, i.title, i.body, i.summary, i.aliases, v.text_hash
    FROM vectors v JOIN items i ON i.id = v.item_id
    WHERE i.status = 'active'
      AND COALESCE(i.origin, '') <> 'pool'
      AND COALESCE(i.domain, 'memory') = 'memory'
  `).all()

  const parseJ = (s) => { try { return JSON.parse(s || '[]') } catch { return [] } }
  const out = { total: rows.length, unknown: 0, stale: 0, ok: 0, sample: [] }
  for (const r of rows) {
    if (!r.text_hash) { out.unknown++; continue }
    // ⚠️ 必须与算向量时**同一段文本**：indexText(title, body||summary||title, aliases)。
    //    少了附件那段（attText）—— 那部分在 saveItem 里拼，这里拿不到，会把它判成陈旧。
    //    ⇒ 对挂了附件的条目**跳过核对**（宁可漏报，不可误报：误报会让整套体检失去信任）。
    const hasAtt = db.prepare('SELECT COUNT(*) n FROM attachments WHERE item_id = ?').get(r.id).n > 0
    if (hasAtt) { out.unknown++; continue }
    const text = indexText(r.title, r.body || r.summary || r.title, parseJ(r.aliases))
    if (hashIndexText(text) === r.text_hash) out.ok++
    else {
      out.stale++
      if (out.sample.length < limit) out.sample.push({ id: r.id, title: String(r.title || '').slice(0, 40) })
    }
  }
  out.note = out.stale
    ? `⚠ ${out.stale} 条的向量是按旧文本算的 —— 检索会按过时的语义找。修：/embed/backfill {force:true}`
    : (out.ok
      ? `向量与正文一致（另 ${out.unknown} 条无法核对：加列前的老向量或挂了附件的）`
      : (out.total
        ? `${out.total} 条向量都没有可比对的基准（text_hash 为空，加列前算的）—— 想让核对生效请跑 /embed/backfill {force:true}（约 15 秒）`
        : '库里没有向量'))
  return out
}
