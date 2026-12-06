// 文本处理：索引文本构造 + 结构化字段提取
// 这两个函数原来是 import-pool.mjs 里的私有函数，抽出来给「导入」和「/save 接口」共用，
// 保证**同一条目无论走哪条路入库，索引口径完全一致**。

/**
 * ⭐ 小节标题进索引＝**默认关**（2026-10-31 实测定的，别再"顺手"打开）。
 *    归因实验（同一 50 题、同一库、都以全量重算后的新鲜索引为对照）：
 *      旧口径＋新鲜重算            @1=44/50  MRR=0.9190  平均排名 1.320
 *      只给 BM25 加小节标题        @1=44/50  MRR=0.9130  平均排名 1.380   ← 持平略负
 *      向量侧也加（两路都加）      @1=41/50  MRR=0.8819  平均排名 1.440   ← 掉 3 道
 *    ⇒ **净负收益**：索引文本一长，512 token 里主信号被稀释（池子里"别名不是越多越好"是同一条理）。
 *    要开：`MEM3_SECT=1` 两路全开；`MEM3_SECT_VEC=1` / `MEM3_SECT_BM25=1` 单路开（留着做实验用）。
 *    ⚠️ 开关一旦变化，**必须全量重算向量**（`/embed/backfill {force:true}`），否则库里还是旧口径的向量。
 */
const openOn = k => process.env[k] === '1'
export const sectOn = () => openOn('MEM3_SECT')
export const sectVecOn = () => sectOn() || openOn('MEM3_SECT_VEC')
export const sectBm25On = () => sectOn() || openOn('MEM3_SECT_BM25')

/**
 * 抽各级**小节标题**（`##` ～ `######`），供向量与 BM25 两路共用，保证清洗口径一致。
 * ⚠️ 一级 `#` 跳过：那是条目标题，调用方已单独传进索引文本，重复进只会稀释信号。
 * ⚠️ 两种写法都要（2026-10-31 实测：库里 **133 条写「##标题」不带空格**，只认 `## ` 会全漏）。
 * ⭐ 取法＝**头部几节 ＋ 尾部几节**：实测带「## 补（2026-10-31 …）」这类 `/edit append` 并回节的
 *    13 条里，抽 8 条有 4 条落在**第 9 节之后** ⇒ 只从头取 N 个，恰好把要救的那批漏掉。
 *    尾部＝最新并回的事实，头部＝结构总览，两头都得给。
 * @param maxLines 总共最多取几个
 * @param tail     其中留给尾部几个（其余给头部）
 */
