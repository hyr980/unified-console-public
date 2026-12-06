// 子进程监护壳：替托管进程看着一个后端。
//
// ⚠️ 它解决的具体问题（对应架构 §2 第 4 条）：
//   托管进程异常死掉时，两个后端可能变成孤儿继续占着端口，下一次启动就会撞端口。
//   ⇒ 壳盯托管进程的**实例号**，连续 10 次对不上就收掉后端。
//
// ⚠️⚠️ 2026-11-17 实测（这一节推翻了本文件原来那句"宽限 30 秒"）：
//   本机（DSH 的 pwsh）把每条命令放进一个 Job Object，父进程没了就按 job 清整棵树。
//   实测三种配置：
//     · 托管 → 壳（pipe）→ 后端（inherit）：托管一死，**1 秒内三个进程全没**
//     · 壳 detached + 后端 pipe：同上
//     · 纯 detached + 文件日志（不接管道）：子进程能活过父的正常退出
//   前两种里壳**一行"失联"日志都来不及写** ⇒ 不是我的 10 次判定在收，
//   是 job 层面把整棵树清了。这恰好就是架构要的「Job Object 兜底」，
//   只是它不是我在代码里实现的，是运行环境给的。
//   ⇒ 本文件这套实例号判定因此是**双保险**：正常情况下轮不到它。
//     留着的理由：托管若被移到 job 之外、或换到非 Job 环境部署，它就是唯一兜底。
//
// ⚠️⚠️ 另一个真事故（已修，别改回去）：原来用
//   `process.stdout.write(...)` 往托管方向打日志。托管是用 `stdio:'pipe'` 起壳的，
//   托管一死这个管道就断 ⇒ 壳第一次 write 抛 EPIPE ⇒ 壳当场退出、连带后端。
//   ⇒ 四条修法：
//     ① stdout 写全部包 try（emit），写不出去就静默；
//     ② stdout/stderr 挂 'error' 兜底；
//     ③ 后端用 'pipe' 不用 'inherit'（inherit 会把壳的管道句柄复制给后端）；
//     ④ 壳自己的诊断写文件：`<DATA_ROOT>/control/logs/child-<service>.log`。
//
// ⚠️ 真正必须成立的是另一件事：**关 Agent 不能连带杀掉托管**。
//   那条靠 tools/dev.mjs 和宿主插件用 `detached:true` 起托管来保证 —— 见那两处注释。
//   壳这里不 detached（跟着托管一个 job 走是想要的：托管死就一起清，不留孤儿）。

import { spawn } from 'node:child_process'
import { appendFileSync, mkdirSync } from 'node:fs'
import { join } from 'node:path'
import { PORTS, HOST, DATA_ROOT, backendEnv, BACKEND } from '../shared/env.mjs'

const service = process.argv[2]
if (!service) {
  // ⚠️ 这里也不能用 process.stderr.write 之后 exit —— 只在参数错这种"根本没法跑"的
  //    场合用，退出码足够表达。真正跑起来以后一律不碰 stdio。
  process.exit(2)
}

/** 壳自己的诊断日志：写文件，不走 stdout */
const CHILD_LOG = join(DATA_ROOT, 'control', 'logs', `child-${service}.log`)
function note(msg) {
  try {
    mkdirSync(join(DATA_ROOT, 'control', 'logs'), { recursive: true })
    appendFileSync(CHILD_LOG, `${new Date().toISOString()} ${msg}\n`, 'utf8')
  } catch { /* 日志写不了也不能让壳死 */ }
}

// ⚠️ 兜底：stdout/stderr 任何一次写失败都不许把进程带走
for (const s of [process.stdout, process.stderr]) {
  try { s.on('error', () => { /* 管道断了就断了，壳不需要说话 */ }) } catch { /* 没有这个方法 */ }
}

const instanceId = process.env.CONSOLE_INSTANCE_ID || ''
const backend = BACKEND[service]
const env = { ...process.env, ...backendEnv(service) }
// 别把"壳"的身份漏给后端：后端只认自己的变量
delete env.CONSOLE_INSTANCE_ID
delete env.CONSOLE_ROLE

