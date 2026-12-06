// 4.0 后台托管进程。
//
// 职责（架构 §2）：接受同一个启动请求 → 拉起并监督两个后端 → 汇总状态和日志。
// 生命周期独立于任何 Agent 和桌面窗口：关 Agent、关窗口都不影响它。
//
// ⚠️ 单实例怎么保证（架构 §2 第 1 条「Windows 用户级互斥」）：
//   Node 没有命名的系统互斥体，引原生模块不值得。
//   ⇒ 用**控制端口本身**当互斥：谁能监听到 CONSOLE_PORT，谁就是这一轮的托管者。
//     第二个启动请求打过来时监听会失败（EADDRINUSE），这时不报错，
//     而是去 /health 问对面「你是谁、起来没有」，然后把请求交给它（把对方的实例号返回去）。
//   ⚠️ 这个做法有一个前提：端口释放是可靠的。进程被强杀时 Windows 会回收监听，
//     所以下一次启动能重新抢到；但**如果托管进程僵死没死**（不处理请求也不退出），
//     端口仍然被占，此时新请求会一直等到超时并报「已有实例未响应」——
//     这是"卡住的旧实例"而不是"抢不到锁"，两种情况的处置不一样（前者要人工杀，后者要等）。
//
// 运行实例号（instanceId）：每次启动新生成，随所有状态和就绪事件带出去。
// 过期的就绪信号靠它丢弃 —— 后端重试起了一个新的，旧进程迟到的 ready 不能覆盖新状态。

import http from 'node:http'
import { randomBytes } from 'node:crypto'
import { PORTS, HOST, DATA_ROOT, SERVICE_IDS, mintInternalToken, clearInternalToken } from '../shared/env.mjs'
import { identify, waitFor } from './probe.mjs'
import { info, warn, error, readLogs, subscribe, since, currentSeq, oldestSeq } from './logs.mjs'
import { FILES, writeJsonAtomic, loadAgents, loadBindings, loadSessions, setBinding, clearBinding, getAgent } from '../shared/store.mjs'
import { normalizeAgentId, assertIdMatchesHost, isValidAgentId } from '../shared/identity.mjs'
import { spawn, execFileSync } from 'node:child_process'
import { join } from 'node:path'

const INSTANCE_ID = `${new Date().toISOString().replace(/[-:.Z]/g, '').slice(0, 14)}-${randomBytes(3).toString('hex')}`
const startedAt = Date.now()

/**
 * 内部凭条：控制面是自己这套服务的唯一签发者。
 * ⚠️ **在这里签**（而不是等后端起的时候）：后端启动就要用，MCP 也是马上要读。
 * ⚠️ 进程退出时要清掉 —— 留一个旧文件在那儿，下一轮起不来的话 MCP 会拿着过期凭条
 *    一直收到"凭条不对"的拒绝，那种报错指向的是文件而不是"控制面没起来"。
 */
const INTERNAL_TOKEN = mintInternalToken()
process.env.CONSOLE_INTERNAL_TOKEN = INTERNAL_TOKEN
for (const sig of ['exit', 'SIGINT', 'SIGTERM']) {
  // ⚠️ 传自己的那份进去：多实例共用数据根时，A 退出不能删掉 B 正在用的凭条
  try { process.on(sig, () => { clearInternalToken(INTERNAL_TOKEN) }) } catch { /* 挂不上就算了 */ }
}

const CHILD_ENTRY = join(import.meta.dirname, 'child.mjs')

/**
 * 每个服务一份运行记录。
 * phase: idle | starting | ready | degraded | failed | stopped
 */
const services = {
  office: newService('office'),
  memory: newService('memory'),
  // ⭐ 2026-11-20 加：B 站后端。
  //    ⚠️ 它**不是** agent 的必需品：爬起来失败不许拖累另两路
  //    （`startService` 各自独立、谁挂谁报 failed）。
  //    ⚠️ 也不许因为它「没登录」就判不健康 —— 没登录照样能查视频信息，
  //       就绪判据只看 `/health` 自报的 service + dataRoot。
  bili: newService('bili'),
  // ⭐ 2026-12-04 加：抖音后端（同样为可选能力，不影响 allReady）
  douyin: newService('douyin'),
}

/**
 * 「整套算不算就绪」只看这几路（2026-11-20）。
 * ⚠️ 不在这个表里的服务照样被托管、照样在 `services` 里报状态，
 *    但它们挂了**不影响 `allReady`** —— 见 snapshot 里那段注释。
 */
const REQUIRED_SERVICES = ['office', 'memory']

/**
 * 抖音这一路要不要起。
 *
 * 修复方案第 6 块：「现在仅隔离：默认不让 supervisor 拉起」。
 *   默认**关**（不设就是关），要开得显式给 `CONSOLE_ENABLE_DOUYIN=1`。
 *   ⚠️ 只认"明确为真"的几个词；写了 0/false/no/off 或别的乱七八糟一律当关。
 */
function douyinEnabled() {
  const v = String(process.env.CONSOLE_ENABLE_DOUYIN || '').trim().toLowerCase()
  return v === '1' || v === 'true' || v === 'yes' || v === 'on'
}

function newService(name) {
  return {
    name,
    phase: 'idle',
    /** 监护壳的 pid（spawn 出来的那个进程）—— ⚠️ 不是后端自己的 pid */
    pid: null,
    /** 后端自报的 pid（从 /health 读）—— 前端要显示"哪个进程在服务"时用这个 */
    backendPid: null,
    child: null,
    startedAt: null,
    readyAt: null,
    attempts: 0,
    lastError: '',
    /**
     * 连续失败次数 —— 限流判据，**成功就清零**。
     * ⚠️ 跟 totalRestarts 分开，理由见下面 scheduleRestart 那段。
     */
    failures: 0,
    /** 累计重启次数 —— 只增不减，给人看的历史数 */
    totalRestarts: 0,
    /** 只允许"当前实例"的后端就绪 —— 重试期间旧进程迟到的 ready 靠它丢弃 */
    epoch: 0,
  }
}

/**
 * 对外状态：不算孩子细节，只给能拿去显示和判断的
 *
 * ⚠️⚠️ 2026-11-18 两个真 bug，都出在这个函数**只看内存字段、不去探端口**：
 *
 *   **Bug #1（假就绪）**：`phase` 记的是"我上次 startService 成功了"，不是"服务现在活着"。
 *     实测：调一次 `/retry` 会把 `s.epoch` +1 但**不重启**（端口已 ready 就走"保留句柄"分支），
 *     此后那个壳一死，`child.on('exit')` 里 `myEpoch !== s.epoch` 成立就 return ⇒
 *     **没人重拉**；而这里照样报 `phase: 'ready'`。生产上我因此中断过两次。
 *
 *   **Bug #2（假就绪挡住重启）**：`tools/dev.mjs` 看到 `allReady` 就直接退出、连 `/ensure` 都不走
 *     ⇒ 一旦进入假就绪，**重启命令本身也失效了**（实测：报"已有开发实例在跑"，端口上却没人听）。
 *
 * ⇒ 现在 `probe=true` 时**真的去探一次端口**，把结果对回 `phase`。
 *   ⚠️ 只探不写：`snapshot()` 不能被"探测"这种读动作改掉服务状态
 *     （否则一次网络抖动就把 ready 打成 failed，反而更糟）。
 *     真改状态的动作是 `reconcile()`，只在明确需要时调。
 *
 * @param {{probe?: boolean}} [opts] probe=true ⇒ 真探端口（默认不探，保持轻量）
 */
