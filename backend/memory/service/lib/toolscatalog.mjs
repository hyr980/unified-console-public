// 工具清单生成：纯函数，不碰数据库、不碰向量
//
// ⚠️⚠️ 状态：**未接线，不再接**（2026-11-02 用户拍板）⚠️⚠️
//   现象：写完 147 行，但 service/index.mjs 和 plugin/index.js 里**没有任何调用**
//        （grep renderToolCatalog 只在这里和三个 _test_ 探针里出现）。
//   为什么不接：dsh-ops 0.4.4 已经用**真实工具注册表**做了同一件事，而且更彻底 ——
//        能把高级工具按需发现（`ops_discover_tools`）、能量化到 token
//        （发现入口 95 tokens / 默认文件面 242 / 完整 Bash 契约 678），
//        还不用我们自己维护。自己再搓一套是重复造轮子。
//        用户原话：「不做了，有这么牛逼的还手搓干什么，而且这个还不用我们自己维护」
//   为什么留着不删：三级降级逻辑（全列 → 去代表名 → native 截断）是真写过的，
//        哪天真要脱离 dsh-ops，这份能捡回来直接用。
//   ⇒ 改这个文件前先想清楚：你在维护一个**没有被调用的**模块。
//
// 依据：dsh-codemode/lib/rules.js 的真实实现
//   - scope        = exec?.agent
//   - hidden       = isMaskedName() = isHiddenName(前缀 mcp__ 等) || isForeignName(不属于本 preset)
//   - namespace    = mcp__<server>__<tool> → <server>；其余 → 'plugin'
//                    而 listingRow 里：未隐藏的一律算 'native'
//   - description  = truncate(desc, maxDescriptionChars)，默认 240

/**
 * 分级渲染工具清单。
 *
 * 字符预算的现实：工具名平均 12 字符，150 个全列 ≈ 1800 字符。
 * 所以「150 个压进 400 字符」只能靠分级：
 *   - native 组全列名字（这些是常用内置工具，知道名字最有用）
 *   - 其余组只给 数量 + 少量代表名（MCP/插件工具靠 code_tools_search 找）
 *
 * @param tools [{ name, namespace, description?, hidden? }]
 * @param opts.maxChars 字符上限（含标签行），默认 600
 * @param opts.mode 'auto' | 'full' | 'summary'
 *        full    = 全列（可能超预算，供调试）
 *        summary = 只给每组数量和代表名
 *        auto    = native 全列 + 其他简列，超预算自动降级
 * @returns 紧凑文本；无工具时返回 ''
 */
export function renderToolCatalog(tools, opts = {}) {
  if (!Array.isArray(tools) || tools.length === 0) return ''

  const maxChars = Number.isFinite(opts.maxChars) && opts.maxChars > 0 ? Math.floor(opts.maxChars) : 600
  const mode = opts.mode || 'auto'
  const openTag = '<tools source="memory3.catalog" note="会话开始给的全表；参数用 code_tools_describe 取">'
  const closeTag = '</tools>'
  const overhead = openTag.length + closeTag.length + 2   // 两个换行
  const budget = Math.max(80, maxChars - overhead)

  // ---- 分组 ----
  const groups = new Map()
  for (const t of tools) {
    const ns = String(t.namespace || 'native')
    if (!groups.has(ns)) groups.set(ns, { all: [], visible: [], hidden: [] })
    const g = groups.get(ns)
    g.all.push(t)
    ;(t.hidden ? g.hidden : g.visible).push(t)
  }

  // MCP 名字 `mcp__<ns>__<tool>` 里 ns 段是冗余的（分组名已经写了），剥掉省字符
  const shortName = (t) => {
    const n = String(t.name)
    const ns = String(t.namespace || 'native')
    const p = `mcp__${ns}__`
    const cut = n.startsWith(p) ? n.slice(p.length) : n.replace(/^mcp__[^_]+?__/, '')
    return cut || n
  }
  // 整组都被屏蔽 ⇒ 标记提到组名上，省掉每个名字后面的标记
  const groupMark = (g) => (g.hidden.length === g.all.length ? '*' : '')

  // native 优先，其余按数量降序（数量多的在前，信息量大）
  const order = Array.from(groups.keys()).sort((a, b) => {
    if (a === 'native') return -1
    if (b === 'native') return 1
    return groups.get(b).all.length - groups.get(a).all.length
  })

  // ---- 三级渲染 ----
  const renderLevel = (level) => {
    const lines = []
    for (const ns of order) {
      const g = groups.get(ns)
      if (g.all.length === 0) continue
      const mark = groupMark(g)
      if (level === 'summary') {
        lines.push(`${ns}(${g.all.length})${mark} …`)
        continue
      }
      if (ns === 'native' || level === 'full') {
        // 全列名字；只有「整组不全隐藏」时才逐个打标记
        const names = g.all.map((t) => (mark === '' && t.hidden ? shortName(t) + '⁻' : shortName(t)))
        lines.push(`${ns}(${g.all.length})${mark}: ${names.join(' ')}`)
      } else {
        // 非 native：给 2 个代表 + 省略号
        const reps = g.visible.length ? g.visible : g.hidden
        const pick = reps.slice(0, 2).map(shortName)
        const suffix = reps.length > 2 ? ' …' : ''
        lines.push(`${ns}(${g.all.length})${mark}: ${pick.join(' ')}${suffix}`)
      }
    }
    return lines
  }

  const assemble = (lines) => [openTag, ...lines, closeTag].join('\n')

  // ---- 选档 + 降级 ----
  if (mode === 'full') return assemble(renderLevel('full'))
  if (mode === 'summary') return assemble(renderLevel('summary'))

  // auto：先试 native 全列 + 其他简列
  let text = assemble(renderLevel('auto'))
  if (text.length <= maxChars) return text

  // 降级 1：非 native 组去掉代表名，只留数量
  const noReps = order.map((ns) => {
    const g = groups.get(ns)
    if (g.all.length === 0) return null
    const mark = groupMark(g)
    if (ns === 'native') {
      const names = g.all.map((t) => (mark === '' && t.hidden ? shortName(t) + '⁻' : shortName(t)))
      return `${ns}(${g.all.length})${mark}: ${names.join(' ')}`
    }
    return `${ns}(${g.all.length})${mark} …`
  }).filter(Boolean)
  text = assemble(noReps)
  if (text.length <= maxChars) return text

  // 降级 2：native 也截断（保留前 N 个，标 +N more），其余只留数量
  const nativeG = groups.get('native')
  const others = noReps.filter((l) => !l.startsWith('native('))
  if (!nativeG) return assemble(others)

  const head = [`native(${nativeG.all.length}): `]
  let acc = head[0]
  let shown = 0
  for (const t of nativeG.all) {
    const piece = (shown === 0 ? '' : ' ') + shortName(t)
    if (acc.length + piece.length > budget * 0.7) break
    acc += piece
    shown++
  }
  if (shown < nativeG.all.length) acc += ` …+${nativeG.all.length - shown}`
  const lines = [acc, ...others]
  text = assemble(lines)
  return text
}

/** 供调试/统计：分组概况 */
export function catalogStats(tools) {
  const byNs = new Map()
  let hidden = 0
  for (const t of tools || []) {
    const ns = String(t.namespace || 'native')
    byNs.set(ns, (byNs.get(ns) || 0) + 1)
    if (t.hidden) hidden++
  }
  return {
    total: (tools || []).length,
    hidden,
    namespaces: Array.from(byNs.entries()).sort((a, b) => b[1] - a[1]),
  }
}