// ⚠️⚠️ 2026-11-17 实测结论（推翻本文件原来那句"宽限 30 秒"）：
//   本机（DSH 的 pwsh）把每条命令放进一个 Job Object，命令结束/进程被杀时
//   按 job 清整棵树。实测三种配置：
//     · 托管 → 壳（pipe）→ 后端（inherit）  ：托管一死，**1 秒内三个进程全没**
//     · 壳 detached + 后端 pipe             ：同上
//     · 纯 detached + 文件日志（无管道）      ：子进程活过父的正常退出
//   前两种里壳**一行"失联"日志都来不及写** —— 说明不是我的 10 次判定在收，
//   是 job 层面整棵树被清掉。
//   ⇒ 这不算缺陷，反而正是架构要的「Job Object 给托管异常退出提供清理兜底」：
//     托管死了就不留孤儿。所以本文件那套实例号判定是**双保险**，
//     正常情况下轮不到它（job 先清掉了）。留着它的理由是：
//     如果哪天托管被移到 job 之外（或换非 Job 环境部署），它就是唯一兜底。
//   ⇒ 真正必须成立的是另一件事：**关 Agent 不能连带杀掉托管**。
//     那条靠 tools/dev.mjs 与宿主插件用 detached 起托管来保证，见那两处注释。
const t0 = Date.now()
const child = spawn(process.execPath, [backend], {
  // ⚠️ 不用 lastIndexOf('\\') 切目录：那是给 Windows 写的死写法。
  //    改成先取目录名再 resolve，跨平台也对。
  cwd: join(backend, '..'),
  env,
  // ⚠️ 'pipe' 而不是 'inherit'：inherit 会把壳的 stdout 句柄复制给后端，
  //    管道一断后端自己也跟着 EPIPE。'pipe' 之后由壳转发，壳这边有 try 兜底。
  stdio: ['ignore', 'pipe', 'pipe'],
  windowsHide: true,
})

/** 往壳自己的 stdout 写一行，写不出去就算了（托管没了以后这条管道是断的） */
function emit(line) {
  try { process.stdout.write(line) } catch { /* 管道断了：静默 */ }
}

function forward(buf, level) {
  const text = buf.toString('utf8')
  forwardBuf += text
  const lines = forwardBuf.split(/\r?\n/)
  forwardBuf = lines.pop() || ''
  for (const line of lines) {
    if (!line.trim()) continue
    emit(`${level === 'error' ? 'ERR ' : ''}${line}\n`)
  }
}
let forwardBuf = ''
child.stdout.on('data', (b) => forward(b))
child.stderr.on('data', (b) => forward(b, 'error'))

child.on('exit', (code, signal) => {
  note(`后端退出 code=${code} signal=${signal} 存活 ${Date.now() - t0}ms`)
  // 后端自己退了，壳没有存在的意义；退出码原样带给托管进程
  process.exit(code === null ? 1 : code)
})

child.on('error', (e) => {
  note(`起不来：${String((e && e.message) || e)}`)
  process.exit(1)
})

// ── 盯托管进程 ────────────────────────────────────────
const POLL_MS = 3000
const MAX_MISSES = 10
let misses = 0
let stopped = false

async function checkSupervisor() {
  if (stopped) return
  try {
    const r = await fetch(`http://${HOST}:${PORTS.control}/health`, {
      signal: AbortSignal.timeout(1500),
    })
    const b = await r.json()
    const same = b && b.instanceId === instanceId
    if (same) { misses = 0; return }
    misses += 1
    note(`托管实例号不符（对面=${b && b.instanceId}，我=${instanceId}）${misses}/${MAX_MISSES}`)
  } catch (e) {
    misses += 1
    note(`联系不上托管（${String((e && e.message) || e)}）${misses}/${MAX_MISSES}`)
  }
  if (misses >= MAX_MISSES) {
    note(`托管已失联 ${MAX_MISSES} 次 ⇒ 收掉后端 ${service}`)
    stopped = true
    try { child.kill() } catch { /* 已经退了 */ }
    setTimeout(() => process.exit(0), 1500).unref()
  }
}

const timer = setInterval(checkSupervisor, POLL_MS)
timer.unref()

// 壳自己被要求退出（托管正常停止时发的）⇒ 连同后端一起走
for (const sig of ['SIGTERM', 'SIGINT']) {
  process.on(sig, () => {
    stopped = true
    note(`收到 ${sig}，收掉后端`)
    try { child.kill() } catch { /* ignore */ }
    setTimeout(() => process.exit(0), 800).unref()
  })
}

note(`已起 后端pid=${child.pid} instance=${instanceId}`)

