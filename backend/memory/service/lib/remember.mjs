// 统一写入入口 /remember —— 用户 2026-10-31 定的口径：
//   「写入又不是你去写，是你给后端填表，后端帮你填进去，在你眼里就是你往插件里面发了几个字而已」
// 所以调用方只给 text，**域／类目／标题／摘要／向量／审计全由后端定**，并且**自动判重**：
//   与已有条目余弦 ≥ MERGE_AT ⇒ 不新建，并回那条（用户口径「重复重叠的功能就合并」）
//   ≥ NEAR_WARN_AT          ⇒ 新建，但在返回里列出近邻，提示"这事可能记过"
import { searchVector } from './recall.mjs'
import { saveItem, editItem } from './items.mjs'
import { domainOfCategory, handoverCategory, handoverWorkspace, handoverWorkspaceLabel } from './domain.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../../shared/address.mjs'

const MERGE_AT = 0.86          // 并回阈值（本轮 31 组实测：真重复都 ≥0.82，同主题不同事 <0.80）
const NEAR_WARN_AT = 0.72      // 定类目／提示近邻的阈值
const FLOW_MIN = 2             // 命中几个流水词才算"过程"而非"知识"
const FLOW = ['本轮', '这轮', '上一轮', '下一轮', '今天', '这次会话', '已完成', '已做完', '做完', '跑完',
  '处理了', '已推', '已交付', '推到', '提交', '待办', '下一步', '明天', '未做', '未闭环', '计划', '刚']

/** 判"这是知识还是流水"——规则可解释，不上模型 */
export function classifyDomain(text) {
  const words = FLOW.filter(w => String(text).includes(w))
  return { domain: words.length >= FLOW_MIN ? 'handover' : 'memory', flowWords: words }
}

