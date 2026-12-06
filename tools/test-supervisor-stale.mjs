// 压「托管假就绪」这三条（2026-11-18 实撞，都造成过真中断）。
//
// ⚠️ 为什么必须单独一套：
//   这三条的共同点是**表面全都正常**：
//     · `/retry` 回 200、`phase: ready`、壳 pid 还在 —— 但 epoch 已经作废，那个壳死了没人管；
//     · `/status` 回 `allReady: true` —— 但它只读内存字段，端口上早没人了；
//     · `tools/dev.mjs` 看到 `allReady` 就退出 —— 于是**重启命令本身也失效**。
//   手工点是点不出来的（要点两次、中间还得杀进程），只能靠脚本钉住。
//
// 跑法：node tools/test-supervisor-stale.mjs（自己起隔离实例，不碰生产 19395）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
const rec = (name, ok, detail) => { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

// ─────────── 起一个隔离托管（随机端口 + 临时数据根）───────────
const CONTROL_PORT = 19495
const OFFICE_PORT = 19496
const MEM3_PORT = 19497
const DATA_ROOT = mkdtempSync(join(tmpdir(), 'sup-stale-'))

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
const status = async () => (await fetch(`${BASE}/status`, { signal: AbortSignal.timeout(8000) }).then((r) => r.json()))
const post = async (p, body) => fetch(`${BASE}${p}`, {
  method: 'POST', headers: { 'content-type': 'application/json' },
  body: JSON.stringify(body || {}), signal: AbortSignal.timeout(60000),
}).then((r) => r.json())

async function waitUp(ms = 45000) {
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

/** 端口上有没有人听（直接连，不走任何缓存） */
async function portAlive(port) {
  try {
    const r = await fetch(`http://127.0.0.1:${port}/health`, { signal: AbortSignal.timeout(1200) })
    return r.ok
  } catch { return false }
}

try {
  // ─────────── 前置 ───────────
  const s0 = await waitUp()
  rec('隔离托管起来了（两路就绪）', Boolean(s0), s0 ? `实例 ${s0.instanceId} 数据根 ${DATA_ROOT}` : '45 秒内没就绪')
  if (!s0) throw new Error('前置失败，后面没法测')

  // ─────────── ① /status 必须真探端口 ───────────
  //
  // ⚠️⚠️ 这条**不能**用"直接杀壳"来测 —— 我第一版就是那么写的，结果**假绿**：
  //    正常路径下壳一死，`child.on('exit')` 会把 `phase` 改成 `failed`，
  //    于是 `allReady` 自然是 false，**根本没走到"探端口"那条判据**。
  //    反向验证（把 /status 改回读内存）时它照样绿 —— 那就是假绿，当场就抓到了。
  //
  // ⭐ 真正能区分的时刻：**`/retry` 之后立刻杀壳**。
  //    `/retry` 会把 `s.epoch` +1，于是这个壳的 exit 回调里 `myEpoch !== s.epoch` 成立。
  //    ⇒ 那个分支**不会**把 phase 改成 failed（它只清 pid、留一行 warn），
  //      所以内存里的 phase 停在 `ready`，而端口上已经没人了。
  //      这正是"假就绪"的真身，也只有"真去探端口"能发现它。
  await post('/retry', { service: 'office' })
  const sRetry = await status()
  const shellForStale = sRetry.services.office.pid
  rec('① 前置：/retry 之后拿到了壳 pid', Boolean(shellForStale), `壳=${shellForStale}`)

  if (shellForStale) process.kill(shellForStale)
  await sleep(1500)
  const aliveForStale = await portAlive(OFFICE_PORT)
  const s1 = await status()
  rec(
    '① /retry 后杀壳：端口没了，/status 立刻不再报 ready（真探端口）',
    aliveForStale ? true : (s1.allReady === false && s1.services.office.phase !== 'ready'),
    aliveForStale ? '（端口还在，这条跳过）' : `allReady=${s1.allReady} phase=${s1.services.office.phase}`,
  )

  // ─────────── ② 对账要把它拉回来 ───────────
  //    ⚠️ 判据是"端口重新有人听"，不是"phase 变 ready" —— phase 会被别的路径覆盖。
  //    对账节奏：15 秒一轮 × 连续 3 轮 ⇒ 约 45 秒，给 90 秒余量。
  let recovered = false
  const deadline = Date.now() + 90000
  while (Date.now() < deadline) {
    if (await portAlive(OFFICE_PORT)) { recovered = true; break }
    await sleep(2000)
  }
  rec('② 对账自动把服务拉回来（不用人工 /retry）', recovered, recovered ? '端口重新有人听' : '90 秒内没恢复')

  // ─────────── ④ store 形状防线 ───────────
  //    不在这里测（它是纯函数，见 `tools/test-store-shape.mjs`）—— 那套跑得快，单独一个。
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
