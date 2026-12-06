// 永久层的版本留档与恢复（2026-11-18，架构 §5「可恢复的内容按永久层的三版规则保留」）。
//
// ⚠️ 这一套压的是**能不能真的恢复回来**，不是"接口回了 200"：
//    ① 改一条 ⇒ 旧正文进历史表、版本号 +1；**磁盘上旧正文真的还在**（这是恢复的前提）
//    ② 只留当前版 + 前两版：连改四次之后，最老那份**确实被删了**（不是无限长）
//    ③ 恢复不是时光倒流：版本号继续往前 +1，而且**当前这一版也会进历史**
//       （否则"恢复错了"就再也回不去）
//    ④ 恢复要能选错：给一个没有留档的版本号 ⇒ 明确拒，不动库
//    ⑤ 改别人的那条不行（越权那条在 smoke-bucket-auth 里压，这里只压"自己这条改得动"）
//
// 跑法：node tools/smoke-bucket-versions.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const ADMIN = { 'content-type': 'application/json', 'x-console-internal': TOKEN }

const tag = Date.now().toString(36)
const A = `ver-${tag}`
const H = { 'content-type': 'application/json', 'x-mem3-agent': A }

async function call(url, { method = 'GET', headers = H, body } = {}) {
  const r = await fetch(url, {
    method, headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(20000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}
const B = (p) => `${MEMORY}/bucket/agent${p}`

let id = null
try {
  // ── 前置：建一条 ──
  {
    const r = await call(B('/save'), { method: 'POST', body: { topic: '红线', content: '第1版-原始' } })
    id = r.body?.id
    rec('前置：建了一条', r.status === 200 && !!id, `id=${id}`)
    rec('新建就是第 1 版', Number(r.body?.version) === 1, `version=${JSON.stringify(r.body?.version)}`)
  }

  // ── ① 改：旧正文进历史，版本 +1 ──
  {
    const r = await call(B('/edit'), { method: 'POST', body: { id, content: '第2版-改过' } })
    rec('改一条 ⇒ 版本 +1', r.status === 200 && r.body?.version === 2 && r.body?.previous === 1,
      `version=${r.body?.version} previous=${r.body?.previous}`)

    const v = await call(B(`/versions?id=${id}`))
    rec('⭐ 旧正文真进了历史（不是只记了个"改过"）',
      (v.body?.history || []).some((h) => h.version === 1 && h.content === '第1版-原始'),
      `历史 ${(v.body?.history || []).map((h) => `v${h.version}:${h.content}`).join(' / ')}`)
    rec('当前版是新内容', v.body?.current?.content === '第2版-改过', v.body?.current?.content)
  }

  // ── ② 只留当前版 + 前两版 ──
  {
    // 再改三次（累计到第 5 版）
    for (const [i, txt] of [[3, '第3版'], [4, '第4版'], [5, '第5版']]) {
      await call(B('/edit'), { method: 'POST', body: { id, content: `${txt}-内容` } })
    }
    const v = await call(B(`/versions?id=${id}`))
    const vs = (v.body?.history || []).map((h) => h.version)
    rec('连改之后当前是第 5 版', v.body?.current?.version === 5, `version=${v.body?.current?.version}`)
    rec('⭐ 历史只留两版（当前版 + 前两版）', vs.length === 2, `历史留了 ${vs.length} 版：${vs.join(',')}`)
    rec('留的是最靠后的两版（4、3）', vs[0] === 4 && vs[1] === 3, vs.join(','))
    rec('最老的第 1 版确实被删掉了（不是无限长）', !vs.includes(1), vs.join(','))
  }

  // ── ③ 恢复不是时光倒流 ──
  {
    const r = await call(B('/restore'), { method: 'POST', body: { id, version: 3 } })
    rec('恢复到第 3 版 ⇒ 成功', r.status === 200 && r.body?.restoredFrom === 3,
      `restoredFrom=${r.body?.restoredFrom}`)
    rec('⭐ 版本号继续 +1（不往回减）', r.body?.version === 6, `现在 version=${r.body?.version}`)

    const v = await call(B(`/versions?id=${id}`))
    rec('恢复后当前正文是第 3 版那份', v.body?.current?.content === '第3版-内容', v.body?.current?.content)
    rec('⭐ "恢复前那一版"也进了历史（恢复错了还能再回来）',
      (v.body?.history || []).some((h) => h.version === 5),
      `历史 ${(v.body?.history || []).map((h) => h.version).join(',')}`)
  }

  // ── ④ 恢复要能选错 ──
  {
    const before = await call(B(`/versions?id=${id}`))
    const bad = await call(B('/restore'), { method: 'POST', body: { id, version: 999 } })
    rec('恢复一个没有留档的版本 ⇒ 404 明确拒',
      bad.status === 404 && bad.body?.code === 'no-such-version',
      `HTTP ${bad.status} code=${bad.body?.code}`)

    const same = await call(B('/restore'), { method: 'POST', body: { id, version: before.body?.current?.version } })
    rec('恢复到"当前就是这一版" ⇒ 也明确拒（不是静默成功）',
      same.status === 400 && same.body?.code === 'already-current',
      `HTTP ${same.status} code=${same.body?.code}`)

    const after = await call(B(`/versions?id=${id}`))
    rec('被拒那两次没有动库', after.body?.current?.version === before.body?.current?.version,
      `${before.body?.current?.version} → ${after.body?.current?.version}`)
  }

  // ── ⑤ 改一条不存在的 ⇒ 404，不是 500 ──
  {
    const r = await call(B('/edit'), { method: 'POST', body: { id: 999999, content: 'x' } })
    rec('改一条不存在的 ⇒ 404（不是 500）', r.status === 404 && r.body?.code === 'no-memo',
      `HTTP ${r.status} code=${r.body?.code}`)
  }

  // ── ⑥ 身份：不动别人的（这里只验"自己这条改得动"，越权那条另有专套）──
  {
    const other = `ver-other-${tag}`
    const r = await call(B('/versions?id=' + id), { headers: { 'content-type': 'application/json', 'x-mem3-agent': other } })
    // 换成别人的身份读同一条：库是别人的（那个库还没建），所以是 404 而不是"读到我的"
    rec('换个人读同一条 ⇒ 读不到（各读各的库）', r.status === 404, `HTTP ${r.status}`)
  }

  // ── 收尾说明 ──
  rec('（说明）测试库留在开发数据根里，后端持连接时删不掉', true, A)
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
