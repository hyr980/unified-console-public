// 给模型看的那段注入块要不要标「回升」条目（2026-11-19 补的缺口）。
//
// ⚠️ 缺陷是什么：
//    /recall 的 `items` 早就带 `revived: true`，但给模型看的 `block`（memory3.recall 段）
//    一个标记都没有 ⇒ 「它排前面了」这件事没法解释，也分不清是回升加成还是分数本来就高。
//    而"被捞回来"正是回升机制对使用者唯一有意义的信号（架构 §回升：期限／加成／到期失效）。
//    实测（2026-11-19，生产库 4 个查询）：items 里 28/12、1893/1925/63、1902、531 都标了
//    revived，block 里「回升」与「↑」一次都没出现。
//
// ⚠️ 这一套压的是**渲染函数的输出**，不是"接口回了 ok"：
//    ① 回升条目带标记
//    ② 普通条目不带
//    ③ 又老又回升 ⇒ 两个标记都在（复核过才捞的，正是这种）
//    ④ 只是老的 ⇒ 只有 ⚠老
//    ⑤ 外层 `<memory source=...>` 标记不能被破坏（提炼时靠它跳过自重记）
//    ⑥ `revived:false` / 没这个字段 ⇒ 不算回升（向后兼容，别把 undefined 当 true）
//    ⑦ 预算截断仍然生效
//
// ⚠️ 反向验证过：把 revivedTag 改成空串 ⇒ ①②③ 当场红（6/8）。
//
// 跑法：node tools/test-recall-block-revive.mjs（**不需要**开发实例，纯本地）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ⚠️ 必须加载**生产真正用的那个**渲染器：`lib/render.mjs`（index.mjs 的 /recall 调它）。
//    `lib/protocol/budget.mjs` 里也有个同名 `renderMemoryBlock`，但 /recall 并不用它
//    （只从那里取 limitsFromEnv / estimateRecallChars / packByBudget）。
//    改错文件的话这条套件全绿而线上照旧没标记 —— 所以这里直接指定路径，不靠猜。
const MOD = 'backend/memory/service/lib/render.mjs'
const { renderMemoryBlock } = await import(`file://${join(REPO, MOD)}`)

const base = { category: '测试', categorySeq: 9, head: '摘要头' }
const block = renderMemoryBlock([
  { ...base, id: 1, title: '回升的', revived: true, verifiedAt: Date.now() },
  { ...base, id: 2, title: '普通的', verifiedAt: Date.now() },
  { ...base, id: 3, title: '又老又回升的', revived: true, verifiedAt: null },
  { ...base, id: 4, title: '只是老的', verifiedAt: null },
], { maxChars: 2000 })

const lineOf = (id) => block.split('\n').find((l) => l.includes(String(id).padStart(4, '0') + ' ')) || ''

rec('⭐ 回升条目在注入块里标了 ↑回升', lineOf(1).includes('↑回升'), lineOf(1).slice(0, 50))
rec('普通条目不回升标记', lineOf(2).length > 0 && !lineOf(2).includes('回升'), lineOf(2).slice(0, 50))
rec('⭐ 又老又回升：两个标记都在（不是二选一）',
  lineOf(3).includes('↑回升') && lineOf(3).includes('⚠老'), lineOf(3).slice(0, 50))
rec('只是老的：只有 ⚠老', lineOf(4).includes('⚠老') && !lineOf(4).includes('回升'), lineOf(4).slice(0, 50))
rec('外层标记没被破坏（提炼靠它跳过自重记）',
  block.startsWith('<memory source="memory3.recall"') && block.trimEnd().endsWith('</memory>'), '')

// ⚠️ 这两条防的是"用 `it.revived !== false` 之类写法"把 undefined 当成回升
rec('revived:false 不算回升', !renderMemoryBlock([{ ...base, id: 5, title: 'x', revived: false }], {}).includes('回升'), '')
rec('没这个字段也不算（向后兼容）', !renderMemoryBlock([{ ...base, id: 6, title: 'y' }], {}).includes('回升'), '')

rec('预算截断仍然生效（不是无脑全出）', (() => {
  const many = [1, 2, 3, 4, 5, 6, 7, 8].map((i) => ({ ...base, id: 100 + i, title: '标题' + i, revived: i === 3 }))
  const b = renderMemoryBlock(many, { maxChars: 200 })
  const lines = b.split('\n')
  return lines.length < 10 && b.trimEnd().endsWith('</memory>')
})(), '')

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
if (bad.length) console.log('红的：\n' + bad.map((b) => `  ❌ ${b.name}`).join('\n'))
process.exit(bad.length ? 1 : 0)
