// memory_list 透传 domain 的验收（2026-11-22）
//
// 压的是这条真缺陷：`memory_list` 的 handler **不透传 domain**，而后端 `/list` 一直支持它。
//   后果 —— 「按类目列本工作区的交接」在 MCP 层根本走不通：
//   传 domain 进去被静默丢掉、恒查 memory 域，返回 `items: []` **且不报错**，
//   看起来像"这个工作区一条交接都没有"，实际是查错了库。
//
// 实测证据（改之前）：
//   ① 直接打后端 `/list?domain=handover&category=交接\my-project` ⇒ 立刻列出 8 条
//   ② 经 MCP `memory_call{memory_list}` 传同一个意图 ⇒ `items: []`，且 `domain` 回显是 memory
//   判据清楚，就是这一个参数没接上。
//
// 为什么这条比 `memory_search` 重要（同一轮实测）：
//   检索按标题词面打分。新交接的标题里常常**没有工作区名**
//   （例：`交接 2026-11-22 19:15 · B站私信自动交接（DSH侧）…`），
//   所以用工作区名去搜，这类新交接会被系统性地漏掉 ——
//   而"我上一场干了什么"恰恰是最该看的那条。
//
// 本套钉六件事（每条都能变红）：
//   A. 正例：domain=handover + 类目 ⇒ 列出交接条目，且 domain 回显正确
//   B. 反例①：不传 domain ⇒ 只能拿到 memory 域（**不许**悄悄查交接）
//   C. 反例②：memory 域下用同一个交接类目名 ⇒ 必须是空的（证明两个库真是分开的）
//   D. 正例排序：按 mtime 倒序，最新一条在最前
//   E. 反例③：不存在的类目 ⇒ 空，且不报 500
//   F. 前部没被这次改动撑大（memory_list 本来就不在常驻集）
//
// 跑法：node tools/test-memory-list-domain.mjs（自己起隔离实例，不需要生产在跑）
//
// ⚠️ 连哪套环境（2026-12-05，hajimi 经 dot 定）：「**默认只连隔离环境**，日用环境必须显式选择」。
//    原来这里写死生产 19395/8787/19391 + 仓库 data/ ⇒ 每跑一次都在读/碰真库。
//    ⚠️ 更要紧的是**判据本身**：原来挑"库里已有的第一个交接类目"当正例，
//       于是在隔离的空库上正例必然恒红 —— 那会逼人把测试改松。
//       ⇒ 现在隔离档**自己造两个域的数据**（交接域一条、记忆域一条同名类目），
//         判据仍落在"两个域真是分开的"这件事上，不依赖生产库里有什么。

