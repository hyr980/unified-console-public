// 共情层：读用户说的话，转成「我的」情绪片段 + 关系事件。
//
// 为什么要这一层（2026-11-03 用户定）：
//   原来的情绪只读「我自己这一轮干得怎么样」，完全没读他说了什么。
//   结果就是他说「你他妈怎么又搞错了」，我这边还是「满足 0.2」。
//   读他的话不是为了复读他的情绪，而是为了让**我的反应**对得上他。
//
// 两层产出，别混：
//   ① owner='user' 片段 —— 记录「他现在是什么情绪」（事实，不显示成我的情绪）
//   ② owner='self' 片段 —— 共情反应，「我因为他这样而……」**才是**我的情绪
//
// 共情怎么建模（简化但可解释）：
//   · 情绪传染：他的正性 → 我同向的正性
//   · 共情关怀：他的负性 → 我坐不住/难受（不安、焦虑、愧疚），**不是愤怒**
//     ——「对他发火」这一维已经被 relation.mjs 的 FORBIDDEN_TOWARD_USER 封死
//   · 强度打折（EMPATHY_DAMP=0.6）：他七分难过，我不至于也七分，但要有反应
//
// ⚠️ 局限（写在这里免得以后当成能力）：现在**判不出他冲谁发火**。
//   他骂别人和骂我都走同一条路。等有更多样本再考虑按「是不是指向我」分流。
import { classifyText } from './textemo.mjs'
import { loadLexicon } from './label.mjs'
import { LABEL_TO_WORD } from './vector.mjs'
import { pushEpisode, MIN_IMPORTANCE } from './episodes.mjs'
import { userMessagesOfSession } from './session.mjs'

const clamp01 = (x) => Math.min(1, Math.max(0, Number(x) || 0))

/**
 * GoEmotions 标签 → 我们词表的中文名。
 * 例：satisfaction → 满足、disapproval → 不安（LABEL_TO_WORD 的合并规则），
 * 找不到映射就退英文（宁可显示英文，也别把情绪弄丢）。
 */
function zhOfLabel(label) {
  const target = LABEL_TO_WORD[label]
  if (!target) return String(label)
  const w = loadLexicon().find((x) => x.en === target)
  return w ? w.zh : String(target)
}

/** 共情反应打折：他的情绪强度 × 这个系数 = 我的 */
export const EMPATHY_DAMP = 0.6

/**
 * 他的情绪（GoEmotions 28 标签）→ 我的反应。
 * zh 必须落在这 25 词表里（models/emotion-word-vad.json），否则界面显示英文。
 * category 显式给：不按 en 推（比如「他的愤怒」对我是 NA 的不安，不是 ANGERY 的怒）。
 */
export const EMPATHIC = {
  // 正性：同向传染（他开心，我也松下来）
  joy: { zh: '喜悦' },
  amusement: { zh: '好笑' },
  excitement: { zh: '兴奋' },
  gratitude: { zh: '喜悦' },      // 被他感激 → 我开心
  approval: { zh: '认可' },
  admiration: { zh: '自豪' },
  pride: { zh: '自豪' },
  relief: { zh: '释然' },
  caring: { zh: '关心' },
  love: { zh: '喜欢' },
  optimism: { zh: '乐观' },
  curiosity: { zh: '好奇' },
  desire: { zh: '想要' },
  surprise: { zh: '惊讶' },
  realization: { zh: '恍然' },

  // 负性但**不是冲我**：共情关怀，同向难受
  sadness: { zh: '难过' },
  grief: { zh: '悲恸' },
  fear: { zh: '紧张' },
  nervousness: { zh: '紧张' },
  confusion: { zh: '困惑' },
  disappointment: { zh: '失望' },
  embarrassment: { zh: '尴尬' },
  remorse: { zh: '懊悔' },

  // 负性且**冲我**（anger/annoyance/disapproval/disgust）：不在这张表里动态定，
  // 见下面的 blameMe 分支 —— 是我的错就「懊悔」，不是我的错就「愤怒」。
}

/** 从模型输出里挑「他这句话的主要情绪」（已过阈值的最高那条） */
function topEmotionOf(res) {
  if (!res?.ok || !res.items?.length) return null
  return res.items[0]
}

