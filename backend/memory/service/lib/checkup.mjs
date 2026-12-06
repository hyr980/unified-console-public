// 体检 —— 3.0 版。对应 2.0 的 `状态.mjs`
//
// ⭐ 存在理由：AGENTS.md「作业单」第 1 条要求每会话开工先看状态。
//    没有它，我就不知道注入水位（8000 字符报警线）快没快撑爆，
//    也不知道备份落后几天 —— 只能靠"感觉"，而感觉不会报警。
//
// ⚠️ 只读：不碰记忆内容，只写它自己的记账本 `data/.维护记录.json` 里的一行。
//
// ⭐ 2026-11-02 重写：前三节原来读 2.0 的死文件（soul-md core.md / memento.db / memoir.json），
//    那些插件已 disabled、不再注入，量它们等于量尸体。现在改成：
//    直接调插件真实的 renderMemory3（store.js），量我每轮**真正看到的**注入水位。
import { readFileSync, readdirSync, statSync, existsSync, writeFileSync, mkdirSync } from 'node:fs'
import { createRequire } from 'node:module'
const require = createRequire(import.meta.url)
import { join } from 'node:path'
import { dataDir } from './paths.mjs'
import { renderMemory3 } from './renderStore.mjs'
import { vectorStaleness } from './backfill.mjs'

// 宿主数据根：环境变量优先，默认 ~/dsh-data（不写死盘符，发行版可移植）
const HOME = process.env.DSH_DATA_HOME || join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data')
const DAY = 86400000
const chars = (s) => [...s].length

/**
 * 注入水位：真实复刻插件 store.js 的 renderMemory3（这才是每轮真注入的东西）。
 * 返回三个 section：① 永久层（人设卡＋agent＋user）② 动态层 ③ 总量对照 8000。
 */
function checkInject() {
  const sections = []
  const problems = []
  try {
    const r = renderMemory3({ dataDir: dataDir() })
    const d = r.detail || {}
    const pct = (r.chars / 8000 * 100).toFixed(1)

    // ① 永久层：人设卡＋agent 桶＋user 桶（永不沉降）
    sections.push({
      name: '① 永久层 —— 每轮必给，永不沉降',
      lines: [
        `人设卡  ${d.personaChars} 字符`,
        `agent 桶  ${d.agentChars} 字符（进 ${d.agentKept} 条）`,
        `user 桶  ${d.userChars} 字符（进 ${d.userKept} 条）`,
      ],
    })

    // ② 动态层：当前状态＋常用知识（会沉降）
    sections.push({
      name: '② 动态层 —— 短期记忆，打分竞争',
      lines: [
        `动态层  ${d.dynamicChars} 字符（进 ${d.dynamicKept} 条 / 候选 ${d.dynamicCandidates}，跳过 ${d.dynamicSkipped}）`,
      ],
    })

    // ③ 总量：对照 8000 报警线
    const totalLines = [`注入总量  ${r.chars} 字符 / 8000（${pct}%）`]
    if (r.chars > 8000) {
      problems.push(`注入总量 ${r.chars}/8000 超报警线（不截断，但竞争档已无空间）`)
    } else if (r.chars > 8000 * 0.9) {
      problems.push(`注入总量 ${r.chars}/8000 逼近报警线（>90%，竞争档空间 <10%）`)
    }
    const remaining = Math.max(0, 8000 - r.chars)
    totalLines.push(`剩余额度  ${remaining} 字符（给动态层竞争档用）`)
    sections.push({ name: '③ 注入总量 —— 8000 报警线', lines: totalLines })
  } catch (e) {
    problems.push('读注入水位失败：' + e.message)
    sections.push({ name: '① 永久层', lines: [] })
  }
  return { sections, problems }
}

