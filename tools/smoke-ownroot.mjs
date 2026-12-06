// 认领判据：光比 service 不够，还要认"这套实例的数据根"。
//
// ⚠️ 这一套是 2026-11-17 真实宿主联调**开工前**发现的真缺口：
//    3.0 运行版（`<MEM3_HOME>`）和 4.0 后端是**同一份后端代码**，
//    `/health` 里都自报 `service: "memory3"` ⇒ 托管光比 service 就判 `ready`，
//    把 3.0 的真库**当成自己的记忆库认领**（生产配置一启动就落在真库上跑）。
//    这比"打错靶子"更隐蔽：靶子长得一模一样，只有数据根能分出是哪一套。
//
// 这一套压四件事：
//   ① 3.0 那种"同 service、不同数据根" ⇒ foreign（不许认领）
//   ② 自己这套 ⇒ ready（别把正常路径也挡了）
//   ③ 前缀不越界：`<a>/b` 不该算在 `<a>/bc` 下面
//   ④ /health 没报数据根 ⇒ foreign（分不出就不认领，宁可让它报错）
//
// 跑法：node tools/smoke-ownroot.mjs（不需要开发实例 —— 自己起假 /health）

import { createServer } from 'node:http'
import { once } from 'node:events'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const { identify } = await import(pathToFileURL(join(REPO, 'supervisor', 'probe.mjs')).href)

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

/** 起一个假的 /health：回指定的 service 与数据根 */
async function fakeHealth(body) {
  const srv = createServer((req, res) => {
    if (req.url !== '/health') { res.writeHead(404); return res.end('{}') }
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify(body))
  })
  srv.listen(0, '127.0.0.1')
  await once(srv, 'listening')
  return { srv, port: srv.address().port }
}

const OUR = join(REPO, 'data')
let a, b, c, d, e

try {
  // ── ① 3.0 的形态：同 service、不同数据根 ──
  a = await fakeHealth({ ok: true, service: 'memory3', root: 'D:\\other-memory', db: 'D:\\other-memory\\data\\mem.db' })
  {
    const r = await identify(a.port, 'memory3', 800, { expectedRoot: OUR })
    rec('3.0 那种（同 service、不同数据根）⇒ foreign', r.state === 'foreign', `${r.state}｜${r.detail}`)
    // ⚠️ 反向对照：**不带** expectedRoot 时它会判 ready —— 证明这条判据真的在起作用，
    //    不是"两边都恰好过/不过"。这正是旧代码的漏洞。
    const old = await identify(a.port, 'memory3', 800)
    rec('（对照）不带数据根判据时它会被误认领', old.state === 'ready', `${old.state}｜${old.detail}`)
  }

  // ── ② 自己这套 ──
  b = await fakeHealth({ ok: true, service: 'memory3', dataRoot: join(OUR, 'memory') })
  {
    const r = await identify(b.port, 'memory3', 800, { expectedRoot: OUR })
    rec('自己这套（数据根在 OUR 之下）⇒ ready', r.state === 'ready', `${r.state}｜${r.detail}`)
  }

  // ── ③ 前缀不越界 ──
  c = await fakeHealth({ ok: true, service: 'memory3', dataRoot: 'D:\\test-root\\database\\memory' })
  {
    const r = await identify(c.port, 'memory3', 800, { expectedRoot: OUR })
    rec('前缀相近但不同目录（data vs database）⇒ foreign', r.state === 'foreign', `${r.state}｜${r.detail}`)
  }

  // ── ④ 没报数据根 ──
  d = await fakeHealth({ ok: true, service: 'memory3' })
  {
    const r = await identify(d.port, 'memory3', 800, { expectedRoot: OUR })
    rec('没报数据根 ⇒ foreign（分不出就不认领）', r.state === 'foreign', `${r.state}｜${r.detail}`)
  }

  // ── ⑤ service 本身不对，仍然 foreign（别把旧判据弄丢）──
  e = await fakeHealth({ ok: true, service: 'office-bridge', dataRoot: 'D:\\test-root\\data\\memory' })
  {
    const r = await identify(e.port, 'memory3', 800, { expectedRoot: OUR })
    rec('service 不对 ⇒ 仍 foreign', r.state === 'foreign', `${r.state}｜${r.detail}`)
  }
} catch (err) {
  rec('执行中断', false, String((err && err.message) || err))
} finally {
  for (const s of [a, b, c, d, e]) { try { s.srv.close() } catch { /* 已关 */ } }
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
