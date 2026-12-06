/**
 * 隔离后端的启动器：测试要「连隔离环境」，那就得有人把隔离环境**起起来**。
 *
 * ⚠️ 为什么需要它（2026-12-05）：
 *   脚本从"写死生产端口"改成"默认连隔离端口"之后，隔离端口上没人监听 ——
 *   测试会全红，而红的原因是"环境没起"，不是"代码坏了"。
 *   更糟的替代方案是"我起个假的糊过去"：那等于把验收变成自证自话。
 *   ⇒ 这一层只负责**照生产同样的入口起真后端**（同一个 `server.mjs`／`index.mjs`），
 *     只是端口和数据根换成隔离那一套。判据仍是各后端自己的 `/health` 自报 `service`。
 *
 * ⚠️ 三条纪律（都是踩过的坑）：
 *   ① **数据根必须显式给**：2026-11-17 实撞过"端口连隔离、数据读写生产 `data/`"——
 *      只换端口不换根，测试会静默改真库。所以这里每个服务都显式给目录。
 *   ② **别碰生产的 pidfile**：记忆库后端的目录里有一份 `.backend.pid`，
 *      生产实例靠它判活。实验实例必须 `MEM3_NO_PIDFILE=1`（否则会覆盖它，
 *      下次重启被判成 port-mismatch，后端起不来）。
 *   ③ **关掉云同步**：记忆库默认会挂 GitHub 推送（`MEM3_CLOUDSYNC_H`），
 *      测试实例推一次就是把测试数据推到线上私库 —— 显式设 0。
 *
 * ⚠️ 纯启动逻辑，**不做任何断言**：断言在各自的 test-*.mjs 里（这样"起不来"和"判据不成立"
 *    在报错里能分开）。
 */

import { spawn } from 'node:child_process'
import { mkdirSync } from 'node:fs'
import { randomBytes } from 'node:crypto'
import { join } from 'node:path'
import { SERVICE_IDS } from './env.mjs'

/**
 * 造一条测试用的内部凭条（办公室那道「经控制面进来的才放行」的门要它）。
 *
 * ⚠️ 为什么要**两边一致**：办公室后端拿它校验（`OFFICE_INTERNAL_TOKEN`），
 *    MCP 拿它出示（`CONSOLE_INTERNAL_TOKEN`）。不一致就会被判成 'stale' 回 401；
 *    两边都不给则退回"必须先挂 SSE"的老门，工具调用直接被拒
 *    （实测报「没连着就不能调工具」—— 那看起来像功能坏了，其实是没凭条）。
 * ⚠️ 这只是**测试进程内的随机串**，不落盘、不进生产的 internal.token。
 */
export function makeInternalToken() {
  return randomBytes(32).toString('hex')
}

/** 各后端入口（相对仓库根）—— 跟 `shared/env.mjs` 的 BACKEND 同一套文件，不另开一份 */
const ENTRIES = {
  memory: { rel: join('backend', 'memory', 'service', 'index.mjs'), cwd: join('backend', 'memory', 'service') },
  office: { rel: join('backend', 'office', 'server.js'), cwd: join('backend', 'office') },
  bili: { rel: join('backend', 'bili', 'server.mjs'), cwd: join('backend', 'bili') },
}

/** 健康检查路径（三个后端都是 /health，且都自报 service） */
const HEALTH_PATH = '/health'

/**
 * 给某个后端准备好的**完整环境变量**（纯函数，测试可以直接验它）。
 *
 * @param {'memory'|'office'|'bili'} service
 * @param {object} o
 * @param {Record<string, number|string>} o.ports 端口组（TEST_PORTS 那一份）
 * @param {string} o.dataRoot 隔离数据根
 * @param {string} [o.internalToken] 办公室的内部凭条（不给我就起一个"没凭条"的实例）
 * @returns {Record<string,string>}
 */