async function snapshotAsync(opts = {}) {
  const out = {}
  const names = Object.keys(services)
  // 探测可以并行：两路互不相干，串行只会让界面等更久
  const probes = await Promise.all(names.map((name) => (
    opts.probe
      ? identify(PORTS[name], SERVICE_IDS[name], 800, { expectedRoot: DATA_ROOT }).catch(() => ({ state: 'unknown' }))
      : Promise.resolve(null)
  )))

  names.forEach((name, i) => {
    const s = services[name]
    const p = probes[i]
    // probe 模式：端口上真答得出（且是本服务＋本数据根）才算 ready；
    //   内存说 ready 但端口没答 ⇒ 如实报 **`stale`**（"我以为它在跑，实际探不到"）。
    //   ⚠️ 单独一个档，不直接塞进 failed：failed 会触发"重试计数"，
    //      而探不到可能只是一秒的抖动 —— 该不该重拉由 `reconcile()` 按次数判。
    let phase = s.phase
    if (p) {
      if (p.state === 'ready') {
        phase = 'ready'
      } else if (s.phase === 'ready') {
        phase = 'stale'
      } else if (p.state !== 'ready') {
        phase = s.phase   // 本来就不是 ready（starting/failed/stopped）：保留原样，别覆盖
      }
    }
    out[name] = {
      phase,
      port: PORTS[name],
      // ⚠️ 两个 pid 别混：`pid` 是**监护壳**的（spawn 出来的那个），
      //    `backendPid` 是后端自报的。前端显示"服务在跑"用 backendPid；
      //    杀进程要杀 backendPid（杀壳只会让它被重拉一次）。
      pid: s.pid,
      backendPid: s.backendPid,
      startedAt: s.startedAt,
      readyAt: s.readyAt,
      // ⚠️ 两个数都给：failures 是"现在连续失败了几次"（0 表示健康），
      //    totalRestarts 是"这轮托管总共重启过几次"。前端显示用后者，别拿前者当健康度。
      failures: s.failures,
      totalRestarts: s.totalRestarts,
      lastError: s.lastError,
    }
  })
  return {
    instanceId: INSTANCE_ID,
    startedAt: new Date(startedAt).toISOString(),
    uptimeMs: Date.now() - startedAt,
    dataRoot: DATA_ROOT,
    services: out,
    /**
     * ⭐ 2026-11-20 改：只要求**必需**那几路 ready，不再"所有服务都 ready"。
     *
     * ⚠️⚠️ 为什么必须改：B 站后端（`bili`）是**可选能力**，
     *    它没登录、或者 ffmpeg 不在，随时可能起不来。
     *    原来那句 `Object.values(out).every(...)` 会让它一挂就把 `allReady` 打成 false
     *    ⇒ `tools/dev.mjs` 报"仍未就绪"、`smoke-*` 一整套跟着红 ——
     *    **一个可选能力的故障被放大成整套服务不可用**，那是假的严重度。
     *    ⇒ 必需的两路（办公室、记忆库）在这里是硬判据；其余服务只在 `services` 里如实报。
     */
    required: REQUIRED_SERVICES,
    allReady: REQUIRED_SERVICES.every((n) => out[n] && out[n].phase === 'ready'),
  }
}

/** 原来那个只读内存的快照（内部判据用；对外一律走 `snapshotAsync({probe:true})`） */
function snapshot() {
  const out = {}
  for (const [name, s] of Object.entries(services)) {
    out[name] = {
      phase: s.phase,
      port: PORTS[name],
      pid: s.pid,
      backendPid: s.backendPid,
      startedAt: s.startedAt,
      readyAt: s.readyAt,
      failures: s.failures,
      totalRestarts: s.totalRestarts,
      lastError: s.lastError,
    }
  }
  return {
    instanceId: INSTANCE_ID,
    startedAt: new Date(startedAt).toISOString(),
    uptimeMs: Date.now() - startedAt,
    dataRoot: DATA_ROOT,
    services: out,
    required: REQUIRED_SERVICES,
    // ⚠️ 跟 `snapshotAsync` 那一份**必须同一套判据**：两处都叫 allReady，
    //    一边"必需清单"、一边"所有服务"，就会出现"对外报就绪、对内报没就绪"那种自相矛盾。
    allReady: REQUIRED_SERVICES.every((n) => out[n] && out[n].phase === 'ready'),
  }
}

// ─────────────── 起一个后端 ───────────────

/**
 * 起一个后端。
 *
 * ⚠️⚠️ **同一个服务同一时间只许有一个 startService 在跑**（2026-11-18 加）。
 *
 * 为什么这么改：读代码时发现两个 startService 撞在一起会发生这件事 ——
 *     A 进门 epoch→1、spawn 壳A、`s.child = 壳A`
 *     B 进门 epoch→2、spawn 壳B、`s.child = 壳B`   ← 壳A 的句柄被**覆盖**
 *   A 的 `waitFor` 与壳A 的 exit 回调都会因为 epoch 不对而忽略 ⇒ 壳A 没人管。
 *   而 `/stop` 只杀 `s.child`（现在是壳B），杀不到壳A。
 *
 * ⚠️⚠️ **但这条改动还没被验证过 —— 不要当成"已修好"**（说实话比说得漂亮重要）：
 *   我实测见过 `pid`（壳）为 null、`backendPid` 正常的现场，但我**没能造出能变红的复现**：
 *     · 并发打 10 个 `/ensure`：`ensureRunning()` 自己有幂等锁，根本撞不上；
 *     · 杀后端：壳会自己重启后端，托管压根不进这个函数；
 *     · 杀壳 + 在 2 秒重启窗口里 `/ensure`：去掉单飞也照样绿。
 *   ⇒ 这三个方向都不是那条真路径。改动本身是"各看起来对"（同服务本来就不该并发起两遍），
 *     留着；但**要真正确认修好了，得先把复现做出来**。别拿"验收绿了"当证据。
 */
const starting = new Map()   // name -> Promise

/**
 * 起一路服务。
 * @param {string} name office | memory
 * @param {{forceRestart?: boolean}} [opts]
 *   **forceRestart=true ⇒ 这是"重启"而不是"确认它在跑"**：
 *   跳过「我自己的壳还活着 + 端口 ready ⇒ 保留句柄」那条捷径，真把旧的停掉再起。
 *   ⚠️ 只有 `/retry` 该传它。自动重试（scheduleRestart）与 reconcile 传 false ——
 *      它们的语义本来就是"确保它在跑"，走捷径是对的（尤其 reconcile 每 15 秒一次，
 *      要是每次都真重启，服务会被它自己搅得没法用）。
 */
async function startService(name, opts = {}) {
  // ⚠️ 单飞与"强制重启"是一对矛盾，得分开处理：
  //    单飞的意思是"同一路已经有人在起了，别起第二遍"——那是在**同一目的**下成立的。
  //    而 forceRestart 是**新目的**（"把刚才那个换掉"）。如果这轮直接复用那件在途的
  //    promise，就等于**用户点了重启，却只等到了一次普通的 ensure** ⇒ 又变回空转。
  // ⇒ 有在途的先等它结束，再按 forceRestart 的语义重新来一次。
  if (starting.has(name)) {
    if (!opts.forceRestart) return starting.get(name)
    try { await starting.get(name) } catch { /* 那一轮失败不关我事，我这一轮自己做 */ }
  }
  if (starting.has(name)) return starting.get(name)   // 等的这段时间里别人又插了一轮
  const p = startServiceInner(name, opts).finally(() => { starting.delete(name) })
  starting.set(name, p)
  return p
}

/**
 * 把一路服务**停干净**（只停自己的壳，不动别人）。
 *
 * ⚠️ 为什么不复用 `stopAll`：那个会把 `phase` 置成 `stopped` 并作废 epoch，
 *    而这里要的是"下一次 startService 能正常把它拉起来"，`stopped` 会让
 *    reconcile 明确不插手（架构 §2 第 4 条：用户显式停的不许自作主张拉）。
 * ⇒ 这里只做两件事：杀掉壳（壳收到 SIGTERM 会收掉后端）+ 等端口真放开。
 *
 * @returns {Promise<boolean>} 端口是否真的放开了
 */
function killPidTree(pid) {
  const n = Number(pid)
  if (!Number.isInteger(n) || n <= 0) return
  if (process.platform === 'win32') {
    try {
      execFileSync('taskkill', ['/PID', String(n), '/T', '/F'], {
        stdio: 'ignore',
        windowsHide: true,
        timeout: 3000,
      })
      return
    } catch { /* 进程可能已退或无子进程，兜底单进程 kill */ }
  }
  try { process.kill(n) } catch { /* 已经退了 */ }
}