const firstLine = (text) => {
  const l = String(text).split('\n').map(s => s.trim()).find(Boolean) || ''
  return l.replace(/^[#>*\-\s]+/, '').replace(/\*\*/g, '').replace(/^【.*?】/, '').trim().slice(0, 80)
}
const catExists = (db, name) =>
  db.prepare('SELECT COUNT(*) n FROM items WHERE category = ?').get(String(name)).n > 0

/**
 * @param opts { text, title?, category?, domain?, aliases?, tag?, by?, note?, dryRun? }
 */
export async function remember(db, opts = {}) {
  const text = String(opts.text || '').trim()
  if (!text) throw new Error('text 必填：把要记的话发过来就行，其余后端判')
  if (text.length < 8) throw new Error(`text 太短（${text.length} 字），至少给一句能读懂的话`)

  const auto = classifyDomain(text)
  const domain = opts.domain ? String(opts.domain) : auto.domain
  // ⚠️ 2026-11-02 修（用户指出，真漏洞）：判重检索**必须按本条自己的域过滤**。
  //    原来这里没传 domains ⇒ 向量池是**全库**，交接（102 条带向量）也在候选里。
  //    后果：记一条新知识时若和某条交接足够像（余弦 ≥ MERGE_AT），会**并进交接条目** ——
  //    知识没进竞争层反而被吞掉，这次做的 domain 判断也被白做。
  //    `items.mjs:445` 早写过这个风险（「/recall 不按 domain 过滤向量池」），
  //    但写入侧漏了；`/find` 与 `/recall` 两处已经过滤，所以检索侧没暴露。
  const near = (await searchVector(db, text.slice(0, 600), 3, { domains: [domain] }))
    .map(n => ({ id: n.id, title: n.title, category: n.category, domain: n.domain, score: Number(n.score.toFixed(3)) }))
  const top = near[0]

  // ① 判重：够像就并回，不再造新条目（`force:true` 可强行另立）
  //
  // ⚠️⚠️ 2026-11-19 修（本轮实测撞到的真 bug）：**交接一律不并**。
  //
  //    原来这里只看向量像不像 ⇒ 别人写交接时若跟我上一场足够像（余弦 ≥0.86），
  //    就直接并进**我那条**里了。实测：codex 写的那条落进了我的交接，
  //    回执写着 `ok:true`、`mode:merged`，看着像成功了。
  //    后果正是用户要避免的那件事 —— 两家交接混成一条，而且**事后看不出边界**
  //    （append 进去的那段只有一行日期，认不出是谁的）。
  //
  //    语义上也讲不通：交接是**某一场**的流水账，两场之间相似是正常的
  //    （都写 HEAD、验收数、文件名），越像越说明它们该是两条而不是一条。
  //    记忆（memory）才是"同一件事反复记就合并"，交接不是。
  if (domain !== 'handover' && !opts.category && !opts.force && top && top.score >= MERGE_AT) {
    const mode = opts.dryRun ? 'would-merge' : 'merged'
    let r = null
    if (!opts.dryRun) {
      r = await editItem(db, {
        id: top.id,
        append: `\n\n## 补（${new Date().toISOString().slice(0, 10)} 经 /remember 并回，余弦 ${top.score}）\n\n${text}\n`,
        by: opts.by || 'remember',
        note: opts.note || `/remember 自动并回（判重阈值 ${MERGE_AT}）`,
      })
    }
    return {
      ok: true, mode, action: 'merge',
      target: top, chars: text.length,
      decidedBy: `dup>=${MERGE_AT}`, near,
      ...(r ? { changed: r.changed, version: r.version, bodyLength: r.bodyLength } : {}),
      tip: '内容并进了已有条目，没新建。要强行另立一条就带 category 或 force:true',
    }
  }

  // ② 定类目：跟最近邻走，够像才敢跟；否则按域兜底
  // ⚠️ 2026-11-02 修（分库后实撞的真 bug）：**类目必须和本条自己的域一致**。
  //    实测：mem.db 里躺着 3 条 domain=memory 但类目是「交接\DSH-data」的条目 ——
  //    它们记的时候最近邻是条交接，类目就跟过去了，可域是 memory ⇒
  //    分库只搬 domain=handover，这 3 条被落在主库，成了「主库里的假交接」。
  //    规矩：最近邻的类目若属于**另一个域**，不许跟，走本域的兜底类目。
  let category, decidedBy
  if (opts.category) {
    category = String(opts.category)
    // ⚠️ 显式给类目也要校验域一致：类目属于交接域、本条却说自己是 memory ⇒ 直接拦。
    //    否则会造出「主库里的假交接」（实测已有 3 条这种脏数据）。
    const catDom = domainOfCategory(category)
    if (catDom !== domain) {
      throw new Error(
        `类目「${category}」属于 ${catDom} 域，跟本条声明的 ${domain} 域不一致。` +
        `要么把 domain 改成 ${catDom}，要么换个本域的类目。`,
      )
    }
    decidedBy = 'explicit'
  }
  else if (top && top.score >= NEAR_WARN_AT && catExists(db, top.category)
           && domainOfCategory(top.category) === domain) {
    // ⚠️ 交接域额外一条（2026-11-19）：**带了工作区、近邻却在别的工作区** ⇒ 不跟。
    //    类目决定它归哪个工作区（导出、索引都按类目分节），跟错就等于把这份交接
    //    挂到别人项目下。实测踩过：一条「统一控制台」的交接跟进了 `交接\DSH-data`。
    //    ⚠️ 没给工作区时也**不跟**：那就是"不知道自己在哪个项目"，
    //      跟个近邻等于替它猜一个 —— 猜对了没人知道是猜的，猜错了它自己也不觉得。
    //      这种情况落 `交接\未分类`，至少看得出来"这条没标工作区，该补"。
    const nearWs = domain === 'handover' ? handoverWorkspace({ category: top.category }) : ''
    const wantWs = domain === 'handover' ? String(opts.workspace || '').trim() : ''
    const sameWs = !wantWs ? false
      : handoverWorkspaceLabel(nearWs) === handoverWorkspaceLabel(wantWs)
    if (sameWs) {
      category = top.category; decidedBy = `near id=${top.id} @${top.score}`
    } else {
      category = handoverCategory(wantWs)
      decidedBy = `近邻 id=${top.id} @${top.score} 在别的工作区（${nearWs}），按本条工作区定`
    }
  } else if (top && top.score >= NEAR_WARN_AT && domainOfCategory(top.category) !== domain) {
    // 最近邻是另一个域的 ⇒ 不跟它的类目，明确说清楚为什么
    const fb = domain === 'handover' ? handoverCategory(opts.workspace) : '方法论'
    category = fb
    decidedBy = `跨域不跟（近邻 id=${top.id} 是 ${domainOfCategory(top.category)} 域的 ${top.category}），按本域兜底`
  } else {
    const fb = domain === 'handover' ? handoverCategory(opts.workspace) : '方法论'
    category = fb
    decidedBy = `fallback（最高近邻 ${top ? top.score : '无'} < ${NEAR_WARN_AT}）`
  }

  // ⚠️ 2026-11-19：交接类目必须**真的存在**才能落库（`saveItem` 会拒）。
  //    兜底算出来的 `交接\<工作区>` 第一次用时必然不存在 ⇒ 这里显式建。
  //    ⚠️ 只给交接域开这个口子：memory 域的兜底「方法论」是固定存在的，
  //      不该因为一条内容就凭空长出新类目。
  const needCreateCategory = domain === 'handover' && !catExists(db, category)

  const title = String(opts.title || firstLine(text)).slice(0, 80)
  if (opts.dryRun) {
    return {
      ok: true, mode: 'dry-run', action: 'create', title, category, domain, decidedBy, near, chars: text.length,
      // ⭐ 让调用方在预览里就看得出"这个类目还不存在、真写会顺手建出来"
      wouldCreateCategory: needCreateCategory,
    }
  }

  // ⭐ 2026-11-02 20:37 交接正文末尾自动追加开机提醒（用户定）。
  //    ⚠️ 必须加在**判重之后**（就这里）—— 若加在 text 上，所有交接都含同一段文字，
  //    判重时互相更像，会把不同交接误合并。
  //    ⚠️ 写交接有**两条路径**：/write 的 handover 分支（write.mjs）＋ CLI 的
  //    `remember --domain=handover`（这里）。实测漏过一次：只改 write.mjs 时，
  //    走 CLI 写的那条交接末尾没有这句。
  const HO_MARK = '给下一个我：开机后先按这份交接'
  const text2 = (domain === 'handover' && !text.includes(HO_MARK))
    ? text + addressTemplate('\n\n---\n（给下一个我：开机后先按这份交接 ＋ 当前工作区 ＋ {user}第一句话，去记忆库搜相关条目再动手。竞争档不进常量注入了 —— 不搜就等于失忆，而且自己不觉得。）')
    : text
  const saved = await saveItem(db, {
    title, category, domain, body: text2,
    tag: opts.tag || '常规',
    source: `填表:${opts.by || 'api'}`,
    by: opts.by || 'remember',
    note: opts.note || `/remember 自动落库（${decidedBy}）`,
    aliases: Array.isArray(opts.aliases) ? opts.aliases : undefined,
    // ⚠️ 兜底算出来的交接类目第一次用时不存在 ⇒ 由这里建（只有交接域会走到 needCreateCategory）
    createCategory: opts.createCategory === true || needCreateCategory,
    // ⭐ 4.0：作者随请求头走到底（详见 db.mjs 里 NEW_COLUMNS 那段说明）
    authorId: opts.authorId,
    authorName: opts.authorName,
  })
  return {
    ok: true, mode: 'created', action: 'create',
    id: saved.id, title: saved.title, category, domain, decidedBy, near,
    summary: saved.summary, chars: text.length,
    ...(needCreateCategory ? { createdCategory: category } : {}),
    ...(top && top.score >= NEAR_WARN_AT
      ? { warn: `注意：id=${top.id}（${top.score}）讲的是相近的事，确认不是重复` } : {}),
  }
}