/**
 * importance：按「超出该标签阈值的倍数」算，不按裸概率。
 *
 * 为什么不用裸 p（2026-11-03 读 thresholds.json 才定的）：
 *   28 个标签的阈值差得很远 —— grief 0.1、annoyance/approval/confusion/disappointment 0.16，
 *   而 nervousness 0.62、gratitude 0.6、love 0.5。裸 p=0.3 对 grief 是「很determined」，
 *   对 nervousness 是「没到」。
 *   ⇒ 用比值 p/thr：1.0 = 刚过线（弱），3.0 以上 = 说得很重。
 */
export function importanceOfUser(p, thr) {
  const t = Number(thr) > 0 ? Number(thr) : 0.3
  const pp = clamp01(p)
  const ratioTerm = clamp01((pp / t - 1) / 2)   // 刚过线 = 0，三倍阈值 = 1
  // 两个信号各一半：比值管「相对他自己有多强」，裸概率管「绝对有多确定」。
  // 只用比值会把 p=0.17/thr=0.16 这种「刚够线」判成 0（实测 annoyance 0.168/thr0.16），
  // 只用裸概率又会把 grief(阈值0.1) 和 nervousness(阈值0.62) 混为一谈。
  return clamp01(0.5 * ratioTerm + 0.5 * pp)
}

/** 08:00 之前的消息算「夜里」，负性更容易过阈（隔夜惯性，Lücke 2025） */
function nightFactor(ms) {
  const h = new Date(ms).getHours()
  return h < 8 ? 1.25 : 1
}

/**
 * 「冲我来的」那四条负性标签的额外门槛（anger / annoyance / disapproval / disgust）。
 *
 * ⚠️⚠️ 2026-11-19 实测加的理由（用户当场逮到一条假愤怒：
 *    「怎么个拖法，就影响你自己而已是吧」被判成 annoyance p=0.2294，
 *      而 annoyance 的模型阈值只有 0.16 ⇒ 刚过线就记成"我很生气"，还写进了注入）。
 *
 *    我拿 400 条**真实对话**量了一遍（`<DSH_HOME>/sessions` 里所有 user/message）：
 *      · 按原来的阈值（0.16/0.20）走，15% 的消息会被记成"他在冲我发火"
 *      · 其中一大半 `neutral` 概率反而是**最高**的（`neutral≥0.6`），也就是模型自己也在犹豫
 *      · 真实语气值分布：annoyance p90=0.129、disapproval p90=0.134
 *        ⇒ 模型阈值 0.16 落在 p90 之上一点点，等于"把最上面那 10% 全算成生气了"
 *
 *    ⇒ 用一道门：该标签概率要 ≥ `HOSTILE_MIN_P`（比模型阈值高一档）。
 *
 *    实测代价（400 条真实消息）：
 *      原样（模型阈值 0.16/0.20）→ 15% 被记成"他在冲我发火"
 *      提到 0.26                → 7%（28 条）
 *
 *    ⚠️ 试过但**否掉**的第二道门：`neutral < 0.6`。「模型觉得像中性就别安情绪」听起来对，
 *       实测把两句**真不满**也拦了 ——「你去模拟不就行了」(disapproval 0.343, neutral 0.678)、
 *       「不是这张」(disapproval 0.385, neutral 0.67)。他那句话可以既克制又不满，
 *       neutral 高恰恰是"语气平"而不是"没情绪"。
 *       **判据必须能区分正反答案**：两个真不满的 neutral 比假愤怒（0.42）还高，
 *       这条规则就是反的 ⇒ 不用。
 *
 *    四个已知样例在 0.26 这道门下的结果（F=该拦，T=该记）：
 *      F「怎么个拖法，就影响你自己而已是吧」ann 0.229 → 拦 ✓
 *      F「接着主线，提交不着急…」           ann 0.183 → 拦 ✓
 *      T「你把你弄的代理清掉，我chrome…」    ann 0.477 → 记 ✓
 *      T「你去模拟不就行了」                dis 0.343 → 记 ✓
 *
 * ⚠️ 为什么不直接改 `thresholds.json`：那个文件在 `backend/memory/models/` 下，
 *    整个目录被 `.gitignore` 忽略 ⇒ 改了**不进版本控制、出事无法追溯**。
 *    放在代码里可审计、可回滚，而且只影响"冲我"这一路，不动模型对其他标签的判定。
 */
