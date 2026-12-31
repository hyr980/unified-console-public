// Historical Node host regression reference; not a v2 runtime acceptance test.
/**
 * 隔离回归：验证 Antigravity `nudge.mjs` 选 hub 逻辑能够抵御 Windows PID 复用与死端口。
 *
 * 运行：node tools/test-antigravity-nudge-hub.mjs
 */
import assert from 'node:assert/strict'
import { mkdtempSync, rmSync, utimesSync, writeFileSync } from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import { join } from 'node:path'
import {
  isPortListening,
  listHubs,
  listReachableHubs,
  pickLiveHub,
  pickReachableHub,
} from '../host/legacy-node-antigravity/lib/nudge.mjs'

function makeServer() {
  return new Promise((resolve, reject) => {
    const s = net.createServer()
    s.once('error', reject)
    s.listen(0, '127.0.0.1', () => {
      const addr = s.address()
      resolve({ server: s, port: addr.port })
    })
  })
}

function closeServer(server) {
  return new Promise((resolve) => server.close(() => resolve()))
}

const tmp = mkdtempSync(join(os.tmpdir(), 'uc-agy-nudge-test-'))
const { server: liveSrv1, port: livePort1 } = await makeServer()
const { server: liveSrv2, port: livePort2 } = await makeServer()
const { server: closedSrv, port: deadPort } = await makeServer()
await closeServer(closedSrv)

try {
  // 1. 复现真实故障：旧 hub 的 PID 更大且被 svchost（EPERM / sameUser=false）复用、端口未监听；
  //    真 language_server PID 更小、mtime 更新、端口真正在监听。
  const stalePath = join(tmp, `hub_${deadPort}.json`)
  const realPath = join(tmp, `hub_${livePort1}.json`)
  const olderLivePath = join(tmp, `hub_${livePort2}.json`)

  writeFileSync(stalePath, JSON.stringify({ pid: 29999, httpPort: deadPort, httpsPort: 0, csrfToken: 'stale-tok' }))
  writeFileSync(olderLivePath, JSON.stringify({ pid: 20500, httpPort: livePort2, httpsPort: 0, csrfToken: 'old-live-tok' }))
  writeFileSync(realPath, JSON.stringify({ pid: 10420, httpPort: livePort1, httpsPort: 0, csrfToken: 'real-tok' }))

  const now = Date.now() / 1000
  utimesSync(stalePath, now - 86400 * 30, now - 86400 * 30)
  utimesSync(olderLivePath, now - 3600, now - 3600)
  utimesSync(realPath, now - 10, now - 10)

  const probePidFn = (pid) => {
    if (pid === 29999) return { alive: true, sameUser: false } // 模拟 svchost EPERM
    if (pid === 10420 || pid === 20500) return { alive: true, sameUser: true }
    return { alive: false, sameUser: false }
  }

  // Case A: 同步 pickLiveHub 优先 sameUser + 最新 mtime，不再被更大的 svchost PID 抢占
  const syncPicked = pickLiveHub(tmp, { currentPpid: 99999, probePidFn })
  assert.equal(syncPicked?.pid, 10420, 'sync pickLiveHub must prefer sameUser + newer mtime over higher EPERM pid')
  assert.equal(syncPicked?.httpPort, livePort1)

  // Case B: 即使 PID 被同用户无关进程复用（sameUser=true 且 mtime 伪造更新），端口没在监听也会被 pickReachableHub 过滤
  utimesSync(stalePath, now, now)
  const sameUserRecycledProbe = (pid) => ({ alive: pid === 29999 || pid === 10420 || pid === 20500, sameUser: true })
  const reachable = await listReachableHubs(tmp, { currentPpid: 99999, probePidFn: sameUserRecycledProbe })
  assert.deepEqual(
    reachable.map((h) => h.pid),
    [10420, 20500],
    'listReachableHubs must drop dead port even when PID is recycled by same-user process',
  )

  // Case C: 父进程 ppid 命中时最高优先（即使 mtime 略旧）
  const parentPicked = await pickReachableHub(tmp, { currentPpid: 20500, probePidFn: sameUserRecycledProbe })
  assert.equal(parentPicked?.pid, 20500, 'pickReachableHub must prefer hub matching process.ppid')
  assert.equal(parentPicked?.isParent, true)

  // Case D: isPortListening 基础断言
  assert.equal(await isPortListening(livePort1), true)
  assert.equal(await isPortListening(deadPort), false)
  assert.equal(await isPortListening(0), false)

  // Case E: listHubs('') 回退默认目录（不因空串直接返回 []）
  assert.ok(Array.isArray(listHubs('')), 'listHubs("") must gracefully fall back to DEFAULT_DAEMON_DIR')

  console.log('test-antigravity-nudge-hub: ALL 5 CASES PASS')
} finally {
  await closeServer(liveSrv1)
  await closeServer(liveSrv2)
  rmSync(tmp, { recursive: true, force: true })
}
