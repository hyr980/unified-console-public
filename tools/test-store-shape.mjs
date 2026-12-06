// 压「控制面状态文件的形状防线」（`shared/store.mjs`）。
//
// ⚠️ 为什么单独一套（2026-11-18 真事故）：
//   开发实例的 `agents.json` 曾经是 `"agents": []` 空数组。
//   旧版 `loadAgents()` 是 `return (s && s.agents) || {}` —— **空数组是 truthy**，
//   于是把 `[]` 当合法映射返回；接着 `upsertAgent` 里 `agents[id] = {...}`
//   往数组挂字符串键，`JSON.stringify` 只序列化下标 ⇒ 键**全丢**，写回去还是 `[]`。
//   结果：`/agents` POST 回 `ok:true` 并带出记录，磁盘上却一个都没有
//   ⇒ `getAgent()` 永远 404「未注册的 agent」。
//   最坑的是它**不报错**，只在下次查人时表现得像"这人没注册过"。
//
// ⭐ 判据必须落盘（读文件原文），只看函数返回值会漏掉这种"回得对、存得错"。
//
// 跑法：node tools/test-store-shape.mjs（纯文件操作，不碰任何服务）

import { mkdtempSync, mkdirSync, readFileSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

const out = []
const rec = (name, ok, detail) => { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ⚠️⚠️ 必须在 import store.mjs **之前**设，那个模块在加载时就把路径算死了。
const DATA_ROOT = mkdtempSync(join(tmpdir(), 'store-shape-'))
mkdirSync(join(DATA_ROOT, 'control'), { recursive: true })
process.env.CONSOLE_DATA_ROOT = DATA_ROOT

const store = await import('../shared/store.mjs')
const { FILES, loadAgents, saveAgents, upsertAgent, getAgent, removeAgent } = store

const readRaw = () => readFileSync(FILES.agents, 'utf8')
const isArrayShape = (raw) => /"agents"\s*:\s*\[/.test(raw)

try {
  // ─────────── ① 读：坏文件不许被当成合法映射 ───────────
  writeFileSync(FILES.agents, JSON.stringify({ savedAt: 'x', agents: [] }), 'utf8')
  const loaded = loadAgents()
  rec(
    '① 读到 `"agents": []` 时返回空对象而不是数组',
    !Array.isArray(loaded) && typeof loaded === 'object' && Object.keys(loaded).length === 0,
    `拿到 ${Array.isArray(loaded) ? 'array' : typeof loaded}`,
  )

  // ─────────── ② 写：自愈（在坏文件上注册一个人，磁盘必须变回对象）───────────
  upsertAgent({ id: 'heal1', nick: 'heal1', host: '127.0.0.1:1' })
  const rawAfter = readRaw()
  rec(
    '② 在坏文件上写入后，磁盘形状自愈成对象',
    !isArrayShape(rawAfter),
    rawAfter.replace(/\s+/g, ' ').slice(0, 90),
  )
  rec(
    '②-b 写进去的人真的能读回来（不是"回得对、存得错"）',
    getAgent('heal1')?.id === 'heal1',
    JSON.stringify(getAgent('heal1')?.id ?? null),
  )

  // ─────────── ③ 写防线：直接把数组塞给 saveAgents ───────────
  saveAgents([])
  const rawGuard = readRaw()
  rec(
    '③ saveAgents 收到数组 ⇒ 落盘仍是对象（不把坏形状写下去）',
    !isArrayShape(rawGuard),
    rawGuard.replace(/\s+/g, ' ').slice(0, 90),
  )

  // ─────────── ④ 正常路径不许被防线误伤 ───────────
  saveAgents({})
  upsertAgent({ id: 'a1', nick: 'a1', host: '127.0.0.1:11' })
  upsertAgent({ id: 'a2', nick: 'a2', host: '127.0.0.1:22' })
  upsertAgent({ id: 'a1', nick: 'a1-renamed' })   // 再更新同一个
  const both = loadAgents()
  rec(
    '④ 正常注册两个人 + 更新其中一个，两个都在',
    Boolean(both.a1 && both.a2),
    `a1=${both.a1?.nick} a2=${both.a2?.nick}`,
  )
  rec('④-b 更新没有把两个挤成一个', Object.keys(both).length === 2, `共 ${Object.keys(both).length} 个`)

  // ─────────── ⑤ 删除只删指定的那个 ───────────
  removeAgent('a1', { force: true })
  const afterDel = loadAgents()
  rec(
    '⑤ 删掉 a1 之后 a2 还在（没连带清空）',
    !afterDel.a1 && Boolean(afterDel.a2),
    `剩下 ${Object.keys(afterDel).join(',') || '(空)'}`,
  )
} catch (e) {
  rec('执行中断', false, String(e?.message || e))
} finally {
  try { rmSync(DATA_ROOT, { recursive: true, force: true }) } catch { /* 删不掉不影响结论 */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
