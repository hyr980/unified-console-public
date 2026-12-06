// 端口冲突：端口被别人占着时，托管应当报「占用」并且**不去杀别人的进程**。
//
// ⚠️ 这条对应架构 §2 第 3 条：
//   「托管无法识别已有监听者…显示端口冲突并给出迁移操作。托管只终止自己能够证明归属的进程。」
//   最容易写错的不是"报错"，而是"顺手把占着端口的进程杀了清场" ——
//   那在一台共用机器上属于越界。
//
// ⚠️ 测法必须严格，否则会自己骗自己（2026-11-17 实撞）：
//   上次的写法是「起个占位服务 → 直接 retry」。但那时**真办公室还在跑、占着端口**，
//   占位服务根本没起成，retry 命中的是真服务 ⇒ 报 ready、占位进程被脚本自己收拾，
//   看起来像"托管杀人了"。真相是测试没生效。
//   ⇒ 必须先停服务、**确认端口真空了**、再占住、再 retry。

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createServer } from 'node:http'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const OFFICE_PORT = 27887

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const status = async () => {
  try {
    const r = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(3000) })
    return r.ok ? await r.json() : null
  } catch { return null }
}
const portFree = async (port) => {
  try { await fetch(`http://127.0.0.1:${port}/health`, { signal: AbortSignal.timeout(400) }); return false }
  catch { return true }
}

// ── 1. 先停掉整套服务，确保端口真的空出来 ──
await fetch(`${CONTROL}/stop`, { method: 'POST', signal: AbortSignal.timeout(20000) }).catch(() => {})
let freed = false
for (let i = 0; i < 30; i += 1) {
  await sleep(300)
  if (await portFree(OFFICE_PORT)) { freed = true; break }
}
rec('前置：办公室端口已真空出来', freed, `端口 ${OFFICE_PORT}`)
if (!freed) {
  console.log('   ⚠️ 端口没空出来，后面的测试不成立，直接退出')
  process.exit(1)
}

// ── 2. 用"别的程序"占住端口：自报一个绝对不会对上的服务名 ──
let foreignPid = null
const foreign = createServer((req, res) => {
  res.writeHead(200, { 'content-type': 'application/json' })
  res.end(JSON.stringify({ ok: true, service: 'some-other-program', version: '9.9.9' }))
})
await new Promise((r) => foreign.listen(OFFICE_PORT, '127.0.0.1', r))
foreignPid = process.pid     // 它在这个进程里，所以"进程还在"就是它还在
rec('占位服务已占住端口', true, `service=some-other-program pid=${process.pid}`)

// ── 3. 让托管去认领：它应当判 foreign，报占用，且**不杀** ──
const r = await fetch(`${CONTROL}/retry`, {
  method: 'POST',
  headers: { 'content-type': 'application/json' },
  body: JSON.stringify({ service: 'office' }),
  signal: AbortSignal.timeout(40000),
}).then((x) => x.json()).catch(() => null)

rec('retry 返回了状态', !!r, r ? '' : '调用失败')
rec('office 判成 failed', r?.services?.office?.phase === 'failed', `phase=${r?.services?.office?.phase}`)
const err = r?.services?.office?.lastError || ''
rec('错误信息说清了是端口占用', /占用|被占|foreign|预期/.test(err), err.slice(0, 120))
rec('没把它误判成 ready', r?.services?.office?.phase !== 'ready', `phase=${r?.services?.office?.phase}`)

// 占位服务必须还活着 —— 托管不许杀不属于自己的进程
rec('托管没杀别人的进程', foreign.listening === true, `listening=${foreign.listening}`)
{
  // 再确认一遍：端口上还是那个假服务，不是被换成了真的办公室
  let stillForeign = false
  try {
    const h = await fetch(`http://127.0.0.1:${OFFICE_PORT}/health`, { signal: AbortSignal.timeout(1500) })
    const b = await h.json()
    stillForeign = b.service === 'some-other-program'
  } catch { stillForeign = false }
  rec('端口上仍是那个外部程序', stillForeign, stillForeign ? 'service 对不上' : '被换掉了')
}

// ── 4. 收拾：关掉占位服务，让托管能恢复 ──
await new Promise((r2) => foreign.close(r2))
await sleep(500)
const r2 = await fetch(`${CONTROL}/retry`, {
  method: 'POST',
  headers: { 'content-type': 'application/json' },
  body: JSON.stringify({ service: 'office' }),
  signal: AbortSignal.timeout(40000),
}).then((x) => x.json()).catch(() => null)
rec('外部程序撤走后能恢复', r2?.services?.office?.phase === 'ready', `phase=${r2?.services?.office?.phase}`)

// ⚠️ 收尾必须把**整套**恢复，不能只恢复办公室：
//    这个脚本开头调过 /stop，记忆库一直是 stopped。只 retry office 的话，
//    留给下一个测试的是「记忆库没起」——于是后面的 MCP/署名会一片红，
//    而且看不出是自己前面造成的（2026-11-17 实撞）。
const whole = await fetch(`${CONTROL}/ensure`, { method: 'POST', signal: AbortSignal.timeout(40000) })
  .then((x) => x.json()).catch(() => null)
rec('收尾：整套恢复', whole?.allReady === true,
  whole ? `${whole.services.office.phase}/${whole.services.memory.phase}` : 'ensure 失败')

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
