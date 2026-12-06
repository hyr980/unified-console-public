// 压「桌面端每个调用的期限」这条判据（`desktop/Services/ControlApiClient.cs`）。
//
// ⚠️ 为什么要单独一套（2026-12-05 修的真缺陷）：
//   原来 `BuildClient` 里写死 `Timeout = 12 秒`，那是这个 HttpClient **所有请求的总期限**；
//   而 `EnsureAsync` 里那句 `CancelAfter(45 秒)` 建的是 linked CTS —— 链接源只能让超时**更短**，
//   压不过 HttpClient.Timeout ⇒ 45 秒形同虚设，/ensure 12 秒就被掐。
//   可后端等就绪的上限是 25 秒（supervisor/index.mjs:468）、shared/ensure.mjs 默认 40 秒
//   ⇒ 必被截断：界面报「启动失败」时后端其实正在起。
//
// ⭐ 判据必须三段，少一段就会说谎：
//   ① 现状：HttpClient 不再自带会掐死长请求的总超时；
//   ② 现状：/ensure、/stop、/retry 各自的期限都够（对着后端真实上限算的，不是拍的）；
//   ③ 反向验证：**旧的 12 秒配置确实小于后端 25 秒上限** ——
//      只验 ① ② 会放过"哪天有人把常量又改回 12，但注释还写着 60"这种情况；
//      ③ 是把旧缺陷本身算一遍，证明这套检查的判据能分出正反。
//
// ⚠️ 这是静态源码检查，不跑 WiX/不依赖 dotnet：它读的是同一份 .cs 正本。
//    真正的编译验证另跑：
//      dotnet build desktop/UnifiedConsole.Desktop.csproj -c Debug -p:OutputPath='D:\DSH-data\temp\build-timeout\'
//
// 跑法：node tools/test-desktop-timeout.mjs

import { readFileSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..')
const CS = join(ROOT, 'desktop', 'Services', 'ControlApiClient.cs')
const SUPERVISOR = join(ROOT, 'supervisor', 'index.mjs')
const ENSURE_MJS = join(ROOT, 'shared', 'ensure.mjs')

const src = readFileSync(CS, 'utf8')
const supervisorSrc = readFileSync(SUPERVISOR, 'utf8')
const ensureSrc = readFileSync(ENSURE_MJS, 'utf8')

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

/** 从源码里抠出 `Xxx = TimeSpan.FromSeconds(N)` 的 N；找不到返回 null */
function constSeconds(name) {
  const re = new RegExp(`${name}\\s*=\\s*TimeSpan\\.FromSeconds\\(\\s*(\\d+(?:\\.\\d+)?)\\s*\\)`)
  const m = src.match(re)
  return m ? Number(m[1]) : null
}

/** 把整段声明从源码里抠出来（只匹配到分号，够用） */
function decl(name) {
  const re = new RegExp(`private static(?: readonly)?\\s+\\w+(?:<[^>]+>)?\\s+${name}\\s*=\\s*[^;]+;`)
  const m = src.match(re)
  return m ? m[0] : null
}

// ─────────── ① HttpClient 本身不再设会掐死长请求的总超时 ───────────
{
  const build = (src.match(/private static HttpClient BuildClient[\s\S]*?\n    \};/) || [''])[0]
  const hasInfinite = /Timeout\s*=\s*(System\.Threading\.)?Timeout\.InfiniteTimeSpan/.test(build)
  const hasNumericTimeout = /Timeout\s*=\s*TimeSpan\.From/.test(build)
  rec('①-a BuildClient 用 InfiniteTimeSpan 作总超时（不再自带期限）', hasInfinite && !hasNumericTimeout,
    hasInfinite ? (hasNumericTimeout ? '同时还有一条 TimeSpan.From ⇒ 会被它掐' : 'ok') : '没找到 InfiniteTimeSpan')

  // 旧配置必须真的不在了：`TimeSpan.FromSeconds(12)` 不能再当 HttpClient.Timeout 用。
  // ⚠️ 必须带词边界：`ReadTimeout = TimeSpan.FromSeconds(12)` 里含子串 `Timeout = ...`，
  //    不加 lookbehind 会把「普通读的 12 秒」误判成「客户端总超时 12 秒」（第一版就踩了）。
  rec('①-b 源码里没有 `Timeout = TimeSpan.FromSeconds(12)` 这种总超时（12 秒那处已移除）',
    !/(?<![A-Za-z])Timeout\s*=\s*TimeSpan\.FromSeconds\(\s*12\s*\)/.test(src), '')
}

