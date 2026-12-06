// memory_call 的验收（2026-11-22）
//
// 压的是这条真缺陷：`console_catalog` 列的「按名字直接调」在 DSH 里**调不动** ——
//   宿主（dsh-tools）在 tools/call 到 MCP 之前就按自己的工具表挡掉，
//   回 `unknown tool "mcp__unified-console-v4__pool_search"`。
//   实测：新会话照 README 第 2 步查竞争档，pool_search / memory_list 全报 unknown tool。
//
// `office_call` / `bili_call` 能通，是因为工具名当**参数**传，不靠工具表。
// 所以加 `memory_call`，同一个模式。
//
// 本套钉五件事：
//   A. 可以直接调通（裸跑 pool_search 在这层是通的 —— 挡住它的是宿主，不是 MCP）
//   B. `memory_call` 转发 pool_search / memory_list 能拿到真数据
//   C. 不放行的名字被拒（不能变成"绕过工具表随便调"）
//   D. 常驻的那几个（memory_search / memory_get / memory_write）仍直接调
//   E. 前部仍固定（加了 memory_call 之后，调目录前后一字不差）
//
// 跑法：node tools/test-memory-call.mjs（自己起隔离实例，不需要生产在跑）
//
// ⚠️ 连哪套环境（2026-12-05，hajimi 经 dot 定）：「**默认只连隔离环境**，日用环境必须显式选择」。
//    原来这里写死生产 19395/8787/19391 + 仓库 data/ ⇒ 跑一次测试就往真库写一次。
//    ⚠️ 而且这一套要验的是「memory_call 这个转发口通不通」，**跟库里有什么数据无关** ——
//       所以隔离档必须自己造数据（见下面造交接那条），不许依赖生产库里"恰好有"。
//    环境选择的正本在 `shared/test-ports.mjs`：不设 `CONSOLE_TEST_TARGET` ⇒ 隔离。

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

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + String(detail).slice(0, 200) : ''}`)
}

// ── 前置：隔离档自己把后端起来（live 档不替人拉服务，靠那边的托管）──
//
// ⚠️ 为什么隔离档要自己起：端口换成隔离号之后，那边**没人监听** ⇒ 不拉起来这套会全红，
//    而红的原因是"环境没起"，不是"memory_call 坏了"。拉的是**同一个后端入口**，
//    只换端口与数据根 ⇒ 判据仍是真的。
// ⚠️ live 档**故意不主动拉起**：那是对日用环境动手，得由人自己开（本套只连，不起）。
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
    // 办公室那道「经控制面才放行」的门：隔离档用自己那条凭条，跟起后端的那个一致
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

try {
  const init = await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 't', version: '0' } })
  if (!init) throw new Error(`MCP 没响应 initialize（stderr: ${rpcErr.slice(0, 300)}）`)
  m.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
  await sleep(400)

  // A. 前部里有 memory_call
  const tools = ((await rpc('tools/list', {}))?.result?.tools) || []
  const names = tools.map((t) => t.name)
  rec('A-a 前部里有 memory_call', names.includes('memory_call'), `前部 ${names.length} 个`)
  rec('A-b 前部里没有 pool_search（它不在常驻集，这正是要转发的原因）',
    !names.includes('pool_search'), '')

  // B. memory_call 转发得通
  //
  // ⚠️⚠️ 2026-12-05 改（默认隔离之后必须自己造数据）：
  //    原来 B-b 用 `memory_list{categories:true}` —— 空库也能通过（回 `categories: []` 是合法结果），
  //    看着绿、其实什么都没验。而 D-b 更糟：拿 `id: 1000360` 去读，那是**生产库里的一条**，
  //    隔离实例上必然不存在 ⇒ 只能靠"失败也算通"混过去，等于没判据。
  //    ⇒ 现在：先**自己写一条**交接（memory_write 署名写入），再验读得回来、列得出来。
  //      这样隔离档、live 档跑的是同一套判据，且都不依赖库里原先有什么。
  const STAMP = Date.now().toString(36)
  const WS = 'D:\\test-unity-project'
  const WRITE_TITLE = `memory_call 验收 ${STAMP}`
  const w = await call('memory_write', {
    text: `本轮 ${STAMP}：memory_call 转发验收用的临时条目（验完即弃）。下一步没有，待办无。`,
    title: WRITE_TITLE,
    domain: 'handover',
    workspace: WS,
  })
  const wb = bodyOf(w)
  const newId = Number(wb?.id)
  rec('前置：能自己写一条交接当判据（隔离档不依赖库里原先有数据）',
    !isErr(w) && Number.isInteger(newId) && newId > 0, `id=${wb?.id} ${wb?.error || ''}`)

  const ps = await call('memory_call', {
    tool: 'pool_search',
    args: { workspace: WS, limit: 3 },
  })
  const psb = bodyOf(ps)
  rec('⭐ B-a memory_call → pool_search 通（不报 unknown tool）',
    !isErr(ps) && psb !== null, isErr(ps) ? JSON.stringify(ps).slice(0, 160) : 'ok')

  const ml = await call('memory_call', { tool: 'memory_list', args: { categories: true } })
  const mlb = bodyOf(ml)
  rec('⭐ B-b memory_call → memory_list 通', !isErr(ml) && mlb !== null,
    isErr(ml) ? JSON.stringify(ml).slice(0, 160) : 'ok')

  // ⭐ B-c：转发的**参数**真的到了后端（不是"通了就行"）
  //    判据用刚写的那条：按类目列交接，必须列得出来它。
  const mlCat = bodyOf(await call('memory_call', {
    tool: 'memory_list',
    args: { domain: 'handover', category: '交接\\test-unity-project', limit: 20 },
  }))
  const listed = (mlCat?.items || []).some((i) => Number(i.id) === newId)
  rec('⭐⭐ B-c 转发过去的 params 真到了后端（按类目列交接，能列出自写的那条）',
    listed, `id=${newId} 在 [${(mlCat?.items || []).map((i) => i.id).join(',')}] 里＝${listed}`)

  // C. 不放行的名字被拒
  //
  // ⚠️⚠️ 判据必须看**拒绝的理由**，不能只看 `isError`（2026-11-22 反向验证抓到的）：
  //    第一版写的是 `isErr(bad)`，结果**去掉放行名单也照样绿** ——
  //    因为 `office_send` 被放行后会因为缺参数而失败，`isError` 同样为 true。
  //    "被拒"和"调了但失败"在 isError 上长得一样，只有错误正文能分开。
  //    ⇒ 断言错误正文里有「不放行」，并且**不出现**目标工具自己的报错。
  const errText = (r) => {
    try { return String(r?.error?.message || r?.error || r?.result?.content?.[0]?.text || '') } catch { return '' }
  }
  const bad = await call('memory_call', { tool: 'office_send', args: {} })
  const badTxt = errText(bad)
  rec('⭐⭐ C-a 不放行的名字（office_send）被拒 —— 不能变成绕过工具表随便调',
    /不放行/.test(badTxt), badTxt.slice(0, 160) || '❌ 没有拒绝理由，可能放行了')

  const bad2 = await call('memory_call', { tool: 'nonexistent_tool', args: {} })
  const bad2Txt = errText(bad2)
  rec('C-b 不存在的名字被拒，且理由说清是"不放行"',
    /不放行/.test(bad2Txt), bad2Txt.slice(0, 160))

  const noarg = await call('memory_call', {})
  const noargTxt = errText(noarg)
  rec('C-c 不给 tool 要报错（不能默默成功）',
    /必须给 tool/.test(noargTxt), noargTxt.slice(0, 160) || '❌ 没报错')

  // D. 常驻的那几个仍直接调
  //
  // ⚠️ 查询词用**刚写进去的那串**：原来写 `'交接'`，空库上也能"通"（返回空数组不算错），
  //    那只能证明"后端在"，证明不了"这个工具读到东西"。
  // ⚠️ 而且必须**显式 domain:'handover'**：`memory_search` 默认查 memory 域，
  //    拿交接的查询词去问默认域本来就什么都搜不到（我第一次就写成那样，判据假红）。
  const ms = await call('memory_search', { query: STAMP, topK: 5, domain: 'handover' })
  const msb = bodyOf(ms)
  const hit = (msb?.items || []).some((i) => Number(i.id) === newId)
  rec('⭐ D-a 常驻的 memory_search 仍能直接调，且能搜回刚写的那条', !isErr(ms) && hit,
    isErr(ms) ? JSON.stringify(ms).slice(0, 160) : `命中=${hit}（${(msb?.items || []).length} 条）`)

  // ⚠️ 按 id 且显式 domain=handover：`/get` 不带 domain 是"先主库后交接"，撞号时会串库
  const mg = await call('memory_get', { domain: 'handover', id: newId })
  const mgb = bodyOf(mg)
  rec('D-b 常驻的 memory_get 仍能直接调，且读回的是同一条', !isErr(mg) && Number(mgb?.id) === newId,
    isErr(mg) ? '失败' : `id=${mgb?.id} db=${mgb?.db}`)

  // E. 前部仍固定
  const before = JSON.stringify(((await rpc('tools/list', {}))?.result?.tools) || [])
  await call('console_catalog', { group: 'memory' })
  await call('console_catalog', {})
  const after = JSON.stringify(((await rpc('tools/list', {}))?.result?.tools) || [])
  rec('⭐⭐ E-a 调目录前后前部一字不差（不破缓存那条没被破坏）', before === after,
    before === after ? '一致' : '❌ 变了')

  const chars = before.length
  rec('E-b 前部仍在预算内（≤ 5000 字符）', chars <= 5000, `${chars} 字符`)

  // F. 目录文案必须与实现一致（不能再说"按名字直接调"）
  //
  // ⚠️ 这条压的是"文案骗人"：memory_call 修好之前，目录写着「按名字直接调」，
  //    照着调一次错一次。文档比实现说得漂亮，比没文档更坏 —— 它把人引到错误动作上。
  {
    const cat = bodyOf(await call('console_catalog', { group: 'memory' }))
    const how = String(cat?.howToCall || '')
    rec('⭐ F-a memory 目录的 howToCall 指向 memory_call（不能再说"按名字直接调"）',
      /memory_call/.test(how) && !/^按名字直接调/.test(how), how.slice(0, 160))
    rec('F-b memory 目录里点了常驻的那几个（叫人不走冤枉路）',
      /memory_search/.test(how), how.slice(0, 200))

    // 别的域不受影响（office 那批是真的能直接调）
    const catO = bodyOf(await call('console_catalog', { group: 'office' }))
    rec('F-c office 目录仍是"按名字直接调"（那一批确实能直接调，别误伤）',
      /按名字直接调/.test(String(catO?.howToCall || '')), String(catO?.howToCall || '').slice(0, 100))
  }
} catch (e) {
  rec('本套跑完', false, String(e?.message || e))
} finally {
  try { m.kill() } catch { /* ignore */ }
  await sleep(300)
  // 收掉自己起的隔离实例（live 档没起，stopAll 是空操作）
  try { stack.stopAll() } catch { /* ignore */ }
}

const pass = out.filter((x) => x.ok).length
const fail = out.length - pass
console.log(`\n${fail === 0 ? '全部通过' : '有失败'}：${pass}/${out.length}`)
if (fail) {
  console.log('失败项：')
  for (const x of out.filter((o) => !o.ok)) console.log('  - ' + x.name)
}
process.exit(fail === 0 ? 0 : 1)
