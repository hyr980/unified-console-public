// 竞争档写入的**署名**（2026-11-19）＋ 收尾提醒写进池子的那条链路。
//
// ⚠️ 这一套压的是一件 4.0 的招牌事：竞争档的条目要**分得出谁写的**。
//    实测缺陷：`POST /pool` 那条路压根没取过身份头 ⇒ 写进去的条目
//    `author_id` / `author_name` 恒为 null，只有 `source` 里一串自由文本
//    （实测：池子 1199 条里 1198 条旧条目有 author_id，新写的这条没有）。
//    而三家共用一个池子、收尾提醒又都往这里写 —— 事后彻底分不出谁写的。
//
// ⚠️ 判据必须是**磁盘上的两格**，不是回执里那个 `author` 字段：
//    回执可以照着请求头回显一遍，而库里空着 —— 那才是最坏的情况（看起来对、其实没写）。
//
// ⚠️ 还压一条反过来的：**没有身份头就不许凭空造一个作者**。
//    否则任何人不带身份写一条，库上都会出现一个"有人署名的"条目。
//
// 跑法：node tools/test-pool-author.mjs（自己起隔离实例，不需要生产在跑）

import { mkdtempSync, mkdirSync, existsSync, readdirSync, copyFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { createServer } from 'node:net'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const SRC_ROOT = join(REPO, 'data', 'memory')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ── 隔离数据根：从生产复制一份（只读源）──
const root = mkdtempSync(join(tmpdir(), 'pool-author-'))
const mem = join(root, 'memory')
mkdirSync(mem, { recursive: true })
for (const f of ['mem.db', 'user.db']) {
  const src = join(SRC_ROOT, f)
  if (existsSync(src)) copyFileSync(src, join(mem, f))
}
const srcAgents = join(SRC_ROOT, 'agents')
if (existsSync(srcAgents)) {
  mkdirSync(join(mem, 'agents'), { recursive: true })
  for (const f of readdirSync(srcAgents)) {
    if (!/\.db$/.test(f)) continue
    copyFileSync(join(srcAgents, f), join(mem, 'agents', f))
  }
}

const PORT = await new Promise((r) => {
  const s = createServer()
  s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)) })
})

process.env.MEM3_DATA_DIR = mem
process.env.MEM3_DB = join(mem, 'mem.db')
process.env.MEM3_PORT = String(PORT)
process.env.MEM3_NO_PIDFILE = '1'
process.env.MEM3_CLOUDSYNC_H = '0'

await import(pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'index.mjs')).href)
const ready = await (async () => {
  for (let i = 0; i < 60; i += 1) {
    try {
      const r = await fetch(`http://127.0.0.1:${PORT}/health`, { signal: AbortSignal.timeout(1000) })
      if (r.ok) return true
    } catch { /* 还没起 */ }
    await new Promise((r) => setTimeout(r, 200))
  }
  return false
})()
if (!ready) { console.log('❌ 隔离实例起不来，这套没法跑'); process.exit(1) }

const BASE = `http://127.0.0.1:${PORT}`
/** 带身份头（真宿主就是这么发的：id ＋ base64 名字） */
const asAgent = (id, name) => ({
  'content-type': 'application/json',
  'x-mem3-agent': id,
  ...(name ? { 'x-mem3-agent-name-b64': Buffer.from(name, 'utf8').toString('base64') } : {}),
})
const plain = { 'content-type': 'application/json' }

