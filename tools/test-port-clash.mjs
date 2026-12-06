/**
 * hostproof 端口组不许撞默认值 —— 正反都验。
 *
 * 为什么要有这一套：审查报告抓到的两个硬碰（`CONSOLE_PORT` 撞抖音默认 19396、
 * `BILI_PORT` 撞插件门牌号 19397）**原来没有任何东西能发现** ——
 * 端口写死在 `tools/hostproof.mjs` 里，是"启动时 EADDRINUSE 才炸"的那种缺陷，
 * 而且炸在现场看着像"服务坏了"，不像"号选错了"。
 *
 * ⚠️ 这套**不启动任何服务、不读写那个数据根**：只 import 纯数据模块 + 读源码文本核对。
 *    跑法：node tools/test-port-clash.mjs
 */

import { readFileSync } from 'node:fs'
import { fileURLToPath } from 'node:url'
import {
  HOSTPROOF_PORTS, KNOWN_DEFAULTS, findClashes, findDuplicates, assertNoClash,
} from '../shared/hostproof-ports.mjs'

const SRC = (rel) => readFileSync(fileURLToPath(new URL(rel, import.meta.url)), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

const KEYS = ['CONSOLE_PORT', 'OFFICE_PORT', 'MEM3_PORT', 'BILI_PORT', 'DOUYIN_PORT']

// ── ① 新端口组本身：五个键都在、都是整数、组内不重复 ──
rec('① 端口组五个键齐全（含 DOUYIN_PORT）',
  KEYS.every((k) => Number.isInteger(HOSTPROOF_PORTS[k])),
  KEYS.map((k) => `${k}=${HOSTPROOF_PORTS[k]}`).join(' '))

rec('② 组内没有两个键抢同一个号', findDuplicates(HOSTPROOF_PORTS).length === 0,
  JSON.stringify(findDuplicates(HOSTPROOF_PORTS)))

// ── ② 正向：与已知默认值零重合 ──
const clashes = findClashes(HOSTPROOF_PORTS)
rec('③ 五个端口与已知默认值零重合', clashes.length === 0,
  clashes.length ? JSON.stringify(clashes) : `${Object.values(HOSTPROOF_PORTS).join(' / ')} 都不在 KNOWN 清单里`)

// ── ③ 正向：跟真正的源码默认值也对得上（不只信自己那份清单）──
// ⚠️ 这一步是关键：KNOWN_DEFAULTS 是手抄的，可能抄错或过期。
//    所以直接从源码里把默认值抠出来比，防"清单说没撞、源码其实撞了"。
const ENV_SRC = SRC('../shared/env.mjs')
const srcDefaults = {}
for (const [key, svc] of [['CONSOLE_PORT', 'control'], ['OFFICE_PORT', 'office'], ['MEM3_PORT', 'memory'], ['BILI_PORT', 'bili'], ['DOUYIN_PORT', 'douyin']]) {
  const m = new RegExp(`${svc}:\\s*Number\\(process\\.env\\.${key}\\s*\\|\\|\\s*(\\d+)\\)`).exec(ENV_SRC)
  srcDefaults[key] = m ? Number(m[1]) : null
}
rec('④ 能从 shared/env.mjs 抠出五个默认端口（抠不到 ⇒ 下面几条等于没验）',
  Object.values(srcDefaults).every(Number.isInteger),
  JSON.stringify(srcDefaults))

const srcHit = KEYS.filter((k) => srcDefaults[k] !== null && Object.values(HOSTPROOF_PORTS).includes(srcDefaults[k]))
rec('⑤ 新端口没有一个等于 shared/env.mjs 里的默认值', srcHit.length === 0,
  srcHit.length ? `撞了：${srcHit.map((k) => `${k}默认${srcDefaults[k]}`).join(', ')}` : '')

// 插件门牌号（19397）与两个 Agent 回调端口单独核 —— 它们不在 env.mjs 里
const PLUGIN_SRC = SRC('../host/plugin/lib/index.js')
const pluginPort = Number((/^\s*port:\s*(\d+),/m.exec(PLUGIN_SRC) || [])[1])
rec('⑥ 能从 host/plugin/lib/index.js 抠出插件门牌号默认值', Number.isInteger(pluginPort), `port=${pluginPort}`)
rec('⑦ 新端口没有占用插件门牌号', !Object.values(HOSTPROOF_PORTS).includes(pluginPort),
  pluginPort ? `门牌号=${pluginPort}` : '没抠到')

const AGY_SRC = SRC('../host/antigravity/lib/config.mjs')
const CODEX_SRC = SRC('../host/codex/lib/codex-config.mjs')
const cbPorts = [
  Number((/callbackPort:\s*(\d+),/.exec(AGY_SRC) || [])[1]),
  Number((/callbackPort:\s*(\d+),/.exec(CODEX_SRC) || [])[1]),
]
rec('⑧ 新端口没有占用两个 Agent 的回调端口', cbPorts.every((p) => !Object.values(HOSTPROOF_PORTS).includes(p)),
  `回调端口=${cbPorts.join(' / ')}`)

// ── ④ 反向验证：旧的那组确实会撞 —— 这是"判据能区分正反"的证明 ──
const OLD_GROUP = {
  CONSOLE_PORT: 19396, OFFICE_PORT: 19399, MEM3_PORT: 19398, BILI_PORT: 19397, DOUYIN_PORT: 19396,
}
const oldClashes = findClashes(OLD_GROUP)
rec('⑨ 反向：旧组（19396/19399/19398/19397）判得出来撞了', oldClashes.length >= 2,
  oldClashes.map((c) => `${c.key}=${c.port}`).join(' '))

const oldHitConsole = oldClashes.find((c) => c.key === 'CONSOLE_PORT')
rec('⑩ 反向：旧 CONSOLE_PORT=19396 撞的正是抖音默认端口',
  Boolean(oldHitConsole) && oldHitConsole.clashesWith.some((k) => /抖音/.test(k.name)),
  oldHitConsole ? oldHitConsole.clashesWith.map((k) => k.name).join('、') : '没判出来')

const oldHitBili = oldClashes.find((c) => c.key === 'BILI_PORT')
rec('⑪ 反向：旧 BILI_PORT=19397 撞的正是插件门牌号',
  Boolean(oldHitBili) && oldHitBili.clashesWith.some((k) => /门牌号/.test(k.name)),
  oldHitBili ? oldHitBili.clashesWith.map((k) => k.name).join('、') : '没判出来')

// 反向再验一层：直接对源码里抠出来的抖音默认值比一次（不靠清单的名字）
rec('⑫ 反向：旧 CONSOLE_PORT 等于源码里 douyin 的默认值',
  oldHitConsole && oldHitConsole.port === srcDefaults.DOUYIN_PORT,
  `19396 vs DOUYIN默认 ${srcDefaults.DOUYIN_PORT}`)

// ── ⑤ 守卫本身：撞了要真报错并按 1 退出，不撞要静默放行 ──
function runGuard(ports) {
  const errs = []
  const exits = []
  const r = assertNoClash({ ports, onError: (s) => errs.push(s), onExit: (c) => exits.push(c) })
  return { ...r, errText: errs.join(''), exits }
}

const guardClean = runGuard(HOSTPROOF_PORTS)
rec('⑬ 守卫：新组不撞 ⇒ ok:true、不报错、不退出',
  guardClean.ok === true && guardClean.errText === '' && guardClean.exits.length === 0,
  `exits=${JSON.stringify(guardClean.exits)}`)

const guardClash = runGuard(OLD_GROUP)
rec('⑭ 守卫：旧组撞了 ⇒ ok:false、退出码 1',
  guardClash.ok === false && guardClash.exits.length === 1 && guardClash.exits[0] === 1,
  `exits=${JSON.stringify(guardClash.exits)}`)

rec('⑮ 守卫：报错正文点名撞的是谁（抖音/门牌号出现在正文里）',
  /抖音/.test(guardClash.errText) && /门牌号/.test(guardClash.errText),
  guardClash.errText.replace(/\s+/g, ' ').trim().slice(0, 120))

rec('⑯ 守卫：报错正文给了改哪里（指向 shared/hostproof-ports.mjs）',
  /hostproof-ports\.mjs/.test(guardClash.errText))

// 组内重复也要拦住（另一种起不来的方式）
const dupGuard = runGuard({ CONSOLE_PORT: 19370, OFFICE_PORT: 19370, MEM3_PORT: 19372, BILI_PORT: 19373, DOUYIN_PORT: 19374 })
rec('⑰ 守卫：组内自己人撞自己人也拦得下来',
  dupGuard.ok === false && /19370/.test(dupGuard.errText),
  dupGuard.errText.replace(/\s+/g, ' ').trim().slice(0, 120))

// ── ⑥ 接线：hostproof.mjs 真的用了这组端口，且守卫生效在写 env 之前 ──
const HP_SRC = SRC('./hostproof.mjs')
rec('⑱ hostproof.mjs import 的是正本模块（没再手写字面量端口）',
  /from '\.\.\/shared\/hostproof-ports\.mjs'/.test(HP_SRC))

rec('⑲ hostproof.mjs 里没有残留 19396~19399 的字面量端口赋值',
  !/(CONSOLE_PORT|OFFICE_PORT|MEM3_PORT|BILI_PORT|DOUYIN_PORT):\s*['"]?1939[6-9]/.test(HP_SRC),
  (HP_SRC.match(/.*1939[6-9].*/g) || []).map((s) => s.trim()).join(' | ') || '干净')

rec('⑳ hostproof.mjs 显式设了 DOUYIN_PORT（不靠 fallback）',
  /DOUYIN_PORT:\s*String\(HOSTPROOF_PORTS\.DOUYIN_PORT\)/.test(HP_SRC))

const guardAt = HP_SRC.indexOf('assertNoClash(')
const envAt = HP_SRC.indexOf('for (const [k, v] of Object.entries(ENV))')
rec('㉑ 守卫在写 process.env 之前（更在起服务之前）',
  guardAt > 0 && envAt > 0 && guardAt < envAt,
  `assertNoClash@${guardAt} < 写env@${envAt}`)

// ── ⑦ 注释与代码一致：头注释里不许再出现"不能用 19397 但代码用了"这种自相矛盾 ──
rec('㉒ 头注释里说的是新端口段（19370~19374）',
  /19370/.test(HP_SRC.slice(0, HP_SRC.indexOf('import '))) || /19370/.test(HP_SRC))

rec('㉓ 头注释把两个历史坑都写清了（19396 抖音 / 19397 门牌号）',
  /抖音/.test(HP_SRC) && /门牌号/.test(HP_SRC))

// ── ⑧ 消费方也必须跟着正本走（否则改了正本，联调脚本还连旧地址）──
// ⚠️ 这一组是"改了正本、这边忘改"的兜底：它不验行为，只验**没有第二份字面量**。
const CONSUMERS = [
  ['tools/smoke-mcp.mjs', './smoke-mcp.mjs'],
  ['tools/real-host-e2e.mjs', './real-host-e2e.mjs'],
  ['tools/test-antigravity-hostproof.mjs', './test-antigravity-hostproof.mjs'],
  ['host/antigravity/lib/config.mjs', '../host/antigravity/lib/config.mjs'],
]
for (const [label, rel] of CONSUMERS) {
  const src = SRC(rel)
  const usesLedger = /hostproof-ports\.mjs/.test(src)
  // 这些文件里都不该再出现旧组的字面量端口赋值（注释里提历史不算）
  const strayLiteral = /(?:consolePort|officePort|memoryPort|biliPort|douyinPort|CONSOLE_PORT|OFFICE_PORT|MEM3_PORT|BILI_PORT|DOUYIN_PORT)['"]?\s*[:=]\s*(?:String\()?['"]?(?:1939[6-9])/.test(src)
  rec(`㉔ ${label} 从正本取端口、且没有旧组字面量`, usesLedger && !strayLiteral,
    `引用正本=${usesLedger} 残留旧字面量=${strayLiteral}`)
}

// ⚠️ install.mjs 单独判：它有两个 profile，**prod 用生产端口是应该的**（19394/19396），
//    不能一刀切成"有 19396 就是脏"。要判的是 hostproof 那个 profile 里没有字面量。
const INSTALL_SRC = SRC('../host/antigravity/install.mjs')
const hpBlock = (/hostproof:\s*\{([\s\S]*?)\},\s*\n\s*prod:/.exec(INSTALL_SRC) || [])[1] || ''
rec('㉔ host/antigravity/install.mjs 的 hostproof profile 从正本取端口',
  hpBlock.length > 0 && /HOSTPROOF_PORTS\./.test(hpBlock)
  && !/(?:consolePort|officePort|memoryPort|biliPort|douyinPort):\s*\d+/.test(hpBlock),
  hpBlock ? 'hostproof profile 里没有字面量端口' : '没抠到 hostproof profile')

const prodBlock = (/prod:\s*\{([\s\S]*?)\},\s*\n\}/.exec(INSTALL_SRC) || [])[1] || ''
rec('㉕ install.mjs 的 prod profile 显式给了 bili/douyin 端口（不继承联调那组）',
  /biliPort:\s*19394/.test(prodBlock) && /douyinPort:\s*\d+/.test(prodBlock) && !/HOSTPROOF_PORTS/.test(prodBlock),
  (prodBlock.match(/(?:biliPort|douyinPort):\s*\d+/g) || []).join(' '))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
