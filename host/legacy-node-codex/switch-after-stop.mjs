import { appendFileSync } from 'node:fs'
import { join } from 'node:path'
import { loadConfig } from './lib/codex-config.mjs'
import { handoverRound } from './lib/bili-auto.mjs'
import { switchCodexSession } from './lib/switch-session.mjs'

// ⭐ 2026-12-13（花园接入）：第三个参数是 purpose，缺省 office。
//    ⚠️ 为什么走 argv 而不是重新查一次绑定：本脚本是钩子 `spawn` 出来的短命进程，
//    purpose 是**调用方（钩子）已经判定的**事实（它看得到 cwd 是不是花园工作区），
//    在这里再猜一遍只会出现两个地方的判据不一致。
//    ⚠️ 不传 ⇒ 恒为 'office' ⇒ 与改动前逐字节相同（老钩子/手动跑都不受影响）。
const [session, turn, purposeArg] = process.argv.slice(2)
const purpose = String(purposeArg || '').trim() || 'office'
const cfg = loadConfig()
async function switchAfterStop() {
  const round = handoverRound(cfg, session)
  if (round?.turn !== turn || !round.handover || round.switched) return
  const response = await fetch(cfg.consoleUrl + '/bindings', { signal: AbortSignal.timeout(3000) })
  if (!response.ok) throw new Error('读取办公室绑定失败：HTTP ' + response.status)
  const { bindings } = await response.json()
  // ⚠️⚠️ 这一行原来写死 `item.purpose === 'office'`（2026-12-13 改）：
  //    多绑定之后那样写，garden 的换会话会**拿到 office 的绑定**去校验 ⇒
  //    要么被 `stale-*-binding` 挡掉，要么（更糟）把新线程登记进办公室那条链里。
  //    ⇒ 按传进来的 purpose 挑**对应那一条**。
  //    ⚠️ 找不到就是 `undefined` —— `switchCodexSession` 会回 `stale-<purpose>-binding`，
  //       **不会**悄悄退回 office 那条（宁可失败也不串线）。
  //    ⚠️ 本脚本全程只读 `/bindings`，不写绑定 ⇒ garden 换会话摸不到 office 那条。
  const binding = bindings?.find((item) => item.agentId === 'codex' && item.purpose === purpose)
  return switchCodexSession({ fromSessionId: session, binding, purpose })
}

let result
try {
  result = await switchAfterStop()
} catch (error) {
  result = { ok: false, error: error.message }
}
if (result) appendFileSync(join(cfg.stateDir, 'switch-after-stop.jsonl'),
  JSON.stringify({ at: new Date().toISOString(), session, turn, purpose, ...result }) + '\n')
