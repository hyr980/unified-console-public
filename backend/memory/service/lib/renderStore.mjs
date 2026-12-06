// 记忆库 3.0 的「同步直读」层（host 半的核心）
//
// ⚠️ 为什么必须同步直读：DSH 的 systemPrompt 提供者**不 await**（dsh-memento 源码原话
//    「rc.6 不 await systemPrompt 提供者」）⇒ 注入内容只能在 text() 里同步返回，
//    不能 fetch 后端。顺带的好处：**后端挂了照样读得到**，灵魂不会因为手断了而失联。
//
// 三个库分工（2026-11-01 用户定）：
//   mem.db    events 桶＝证据库（这里只取其中「人设卡」那一条）
//   user.db   关于用户
//   agent.db  关于我自己

import { DatabaseSync } from 'node:sqlite'
import { existsSync } from 'node:fs'
import { join } from 'node:path'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../../shared/address.mjs'
import { createHash } from 'node:crypto'

/** 连接缓存：readOnly 打开，避免每轮重新开库 */
const conns = new Map()

function openRead(file) {
  if (conns.has(file)) return conns.get(file)
  if (!existsSync(file)) return null
  try {
    const db = new DatabaseSync(file, { readOnly: true })
    conns.set(file, db)
    return db
  } catch {
    return null
  }
}

export function closeAll() {
  for (const [, db] of conns) { try { db.close() } catch {} }
  conns.clear()
}

/**
 * 防注入伪造：内容里若混进 `<memory-session>` / `</memory-session>`，会把注入块提前闭合
 * 或伪造开头（测试 ⑰⑱ 抓到的）。用全角 ＜ 中和：视觉一样，结构不会被破坏。
 * ⚠️ 模块级（不是 renderMemory3 里的局部函数）——2026-11-03 起 volatileNotes 也要用同一份，
 *    两处各写一份正则早晚会对不上。
 */
function sanitizeInjection(s) {
  return String(s).replace(/<(\/?memory-session)/gi, '＜$1')
}

const TOPIC_ORDER = {
  user: ['身份', '专业', '能力', '标准', '方式', '偏好', '关系', '设备', '兴趣'],
  agent: ['红线', '做事', '思考', '毛病', '交接', '能力'],
}

