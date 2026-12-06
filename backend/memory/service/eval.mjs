// 评测：三种检索模式横向对比（纯向量 / 加BM25+RRF / 再加MMR）
// 题库在 2.0 那边冻结的 70 题
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { open } from './lib/db.mjs'
import { searchVector, searchHybrid } from './lib/recall.mjs'
import { init } from './lib/embed.mjs'

// 题库路径：环境变量优先，默认 <DSH_DATA_HOME>/记忆库2.0/模型/评测/题库.json
const DSH_DATA_HOME = process.env.DSH_DATA_HOME
  || join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data')
const BANK = process.env.MEM3_EVAL_BANK
  || join(DSH_DATA_HOME, '记忆库2.0', '模型', '评测', '题库.json')

function titleMatch(title, keys) {
  const t = String(title).toLowerCase()
  return keys.some(k => t.includes(String(k).toLowerCase()))
}

async function runMode(name, cases, fn) {
  const t0 = Date.now()
  let h1 = 0, h3 = 0, h5 = 0, rr = 0
  const ranks = []
  for (const c of cases) {
    const hits = await fn(c.q)
    const rank = hits.findIndex(h => titleMatch(h.title, c.keys)) + 1
    ranks.push(rank || 999)
    if (rank === 1) h1++
    if (rank && rank <= 3) h3++
    if (rank && rank <= 5) h5++
    if (rank) rr += 1 / rank
  }
  const n = cases.length
  const ok = ranks.filter(r => r < 999)
  const avg = ok.reduce((a, b) => a + b, 0) / Math.max(1, ok.length)
  const ms = Date.now() - t0
  return { name, h1, h3, h5, n, avg, mrr: rr / n, miss: ranks.filter(r => r >= 999).length, ms, ranks }
}

async function main() {
  const bank = JSON.parse(readFileSync(BANK, 'utf8'))
  const withVerify = process.argv.includes('--with-verify')
  // ⭐ --domains=memory ⇒ 召回层按域下推过滤；不传＝全域（旧口径）。
  //    为什么要开关：这样"改 indexText 口径"和"域隔离"两件事各自的提升能分开归因，
  //    不至于两个变量一起动、涨了也不知道是谁的功劳。
  const dmArg = (process.argv.find(a => a.startsWith('--domains=')) || '').slice('--domains='.length)
  const domains = dmArg && dmArg !== 'all' ? dmArg.split(',') : null
  const cases = [...bank.main, ...(withVerify ? bank.verify : [])]
  console.log('题库 ' + cases.length + ' 道' + (withVerify ? '（主线+复验）' : '（仅主线）') +
    '  域=' + (domains ? domains.join('/') : 'all'))

  const db = open()
  await init()

  const modes = [
    ['纯向量', q => searchVector(db, q, 50, { domains })],
    ['+BM25/RRF', q => searchHybrid(db, q, 50, { domains })],
    ['+MMR(0.7)', q => searchHybrid(db, q, 50, { useMMR: true, lambda: 0.7, domains })],
  ]

  const results = []
  for (const [name, fn] of modes) {
    const r = await runMode(name, cases, fn)
    results.push(r)
    console.log(
      '  ' + name.padEnd(12) +
      ' @1=' + String(r.h1).padStart(2) + '/' + r.n +
      '  @3=' + String(r.h3).padStart(2) + '/' + r.n +
      '  @5=' + String(r.h5).padStart(2) + '/' + r.n +
      '  平均=' + r.avg.toFixed(3) +
      '  MRR=' + r.mrr.toFixed(4) +
      '  miss=' + r.miss +
      '  ' + (r.ms / r.n).toFixed(1) + 'ms/题'
    )
  }

  console.log('\n--- 2.0 基线（bge-small 带指令前缀）---')
  console.log('  @1=29/50  @3=39/50  @5=43/50  平均=3.840  MRR=0.7053')

  // 找出最好的模式里仍然排不进前5的题
  const best = results.reduce((a, b) => (b.h1 > a.h1 ? b : a))
  const bad = cases.map((c, i) => ({ q: c.q, rank: best.ranks[i] })).filter(x => x.rank > 5)
  if (bad.length) {
    console.log('\n--- ' + best.name + ' 排不进前5的题（' + bad.length + '道）---')
    for (const b of bad.slice(0, 10)) console.log('  ' + String(b.rank).padStart(3) + '  ' + b.q)
  }
}

main().catch(e => { console.error('评测失败:', e.message, e.stack?.slice(0, 400)); process.exit(1) })
