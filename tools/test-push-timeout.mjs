// 压「出站推送等多久」这条判据（`bridge.js` 的 `pushTimeoutMs`）。
//
// ⚠️ 为什么值得单独一套（2026-11-18 实测出来的真矛盾）：
//   Codex 宿主的叫醒链路是「办公室推 → 宿主跑 codex queue → 桌面端消费 → 落进会话历史」，
//   整条链实测 3～3.5 秒。而这里原来硬编码 3000 ⇒ **第一次推送永远来不及确认**，
//   全被记成 `silent`；更糟的是办公室**没有自动重推**（ticker 只管扫离线/超时），
//   所以那条通知就只能等人手动再发一次 —— 这跟"唤醒了"是两回事。
//
// ⭐ 判据必须分三段，少一段就会说谎：
//   ① 快端点必须**立刻**成功（证明上限是"截断"不是"固定等待"）——
//      只验"慢的能成"会放过"把所有推送都拖成 8 秒"这种坏改动；
//   ② 3.5 秒才回话的端点必须成功（这是 Codex 的真实耗时，也是本次要修的那一段）；
//   ③ 永不作答的必须在 ~8000ms 失败（证明上限真的生效，没变成无限等）。
//
// 跑法：node tools/test-push-timeout.mjs（不需要真后端，自己起假端点）

import http from 'node:http'
import { mkdtempSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { createRequire } from 'node:module'

// ⚠️⚠️ 必须先把办公室的数据目录指到系统临时目录，**再** require bridge.js。
//    踩过的坑（2026-11-18）：`bridge.js` → `dirs.js`/`data-layer.js` 在**模块加载时**
//    就把 `DATA_DIR` 算死了；不给 `OFFICE_DATA_DIR` 就默认落到 `<仓库>\运行\数据\`。
//    上一版这个测试没设，于是每次跑都在仓库里建出一个 `运行\` 目录、
//    还把 `members.json` 写成只有 boss —— 我差点把它当成本来就有的目录误删
//    （`运行\数据\board.jsonl`、`tasks.json` 是仓库里**已被跟踪**的文件，删了就丢）。
//    ⇒ 两件事都不能省：① 在这里设环境变量；② 跑完把临时目录删掉。
const TMP_DATA = mkdtempSync(join(tmpdir(), 'office-push-timeout-'))
process.env.OFFICE_DATA_DIR = TMP_DATA

const require = createRequire(import.meta.url)
const { createBridge } = require('../backend/office/bridge.js')

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

/** 起一个延迟 N 毫秒才回话的假插件端点 */
async function mkServer(delayMs) {
  const s = http.createServer((req, res) => {
    const send = () => {
      res.writeHead(200, { 'content-type': 'application/json' })
      res.end(JSON.stringify({ ok: true, sessionId: `delay-${delayMs}` }))
    }
    if (delayMs > 0) setTimeout(send, delayMs)
    else send()
  })
  await new Promise((r) => s.listen(0, '127.0.0.1', r))
  return { s, port: s.address().port }
}

/**
 * 造一个只说"门牌号在这"的假 members。
 * ⚠️ 只给 `getMember`：`pickHost` 另外两个来源（绑定、控制面）读不到就跳过，
 *    于是选中的一定是这张卡上的地址 —— 测试才不受生产数据影响。
 */
function bridgeFor(port, opts = {}) {
  return createBridge({
    members: {
      getMember: (id) => ({ id, host: `127.0.0.1:${port}`, hostAt: new Date().toISOString() }),
      listMembers: () => [],
      ensureMember: () => ({}),
    },
    ...opts,
  })
}

async function measure(bridge, port) {
  const t0 = Date.now()
  const r = await bridge.pushToPlugin('probe', '/dsh-office/wake', { agentId: 'probe', eventId: `t-${port}` })
  return { ms: Date.now() - t0, ok: r.ok, reason: r.reason }
}

// ─────────── ① 快端点不该被拖慢 ───────────
{
  const { s, port } = await mkServer(0)
  const r = await measure(bridgeFor(port), port)
  s.close()
  rec('①-a 快端点立刻成功（上限是截断，不是固定等待）', r.ok === true && r.ms < 500, `${r.ms}ms ok=${r.ok}`)
}

// ─────────── ② Codex 真实耗时（3.5s）必须成功 ───────────
{
  const { s, port } = await mkServer(3500)
  const r = await measure(bridgeFor(port), port)
  s.close()
  rec('②-a 3500ms 才回话的端点成功（这是本次要修的那一段）', r.ok === true, `${r.ms}ms ok=${r.ok}`)
}

// ─────────── ③ 永不作答要在 ~8000ms 失败 ───────────
{
  const { s, port } = await mkServer(9000)
  const r = await measure(bridgeFor(port), port)
  s.close()
  rec(
    '③-a 永不作答的端点约 8000ms 超时（上限真的生效，没变成无限等）',
    r.ok === false && r.ms >= 7500 && r.ms <= 9500,
    `${r.ms}ms ok=${r.ok}`,
  )
}

// ─────────── ④ 取值优先级：显式 > 环境变量 > 默认 ───────────
//
// ⚠️ 这一段是"反向验证"用的：如果哪天有人把 resolvePushTimeout 写成只读默认值，
//    ② 会变绿（默认就是 8000）而 ④ 会变红 —— 两段缺一不可。
{
  const { s, port } = await mkServer(9000)
  // 显式传 1200：必须压过环境变量与默认
  process.env.OFFICE_PUSH_TIMEOUT_MS = '8000'
  const r = await measure(bridgeFor(port, { config: { pushTimeoutMs: 1200 } }), port)
  s.close()
  rec(
    '④-a 显式 config 压过环境变量（1200 而非 8000）',
    r.ok === false && r.ms >= 1000 && r.ms <= 2400,
    `${r.ms}ms ok=${r.ok}`,
  )
}

{
  const { s, port } = await mkServer(9000)
  // 只给环境变量 1500：必须压过默认 8000
  process.env.OFFICE_PUSH_TIMEOUT_MS = '1500'
  const r = await measure(bridgeFor(port), port)
  s.close()
  delete process.env.OFFICE_PUSH_TIMEOUT_MS
  rec(
    '④-b 环境变量压过默认（1500 而非 8000）',
    r.ok === false && r.ms >= 1300 && r.ms <= 2800,
    `${r.ms}ms ok=${r.ok}`,
  )
}

{
  const { s, port } = await mkServer(0)
  // 空串环境变量必须当"没设"（别把没设变成设了个空值）
  process.env.OFFICE_PUSH_TIMEOUT_MS = ''
  const r = await measure(bridgeFor(port), port)
  s.close()
  delete process.env.OFFICE_PUSH_TIMEOUT_MS
  rec('④-c 空环境变量当没设（快端点仍立刻成功）', r.ok === true && r.ms < 500, `${r.ms}ms ok=${r.ok}`)
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)

// 收尾：把临时数据目录删掉（别在系统临时区攒垃圾）
try { rmSync(TMP_DATA, { recursive: true, force: true }) } catch { /* 删不掉也不影响结论 */ }

process.exit(pass === out.length ? 0 : 1)