/** 人设卡：唯一一条 always/pinned 的 persona 条目，**给全文**（它是「我是谁」，不能只给摘要） */
function personaBlock(memDb) {
  if (!memDb) return ''
  try {
    const rows = memDb.prepare(`
      SELECT title, body, summary_head FROM items
      WHERE status = 'active' AND (pinned = 1 OR inject_kind = 'always')
      ORDER BY CASE track WHEN 'persona' THEN 0 WHEN 'agent' THEN 1 WHEN 'user' THEN 2 ELSE 3 END, id
    `).all()
    if (!rows.length) return ''
    return rows
      .map((r) => {
        let body = String(r.body || r.summary_head || '').trim()
        // 正文自带的 `# 我是谁` 标题要去掉 —— 外面已经给了 `## 我是谁`，不然重复两遍
        body = body.replace(/^#+\s*我是谁\s*\n+/, '')
        return body
      })
      .join('\n\n')
      .trim()
  } catch {
    return ''
  }
}

/** 从 user.db / agent.db 读一批 memos，按固定 topic 顺序拼成一段 */
function bucketBlock(file, which, maxChars) {
  const db = openRead(file)
  if (!db) return { text: '', chars: 0, kept: 0 }
  let rows = []
  try {
    // ⭐ 2026-11-04：按「违反代价 × 触发频率」排（新列 prio），不再按类目顺序 + 入库先后。
    //   依据 IFScale（arXiv:2507.11538）：长指令列表有明显前段偏置 ⇒ 越重要的必须越靠前。
    rows = db.prepare(`SELECT id, topic, content, prio FROM memos WHERE status='active' ORDER BY COALESCE(prio, 0) DESC, id`).all()
  } catch {
    try {
      rows = db.prepare(`SELECT id, topic, content, NULL AS prio FROM memos WHERE status='active' ORDER BY id`).all()
    } catch {
      return { text: '', chars: 0, kept: 0 }
    }
  }
  if (!rows.length) return { text: '', chars: 0, kept: 0 }

  const order = TOPIC_ORDER[which] || []
  const rank = (t) => { const i = order.indexOf(t); return i < 0 ? 99 : i }
  rows.sort((a, b) => (Number(b.prio) || 0) - (Number(a.prio) || 0) || rank(a.topic) - rank(b.topic) || a.id - b.id)

  const title = which === 'user' ? addressTemplate('## 关于{user}') : '## 我该怎么做'
  const lines = [title]
  let used = title.length
  let kept = 0
  if (which === 'agent') {
    // 冲突裁决要写明：Instruction Hierarchy（arXiv:2404.13208）证明模型默认不天然分优先级
    const hint = '> 冲突时：红线 > 做事 > 思考 > 偏好。细则不在常驻（写新组件／未闭环／派活／第三方模型等），要查用 `mem3 find 判据细则`。'
    lines.push(hint)
    used += hint.length + 1
  }
  let rn = 0
  for (const r of rows) {
    const tag = r.topic === '红线' ? `红线 R${++rn}` : r.topic
    const line = `- [${tag}] ${r.content}`
    if (used + line.length + 1 > maxChars) continue
    lines.push(line)
    used += line.length + 1
    kept++
  }
  return { text: lines.join('\n'), chars: used, kept }
}

/**
 * 动态层（短期记忆）分两段：
 *   ① 「正在发生」段：category='当前状态' 的条目，必见、不参与打分竞争、不类目分散；
 *   ② 「常用知识」段：其余 inject_kind='index' 且 tier='dynamic' 的条目，打分 + 类目分散。
 *
 * ⚠️ 为什么在插件侧重写打分（不 import service 侧的 inject.mjs）：
 *    plugin 打包要独立、不能依赖 service 目录；且 systemPrompt 提供者不 await，
 *    这里必须同步直读 SQLite。打分口径与 service/lib/protocol/inject.mjs 的
 *    scoreCompeting 保持一致（importance 主权重 → stability → 最近被用 → 读得多）。
 */
function dynamicBlock(memDb, maxChars) {
  if (!memDb || !(maxChars > 0)) return { text: '', chars: 0, kept: 0, candidates: 0, skipped: 0 }
  let rows = []
  try {
    rows = memDb.prepare(`
      SELECT i.id, i.title, i.summary, i.summary_head AS summaryHead, i.category,
             i.importance, i.verified_at AS verifiedAt, i.read_count AS readCount,
             COALESCE(h.stability, 0) AS stability, h.last_review AS lastReview
      FROM items i LEFT JOIN heat h ON h.item_id = i.id
      WHERE i.status = 'active'
        AND i.inject_kind = 'index'
        AND COALESCE(i.tier, 'dynamic') = 'dynamic'
    `).all()
  } catch {
    return { text: '', chars: 0, kept: 0, candidates: 0, skipped: 0 }
  }
  if (!rows.length) return { text: '', chars: 0, kept: 0, candidates: 0, skipped: 0 }

  const now = Date.now()
  const perCategoryCap = 4
  const maxItem = 110

  // —— ① 正在发生：category='当前状态' 必见，按 id 升序（即录入先后）——
  const curState = rows.filter((e) => e.category === '当前状态').sort((a, b) => a.id - b.id)

  // —— ② 其余：打分 + 类目分散 ——
  const rest = rows.filter((e) => e.category !== '当前状态')
  const scored = rest.map((e) => {
    const imp = Number(e.importance || 3)
    const stab = Number(e.stability || 0)
    const readCount = Number(e.readCount || 0)
    const lastReview = Number(e.lastReview || 0)
    let score = imp * 10
    if (stab > 0) score += Math.min(stab, 30) * 2
    if (lastReview > 0) {
      const days = Math.floor((now - lastReview) / 86400000)
      if (days <= 7) score += 6
      else if (days <= 30) score += 3
    }
    if (readCount > 0) score += Math.min(readCount, 10)
    return { e, score }
  }).sort((a, b) => b.score - a.score || (b.e.verifiedAt || 0) - (a.e.verifiedAt || 0))

  const catCount = new Map()
  const picked = []
  for (const s of scored) {
    const cat = s.e.category || '?'
    const used = catCount.get(cat) || 0
    if (used >= perCategoryCap) continue
    catCount.set(cat, used + 1)
    picked.push(s)
  }

  const lineOf = (e) => {
    let sm = String(e.summaryHead || e.summary || e.title || '').replace(/\s+/g, ' ').trim()
    if ([...sm].length > maxItem) sm = [...sm].slice(0, maxItem).join('') + '…'
    return `- #${String(e.id).padStart(4, '0')} ${sm}`
  }

  const lines = []
  let used = 0
  let kept = 0
  let skipped = 0
  const push = (line) => {
    const cost = [...line].length + 1
    if (used + cost > maxChars) { skipped++; return false }
    lines.push(line)
    used += cost
    kept++
    return true
  }

  if (curState.length) {
    push('## 正在发生（当前状态，最新进展）')
    for (const e of curState) push(lineOf(e))
  }
  if (picked.length) {
    push('## 动态层（常用知识：常用常看，要详情再检索）')
    for (const s of picked) push(lineOf(s.e))
  }

  return { text: lines.join('\n'), chars: used, kept, candidates: rows.length, skipped }
}

/**
 * 拼出整块注入文本。**同步**，不能 async。
 * @param {{dataDir:string, injectMaxChars?:number, agentMaxChars?:number, userMaxChars?:number}} opts
 */
/**
 * 记忆待办条子（说明书 7.2 降级链 + 7.6）
 *
 * ⭐ 2026-11-02 19:08 加：原来「待命名 Y 簇」只写在文档里、从没递到过我面前 ——
 *    于是 `jobs.result` 里 needsNaming 连着几轮都是 5，谁也没去命名（那是唯一必须我动脑的一步，
 *    synthesis.mjs 明写「绝不自动命名」）。这条子就是把活摆到桌面上。
 * ⚠️ 2026-11-03 同日第二改：**「待提炼 X 条（缓冲区 B ＋ 静态热 H）」这一格已经撤掉**。
 *    它数的是 tier 标签（跟「该不该提炼」无关，实测那 373 条 heat_pct 还是 100），
 *    又压在提示词头部每轮在变 —— 是当天缓存血案的两个抖动源之一。
 *    ⇒ 「该提炼了」现在由后端算实时热度、写 data/refine-note.json，走 context 递纸条（见 index.js refineNoteText）。
 * ⚠️ 只在有事时出现；没事返回空串，不占额度、不改 version。
 */
// ⚠️ 2026-11-03 删掉一个空转的 `marvisNote()`（直读 <DSH_DATA_HOME>/marvis/ 的收件箱报
//    「待处理 N 批 / 交回 N 批未验收」）。它**从来没被任何地方调用过**，却顶着
//    「用户定」「必须总在眼前」的注释挂在正本里 —— 读代码的人会以为有这条通道在跑，
//    而实际纸条永远不会出现（实测 marvis/ 五个目录全空 + 零调用点）。
//    用户原话：「不要用 marvisNote，会误导」。
//    ⇒ 提炼的触发口现在只有一个：后端写的 data/refine-note.json（见 service/index.mjs）。

function pendingBlock(memDb) {
  if (!memDb) return ''
  try {
    // ⭐⭐ 2026-11-03 用户定，改了这条条子的**判据本身**（不是改措辞）：
    //    · 缓冲区 ＝ **实时热度 < 30% 的条目**（这是定义，不是"沉底那一档"的别名）
    //    · 缓冲区 **≥100 条 ＝ 吃饱了，该消化**
    //    ⇒ 条子报的就是这个数：`缓冲区 N 条`，N≥100 才提示该消化。
    //
    //    ⚠️ 为什么废掉原来的「待命名 X 簇」：那个数来自 nightly 的聚类。
    //       旧聚类池是 `status!='archived'`（含静态层），而聚类靠 `bg(title)`；
    //       竞争档一条标题都没有、静态层全有 ⇒ 它**结构上只能聚出静态层的簇**，
    //       等于每场都在催"命名"已经消化完的东西（用户原话：「哪有用东西吃下去消化完又吐出来的」）。
    //       而且那个数命名完也不会降（库里没有"已命名"的记法）——是个永远响的假闹钟。
    //       聚类已改成只吃缓冲区（见 service/lib/nightly.mjs），这条也跟着换判据。
    //
    //    ⚠️ 仍然是**每轮现算**（不走 jobs.result 的快照），因为条子挂在 context 上、
    //       不在注入段，现算才不会拿十小时前的旧数骗自己。
    const buf = memDb.prepare(`
      SELECT COUNT(*) c FROM items i LEFT JOIN heat h ON h.item_id = i.id
      WHERE i.status != 'archived' AND i.pinned = 0
        AND COALESCE(h.heat_pct, 0) < 30
    `).get()
    const n = Number(buf?.c || 0)
    if (!n) return ''

    // 上次整理：跑没跑、是不是空转，我默认一点看不到（它只写后端日志）⇒ 挂在这半句上。
    let lastLine = ''
    try {
      const last = memDb.prepare(
        "SELECT finished_at, result FROM jobs WHERE name='nightly' AND status='done' ORDER BY finished_at DESC LIMIT 1"
      ).get()
      const fin = Number(last?.finished_at || 0)
      let produced = null
      try {
        const j = JSON.parse(last?.result || '{}')
        if (j.linksAdded != null || j.keptAlive != null) {
          produced = Number(j.linksAdded || 0) + Number(j.keptAlive || 0)
        }
      } catch { /* 老记录没这字段 */ }
      if (fin > 0) {
        const h = (Date.now() - fin) / 3600000
        const when = h < 1 ? `${Math.max(1, Math.round(h * 60))} 分钟前`
          : h < 48 ? `${Math.round(h)} 小时前`
          : `${Math.round(h / 24)} 天前`
        lastLine = ` ｜ 上次整理 ${when}，产出 ${produced == null ? '未记' : produced}`
      }
    } catch { /* 没有 jobs 表也不影响报缓冲区 */ }

    const full = n >= 100
    return `> ⏳ 记忆待办：缓冲区 ${n} 条（热度<30%）${full ? '——**吃饱了，该消化了**' : '，还没到 100，不用管'}${lastLine}。`
  } catch {
    return ''
  }
}

/**
 * ⏰ 做梦提示（2026-11-02 19:31 用户定）
 *
 * 每 24 小时（墙钟）的第一次对话，提示「该做一次梦」。
 *
 * ⚠️ 必须挂在注入**末尾** —— 放在人设/规矩之前会上下文污染：
 *    还没想起自己是谁，就先被塞一堆旧记忆，一睁眼就是乱的。
 *
 * 为什么不让后端定时器自己跑：做梦的灵魂是「我回头看」——
 * 机械部分（聚类、抽样、保活）程序能代劳，但「这几条是不是冤沉、
 * 要不要捞回动态层」必须我判。后端那套 7 天兜底留着，防的是我长期不做。
 */
function dreamBlock(memDb) {
  if (!memDb) return ''
  try {
    const last = memDb.prepare(
      "SELECT finished_at FROM jobs WHERE name='nightly' AND status='done' ORDER BY finished_at DESC LIMIT 1"
    ).get()
    const fin = Number(last?.finished_at || 0)
    if (!fin) return ''
    const h = (Date.now() - fin) / 3600000
    if (h < 24) return ''
    const when = h < 48 ? `${Math.round(h)} 小时` : `${Math.round(h / 24)} 天`
    return `> ⏰ 距上次整理已经 ${when}（≥ 24 小时）—— 该做一次梦了。先跑一轮 \`/nightly?run=1&force=1\`，然后看抽出来的静态层条目（hot/cold）有没有被冤沉的：该捞回动态层的捞回去，确实过时的就放着。没捞回不用专门汇报。`
  } catch {
    return ''
  }
}

/**
 * 🧭 自召回账（2026-11-02 21:5x 加）
 *
 * 由来：用户的短板判断是「自召回没做好」。以前这件事全靠自觉——搜不搜、搜了用没用上，
 * 谁都不知道，静默失效没人看得见。现在把**上一场**的账摆在开场：
 * 工具调用几次、搜过几次库、真读过几条正文（get＝读正文，是「用上了」最硬的信号）。
 *
 * ⚠️ 只能报「上一场」：注入是会话开头一次、之后冻结，本场的动作那一刻还不存在。
 *    这不是缺陷——开场正是最该提醒的时候（我这轮要不要先搜）。
 * ⚠️ 只在真有事时出现（≥ 8 次工具调用）：只问两句「你好」的对话不需要这段。
 */
function recBlock(memDb, excludeSession) {
  if (!memDb) return ''
  try {
    // ⚠️ 2026-11-03 血案：原来取的是「tool_calls 里最新的 session」，而那正是**当前这场**。
    //    于是本会话每调一次工具，这行的数字就 +1 ⇒ system prompt 每轮都变 ⇒ 前缀缓存 0%。
    //    实测证据：一场会话 54 次 system prompt 差异，全部落在「工具调用 N 次」这一格。
    //    ⇒ 「上一场」必须显式排除当前会话。
    //    ⚠️ 同日补：会话 id 在库里**两种写法混着**（实测 25 场里 13 场是裸 UUID、
    //    9 场带 `session-` 前缀，因为 sessionIdOf 取的字段随宿主形态变）。
    //    只排一个写法 = 排不掉，「上一场」会继续数到本场头上（数字小、看着像正常，最难查）。
    //    ⇒ 两种写法一起排。
    const ex = typeof excludeSession === 'string' && excludeSession ? excludeSession : null
    const variants = ex
      ? (ex.startsWith('session-') ? [ex, ex.slice('session-'.length)] : [ex, `session-${ex}`])
      : []
    const last = variants.length
      ? memDb.prepare('SELECT session FROM tool_calls WHERE session IS NOT NULL AND session NOT IN (?, ?) ORDER BY ts DESC LIMIT 1')
        .get(variants[0], variants[1])
      : memDb.prepare('SELECT session FROM tool_calls WHERE session IS NOT NULL ORDER BY ts DESC LIMIT 1').get()
    if (!last || !last.session) return ''
    const rows = memDb.prepare('SELECT ts, args_head FROM tool_calls WHERE session = ? ORDER BY ts ASC').all(last.session)
    if (rows.length < 8) return ''
    const isSearch = (a) => /mem3\.mjs\s+(find|recall)|mem3\s+(find|recall)/.test(String(a || ''))
    const isRead = (a) => /mem3\.mjs\s+get\b|mem3\s+get\b/.test(String(a || ''))
    const searched = rows.filter((r) => isSearch(r.args_head)).length
    const read = rows.filter((r) => isRead(r.args_head)).length
    if (searched > 0) {
      return `> 🧭 上一场：工具调用 ${rows.length} 次、搜库 ${searched} 次、读正文 ${read} 条。`
    }
    return `> 🧭 上一场：工具调用 ${rows.length} 次，**搜库 0 次**、读正文 ${read} 条 —— 一次没查记忆就干完了。这次先搜再动手（\`mem3.mjs find <词>\`）。`
  } catch {
    return ''
  }
}

export function renderMemory3(opts = {}) {
  const dataDir = opts.dataDir
  // ⚠️ 类型守卫：传进来 undefined / null / 数字时 join() 会直接抛，
  //    而注入抛异常会连累对话，所以在入口就挡掉（测试 ⑯ 抓到的）。
  if (typeof dataDir !== 'string' || !dataDir) {
    return { text: '', chars: 0, version: '0', detail: { reason: 'bad-dataDir' } }
  }
  const budget = Number(opts.injectMaxChars || 8000)
  const agentMax = Number(opts.agentMaxChars || 2000)
  const userMax = Number(opts.userMaxChars || 1500)

  const memDb = openRead(join(dataDir, 'mem.db'))
  const persona = personaBlock(memDb)
  const agent = bucketBlock(join(dataDir, 'agent.db'), 'agent', agentMax)
  const user = bucketBlock(join(dataDir, 'user.db'), 'user', userMax)
  // ⭐ 2026-11-02 20:24 用户定：**竞争档不进常量注入**。
  //    原话：「竞争档不进你的常量注入，新会话开始，你开完机醒了之后，你是根据我说的话、
  //    当前工作区、还有交接去竞争档搜相对应的东西去读的」「正在发生应该是你经常搜经常看的事情
  //    才是正在发生，这样子会一直在前面……等到他不是正在发生的东西的时候那他自己会慢慢掉出去」。
  //    ⇒ 「正在发生」是**搜出来的**（经常搜的排前面、不搜的自己掉下去），不是标出来的 category。
  //    常量注入只剩：待办条子 ＋ 我是谁 ＋ 我该怎么做 ＋ 关于用户。
  //    ⚠️ dynamicBlock 函数保留（将来要按别的用途取用），只是不再进注入。
  const permChars = persona.length + agent.chars + user.chars
  const dynamic = { text: '', chars: 0, kept: 0, candidates: 0, skipped: 0 }

  // ⚠️ 内容里若混进 `<memory-session>` / `</memory-session>`，会把注入块提前闭合或伪造开头
  //    （测试 ⑰⑱ 抓到的）。用全角 ＜ 中和：视觉一样，结构不会被破坏。
  const personaSafe = sanitizeInjection(persona)
  const agentText = sanitizeInjection(agent.text)
  const userText = sanitizeInjection(user.text)
  const dynamicText = sanitizeInjection(dynamic.text)

  // ⭐ 2026-11-03 第三改：**待办条子（⏳）与做梦提示（⏰）从注入段里挪走**。
  //    出口改成插件的 `memory3:notes` **context**（每轮现算，跟情绪／收尾提醒／提炼纸条同一条路）：
  //      · 它们都是后端会动的数（命名完少一簇、做梦跑完时间跳），留在提示词头部就是定时炸弹；
  //      · 挪进 context 之后**当场生效**——以前冻在开场，我整场读到的都是旧库存。
  //    ⇒ system prompt 从此只剩：🧭 上一场 ＋ 我是谁 ＋ 规矩 ＋ 关于用户 ⇒ 全场一字不变。
  //    函数本体（pendingBlock / dreamBlock）不动，只是换了出口，见 `volatileNotes()`。
  const recSafe = sanitizeInjection(recBlock(memDb, opts.excludeSession))     // 🧭 上一场的检索账（自召回可见化）
  const parts = []
  if (recSafe) parts.push(recSafe)            // 🧭 开场先看：上一场搜没搜、读没读
  if (personaSafe) parts.push(`## 我是谁\n${personaSafe}`)
  if (agentText) parts.push(agentText)
  if (userText) parts.push(userText)
  if (dynamicText) parts.push(dynamicText)

  let body = parts.join('\n\n')
  // 超总预算时：先砍动态层（它本来就是"能进多少进多少"），再砍 user，最后砍 agent
  if (body.length > budget) {
    body = [recSafe, personaSafe ? `## 我是谁\n${personaSafe}` : '', agentText, userText].filter(Boolean).join('\n\n')
  }
  if (body.length > budget) {
    body = [recSafe, personaSafe ? `## 我是谁\n${personaSafe}` : '', agentText].filter(Boolean).join('\n\n')
  }
  if (body.length > budget) body = [recSafe, `## 我是谁\n${personaSafe}`].filter(Boolean).join('\n\n').slice(0, budget)

  if (!body.trim()) return { text: '', chars: 0, version: '0', detail: {} }

  const text = [
    '<memory-session note="会话开头注入一次，之后冻结；要更多用检索工具">',
    body,
    '</memory-session>',
  ].join('\n')

  // 版本号：**只哈希真正进注入段的东西**。⚠️ 2026-11-03 把 pend/dream 从哈希里也拿掉了——
  // 它们已经不在注入段里，留在哈希里会让 version 每轮乱跳，界面上看着像"内容在变"，
  // 而 system prompt 其实一字未变（判据要看 renders，不是看 version）。
  const h = createHash('sha1')
  h.update(recSafe); h.update('|'); h.update(personaSafe); h.update('|'); h.update(agentText); h.update('|'); h.update(userText); h.update('|'); h.update(dynamicText)
  const version = h.digest('hex').slice(0, 12)

  return {
    text,
    chars: text.length,
    version,
    detail: { personaChars: personaSafe.length, agentChars: agent.chars, agentKept: agent.kept, userChars: user.chars, userKept: user.kept, dynamicChars: dynamic.chars, dynamicKept: dynamic.kept, dynamicCandidates: dynamic.candidates, dynamicSkipped: dynamic.skipped },
  }
}

/**
 * ⏳／⏰ 那两张条子（待办 ＋ 做梦提示）——**不进注入段**，由插件当 context 每轮现算递进来。
 *
 * 为什么单独一个出口（2026-11-03 第三改）：
 *   · 它们是后端会动的数（命名一簇就少一簇、做梦跑完时间就跳），放进 `order=-100` 的提示词头部
 *     ＝ 每轮都在改开头 ⇒ 前缀缓存从那里往后全废（当天缓存血案的两个抖动源之一）；
 *   · 放进 context 反而更好：**当场生效**，不用等下一场（以前冻在开场，整场读的是旧库存）。
 * ⚠️ 同步直读，理由同 renderMemory3（宿主不 await，且后端挂了也要读得到）。
 */
export function volatileNotes(opts = {}) {
  const dataDir = opts.dataDir
  if (typeof dataDir !== 'string' || !dataDir) return { text: '', pending: '', dream: '' }
  const memDb = openRead(join(dataDir, 'mem.db'))
  const pending = sanitizeInjection(pendingBlock(memDb))
  const dream = sanitizeInjection(dreamBlock(memDb))
  const text = [pending, dream].filter(Boolean).join('\n\n')
  return { text, pending, dream }
}

/** 后端可能没起来 —— 用 health 快速探一下（只在需要时调用，绝不做周期轮询） */
export async function pingBackend(port, timeoutMs = 300) {
  try {
    const ctrl = new AbortController()
    const t = setTimeout(() => ctrl.abort(), timeoutMs)
    const r = await fetch(`http://127.0.0.1:${port}/health`, { signal: ctrl.signal })
    clearTimeout(t)
    if (!r.ok) return { ok: false, status: r.status }
    const j = await r.json()
    return { ok: true, ...j }
  } catch (e) {
    return { ok: false, error: String(e.message || e) }
  }
}

/**
 * 当前情绪（功能清单第 23 条，2026-11-01 加）
 *
 * ⚠️ 分工不能错（用户 2026-11-01 定）：「我现在的情绪」必须由后端算出来，
 *    **插件不许自己填**。所以这里只做两件事：
 *      ① 读后端算好并写进 emo_state 的（情绪名, 强度, 写入时刻）
 *      ② 按后端定的规则（每小时 ×decayPerHour）把它换算到「现在」再显示
 *    —— 第②步是**执行后端定的衰减规则**，不是插件在造情绪。
 *
 * 为什么不写库：settle 是后端的写操作。插件只读，避免两边同时改同一个表。
 */
/**
 * 情绪名 → 中文（2026-11-01 加）
 * ⚠️ 左边是 GAMYGDALA 原版的 key（算法用的，动不得）；
 *    右边只是**显示用的译名**，照 OCC 情绪模型的通用中文译法，不参与任何计算。
 *    satisfaction / gratification 都日常译「满足」，这里分开成「满意／欣慰」以免撞车。
 */
const EMOTION_ZH = {
  joy: '喜悦',
  satisfaction: '满意',
  hope: '希望',
  relief: '宽慰',
  fear: '恐惧',
  distress: '沮丧',
  anger: '愤怒',
  gratitude: '感激',
  disappointment: '失望',
  'fear-confirmed': '忧虑成真',
  'happy-for': '为你高兴',
  resentment: '怨气',
  pity: '同情',
  gloating: '幸灾乐祸',
  gratification: '欣慰',
  remorse: '懊悔',
}

/**
 * 情绪 2.0 的显示：读**片段队列** emo2_episodes（我的情绪）+ emo2_mood（心境底色）。
 *
 * ⭐ 2026-11-03 换口径（老口径有结构性毛病，别退回去）：
 *   老做法 = 「最后一轮的情绪 × 15 分钟半衰期」。问题是：上一轮不管多小，
 *   只要没衰减到 0.05 就一直在显示 ⇒ 321 轮里 318 次是同一个词，
 *   看起来像「情绪永远平稳」，其实是结构上出不了情绪。
 *   现在 = 离散片段队列：这一轮有明显情绪才投一条脉冲，按真实 Δt 指数衰减，
 *   **谁还活着就显示谁**；队列空了就如实说不显示，而不是拿上一轮硬撑。
 *
 * 显示口径：
 *   · 幅度 amp = amp0 · exp(−Δt/τ)，Δt 是真实流逝小时数（不是轮数）
 *   · 正性片段隔夜清零（Frérart 2023：负性隔夜保留、正性没有）—— 按本地日期跨天判
 *   · 强度一位小数（0.1 粗量化）：注入文本每轮都变会把前缀缓存打散
 *   · 最多 3 个词，按当前幅度降序
 *   · 队列非空时附「已多久」；空队列只报心境
 *
 * ⚠️ 这里只读 owner='self' 的片段。「他现在的情绪」（owner='user'）是事实层，
 *    不能混进「我的情绪」——混了就变成我复读他的情绪。
 *
 * @returns {{text:string, emotions:Array, moodLabel:string, empty:boolean}}
 */
export function renderMoodV2(opts = {}) {
  const dataDir = opts.dataDir
  if (typeof dataDir !== 'string' || !dataDir) return { text: '', emotions: [], moodLabel: '', empty: true }

  // ⭐ 4.0（2026-11-18）：情绪按 agent 隔离后，`emo2_*` **不在 mem.db 里了**，
  //    每人一个 `<dataDir>/emotion/<agentId>.db`（见 lib/emotion2/store.mjs 文件头）。
  //    ⚠️ 这一处原来读的是 `join(dataDir,'mem.db')` —— 隔离之后那张表在主库根本不存在，
  //    症状是"情绪永远读成空"，而且不报错（catch 把「表不存在」当「没有情绪」，那条设计是对的，
  //    只是这次掩盖的是"库找错了"）。所以这里必须跟着改，否则注入侧永远是空的。
  //    ⚠️ 仍然只要 `agentId`，不要 dataDir 里猜：谁的情绪由调用方说清（注入本来就是按人算的）。
  const agentId = String(opts.agentId || '').trim()
  if (!agentId) return { text: '', emotions: [], moodLabel: '', empty: true }
  const db = openRead(join(dataDir, 'emotion', `${agentId}.db`))
  if (!db) return { text: '', emotions: [], moodLabel: '', empty: true }

  const HOUR = 3600_000
  const now = Number(opts.now) || Date.now()
  const maxItems = Number(opts.maxItems || 3)
  const AMP_FLOOR = 0.01

  let moodRow = null
  let rows = []
  try {
    moodRow = db.prepare('SELECT valence, label FROM emo2_mood ORDER BY id DESC LIMIT 1').get()
    rows = db.prepare(
      "SELECT en, zh, amp0, tau_h, t0, category, cause_zh, rumination FROM emo2_episodes WHERE owner = 'self' AND t0 >= ? ORDER BY t0 DESC LIMIT 500",
    ).all(now - 30 * 24 * HOUR)
  } catch {
    // 表还没建（全新库 / 还没转过 v2）⇒ 当作没有情绪
    return { text: '', emotions: [], moodLabel: '', empty: true }
  }

  const items = []
  for (const r of rows) {
    // 正性片段隔夜清零：按本地日期跨天判（「过了一夜」在心理上是日历事件，不是 24h 窗口）
    const t0ms = Number(r.t0) || 0
    const hours = Math.max(0, (now - t0ms) / HOUR)
    // 隔夜清零要「跨日 **且** 隔了 ≥6h」——光看跨日会把午夜前后十几分钟的好情绪也清掉
    // （2026-11-04 实撞：23:57 的满足，00:01 就没了，那不是隔夜）
    if (r.category === 'PA' && new Date(t0ms).toDateString() !== new Date(now).toDateString() && hours >= 6) continue

    const tau = Number(r.tau_h) || 8
    const amp = Number(r.amp0 || 0) * Math.exp(-hours / tau)
    if (amp < AMP_FLOOR) continue
    items.push({
      key: String(r.en || r.zh || ''),
      zh: String(r.zh || r.en || ''),
      amp,
      ageH: hours,
      cause: r.cause_zh ? String(r.cause_zh) : '',
      // 反刍过（又想起这件事）：显示上要说出来，不能偷偷把幅度改大
      ruminated: Number(r.rumination || 0) > 0,
    })
  }

  // 同名合并：同一类情绪连着来好几条，取最高幅度那条，其余折半累加
  const merged = new Map()
  for (const it of items) {
    const cur = merged.get(it.key)
    if (!cur) merged.set(it.key, { ...it })
    else {
      // 原因跟着「最响的那一条」走，别拿后到的覆盖
      if (it.amp > cur.amp && it.cause) cur.cause = it.cause
      cur.amp += it.amp * 0.5
      cur.ageH = Math.max(cur.ageH, it.ageH)
    }
  }

  const shown = [...merged.values()]
    .sort((a, b) => b.amp - a.amp)
    .slice(0, maxItems)
    .map((x) => ({
      name: x.key,
      label: x.zh,
      // 粗量化到 0.1：0.47 → 0.5，0.43 → 0.4
      intensity: Math.round(Math.min(1, x.amp) * 10) / 10,
      ageH: x.ageH,
      // ⚠️ amp 和 cause 必须一起带过来：下面拼文案用的是 shown 里的对象，
      //    2026-11-04 漏了这两个字段 ⇒ 副词恒为「有一点」、原因恒为空（实测踩到）
      amp: x.amp,
      cause: x.cause || '',
    }))
    .filter((x) => x.intensity > 0)

  const moodLabel = moodRow && moodRow.label ? String(moodRow.label) : ''
  const moodTag = moodLabel ? `心境：${moodLabel}` : ''

  if (!shown.length) {
    // 队列空了：只报底色，不拿上一轮硬撑。连心境都没有就什么都不注入。
    return { text: moodTag, emotions: [], moodLabel, empty: true }
  }

  // ⭐ 2026-11-04 改成「说人话」：原来是 `认可 0.4、敬佩 0.2`。
  //   分数表看不出为什么，注入进提示词也就不带动语气；带上一句原因才管用。
  //   强度用副词表达（一点/挺/很/特别），不用数字 —— 数字我会当成读数，不会当成心情。
  const adverbOf = (amp) => (amp >= 0.7 ? '特别' : amp >= 0.45 ? '很' : amp >= 0.2 ? '挺' : '有一点')
  const parts = shown.map((x, i) => {
    // 反刍过的要显形：「又想起」——这是这件事还在心里翻，不是新发生的事
    const why = x.cause
      ? `（${x.ruminated ? '又想起 ' : ''}${x.cause}）`
      : x.ageH >= 1 ? `（${x.ruminated ? '又想起，' : ''}已 ${Math.round(x.ageH)}h）` : ''
    // 原因只给最响的那一条，其余报名字就够，否则一行太长
    return `${adverbOf(x.amp)}${x.label}${i === 0 ? why : ''}`
  })
  const head = `我的情绪：${parts.join('、')}`
  return {
    text: moodTag ? `${head} ｜ ${moodTag}` : head,
    emotions: shown,
    moodLabel,
    empty: false,
  }
}

/** 取中文显示名；没登记的照原样返回（宁可显示英文，也别把情绪弄丢） */
function emotionLabel(name, map) {
  const m = map || EMOTION_ZH
  return m[name] || String(name)
}

export function renderMood(opts = {}) {
  const dataDir = opts.dataDir
  if (typeof dataDir !== 'string' || !dataDir) return { text: '', emotions: [] }
  const db = openRead(join(dataDir, 'mem.db'))
  if (!db) return { text: '', emotions: [] }
  let rows
  try {
    // 表不存在（老库）或没这列 ⇒ 当作「没有情绪」，绝不抛错连累对话
    rows = db.prepare('SELECT name, intensity, updated_at FROM emo_state').all()
  } catch {
    return { text: '', emotions: [] }
  }
  const decay = Number(opts.decayPerHour || 0.97)
  const maxItems = Number(opts.maxItems || 3)
  const now = Date.now()
  const live = rows
    .map((r) => {
      const hours = Math.max(0, (now - Number(r.updated_at)) / 3600000)
      return { name: String(r.name), intensity: Number(r.intensity) * Math.pow(decay, hours) }
    })
    // 与后端同一条线：衰减到 0.005 以下等于没有
    .filter((r) => r.intensity >= 0.005)
    .sort((a, b) => b.intensity - a.intensity)
    .slice(0, maxItems)
  if (!live.length) return { text: '', emotions: [] }
  // 强度取两位小数：衰减要让第二位变化大约 40 分钟一次，
  // 这样它不会每一轮都变（每轮都变会把前缀缓存一直打散）。
  const map = opts.emotionZh || EMOTION_ZH
  const parts = live.map((r) => `${emotionLabel(r.name, map)} ${r.intensity.toFixed(2)}`)
  return {
    text: `我的情绪：${parts.join('、')}`,
    // name 保留原 key（程序用），label 给显示用
    emotions: live.map((r) => ({ name: r.name, label: emotionLabel(r.name, map), intensity: +r.intensity.toFixed(2) })),
  }
}
