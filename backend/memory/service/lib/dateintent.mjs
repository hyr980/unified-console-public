// 日期意图解析（2026-11-15 加）：把「昨天／前天／2026-11-09／11月9日／最近3天」解析成日期区间
//
// 为什么需要它（原缺陷实测）：竞争档的 poolSearch 只有「工作区＋事件类别＋正文 LIKE」，
//   **零时间维度**。问「昨天记了什么」，能不能搜到全靠那条正文里恰好有「昨天」两个字，
//   而进入时间是结构信息、关键词替不了。
//
// ⚠️ 只解析、不检索：本文件是纯函数，没有任何 DB／网络依赖（便于单测与 now 注入）。
//
// ⭐ 2026-11-15 用户定：**只给竞争档（动态层）用，静态层不加**。
//    原因：静态层的 mtime 大面积不可信（实测 207 条都是导入日 2026-10-07 那一批），
//    拿它当日期口径等于把检索范围砍到错的那些天上；而竞争档每条都有 event_at（写入即填，
//    实测 2478 条 100% 有值），那才是真正的「哪一天进池子的」。
//    ⇒ 本文件只负责**解析**，日期口径（用哪一列）由调用方决定（pool.mjs 用 event_at）。

const CN = { 一: 1, 二: 2, 三: 3, 四: 4, 五: 5, 六: 6, 日: 7, 七: 7, 八: 8, 九: 9, 十: 10 }

/** 中文数字（1~99）→ 阿拉伯数字；认不出返回 NaN */
export function cn2num(s) {
  const t = String(s || '').trim()
  if (/^\d+$/.test(t)) return Number(t)
  if (!t) return NaN
  if (t === '十') return 10
  if (t.length === 1) return CN[t] ?? NaN
  if (t.length === 2 && t[0] === '十') return 10 + (CN[t[1]] ?? NaN)
  if (t.length === 2 && t[1] === '十') return (CN[t[0]] ?? NaN) * 10
  if (t.length === 3 && t[1] === '十') return (CN[t[0]] ?? NaN) * 10 + (CN[t[2]] ?? NaN)
  return NaN
}

const pad = (n) => String(n).padStart(2, '0')
/** Date → 'YYYY-MM-DD'（**本地时区**：用户按本机日期说话） */
export const ymd = (d) => `${d.getFullYear()}-${pad(d.getMonth() + 1)}-${pad(d.getDate())}`

function shiftDays(base, days) {
  const x = new Date(base.getTime())
  x.setDate(x.getDate() + days)
  return x
}

/** 校验一个 年-月-日 是否真实存在（2 月 30 日要拒掉） */
function realDay(y, m, d) {
  if (!(m >= 1 && m <= 12) || !(d >= 1 && d <= 31)) return null
  const dt = new Date(y, m - 1, d)
  if (dt.getFullYear() !== y || dt.getMonth() !== m - 1 || dt.getDate() !== d) return null
  return dt
}

/**
 * 从一句话里解析日期意图。
 * @param {string} query 用户的查询词
 * @param {number} now   时间基准（ms），默认当前；测试可注入固定值
 * @returns {null | {kind:'day'|'range', from:string, to:string, matched:string, days:number}}
 *   没有日期意图 ⇒ null。`from`/`to` 都是 'YYYY-MM-DD'（闭区间）。
 *
 * 认的写法（其余一律不认，**宁可不解析也别猜错**）：
 *   相对：今天／今日／昨天／昨日／前天／大前天／「N 天前」（阿拉伯或中文数字）
 *   区间：最近 N 天／近 N 天／过去 N 天
 *   绝对：2026-11-09／2026/11/9／2026年11月9日／11月9日（带年份的 `-`/`/` 写法；裸 `11-09` 不认，防版本号误判）
 *
 * 返回值里除区间外还带 `stripQuery` ＝**把日期片语从查询词里剔掉后的剩余词**。
 *   ⭐ 为什么必须剔（2026-11-15 实测踩到）：库里一堆条目正文写着「昨天」「今天」，
 *   原样丢给 BM25 会拿"昨天"二字去匹配，返回一批跟那天毫无关系的条目。
 *   日期片语只是**过滤条件**，不该参与相关性打分。
 */
