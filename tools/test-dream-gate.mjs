// 做梦任务必须跟 nightly 同一道闸 —— 闸门没开就一件都不许建（2026-11-19 修的真缺陷）。
//
// ⚠️ 缺陷是什么（我自己上一场引入的）：
//    `e6cb9dc`（11-19 17:22）为了让 dream 复用 nightly 抽到的名单（`preSampled`），
//    把 `dreamCandidates` + `createTask` **从 `if (gate.run)` 里挪到了外面**。
//    后果：闸门明说"没到线"，建任务那段照样执行 —— 而 `dreamCandidates` 在
//    `preSampled === undefined` 时会自己调 `sampleCold` 抽一批、抽到就建任务。
//    ⇒ 做梦从"料满了才做"退化成"每小时（tick 周期）必做一件"。
//
//    实测（生产库 2026-11-19）：`shouldRun` 回 `{run:false, why:'新增 5 条…'}` 的同时，
//    09:23→13:02 建了 9 件，间隔多为 **60.0 分钟**（正好 tick 周期），每件都被立刻做完。
//    用户原话：「做梦本来就是料满了才做的」「一小时就来一下，模型调用不要钱的啊」。
//
// ⚠️ 这一套压的是**调度结构**，不是"接口回了 ok"：
//    ① 闸门没开时，跑 tick 等价物（这里直接验源码调用点）⇒ 不许有任何建任务发生
//    ② 闸门开时才建，且建的清单**就是 nightly 抽到的那批**（不许另抽）
//    ③ tick 里 nightly 只被调一次（别重复跑一遍，那会白耗且日志误导）
//
// ⚠️ 判据为什么落在**源码结构**上：这段是 `setInterval` 里的内联代码，没有可导出的函数；
//    要真跑它就得把整个后端 tick 起起来并造出"闸门关"的现场（生产库此刻就是关的，
//    但不能拿生产库当 fixture 反复跑）。⇒ 用源码断言钉死结构：
//    `createTask(kind:'dream')` 必须出现在 `if (nightlyRan)` 或 `if (gate.run)` 之后。
//    ⚠️ 这不是"自检验"：解析的是**真源码文件**，改掉结构就红（下面反向验证过）。
//
// 跑法：node tools/test-dream-gate.mjs（不需要开发实例，纯源码 + 纯函数）

import { readFileSync } from 'node:fs'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const src = readFileSync(join(REPO, 'backend/memory/service/index.mjs'), 'utf8')

// ── ① tick 里 nightly 只能被调一次 ──
{
  // 只在 tick 那一段里数（文件别处还有 /nightly 手动触发口，那是另一回事）
  const tickStart = src.indexOf('const tick = () => {')
  const tickEnd = src.indexOf('setTimeout(tick, 30000)')
  if (tickStart < 0 || tickEnd < 0) {
    rec('（前置）找到 tick 函数', false, '源码结构变了，本套件要跟着改')
  } else {
    const tickBody = src.slice(tickStart, tickEnd)
    const runOnceCount = (tickBody.match(/nightly\.runOnce\(/g) || []).length
    const shouldRunCount = (tickBody.match(/nightly\.shouldRun\(/g) || []).length
    rec('⭐ tick 里 nightly.runOnce 只调一次（重复跑一遍是白耗）', runOnceCount === 1, `调了 ${runOnceCount} 次`)
    rec('⭐ tick 里 nightly.shouldRun 只调一次', shouldRunCount === 1, `调了 ${shouldRunCount} 次`)
  }
}

// ── ② 建做梦任务必须在闸门之内 ──
{
  const tickStart = src.indexOf('const tick = () => {')
  const tickEnd = src.indexOf('setTimeout(tick, 30000)')
  const tickBody = tickStart >= 0 && tickEnd >= 0 ? src.slice(tickStart, tickEnd) : ''

  const createIdx = tickBody.indexOf("createTask(db, { kind: 'dream'")
  rec('（前置）tick 里有建做梦任务那一句', createIdx >= 0, createIdx >= 0 ? `位置 ${createIdx}` : '找不到')

  if (createIdx >= 0) {
    // 它必须在 `if (nightlyRan)` 块之内：取最近的一个 `if (nightlyRan` 出现位置
    const guardIdx = tickBody.lastIndexOf('if (nightlyRan)', createIdx)
    rec('⭐ 建做梦任务被 `if (nightlyRan)` 守住（闸门没开就一件不建）',
      guardIdx >= 0 && guardIdx < createIdx, guardIdx >= 0 ? `守卫在 ${guardIdx}，建任务在 ${createIdx}` : '没有守卫')

    // ⚠️ 反面对照要按**位置**判，不能用"有没有 `try { const dream =` 这种字面匹配"：
    //    修好之后那句仍然长这样（只是外面多了一层 `if (nightlyRan)`），
    //    第一版就是这么假红的。真正要问的是：**它是否落在守卫之后**。
    const dreamIdx = tickBody.indexOf('tasks.dreamCandidates(')
    rec('⭐ 抽候选也在守卫之内（闸门没开就一件不建、也不白抽）',
      dreamIdx >= 0 && guardIdx >= 0 && dreamIdx > guardIdx,
      dreamIdx >= 0 ? `抽候选在 ${dreamIdx}，守卫在 ${guardIdx}` : '找不到 dreamCandidates')
  }
}

// ── ③ nightlyRan 语义：只有真跑过才为 true ──
{
  rec('⭐ `nightlyRan` 只在 gate.run 分支里置 true',
    /if\s*\(\s*gate\.run\s*\)\s*\{[\s\S]{0,400}?nightlyRan\s*=\s*true/.test(src),
    '')
  rec('⭐ `nightlyRan` 初值是 false',
    /let\s+nightlyRan\s*=\s*false/.test(src), '')
  // 闸门没开要有日志，事后能证伪"到底有没有偷偷建"
  rec('⭐ 闸门没开时打一行日志（事后可证伪）',
    /夜间整理跳过（闸门没开/.test(src), '')
}

// ── ④ 闸门判据本身没被放宽（防止"为了让做梦跑，把 20 条改成 1 条"）──
{
  const nightly = await import(`file://${join(REPO, 'backend/memory/service/lib/nightly.mjs')}`)
  const d = nightly.DEFAULTS
  rec('⭐ 闸门下限仍是 20 条新条目', Number(d.minNewItems) === 20, `minNewItems=${d.minNewItems}`)
  rec('⭐ 闸门兜底仍是 7 天', Number(d.maxGapDays) === 7, `maxGapDays=${d.maxGapDays}`)
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
if (bad.length) console.log('红的：\n' + bad.map((b) => `  ❌ ${b.name}`).join('\n'))
process.exit(bad.length ? 1 : 0)