export function backendEnvFor(service, { ports, dataRoot, internalToken }) {
  const base = {
    CONSOLE_DATA_ROOT: dataRoot,
    // ⚠️ 不继承宿主的 MCP 身份：后端不需要，留着只会让子进程误以为自己是个 agent
  }
  if (service === 'memory') {
    const memDir = join(dataRoot, 'memory')
    return {
      ...base,
      MEM3_PORT: String(ports.MEM3_PORT),
      MEM3_HOST: '127.0.0.1',
      MEM3_DATA_DIR: memDir,
      // ⚠️ 主库和交接库都要**显式**指到隔离目录。只给 MEM3_DATA_DIR 时主库仍会回落到包内
      //    `backend/memory/data/mem.db`（paths.mjs 的 dbPath 先看 MEM3_DB），
      //    结果是"交接库在隔离目录、主库在包内"—— 两边都不是生产，但也不是同一份数据。
      MEM3_DB: join(memDir, 'mem.db'),
      MEM3_DB_HANDOVER: join(memDir, 'handover.db'),
      // 见文件头第②③条
      MEM3_NO_PIDFILE: '1',
      MEM3_CLOUDSYNC_H: '0',
    }
  }
  if (service === 'office') {
    return {
      ...base,
      OFFICE_PORT: String(ports.OFFICE_PORT),
      OFFICE_DATA_DIR: join(dataRoot, 'office'),
      // ⚠️ 没有凭条时办公室会退回"必须先挂 SSE 才许调工具"那道老门（实测报「没连着就不能调工具」）。
      //    测试要验的是工具能不能调通，所以显式给一条凭条，并把同一条交给 MCP。
      ...(internalToken ? { OFFICE_INTERNAL_TOKEN: internalToken } : {}),
    }
  }
  if (service === 'bili') {
    return {
      ...base,
      BILI_PORT: String(ports.BILI_PORT),
      // ⚠️ 隔离实例**没有**登录态（凭据在生产的 data/bili 下，这里故意不借）：
      //    验"要登录才行的口会不会如实报错"靠这个，验"真账号数据"必须 live。
      BILI_DATA_DIR: join(dataRoot, 'bili'),
    }
  }
  throw new Error(`未知服务：${service}`)
}

/** 这个服务在哪个端口上（纯函数） */
export function portOf(service, ports) {
  if (service === 'memory') return Number(ports.MEM3_PORT)
  if (service === 'office') return Number(ports.OFFICE_PORT)
  if (service === 'bili') return Number(ports.BILI_PORT)
  throw new Error(`未知服务：${service}`)
}

/** 探一次：端口上应答的**是不是**我们那个服务（认 service 字段，不认"端口能连"） */
async function probeOnce(service, port, timeoutMs = 1200) {
  try {
    const r = await fetch(`http://127.0.0.1:${port}${HEALTH_PATH}`, { signal: AbortSignal.timeout(timeoutMs) })
    if (!r.ok) return null
    const b = await r.json().catch(() => null)
    if (!b) return null
    const want = SERVICE_IDS[service]
    // ⚠️ 只认自报的 service：端口上可能是上一轮残留的别的东西，那不能当作"起来了"
    return b.service === want ? b : null
  } catch {
    return null
  }
}

/**
 * 起一个隔离后端，等到它 `/health` 自报 `service` 为止。
 *
 * @returns {Promise<{ok:boolean, service:string, port:number, pid?:number, error?:string, stop:()=>void}>}
 *   失败也回 `{ok:false, error}` 而不抛 —— 调用方要能把"环境没起来"跟"判据不成立"分开报。
 */