import { spawn } from 'node:child_process'
import { resolve, dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { resolveTestTarget, assertTestTarget } from '../shared/test-ports.mjs'
import { ensureStack, makeInternalToken } from '../shared/test-stack.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const MCP = join(REPO, 'control', 'mcp.mjs')
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const TARGET = resolveTestTarget({ env: process.env, repoRoot: REPO })
assertTestTarget(TARGET)

// ⚠️ 用当前数据里**真有的**类目，不硬编一个假的 —— 假类目"返回空"是正常结果，
//    拿它当正例判据等于自证自话（空 == 空，改坏了也是空）。
//    也不硬编某个具体工作区名：那是使用者的数据，发行版里不该出现。
// ⭐ 2026-12-05 改：隔离档**自己造**那个类目（见下面 ensureFixtures），
//    做法仍是"从类目列表里挑一个真实存在交接类目"，只是那个类目由本套自己写进去。
let WS_CATEGORY = ''

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + String(detail).slice(0, 240) : ''}`)
}

// 隔离档自己把记忆库与办公室起起来（理由同 test-memory-call.mjs：端口换了得有人监听）
const TOKEN = makeInternalToken()
let stack = { ok: true, errors: [], stopAll: () => {} }
if (TARGET.mode === 'isolated') {
  stack = await ensureStack({
    services: ['memory', 'office'],
    ports: TARGET.ports,
    dataRoot: TARGET.dataRoot,
    repoRoot: REPO,
    internalToken: TOKEN,
    log: (s) => console.log(`（${s}）`),
  })
  for (const e of stack.errors) rec('前置：隔离后端起得来', false, e)
}

const m = spawn(process.execPath, [MCP], {
  cwd: REPO,
  stdio: ['pipe', 'pipe', 'pipe'],
  env: {
    ...process.env,
    CONSOLE_AGENT_ID: 'fish',
    // ⚠️ 端口与数据根**成对**从 TARGET 取（2026-12-05 改：原来四个端口 + 仓库 data/ 全写死生产）
    ...TARGET.spawnEnv,
    // 记忆库的数据根是 <数据根>/memory（不是 <数据根> 本身）。
    // ⚠️ 少了这一条，后端会退到包内的 backend/memory/service/data（空库），
    //    于是「交接域能列出条目」那几条正例恒红 —— 看着像代码坏了，实际是读错了库。
    MEM3_DATA_DIR: join(TARGET.dataRoot, 'memory'),
    ...(TARGET.mode === 'isolated' ? { CONSOLE_INTERNAL_TOKEN: TOKEN, OFFICE_INTERNAL_TOKEN: TOKEN } : {}),
  },
})
let buf = ''
const waiting = new Map()
m.stdout.on('data', (d) => {
  buf += d.toString()
  const ls = buf.split('\n')
  buf = ls.pop() || ''
  for (const l of ls) {
    if (!l.trim()) continue
    try {
      const j = JSON.parse(l)
      if (j.id && waiting.has(j.id)) { waiting.get(j.id)(j); waiting.delete(j.id) }
    } catch { /* 非 JSON 行 */ }
  }
})
let rpcErr = ''
m.stderr.on('data', (d) => { rpcErr += d.toString() })

let seq = 0
const rpc = (method, params) => new Promise((res) => {
  const id = ++seq
  waiting.set(id, res)
  m.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
  setTimeout(() => { if (waiting.has(id)) { waiting.delete(id); res(null) } }, 15000)
})
const call = (name, args = {}) => rpc('tools/call', { name, arguments: args })
const bodyOf = (r) => {
  try {
    const t = r?.result?.content?.[0]?.text
    return t ? JSON.parse(t) : null
  } catch { return null }
}
const isErr = (r) => Boolean(r?.error || r?.result?.isError)
// 一律走 memory_call：memory_list 不在常驻集，这正是它要走转发口的原因
const memList = (args) => call('memory_call', { tool: 'memory_list', args })

try {
  const init = await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 't', version: '0' } })
  if (!init) throw new Error(`MCP 没响应 initialize（stderr: ${rpcErr.slice(0, 300)}）`)
  m.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
  await sleep(400)

  // ── 前置：造本套自己的判据数据（2026-12-05 加）──
  //
  // ⚠️⚠️ 为什么必须自己造：这套验的是「domain 透传有没有被吃掉」，
  //    判据却是"能不能列出条目"。空库上 A-a 恒红、B-b/C-a 恒绿（空 == 空）——
  //    两个方向都不作数。原来靠"生产库里恰好有交接"凑，等于让测试依赖用户数据。
  //    ⇒ 交接域两条（同一工作区 ⇒ 同一个类目）、记忆域一条（用**另一套**类目名，
  //      免得把 C 组"两库分开"那条判据自己搞红）。
  const STAMP = Date.now().toString(36)
  const WS = `D:\\test-domain-${STAMP}`
  const flow = (mark) => `本轮 ${mark}：这次会话已做完一轮验收，下一步计划明天继续，待办未闭环。`
  const w1 = bodyOf(await call('memory_write', {
    text: flow(`H1-${STAMP}`), title: `交接一 ${STAMP}`, domain: 'handover', workspace: WS,
  }))
  const w2 = bodyOf(await call('memory_write', {
    text: flow(`H2-${STAMP}`), title: `交接二 ${STAMP}`, domain: 'handover', workspace: WS,
  }))
  const MEM_CAT = `测试域-${STAMP}`
  const wm = bodyOf(await call('memory_write', {
    text: `这条是 memory 域的判据数据（${STAMP}），用来证明"不传 domain 时列得出记忆、列不出交接"。`,
    title: `记忆一 ${STAMP}`, category: MEM_CAT, createCategory: true,
  }))
  rec('前置：两条交接 + 一条记忆都写进去了（判据不依赖库里原先有什么）',
    Number(w1?.id) > 0 && Number(w2?.id) > 0 && Number(wm?.id) > 0,
    `交接=${w1?.id}/${w2?.id}（类目 ${w1?.category}） 记忆=${wm?.id}（类目 ${w1?.category ? MEM_CAT : MEM_CAT}）`)
  rec('前置：两条交接落成同一个类目（跨工作区不混）',
    w1?.category === w2?.category && /^交接\\/.test(String(w1?.category || '')),
    `${w1?.category} vs ${w2?.category}`)

  // 挑一个**真实存在**的交接类目当正例输入（从刚写进去的那批里挑；挑不到就退到固定名，A 组会如实报红）
  {
    const rc = await memList({ domain: 'handover', categories: true })
    const bc = bodyOf(rc)
    const list = bc?.categories || []
    const names = list.map((c) => (typeof c === 'string' ? c : c?.category)).filter(Boolean)
    const cats = names.filter((c) => c.startsWith('交接'))
    // ⚠️ 优先用本套刚造的那个类目（它一定在列表里，这本身就是"类目列表读的是交接库"的旁证）
    WS_CATEGORY = (w1?.category && cats.includes(w1.category) ? w1.category : cats[0]) || '交接\\未分类'
    if (!cats.length) console.log(`⚠️ 库里没有交接类目，正例退到 ${WS_CATEGORY}（A 组可能报红，属数据缺失不是代码坏）`)
    else console.log(`（正例类目取自真实数据：${WS_CATEGORY}，共 ${cats.length} 个交接类目）`)
  }

  // ── A. 正例：交接域 + 类目 ──
  const rA = await memList({ domain: 'handover', category: WS_CATEGORY, limit: 8 })
  const bA = bodyOf(rA)
  const itemsA = bA?.items || []
  rec('⭐ A-a 交接域能列出条目（改之前这里恒为空）', itemsA.length > 0, `${itemsA.length} 条`)
  rec('⭐ A-a2 列出的就是刚写进去的那两条（证明列的是本套自己造的数据）',
    itemsA.some((i) => Number(i.id) === Number(w1?.id)) && itemsA.some((i) => Number(i.id) === Number(w2?.id)),
    `刚写=${w1?.id}/${w2?.id} 列出=[${itemsA.map((i) => i.id).join(',')}]`)
  rec('⭐ A-b domain 回显是 handover（证明参数真到了后端）', bA?.domain === 'handover', `回显=${JSON.stringify(bA?.domain)}`)
  // 反例里最容易发生的是"参数被吃掉但返回成功" —— items 有数据 + domain 回显对，两件一起才算数
  rec('A-c 返回的每条确实属于这个类目', itemsA.length > 0 && itemsA.every((i) => i.category === WS_CATEGORY),
    itemsA.map((i) => i.category).filter((c) => c !== WS_CATEGORY).slice(0, 3).join(' / ') || '全部相符')

  // ── B. 反例①：不传 domain ⇒ 必须只拿 memory 域 ──
  //    ⚠️ 拿"交接类目名"当输入：如果 domain 漏传被悄悄当成 all 或 handover，这里就会冒出交接条目。
  const rB = await memList({ category: WS_CATEGORY, limit: 8 })
  const bB = bodyOf(rB)
  const itemsB = bB?.items || []
  rec('⭐ B-a 不传 domain ⇒ 回显是 memory（默认不许变）', bB?.domain === 'memory', `回显=${JSON.stringify(bB?.domain)}`)
  rec('⭐ B-b 不传 domain ⇒ 一条交接都不许出现（不许悄悄查交接库）',
    itemsB.every((i) => i.category !== WS_CATEGORY), `${itemsB.length} 条，其中交接 ${itemsB.filter((i) => i.category === WS_CATEGORY).length} 条`)
  // ⚠️ 2026-12-05 加：只判"没有交接条目"在空库上是恒绿的（空数组的 every 恒真）。
  //    必须同时证明**这条调用本身是通的** —— 用记忆域那个自造类目去问，得列出东西。
  const bB2 = bodyOf(await memList({ category: MEM_CAT, limit: 8 }))
  rec('⭐ B-c 不传 domain 时确实在查记忆库（用记忆域自造类目问，列得出那条）',
    (bB2?.items || []).some((i) => Number(i.id) === Number(wm?.id)), `${(bB2?.items || []).length} 条`)

  // ── C. 反例②：两库真是分开的 ──
  //    memory 域下用同一个类目名必须是空的 —— 否则说明"域"没起作用，A 那条绿得也就没意义了
  const rC = await memList({ domain: 'memory', category: WS_CATEGORY, limit: 8 })
  const bC = bodyOf(rC)
  rec('⭐ C-a memory 域下同名交接类目必须是空的（两库分开的判据）',
    (bC?.items || []).length === 0, `${(bC?.items || []).length} 条`)
  // ⚠️ 同理：C-a 的空必须有对照物 —— memory 域对自己那个类目是列得出的（见 B-c），
  //    所以这里的空不是"接口坏了"，而是"这个域里确实没有它"。
  rec('C-b 同一个 memory 域换个类目就列得出来（证明 C-a 的空是"没有"，不是"列不出"）',
    (bB2?.items || []).length > 0, `${(bB2?.items || []).length} 条`)

  // ── D. 正例排序：mtime 倒序 ──
  const mtimes = itemsA.map((i) => String(i.mtime || ''))
  const sortedDesc = mtimes.every((v, i) => i === 0 || mtimes[i - 1] >= v)
  rec('D-a 结果按 mtime 倒序（最新一场排最前）', mtimes.length > 0 && sortedDesc, mtimes.slice(0, 3).join(' ≥ '))
  // ⚠️ 判据是"mtime 相同则 id 大的在前"（items.mjs 的 `ORDER BY mtime DESC, id DESC`）：
  //    mtime 是**只到天**的字符串日期，同一天写的几条靠 id 先后分先后。
  //    原来写成"首条 id ＝ 全类目最大 id"，在日期跨天时其实要求了别的东西，会假红。
  const maxMtime = mtimes.reduce((a, b) => (a > b ? a : b), '')
  const topTier = itemsA.filter((i) => String(i.mtime || '') === maxMtime)
  const topId = Math.max(...topTier.map((i) => Number(i.id)))
  rec('D-b 首条就是本类目最新那条（同日按 id 倒序）', itemsA.length > 0 && Number(itemsA[0].id) === topId,
    `首条 id=${itemsA[0]?.id}／同时段最大 id=${topId}／mtime=${itemsA[0]?.mtime}`)

  // ── E. 反例③：不存在的类目 ⇒ 空，且不是 500 ──
  const rE = await memList({ domain: 'handover', category: '交接\\__这个类目不存在__', limit: 5 })
  const bE = bodyOf(rE)
  rec('E-a 不存在的类目 ⇒ 空数组（不是报错、也不是把别的类目端出来）',
    !isErr(rE) && Array.isArray(bE?.items) && bE.items.length === 0,
    `isErr=${isErr(rE)} items=${bE?.items?.length}`)

  // ── F. 前部没被撑大 ──
  const tools = ((await rpc('tools/list', {}))?.result?.tools) || []
  const names = tools.map((t) => t.name)
  const chars = JSON.stringify(tools).length
  rec('F-a memory_list 仍不在常驻集（改动不占前部预算）', !names.includes('memory_list'), `前部 ${names.length} 个`)
  rec('F-b 前部仍在预算内（≤ 5000 字符）', chars <= 5000, `${chars} 字符`)
} catch (e) {
  rec('运行没崩', false, e?.message || e)
  if (rpcErr) console.log('stderr:', rpcErr.slice(0, 500))
} finally {
  m.kill()
  // 收掉自己起的隔离实例（live 档没起，stopAll 是空操作）
  try { stack.stopAll() } catch { /* ignore */ }
  const fail = out.filter((x) => !x.ok)
  console.log(`\n${out.length - fail.length}/${out.length} 通过`)
  if (fail.length) { console.log('失败：'); for (const f of fail) console.log('  - ' + f.name); process.exitCode = 1 }
}
