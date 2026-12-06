// 云同步开关：关掉的实例**既不起定时器、也不许手动推**。
//
// ⚠️ 为什么要有这一套（2026-11-17 gpt 验收第 1 条）：
//    `MEM3_CLOUDSYNC_H=0` 本意是关，但 `Number('0' || 默认)` 取到 0，再被
//    `Math.max(0.1, 0)` 夹成 0.1 小时 ⇒ **每 6 分钟往 3.0 正式库强推一次**。
//    开发实例的日志里实打实有 15:15、16:33、16:59、17:05 四条推送成功。
//    更麻烦的是本模块的源库/仓库是**硬编码的 3.0 路径**，而传输是 `--force`：
//    开发实例推一次 = 覆盖 3.0 私库历史，事后分不清是谁推的。
//    ⇒ 判据只有两条，都得压：① 关掉时**不挂定时器**；② 关掉时**手动口也拒**。
//
// 跑法：node tools/smoke-cloudsync.mjs

import { createRequire } from 'node:module'

const require = createRequire(import.meta.url)

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// 用 ESM 动态 import（本模块是 ESM）
const mod = await import('../backend/memory/service/lib/cloudsync.mjs')
const { syncHoursFromEnv, startCloudSync, pushOnce, CLOUDSYNC_DEFAULT_H, cloudSyncEnabled } = mod

// ── 1. 解析口径：这四种写法都必须是"关掉" ──
{
  const cases = [
    ['0', null],
    ['0.0', null],
    ['-1', null],
    ['abc', null],
    ['  ', CLOUDSYNC_DEFAULT_H],   // 空白 = 没设 = 用默认
    ['', CLOUDSYNC_DEFAULT_H],     // 空 = 没设
  ]
  const bad = cases.filter(([input, want]) => syncHoursFromEnv(input) !== want)
  rec('「0／负数／非数字」都解析成关掉', bad.length === 0,
    bad.length ? bad.map(([i, w]) => `${JSON.stringify(i)} 期望 ${w} 实得 ${syncHoursFromEnv(i)}`).join('；') : '6 种写法都对')
  rec('正常小时数照旧', syncHoursFromEnv('3') === 3 && syncHoursFromEnv('0.5') === 0.5)
}

// ── 2. 关掉时**定时器一次都不许跑** ──
//    判据不能只看"返回了个 stop 函数"——要看定时器有没有真被挂上。
{
  const logs = []
  const orig = globalThis.setInterval
  let armed = 0
  globalThis.setInterval = (...a) => { armed += 1; return orig(...a) }
  let stop
  try {
    stop = startCloudSync({ everyH: 0, log: (m) => logs.push(m) })
  } finally {
    globalThis.setInterval = orig
  }
  if (typeof stop === 'function') stop()
  rec('everyH=0 不挂定时器', armed === 0, `setInterval 调用 ${armed} 次；日志：${logs.join(' / ') || '(无)'}`)
  rec('并明说已关闭', logs.some((m) => /关闭/.test(m)), logs.join(' / '))
}

// ── 3. 关掉时手动推也要拒（不能只在定时器那侧拦） ──
//    ⚠️⚠️ 这一条**必须先验开关、再决定要不要真调 `pushOnce`**：
//    本模块的源库和仓库是硬编码的 3.0 路径、传输是 `--force`，
//    万一哪天闸坏了，这个测试自己就会把 3.0 私库推出去 —— 测试不该有这种副作用。
//    ⇒ 开关判定为"关"才去调；判定为"开"就直接判失败，一次都不调。
{
  const saved = process.env.MEM3_CLOUDSYNC_H
  process.env.MEM3_CLOUDSYNC_H = '0'
  const enabled = cloudSyncEnabled()
  let r = null
  if (enabled === false) r = pushOnce({ force: true })   // 只有确认关了才敢试
  if (saved === undefined) delete process.env.MEM3_CLOUDSYNC_H
  else process.env.MEM3_CLOUDSYNC_H = saved

  rec('关掉时 cloudSyncEnabled() 为 false', enabled === false,
    enabled === false ? '' : '开关判成"开" ⇒ 为安全起见**没有**执行 pushOnce，3.0 私库未被碰')
  rec('关掉时手动推被拒', !!(r && r.ok === false && r.reason === 'disabled'),
    r ? JSON.stringify(r) : '（开关判成开，跳过调用）')
  // ⚠️ 判据是"在碰 git 之前就拒了"：闸若在 `lastRunAt` 之后，说明已经开跑。
  rec('被拒时没有动过库', !!(r && r.pushed === undefined && r.disabled === true), JSON.stringify(r))
}

// ── 4. 开着时行为不变（别为了关掉把正常路径也堵死） ──
{
  const saved = process.env.MEM3_CLOUDSYNC_H
  process.env.MEM3_CLOUDSYNC_H = '6'
  const enabled = cloudSyncEnabled()
  if (saved === undefined) delete process.env.MEM3_CLOUDSYNC_H
  else process.env.MEM3_CLOUDSYNC_H = saved
  rec('默认配置下仍是开着', enabled === true)
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