async function stopServiceQuietly(name, { timeoutMs = 15000 } = {}) {
  const s = services[name]
  const oldPid = s.pid
  const oldBackend = s.backendPid
  if (s.child) {
    try { s.child.kill() } catch { /* 已经退了 */ }
    s.child = null
    s.pid = null
  }
  // ⚠️ 壳不一定等于后端：壳被 SIGTERM 后可能留下后端（壳自己的清理是"尽力而为"）。
  //    端口若还被占着，新起的那个会 bind 失败 ⇒ 必须等到真放开，不能只等壳退。
  const freed = await waitFor(async () => {
    const r = await identify(PORTS[name], SERVICE_IDS[name], 400, { expectedRoot: DATA_ROOT })
    return r.state === 'down'
  }, { timeoutMs, intervalMs: 250 })

  if (!freed) {
    // 兜底：按进程树清理壳和后端（Windows 下防止只杀壳留下孤儿后端占端口）
    warn(name, `停壳之后端口 ${PORTS[name]} 未在 ${timeoutMs / 1000} 秒内放开（壳 pid=${oldPid} 后端 pid=${oldBackend ?? '未自报'}），清理进程树`)
    if (oldBackend) killPidTree(oldBackend)
    if (oldPid) killPidTree(oldPid)
    const freed2 = await waitFor(async () => {
      const r = await identify(PORTS[name], SERVICE_IDS[name], 400, { expectedRoot: DATA_ROOT })
      return r.state === 'down'
    }, { timeoutMs: 8000, intervalMs: 250 })
    if (!freed2) {
      error(name, `端口 ${PORTS[name]} 仍然被占着，停止/重启未完全释放`)
      return false
    }
  }
  s.backendPid = null
  return true
}

async function startServiceInner(name, opts = {}) {
  const s = services[name]
  const expect = SERVICE_IDS[name]

  // ⚠️ 认领之前先看"这一轮我是不是已经有个还活着的壳"：
  //    并发场景下端口可能已经被**自己的**壳拉起来了，这时候走"外部实例认领"会把
  //    自己的 `pid` 抹成 null（那也是孤儿的一种来源）。壳还在就只更新后端 pid。
  //
  // ⚠️⚠️ 但这个分支有个致命的副作用（2026-11-19 实撞，见 /retry 那段注释）：
  //    **它不知道"这一轮是被 /retry 叫来的，还是被自动重试叫来的"**。
  //    两者都走 startService，而 /retry 的语义是"**重启**"，不是"确认一下还活着"。
  //    ⇒ 用 `forceRestart` 显式区分：/retry 传 true，这里就不走保留句柄那条。
  if (!opts.forceRestart && s.child && s.pid) {
    const idOwn = await identify(PORTS[name], expect, 800, { expectedRoot: DATA_ROOT })
    if (idOwn.state === 'ready') {
      s.phase = 'ready'
      s.readyAt = new Date().toISOString()
      s.lastError = ''
      s.failures = 0
      s.backendPid = (idOwn.body && Number(idOwn.body.pid)) || s.backendPid
      info(name, `端口 ${PORTS[name]} 已就绪（我自己的壳 pid=${s.pid}，后端 pid=${s.backendPid ?? '未自报'}），保留句柄`)
      return
    }
  }

  // ⚠️ 这一轮如果带了 forceRestart，先把旧的停干净 —— 否则下面"端口上已是本服务
  //    ⇒ 直接认领"那条会把**刚刚该被杀掉的那个**原样认回来，重启就变成空转。
  if (opts.forceRestart && s.child) {
    info(name, `强制重启：先停掉旧壳 pid=${s.pid}（后端 pid=${s.backendPid ?? '未自报'}）`)
    const freed = await stopServiceQuietly(name)
    if (!freed) {
      s.phase = 'failed'
      // ⚠️ 这条要说清"是重启没做成"，别让人以为服务本来就坏
      s.lastError = `强制重启失败：端口 ${PORTS[name]} 没能释放`
      return
    }
  }

  // 先看端口上有没有东西。有且是我们的 ⇒ 直接认领（不重复拉起）。
  //
  // ⚠️⚠️ 判据是两条，不是一条（2026-11-17 真实宿主联调前撞到）：
  //    ① `service` 对 —— 排除"别的程序"；
  //    ② **数据根是我们这套** —— 排除"同一份后端代码的另一个实例"。
  //    3.0 运行版和 4.0 后端是同一份代码，`/health` 都自报 `service: "memory3"`
  //    ⇒ 只比 ① 的话，生产配置一启动就把 3.0 的真库认领过来（`identify(19391)` 实测 `ready`）。
  //    这比"打错靶子"更隐蔽：靶子长得一模一样，只有数据根能分出是哪一套。
  const id = await identify(PORTS[name], expect, 800, { expectedRoot: DATA_ROOT })
  if (id.state === 'ready') {
    s.phase = 'ready'
    s.readyAt = new Date().toISOString()
    s.lastError = ''
    // ⚠️ 成功就清零「连续失败」：不清的话，跑几轮之后自动重试会永久失效
    s.failures = 0
    // 外部实例也要记后端 pid（它是别人起的，我们只有壳的 pid＝null）
    s.backendPid = (id.body && Number(id.body.pid)) || null
    info(name, `端口 ${PORTS[name]} 上已是本服务（外部实例，后端 pid=${s.backendPid ?? '未自报'}），直接认领`)
    return
  }
  if (id.state === 'foreign') {
    // 端口有人占着但自报家门不对：这是**迁移**场景，不能自己杀（架构 §2 第 3 条：
    // 托管只终止自己能够证明归属的进程）。报失败 + 可操作信息，让人去处理。
    s.phase = 'failed'
    s.lastError = `端口 ${PORTS[name]} 被占用：${id.detail}`
    error(name, s.lastError)
    return
  }

  // ⚠️⚠️ 2026-12-05 修（方案第 1 块「在异步等待后、实际拉起前重新确认操作仍有效」）：
  //    上面 L365 那个 `identify` 是**异步**的（最多等 800ms）。这段窗口里
  //    `/stop` 可能已经把 `phase` 置成 `stopped` 并作废了 epoch。
  //    原来这里直接往下走到 spawn ⇒ **用户刚停掉的服务被这次在途启动拉起来**，
  //    正是验收口径「停了不复活」没堵死的那一档。
  //    ⇒ spawn 之前再确认一次：期间被显式停过，就老实退出，别覆盖 stopped。
  if (s.phase === 'stopped') {
    info(name, '启动过程被显式停止打断，放弃本次拉起（不覆盖 stopped）')
    return
  }

  s.epoch += 1
  const myEpoch = s.epoch
  s.phase = 'starting'
  s.startedAt = new Date().toISOString()
  s.lastError = ''
  s.attempts += 1

  const child = spawn(process.execPath, [CHILD_ENTRY, name], {
    cwd: import.meta.dirname,
    env: { ...process.env, CONSOLE_INSTANCE_ID: INSTANCE_ID },
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })
  s.child = child
  s.pid = child.pid

  // 把后端的输出转进统一日志（它自己也会写，但只有 stdout 能进实时流）
  child.stdout.on('data', (b) => forwardOutput(name, b))
  child.stderr.on('data', (b) => forwardOutput(name, b, 'error'))

  child.on('exit', (code) => {
    // ⚠️⚠️ 2026-11-18 修 Bug #1：原来是 `if (myEpoch !== s.epoch) return` ——
    //    epoch 不符就**整段跳过**，包括"标记失败"和"安排重拉"。
    //    而 `/retry` 会把 epoch +1 却不重启（端口已 ready 就走"保留句柄"分支）
    //    ⇒ 之后这个壳一死，就**没人管了**：端口没了、托管还报 ready、永不重拉。
    //    实测（生产 2026-11-18 23:09、23:24 两次）：服务真断，我只能手工救。
    //
    // ⭐ 现在分两种情况：
    //    · epoch 不符 ⇒ 这一轮已被新的 startService 取代，**不归我重拉**
    //      （新那轮会自己拉起），但**必须留下痕迹**说出来。
    //    · epoch 相符 ⇒ 正常路径，标记失败 + 安排重拉（原有行为）。
    //    ⚠️ 但"不归我重拉"不等于"可以不管"：如果新那轮其实没在起（比如它走了保留句柄分支），
    //      就没人负责 —— 交给下面的 reconcile 兜底（它会发现端口探不到并重拉）。
    if (myEpoch !== s.epoch) {
      // ⚠️ 只在"我这一轮的壳确实死了"时清 pid，别去动新那轮刚设好的字段
      if (s.child === child) {
        s.child = null
        s.pid = null
        warn(name, `本轮壳 pid=${child.pid} 退出 code=${code}，但已被新的启动轮取代（epoch ${myEpoch} != ${s.epoch}）；端口能探通才算好，否则交给 reconcile 兜底`)
      }
      return
    }
    if (s.phase === 'stopped') return
    s.phase = 'failed'
    s.lastError = `后端进程退出 code=${code}`
    s.child = null
    s.pid = null
    error(name, s.lastError)
    scheduleRestart(name)
  })

  // 等就绪：最多 25 秒（记忆库要载 400MB 模型，实测 4~6 秒；留足余量）
  // ⚠️ 这里也要带 expectedRoot（理由同上面"认领"那段）：不带的话，
  //    刚起的后端如果端口被一个"同 service 但别的数据根"的实例占着，
  //    我们这一个会一直起不来，而判据只认 service ⇒ 会**误报成 ready**。
  const ok = await waitFor(async () => {
    if (myEpoch !== s.epoch) return 'stale'
    const r = await identify(PORTS[name], expect, 800, { expectedRoot: DATA_ROOT })
    return r.state === 'ready' ? r : null
  }, { timeoutMs: 25000, intervalMs: 300 })

  if (myEpoch !== s.epoch) return       // 期间被重试取代
  if (ok) {
    s.phase = 'ready'
    s.readyAt = new Date().toISOString()
    // ⚠️ 成功就清零「连续失败」（理由同上那条）
    s.failures = 0
    // 后端自报的 pid（/health 里那个）。壳的 pid 是 s.pid，两个不是一回事。
    s.backendPid = (ok.body && Number(ok.body.pid)) || null
    info(name, `就绪（壳 pid=${s.pid}，后端 pid=${s.backendPid ?? '未自报'}，端口 ${PORTS[name]}）`)
  } else {
    s.phase = 'failed'
    s.lastError = `启动超时：${PORTSText(name)} 25 秒内未就绪`
    error(name, s.lastError)
    // ⚠️⚠️ 2026-12-05 修（方案第 1 块「优先补异常启动超时和监护退出路径」）：
    //    原来这里只置 failed 就 return —— **壳和后端还活着**，`s.child`/`s.pid` 仍指着它。
    //    两个后果：
    //      ① 下一轮 startService 在"保留句柄 + 端口 ready ⇒ 认领"那条分支里可能把它认回来（假就绪）；
    //      ② 或者再 spawn 一个新的 ⇒ 一次超时留下两套进程，就是方案说的"自家孤儿"。
    //    ⇒ 超时即回收：先停壳（壳收到 SIGTERM 会收掉后端），再兜底清进程树，最后清句柄。
    //    ⚠️ 不动 `s.phase`/`s.lastError`：failed 要如实留着，别让回收动作把诊断信息盖掉。
    try {
      error(name, `启动超时 ⇒ 回收这次拉起的壳 pid=${s.pid}（后端 pid=${s.backendPid ?? '未自报'}）`)
      const freed = await stopServiceQuietly(name)
      if (!freed) warn(name, `超时回收后端口 ${PORTS[name]} 仍未释放，等 reconcile 兜底`)
    } catch (e) {
      warn(name, `超时回收失败：${String((e && e.message) || e)}`)
    } finally {
      // 只清"自己这一轮"的句柄（并发重试可能已经换成新的了）
      if (s.child === child) { s.child = null; s.pid = null }
      s.backendPid = null
    }
  }
}

