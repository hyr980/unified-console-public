/**
 * 「测试默认只连隔离环境」这条决定的验收（2026-12-05，hajimi 经 dot 定）。
 *
 * 用户原话（原文）：
 *   「那 7 个脚本默认只连隔离环境，真实日用环境只能显式选择，不要往日用环境跑测试。」
 *
 * ⚠️⚠️ 这一套**绝对不能真跑那 8 个脚本**（它们会连后端、写数据，其中 test-codex-mcp-entry
 *    还会 POST 清空生产那张 codex 卡的 model）。所以判据全部落在两处：
 *   ① **纯函数**：`resolveTestTarget` / `assertTestTarget` 直接喂 env 对象进去验（注入，不读真环境）；
 *   ② **静态检查**：读那 8 个脚本的源码，证明生产端口的字面量**不再无条件生效**。
 *
 * 钉住的事（每条都能变红）：
 *   A. 不设环境变量 ⇒ 目标是隔离端口，**不是** 19395/8787/19391（这是整套设计的地基）
 *   B. 隔离档的数据根也跟着换（只换端口不换根＝会写生产库，2026-11-17 实撞过）
 *   C. 设 `CONSOLE_TEST_TARGET=live` ⇒ 才指向真实环境，且**必须打警告、警告里点名端口**
 *   D. 值写错（`Live`／`prod`／`1`）⇒ 报错，不猜
 *   E. 守卫：隔离档**拿到生产端口就连退**（改坏 TEST_PORTS 的唯一当场信号）
 *   F. 守卫：组内端口重复也拦
 *   G. 反向验证：证明"改动前那种写法"确实是生产端口 —— 从 git 里取 HEAD 的旧版本来比
 *   H. 静态检查：8 个脚本里生产端口的字面量不再是"无条件生效"
 *   I. 静态检查：那 8 个脚本都接了 TARGET（没有哪个漏改）
 *   J. 静态检查：必须 live 的那几个，缺 `CONSOLE_TEST_TARGET=live` 时会**跳过而不是硬跑**
 *
 * 跑法：node tools/test-test-env-guard.mjs（纯静态 + 纯函数，不起任何服务）
 */

