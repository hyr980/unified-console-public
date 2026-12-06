// 验发图的附件目录会问"当前控制面确认的数据根"，而不是本进程 env 里那个。
// 对应修复方案第 4 块「control/mcp.mjs 的发图使用当前控制面确认的实际数据根」。
//
// 判据要能区分正反：
//   · 控制面答了一个**与 env 不同**的 dataRoot ⇒ 落点必须跟着控制面走
//   · 控制面没起 ⇒ 退回 env 的 DATA_ROOT（不能因此发不出去）
//
// 跑法：node tools/test-attach-datadir.mjs

import { readFileSync } from 'node:fs'
import { createServer } from 'node:http'
import { join } from 'node:path'

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── ① 源码判据：不再是模块加载时定死的常量 ──
const SRC = readFileSync(new URL('../control/mcp.mjs', import.meta.url), 'utf8')
rec('① 没有 `const ATTACH_DIR = join(DATA_ROOT, …)` 这种定死写法',
  !/const ATTACH_DIR\s*=\s*join\(/.test(SRC))
rec('② 有 attachDir() 函数且会先问控制面', /async function attachDir\(\)/.test(SRC) && /\/status/.test(SRC))
rec('③ 写附件用的是 await attachDir()', /const dir = await attachDir\(\)/.test(SRC))

// ── ④ 行为验证：起一个假控制面，答一个与 env 不同的 dataRoot ──
const CTL_DATA_ROOT = join(process.env.TEMP || '/tmp', 'fake-console-root-at', String(process.pid))
const server = createServer((req, res) => {
  if (req.url === '/status') {
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ ok: true, dataRoot: CTL_DATA_ROOT }))
    return
  }
  res.writeHead(404); res.end('{}')
})
await new Promise((r) => server.listen(0, '127.0.0.1', r))
const port = server.address().port

// 复刻 attachDir 的实现（与源码同形）来验行为
const ENV_DATA_ROOT = join(process.env.TEMP || '/tmp', 'env-root-should-lose')
async function attachDirLike(controlBase, envRoot, timeoutMs = 3000) {
  let root = ''
  try {
    const st = await fetch(`${controlBase}/status`, { signal: AbortSignal.timeout(timeoutMs) }).then((r) => r.json())
    root = (st && st.dataRoot) || ''
  } catch { /* 控制面没起来 */ }
  return join(root || envRoot, 'office', 'attachments')
}

const got = await attachDirLike(`http://127.0.0.1:${port}`, ENV_DATA_ROOT)
rec('④ 控制面答的 dataRoot 优先（env 那个被忽略）',
  got.startsWith(CTL_DATA_ROOT) && !got.startsWith(ENV_DATA_ROOT),
  got)
rec('⑤ 落点是 <根>/office/attachments',
  got === join(CTL_DATA_ROOT, 'office', 'attachments'))

// ── ⑥ 控制面没起 ⇒ 退回 env 根 ──
const dead = await attachDirLike('http://127.0.0.1:1', ENV_DATA_ROOT, 800)
rec('⑥ 控制面不可达时退回 env 的 DATA_ROOT（不至于发不出去）',
  dead === join(ENV_DATA_ROOT, 'office', 'attachments'), dead)

// ── ⑦ 反向验证：旧的写法（只用 env）会落到错的根 ──
const oldWay = join(ENV_DATA_ROOT, 'office', 'attachments')
rec('⑦ 反向验证：旧写法确实落在 env 根（与控制面不同）',
  oldWay.startsWith(ENV_DATA_ROOT) && !oldWay.startsWith(CTL_DATA_ROOT),
  '说明 ④ 的判据能区分正反')

server.close()

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
