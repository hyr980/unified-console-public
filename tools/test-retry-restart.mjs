// 压「/retry 到底有没有真重启」（2026-11-19 实撞）。
//
// ⚠️ 这一条为什么会漏到今天：
//    `/retry` 回 200、`phase: ready`、`allReady: true` —— 从外面看**完全正常**。
//    而实际上 startServiceInner 开头那条「我自己的壳还活着 + 端口 ready ⇒ 保留句柄」
//    捷径直接 return 了，后端进程**一个都没换**。
//    实测证据（生产 2026-11-19 01:07）：调完 `/retry` 后 `/health` 的 uptimeMs
//    从 4751587 涨到 4753608、pid 一直是 181116，托管日志写着「保留句柄」。
//    后果很具体：**改了后端代码，`/retry` 之后以为生效了，其实跑的还是老的**
//    —— 这次就是这么被骗了一轮（改完署名以为上线了，核 uptime 才发现没换）。
//
// ⚠️ 判据必须是**进程换了没有**，不是"回执说 ok"：
//    ① 后端自报的 `backendPid` 变了；
//    ② 后端 `/health` 的 `uptimeMs` 归零（< 60 秒）；
//    ③ 重启的是我点名的那一路，另一路**不许被牵连**（pid 不变）。
//    三条少一条都会放过"其实没换、只是回了个 ok"。
//
// 跑法：node tools/test-retry-restart.mjs（自己起隔离托管，不碰生产 19395）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
const rec = (name, ok, detail) => { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const CONTROL_PORT = 19505
const OFFICE_PORT = 19506
const MEM3_PORT = 19507
const DATA_ROOT = mkdtempSync(join(tmpdir(), 'retry-restart-'))

const env = {
  ...process.env,
  CONSOLE_DATA_ROOT: DATA_ROOT,
  CONSOLE_PORT: String(CONTROL_PORT),
  OFFICE_PORT: String(OFFICE_PORT),
  MEM3_PORT: String(MEM3_PORT),
}
delete env.CONSOLE_INSTANCE_ID
delete env.CONSOLE_ROLE

const sup = spawn(process.execPath, [join(REPO, 'supervisor', 'index.mjs')], {
  cwd: REPO, env, stdio: ['ignore', 'pipe', 'pipe'], windowsHide: true,
})
let supOut = ''
sup.stdout.on('data', (b) => { supOut += b.toString('utf8') })
sup.stderr.on('data', (b) => { supOut += b.toString('utf8') })

const BASE = `http://127.0.0.1:${CONTROL_PORT}`
const status = async () => fetch(`${BASE}/status`, { signal: AbortSignal.timeout(10000) }).then((r) => r.json())
const post = async (p, body) => fetch(`${BASE}${p}`, {
  method: 'POST', headers: { 'content-type': 'application/json' },
  body: JSON.stringify(body || {}), signal: AbortSignal.timeout(90000),
}).then((r) => r.json())

/** 直接问后端自己的 /health —— 这是"进程换没换"的唯一作数判据 */
async function backendHealth(port) {
  try {
    const r = await fetch(`http://127.0.0.1:${port}/health`, { signal: AbortSignal.timeout(2000) })
    if (!r.ok) return null
    return await r.json()
  } catch { return null }
}

async function waitUp(ms = 60000) {
  const deadline = Date.now() + ms
  while (Date.now() < deadline) {
    try {
      const s = await status()
      if (s.allReady) return s
    } catch { /* 还没起来 */ }
    await sleep(500)
  }
  return null
}

try {
  const s0 = await waitUp()
  rec('前置：隔离托管起来了（两路就绪）', Boolean(s0), s0 ? `实例 ${s0.instanceId}` : '60 秒内没就绪')
  if (!s0) throw new Error('前置失败')

  // ─────────── ① /retry memory ⇒ 后端进程必须真的换掉 ───────────
  {
    const before = await backendHealth(MEM3_PORT)
    const pidBefore = before?.pid
    const upBefore = before?.uptimeMs
    rec('①-a 重启前拿得到后端 pid 与 uptime', Number.isFinite(pidBefore) && Number.isFinite(upBefore),
      `pid=${pidBefore} uptime=${upBefore}ms`)

    const officeBefore = (await backendHealth(OFFICE_PORT))?.pid

    const snap = await post('/retry', { service: 'memory' })
    rec('①-b /retry 回执里那一路是 ready', snap?.services?.memory?.phase === 'ready', snap?.services?.memory?.phase)

    const after = await backendHealth(MEM3_PORT)
    const pidAfter = after?.pid
    const upAfter = after?.uptimeMs
    rec('①-c ★ 后端 pid 变了（这条就是"到底重启没有"）',
      Number.isFinite(pidAfter) && pidAfter !== pidBefore, `${pidBefore} → ${pidAfter}`)
    rec('①-d ★ 后端 uptime 归零（进程是新起的，不是老的还活着）',
      Number.isFinite(upAfter) && upAfter < 60000, `重启前 ${upBefore}ms → 重启后 ${upAfter}ms`)
    rec('①-e 托管记的 backendPid 也跟着变了',
      snap?.services?.memory?.backendPid === pidAfter, `快照=${snap?.services?.memory?.backendPid} 实测=${pidAfter}`)
    rec('①-f totalRestarts 记了一笔（界面靠它显示重启过几次）',
      Number(snap?.services?.memory?.totalRestarts) >= 1, `totalRestarts=${snap?.services?.memory?.totalRestarts}`)

    // ─────────── ② 另一路不许被牵连 ───────────
    const officeAfter = (await backendHealth(OFFICE_PORT))?.pid
    rec('②-a 重启 memory 时 office 的 pid 没变（没牵连另一路）',
      officeAfter === officeBefore, `${officeBefore} → ${officeAfter}`)
  }

  // ─────────── ③ 连着重启两次也要各换一次（防"第二次又走捷径"）───────────
  {
    const p1 = (await backendHealth(MEM3_PORT))?.pid
    const snap = await post('/retry', { service: 'memory' })
    const p2 = (await backendHealth(MEM3_PORT))?.pid
    rec('③-a 第二次 /retry 同样真重启（不是只有第一次生效）',
      Number.isFinite(p1) && Number.isFinite(p2) && p1 !== p2,
      `${p1} → ${p2}（phase=${snap?.services?.memory?.phase}）`)
  }

  // ─────────── ④ 重启之后服务照常能干活（不是"换了个死的"）───────────
  {
    const h = await backendHealth(MEM3_PORT)
    rec('④-a 重启后的后端 /health 正常、自报是本服务',
      h?.ok === true && h?.service === 'memory3', `service=${h?.service} db=${h?.db}`)

    // ⚠️ 判据不能是"库里 items>0"：这套跑在**临时空库**上，本来就是 0 条
    //    （第一版就这么写，白红了一次）。能区分正反的做法是**真写一条再读回来**：
    //    库连不上/只读/表坏了都写不进去，而"只是空"照样写得进。
    const w = await fetch(`http://127.0.0.1:${MEM3_PORT}/pool`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'x-mem3-agent': 'fish' },
      body: JSON.stringify({ workspace: 'd:/retry-test', kind: 'fact', body: '【重启后自检】写一条再读回来，验库还能干活。' }),
      signal: AbortSignal.timeout(20000),
    }).then((x) => x.json()).catch(() => null)
    const rd = await fetch(`http://127.0.0.1:${MEM3_PORT}/pool?workspace=${encodeURIComponent('d:/retry-test')}&limit=5`, {
      signal: AbortSignal.timeout(20000),
    }).then((x) => x.json()).catch(() => null)
    const hit = (rd?.items || []).find((x) => String(x.body || '').includes('重启后自检'))
    rec('④-b 它的库还能写能读（不是起来了个连不上库的空壳）',
      w?.ok === true && !!hit, `写入 id=${w?.id} 读回 ${hit ? '成功' : '失败'}`)
  }

  // ─────────── ⑤ /ensure 不该被改成"每次都重启"（那是过度修复）───────────
  //
  // ⚠️ 这条是防我自己修过头：把 forceRestart 也塞进 ensure 会让**每次打开 Agent
  //    都把后端重启一遍**，模型每次重载 4~6 秒、正在跑的任务全断。
  {
    const p1 = (await backendHealth(MEM3_PORT))?.pid
    await post('/ensure', {})
    const p2 = (await backendHealth(MEM3_PORT))?.pid
    rec('⑤-a /ensure 保持幂等（已就绪时不重启）', p1 === p2, `${p1} → ${p2}`)
  }
} catch (e) {
  rec('执行中断', false, String(e?.message || e))
} finally {
  try { sup.kill() } catch { /* 已退 */ }
  await sleep(800)
  try { rmSync(DATA_ROOT, { recursive: true, force: true }) } catch { /* 删不掉不影响结论 */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
if (pass !== out.length) {
  console.log('\n--- 托管输出（末尾）---')
  console.log(supOut.split('\n').slice(-25).join('\n'))
}
process.exit(pass === out.length ? 0 : 1)