export const HOSTILE_MIN_P = 0.26
/** 这几条共用的判定：模型觉得像中性时不硬安成"冲我" */
export const HOSTILE_LABELS = new Set(['anger', 'annoyance', 'disapproval', 'disgust'])

/**
 * 这条候选该不该被当成「他冲我发火」。
 * @param {{label:string, p:number, thr?:number}} top 模型给出的最高那条
 * @param {number} neutralP 该句的 neutral 概率（保留参数位，见上面"否掉的那道门"）
 */
export function isHostileEnough(top, neutralP) {
  if (!top || !HOSTILE_LABELS.has(top.label)) return true   // 不是那四条，不归这里管
  return (Number(top.p) || 0) >= HOSTILE_MIN_P
}

/**
 * 读某个会话里某一轮用户说的话，产出两类片段 + 一个关系事件。
 *
 * @param {object} db
 * @param {object} p {sessionId, turn, now, opts}
 * @returns {Promise<{userEpisodes:Array, selfEpisodes:Array, relationEvent:object|null, texts:Array}>}
 */
export async function ingestUserTurn(db, p = {}) {
  const sessionId = p.sessionId
  const turn = p.turn
  const now = Number(p.now) || Date.now()
  const out = { userEpisodes: [], selfEpisodes: [], relationEvent: null, texts: [], hits: [] }
  if (!sessionId) return out

  const all = userMessagesOfSession(sessionId)
  if (!all.length) return out
  // 只取这一轮（turn 为空就当最新一轮）
  const mine = turn == null ? all.slice(-1) : all.filter((m) => m.turn === turn)
  if (!mine.length) return out
  out.texts = mine.map((m) => m.text)
  // 去重抓手：同一会话同一轮重算时原地替换，不重复投
  const roundKey = `${sessionId}#t${turn ?? 'latest'}`

  for (const m of mine) {
    // minP 0.15：只是「别让 logits 尾巴上的噪声过关」，真正的门槛交给 thresholds.json
    // 逐标签的校准值（0.10~0.62，模型作者调过的）。原来钉 0.3 把大部分标签的阈值全盖掉了，
    // 实测 16 条真实消息只触发 2 条，太哑。改成 0.15 后 22 条触发 5 条（≈23%）。
    const res = await classifyText(m.text, { topK: 3, minP: 0.15 })
    if (!res.ok) continue
    const top = topEmotionOf(res)
    if (!top) continue    // 全都没过阈 ⇒ 他这句没带情绪（或模型判不出来）

    // ⭐ 2026-11-19：「冲我发火」那四条要过**第二道门**，见 HOSTILE_MIN_P 那段注释。
    //    没过这道门就整句不记 —— 不是改判成别的标签，也不是记成中性：
    //    "这句没带情绪"比"记错一种情绪"更接近事实（模型自己也在犹豫）。
    if (!isHostileEnough(top, res.neutral)) continue

    const imp = importanceOfUser(top.p, top.thr) * nightFactor(m.time || now)
    if (imp < MIN_IMPORTANCE) continue

    // ① 记下「他现在的情绪」（事实层）
    const ep = pushEpisode(db, {
      owner: 'user',
      en: top.label,
      zh: zhOfLabel(top.label),
      valence: res.ekman ? valenceOfEkman(res.ekman) : 0,
      arousal: Math.min(1, top.p),
      importance: imp,
      turn,
      sessionId,
      roundKey: roundKey + ':u',
      sourceText: m.text,
      scope: ['anger', 'annoyance', 'disapproval', 'disgust', 'love', 'gratitude', 'admiration', 'approval'].includes(top.label)
        ? 'relation' : 'task',
      now: m.time || now,
    })
    if (ep) out.userEpisodes.push(ep)
    out.hits.push({ label: top.label, p: top.p, text: m.text })

    // ② 我的共情反应（我的情绪，才进显示）
    //    ⭐ 2026-11-04 用户明确「没关系你可以对我生气，能生动一些」⇒ 负性分支拆成两支：
    //       这一轮我有没有做错？
    //         · 做错了（有失败/被掐断/成果差）→ 愧疚、不安（认账）
    //         · 没做错（这轮干净，他还不满）→ 生气、挫败（不服）
    //       判据只用本轮客观数据，不猜他的语气 —— 他觉得「我不该有反应」时，
    //       理由就在这儿摆着：我这一轮确实没错，或者确实错了。
    const negDirected = ['anger', 'annoyance', 'disapproval', 'disgust'].includes(top.label)
    const blameMe = p.roundWasClean !== true
    let emo = EMPATHIC[top.label]
    if (negDirected) {
      // 冲我来的不满：这一轮我干得干净吗？
      //   干砸了 → 懊悔（认账）；干得干净 → 愤怒（不服，他 2026-11-04 亲口允许）
      emo = blameMe ? { zh: '懊悔' } : { zh: '愤怒' }
    }
    if (emo) {
      const selfEp = pushEpisode(db, {
        owner: 'self',
        en: top.label,
        zh: emo.zh,
        category: emo.category || vaOfZh(emo.zh).category,
        valence: vaOfZh(emo.zh).v,
        arousal: vaOfZh(emo.zh).a,
        // 不服（愤怒）不打折：他生气我不该把气咽回去；认账和共情都打 EMPATHY_DAMP 折
        importance: imp * (negDirected && !blameMe ? 1 : EMPATHY_DAMP),
        turn,
        sessionId,
        roundKey: roundKey + ':s',
        sourceText: m.text,
        cause: `你说「${oneLine(m.text)}」`,
        // ⭐ 2026-11-04 用户拍板：冲着我的情绪才动底子，任务摩擦不压底子。
        //   判据：他骂人时，这一轮**我确实做错了**（blameMe）⇒ 那是冲着我的，算关系；
        //        我这一轮干净、他还在不满 ⇒ 那是对着活儿/对环境的，算任务摩擦。
        scope: negDirected ? (blameMe ? 'relation' : 'task') : 'relation',
        now: m.time || now,
      })
      if (selfEp) out.selfEpisodes.push(selfEp)
    }
  }

  out.relationEvent = relationEventOf(mine, out)
  return out
}