import { readFileSync, existsSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import {
  resolveTestTarget, assertTestTarget, describePorts,
  TEST_PORTS, LIVE_PORTS, TARGET_ENV, MODE_ISOLATED, MODE_LIVE,
} from '../shared/test-ports.mjs'
import { KNOWN_DEFAULTS } from '../shared/hostproof-ports.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

const SRC = (rel) => readFileSync(join(REPO, rel), 'utf8')

/** 生产端口（这套测试要证明"它不该被无条件用到"） */
const PROD = { CONSOLE_PORT: 19395, OFFICE_PORT: 8787, MEM3_PORT: 19391, BILI_PORT: 19394 }

// ── 收警告用的注入出口（不往 stderr 打，避免噪音混进测试输出）──
function runTarget(env) {
  const errors = []
  const warns = []
  const exits = []
  const target = resolveTestTarget({ env, repoRoot: REPO })
  const r = assertTestTarget(target, {
    onError: (s) => errors.push(s),
    onWarn: (s) => warns.push(s),
    onExit: (c) => exits.push(c),
  })
  return { target, ...r, errText: errors.join(''), warnText: warns.join(''), exits }
}

// ══════════════════════════════════════════════════════════
// A. 默认（不设环境变量）⇒ 隔离
// ══════════════════════════════════════════════════════════
const def = runTarget({})
rec('⭐ A-a 不设任何环境变量 ⇒ 档位是 isolated', def.target.mode === MODE_ISOLATED, `mode=${def.target.mode}`)
rec('⭐⭐ A-b 不设环境变量 ⇒ 控制面**不是** 19395（这条就是"默认不碰生产"的判据）',
  Number(def.target.ports.CONSOLE_PORT) !== PROD.CONSOLE_PORT,
  `CONSOLE_PORT=${def.target.ports.CONSOLE_PORT}`)
rec('⭐⭐ A-c 不设环境变量 ⇒ 办公室不是 8787、记忆库不是 19391、B 站不是 19394',
  Number(def.target.ports.OFFICE_PORT) !== PROD.OFFICE_PORT
  && Number(def.target.ports.MEM3_PORT) !== PROD.MEM3_PORT
  && Number(def.target.ports.BILI_PORT) !== PROD.BILI_PORT,
  describePorts(def.target.ports))

rec('⭐ A-d 默认档的四个端口都是 TEST_PORTS 里的值（不是随机数、也不是碰巧不等于生产）',
  ['CONSOLE_PORT', 'OFFICE_PORT', 'MEM3_PORT', 'BILI_PORT'].every(
    (k) => Number(def.target.ports[k]) === Number(TEST_PORTS[k])),
  `期望 ${JSON.stringify(TEST_PORTS)} 实际 ${JSON.stringify(def.target.ports)}`)

rec('A-e 默认档**不打警告**（隔离是常态，常态不该刷屏）', def.warnText === '' && def.ok === true)

// ⚠️ 空串也当"没设"：`CONSOLE_TEST_TARGET=` 这种写法人是想清掉它，不该被当成 live
const emptyEnv = runTarget({ [TARGET_ENV]: '' })
rec('A-f 设成空串 ⇒ 仍然隔离（清空变量的人不该被当成 live）',
  emptyEnv.target.mode === MODE_ISOLATED && emptyEnv.ok === true, `mode=${emptyEnv.target.mode}`)

const isoExplicit = runTarget({ [TARGET_ENV]: 'isolated' })
rec('A-g 显式写 isolated ⇒ 也隔离（两种写法等价）',
  isoExplicit.target.mode === MODE_ISOLATED
  && Number(isoExplicit.target.ports.CONSOLE_PORT) === Number(TEST_PORTS.CONSOLE_PORT))

// ══════════════════════════════════════════════════════════
// B. 数据根也跟着换（只换端口不换根＝写生产库）
// ══════════════════════════════════════════════════════════
const prodRoot = join(REPO, 'data')
const isoRoot = def.target.dataRoot
rec('⭐⭐ B-a 隔离档的数据根**不在**仓库 data/ 下（只换端口不换根会静默写生产库）',
  resolve(isoRoot).toLowerCase() !== resolve(prodRoot).toLowerCase()
  && !resolve(isoRoot).toLowerCase().startsWith(resolve(prodRoot).toLowerCase() + '\\'),
  `隔离根=${isoRoot}`)
rec('⭐ B-b 给子进程的 env 里也带了 CONSOLE_DATA_ROOT（光给端口不给根是半个隔离）',
  String(def.target.spawnEnv.CONSOLE_DATA_ROOT || '') === isoRoot,
  `spawnEnv.CONSOLE_DATA_ROOT=${def.target.spawnEnv.CONSOLE_DATA_ROOT}`)
rec('⭐ B-c 记忆库的子进程 env 显式指了 MEM3_DATA_DIR / MEM3_DB（否则主库会回落到包内 data/）',
  String(def.target.spawnEnv.MEM3_DATA_DIR || '').startsWith(isoRoot)
  && String(def.target.spawnEnv.MEM3_DB || '').startsWith(isoRoot),
  `MEM3_DATA_DIR=${def.target.spawnEnv.MEM3_DATA_DIR}`)
rec('B-d 隔离档的子进程 env 关掉了 pidfile 与云同步（不许动生产 pidfile／不许推线上）',
  def.target.spawnEnv.MEM3_NO_PIDFILE === '1' && def.target.spawnEnv.MEM3_CLOUDSYNC_H === '0',
  `NO_PIDFILE=${def.target.spawnEnv.MEM3_NO_PIDFILE} CLOUDSYNC=${def.target.spawnEnv.MEM3_CLOUDSYNC_H}`)

const liveT = runTarget({ [TARGET_ENV]: 'live' })
rec('B-e live 档的数据根才是仓库 data/（有对照才说明上面那条不是恒真）',
  resolve(liveT.target.dataRoot).toLowerCase() === resolve(prodRoot).toLowerCase(),
  `live 根=${liveT.target.dataRoot}`)

// ══════════════════════════════════════════════════════════
// C. 显式 live ⇒ 指向真实环境，且必须警告
// ══════════════════════════════════════════════════════════
rec('⭐⭐ C-a 设 CONSOLE_TEST_TARGET=live ⇒ 档位才是 live', liveT.target.mode === MODE_LIVE,
  `mode=${liveT.target.mode}`)
rec('⭐⭐ C-b live 档的控制面是 19395、办公室 8787、记忆库 19391、B 站 19394（真·日用环境）',
  Number(liveT.target.ports.CONSOLE_PORT) === PROD.CONSOLE_PORT
  && Number(liveT.target.ports.OFFICE_PORT) === PROD.OFFICE_PORT
  && Number(liveT.target.ports.MEM3_PORT) === PROD.MEM3_PORT
  && Number(liveT.target.ports.BILI_PORT) === PROD.BILI_PORT,
  describePorts(liveT.target.ports))
rec('⭐⭐ C-c live 档**必须**打警告（显式选了也得留痕，不能静默跑）',
  liveT.warnText.length > 0 && /日用环境/.test(liveT.warnText),
  liveT.warnText.replace(/\s+/g, ' ').trim().slice(0, 100))
rec('⭐ C-d 警告里**点名端口**（人得能据此判断自己在对哪套跑）',
  /19395/.test(liveT.warnText) && /8787/.test(liveT.warnText) && /19391/.test(liveT.warnText),
  (liveT.warnText.match(/\d{4,5}/g) || []).join('/'))
rec('C-e 警告说清"写入会留下、不会回滚"（只说"注意"不算警告）',
  /留在那里|不会.*回滚/.test(liveT.warnText), '')
rec('C-f live 档**不退出**（它是显式选的，拦住反而是另一种不听话）',
  liveT.ok === true && liveT.exits.length === 0, `exits=${JSON.stringify(liveT.exits)}`)
rec('C-g live 档**不发**隔离档那条错误', liveT.errText === '')

// ⚠️ live 的端口值来自 shared/env.mjs 的 PORTS（不另抄一份）——
//    这条压的是"两处正本会漂"：如果有人在 test-ports.mjs 里硬写 19395，
//    shared/env.mjs 改默认值之后这里就跟不上了。
const ENV_SRC = SRC('shared/env.mjs')
const envDefault = Number((/control:\s*Number\(process\.env\.CONSOLE_PORT\s*\|\|\s*(\d+)\)/.exec(ENV_SRC) || [])[1])
rec('⭐ C-h live 档的端口取自 shared/env.mjs 的 PORTS（不是另抄一份数字）',
  envDefault === Number(LIVE_PORTS.CONSOLE_PORT),
  `env.mjs 默认=${envDefault} LIVE_PORTS=${LIVE_PORTS.CONSOLE_PORT}`)

// ══════════════════════════════════════════════════════════
// D. 值写错 ⇒ 报错，不猜
// ══════════════════════════════════════════════════════════
for (const bad of ['Live', 'LIVE ', 'prod', '1', 'yes', 'true', 'isolated2']) {
  let threw = null
  try { resolveTestTarget({ env: { [TARGET_ENV]: bad }, repoRoot: REPO }) } catch (e) { threw = e }
  // ⚠️ 'live' 大写／带空格是**同一个意思**，故意允许（人写成 LIVE 不该炸）；
  //    真正要拦的是 prod / 1 / yes 这种"看起来像又其实没说清"的值。
  const normalized = bad.trim().toLowerCase()
  if (normalized === 'live') {
    rec(`D ${JSON.stringify(bad)} ⇒ 归一化成 live（大小写/空格不该炸）`, threw === null, String(threw?.message || '').slice(0, 80))
  } else {
    rec(`⭐ D ${JSON.stringify(bad)} ⇒ 直接报错，不猜（猜错就是把测试放到生产上）`,
      threw !== null && new RegExp(TARGET_ENV).test(String(threw?.message || '')),
      String(threw?.message || '❌ 没报错').slice(0, 90))
  }
}

// ══════════════════════════════════════════════════════════
// E/F. 守卫：隔离档拿到生产端口 / 组内重复 ⇒ 连退
// ══════════════════════════════════════════════════════════
{
  // 模拟"有人把 TEST_PORTS 改成了生产号"，守卫必须当场拦住
  const dirty = { mode: MODE_ISOLATED, ports: { ...PROD, DOUYIN_PORT: 19396 }, dataRoot: isoRoot }
  const errs = []
  const exits = []
  const r = assertTestTarget(dirty, { onError: (s) => errs.push(s), onWarn: () => {}, onExit: (c) => exits.push(c) })
  const txt = errs.join('')
  rec('⭐⭐ E-a 守卫：隔离档里出现生产端口 ⇒ ok:false 且按 1 退出（不静默跑）',
    r.ok === false && exits.length === 1 && exits[0] === 1, `exits=${JSON.stringify(exits)}`)
  rec('⭐ E-b 守卫：报错正文点名撞的是哪个服务（19395＝控制面、8787＝办公室…）',
    /19395/.test(txt) && /控制面/.test(txt) && /19391/.test(txt),
    txt.replace(/\s+/g, ' ').trim().slice(0, 120))
  rec('E-c 守卫：报错指向改哪里（shared/test-ports.mjs）', /test-ports\.mjs/.test(txt))
}
{
  const dup = { mode: MODE_ISOLATED, ports: { ...TEST_PORTS, OFFICE_PORT: TEST_PORTS.CONSOLE_PORT }, dataRoot: isoRoot }
  const errs = []
  const exits = []
  const r = assertTestTarget(dup, { onError: (s) => errs.push(s), onWarn: () => {}, onExit: (c) => exits.push(c) })
  rec('⭐ F-a 守卫：组内两个服务抢同一个号 ⇒ 也拦（起了也必然失败）',
    r.ok === false && exits.length === 1 && new RegExp(String(TEST_PORTS.CONSOLE_PORT)).test(errs.join('')),
    errs.join('') .replace(/\s+/g, ' ').trim().slice(0, 100))
}
{
  // 正常的那两组必须**不被误伤**（否则守卫会变成天天拦人的障碍）
  const good = runTarget({})
  const goodLive = runTarget({ [TARGET_ENV]: 'live' })
  rec('F-b 守卫不误伤：隔离档与 live 档都放行（ok:true、不退出）',
    good.ok === true && goodLive.ok === true && good.exits.length === 0 && goodLive.exits.length === 0,
    `iso.exits=${JSON.stringify(good.exits)} live.exits=${JSON.stringify(goodLive.exits)}`)
}

// ⚠️ 端口自检：TEST_PORTS 自己也不许撞 KNOWN_DEFAULTS（跟 hostproof 那套同一份清单）
{
  const hits = Object.entries(TEST_PORTS).filter(([, p]) => KNOWN_DEFAULTS.some((k) => k.port === Number(p)))
  rec('F-c TEST_PORTS 与 KNOWN_DEFAULTS 零重合（新增服务时要登记清单，这条会替人盯住）',
    hits.length === 0, hits.length ? JSON.stringify(hits) : describePorts(TEST_PORTS))
  const hp = SRC('shared/hostproof-ports.mjs')
  const hpPorts = ['19370', '19371', '19372', '19373', '19374']
  rec('F-d TEST_PORTS 与 hostproof 那组（19370~19374）零重合 ⇒ 两套隔离实例可同时起',
    Object.values(TEST_PORTS).every((p) => !hpPorts.includes(String(p))) && /HOSTPROOF_PORTS/.test(hp),
    `TEST=${Object.values(TEST_PORTS).join('/')}`)
}

// ══════════════════════════════════════════════════════════
// G. 反向验证：改动前的硬编码确实是生产端口
// ══════════════════════════════════════════════════════════
//
// ⚠️ 这一组是"判据能区分正反"的证明：如果改动前那些脚本里根本没有生产端口，
//    那"改完不再连生产"就是句空话（本来就没连）。所以要从 git 的 HEAD 里取旧版本来看。
const EIGHT = [
  'tools/smoke-bili-im.mjs',
  'tools/test-tools-load.mjs',
  'tools/test-memory-call.mjs',
  'tools/test-switch-via-mcp.mjs',
  'tools/test-bili-console.mjs',
  'tools/test-codex-mcp-entry.mjs',
  'tools/test-memory-list-domain.mjs',
  'tools/test-desktop-emotion-live.mjs',
]

/**
 * 取某个文件在"本次改动之前"的版本，用来做反向验证。
 *
 * ⚠️⚠️ 2026-12-05 修：原来直接用 `HEAD:<rel>`，但那有个致命问题 ——
 *    **一旦把这批改动提交了，HEAD 就是新版**，反向验证立刻失效
 *    （实测：提交前 60/60，提交后 58/60，G 组两条红）。
 *    反向验证依赖"还能看到旧代码"，不能把工作区状态当默认。
 *
 * 现在的顺序（都能在提交后继续工作）：
 *   ① `GIT_BEFORE` 环境变量：显式指定一个提交，最可控（CI/手工都能用）
 *   ② 栈上每一个还**没改过这个文件**的提交：从 HEAD 往前找，第一个能取到
 *      "含旧写法"版本的提交 —— 提交后也仍然找得到（改动本身就在历史里）
 *   ③ 都找不到就返回 null，G 组按"取不到证据"处理，不假装通过
 */
function beforeVersion(rel, oldPatterns) {
  const tryShow = (rev) => {
    try {
      return execFileSync('git', ['show', `${rev}:${rel}`], { cwd: REPO, encoding: 'utf8', timeout: 20000 })
    } catch { return null }
  }
  // ① 显式指定
  const pin = String(process.env.GIT_BEFORE || '').trim()
  if (pin) {
    const v = tryShow(pin)
    if (v) return v
  }
  // ② 从 HEAD 往前找第一个"确实含旧写法"的版本（含 HEAD 自己：未提交时就是它）
  let revs = []
  try {
    revs = execFileSync('git', ['rev-list', '-n', '40', 'HEAD'], { cwd: REPO, encoding: 'utf8', timeout: 20000 })
      .split('\n').map((s) => s.trim()).filter(Boolean)
  } catch { revs = [] }
  for (const rev of revs) {
    const v = tryShow(rev)
    if (!v) continue
    // 只有"真的含旧写法"才用它 —— 否则拿到的是改后的版本，反验没意义
    if (oldPatterns.some((re) => re.test(v))) return v
  }
  return null
}

const haveGit = (() => { try { execFileSync('git', ['rev-parse', '--is-inside-work-tree'], { cwd: REPO, encoding: 'utf8', timeout: 10000 }); return true } catch { return false } })()

if (!haveGit) {
  rec('⚠️ G 组跳过：取不到 git（这一组是反向验证，缺它不算失败但少一层证据）', true, '无 git')
} else {
  // 改动前：每个脚本里"写死的生产端口字面量"长什么样
  const OLD_PATTERNS = [
    /CONSOLE_PORT:\s*'19395'/,
    /OFFICE_PORT:\s*'8787'/,
    /MEM3_PORT:\s*'19391'/,
    /BILI_PORT:\s*'19394'/,
    /CONST ?BILI_PORT ?= ?19394/,
    /127\.0\.0\.1:19395/,
    /127\.0\.0\.1:19391/,
  ]
  let oldHitsTotal = 0
  const oldDetail = []
  let missing = 0
  for (const rel of EIGHT) {
    const old = beforeVersion(rel, OLD_PATTERNS)
    if (old === null) { missing += 1; continue }
    const hits = OLD_PATTERNS.filter((re) => re.test(old))
    oldHitsTotal += hits.length
    if (hits.length) oldDetail.push(`${rel.split('/').pop()}(${hits.length})`)
  }
  rec('⭐⭐ G-a 反向：历史里这 8 个脚本**确实**写死了生产端口（证明改的是真问题）',
    oldHitsTotal >= 8,
    `共 ${oldHitsTotal} 处：${oldDetail.join(', ')}${missing ? `（${missing} 个取不到旧版）` : ''}`)

  // 挑一条最清楚的做逐字证据：test-tools-load 改前就是 CONSOLE_PORT: '19395'
  const oldLoad = beforeVersion('tools/test-tools-load.mjs', [/CONSOLE_PORT:\s*'19395'/]) || ''
  rec('⭐⭐ G-b 反向：改动前的 test-tools-load.mjs 里就有 `CONSOLE_PORT: \'19395\'`（逐字证据）',
    /CONSOLE_PORT:\s*'19395'/.test(oldLoad),
    (/.*CONSOLE_PORT.*/.exec(oldLoad) || [''])[0].trim())

  // ⚠️ 如果按改动前的值接出来，结果必须是"生产端口" —— 直接用旧字面量喂给同一个解析器
  const asOld = resolveTestTarget({ env: { [TARGET_ENV]: 'live' }, repoRoot: REPO })
  rec('⭐ G-c 改动前那种写法等价于现在的 live 档（同一组端口号）',
    Number(asOld.ports.CONSOLE_PORT) === 19395 && Number(asOld.ports.OFFICE_PORT) === 8787,
    describePorts(asOld.ports))
}

// ══════════════════════════════════════════════════════════
// H/I/J. 静态检查：8 个脚本的现状
// ══════════════════════════════════════════════════════════
const PROD_LITERAL = [
  /CONSOLE_PORT:\s*'19395'/,
  /OFFICE_PORT:\s*'8787'/,
  /MEM3_PORT:\s*'19391'/,
  /BILI_PORT:\s*'19394'/,
  /const\s+BILI_PORT\s*=\s*19394/,
  /127\.0\.0\.1:19395/,
  /127\.0\.0\.1:19391/,
  /CONSOLE_DATA_ROOT:\s*join\(REPO,\s*'data'\)/,
]

// H. 生产端口字面量不再无条件生效
for (const rel of EIGHT) {
  if (!existsSync(join(REPO, rel))) { rec(`H ${rel} 存在`, false, '文件没了'); continue }
  const src = SRC(rel)
  const hits = PROD_LITERAL.filter((re) => re.test(src)).map((re) => (src.match(re) || [''])[0])
  rec(`H ${rel.split('/').pop()}：生产端口字面量已清空（不再无条件连日用环境）`,
    hits.length === 0, hits.length ? `残留：${hits.join(' | ')}` : '干净')
}

// I. 每个脚本都接了 TARGET（漏改的那个会在这条变红）
//
// ⚠️ 判据分两种（不要一刀切，那会逼出假通过）：
//   · **spawn 型**（起一个 MCP/后端子进程）：必须同时用 `resolveTestTarget` 与 `TARGET.spawnEnv`
//     —— 后者保证"端口与数据根成对给"，只给端口是半个隔离。
//   · **直连型**（自己 fetch 后端，如桌面端那套）：没有子进程 env 可给，
//     必须用 `TARGET.ports` 与 `TARGET.dataRoot`（端口和数据根一样要跟着目标走）。
const SPAWN_TYPE = [
  'tools/smoke-bili-im.mjs',
  'tools/test-tools-load.mjs',
  'tools/test-memory-call.mjs',
  'tools/test-switch-via-mcp.mjs',
  'tools/test-bili-console.mjs',
  'tools/test-codex-mcp-entry.mjs',
  'tools/test-memory-list-domain.mjs',
]
for (const rel of SPAWN_TYPE) {
  const src = SRC(rel)
  const usesResolver = /resolveTestTarget\s*\(/.test(src)
  const usesSpawnEnv = /TARGET\.spawnEnv/.test(src)
  rec(`I ${rel.split('/').pop()}：接了统一机制（resolveTestTarget + TARGET.spawnEnv）`,
    usesResolver && usesSpawnEnv, `resolve=${usesResolver} spawnEnv=${usesSpawnEnv}`)
}
{
  const rel = 'tools/test-desktop-emotion-live.mjs'
  const src = SRC(rel)
  const usesResolver = /resolveTestTarget\s*\(/.test(src)
  const usesPorts = /TARGET\.ports\.MEM3_PORT/.test(src)
  const usesRoot = /TARGET\.dataRoot/.test(src)
  const noHardcoded = !/127\.0\.0\.1:19391/.test(src)
  rec(`I ${rel.split('/').pop()}：接了统一机制（直连型 ⇒ TARGET.ports + TARGET.dataRoot）`,
    usesResolver && usesPorts && usesRoot && noHardcoded,
    `resolve=${usesResolver} ports=${usesPorts} dataRoot=${usesRoot} 无硬编=${noHardcoded}`)
}

// J. 必须 live 的那三个：缺 live 时**跳过而不是硬跑**
const MUST_LIVE = [
  'tools/smoke-bili-im.mjs',
  'tools/test-codex-mcp-entry.mjs',
  'tools/test-desktop-emotion-live.mjs',
]
for (const rel of MUST_LIVE) {
  const src = SRC(rel)
  // 判据：① 明确 import 了 MODE_LIVE 与 TARGET_ENV；② 在非 live 时打印跳过并 exit(0)
  const importsMode = /MODE_LIVE/.test(src) && /TARGET_ENV/.test(src)
  const skipsEarly = /mode\s*!==\s*MODE_LIVE/.test(src) && /process\.exit\(0\)/.test(src)
  // ⚠️ 而且"跳过"必须在**任何写操作之前**：跳过那段得出现在第一次 POST/spawn 之前
  const skipAt = src.search(/mode\s*!==\s*MODE_LIVE/)
  const firstWrite = (() => {
    const cands = [
      src.search(/method:\s*'POST'/),
      src.search(/spawn\(process\.execPath/),
      src.search(/spawnSync\(/),
    ].filter((i) => i >= 0)
    return cands.length ? Math.min(...cands) : Number.MAX_SAFE_INTEGER
  })()
  rec(`⭐ J ${rel.split('/').pop()}：必须 live，且缺 live 时**在动手之前**就跳过`,
    importsMode && skipsEarly && skipAt >= 0 && skipAt < firstWrite,
    `skip@${skipAt} < 首个写/spawn@${firstWrite === Number.MAX_SAFE_INTEGER ? '无' : firstWrite}`)
}

// ⚠️ 隔离档的那几个必须**在隔离环境里自己造数据**，不许依赖生产库里有
{
  /** 去掉注释行之后再判（注释里提到旧的坏写法是**证据**，不该算成"还在这么干"） */
  const codeOnly = (src) => src.split(/\r?\n/)
    .filter((l) => { const t = l.trim(); return t && !t.startsWith('//') && !t.startsWith('*') && !t.startsWith('/*') })
    .join('\n')

  const listSrc = SRC('tools/test-memory-list-domain.mjs')
  rec('⭐ K-a test-memory-list-domain 改成自己造数据（不再靠"生产库里恰好有交接"）',
    /workspace:\s*WS/.test(codeOnly(listSrc)),
    /workspace:\s*WS/.test(codeOnly(listSrc)) ? '有 workspace:WS 写入' : '没找到自造数据')

  const callCode = codeOnly(SRC('tools/test-memory-call.mjs'))
  rec('⭐ K-b test-memory-call 不再硬读生产里某条 id（1000360）—— 只算代码，注释里提旧写法是证据',
    !/id:\s*1000360/.test(callCode), /1000360/.test(callCode) ? '代码里仍在硬读生产 id' : '代码里已无')
  rec('K-c test-memory-call 自己写一条当判据', /workspace:\s*WS/.test(callCode))
}

// ⚠️ guard 自身也在被 guard：本文件不许把那 8 个脚本 spawn 起来跑
{
  const selfSrc = readFileSync(fileURLToPath(import.meta.url), 'utf8')
  const runsThem = /spawn\w*\(\s*process\.execPath,\s*\[[^\]]*(smoke-bili-im|test-codex-mcp-entry|test-bili-console)/.test(selfSrc)
  rec('⭐ L 本套自己**没有**真跑那几个脚本（它们会连后端／写数据）', !runsThem, '')
}

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