export function parseDateIntent(query, now = Date.now()) {
  const s = String(query || '')
  if (!s.trim()) return null
  const today = new Date(now)
  const mk = (o) => ({ ...o, stripQuery: stripDateWords(s, o.matched) })

  // ① 区间：最近/近/过去 N 天
  const range = s.match(/(?:最近|近|过去)\s*(\d{1,2}|[一二三四五六七八九十]{1,3})\s*[天日]/)
  if (range) {
    const n = cn2num(range[1])
    if (Number.isFinite(n) && n >= 1 && n <= 90) {
      return mk({ kind: 'range', from: ymd(shiftDays(today, -(n - 1))), to: ymd(today), matched: range[0], days: n })
    }
  }

  // ② 相对单日（⚠️ 大前天必须排在 前天 前面，否则被 /前天/ 先吃一口）
  const REL = [
    [/(?:大前天)/, -3],
    [/(?:前天)/, -2],
    [/(?:昨天|昨日)/, -1],
    [/(?:今天|今日)/, 0],
  ]
  for (const [re, d] of REL) {
    if (re.test(s)) {
      const day = ymd(shiftDays(today, d))
      return mk({ kind: 'day', from: day, to: day, matched: re.exec(s)[0], days: 1 })
    }
  }

  // ③「N 天前」
  const ago = s.match(/(\d{1,2}|[一二三四五六七八九十]{1,3})\s*[天日]前/)
  if (ago) {
    const n = cn2num(ago[1])
    if (Number.isFinite(n) && n >= 0 && n <= 90) {
      const day = ymd(shiftDays(today, -n))
      return mk({ kind: 'day', from: day, to: day, matched: ago[0], days: 1 })
    }
  }

  // ④ 绝对日期
  // ⚠️ 必须带年份才认 `-`／`/`／`.` 分隔的写法 —— 否则「deepseek 1.5」「dsh 0.2.2」
  //    「记忆库3.0」全会被判成 1 月 5 日／0 月 2 日／3 月 0 日。**宁可不解析，也别猜错**。
  //    中文「11月9日」有 月/日 这个单位做锚点，不歧义，可以省略年份。
  let m = s.match(/(?<!\d)(20\d{2})\s*[-/.年]\s*(\d{1,2})\s*[-/.月]\s*(\d{1,2})\s*日?/)
  if (m) {
    // 路径里的日期不算意图：`<workspace>/2026-11/09` 明显是在指一个目录，不是在问那天干了什么
    const at = m.index
    const prev = at > 0 ? s[at - 1] : ''
    const next = s[at + m[0].length] || ''
    const inPath = /[\/\\]/.test(prev) || /[\/\\]/.test(next)
    if (!inPath) {
      const dt = realDay(Number(m[1]), Number(m[2]), Number(m[3]))
      if (dt) return mk({ kind: 'day', from: ymd(dt), to: ymd(dt), matched: m[0].trim(), days: 1 })
    }
  }
  // 中文月日（省略年份 ⇒ 本年度；不跨年猜，猜错比不解析更糟）
  m = s.match(/(?<![\d\w])(\d{1,2})\s*月\s*(\d{1,2})\s*日?/)
  if (m) {
    const dt = realDay(today.getFullYear(), Number(m[1]), Number(m[2]))
    if (dt) return mk({ kind: 'day', from: ymd(dt), to: ymd(dt), matched: m[0].trim(), days: 1 })
  }
  return null
}

/**
 * 把日期片语从查询词里剔掉，剩下的才是真正该拿去检索的词。
 * ⚠️ 只在**片语整块出现**时才剔（substring，不是逐字删），避免把「今天」两字删了却留下残字。
 * ⚠️ 剔完只剩空白时返回空串 —— 调用方要退回原查询（只有一个日期词时，"搜那天"就是目的本身）。
 */
function stripDateWords(query, matched) {
  if (!matched) return String(query || '')
  return String(query || '').split(matched).join(' ').replace(/\s+/g, ' ').trim()
}

/**
 * 把一个日期意图转成**本机时区的毫秒区间**（闭区间，含首含尾）。
 *
 * ⭐ 为什么不在 SQL 里用 `date(x/1000,'unixepoch','+8 hours')`：
 *    那等于把「东八区」硬编码进 SQL —— 换台机器、改个时区设置就错一天，
 *    而且错得**不报错**（悄悄少几条），最难查。
 *    ⇒ 时区换算只在 JS 里做（`new Date(y, m-1, d)` 天然按本机时区），SQL 只比数字。
 *
 * @param {{from:string,to:string}} d  'YYYY-MM-DD'
 * @returns {{fromMs:number, toMs:number}}
 */
export function rangeToEpoch(d) {
  const [fy, fm, fd] = String(d.from).split('-').map(Number)
  const [ty, tm, td] = String(d.to).split('-').map(Number)
  const fromMs = new Date(fy, fm - 1, fd, 0, 0, 0, 0).getTime()
  // 末日 23:59:59.999：用「次日本地零点 - 1」算，跨月跨年、夏令时都自动对
  const toMs = new Date(ty, tm - 1, td + 1, 0, 0, 0, 0).getTime() - 1
  return { fromMs, toMs }
}

/** 给人看的一句话（CLI／日志用） */
export function describeDateIntent(d) {
  if (!d) return ''
  const r = d.kind === 'day' ? `日期＝${d.from}` : `日期＝${d.from} ~ ${d.to}`
  return `${r}（「${d.matched}」）`
}
