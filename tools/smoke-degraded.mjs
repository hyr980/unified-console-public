// 两件容易漏的架构行为：
//   ① 单路故障时另一路继续用（§2 第 2 条「已就绪的一路可先用」）
//   ② 显式停止后，客户端重连/健康检查**不会**把服务又拉起来（§2 第 4 条）
//      但「新一次启动请求」可以 —— 这两者要分得开，混了就是"停了又自己活过来"。
//
// ⚠️ 这两条都属于"看代码像对的、真跑才知道"的类别：
//    ① 要真杀一个后端，看另一路有没有被连坐；
//    ② 要真停一次，然后**只调健康检查**，看服务会不会自己起来。

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const OFFICE = 27887
const MEMORY = 29391
const SALES = 29391

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const status = async () => {
  try {
    const r = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(3000) })
    return r.ok ? await r.json() : null
  } catch { return null }
}
async function healthUp(port) {
  try {
    const r = await fetch(`http://127.0.0.1:${port}/health`, { signal: AbortSignal.timeout(800) })
    return r.ok ? await r.json() : null
  } catch { return null }
}

// 先确保整套是好的
await fetch(`${CONTROL}/ensure`, { method: 'POST', signal: AbortSignal.timeout(40000) }).catch(() => {})
await sleep(1500)
let s = await status()
rec('前置：两路都就绪', s?.allReady === true,
  s ? `${s.services.office.phase}/${s.services.memory.phase}` : '拿不到状态')

// ── ① 杀记忆库后端，办公室必须还能干活 ──
const memPid = s?.services?.memory?.backendPid
rec('能拿到记忆库后端 pid（不是壳的）', Number.isFinite(memPid) && memPid > 0, `pid=${memPid}`)

if (memPid) {
  process.kill(memPid, 'SIGKILL')
  await sleep(1200)

  // 办公室要立刻还能干活（不是"等记忆库恢复"）
  const oh = await healthUp(OFFICE)
  rec('记忆库挂掉后办公室仍应答', !!oh, oh ? `service=${oh.service}` : '办公室也不通了')

  let toolsOk = false
  try {
    const r = await fetch(`http://127.0.0.1:${OFFICE}/api/call`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ memberId: 'boss', tool: 'get_members', args: {} }),
      signal: AbortSignal.timeout(5000),
    })
    const d = await r.json()
    toolsOk = d.ok === true
  } catch { toolsOk = false }
  rec('记忆库挂掉后办公室工具可调', toolsOk, toolsOk ? 'get_members 成功' : '调不动')

  s = await status()
  rec('状态如实反映（office=ready, memory=failed）',
    s?.services?.office?.phase === 'ready' && s?.services?.memory?.phase === 'failed',
    `${s?.services?.office?.phase}/${s?.services?.memory?.phase}`)
  rec('allReady 为 false（没骗人）', s?.allReady === false, `allReady=${s?.allReady}`)

  // 它应当自动重试拉回
  console.log('   （等它自动把记忆库拉回来，最多 20 秒）')
  let back = false
  for (let i = 0; i < 40; i += 1) {
    await sleep(500)
    const t = await status()
    if (t?.services?.memory?.phase === 'ready') { back = true; break }
  }
  rec('记忆库被自动拉回', back, back ? '重试生效' : '20 秒内没回来')

  // ⚠️⚠️ 2026-11-18 加：拉回来之后**壳的句柄不能丢**。
  //
  // 这条压的是一个真 bug，而且它只在"杀后端 + 自动重试"这个组合下出现：
  //    壳退出 → 托管重启壳 → 并发 startService 撞在一起
  //    → 后一轮把 `s.child` 覆盖成新壳 → 前一轮的壳没人管（孤儿）
  //    → 表现是 `pid`（壳）变成 null、而 `backendPid` 正常。
  // **只看 phase=ready 是看不出来的**：孤儿壳把后端拉起来，服务从外面看完全正常。
  // ⇒ 判据只能是"壳 pid 还在，而且那个 pid 真的活着"。
  if (back) {
    const t = await status()
    const shellPid = t?.services?.memory?.pid
    rec('⭐ 拉回来之后壳的 pid 不是 null（不是孤儿壳）',
      Number.isFinite(shellPid) && shellPid > 0, `壳 pid=${shellPid}`)
    if (Number.isFinite(shellPid) && shellPid > 0) {
      // pid 有值还不够 —— 得确认它真在跑（表里的数字可能是上一个壳留下的）
      let alive = false
      try { process.kill(shellPid, 0); alive = true } catch { alive = false }
      rec('⭐ 那个壳 pid 真的活着（不是过期的数字）', alive, `pid=${shellPid} alive=${alive}`)
    }
    // 而且不能有第二个没人认领的壳在跑同一套
    const t2 = await status()
    rec('后端 pid 也在（壳把后端拉起来了）', Number.isFinite(t2?.services?.memory?.backendPid),
      `后端 pid=${t2?.services?.memory?.backendPid}`)
  }
}

// ── ② 显式停止后：健康检查不许把服务拉起来 ──
await fetch(`${CONTROL}/stop`, { method: 'POST', signal: AbortSignal.timeout(20000) }).catch(() => {})
await sleep(2000)
s = await status()
rec('停止后两路都是 stopped',
  s?.services?.office?.phase === 'stopped' && s?.services?.memory?.phase === 'stopped',
  `${s?.services?.office?.phase}/${s?.services?.memory?.phase}`)

// 模拟"客户端重连"：反复打健康检查 + 读状态，服务不该被拉起
for (let i = 0; i < 5; i += 1) {
  await fetch(`${CONTROL}/health`, { signal: AbortSignal.timeout(2000) }).catch(() => {})
  await status()
  await sleep(400)
}
s = await status()
rec('健康检查没把服务拉起来', s?.services?.office?.phase === 'stopped' && s?.services?.memory?.phase === 'stopped',
  `${s?.services?.office?.phase}/${s?.services?.memory?.phase}`)
rec('托管本身仍在（客户端要能拿到 stopped 状态）', !!s, s ? s.instanceId : '托管没了')

// 但「新一次启动请求」必须能起来 —— 否则停了就再也起不来
const r = await fetch(`${CONTROL}/ensure`, { method: 'POST', signal: AbortSignal.timeout(40000) })
const d = await r.json()
rec('新一次 ensure 能把服务重新起来', d?.allReady === true,
  `${d?.services?.office?.phase}/${d?.services?.memory?.phase}`)

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