function PORTSText(name) {
  return `127.0.0.1:${PORTS[name]}`
}

// ⚠️ 2026-12-05 修两处（方案第 1 块第 2 条点名「日志缓冲设上限」）：
//   ① 键必须**按服务列表统一初始化**。原来写死 `{ office: '', memory: '' }`，
//      于是 bili / douyin 的输出走 `forwardBuf['bili'] += ...` ⇒ 从 undefined 拼成
//      "undefined<内容>"，日志里每行都顶着一个 undefined。
//   ② 半行缓冲要有上限：正常情况 `lines.pop()` 只留最后半行，但**后端若一直不吐换行**
//      （超长日志/异常输出），这个串会无限涨。
const MAX_PARTIAL_LINE = 64 * 1024
const forwardBuf = {}
for (const name of Object.keys(services)) forwardBuf[name] = ''

function forwardOutput(name, buf, level = 'info') {
  // 后端输出是按行来的，不按行切会出现半截日志
  forwardBuf[name] = (forwardBuf[name] || '') + buf.toString('utf8')
  const lines = forwardBuf[name].split(/\r?\n/)
  let rest = lines.pop() || ''
  // 半行超上限 ⇒ 当一整行吐出去（截断标记），别让它无限占内存
  if (rest.length > MAX_PARTIAL_LINE) {
    lines.push(rest.slice(0, MAX_PARTIAL_LINE) + '…（单行超长，已截断）')
    rest = ''
  }
  forwardBuf[name] = rest
  for (const line of lines) {
    if (!line.trim()) continue
    if (level === 'error') warn(name, line)
    else info(name, line)
  }
}

/** 退出前把各路的半行刷出去（方案第 1 块：「退出时刷尾行」） */
function flushForwardBuf() {
  for (const [name, rest] of Object.entries(forwardBuf)) {
    if (!rest || !rest.trim()) { forwardBuf[name] = ''; continue }
    try { info(name, rest) } catch { /* 退出路径上写不了就算了 */ }
    forwardBuf[name] = ''
  }
}

// ─────────────── 故障恢复（有限重试 + 退避） ───────────────
//
// ⚠️⚠️ 「连续失败次数」与「系统累计重启次数」是两件事，别用一个变量（2026-11-17 实撞）：
//   原来只有 s.restarts 一个数，它**只加不减** ⇒ 服务被成功拉回之后计数仍留着。
//   实测后果：跑几轮测试、每次杀一次后端，第三次之后这个数就卡在 3，
//   从此「自动重试」永久失效，必须人工调 /retry —— 而日志里只写了一句
//   「已重试 3 次仍失败」，读起来像"刚失败三次"，其实早就成功恢复过好几轮了。
//   ⇒ 拆成两个：
//     · failures：**连续**失败次数，成功就清零（这是限流的判据）
//     · totalRestarts：累计重启次数，只增不减（这是给人看的历史/诊断数）

const restartTimers = {}

/**
 * 取消某一路挂着的自动重启定时器。
 *
 * ⚠️⚠️ 2026-12-05 补（方案第 1 块点名的缺陷）：
 *    原来 `restartTimers[name]` **只在定时器自己触发时**（`delete restartTimers[name]`）才清，
 *    `/retry` 和 `stopAll` 都不清。两个真实后果：
 *      ① `/stop` 之后：`phase=stopped` 且 epoch +1，但挂着的定时器到点照样跑
 *         `startService(name)` ⇒ **用户刚停掉的服务被自己拉起来**；
 *      ② `/retry` 之后：定时器到点再跑一次 `startService`，跟手工重启打架
 *         （虽然 forceRestart 那条路会先停旧壳，但这次多余的拉起来会白白多一次重启）。
 *    ⇒ 显式停止/重试前，先把它自己的定时器清掉：**旧任务只清自己的句柄**。
 */
function cancelScheduledRestart(name) {
  const t = restartTimers[name]
  if (!t) return false
  try { clearTimeout(t) } catch { /* 已经触发过了 */ }
  delete restartTimers[name]
  return true
}

/** 连续失败上限：超过就停止自动重试，等人工 /retry */
const MAX_CONSECUTIVE_FAILURES = 3

function scheduleRestart(name) {
  const s = services[name]
  if (restartTimers[name]) return
  s.failures += 1
  if (s.failures > MAX_CONSECUTIVE_FAILURES) {
    warn(name, `连续 ${MAX_CONSECUTIVE_FAILURES} 次失败，停止自动重试（需要人工 retry）`)
    return
  }
  const delay = Math.min(2000 * s.failures, 8000)   // 2s / 4s / 6s
  warn(name, `${delay / 1000} 秒后第 ${s.failures} 次重试（累计已重启 ${s.totalRestarts} 次）`)
  restartTimers[name] = setTimeout(async () => {
    delete restartTimers[name]
    s.totalRestarts += 1
    await startService(name)
  }, delay)
  restartTimers[name].unref()
}

