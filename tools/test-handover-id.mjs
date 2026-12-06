// 两个库的 **id 不撞号** 与 `/get` 按域取（2026-11-18 实撞）。
//
// ⚠️ 压的是两个真事故，都是"看起来有保护、其实没有"：
//   ① `ensureHandoverIdFloor` 在**全新的空库**上不设下限 ——
//      SQLite 只在第一次 INSERT 之后才写 `sqlite_sequence`，
//      而原实现"有那一行才抬" ⇒ 空库直接 return 0 ⇒ **第一条交接拿到 id=1**，
//      跟 mem.db 的 id=1 撞上。
//   ② `/get` **完全不看 `domain`** —— "先主后交接"在撞号时就串：
//      `GET /get?id=1&domain=handover` 拿回来的是**主库**那条。
//      两个域各自的 `/list`、写入都正常 ⇒ 只有"按 id 取"会错，而且不报错。
//
// ⚠️ 判据必须是**两个域各自取到不同的东西**：
//    只验"能取到一条"不够 —— 撞号时它也能取到一条，只是取错了。
//
// 跑法：node tools/test-handover-id.mjs

import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { createServer } from 'node:net'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// 全新空数据根：不复制任何库 —— 要的就是"第一次启动、两个库都是空的"那个现场
const root = mkdtempSync(join(tmpdir(), 'handover-id-'))
const PORT = await new Promise((r) => {
  const s = createServer()
  s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)) })
})
process.env.MEM3_DATA_DIR = root
process.env.MEM3_DB = join(root, 'mem.db')
process.env.MEM3_PORT = String(PORT)
process.env.MEM3_NO_PIDFILE = '1'
process.env.MEM3_CLOUDSYNC_H = '0'

await import(pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'index.mjs')).href)
const up = await (async () => {
  for (let i = 0; i < 60; i += 1) {
    try {
      const r = await fetch(`http://127.0.0.1:${PORT}/health`, { signal: AbortSignal.timeout(1000) })
      if (r.ok) return true
    } catch { /* 还没起 */ }
    await new Promise((r) => setTimeout(r, 200))
  }
  return false
})()
if (!up) { console.log('❌ 隔离实例起不来'); process.exit(1) }

const BASE = `http://127.0.0.1:${PORT}`
const H = { 'content-type': 'application/json', 'x-mem3-agent': 'fish' }
async function post(p, body) {
  const r = await fetch(BASE + p, { method: 'POST', headers: H, body: JSON.stringify(body), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}
async function get(p) {
  const r = await fetch(BASE + p, { headers: H, signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}

const STAMP = Date.now().toString(36)
try {
  // ── 前置：两个域各写一条，各带独特标记 ──
  const memMark = `记忆标记-${STAMP}`
  const hvMark = `交接标记-${STAMP}`
  // ⚠️ 空库没有类目 ⇒ 不带 createCategory 会回 500「类目不存在」。
  //    这不是本套要压的东西，但它是**新库第一次写入**的必经一步，必须带上。
  const m = await post('/remember', {
    text: `${memMark}：这条在主库`, title: `${memMark}`, category: '测试', createCategory: true,
  })
  rec('（前置）主库写进一条', m.body?.ok === true, `id=${m.body?.id} ${m.body?.ok ? '' : m.body?.error || ''}`)

  // ⚠️ 交接必须走它能落库的那条路（domain 决定落哪个库，见 write.mjs）
  const h = await post('/remember', {
    text: `${hvMark}：这条在交接库`, title: `${hvMark}`, category: '交接',
    domain: 'handover', createCategory: true,
  })
  rec('（前置）交接库写进一条', h.body?.ok === true,
    `id=${h.body?.id} 落在 ${h.body?.table || '(未报)'} ${h.body?.ok ? '' : h.body?.error || ''}`)

  // ── ① 交接库的 id 不许是 1 ──
  const hid = Number(h.body?.id)
  rec('⭐⭐ 交接库第一条的 id ≥ 100 万（下限真设上了）', Number.isFinite(hid) && hid >= 1000000,
    `实际 id=${hid}`)
  rec('⭐ 两个 id 不相等（撞号是这条 bug 的根源）', hid !== Number(m.body?.id),
    `主库=${m.body?.id} 交接=${hid}`)

  // ── ② /get 按 domain 取，两个域取到不同东西 ──
  const gMem = await get(`/get?id=${m.body?.id}&domain=memory`)
  const gHv = await get(`/get?id=${hid}&domain=handover`)
  rec('⭐ /get?domain=memory 取到主库那条', String(gMem.body?.title || '').includes(memMark),
    `db=${gMem.body?.db}`)
  rec('⭐ /get?domain=handover 取到交接那条', String(gHv.body?.title || '').includes(hvMark),
    `db=${gHv.body?.db}`)
  rec('⭐ 两条各自报出的来源库不同', gMem.body?.db !== gHv.body?.db, `${gMem.body?.db} vs ${gHv.body?.db}`)

  // ── ③ 关键回归：拿主库的 id 去问交接域，**不许**把主库那条交出来 ──
  //
  // ⚠️ 这一条才是原 bug 的直接判据。修之前：`/get?id=<主库id>&domain=handover`
  //    会返回主库那条（先查主库命中就返回），看着完全正常。
  const cross = await get(`/get?id=${m.body?.id}&domain=handover`)
  rec('⭐⭐ 拿主库的 id 问交接域 ⇒ 取不到（不是把主库那条交出来）',
    cross.status === 404 || !String(cross.body?.title || '').includes(memMark),
    `HTTP ${cross.status} title=${String(cross.body?.title || '(无)').slice(0, 30)}`)

  // ── ④ 不传 domain 时仍能按 id 找到（老调用方不能坏）──
  const noDomain = await get(`/get?id=${hid}`)
  rec('不传 domain 仍能按 id 找到交接那条（老调用方不坏）',
    String(noDomain.body?.title || '').includes(hvMark), `db=${noDomain.body?.db}`)
} finally {
  try { rmSync(root, { recursive: true, force: true }) } catch {}
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
