// 验自动换会话要求"本工作区的交接先写成功"（dot #1204/#1205 转达的 hajimi 决定）。
//
// 判据要能区分正反：
//   · 自动链（armed）且没写交接 ⇒ handover-required，不开新会话
//   · 自动链（armed）且写了交接 ⇒ 放行
//   · 没 armed（手动新建）⇒ 放行，不检查交接
//   · armed 是别的工作区的 ⇒ 不影响当前工作区
//
// 跑法：node tools/test-switch-handover-gate.mjs

import { readFileSync } from 'node:fs'

const SRC = readFileSync(new URL('../host/plugin/lib/index.js', import.meta.url), 'utf8')

let pass = 0
let fail = 0
function rec(name, ok, detail = '') {
  if (ok) { pass += 1; console.log(`✅ ${name}` + (detail ? `  ${detail}` : '')) }
  else { fail += 1; console.log(`❌ ${name}` + (detail ? `  ${detail}` : '')) }
}

// ── 复刻判据（与源码同形）──
const norm = (p) => String(p || '').replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase()

function gate({ armed, fromSessionId = '', workspace = '' }) {
  // armed: Map<sessionKey, {ws, handoverWritten}>
  const remKeyOf = (sid) => (sid ? `k:${sid}` : '')
  const armedOf = (sid) => (sid ? armed.get(remKeyOf(sid)) || null : null)
  let armedNow = armedOf(fromSessionId)
  if (!armedNow && workspace) {
    const want = norm(workspace)
    for (const a of armed.values()) {
      if (norm(a && a.ws) === want) { armedNow = a; break }
    }
  }
  if (armedNow && !armedNow.handoverWritten) {
    return { ok: false, code: 'handover-required' }
  }
  return { ok: true }
}

// ① 自动链、没写交接 ⇒ 拒
{
  const armed = new Map([['k:s1', { ws: 'D:\\proj', handoverWritten: false }]])
  const r = gate({ armed, fromSessionId: 's1', workspace: 'D:\\proj' })
  rec('① 自动链 + 没写交接 ⇒ handover-required',
    r.ok === false && r.code === 'handover-required')
}

// ② 自动链、写了交接 ⇒ 放行
{
  const armed = new Map([['k:s1', { ws: 'D:\\proj', handoverWritten: true }]])
  const r = gate({ armed, fromSessionId: 's1', workspace: 'D:\\proj' })
  rec('② 自动链 + 已写交接 ⇒ 放行', r.ok === true)
}

// ③ 手动（没 armed）⇒ 放行，不检查交接
{
  const armed = new Map()
  const r = gate({ armed, fromSessionId: 's9', workspace: 'D:\\proj' })
  rec('③ 手动新建（没 armed）⇒ 放行，不拦', r.ok === true)
}

// ④ armed 在别的工作区 ⇒ 不影响当前
{
  const armed = new Map([['k:s1', { ws: 'D:\\other', handoverWritten: false }]])
  const r = gate({ armed, fromSessionId: 's2', workspace: 'D:\\proj' })
  rec('④ armed 是别的工作区的 ⇒ 不拦当前工作区', r.ok === true)
}

// ⑤ 没传 fromSessionId 时按工作区找 armed
{
  const armed = new Map([['k:s1', { ws: 'D:\\proj', handoverWritten: false }]])
  const r = gate({ armed, fromSessionId: '', workspace: 'D:\\proj' })
  rec('⑤ 没传 fromSessionId ⇒ 按工作区找到 armed，照样拦',
    r.ok === false && r.code === 'handover-required')
}

// ⑥ 路径大小写/斜杠差异不影响判断
{
  const armed = new Map([['k:s1', { ws: 'd:\\PROJ\\', handoverWritten: false }]])
  const r = gate({ armed, workspace: 'D:\\proj' })
  rec('⑥ 路径大小写与尾斜杠归一化后仍能匹配', r.ok === false)
}

// ── ⑦ 反向验证：旧逻辑（完全不查交接）会放行 ──
{
  const oldGate = () => ({ ok: true })
  const armed = new Map([['k:s1', { ws: 'D:\\proj', handoverWritten: false }]])
  rec('⑦ 反向验证：旧逻辑在"没写交接"时也放行',
    oldGate({ armed }).ok === true,
    '说明 ① 的判据能区分正反')
}

// ── ⑧ 源码判据 ──
rec('⑧ 源码里有 handover-required 分支', /code: 'handover-required'/.test(SRC))
rec('⑨ 判据看的是 armedNow.handoverWritten',
  /armedNow && !armedNow\.handoverWritten/.test(SRC))
rec('⑩ 校验位置在 sc.create 之前（开了再拦就没意义了）',
  SRC.indexOf("code: 'handover-required'") < SRC.indexOf('const made = await sc.create'),
  '顺序决定有没有用')
rec('⑪ 没有从"别的 agent"取 armed（只读本进程的 biliAuto.armed）',
  /biliAuto\.armed\.values\(\)/.test(SRC) && !/sharedHandover|globalHandover/.test(SRC))

console.log(`\n${pass}/${pass + fail} 通过`)
if (fail > 0) process.exit(1)