export async function startBackend(service, {
  ports, dataRoot, internalToken, cwdRepo, timeoutMs = 90000, onLog,
} = {}) {
  const entry = ENTRIES[service]
  if (!entry) throw new Error(`未知服务：${service}`)
  if (!ports || !dataRoot || !cwdRepo) throw new Error('startBackend 需要 ports / dataRoot / cwdRepo')

  const port = portOf(service, ports)

  // 已经在跑（例如上一套测试刚起过、或者人手动起着隔离实例）⇒ 直接复用，不重复起
  const alive = await probeOnce(service, port)
  if (alive) {
    if (onLog) onLog(`（${service} 已在 ${port} 上跑着，复用）`)
    return { ok: true, service, port, reused: true, stop: () => {} }
  }

  mkdirSync(dataRoot, { recursive: true })

  let errBuf = ''
  let child
  try {
    child = spawn(process.execPath, [join(cwdRepo, entry.rel)], {
      cwd: join(cwdRepo, entry.cwd),
      env: { ...process.env, ...backendEnvFor(service, { ports, dataRoot, internalToken }) },
      // ⚠️ stdin 给 ignore：记忆库后端有"父死子亡"（认 stdin 管道 EOF），
      //    但那是给托管用的；测试要的是**自己显式收**，别让它跟着谁退出。
      stdio: ['ignore', 'ignore', 'pipe'],
      windowsHide: true,
    })
  } catch (e) {
    return { ok: false, service, port, error: `起不来：${String((e && e.message) || e)}`, stop: () => {} }
  }

  child.stderr.on('data', (d) => {
    errBuf += d.toString()
    // 只留尾巴，别把几百行日志攒在内存里
    if (errBuf.length > 4000) errBuf = errBuf.slice(-4000)
  })

  const stop = () => { try { child.kill() } catch { /* 已经死了 */ } }

  const deadline = Date.now() + timeoutMs
  for (;;) {
    await new Promise((r) => setTimeout(r, 300))
    const h = await probeOnce(service, port)
    if (h) return { ok: true, service, port, pid: child.pid, stop }
    if (child.exitCode !== null) {
      stop()
      return {
        ok: false, service, port,
        error: `${service} 起来就退了（exit ${child.exitCode}）。stderr 尾巴：${errBuf.trim().slice(-800) || '(空)'}`,
        stop,
      }
    }
    if (Date.now() > deadline) {
      stop()
      return {
        ok: false, service, port,
        error: `${service} 在 ${timeoutMs}ms 内没应答 /health（端口 ${port}）。stderr 尾巴：${errBuf.trim().slice(-800) || '(空)'}`,
        stop,
      }
    }
  }
}

/**
 * 起一组隔离后端（按需），并在本进程退出时收掉自己起的那几个。
 *
 * @param {object} o
 * @param {Array<'memory'|'office'|'bili'>} o.services 需要哪些
 * @param {Record<string, number|string>} o.ports 端口组（来自 `resolveTestTarget(...).ports`）
 * @param {string} o.dataRoot 隔离数据根（来自 `resolveTestTarget(...).dataRoot`）
 * @param {string} o.repoRoot 仓库根
 * @param {string} [o.internalToken] 办公室内部凭条
 * @param {(s:string)=>void} [o.log] 打日志（默认不打）
 * @returns {Promise<{ok:boolean, started:Array, errors:string[], stopAll:()=>void}>}
 */
export async function ensureStack({ services, ports, dataRoot, repoRoot, internalToken, log }) {
  const started = []
  const errors = []
  let stopAllDone = false
  const stopAll = () => {
    if (stopAllDone) return
    stopAllDone = true
    for (const s of started) { try { s.stop() } catch { /* ignore */ } }
  }
  // 退出兜底：忘了收也不能把后端留在那儿（⚠️ 这里只收**自己起的**，复用的那份不动）
  process.once('exit', stopAll)
  process.once('SIGINT', () => { stopAll(); process.exit(130) })

  for (const service of services) {
    const r = await startBackend(service, {
      ports, dataRoot, internalToken, cwdRepo: repoRoot, onLog: log,
    })
    if (!r.ok) errors.push(r.error)
    else started.push(r)
  }
  return { ok: errors.length === 0, started, errors, stopAll }
}
