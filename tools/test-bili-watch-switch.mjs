// 验 B 站私信看守会跟着开关停（修复方案第 3 块）。
//
// 判据要能区分正反：
//   · 开关关着（enabled=false 或 im=false）⇒ 看守自己停、不再产生 tick
//   · 开关开着 ⇒ 看守继续跑
//   · 读配置失败 ⇒ 保守按关处理
//
// 跑法：node tools/test-bili-watch-switch.mjs

import { mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { tmpdir } from 'node:os'

const TMP = join(tmpdir(), `bili-watch-switch-${process.pid}`)
mkdirSync(TMP, { recursive: true })

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

const CFG = join(TMP, 'config.json')   // ⚠️ settings.mjs 的 CONFIG_FILE 就叫 config.json
function writeCfg(obj) { writeFileSync(CFG, JSON.stringify(obj), 'utf8') }

const { loadBiliConfig, loadBiliConfigStrict } = await import(new URL('../backend/bili/lib/settings.mjs', import.meta.url).href)

// ── ① 复刻 switchAllowsIm 的判据（用严格版，喂各种开关组合）──
// ⚠️ 与源码同形：严格版读不到明确许可 ⇒ 一律不许跑
function allowsFromStrict(r) { return !!(r && r.ok && r.config && r.config.enabled && r.config.im) }
function allows(dataDir) { return allowsFromStrict(loadBiliConfigStrict(dataDir)) }

writeCfg({ enabled: true, im: true })
rec('① 两个开关都开 ⇒ 允许',
  allows(TMP))

writeCfg({ enabled: true, im: false })
rec('② 只关「读私信」⇒ 不允许（后台不许再读再叫人）',
  !allows(TMP))

writeCfg({ enabled: false, im: true })
rec('③ 只关总开关 ⇒ 不允许',
  !allows(TMP))

writeCfg({ enabled: false, im: false })
rec('④ 两个都关 ⇒ 不允许', !allows(TMP))

// ── ⑤ 缺省（没写过的键）按 DEFAULTS 走 ──
writeCfg({})
const def = loadBiliConfig(TMP)
rec('⑤ 空配置 ⇒ 严格版读得到、走默认值（默认是开的）', allows(TMP),
  `enabled=${def.enabled} im=${def.im}`)

// ── ⑥ 坏档 ⇒ 严格版按关处理（保守），宽松版仍回默认（给界面用）──
writeFileSync(CFG, '{坏掉的JSON', 'utf8')
let threw = false
let allowedOnBad = null
let lenientOnBad = null
try {
  allowedOnBad = allows(TMP)
  lenientOnBad = loadBiliConfig(TMP)
} catch { threw = true }
rec('⑥ 坏档 ⇒ 严格版按关处理（保守）', !threw && allowedOnBad === false)
rec('⑥-b 坏档 ⇒ 宽松版仍回默认值（界面别被一个坏文件锁死）',
  lenientOnBad && lenientOnBad.enabled === true,
  '两个函数的语义差异要保住')

// ── ⑧ 源码判据：IM 看守真的查开关了 ──
import { readFileSync } from 'node:fs'
const IM_SRC = readFileSync(new URL('../backend/bili/lib/im.mjs', import.meta.url), 'utf8')
rec('⑧ im.mjs 导入的是严格版 loadBiliConfigStrict', /import \{ loadBiliConfigStrict \} from '\.\/settings\.mjs'/.test(IM_SRC))
rec('⑨ tick 里真的先查开关再干活', /if \(!switchAllowsIm\(dataDir\)\)/.test(IM_SRC))
rec('⑩ 开关关时调了 stopImWatch()', /stopImWatch\(\)\s*\n\s*return/.test(IM_SRC))

// ── ⑪ 通知端口不再静默写死 8787 ──
rec('⑪ OFFICE_PORT 兜底有告警（不再静默落到生产 8787）',
  /没收到 OFFICE_PORT，回退到 8787/.test(IM_SRC))

rmSync(TMP, { recursive: true, force: true })

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
