// 验 /overview 的绑定优先级（方案第 8 块点名的缺陷）。
//
// 判据要能区分正反：
//   · 同一 agent 同时有 office 和 maintenance 两条绑定时，officeBinding 必须是 **office** 那条
//   · 只有 maintenance 时才退回 maintenance，并且 purpose 如实报（不能糊成 office）
//
// 做法：把 supervisor 里那段选择逻辑抽出来复刻一遍喂假数据，不启服务、不碰生产。
//
// 跑法：node tools/test-overview-binding.mjs

import { readFileSync } from 'node:fs'

const SRC = readFileSync(new URL('../supervisor/index.mjs', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── 复刻 supervisor 里的选择逻辑（与源码同形）──
function selectBindings(binds) {
  const officeBind = new Map()
  const anyBind = new Map()
  for (const b of binds) {
    const id = String(b.agentId)
    if (!anyBind.has(id)) anyBind.set(id, b)
    if ((b.purpose ?? 'office') === 'office') {
      const prev = officeBind.get(id)
      if (!prev || Number(b.version) > Number(prev.version)) officeBind.set(id, b)
    }
  }
  return { officeBind, anyBind }
}

function pick(binds, agentId) {
  const { officeBind, anyBind } = selectBindings(binds)
  return officeBind.get(agentId) || anyBind.get(agentId) || null
}

// ── 场景 1：线上真实复现的那份数据 ──
const realWorld = [
  { agentId: 'fish', purpose: 'office', sessionId: 'office-sess', version: 62 },
  { agentId: 'fish', purpose: 'maintenance', sessionId: 'maint-sess', version: 2 },
]
const got1 = pick(realWorld, 'fish')
rec('① 同时有 office + maintenance ⇒ 选 office',
  got1 && got1.purpose === 'office' && got1.sessionId === 'office-sess',
  `实得 ${got1 && got1.purpose}/${got1 && got1.sessionId}`)

// ── 场景 2：只有 maintenance ⇒ 退回它，且 purpose 如实报 ──
const onlyMaint = [{ agentId: 'x', purpose: 'maintenance', sessionId: 'm1', version: 3 }]
const got2 = pick(onlyMaint, 'x')
rec('② 只有 maintenance ⇒ 退回它，purpose 保持 maintenance（不糊成 office）',
  got2 && got2.purpose === 'maintenance',
  `实得 ${got2 && got2.purpose}`)

// ── 场景 3：顺序反过来（maintenance 在后）也不能影响 ──
const reversed = [
  { agentId: 'fish', purpose: 'maintenance', sessionId: 'maint-sess', version: 2 },
  { agentId: 'fish', purpose: 'office', sessionId: 'office-sess', version: 62 },
]
const got3 = pick(reversed, 'fish')
rec('③ 数组顺序反过来仍选 office',
  got3 && got3.purpose === 'office',
  `实得 ${got3 && got3.purpose}`)

// ── 场景 4：同用途多条（脏数据）⇒ 取版本大的 ──
const dupOffice = [
  { agentId: 'y', purpose: 'office', sessionId: 'old', version: 5 },
  { agentId: 'y', purpose: 'office', sessionId: 'new', version: 9 },
]
const got4 = pick(dupOffice, 'y')
rec('④ 同用途多条 ⇒ 取版本大的那条',
  got4 && got4.sessionId === 'new',
  `实得 ${got4 && got4.sessionId}`)

// ── 场景 5：完全没有绑定 ⇒ null ──
rec('⑤ 没有绑定 ⇒ null', pick([], 'nobody') === null)

// ── 反向验证：旧逻辑（Map 直接覆盖）在同样数据下会选错 ──
// ⚠️ 场景必须是「office 在前、maintenance 在后」—— 那才是覆盖发生的方向。
//    线上的真实顺序就是这样（office v62 先绑、maintenance v2 后绑）。
const oldPick = (binds, id) => new Map(binds.map((b) => [String(b.agentId), b])).get(id) || null
const oldGot = oldPick(realWorld, 'fish')
rec('⑥ 反向验证：旧逻辑在"office 在前、maintenance 在后"时确实选错',
  oldGot && oldGot.purpose === 'maintenance',
  oldGot && oldGot.purpose === 'maintenance' ? '说明 ① 的判据能区分正反' : '判据恒真，测不出东西')

// ── 静态判据：源码里确实是新逻辑 ──
rec('⑦ 源码里不再是 `new Map(loadBindings().map(...))` 那种覆盖写法',
  !/new Map\(loadBindings\(\)\.map\(/.test(SRC))
rec('⑧ 源码里按 purpose 分组了',
  /officeBind/.test(SRC) && /anyBind/.test(SRC))
rec('⑨ maintenanceBinding 单独报了一格',
  /maintenanceBinding/.test(SRC))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