async function post(path, headers, body) {
  const r = await fetch(BASE + path, {
    method: 'POST', headers, body: JSON.stringify(body ?? {}), signal: AbortSignal.timeout(20000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

/** 直接读库里的两格 —— 这是唯一作数的判据 */
function authorOf(id) {
  const db = new DatabaseSync(join(mem, 'mem.db'), { readOnly: true })
  try {
    const r = db.prepare('SELECT id, author_id, author_name, source, origin, event_kind FROM items WHERE id=?').get(id)
    return r || null
  } finally { db.close() }
}

const WS = 'd:/test-workspace'
const TAG = `署名验收-${Date.now().toString(36).slice(-6)}`
let seq = 0
const bodyOf = (k) => `【${TAG}·${k}】署名验收用的测试条目，验完即删。`

try {
  // ─────────── ① 带身份头写 ⇒ 两格都要落地 ───────────
  {
    const b = bodyOf('A')
    const r = await post('/pool', asAgent('fish', '维护 Agent'), { workspace: WS, kind: 'fact', body: b })
    rec('①-a 带身份头能写进竞争档', r.body?.ok === true, `id=${r.body?.id}`)
    const row = r.body?.id ? authorOf(r.body.id) : null
    rec('①-b 磁盘上 author_id 有值（★ 这条原来恒为 null）',
      row?.author_id === 'fish', `库里 author_id=${JSON.stringify(row?.author_id)}`)
    rec('①-c 磁盘上 author_name 是中文昵称（走 base64 头，不是 ASCII 打折）',
      row?.author_name === '维护 Agent', `库里 author_name=${JSON.stringify(row?.author_name)}`)
    rec('①-d 它确实是竞争档条目（origin=pool、event_kind 有值）',
      row?.origin === 'pool' && !!row?.event_kind, `origin=${row?.origin} kind=${row?.event_kind}`)
    if (r.body?.id) seq = r.body.id
  }

  // ─────────── ② 回执里的 author 与库里一致（防"回显对、落库空"）───────────
  {
    const b = bodyOf('B')
    const r = await post('/pool', asAgent('fish', '维护 Agent'), { workspace: WS, kind: 'work', body: b })
    const row = r.body?.id ? authorOf(r.body.id) : null
    rec('②-a 回执里的 author 与磁盘一致（不信回显，拿它跟库对）',
      !!row && r.body?.author === row.author_id, `回执=${r.body?.author} 库=${row?.author_id}`)
  }

  // ─────────── ③ 不同身份写 ⇒ 各自的名字，不许串 ───────────
  {
    const r1 = await post('/pool', asAgent('cat', '前端 Agent'), { workspace: WS, kind: 'fact', body: bodyOf('C1') })
    const r2 = await post('/pool', asAgent('fish', '维护 Agent'), { workspace: WS, kind: 'fact', body: bodyOf('C2') })
    const a = r1.body?.id ? authorOf(r1.body.id) : null
    const b = r2.body?.id ? authorOf(r2.body.id) : null
    rec('③-a 前端 Agent 写的那条署名是 cat／前端 Agent',
      a?.author_id === 'cat' && a?.author_name === '前端 Agent', `${a?.author_id}/${a?.author_name}`)
    rec('③-b 维护 Agent 写的那条署名是 fish／维护 Agent（不串号）',
      b?.author_id === 'fish' && b?.author_name === '维护 Agent', `${b?.author_id}/${b?.author_name}`)
  }

  // ─────────── ④ 没有身份头 ⇒ 不许凭空造作者 ───────────
  {
    const r = await post('/pool', plain, { workspace: WS, kind: 'fact', body: bodyOf('D') })
    rec('④-a 不带身份头也能写（这条路不该因缺身份就拒）', r.body?.ok === true, `id=${r.body?.id}`)
    const row = r.body?.id ? authorOf(r.body.id) : null
    rec('④-b 但库里两格必须是 null —— 不许猜一个作者出来（★）',
      row && row.author_id === null && row.author_name === null,
      `库里 ${JSON.stringify(row?.author_id)}/${JSON.stringify(row?.author_name)}`)
    rec('④-c 回执也不许编一个 author 出来', !r.body?.author, `回执 author=${JSON.stringify(r.body?.author)}`)
  }

  // ─────────── ⑤ body 里自报作者不算数（只能从请求头来）───────────
  {
    const r = await post('/pool', asAgent('fish', '维护 Agent'), {
      workspace: WS, kind: 'fact', body: bodyOf('E'),
      authorId: 'cat', authorName: '前端 Agent',          // 冒充
    })
    const row = r.body?.id ? authorOf(r.body.id) : null
    rec('⑤-a body 里塞 authorId=cat 不许冒充（仍记 fish）',
      row?.author_id === 'fish', `库里 author_id=${JSON.stringify(row?.author_id)}`)
    rec('⑤-b 名字也不许被 body 改掉',
      row?.author_name === '维护 Agent', `库里 author_name=${JSON.stringify(row?.author_name)}`)
  }

  // ─────────── ⑥ 检索回读：写进去的条目搜得到 ───────────
  {
    const r = await fetch(`${BASE}/pool?workspace=${encodeURIComponent(WS)}&limit=10`, {
      headers: asAgent('fish', '维护 Agent'), signal: AbortSignal.timeout(20000),
    })
    const j = await r.json().catch(() => null)
    const hit = (j?.items || []).find((x) => String(x.body || '').includes(TAG))
    rec('⑥-a 刚写的测试条目在竞争档里搜得到（不是写进黑洞）', !!hit, hit ? `id=${hit.id}` : `count=${j?.count}`)
  }

  // ─────────── ⑦ dryRun 不许落库 ───────────
  {
    const before = (() => {
      const db = new DatabaseSync(join(mem, 'mem.db'), { readOnly: true })
      try { return db.prepare('SELECT COUNT(*) n FROM items').get().n } finally { db.close() }
    })()
    const r = await post('/pool', asAgent('fish', '维护 Agent'), { workspace: WS, kind: 'fact', body: bodyOf('F'), dryRun: true })
    const after = (() => {
      const db = new DatabaseSync(join(mem, 'mem.db'), { readOnly: true })
      try { return db.prepare('SELECT COUNT(*) n FROM items').get().n } finally { db.close() }
    })()
    rec('⑦-a dryRun 预览不落库（条目数不变）', before === after && r.body?.dryRun === true, `${before} → ${after}`)
    rec('⑦-b 预览里也能看到将要写入的署名（不骗人）',
      r.body?.wouldInsert?.author_id === 'fish', JSON.stringify(r.body?.wouldInsert?.author_id))
  }
} finally {
  try { rmSync(root, { recursive: true, force: true }) } catch {}
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