// ─────────── ② 各调用自己的期限够用（对着后端真实上限算） ───────────
{
  // 后端等就绪上限：从 supervisor/index.mjs 里读，别在测试里抄死一个 25000
  const mSuper = supervisorSrc.match(/timeoutMs:\s*25000/)
  const superSec = mSuper ? 25 : null
  rec('②-a 后端等就绪上限确实是 25 秒（supervisor/index.mjs 里的正本）', superSec === 25,
    superSec === 25 ? '找到 timeoutMs: 25000' : '没找到 timeoutMs: 25000，源码可能变了')

  const mEnsureDefault = ensureSrc.match(/ensureSupervisor\(\{\s*timeoutMs\s*=\s*(\d+)/)
  const ensureDefaultSec = mEnsureDefault ? Number(mEnsureDefault[1]) / 1000 : null
  rec('②-b shared/ensure.mjs 默认 40 秒（另一条启动路径的期限，认一下）', ensureDefaultSec === 40,
    ensureDefaultSec === null ? '没找到' : `${ensureDefaultSec}s`)

  const ensureSec = constSeconds('EnsureTimeout')
  rec('②-c /ensure 期限 >= 60 秒（> 后端 25 秒上限 + 余量，也 > 40 秒另一条路径）',
    ensureSec !== null && ensureSec >= 60 && ensureSec > 25 && (ensureDefaultSec === null || ensureSec > ensureDefaultSec),
    ensureSec === null ? '没找到 EnsureTimeout' : `${ensureSec}s`)

  // /stop 后端最坏 5s + 8s = 13s（index.mjs:743 与 321 两处 timeoutMs）
  const stopHard = /stopServiceQuietly\(name, \{\s*timeoutMs:\s*5000\s*\}\)/.test(supervisorSrc)
    && /timeoutMs:\s*8000/.test(supervisorSrc)
  rec('②-d 后端 /stop 最坏 5s + 8s = 13s（源码里那两处 timeoutMs 认一下）', stopHard, '')
  const stopSec = constSeconds('StopTimeout')
  rec('②-e /stop 期限 >= 30 秒（> 13 秒最坏耗时 + 余量）', stopSec !== null && stopSec >= 30 && stopSec > 13,
    stopSec === null ? '没找到 StopTimeout' : `${stopSec}s`)

  // /retry 走 forceRestart：先停（默认 15s + 兜底 8s）+ 再起（等就绪 25s）≈ 48s
  const retrySec = constSeconds('RetryTimeout')
  rec('②-f /retry 期限 >= 60 秒（它会真的重启服务并等就绪）', retrySec !== null && retrySec >= 60,
    retrySec === null ? '没找到 RetryTimeout' : `${retrySec}s`)

  const readSec = constSeconds('ReadTimeout')
  rec('②-g 普通读仍保留短期限 12 秒（status/logs/bindings 不该被拖长）', readSec === 12,
    readSec === null ? '没找到 ReadTimeout' : `${readSec}s`)
}

// ─────────── ③ 反向验证：旧配置确实小于后端上限（判据能分出正反） ───────────
{
  const OLD_DESKTOP_SEC = 12 // 改之前 BuildClient 里那个写死的值（本文件头注释里记着出处）
  const SUPER_CAP_SEC = 25   // supervisor/index.mjs:468 timeoutMs: 25000

  rec('③-a 反向：旧的桌面端 12 秒 < 后端 25 秒上限 ⇒ 旧配置必被截断（这是原缺陷）',
    OLD_DESKTOP_SEC < SUPER_CAP_SEC, `${OLD_DESKTOP_SEC}s < ${SUPER_CAP_SEC}s`)

  // 关键：新值必须真的翻过来了，否则 ③-a 只是算了个数
  const ensureSec = constSeconds('EnsureTimeout')
  rec('③-b 反向对照：新 /ensure 期限 >= 后端上限（同一套判据，旧值红、新值绿）',
    ensureSec !== null && ensureSec >= SUPER_CAP_SEC && !(ensureSec < SUPER_CAP_SEC),
    ensureSec === null ? '没找到 EnsureTimeout' : `${ensureSec}s >= ${SUPER_CAP_SEC}s`)

  // 旧写法「链接源 CancelAfter(45) 但客户端 12 秒」必须已经拆掉：
  // 现在 EnsureAsync 里不该再自己 CancelAfter（期限统一在 PostAsync 建）。
  // ⚠️ 先剥掉注释再判：源码注释里就写着「这里不再自己 CancelAfter」，
  //    直接对原文匹配会把这句说明当成代码命中（第一版就踩了）。
  // ⚠️ 还要先吃掉行尾的 `\r`：源码是 CRLF，而 `.*$` 里的 `.` 不匹配 `\r`
  //    ⇒ 不去 `\r` 的话注释根本剥不掉，第二版又踩了一次。
  const ensureBody = (src.match(/public async Task<ApiCallResult<SupervisorStatus>> EnsureAsync[\s\S]*?\n    \}/) || [''])[0]
  const ensureCodeOnly = ensureBody
    .replace(/\r/g, '')
    .split('\n')
    .map((l) => l.replace(/\/\/.*$/, ''))
    .join('\n')
  rec('③-c EnsureAsync 代码里不再自己 CancelAfter（期限只在 WithDeadline 一处正本）',
    ensureBody.length > 0 && !/CancelAfter/.test(ensureCodeOnly), ensureBody.length ? '' : '没找到 EnsureAsync')
}

// ─────────── ④ 取消能力没丢（改动的核心约束之一） ───────────
{
  const withDeadline = decl('WithDeadline') || (src.match(/private static CancellationTokenSource WithDeadline[\s\S]*?\n    \}/) || [''])[0]
  rec('④-a WithDeadline 用 CreateLinkedTokenSource（外部 ct 仍能取消）',
    /CreateLinkedTokenSource\(ct\)/.test(withDeadline), withDeadline ? '' : '没找到 WithDeadline')

  rec('④-b 期限用 CancelAfter 挂在链接源上，不是靠 HttpClient.Timeout',
    /cts\.CancelAfter\(timeout\)/.test(withDeadline), '')

  // 三个底层请求都改成了「期限参数 + 外部 ct」的双参数形态
  for (const [name, re] of [
    ['GetAsync', /private async Task<ApiCallResult<T>> GetAsync<T>\(string path, TimeSpan timeout, CancellationToken ct\)/],
    ['PostAsync', /private async Task<ApiCallResult<T>> PostAsync<T>\(string path, object body, TimeSpan timeout, CancellationToken ct\)/],
    ['SendMutationAsync', /private async Task<ApiCallResult<BindingMutationResponse>> SendMutationAsync\(\s*HttpMethod method,\s*string path,\s*object body,\s*TimeSpan timeout,\s*CancellationToken ct\s*\)/],
  ]) {
    rec(`④-c ${name} 签名带 (TimeSpan timeout, CancellationToken ct)`, re.test(src), '')
  }

  // 外部取消必须能被区分出来（不是一律报"超时"）
  rec('④-d 取消/超时分开报错（看的是哪个 CTS 被标记，不是异常类型）',
    /if \(ct\.IsCancellationRequested\) return "请求已取消"/.test(src)
    && /deadlineCts\.IsCancellationRequested/.test(src), '')
}

// ─────────── ⑤ 没有别处依赖那个 12 秒 ───────────
{
  // BackendProcessHost 的关窗路径自己给了 2 秒 CTS ⇒ 它本来就不靠 12 秒兜底，
  // 改完仍然是 2 秒（它比任何一个新期限都短，语义不变）。
  const host = readFileSync(join(ROOT, 'desktop', 'Services', 'BackendProcessHost.cs'), 'utf8')
  rec('⑤-a BackendProcessHost 关窗仍自带 2 秒 CTS（不依赖客户端总超时）',
    /CancellationTokenSource\(TimeSpan\.FromSeconds\(2\)\)/.test(host)
    && /StopAllAsync\(cts\.Token\)/.test(host), '')
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
