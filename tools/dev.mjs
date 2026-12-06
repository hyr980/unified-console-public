// 开发／验收实例的启动器。
//
// ⚠️ 它解决的具体问题：4.0 要同时跑「生产」和「开发」两套，
//   生产在 8787／19391 上有人用，开发实例必须换端口、换数据目录，一个都不能混。
//   混一次的后果很具体：开发测试往生产账本里写消息、往生产记忆库里写条目，
//   而这两个库都是"看起来正常"的 —— 事后分不出哪条是测试来的。
//
// ⇒ 这套参数**只在这里写一次**，别处不许再手拼：
//   端口 27887/29391/29395，数据根 <仓库>/.dev/data。
//
// 跑法：node tools/dev.mjs            后台起托管（默认）
//       node tools/dev.mjs --status   只查状态
//       node tools/dev.mjs --stop     停掉

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const DEV_DATA = join(REPO, '.dev', 'data')

const ENV = {
  CONSOLE_DATA_ROOT: DEV_DATA,
  CONSOLE_PORT: '29395',
  OFFICE_PORT: '27887',
  MEM3_PORT: '29391',
  // ⚠️ 2026-11-20 加：B 站后端进了托管（第三路），开发实例也得给它一个端口，
  //    否则它会去抢生产的 19394 —— 两个实例共用一个端口必然有一个起不来。
  BILI_PORT: '29394',
  DOUYIN_PORT: '29396',
}

// ⚠️ 拉起托管的动作**不在这里重写一遍**，统一走 shared/ensure.mjs ——
// 那边三条硬要求（先探再起、detached、stdout 落文件不接管道）都有实测出处，
// 两处各写一份必然漂移（宿主插件那边用的是同一套判据）。
// 差别只在于环境变量：先写进 process.env，ensure.mjs 读的就是开发实例那套。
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

// ⚠️ 已经在跑就直接报状态，不起第二份；
//    但「起来了却已显式停止」这一档要区分开：显式停止后托管仍在监听
//    （它故意留着，好让客户端重连时拿到 stopped 状态，见架构 §2 第 4 条），
//    这时**应当走 /ensure 重新拉起**，而不是报一句"已在跑"就把人挡回去。
const existing = await fetchStatus()
if (existing) {
  if (existing.allReady) {
    console.log(`已有开发实例在跑（${existing.instanceId}），不重复启动`)
    console.log(JSON.stringify(existing, null, 2))
    process.exit(0)
  }
  console.log(`已有托管实例（${existing.instanceId}）但未就绪，走 /ensure 重新拉起…`)
  try {
    const r = await fetch(`${CONTROL}/ensure`, { method: 'POST', signal: AbortSignal.timeout(40000) })
    const s = await r.json()
    console.log(s.allReady ? `已就绪 ${s.instanceId}` : `仍未就绪：${JSON.stringify(s.services)}`)
    process.exit(s.allReady ? 0 : 2)
  } catch (e) {
    console.log('拉起失败：' + String(e.message || e))
    process.exit(1)
  }
}

// 托管没在跑：交给统一的拉起器
const r = await ensureSupervisor({ timeoutMs: 40000 })
if (!r.ok) {
  console.error(`起不来：${r.error}`)
  process.exit(1)
}
const s = r.status || (await fetchStatus())
if (!s) {
  console.error('托管起来了但取不到状态')
  process.exit(1)
}
console.log(`${r.started ? '开发实例就绪' : '已有开发实例'} ${s.instanceId}`)
console.log(`  控制面 http://127.0.0.1:${ENV.CONSOLE_PORT}`)
console.log(`  办公室 http://127.0.0.1:${ENV.OFFICE_PORT}`)
console.log(`  记忆库 http://127.0.0.1:${ENV.MEM3_PORT}`)
console.log(`  数据 ${DEV_DATA}`)
process.exit(s.allReady ? 0 : 2)
