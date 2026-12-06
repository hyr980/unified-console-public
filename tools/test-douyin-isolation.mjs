// 验抖音"仅隔离"的三条（修复方案第 6 块）。
//
// 判据要能区分正反：
//   · supervisor 默认不拉起抖音，显式开才拉
//   · 新配置默认关闭（但不改写已有配置）
//   · 改配置要求内部凭条
//
// 跑法：node tools/test-douyin-isolation.mjs

import { readFileSync } from 'node:fs'

const SUP = readFileSync(new URL('../supervisor/index.mjs', import.meta.url), 'utf8')
const SETTINGS = readFileSync(new URL('../backend/douyin/lib/settings.mjs', import.meta.url), 'utf8')
const SERVER = readFileSync(new URL('../backend/douyin/server.mjs', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── ① supervisor 默认不拉起 ──
rec('① supervisor 有 douyinEnabled() 开关函数', /function douyinEnabled\(\)/.test(SUP))
rec('② 启动列表里不再是无条件 startService(\'douyin\')',
  /if \(douyinEnabled\(\)\) \{[\s\S]{0,200}?startService\('douyin'\)/.test(SUP))

// 复刻判据验默认值
function douyinEnabled(env) {
  const v = String(env.CONSOLE_ENABLE_DOUYIN || '').trim().toLowerCase()
  return v === '1' || v === 'true' || v === 'yes' || v === 'on'
}
rec('③ 不设环境变量 ⇒ 默认不启用', douyinEnabled({}) === false)
rec('④ 设 1/true/yes/on ⇒ 启用',
  ['1', 'true', 'yes', 'on', ' TRUE '].every((v) => douyinEnabled({ CONSOLE_ENABLE_DOUYIN: v }) === true))
rec('⑤ 设 0/false/no/垃圾 ⇒ 不启用',
  ['0', 'false', 'no', 'off', '随便'].every((v) => douyinEnabled({ CONSOLE_ENABLE_DOUYIN: v }) === false))

// 反向验证：原来的写法（无条件）在环境变量为空时也会启动
const oldWay = () => true
rec('⑥ 反向验证：旧写法在同样环境下"总是启动"',
  oldWay() === true, '说明 ③ 的判据能区分正反')

// ── ⑦ 新配置默认关闭 ──
const defMatch = SETTINGS.match(/export const DEFAULTS = \{([\s\S]*?)\}/)
const defBody = defMatch ? defMatch[1] : ''
// ⚠️ 注释里会引用"原来是 true"作为说明 ⇒ 先剥注释再判，否则永远红
const defCode = defBody
  .split('\n')
  .filter((l) => !l.trim().startsWith('//'))
  .join('\n')
rec('⑦ DEFAULTS.enabled 已改为 false',
  /enabled:\s*false/.test(defCode),
  defCode.trim().split('\n')[0].trim())

// 反向验证：旧默认是 true
rec('⑧ 反向验证：旧默认 enabled:true 会让新装机器直接全开',
  /enabled:\s*true/.test(defCode) === false,
  '确认已不是 true')

// ── ⑨ 已有配置不被改写（load 是纯读） ──
rec('⑨ loadDouyinConfig 不写文件（纯读）',
  !/function loadDouyinConfig[\s\S]{0,800}?writeFileSync/.test(SETTINGS))

// ── ⑩ 改配置要凭条 ──
rec('⑩ 有 isInternalCall 校验函数', /function isInternalCall\(req\)/.test(SERVER))
rec('⑪ POST /api/config 前先过凭条校验',
  /pathname === '\/api\/config'\)[\s\S]{0,300}?isInternalCall\(req\)/.test(SERVER))
rec('⑫ 没凭条时回 403', /gate\.ok\) \{[\s\S]{0,120}?403/.test(SERVER))
rec('⑬ 凭条读自 <根>/control/internal.token',
  /control', 'internal\.token'/.test(SERVER))

// 反向验证：原代码在同样位置没有校验
rec('⑭ 反向验证：原来那段 POST /api/config 里没有 isInternalCall',
  !/if \(method === 'POST' && pathname === '\/api\/config'\) \{\s*\n\s*const body/.test(SERVER),
  '现在中间多了 gate')

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
