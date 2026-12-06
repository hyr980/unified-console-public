// 合并别名：老的（标题片段形式）+ A/B/C 三批（完整标题形式）→ 一份统一的别名表
// 输出格式：{ "完整标题": ["别名1","别名2",...] }
import { readFileSync, writeFileSync, existsSync } from 'node:fs'
import { open } from './lib/db.mjs'
import { PATHS } from './lib/paths.mjs'
const ALIAS_DIR = PATHS.aliases

const OLD_FILE = ''
const DIR = ALIAS_DIR
const BATCHES = ['batch-A.json', 'batch-B.json', 'batch-C.json']
const OUT = DIR + '\\合并.json'

/** 去掉 [常规]/[历史] 前缀与 .md 后缀（幂等，已去过的不会变） */
function normTitle(s) {
  return String(s).replace(/\.md$/i, '').replace(/^\[常规\]/, '').replace(/^\[历史\]/, '').trim()
}

function readJson(p) {
  if (!existsSync(p)) return null
  try { return JSON.parse(readFileSync(p, 'utf8').replace(/^\uFEFF/, '')) } catch { return null }
}

function main() {
  const db = open()
  const titles = db.prepare('SELECT title FROM items').all().map(r => r.title)
  const titleSet = new Set(titles)

  /** title → Set(别名) */
  const acc = new Map()
  const add = (title, aliases) => {
    if (!Array.isArray(aliases)) return
    if (!acc.has(title)) acc.set(title, new Set())
    for (const a of aliases) {
      const s = String(a).trim()
      if (s) acc.get(title).add(s)
    }
  }

  const report = { pool: titles.length, sources: [] }

  // ① 老别名：key 是「标题片段」，要对每条标题做包含匹配后展开
  const old = readJson(OLD_FILE)
  if (old) {
    let matchedTitles = 0
    for (const [k, vs] of Object.entries(old)) {
      if (k.startsWith('_')) continue
      for (const t of titles) {
        if (t.includes(k)) { add(t, vs); matchedTitles++ }
      }
    }
    report.sources.push({ 来源: '老别名（片段形式）', key数: Object.keys(old).filter(k => !k.startsWith('_')).length, 展开命中: matchedTitles })
  }

  // ② 三批新别名：key 是完整标题（有的带前缀，统一 norm）
  for (const b of BATCHES) {
    const j = readJson(DIR + '\\' + b)
    if (!j) { report.sources.push({ 来源: b, 状态: '不存在（跳过）' }); continue }
    let ok = 0, miss = 0
    const missed = []
    for (const [k, vs] of Object.entries(j)) {
      if (k.startsWith('_')) continue
      const t = normTitle(k)
      if (titleSet.has(t)) { add(t, vs); ok++ }
      else { miss++; if (missed.length < 3) missed.push(k.slice(0, 40)) }
    }
    report.sources.push({ 来源: b, key数: Object.keys(j).length, 命中: ok, 未命中: miss, 示例: missed })
  }

  // ③ 输出
  const out = {}
  let aliasTotal = 0
  for (const t of titles) {
    const set = acc.get(t)
    if (!set || !set.size) continue
    const arr = Array.from(set)
    out[t] = arr
    aliasTotal += arr.length
  }
  writeFileSync(OUT, JSON.stringify(out, null, 1), 'utf8')

  report.结果 = {
    有別名的条目: Object.keys(out).length,
    覆盖池子: (Object.keys(out).length / titles.length * 100).toFixed(1) + '%',
    别名总数: aliasTotal,
    平均每条: (aliasTotal / Math.max(1, Object.keys(out).length)).toFixed(2),
    输出: OUT,
  }
  console.log(JSON.stringify(report, null, 1))
}

main()