/** 归档层：快照与备份落后几天 */
function checkArchive() {
  const out = { lines: [], problems: [] }
  const newest = (dir, filter = () => true) => {
    if (!existsSync(dir)) return null
    let best = null
    for (const f of readdirSync(dir)) {
      if (!filter(f)) continue
      try {
        const t = statSync(join(dir, f)).mtimeMs
        if (!best || t > best.t) best = { f, t }
      } catch {}
    }
    return best
  }
  // ⚠️ 2026-11-03：原来用 toISOString()（UTC）⇒ 本地 10-31 03:30 的文件被显示成 10-30，
  //    落后天数也跟着偏 1。改成本地日期。
  const ymd = (t) => {
    const d = new Date(t)
    const p = (n) => String(n).padStart(2, '0')
    return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`
  }
  const snap = newest(join(HOME, '备份/记忆-快照'), f => f.endsWith('.db'))
  if (snap) {
    const d = Math.floor((Date.now() - snap.t) / DAY)
    if (d > 3) out.problems.push(`记忆快照落后 ${d} 天`)
    out.lines.push(`快照  ${ymd(snap.t)}（落后 ${d} 天） — ${snap.f}`)
  }
  const bk = newest(join(HOME, '备份/记忆'))
  if (bk) {
    const d = Math.floor((Date.now() - bk.t) / DAY)
    if (d > 3) out.problems.push(`记忆备份落后 ${d} 天`)
    out.lines.push(`备份  ${ymd(bk.t)}（落后 ${d} 天） — ${bk.f}`)
  }
  return out
}

/**
 * 跑一次体检。
 * @param db 记忆库 3.0 的库连接（用来报条目/向量/类目数、以及数据自身的健康状况）
 */
export function runCheckup(db) {
  const now = new Date()
  const sections = []
  const problems = []

  // ①–③ 注入水位（真实复刻插件 renderMemory3）
  const inj = checkInject()
  sections.push(...inj.sections)
  problems.push(...inj.problems)

  // ④ 记忆库自身（3.0 的数据健康）
  const self = []
  try {
    const items = db.prepare('SELECT COUNT(*) AS n FROM items').get().n
    const vecs = db.prepare('SELECT COUNT(*) AS n FROM vectors').get().n
    const cats = db.prepare('SELECT COUNT(*) AS n FROM categories').get().n
    const arch = db.prepare("SELECT COUNT(*) AS n FROM items WHERE status='archived'").get().n
    const sup = db.prepare("SELECT COUNT(*) AS n FROM items WHERE status='superseded'").get().n
    const noSum = db.prepare("SELECT COUNT(*) AS n FROM items WHERE (summary IS NULL OR TRIM(summary)='') AND COALESCE(origin,'') <> 'pool'").get().n
    const noHead = db.prepare("SELECT COUNT(*) AS n FROM items WHERE summary_head IS NULL OR TRIM(summary_head)=''").get().n
    const noVer = db.prepare('SELECT COUNT(*) AS n FROM items WHERE verified_at IS NULL').get().n
    const atts = db.prepare('SELECT COUNT(*) AS n FROM attachments').get().n
    self.push(`条目 ${items}（归档 ${arch}、被取代 ${sup}）| 向量 ${vecs} | 类目 ${cats}`)
    self.push(`缺摘要 ${noSum} | 缺摘要头 ${noHead} | 没有验证时间 ${noVer} | 附件 ${atts}`)
    // ⭐ 正确判据是查「该有却没有」和「孤儿向量」，不是比总数。
    //    （handover 与 always/人设卡 按设计不建向量，见 backfill.mjs）
    // ⭐ 2026-11-03 加 `origin <> 'pool'`：竞争档条目**按设计不建向量、不填 summary**
    //    （用户原话：「竞争档本来就不能弄向量，经常变动的怎么建向量」）。
    //    池子的正文会随时被改被删，向量建了就是过期快照，语义检索反而召回死内容；
    //    池子的通道是 /pool（按工作区＋事件类别捞，按热度排），压根不走向量。
    //    ⇒ 原来这里把它们算成「1123 条该有向量却没有 / 1122 条没有摘要」，
    //    天天报红、又永远修不掉，是体检口径错了，不是数据坏了。
    //    ⚠️ 历史包袱：pool 里 1339 条**确实有向量**（id ≤ 1978 那批，迁移时被一并算过）。
    //    它们是死向量，但留着不害事（recall 里 domain 过滤不会串），暂时不清。
    const shouldHaveVec = db.prepare(`
      SELECT COUNT(*) n FROM items i
      WHERE i.status = 'active'
        AND COALESCE(i.domain, 'memory') = 'memory'
        AND COALESCE(i.inject_kind, 'none') <> 'always'
        AND COALESCE(i.origin, '') <> 'pool'
        AND i.id NOT IN (SELECT item_id FROM vectors)
    `).get().n
    const orphanVec = db.prepare('SELECT COUNT(*) n FROM vectors WHERE item_id NOT IN (SELECT id FROM items)').get().n
    const poolN = db.prepare("SELECT COUNT(*) AS n FROM items WHERE COALESCE(origin,'')='pool'").get().n
    self.push(`该有向量却没有 ${shouldHaveVec} | 孤儿向量 ${orphanVec}（always 与人设卡按设计不建向量；竞争档 ${poolN} 条按设计不建，已排除）`)
    if (shouldHaveVec > 0) problems.push(`${shouldHaveVec} 条该有向量却没有（语义检索会漏它们）`)
    if (orphanVec > 0) problems.push(`${orphanVec} 条向量指向已不存在的条目（可清）`)
    if (noSum > 0) problems.push(`${noSum} 条没有摘要`)

    // ⭐ 2026-11-15 加：向量与正文是否对得上（text_hash 比对）。
    //    这一类错**不报不崩**：正文改了、向量还是旧的，检索照样返回结果、只是按旧语义找。
    //    ⇒ 只把 stale 报成问题；unknown（加列前的老向量）不算错，只是没法核对。
    const vs = vectorStaleness(db)
    self.push(`向量与正文一致 ${vs.ok} | 陈旧 ${vs.stale} | 无法核对 ${vs.unknown}（共 ${vs.total}）`)
    if (vs.stale > 0) problems.push(`${vs.stale} 条向量是按旧文本算的（检索会按过时语义找）。修：/embed/backfill {force:true}`)
    // ⚠️ 2026-11-03 排除空标题：竞争档按设计不写标题（2462 条 title=''），
    //    原来这一条会报「同名条目 1 组」然后列出一串空白，是噪音。
    const dup = db.prepare("SELECT title, COUNT(*) AS n FROM items WHERE TRIM(COALESCE(title,'')) <> '' GROUP BY title HAVING n > 1 LIMIT 5").all()
    if (dup.length) self.push(`同名条目 ${dup.length} 组（前几：${dup.map(d => d.title.slice(0, 16)).join(' / ')}）`)
    const integrity = db.prepare('PRAGMA integrity_check').get()
    self.push(`库完整性：${Object.values(integrity)[0]}`)
  } catch (e) { problems.push('查库失败：' + e.message) }
  sections.push({ name: '④ 记忆库自身（3.0 数据健康）', lines: self })

  // ⑤ 归档层
  const arc = checkArchive()
  sections.push({ name: '⑤ 归档层 —— 要追溯时翻', lines: arc.lines })
  problems.push(...arc.problems)

  // 记账：写下"最后体检"
  let recordWritten = null
  try {
    const recPath = join(dataDir(), '.维护记录.json')
    let rec = {}
    try { rec = JSON.parse(readFileSync(recPath, 'utf8')) } catch {}
    rec['最后体检'] = now.toISOString()
    mkdirSync(dataDir(), { recursive: true })
    writeFileSync(recPath, JSON.stringify(rec, null, 2) + '\n', 'utf8')
    recordWritten = recPath
  } catch (e) { /* 记账失败不影响体检 */ }

  return {
    ok: problems.length === 0,
    time: now.toLocaleString('zh-CN', { hour12: false }),
    sections,
    problems,
    recordWritten,
    advice: problems.length ? '有需要处理的事，见 problems' : '全部正常，不用管',
  }
}