// ─────────────── 对账（2026-11-18 新增，修"假就绪"的兜底） ───────────────
//
// ⚠️ 为什么需要一个单独的"对账"而不是全靠 exit 回调：
//    `child.on('exit')` 只在**托管自己起的那个壳**死时触发。三种情况下它靠不住：
//      ① epoch 被 `/retry` 抢先 +1（原 Bug #1 就是这么丢的服务）；
//      ② 壳僵死（进程在、端口没了）—— 根本不会有 exit 事件；
//      ③ 托管在"保留句柄"分支里认定 ready，其实端口早没了。
//    ⇒ 所以要有一个人**定期去问端口**，探不到就把它拉起来。
//
// ⚠️ 为什么要连续 N 次才动手：单次探不到可能只是一秒抖动（后端刚重启、模型还在载）。
//    直接重拉会和正在起来的后端打架。判据：连续 `RECONCILE_MISS_LIMIT` 次探不到。

const RECONCILE_EVERY_MS = 15000          // 15 秒一轮（比心跳 1 秒慢得多，别平白加负载）
const RECONCILE_MISS_LIMIT = 3            // 连续 3 轮探不到才动手（≈45 秒确认，排除抖动）
// ⚠️⚠️ 2026-12-05 修（方案第 1 块「防抖计数从服务列表统一初始化」）：
//    原来写死 `{ office: 0, memory: 0 }`，而 bili / douyin 也在 `services` 里被 reconcile 遍历。
//    后果不是"少个服务"那么轻 —— 是 **NaN 把防抖整个废掉**：
//      `reconcileMiss['bili'] += 1`  ⇒ undefined + 1 = NaN
//      `NaN < RECONCILE_MISS_LIMIT`  ⇒ **false**（NaN 跟任何数比较都是 false）
//      ⇒ "还没到 3 次，再看一轮"那个分支被直接跳过，**第一轮探不到就重拉**
//    bili 是可选的网络服务、抖动本来就多，这个 bug 会把它反复重启。
const reconcileMiss = {}
for (const name of Object.keys(services)) reconcileMiss[name] = 0

/**
 * 对账一轮：探每路的端口，探不到的累计次数，够了就重拉。
 *
 * ⚠️ 只处理"内存说 ready、端口探不到"和"根本没在起"这两种；`stopped` 一律不动
 *    （用户显式停的东西，不能自作主张拉起来 —— 架构 §2 第 4 条）。
 */
async function reconcileOnce() {
  for (const name of Object.keys(services)) {
    const s = services[name]
    // 显式停止 / 正在起 / 正在重试等待 ⇒ 不插手
    if (s.phase === 'stopped') { reconcileMiss[name] = 0; continue }
    if (s.phase === 'starting') { reconcileMiss[name] = 0; continue }
    if (restartTimers[name]) { reconcileMiss[name] = 0; continue }

    const r = await identify(PORTS[name], SERVICE_IDS[name], 800, { expectedRoot: DATA_ROOT }).catch(() => ({ state: 'unknown' }))
    if (r.state === 'ready') {
      // 探通了 ⇒ 把记账纠正回 ready（它可能是被 reconcile 自己拉起来的）
      if (s.phase !== 'ready') {
        s.phase = 'ready'
        s.readyAt = new Date().toISOString()
        s.lastError = ''
        info(name, `对账：端口 ${PORTS[name]} 探通了，状态纠正为 ready`)
      }
      reconcileMiss[name] = 0
      continue
    }

    reconcileMiss[name] += 1
    if (reconcileMiss[name] < RECONCILE_MISS_LIMIT) {
      warn(name, `对账：端口 ${PORTS[name]} 探不到（${reconcileMiss[name]}/${RECONCILE_MISS_LIMIT}），再看一轮`)
      continue
    }

    // ⭐ 够数了：这是"服务真的没了但托管还报 ready"那一档，必须真拉
    reconcileMiss[name] = 0
    // ⚠️⚠️ 2026-12-05 修（方案第 1 块「巡检遵守重试上限，不无条件清计数」）：
    //    原来这里写 `s.failures = 0`，注释说是"别让它撞进限流"。
    //    但那样做等于**把 reconcile 这条路上限流失效** —— 每 45 秒重拉一次、
    //    每次失败都被清零重来，`MAX_CONSECUTIVE_FAILURES` 对自动恢复永远不起作用，
    //    一个真坏的服务会被无限拉下去。
    //    ⇒ 不清了。语义本来就该是：拉一次失败就是一次连续失败（走 scheduleRestart 累加），
    //      成功则由 startServiceInner 里"确认健康后清零"那条（:452）负责归零。
    //      到 3 次停下等人 retry，这正是方案要求的"失败到上限后不死循环"。
    s.phase = 'failed'
    s.lastError = `对账发现端口 ${PORTS[name]} 连续 ${RECONCILE_MISS_LIMIT} 轮探不到（服务已不在，但状态还是 ready）`
    error(name, s.lastError)
    s.totalRestarts += 1
    await startService(name)
  }
}

// ─────────────── 整套启停 ───────────────

let ensuring = null
/** 幂等启动：并发调用共享同一次启动过程 */
function ensureRunning() {
  if (ensuring) return ensuring
  ensuring = (async () => {
    info('supervisor', `ensureRunning 开始（实例 ${INSTANCE_ID}）`)
    const jobs = [
      startService('office'),
      startService('memory'),
      // ⚠️ B 站挂了**不许**让整轮 ensureRunning rejects：它是可选能力，
      //    另两路才是开机必需。所以单独 catch 掉、只记一笔。
      startService('bili').catch((e) => {
        info('supervisor', `bili 起不来（不影响另两路）：${String((e && e.message) || e)}`)
      }),
    ]
    // ⚠️⚠️ 2026-12-05 改（修复方案第 6 块「抖音现在仅隔离：默认不让 supervisor 拉起」）：
    //    原来这里**无条件** startService('douyin') ⇒ 每次 ensureRunning 都会把抖音后端拉起来、
    //    常驻并被 reconcile 巡检，跟"默认隔离、业务搁置"的结论相反。
    //    现在受 `CONSOLE_ENABLE_DOUYIN` 控制，**默认不拉起**（不设就是关）。
    //    要开：设 CONSOLE_ENABLE_DOUYIN=1（或 true/yes/on）再启动托管。
    //    ⚠️ 只决定"要不要起这一路"；抖音自己的业务开关仍在它自己的 config 里，
    //       这里不碰用户的抖音配置和资料（方案要求）。
    if (douyinEnabled()) {
      jobs.push(startService('douyin').catch((e) => {
        info('supervisor', `douyin 起不来（不影响另两路）：${String((e && e.message) || e)}`)
      }))
    } else {
      // 显式标 stopped：让 reconcile 知道"这是关着的，别自作主张拉"（它本来也会跳过 stopped）
      services.douyin.phase = 'stopped'
      info('supervisor', 'douyin 未启用（CONSOLE_ENABLE_DOUYIN 未开），跳过')
    }
    await Promise.all(jobs)
    const snap = await snapshotAsync({ probe: true })
    info('supervisor', `ensureRunning 结束：office=${snap.services.office.phase} memory=${snap.services.memory.phase} bili=${snap.services.bili ? snap.services.bili.phase : 'n/a'} douyin=${snap.services.douyin ? snap.services.douyin.phase : 'n/a'}`)
    return snap
  })().finally(() => { ensuring = null })
  return ensuring
}

/**
 * 对账定时器（2026-11-18）。
 *
 * ⚠️ 为什么必须常驻跑：见 `reconcileOnce` 上面那段 —— exit 回调有三种情况靠不住，
 *    而"服务没了却报 ready"正是最坑人的一种（重启命令都会被挡回去）。
 * ⚠️ `unref()`：不挡进程退出。
 */
function startReconciler() {
  const t = setInterval(() => {
    reconcileOnce().catch((e) => warn('supervisor', `对账异常：${String((e && e.message) || e)}`))
  }, RECONCILE_EVERY_MS)
  if (t.unref) t.unref()
  return t
}

