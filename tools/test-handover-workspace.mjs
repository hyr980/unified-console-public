// 交接「按工作区分开 + 各自看各自的」—— 2026-11-19 用户定的两条规矩。
//
// 用户原话：
//   ① 「交接要分开别所有人的放一起，各自看各自的交接」
//   ② 「而且交接要按照工作区分开」
//
// ⚠️ 压的是三种"看起来正常、其实分错了"的错法：
//   A. **裸「交接」类目**：一个工作区都没说 ⇒ 导出全落「未分类」那一节。
//      实测当时交接库 8 条里有 6 条是这样。根因是兜底类目写死成 `交接\<workspace>`，
//      而那个字面量里 `\D` 不是合法转义 ⇒ 实际是 `交接DSH-data`（反斜杠都没了），
//      类目不存在 ⇒ 被别的兜底接走，最后落成裸「交接」。
//   B. **交接不分人**：检索「某工作区 进度」前 8 条里 5 条是别人的。
//      几家的交接措辞高度相似（都带 HEAD、验收数、文件名），分数咬得很紧 ⇒
//      按标题挑根本挑不准，必须后端按作者筛。
//   C. **工作区跟错**：新写的交接"最近邻"是别的项目的交接，类目就跟过去了。

import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { createServer } from 'node:net'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

