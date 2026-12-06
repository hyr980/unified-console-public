// 真实宿主联调环境：独立端口、独立数据根，不碰生产 8787／19391，也不碰开发 29395。
//
// ⚠️ 为什么单独一份（不用 tools/dev.mjs）：
//   dev.mjs 那套是**给我跑验收**的（.dev/data + 29395/27887/29391），
//   而真实宿主联调要的是"跟生产同构、但不占用生产端口"的一套 ——
//   桌面端、宿主插件、MCP 三方一起连，谁都不该去动 8787 和 3.0 的 19391。
//
// 跑法：
//   node tools/hostproof.mjs            起（幂等，已在跑就报状态）
//   node tools/hostproof.mjs --status   只查
//   node tools/hostproof.mjs --stop     停
//
// 端口（正本在 shared/hostproof-ports.mjs，**这里不再各写一份**）：
//   控制面 19370 / 办公室 19371 / 记忆库 19372 / B 站 19373 / 抖音 19374
//
//   ⚠️ 2026-12-05 为什么整段从 19396~19399 挪走（原来是控制面 19396 / 门牌号 19397 /
//      记忆库 19398 / 办公室 19399）：那一段里**两个号已经是别人的默认值**，不是空档。
//      · 19396 ＝ 抖音后端默认端口（`shared/env.mjs:42`、`backend/douyin/server.mjs:14`）。
//        原来 hostproof **没设 DOUYIN_PORT** ⇒ supervisor 起抖音时拿默认 19396，
//        而控制面正占着 19396 ⇒ 必然 EADDRINUSE，两路有一路起不来。
//      · 19397 ＝ 宿主插件反向端点的默认值（`host/plugin/lib/index.js:65` 的 `DEFAULTS.port`），
//        那是"门牌号"，插件报上去、控制面照着推唤醒。B 站后端占了它 ⇒ 插件起不来、
//        门牌号没有、唤不醒。（旧注释本来写着"办公室不能用 19397"，
//        但代码转头把 B 站塞进了 19397 —— 同一个坑换了个人踩。）
//      ⇒ 结论：**19396~19399 这一段整体不许再用**。连带「留空 19397 给插件」这条也作废了：
//        插件门牌号 19397 是硬默认值，B 站/办公室/记忆库/控制面谁都不许占它，
//        而不是"留一个空位让插件自己撞"。
//
//   ⇒ 现在这五个号（19370~19374）在整仓 grep 里**一处都没出现过**，且没有一个撞
//      KNOWN_DEFAULTS 里登记的任何默认值。启动前会自检一遍（见下面 assertNoClash）。
//      抖音那一路仍然默认不拉起（`CONSOLE_ENABLE_DOUYIN` 不开就跳过），但端口照样显式给，
//      不能靠 fallback —— 默认值一旦变，靠 fallback 的脚本会**静默**跟着变。
//
// 数据：.dev/hostproof/data（跟 dev 实例分开，互不污染）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
// ⚠️ 端口与守卫是纯数据/纯函数，import 它没有副作用（不起服务、不读环境）
import { HOSTPROOF_PORTS, assertNoClash } from '../shared/hostproof-ports.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const DATA = join(REPO, '.dev', 'hostproof', 'data')

// ⭐ 启动前自检：撞了就报错退出，不撞才往下走。
//    ⚠️ 必须放在**任何服务被拉起之前**（也放在写 process.env 之前）——
//       撞车是配置错误，让它先撞出来，别等到 EADDRINUSE 半启动、留一堆半死不活的进程。
assertNoClash({ ports: HOSTPROOF_PORTS })

// ⚠️ 必须在 import shared/env.mjs 之前设好：那个模块在顶层就把 DATA_ROOT/PORTS 算完了，
//    之后再改 process.env 不会回头重算（原来 tools/dev.mjs 靠"先设再 import"绕开这一点）。
const ENV = {
  CONSOLE_DATA_ROOT: DATA,
  CONSOLE_PORT: String(HOSTPROOF_PORTS.CONSOLE_PORT),
  OFFICE_PORT: String(HOSTPROOF_PORTS.OFFICE_PORT),
  MEM3_PORT: String(HOSTPROOF_PORTS.MEM3_PORT),
  // ⚠️ 2026-11-20 加：B 站后端进了托管（第三路），hostproof 也得给它独立端口，
  //    否则它会去抢生产的 19394 ⇒ 两套实例有一路起不来。
  BILI_PORT: String(HOSTPROOF_PORTS.BILI_PORT),
  // ⚠️ 2026-12-05 加：抖音后端也是托管的一路（`supervisor/index.mjs` 的 startService('douyin')），
  //    不给它端口它就 fallback 到 `shared/env.mjs` 的默认 19396 ⇒ 与控制面互撞。
  //    ⚠️ 它默认**不拉起**（要 `CONSOLE_ENABLE_DOUYIN=1`），但端口必须显式给：
  //       靠默认值兜的脚本改一次默认值就会静默改行为。
  DOUYIN_PORT: String(HOSTPROOF_PORTS.DOUYIN_PORT),
}
for (const [k, v] of Object.entries(ENV)) process.env[k] = v

const { ensureSupervisor, fetchStatus } = await import('../shared/ensure.mjs')

const CONTROL = `http://127.0.0.1:${ENV.CONSOLE_PORT}`
const args = process.argv.slice(2)

if (args.includes('--status')) {
  const s = await fetchStatus()
  if (!s) { console.log('托管没在跑'); process.exit(1) }
  console.log(JSON.stringify(s, null, 2))
  process.exit(s.allReady ? 0 : 2)
}

if (args.includes('--stop')) {
  try {
    const r = await fetch(`${CONTROL}/stop`, { method: 'POST', signal: AbortSignal.timeout(15000) })
    console.log(JSON.stringify(await r.json(), null, 2))
  } catch (e) {
    console.log('停止失败：' + String(e.message || e))
    process.exit(1)
  }
  process.exit(0)
}

const existing = await fetchStatus()
if (existing) {
  if (existing.allReady) {
    console.log(`已有联调实例在跑（${existing.instanceId}），不重复启动`)
    console.log(JSON.stringify(existing, null, 2))
    process.exit(0)
  }
  console.log(`已有托管（${existing.instanceId}）但未就绪，走 /ensure 重新拉起…`)
  const r = await fetch(`${CONTROL}/ensure`, { method: 'POST', signal: AbortSignal.timeout(60000) })
  const s = await r.json()
  console.log(s.allReady ? `已就绪 ${s.instanceId}` : `仍未就绪：${JSON.stringify(s.services)}`)
  process.exit(s.allReady ? 0 : 2)
}

const r = await ensureSupervisor({ timeoutMs: 60000 })
if (!r.ok) {
  console.error(`起不来：${r.error}`)
  process.exit(1)
}
const s = r.status || (await fetchStatus())
console.log(`${r.started ? '联调实例就绪' : '已有联调实例'} ${s.instanceId}`)
console.log(`  控制面 http://127.0.0.1:${ENV.CONSOLE_PORT}`)
console.log(`  办公室 http://127.0.0.1:${ENV.OFFICE_PORT}`)
console.log(`  记忆库 http://127.0.0.1:${ENV.MEM3_PORT}`)
console.log(`  B 站   http://127.0.0.1:${ENV.BILI_PORT}`)
console.log(`  抖音   http://127.0.0.1:${ENV.DOUYIN_PORT}（默认不拉起，CONSOLE_ENABLE_DOUYIN=1 才起）`)
console.log(`  数据 ${DATA}`)
process.exit(s.allReady ? 0 : 2)