async function stopAll(reason = 'user') {
  info('supervisor', `停止整套服务（${reason}）`)
  const names = Object.keys(services)
  for (const name of names) {
    const s = services[name]
    // ⚠️ 先清挂着的自动重启定时器，否则它到点会把刚停掉的服务又拉起来（见 cancelScheduledRestart）
    cancelScheduledRestart(name)
    s.phase = 'stopped'
    s.epoch += 1                     // 作废这一轮迟到的 ready
  }
  // 并行复用 stopServiceQuietly：停壳并在未释放时清理后端进程树，确认端口释放
  const results = await Promise.all(names.map(async (name) => ({
    name,
    freed: await stopServiceQuietly(name, { timeoutMs: 5000 }),
  })))
  for (const { name, freed } of results) {
    if (!freed) warn('supervisor', `${name} 端口 ${PORTS[name]} 停服后仍未释放`)
  }
}

// ─────────────── HTTP 面 ───────────────

function json(res, code, obj) {
  const body = Buffer.from(JSON.stringify(obj), 'utf8')
  res.writeHead(code, { 'content-type': 'application/json; charset=utf-8', 'content-length': body.length })
  res.end(body)
}

async function readBody(req) {
  const chunks = []
  for await (const c of req) chunks.push(c)
  if (!chunks.length) return {}
  try { return JSON.parse(Buffer.concat(chunks).toString('utf8')) } catch { return {} }
}

