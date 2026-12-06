// 「他这句话是不是真在冲我发火」—— 假愤怒拦截。
//
// ⚠️ 这一套压的不是模型准不准，而是**一句正常的话会不会被我记成"我很生气"**。
//
// 背景（2026-11-19 用户当场逮到）：他说「怎么个拖法，就影响你自己而已是吧」（正常追问），
// 模型判 annoyance p=0.2294，而 annoyance 的模型阈值只有 0.16 ⇒ 刚过线就记成"我很愤怒"，
// 还进了注入，他眼前那行字就变成了「挺愤怒（你说「怎么个拖法…」）」。
//
// 我拿 400 条**真实对话**（`<DSH_HOME>/sessions` 全部 user/message）量过：
//   · 按模型阈值走，15% 的消息会被记成"他在冲我发火"
//   · annoyance 的 p90 只有 0.129、disapproval 的 p90 只有 0.134
//     ⇒ 阈值 0.16 落在 p90 之上一点点，等于"把最上面那 10% 全算成生气"
//
// ⚠️ 试过但**否掉**的规则：`neutral < 0.6`（"模型觉得像中性就别安情绪"）。
//    它把两句**真不满**也拦了 ——「你去模拟不就行了」(dis 0.343, neutral 0.678)、
//    「不是这张」(dis 0.385, neutral 0.67)。
//    他那句话可以既克制又不满，neutral 高是"语气平"不是"没情绪"。
//    ⇒ 判据必须能区分正反答案：真不满的 neutral 比假愤怒的还高，这条规则就是反的。
//
// 跑法：node tools/test-hostile-gate.mjs（不需要服务在跑，纯函数）

import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const E = await import(pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'lib', 'emotion2', 'empathy.mjs')).href)

// ─────────── ① 这道门本身 ───────────
{
  rec('①-a 导出了门槛常量', typeof E.HOSTILE_MIN_P === 'number' && E.HOSTILE_MIN_P > 0, `HOSTILE_MIN_P=${E.HOSTILE_MIN_P}`)
  rec('①-b 门槛高于模型自带阈值（否则这道门等于不存在）',
    E.HOSTILE_MIN_P > 0.20, `${E.HOSTILE_MIN_P} > annoyance 的 0.16 / disapproval 的 0.20`)
  rec('①-c 四条"冲我"的标签都在名单里',
    ['anger', 'annoyance', 'disapproval', 'disgust'].every((x) => E.HOSTILE_LABELS.has(x)),
    [...E.HOSTILE_LABELS].join(','))
  rec('①-d 不属于这四条的标签一律放行（这道门只管"冲我"这一路）',
    E.isHostileEnough({ label: 'approval', p: 0.01 }, 0.99) === true &&
    E.isHostileEnough({ label: 'confusion', p: 0.05 }, 0.95) === true)
}

// ─────────── ② 四个真实样例（用户亲口说过的话，数值是模型实测输出） ───────────
//
// ⚠️ 判据必须能区分正反：这四条里两条该拦、两条该记，任何一条写反都会红。
{
  const cases = [
    { tag: 'F1 该拦', text: '怎么个拖法，就影响你自己而已是吧', top: { label: 'annoyance', p: 0.2294 }, want: false },
    { tag: 'F2 该拦', text: '接着主线，提交不着急，gpt那边的插件情绪这个我让 前端 Agent 去弄', top: { label: 'annoyance', p: 0.1832 }, want: false },
    { tag: 'T1 该记', text: '你把你弄的代理清掉，我chrome开不起来ghelper的网', top: { label: 'annoyance', p: 0.4768 }, want: true },
    { tag: 'T2 该记', text: '你去模拟不就行了', top: { label: 'disapproval', p: 0.3434 }, want: true },
  ]
  for (const c of cases) {
    const got = E.isHostileEnough(c.top, 0.5)
    rec(`② ${c.tag}「${c.text.slice(0, 18)}…」(${c.top.label} ${c.top.p}) → ${got ? '记' : '拦'}`,
      got === c.want, `want=${c.want ? '记' : '拦'}`)
  }
}

// ─────────── ③ 门是"概率门槛"而不是"neutral 门槛"（这条钉住那次否掉的决定） ───────────
//
// ⚠️ 为什么要有这一条：我第一版用了 `neutral < 0.6`，结果把 T2 拦了。
//    现在把那个事实钉住：同样的 top、只改 neutral，结论**不许变**。
//    将来谁再想加 neutral 那条，这里会当场红。
{
  const top = { label: 'disapproval', p: 0.3434 }
  const lo = E.isHostileEnough(top, 0.2)
  const hi = E.isHostileEnough(top, 0.9)
  rec('⭐⭐ ③-a neutral 高低不影响结论（那条规则被实测否掉了，别再偷偷加回来）',
    lo === hi, `neutral=0.2 → ${lo} / neutral=0.9 → ${hi}`)

  // 而"概率低于门槛"必须被拦 —— 这一条才是真判据
  const low = { label: 'annoyance', p: E.HOSTILE_MIN_P - 0.01 }
  const high = { label: 'annoyance', p: E.HOSTILE_MIN_P + 0.01 }
  rec('⭐⭐ ③-b 概率刚好跨过门槛时结论翻转（说明这条门真的在起作用）',
    E.isHostileEnough(low, 0.3) === false && E.isHostileEnough(high, 0.3) === true,
    `${(E.HOSTILE_MIN_P - 0.01).toFixed(2)}→拦 / ${(E.HOSTILE_MIN_P + 0.01).toFixed(2)}→记`)
}

// ─────────── ④ 边界：缺字段不许崩 ───────────
{
  rec('④-a 没有 top ⇒ 放行（缺数据不是"他在生气"）', E.isHostileEnough(null, 0.5) === true)
  rec('④-b p 是字符串也认', E.isHostileEnough({ label: 'anger', p: '0.30' }, 0.5) === true)
  rec('④-c p 缺失当 0（低于门槛 ⇒ 拦）', E.isHostileEnough({ label: 'anger' }, 0.5) === false)
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
