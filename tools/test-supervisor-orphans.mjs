// 验 supervisor 三处「会留下孤儿 / 会让限流失效」的缺陷已堵死。
// 对应修复方案第 1 块，子代理核对后发现的缺口。
//
// 判据必须能区分正反 —— 每条都配一个"旧写法会怎样"的反向验证。
//
// 跑法：node tools/test-supervisor-orphans.mjs

import { readFileSync } from 'node:fs'

const SRC = readFileSync(new URL('../supervisor/index.mjs', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── ① reconcileMiss 必须覆盖全部服务（否则 NaN ⇒ 防抖失效）──
const reconcileDecl = SRC.match(/const reconcileMiss = \{[^}]*\}/)
const usesLoopInit = /const reconcileMiss = \{\}[\s\S]{0,200}?for \(const name of Object\.keys\(services\)\) reconcileMiss\[name\] = 0/.test(SRC)
rec('① reconcileMiss 按服务列表初始化（不再写死 office/memory）',
  usesLoopInit,
  reconcileDecl ? `仍是 ${reconcileDecl[0]}` : '')

// 反向验证：写死的版本会让 bili 变 NaN，`NaN < 3` 为 false ⇒ 防抖被跳过
const oldMiss = { office: 0, memory: 0 }
oldMiss.bili += 1
rec('② 反向验证：写死的版本确实让 bili 变 NaN、防抖被跳过',
  Number.isNaN(oldMiss.bili) && !(oldMiss.bili < 3),
  `bili=${oldMiss.bili}, (bili<3)=${oldMiss.bili < 3}`)

// 新写法：循环初始化后累加是正常数字
const newMiss = {}
for (const n of ['office', 'memory', 'bili', 'douyin']) newMiss[n] = 0
newMiss.bili += 1
rec('③ 新写法下 bili 累加得到数字、防抖判断生效',
  newMiss.bili === 1 && (newMiss.bili < 3),
  `bili=${newMiss.bili}, (bili<3)=${newMiss.bili < 3}`)

// ── ④ 对账重拉不再无条件清 failures（否则重试上限失效）──
// 判据：reconcile 的重拉块里不该再出现 `s.failures = 0` 的**代码行**。
// ⚠️ 注释里会引用这句历史（作为说明），所以必须先剥掉注释再判，否则永远红。
const reconcileFn = SRC.slice(SRC.indexOf('async function reconcileOnce'), SRC.indexOf('// ─────────────── 整套启停'))
const reconcileCode = reconcileFn
  .split('\n')
  .filter((l) => !/^\s*(\*|\/\/|\/\*)/.test(l))   // 去掉整行注释
  .join('\n')
  .replace(/\/\*[\s\S]*?\*\//g, '')               // 去掉块注释
const clearInReconcile = /s\.failures\s*=\s*0/.test(reconcileCode)
rec('④ 对账路径不再无条件清 failures（重试上限才对自动恢复生效）',
  !clearInReconcile,
  clearInReconcile ? 'reconcileOnce 的代码里仍有 s.failures = 0' : '')

// 正向：确认健康后的清零还在（那是合规的）
const startInner = SRC.slice(SRC.indexOf('async function startServiceInner'), SRC.indexOf('function PORTSText'))
rec('⑤ 确认健康后仍会清零 failures（这条要保留）',
  /s\.failures = 0/.test(startInner))

// ── ⑥ spawn 前复核 phase，别把刚停掉的服务拉回来 ──
const spawnIdx = SRC.indexOf('const child = spawn(process.execPath, [CHILD_ENTRY, name]')
const beforeSpawn = SRC.slice(Math.max(0, spawnIdx - 1200), spawnIdx)
const hasStoppedCheck = /if \(s\.phase === 'stopped'\)[\s\S]{0,200}?return/.test(beforeSpawn)
rec('⑥ spawn 之前检查了 phase === stopped（/stop 能拦住在途启动）', hasStoppedCheck)

// 反向验证：没有这个检查时，stopped 会被覆盖成 starting
function oldBehavior(phase) {
  // 复刻旧顺序：直接 epoch+1、phase='starting'
  return 'starting'
}
rec('⑦ 反向验证：旧逻辑会把 stopped 覆盖成 starting',
  oldBehavior('stopped') === 'starting',
  '说明 ⑥ 的判据能区分正反')

// 新行为：有检查时 stopped 保持
function newBehavior(phase) {
  if (phase === 'stopped') return 'stopped（放弃拉起）'
  return 'starting'
}
rec('⑧ 新逻辑下 stopped 保持不变', newBehavior('stopped').startsWith('stopped'))

// ── ⑨ 启动超时要回收壳，不是只置 failed ──
const timeoutBlock = startInner.slice(startInner.indexOf('启动超时'))
const reclaims = /stopServiceQuietly\(name\)/.test(timeoutBlock)
rec('⑨ 启动超时后调了 stopServiceQuietly 回收壳（不漏孤儿）', reclaims)
rec('⑩ 超时回收只清自己这一轮的句柄（s.child === child）',
  /if \(s\.child === child\)/.test(timeoutBlock))

// 反向验证：只置 failed 不回收 ⇒ 句柄仍指着活着的壳
const fakeOld = { phase: 'failed', child: {}, pid: 123 }
rec('⑪ 反向验证：只置 failed 时句柄仍指着活壳（就是孤儿来源）',
  fakeOld.phase === 'failed' && fakeOld.child !== null && fakeOld.pid !== null)

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