const server = http.createServer(async (req, res) => {
  const url = new URL(req.url, `http://${req.headers.host || 'localhost'}`)
  const p = url.pathname
  const method = req.method

  try {
    if (p === '/health') {
      return json(res, 200, {
        ok: true,
        service: 'console-supervisor',
        instanceId: INSTANCE_ID,
        uptimeMs: Date.now() - startedAt,
        // ⚠️ 2026-11-18：这里也要探 —— `ensure.mjs` 的 `probe()` 和"已有实例在运行"那条判断
        //    都读 `/health`，回内存字段等于让它们也一起被假象骗（Bug #2 的另一条传播路径）。
        //    `/health` 是热门路径（每次拉起都问），但两路本地探测实测 ~5ms，可以接受。
        allReady: (await snapshotAsync({ probe: true })).allReady,
      })
    }

    // 状态：概览页、宿主插件都要这个
    // ⚠️⭐ 2026-11-18 修 Bug #2：**真探端口**再报，别把内存里的 phase 当事实。
    //    原来只回内存字段 ⇒ `/retry` 造出的假就绪会让 `tools/dev.mjs` 直接退出、
    //    连 `/ensure` 都不走，重启命令本身失效（实测撞过）。
    //    代价：每次 /status 多两路本地探测（各 800ms 上限，实测 ~5ms）—— 值得。
    if (p === '/status' && method === 'GET') {
      return json(res, 200, await snapshotAsync({ probe: true }))
    }

    // 确保启动（每个接入端启动时都调它，幂等）
    if (p === '/ensure' && (method === 'POST' || method === 'GET')) {
      const snap = await ensureRunning()
      return json(res, 200, snap)
    }

    // 单服务重试
    if (p === '/retry' && method === 'POST') {
      const { service } = await readBody(req)
      if (!services[service]) return json(res, 400, { ok: false, error: `未知服务：${service}` })
      const s = services[service]
      // ⚠️ 先清这一路挂着的自动重启定时器：手工 retry 就是"我要现在重启"，
      //    旧定时器到点再跑一次只会多一次无谓重启、还可能与这次打架。
      cancelScheduledRestart(service)
      s.epoch += 1                       // 作废旧轮
      s.failures = 0                     // 人工介入过：连续失败计数重新开始
      // ⚠️⚠️ 2026-11-19 修（实测撞到，害我以为改动生效了其实没有）：
      //    原来这里只 `epoch += 1` 就调 startService，而 startServiceInner 开头那条
      //    「我自己的壳还活着 + 端口 ready ⇒ 保留句柄」捷径会直接 return
      //    ⇒ **后端进程根本没换**。实测证据：调完 `/retry` 后 `/health` 的 uptimeMs
      //      从 4751587 涨到 4753608、pid 一直是 181116，托管日志写着「保留句柄」。
      //    后果很具体：**改了后端代码，`/retry` 之后以为生效了，其实跑的还是老的**。
      //    ⇒ 传 forceRestart:true：这一个是"重启"，不是"确认它在跑"。
      //    ⚠️ 只能走这一条路来传，别给 reconcile / scheduleRestart 传 ——
      //      它们的语义本来就是"确保在跑"（reconcile 每 15 秒一次，真重启会搅乱服务）。
      //
      // ⚠️ 顺带一个**测试依赖**：`tools/test-supervisor-stale.mjs` 的 ① 靠
      //    "`/retry` 之后 epoch 已作废、于是那个壳死时 exit 回调不把 phase 改 failed"
      //    来造"假就绪"现场。现在 /retry 会真把旧壳杀掉 —— 但那份测试**紧接着就自己
      //    再杀一次壳**，那时 `s.child` 已是新起的那一个，epoch 也对得上，现象不变。
      //    这两件事各自成立，不是巧合：一个是"重启要真重启"，一个是"探不到要如实报"。
      await startService(service, { forceRestart: true })
      // ⚠️ 2026-11-18：回**探过的**快照。人工 retry 之后最想知道的是"到底起没起来"，
      //    回内存字段等于把刚才那个假象原样还给他（这正是 Bug #1/#2 的表现）。
      //
      // ⭐ 计数要在**取快照之前**加：`snap` 里那份 `totalRestarts` 是当时读的，
      //    加在之后等于"界面上这个数永远慢一拍"（2026-11-19 反向验证抓到：
      //    重启明明成功了，回执里 totalRestarts 还是 0）。
      //    只有**真重启成功**才计数 —— 点了 retry 但没起起来不该记成一次重启
      //    （计数虚高会掩盖真问题）。
      const snap = await snapshotAsync({ probe: true })
      if (snap.services[service] && snap.services[service].phase === 'ready') {
        s.totalRestarts += 1
        snap.services[service].totalRestarts = s.totalRestarts
        info(service, `人工 /retry 后重启成功（累计重启 ${s.totalRestarts} 次）`)
      }
      return json(res, 200, snap)
    }

    // 整套停止
    if (p === '/stop' && method === 'POST') {
      await stopAll('api')
      return json(res, 200, snapshot())
    }

    // 日志（按序号续接）
    if (p === '/logs' && method === 'GET') {
      const sinceSeq = Number(url.searchParams.get('sinceSeq') || 0)
      const service = url.searchParams.get('service') || undefined
      const level = url.searchParams.get('level') || undefined
      const limit = Number(url.searchParams.get('limit') || 500)
      return json(res, 200, readLogs({ sinceSeq, service, level, limit }))
    }

    // 日志实时流（SSE，2026-11-18）
    //
    // ⭐ `?sinceSeq=` 传你手上最后一行的序号：连上的第一件事是把缓冲里**缺的那段**补给你，
    //    然后才是"有新日志才推"。这样断线续接和实时是同一条连接，不用先轮询再切。
    //
    // ⚠️ `/logs` 那条轮询**不能删**：SSE 断线期间的事件没人替你存着，
    //    重连时补缺口用的就是它（或者这条连接的 sinceSeq）。两条各管一半。
    //
    // ⚠️ 事件格式：`event: log` + `data: {一行 JSON}`；另外每 25 秒一行 `: ping` 注释，
    //    防止中间的代理/防火墙把空闲连接掐掉（EventSource 看不见注释，不影响解析）。
    if (p === '/logs/stream' && method === 'GET') {
      const service = url.searchParams.get('service') || null
      const level = url.searchParams.get('level') || null
      const fromSeq = Number(url.searchParams.get('sinceSeq') || 0)

      res.writeHead(200, {
        'content-type': 'text/event-stream; charset=utf-8',
        'cache-control': 'no-cache, no-transform',
        connection: 'keep-alive',
        // 关掉 nginx 之类的中转缓冲；本机直连时无所谓，留着无害
        'x-accel-buffering': 'no',
      })

      const send = (row) => {
        try { res.write(`event: log\ndata: ${JSON.stringify(row)}\n\n`) } catch { /* 客户端已经走了 */ }
      }

      // ① 先说清"我能给你的最老一条是几号" —— 前端据此判断它漏的那段还在不在缓冲里
      try {
        res.write(`event: hello\ndata: ${JSON.stringify({ lastSeq: currentSeq(), oldestSeq: oldestSeq(), sinceSeq: fromSeq })}\n\n`)
      } catch { /* 连上就断 */ }

      // ② 补缺口（只补缓冲里还留着的）
      for (const row of since(fromSeq)) {
        if (service && row.service !== service) continue
        if (level && row.level !== level) continue
        send(row)
      }

      // ③ 之后有新日志才推
      const off = subscribe({ service, level, fromSeq }, send)
      const ping = setInterval(() => {
        try { res.write(': ping\n\n') } catch { /* 已断 */ }
      }, 25_000)
      if (typeof ping.unref === 'function') ping.unref()

      const cleanup = () => {
        clearInterval(ping)
        off()
      }
      req.on('close', cleanup)
      req.on('aborted', cleanup)
      res.on('error', cleanup)
      return
    }

    // ── agent 注册表 ──
    if (p === '/agents' && method === 'GET') {
      return json(res, 200, { agents: Object.values(loadAgents()) })
    }

    // ── 抹掉一个 agent 身份卡（连带它的会话与绑定）──
    //
    // ⭐ 为什么要有这条（2026-11-18 实撞）：生产上出现两张"维护 Agent"卡
    //    （`the coding assistant` 与 `fish`）。老的从没被换掉，而控制面**没有删除接口**
    //    ⇒ 只能手改 JSON。手工改状态文件这件事本身就该避免：
    //      绕过乐观锁、绕过原子写、也没有回执可核。
    //
    // ⚠️ `force` 走 query 或 body 都认：`?force=1` 或 `{force:true}`。
    //    默认不带 ⇒ `removeAgent` 那边会因为"还有会话/绑定"而拒，并说清剩什么。
    if (p.startsWith('/agents/') && method === 'DELETE') {
      const rawId = decodeURIComponent(p.slice('/agents/'.length))
      if (!rawId) return json(res, 400, { ok: false, error: '要删哪个 agent？路径里带 id' })
      const body = await readBody(req).catch(() => ({}))
      const force = String(body.force ?? url.searchParams.get('force') ?? '') === 'true'
        || String(body.force ?? url.searchParams.get('force') ?? '') === '1'
      const { removeAgent } = await import('../shared/store.mjs')
      const r = removeAgent(rawId, { force })
      if (!r.ok) {
        // ⚠️ unknown-agent 用 404、id-required 用 400、has-live-state 用 409（冲突，不是参数错）
        const code = r.code === 'unknown-agent' ? 404 : (r.code === 'has-live-state' ? 409 : 400)
        return json(res, code, r)
      }
      info('supervisor', `已抹掉 agent「${r.removed}」（连带 ${r.sessions} 条会话、${r.bindings} 条绑定）`)
      return json(res, 200, r)
    }

    // ── 一屏看全：概览页要的东西（2026-11-18）──
    //
    // ⭐ 为什么要有这条（原来页面自己拼 5 个接口）：
    //    前端 `OverviewViewModel.RefreshAsync` 要同时打 `/status`、`/agents`、`/bindings`、
    //    办公室 `/health`、记忆库 `/health` —— 5 条请求、5 个失败分支、5 份"某个字段改了"
    //    的兼容负担。而且**失败时的降级逻辑写在前端**（哪个断了显示什么），
    //    那是最难测的一段代码：只能靠拔网线/停服务去试。
    //    ⇒ 收成一条：一次请求、一个形状、每个分块各自带 ok/error，**降级判断在后端**。
    //
    // ⚠️ 判据是"一个分块断了不影响别的分块"：
    //    记忆库挂了不该让概览页整页空白（agent 列表、绑定、控制面状态都还在）。
    //    所以每一块单独 try，出错就在那块里写 error，绝不整条 500。
    //
    // ⚠️ 只读：这条口不做任何写入/重试，纯看。
    if (p === '/overview' && method === 'GET') {
      // ⚠️ 2026-11-18：概览页也用探过的快照 —— 它正是用户每天第一眼看落地的那页，
      //    显示一个已经不存在的 ready 比显示 failed 更糟。
      const snap = await snapshotAsync({ probe: true })

      // agent ＋ 绑定 ＋ 会话数：本地文件，几乎不会失败
      let agents = []
      try {
        const map = loadAgents()
        // ⚠️⚠️ 2026-12-05 修（方案第 8 块点名的缺陷，线上真实复现）：
        //    原来 `new Map(bindings.map(b => [agentId, b]))` —— 同一个 agent 有多条绑定时
        //    **后一条覆盖前一条**，而字段又叫 `officeBinding`，于是会出现
        //    「officeBinding.purpose === 'maintenance'」这种自相矛盾的东西。
        //    实测：fish 名下同时有 office(v62) 和 maintenance(v2)，概览页显示的是 maintenance。
        //    ⇒ 按用途分组，**优先选 office**，找不到才退回任意一条，并把用途如实带出去。
        const binds = loadBindings()
        const officeBind = new Map()
        const anyBind = new Map()
        for (const b of binds) {
          const id = String(b.agentId)
          if (!anyBind.has(id)) anyBind.set(id, b)
          if ((b.purpose ?? 'office') === 'office') {
            // 同用途多条（历史脏数据）⇒ 取版本大的那条，跟"最新一次绑定"一致
            const prev = officeBind.get(id)
            if (!prev || Number(b.version) > Number(prev.version)) officeBind.set(id, b)
          }
        }
        const sessions = loadSessions()
        agents = Object.values(map).map((a) => {
          const id = String(a.id)
          const b = officeBind.get(id) || anyBind.get(id) || null
          return {
            id: a.id,
            // ⚠️ 2026-12-05 修（修复方案第 8 块「/overview 昵称用真实字段」）：
            //    agent 记录里**没有 displayName 这个键**（见 shared/store.mjs 的 upsertAgent，
            //    字段是 id/nick/model/hostName/wakeQueueDb/hosts/...）⇒ 原来这里恒为 undefined，
            //    JSON.stringify 会把它整个丢掉，概览返回的每个 agent 都缺昵称字段。
            //    ⇒ 读真实字段 nick；顺带保留 displayName 供老调用方兼容（同一个值）。
            displayName: (a.nick || a.id || ''),
            nick: a.nick || '',
            model: a.model ?? null,
            hosts: a.hosts ?? null,
            hostName: a.hostName ?? null,
            sessions: sessions.filter((s) => String(s.agentId) === id).length,
            // purpose 如实报，别用 `?? 'office'` 糊成 office（那会把维护绑定的真面目盖掉）
            officeBinding: b ? { sessionId: b.sessionId, version: b.version, purpose: b.purpose ?? 'office' } : null,
            // 维护绑定单独一格：调试时想确认"维护入口挂在哪"不用再去翻 bindings.json
            maintenanceBinding: (() => {
              const m = binds.find((x) => String(x.agentId) === id && (x.purpose ?? '') === 'maintenance')
              return m ? { sessionId: m.sessionId, version: m.version } : null
            })(),
          }
        })
      } catch (e) {
        return json(res, 200, {
          ok: false, code: 'agents-failed', error: String((e && e.message) || e),
          status: snap, agents: [], backends: null,
        })
      }

      // 两个后端的健康（各自独立，谁挂都不影响另一块）
      const probe = async (name) => {
        try {
          const r = await fetch(`http://${HOST}:${PORTS[name]}/health`, { signal: AbortSignal.timeout(1500) })
          const b = await r.json()
          // ⚠️ 只报"它自己怎么说"，不去解释成"好/坏"：这一个是存活探针，
          //    真正的业务健康度（库大小、沉降状态）在后面各自的页面上看。
          return { ok: !!b?.ok, service: b?.service ?? null, pid: b?.pid ?? null, dataRoot: b?.dataRoot ?? null }
        } catch (e) {
          return { ok: false, error: String((e && e.message) || e) }
        }
      }
      const [office, memory, bili, douyin] = await Promise.all([probe('office'), probe('memory'), probe('bili'), probe('douyin')])

      return json(res, 200, {
        ok: true,
        at: Date.now(),
        instanceId: INSTANCE_ID,
        dataRoot: DATA_ROOT,
        status: snap,
        agents,
        backends: { office, memory, bili, douyin },
        // ⚠️ 提示只报**已经确定的事实**，不猜原因（"可能是端口冲突"这种话不要写进来：
        //    概览页是每天第一眼看的东西，猜错一次就会让人去查错方向）。
        hints: [
          !snap.allReady ? '有服务没就绪（看 status.services 里各自的 lastError）' : null,
          !office.ok ? '办公室后端不可达' : null,
          !memory.ok ? '记忆库后端不可达' : null,
          // ⚠️ B 站与抖音都是**可选能力**：不在 `REQUIRED_SERVICES` 里，挂了不影响 allReady。
          !bili.ok ? 'B 站后端不可达（可选能力，不影响另两路）' : null,
          !douyin.ok ? '抖音后端不可达（可选能力，不影响另两路）' : null,
        ].filter(Boolean),
      })
    }
    if (p === '/agents' && method === 'POST') {
      const body = await readBody(req)
      // ⭐ 身份由宿主进程名推导（2026-11-17 用户定）：带了 hostName 就必须跟 id 对得上。
      //    ⚠️ 不带 hostName 的老调用（脚本、界面）放行 —— 它们不是"某个宿主里的 agent"。
      if (body.hostName) {
        const chk = assertIdMatchesHost(body.id, body.hostName)
        if (!chk.ok) return json(res, 403, { ok: false, code: 'identity-mismatch', error: chk.reason })
        body.id = chk.id
      }
      if (!body.id) return json(res, 400, { ok: false, error: 'id 必填' })
      // ⚠️⚠️ 2026-11-18 补：**id 格式必须验**（`isValidAgentId` 原来定义了但全项目没人调）。
      //    真事故：`the coding assistant` 带空格被当成合法 id 注册进来，成了幽灵卡 ——
      //    id 会变成记忆库的文件名和消息里的 source/to，带空格的 id 在那些地方都不成立。
      //    症状是"同一个我出现两张卡、都叫 维护 Agent"，而且删不掉（那时候还没有删除接口）。
      if (!isValidAgentId(body.id)) {
        return json(res, 400, {
          ok: false, code: 'invalid-agent-id',
          error: `agent id 不合法：${JSON.stringify(body.id)}（要求小写字母开头，含小写字母/数字/短横/下划线，≤48 位）`,
        })
      }
      const { upsertAgent } = await import('../shared/store.mjs')
      return json(res, 200, { ok: true, agent: upsertAgent(body) })
    }

    // ── 会话登记（宿主插件报上来，绑定只能指向登记过的会话）──
    if (p === '/sessions' && method === 'GET') {
      const agentId = url.searchParams.get('agentId')
      const all = loadSessions()
      return json(res, 200, { sessions: agentId ? all.filter((s) => s.agentId === agentId) : all })
    }
    if (p === '/sessions' && method === 'POST') {
      const body = await readBody(req)
      // ⭐ 同上：带了 hostName 就校验 id 与宿主一致（插件一定会带）
      if (body.hostName) {
        const chk = assertIdMatchesHost(body.agentId, body.hostName)
        if (!chk.ok) return json(res, 403, { ok: false, code: 'identity-mismatch', error: chk.reason })
        body.agentId = chk.id
      }
      if (!body.agentId || !body.sessionId) {
        return json(res, 400, { ok: false, error: 'agentId 与 sessionId 必填' })
      }
      // ⚠️ 2026-11-18 同 `/agents`：id 格式要验。这条是**注册身份的第二条路**
      //    （会话报到顺带建 agent），不验的话从这条路也能塞进带空格的 id。
      if (!isValidAgentId(body.agentId)) {
        return json(res, 400, {
          ok: false, code: 'invalid-agent-id',
          error: `agentId 不合法：${JSON.stringify(body.agentId)}（要求小写字母开头，含小写字母/数字/短横/下划线，≤48 位）`,
        })
      }
      // 会话报到顺带注册 agent（首次接入的 agent 不用先单独注册一遍）
      const { upsertAgent, registerSession } = await import('../shared/store.mjs')
      if (!getAgent(body.agentId)) upsertAgent({ id: body.agentId, nick: body.nick, model: body.model, host: body.host })
      const row = registerSession(body)
      return json(res, 200, { ok: true, session: row })
    }

    // ── 会话绑定 ──
    if (p === '/bindings' && method === 'GET') {
      return json(res, 200, { bindings: loadBindings() })
    }
    if (p === '/bindings' && method === 'POST') {
      const body = await readBody(req)
      const { agentId, purpose, sessionId, host, workspace, expectedVersion } = body
      if (!agentId || !purpose) return json(res, 400, { ok: false, error: 'agentId 与 purpose 必填' })
      if (!getAgent(agentId)) return json(res, 404, { ok: false, code: 'unknown-agent', error: `未注册的 agent：${agentId}` })
      // ⚠️ 绑定的会话必须是**这个 agent 登记过的**：绑定里的 sessionId 会被拿去
      //    当唤醒地址，指向一个不存在的会话 = 通知永远送不到，而且不报错。
      const { hasSession } = await import('../shared/store.mjs')
      if (sessionId && !hasSession(agentId, sessionId)) {
        return json(res, 404, {
          ok: false,
          code: 'unknown-session',
          error: `这个会话没有登记过：${sessionId}（先让宿主插件报到，或从已登记会话里选）`,
        })
      }
      const r = setBinding({ agentId, purpose, sessionId, host, workspace, expectedVersion })
      if (r.ok === false) return json(res, 409, { ok: false, ...r })
      return json(res, 200, { ok: true, binding: r.binding })
    }
    if (p === '/bindings' && method === 'DELETE') {
      const body = await readBody(req)
      const r = clearBinding(body)
      if (r.ok === false) return json(res, 409, { ok: false, ...r })
      return json(res, 200, r)
    }

    return json(res, 404, { ok: false, error: `没有这个接口：${method} ${p}` })
  } catch (e) {
    error('supervisor', `请求处理失败 ${method} ${p}：${String((e && e.message) || e)}`)
    return json(res, 500, { ok: false, error: String((e && e.message) || e) })
  }
})