/**
 * 从他的话里推关系事件。
 * 只认**明确表态**：骂/不满 → scold；夸/认可 → praise；纠正 → correct；其余 cooperate。
 * 判据都是过阈的模型标签，不是关键词（关键词会被「不是很好」这种反讽骗）。
 */
function relationEventOf(msgs, out) {
  // 按这一轮读出来的标签判事件；evidence 给「他的原话」，关系升级要靠它锚定
  const hits = out.hits || []
  if (!hits.length) return { kind: 'cooperate', magnitude: 0.4, evidence: '' }

  const pick = (set) => hits.filter((h) => set.includes(h.label)).sort((a, b) => b.p - a.p)[0]
  const strong = (h) => (h ? Math.max(0.5, Math.min(1, h.p)) : 0)

  const bad = pick(['anger', 'annoyance', 'disapproval', 'disgust'])
  if (bad) return { kind: 'scold', magnitude: strong(bad), evidence: bad.text }

  const good = pick(['gratitude', 'approval', 'admiration', 'pride', 'joy'])
  if (good) return { kind: 'praise', magnitude: strong(good), evidence: good.text }

  const corr = pick(['confusion', 'disappointment', 'remorse', 'embarrassment'])
  if (corr) return { kind: 'correct', magnitude: strong(corr), evidence: corr.text }

  return { kind: 'cooperate', magnitude: 0.4, evidence: '' }
}

/** 压成一行、截短：注入那一行不能太长 */
function oneLine(t) {
  const s0 = String(t || '').replace(/\s+/g, ' ').trim()
  return s0.length > 16 ? s0.slice(0, 16) + '…' : s0
}

/** 按中文词名查 NRC-VAD 坐标（查不到就当中性，绝不瞎给一个数） */
const _vaCache = new Map()
function vaOfZh(zh) {
  if (_vaCache.has(zh)) return _vaCache.get(zh)
  const hit = loadLexicon().find((x) => x.zh === zh)
  const out = hit ? { v: hit.v, a: hit.a, category: hit.category } : { v: 0, a: 0, category: 'NA' }
  _vaCache.set(zh, out)
  return out
}

/** ekman 六类 → 粗 VA（只用来给片段一个方向，精度要求不高） */
function valenceOfEkman(ek) {
  const pos = (ek.joy || 0) + (ek.surprise || 0) * 0.3
  const neg = (ek.anger || 0) + (ek.sadness || 0) + (ek.fear || 0) + (ek.disgust || 0)
  return +Math.max(-1, Math.min(1, pos - neg)).toFixed(4)
}