export function sectionTitles(text, { maxLines = 12, maxChars = 36, tail = 8 } = {}) {
  const all = []
  for (const raw of String(text || '').split('\n')) {
    const m = /^#{2,6}\s*(\S.*)$/.exec(raw.trim())
    if (!m) continue
    const s = m[1].replace(/[*`>]/g, '').replace(/\s+/g, ' ').trim().slice(0, maxChars)
    if (s.length >= 3 && !all.includes(s)) all.push(s)
  }
  if (all.length <= maxLines) return all
  const headCount = Math.max(0, maxLines - tail)
  const picked = [...all.slice(0, headCount), ...all.slice(all.length - (maxLines - headCount))]
  return Array.from(new Set(picked))
}

/**
 * 索引文本：标题 + 首段(160) + 关键词 + 现象别名 + 各级小节标题
 * ⚠️ 不整段正文 —— 2.0 实测过，长文本会互相"平均化"，反而让相关条目分数变低。
 * ⚠️ 但**小节标题要进**（用户 2026-10-31 定）：`/edit append` 并回尾部的真相全靠小标题当线索，
 *    旧版把 `#` 开头的行**全部排除**，导致长条目的各级小标题与尾部小节两边都检索不到。
 *    放最后拼：超长被截断时先丢它，不挤主信号。
 */
export function indexText(title, text, aliases = [], opts = {}) {
  const lines = String(text || '').split('\n').map(l => l.trim()).filter(Boolean)
  const body = lines.filter(l => !l.startsWith('#'))
  let lead = ''
  for (const l of body) {
    if (l.startsWith('>') || l.startsWith('[[')) continue
    lead = l
    break
  }
  const kws = []
  const re = /`([^`\n]{2,24})`/g
  let m
  while ((m = re.exec(String(text || ''))) !== null && kws.length < 12) {
    if (!m[1].startsWith('http')) kws.push(m[1])
  }
  const kw = Array.from(new Set(kws)).join(' ')
  const parts = [title]
  if (lead) parts.push(lead.slice(0, 160))
  if (kw) parts.push(kw)
  if (aliases.length) parts.push(aliases.join(' '))
  const sections = sectVecOn() ? sectionTitles(text, { maxLines: 6, tail: 4, ...opts }) : []
  if (sections.length) parts.push(sections.join(' '))
  return parts.join('\n')
}

/**
 * 摘要头：从完整摘要里切出**检索第一层要露的那一小截**（用户 2026-10-31 定）。
 * 规则：取第一个停顿（，。；！？）前的部分；太短（<8 字）就退回整句；最后硬截 maxLen。
 * 例子：
 *   完整摘要「`Start-Process` 起的进程活不过那条 pwsh 命令，常驻服务必须用后台作业起」
 *   → 摘要头「`Start-Process` 起的进程活不过那条 pwsh 命令」
 * ⚠️ 摘要头只是**判断要不要点开的线索**，不是内容的完整概括；完整摘要留在 summary 字段。
 */
export function makeSummaryHead(summary, maxLen = 40) {
  const s = String(summary || '').replace(/\s+/g, ' ').trim()
  if (!s) return ''
  const SEP = /[，。；;！!？?\n：]/
  // 先取第一分句；**太短就接着往下并**（"`Start-Process`" 这种只有个名字的头，判断不了任何事）
  const parts = s.split(SEP)
  let head = parts[0].trim()
  for (let k = 1; k < parts.length && head.length < 20; k++) {
    const next = parts[k].trim()
    if (!next) continue
    head = head ? head + '，' + next : next
    if (head.length > maxLen) break
  }
  if (head.length <= maxLen) return head
  // 超长：先在限额内找自然断点收尾，别切在半句中间（"（切哪个引擎都" 这种最难看）
  const seg = head.slice(0, maxLen)
  const i = Math.max(
    seg.lastIndexOf('：'), seg.lastIndexOf('、'), seg.lastIndexOf('（'),
    seg.lastIndexOf('／'), seg.lastIndexOf(' '),
  )
  return i >= Math.floor(maxLen * 0.6) ? seg.slice(0, i) : seg
}

/**
 * 从正文拆出：body（去首行重复标题）、summary（一句话）、keywords（反引号词）
 * summary 的取法有优先级：① 2.0 条目的「是什么」字段 → ② 首个非列表行 → ③ 首个非标题行
 * ⚠️ 实测 81% 的 2.0 条目首段是列表/步骤，所以这条路只能拿到"还行"的摘要；
 *    真正好的摘要要靠读懂正文来写（子代理那批活）。
 */
export function extractFields(text, title) {
  const lines = String(text || '').split('\n')
  const bodyLines = lines.filter((l, i) => !(i === 0 && /^#\s/.test(l)))
  const body = bodyLines.join('\n').trim()

  let lead = ''
  // ① 「是什么」字段
  for (const raw of bodyLines) {
    const l = raw.trim()
    const m = l.match(/^[-*]\s*\*\*是什么\*\*[：:]\s*(.+)$/)
    if (m) { lead = m[1].trim(); break }
  }
  // ② 首个非列表、非表格、非标题的行
  if (!lead) {
    for (const raw of bodyLines) {
      const l = raw.trim()
      if (!l || l.startsWith('#') || l.startsWith('>') || l.startsWith('[[')) continue
      if (l.startsWith('-') || l.startsWith('*') || l.startsWith('|')) continue
      if (/^\d+\./.test(l)) continue
      lead = l.replace(/\*\*/g, '')
      break
    }
  }
  // ③ 实在没有就退回第一段非标题行（可能带列表符号）
  if (!lead) {
    for (const raw of bodyLines) {
      const l = raw.trim()
      if (!l || l.startsWith('#') || l.startsWith('>') || l.startsWith('[[')) continue
      lead = l.replace(/^[-*]\s*/, '').replace(/\*\*/g, '')
      break
    }
  }

  const kws = []
  const re = /`([^`\n]{2,24})`/g
  let mm
  while ((mm = re.exec(String(text || ''))) !== null && kws.length < 12) {
    if (!mm[1].startsWith('http')) kws.push(mm[1])
  }
  return { body, summary: lead.slice(0, 160), keywords: Array.from(new Set(kws)) }
}