// ─────────────── 启动 ───────────────

function onListening() {
  info('supervisor', `控制面已监听 ${HOST}:${PORTS.control}（实例 ${INSTANCE_ID}）`)
  writeJsonAtomic(FILES.instance, {
    instanceId: INSTANCE_ID,
    pid: process.pid,
    startedAt: new Date(startedAt).toISOString(),
    port: PORTS.control,
    dataRoot: DATA_ROOT,
  })
  ensureRunning().catch((e) => error('supervisor', `自动拉起失败：${e.message}`))
  // ⭐ 对账常驻（2026-11-18 修"假就绪"）：定期探端口，探不到就真拉起。
  //    没有它的话，`/retry` 留下的假 ready 会让服务永久消失而没人知道（见 reconcileOnce 注释）。
  startReconciler()
}

server.on('error', async (e) => {
  if (e.code !== 'EADDRINUSE') {
    error('supervisor', `监听失败：${e.message}`)
    process.exit(1)
  }
  // 已有实例：把控制权交给它，自己退出。
  // ⚠️ 这里要区分「对面的实例是好的」和「对面卡住了」——
  //    后者不能当成功，否则用户以为起来了其实什么都没在跑。
  try {
    const r = await fetch(`http://${HOST}:${PORTS.control}/health`, { signal: AbortSignal.timeout(2000) })
    const b = await r.json()
    if (b && b.service === 'console-supervisor') {
      process.stdout.write(`[supervisor] 已有实例在运行（${b.instanceId}），本进程退出\n`)
      process.exit(0)
    }
    process.stdout.write(`[supervisor] 端口 ${PORTS.control} 被别的程序占用，无法启动\n`)
    process.exit(3)
  } catch {
    process.stdout.write(`[supervisor] 端口 ${PORTS.control} 被占用且无响应（疑似僵死实例），请先结束它\n`)
    process.exit(3)
  }
})

server.listen(PORTS.control, HOST, onListening)

// 优雅退出：先收孩子，再关自己
for (const sig of ['SIGINT', 'SIGTERM']) {
  process.on(sig, async () => {
    info('supervisor', `收到 ${sig}，收尾`)
    flushForwardBuf()        // 退出前把各路残留的半行刷出去，别丢最后几行诊断
    await stopAll(sig)
    process.exit(0)
  })
}

// ⚠️ 正常退出（process.exit / 事件循环空）也要刷一次：
//    SIGINT/SIGTERM 覆盖不到这种路径，尾行会静默丢掉。
process.on('exit', () => { try { flushForwardBuf() } catch { /* 退出路径，尽力而为 */ } })
