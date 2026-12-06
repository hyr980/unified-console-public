// 导入 2.0 的池子到 3.0 的库（只读 2.0，不动它任何东西）
// 索引用文本严格照抄 2.0 语义.py 的 _index_text 口径，保证两边数字可比。
// ⚠️ 第一轮故意**不加别名**——先复刻原口径、跑出同样的基线，再谈加别名。
import { readdirSync, readFileSync, statSync, existsSync } from 'node:fs'
import { join, relative, extname, basename } from 'node:path'
import { open, upsertItem, putVector, ensureHeat, logEvent, stats } from './lib/db.mjs'
import { embed, init } from './lib/embed.mjs'
import { PATHS } from './lib/paths.mjs'
import { indexText, extractFields } from './lib/text.mjs'

// 一次性迁移源（2.0 池子），不在本包内 ⇒ 默认落到 <DSH_DATA_HOME>/记忆库2.0/数据，可用 MEM3_IMPORT_POOL 覆盖
const DSH_DATA_HOME = process.env.DSH_DATA_HOME
  || join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data')
const POOL = process.env.MEM3_IMPORT_POOL || join(DSH_DATA_HOME, '记忆库2.0', '数据')

/** 扫描池子（跳过 `_` 开头与 `.` 开头） */
function scanPool() {
  const out = []
  function walk(dir) {
    let ents
    try { ents = readdirSync(dir, { withFileTypes: true }) } catch { return }
    for (const e of ents) {
      if (e.name.startsWith('.') || e.name.startsWith('_')) continue
      const p = join(dir, e.name)
      if (e.isDirectory()) { walk(p); continue }
      if (extname(e.name).toLowerCase() !== '.md') continue
      let text = ''
      try { text = readFileSync(p, 'utf8') } catch { continue }
      const rel = relative(POOL, p)
      const parent = dir === POOL ? '(根)' : relative(POOL, dir)
      const raw = basename(p, '.md')
      const title = raw.replace('[常规]', '').replace('[历史]', '').trim()
      let mtime = ''
      try {
        const d = new Date(statSync(p).mtime)
        mtime = d.toISOString().slice(0, 10)
      } catch {}
      out.push({ rel, title, category: parent, tag: raw.startsWith('[历史]') ? '历史' : '常规', mtime, text })
    }
  }
  walk(POOL)
  return out
}

/** 读合并后的别名表（完整标题 → 别名数组）；旧格式（标题片段 → 别名）已由 merge-aliases 展开过 */
function loadAliases() {
  const candidates = [
    PATHS.aliases + '\\合并.json',        // 三批子代理合并后的主表
    PATHS.aliases + '\\别名.json',        // 旧的片段形式（回退）
  ]
  for (const p of candidates) {
    if (!existsSync(p)) continue
    try { return { map: JSON.parse(readFileSync(p, 'utf8')), file: p } } catch {}
  }
  return { map: {}, file: '(无)' }
}

function aliasesFor(title, aliasMap) {
  // 新表是完整标题精确匹配；老表是片段匹配（这里两种都兼容）
  if (Array.isArray(aliasMap[title])) return aliasMap[title]
  const out = []
  for (const [k, vs] of Object.entries(aliasMap)) {
    if (k.startsWith('_')) continue
    if (title.includes(k)) out.push(...vs)
  }
  return Array.from(new Set(out))
}

async function main() {
  const { map: aliasMap, file: aliasFile } = loadAliases()
  const items = scanPool().map(it => ({ ...it, aliases: aliasesFor(it.title, aliasMap) }))
  const withAlias = items.filter(it => it.aliases.length > 0).length
  console.log('别名表：' + aliasFile)
  console.log('扫到', items.length, '条，其中', withAlias, '条带现象别名')
  const db = open()
  await init()
  const BATCH = 32
  let done = 0
  const t0 = Date.now()
  for (let i = 0; i < items.length; i += BATCH) {
    const slice = items.slice(i, i + BATCH)
    const texts = slice.map(it => indexText(it.title, it.text, it.aliases))
    const vecs = await embed(texts)
    for (let k = 0; k < slice.length; k++) {
      const it = slice[k]
      const f = extractFields(it.text, it.title)
      const id = upsertItem(db, {
        rel: it.rel, title: it.title, category: it.category, tag: it.tag,
        mtime: it.mtime, aliases: it.aliases,
        summary: f.summary, body: f.body, keywords: f.keywords, source: '迁移:记忆库2.0',
      })
      putVector(db, id, vecs[k])
      ensureHeat(db, id)
      done++
    }
    if (done % 128 === 0) console.log('  进度', done + '/' + items.length)
  }
  const ms = Date.now() - t0
  logEvent(db, 'import', { count: done, ms })
  console.log('导入完成', done, '条，耗时', ms, 'ms（含编码）')
  console.log('库统计', JSON.stringify(stats(db)))
}

main().catch(e => { console.error('导入失败:', e.message); process.exit(1) })