// 全新空数据根：要的就是"第一次启动、两个库都是空的"那个现场
const root = mkdtempSync(join(tmpdir(), 'handover-ws-'))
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
  for (let i = 0; i < 80; i += 1) {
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
/** 造身份头（名字走 base64，中文直接塞头会让请求发不出去） */
const H = (id, name) => ({
  'content-type': 'application/json',
  'x-mem3-agent': id,
  ...(name ? { 'x-mem3-agent-name-b64': Buffer.from(name, 'utf8').toString('base64') } : {}),
})

async function post(p, body, id = 'fish', name = '维护 Agent') {
  const r = await fetch(BASE + p, { method: 'POST', headers: H(id, name), body: JSON.stringify(body), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}
async function get(p, id = 'fish', name = '维护 Agent') {
  const r = await fetch(BASE + p, { headers: H(id, name), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}

const STAMP = Date.now().toString(36)
/** 交接正文必须够长、且带流水词才判成 handover（classifyDomain 的规矩） */
const flowText = (mark, extra = '') =>
  `本轮 ${mark}：这次会话已做完一轮验收，下一步计划明天继续，待办未闭环。${extra}`

try {
  // ══════════════════════════════════════════════════════════
  // ① 类目按工作区：`交接\<工作区末级目录名>`
  // ══════════════════════════════════════════════════════════
  const mkA = `A-${STAMP}`
  const rA = await post('/remember', {
    text: flowText(mkA), title: `${mkA} 工作区甲的交接`,
    domain: 'handover', workspace: 'D:\\test-ws',
  })
  rec('①-a 带 workspace 写交接成功', rA.body?.ok === true, `id=${rA.body?.id} ${rA.body?.error || ''}`)
  rec('⭐⭐ ①-b 类目是 `交接\\test-ws`（按工作区，不是裸「交接」）',
    rA.body?.category === '交接\\test-ws', `实际=${JSON.stringify(rA.body?.category)}`)
  rec('①-c 类目不存在时自动建出来（否则这条根本写不进去）',
    rA.body?.createdCategory === '交接\\test-ws', `createdCategory=${JSON.stringify(rA.body?.createdCategory)}`)

  const mkB = `B-${STAMP}`
  const rB = await post('/remember', {
    text: flowText(mkB), title: `${mkB} 工作区乙的交接`,
    domain: 'handover', workspace: 'D:\\test-mem',
  })
  rec('①-d 另一个工作区 ⇒ 另一个类目（不同项目不混）',
    rB.body?.category === '交接\\test-mem', `实际=${JSON.stringify(rB.body?.category)}`)
  rec('①-e 两个工作区落成两个不同类目',
    rA.body?.category !== rB.body?.category, `${rA.body?.category} vs ${rB.body?.category}`)

  // ⚠️ 这一条是原 bug 的直接判据：裸「交接」= 没标工作区。
  rec('⭐⭐ ①-f 没有任何一条落成裸「交接」',
    rA.body?.category !== '交接' && rB.body?.category !== '交接',
    `甲=${rA.body?.category} 乙=${rB.body?.category}`)

  // 不带 workspace ⇒ 明确的「未分类」，不是裸「交接」也不是别的项目的类目
  const mkC = `C-${STAMP}`
  const rC = await post('/remember', {
    text: flowText(mkC), title: `${mkC} 没给工作区的交接`, domain: 'handover',
  })
  rec('①-g 不给 workspace ⇒ 落 `交接\\未分类`（明说没分类，不冒充别的项目）',
    rC.body?.category === '交接\\未分类', `实际=${JSON.stringify(rC.body?.category)}`)

  // ⚠️ 跨工作区不许跟类目：先写甲，再写一条跟甲内容极像但属于乙的
  const mkD = `D-${STAMP}`
  const rD = await post('/remember', {
    text: flowText(`${mkA} 追加一段几乎一样的话，保证向量很像`), title: `${mkD} 乙项目但内容像甲`,
    domain: 'handover', workspace: 'D:\\test-ws\\sub',
  })
  rec('⭐⭐ ①-h 内容像别的工作区 ⇒ 也不跟过去（按本条工作区定类目）',
    rD.body?.category === '交接\\sub', `实际=${JSON.stringify(rD.body?.category)} vs 甲的 交接\\test-ws`)

  // ⚠️ 兜底那条路（向量谁都不像）也要走工作区
  const mkE = `E-${STAMP}`
  const rE = await post('/remember', {
    text: `本轮 ${mkE}：完全无关的内容，故意让最近邻分数很低，逼它走兜底。今天这事做完了，下一步没有。`,
    title: `${mkE} 兜底路径`, domain: 'handover', workspace: 'D:\\test-fallback',
  })
  rec('⭐⭐ ①-i 兜底路径也按工作区（原来写死兜底类目、且 `\\D` 是坏转义）',
    rE.body?.category === '交接\\test-fallback', `实际=${JSON.stringify(rE.body?.category)}`)

  // ══════════════════════════════════════════════════════════
  // ② 各自看各自的：mine=1 只回自己的交接
  // ══════════════════════════════════════════════════════════
  // 造一条别人（codex）的交接，故意用几乎一样的措辞
  const mkX = `X-${STAMP}`
  const rX = await post('/remember', {
    text: flowText(`${mkX} 本轮在某工作区验交接隔离`), title: `${mkX} Codex 的交接`,
    domain: 'handover', workspace: 'D:\\test-ws',
  }, 'codex', 'Codex')
  rec('②-a 前置：codex 也能写交接（同库不同人）',
    rX.body?.ok === true && rX.body?.category === '交接\\test-ws', `id=${rX.body?.id}`)

  const q = 'testws 交接 验收 兜底'
  const sMine = await get(`/recall?q=${encodeURIComponent(q)}&domain=handover&topK=20&mine=1`)
  const mineIds = (sMine.body?.items || []).map(i => i.id)
  const sAll = await get(`/recall?q=${encodeURIComponent(q)}&domain=handover&topK=20&mine=0`)
  const allIds = (sAll.body?.items || []).map(i => i.id)

  rec('②-b 前置：全量里确实能搜到 codex 那条（不然下面那条是假绿）',
    allIds.includes(rX.body?.id), `all 共 ${allIds.length} 条，含 codex=${allIds.includes(rX.body?.id)}`)
  rec('⭐⭐ ②-c mine=1 ⇒ 不含 codex 那条', !mineIds.includes(rX.body?.id),
    `mine=[${mineIds.join(',')}]`)
  rec('⭐⭐ ②-d mine=1 ⇒ 我自己的那条还在（不是把谁都筛掉）',
    mineIds.includes(rA.body?.id), `含甲=${mineIds.includes(rA.body?.id)}`)
  rec('②-e 署名正确带出来（id 是判据）',
    (sAll.body?.items || []).find(i => i.id === rX.body?.id)?.author === 'codex',
    `author=${(sAll.body?.items || []).find(i => i.id === rX.body?.id)?.author}`)
  rec('②-f 每条都带 author 字段（不是有的一条有一条没有）',
    (sAll.body?.items || []).every(i => 'author' in i), `共 ${(sAll.body?.items || []).length} 条`)

  // mine 默认不筛（后端默认老行为，MCP 那层才默认开）—— 这条防"改了默认值把导出改瘸"
  const sDefault = await get(`/recall?q=${encodeURIComponent(q)}&domain=handover&topK=20`)
  const defIds = (sDefault.body?.items || []).map(i => i.id)
  rec('②-g 不传 mine ⇒ 后端照旧看全部（CLI/导出靠这个，不许默认筛）',
    defIds.includes(rX.body?.id), `默认共 ${defIds.length} 条，含 codex=${defIds.includes(rX.body?.id)}`)

  // ⚠️ domain=memory 时 mine 不许生效：那是共享知识，按作者切就谁都看不见别人的经验
  const memMark = `M-${STAMP}`
  const rM = await post('/remember', {
    text: `${memMark} 这是一条记忆知识，按设计应该被所有人看见。`, title: `${memMark} 知识`,
    category: '测试', createCategory: true,
  }, 'codex', 'Codex')
  const sMemMine = await get(`/recall?q=${encodeURIComponent(memMark)}&domain=memory&topK=10&mine=1`)
  rec('⭐⭐ ②-h domain=memory 时 mine 不生效（知识共享，不许按作者切）',
    (sMemMine.body?.items || []).some(i => i.id === rM.body?.id),
    `memory 里含 codex 那条=${(sMemMine.body?.items || []).some(i => i.id === rM.body?.id)}`)

  // ══════════════════════════════════════════════════════════
  // ③ 列表与索引也按工作区分（导出/索引用的是同一份类目）
  // ══════════════════════════════════════════════════════════
  const cats = await get('/list?categories=1&domain=handover')
  const catNames = (cats.body?.categories || []).map(c => c.category)
  rec('③-a 类目列表里能看到两个工作区',
    catNames.includes('交接\\test-ws') && catNames.includes('交接\\test-mem'),
    `类目=[${catNames.join(', ')}]`)
  rec('⭐⭐ ③-b 类目列表里**没有**裸「交接」', !catNames.includes('交接'), `类目=[${catNames.join(', ')}]`)

  const cat = await get(`/list?category=${encodeURIComponent('交接\\test-ws')}&domain=handover`)
  rec('③-c 按类目列出来只有这个工作区的（甲＋codex 都在，乙不在）',
    (cat.body?.items || []).some(i => i.id === rA.body?.id)
    && !(cat.body?.items || []).some(i => i.id === rB.body?.id),
    `共 ${(cat.body?.items || []).length} 条`)
} finally {
  try { rmSync(root, { recursive: true, force: true }) } catch { /* ignore */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
