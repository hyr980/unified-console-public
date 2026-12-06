// 目录树上的「填表」：一套参数，按路径落进不同的表（2026-11-02 用户定 B 方案）
//
// 用户的原则：
//   「你填每一种表都得分开，这样子日志也好记，你之后想看自己填了啥你也好认」
//   但同时 —— 对调用方来说，**动作是同一个**：往某个目录里填一条。
//   参数不该因为目录不同就换成另一套（那是把存储细节泄漏给调用方）。
//
// 所以本文件只做一件事：**把统一的入参翻译成各存储自己的写法**。
//   static/memory       → mem.db 的 items（走 remember，自动判重/定类目/建向量）
//   static/handover     → **handover.db 的 items**（2026-11-02 起物理分库）
//   dynamic/persona     → mem.db 的 items，pinned=1 + inject_kind='always'
//   dynamic/compete     → mem.db 的 items，inject_kind='index' + tier='dynamic'
//   dynamic/builtin/*   → memos 表（agent.db / user.db）
//
// ⭐ 为什么交接要写进另一个库（用户 2026-11-02）：
//   「你不分库的话在同一个库你索引有可能会搜到交接文件的」。
//   实测过两回：判重把新知识并进交接条目、交接的 115 条向量挤占检索候选。
//   所以 handover 分支**必须换 db 连接**，不是换个 domain 参数就完事 ——
//   同一个连接写进去，它就还在那个库里，分域只是约定，分库才是保证。
//
// 统一入参：
//   path   必填，写去哪
//   text   必填，要记的话
//   title  可选，一句话标题（items 用 title；memos 用 topic）
//   topic  可选，memos 的分组名（不给就用 title，再不给按路径默认）
//   force  可选，强制另立条目不并回
//   dryRun 可选，只预演不落库
//
// ⚠️ 返回里必须带 path/target（写进了哪张表），否则调用方不知道"我这次填的是哪张表"。

import { normalizePath, canWrite, TREE } from './tree.mjs'
import { save as saveMemo } from './buckets.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../../shared/address.mjs'

// memos 的 topic 只能在这几个里（buckets.renderInject 按 topic 分组决定注入顺序）
// ⭐ 2026-11-02 18:52 补：原来只列 6 个，可 agent.db 里实际住着「输出」12 条、
//    「演化」6 条 —— 注入侧一直按 8 组渲染，写入侧却收窄了，
//    结果是我写「输出」类规矩会被判「topic 不合法」。两边对齐成 8 个。
const AGENT_TOPICS = ['红线', '做事', '思考', '毛病', '交接', '能力', '输出', '演化']
const USER_TOPICS = ['身份', '专业', '能力', '标准', '方式', '偏好', '关系', '设备', '兴趣']

/** 按路径给出写入策略；路径非法或不可写就抛错（调用方自己 catch） */
function planFor(path) {
  const p = normalizePath(path)
  const node = TREE[p]
  if (!node) throw new Error(`没有这个目录：${p || '/'}`)
  const w = canWrite(p)
  if (!w.ok) throw new Error(w.error)

  if (p === 'static/memory') return { path: p, kind: 'items', domain: 'memory' }
  if (p === 'static/handover') return { path: p, kind: 'items', domain: 'handover' }
  if (p === 'dynamic/persona') return { path: p, kind: 'items', domain: 'memory', preset: 'persona' }
  if (p === 'dynamic/compete') return { path: p, kind: 'items', domain: 'memory', preset: 'compete' }
  if (p === 'dynamic/builtin/agent') return { path: p, kind: 'memos', which: 'agent', topics: AGENT_TOPICS }
  if (p === 'dynamic/builtin/user') return { path: p, kind: 'memos', which: 'user', topics: USER_TOPICS }
  throw new Error(`${node.label || p} 不是可以写入的表`)
}

/**
 * 往某个目录填一条。
 *
 * @param {object} db      主库连接（items 用）
 * @param {object} input   { path, text, title, topic, force, dryRun }
 * @param {object} deps    { remember } —— 注入 remember 函数，避免循环依赖
 */
export async function writeTo(db, input = {}, deps = {}) {
  const text = String(input.text || '').trim()
  if (!text) throw new Error('text 必填：要记的话发过来')
  const plan = planFor(input.path)
  const dryRun = input.dryRun === true

  // ── memos 两库：只写不检索 ──
  if (plan.kind === 'memos') {
    const topic = String(input.topic || input.title || '').trim() || defaultTopicFor(plan, text)
    if (!plan.topics.includes(topic)) {
      throw new Error(`topic「${topic}」不合法，${plan.which} 库只允许：${plan.topics.join(' / ')}`)
    }
    // ⚠️ 3.1：agent 桶按 agent 分文件。写的时候必须说清写谁的 ——
    //    不给就是默认 agent（存量 agent.db），不猜「当前是谁」。
    const agentId = input.agentId
    const tableName = plan.which === 'agent' ? `memos@agents/${agentId || 'lead'}.db` : 'memos@user.db'
    if (dryRun) {
      return { ok: true, dryRun: true, path: plan.path, table: tableName, topic, chars: text.length }
    }
    const r = saveMemo(plan.which, { topic, content: text, detail: input.detail || null }, agentId)
    return {
      ok: true, path: plan.path, table: tableName,
      id: r.id, topic, idempotent: r.idempotent === true, chars: text.length,
      hint: r.idempotent ? '同样的话已经在库里，没重复写' : undefined,
    }
  }

  // ── items：四种预置 ──
  // 共同点：都走 remember（自动判重、定类目、建向量），差异只在几个字段
  if (typeof deps.remember !== 'function') throw new Error('内部错误：没注入 remember')

  const opts = {
    text,
    by: input.by || 'tree',
    ...(input.title ? { title: input.title } : {}),
    ...(input.category ? { category: input.category } : {}),
    ...(input.force ? { force: true } : {}),
    ...(dryRun ? { dryRun: true } : {}),
    // ⭐ 2026-11-19：工作区跟着一路走到底 —— 交接类目 `交接\<工作区>` 就靠它算
    ...(input.workspace || input.ws || input['工作区'] ? { workspace: String(input.workspace || input.ws || input['工作区']) } : {}),
  }

  // ② static/handover：写到**独立库** handover.db —— 不是换个 domain 参数就完事。
  //    理由：同一个连接写进去，条目就还在那个库里；分域只是约定，分库才是保证
  //    （2026-11-02 实测过：判重把新知识并进交接条目、交接向量挤占检索候选）。
  //    域仍显式传 handover：交接库里的条目 domain 也要是 handover，
  //    将来若把两个库合回来或做导出，域字段仍然是对的。
  if (plan.domain === 'handover') {
    const hdb = deps.handoverDb
    if (!hdb) throw new Error('内部错误：没注入 handoverDb（交接库连接）')
    // ⭐ 2026-11-02 20:28 用户定：写交接时**自动在末尾追加一句开机提醒**。
    //    原话：「你填完交上去的时候，后端自动帮你加一句新会话记得根据交接内容、
    //    当前工作区、还有用户的话去搜一下短期记忆……再加上永久层里面的那一句，不就很保险了吗」
    //    两层保险：永久层那句管"我自己记得要搜"，这句管"活到下一会话时它还在眼前"。
    //    去重：正文里已经有这句就不再追加（同一个交接被改写时不会叠出好几遍）。
    const HINT = addressTemplate('\n\n---\n（给下一个我：开机后先按这份交接 ＋ 当前工作区 ＋ {user}第一句话，去记忆库搜相关条目再动手。竞争档不进常量注入了 —— 不搜就等于失忆，而且自己不觉得。）')
    const MARK = '给下一个我：开机后先按这份交接'
    const rawText = String(opts.text || '')
    const text2 = rawText.includes(MARK) ? rawText : rawText + HINT
    const r = await deps.remember(hdb, { ...opts, text: text2, domain: 'handover' })
    return tag(r, plan.path, 'items@handover.db(handover)')
  }

  // ① static/memory：没有预置、域又是 memory ⇒ 完全交给自动判定
  if (!plan.preset) {
    const r = await deps.remember(db, { ...opts, domain: 'memory' })
    return tag(r, plan.path, 'items@mem.db(memory)')
  }

  // ③ persona / compete：先按普通写入，再把分层字段补上
  // ③ persona / compete：先按普通写入，再把分层字段补上
  //    （remember 不认识 pinned / inject_kind，这些是「放进哪个目录」的语义，
  //      属于本层的职责，不该让 remember 去猜）
  // ⚠️ 并回已有条目时不能乱改它的分层：那时 r.mode='merge'、r.target.id 是**别人的** id，
  //    把别人标成 persona 就闯大祸了。只对「这次新建的」补字段。
  const r = await deps.remember(db, { ...opts, domain: 'memory' })
  const created = r && (r.mode === 'created' || r.action === 'create')
  const id = created ? r.id : null
  if (id && !dryRun) {
    if (plan.preset === 'persona') {
      db.prepare("UPDATE items SET pinned=1, inject_kind='always' WHERE id=?").run(id)
    } else if (plan.preset === 'compete') {
      // ⚠️ 2026-11-03：不再写 'index'（那等于让条目参与每轮注入）。
      //    真正「进池子」走 POST /pool（带工作区＋event_kind）；这条老路只保留 tier 标记。
      db.prepare("UPDATE items SET inject_kind='none', tier='dynamic' WHERE id=?").run(id)
    }
  }
  const out = tag(r, plan.path, `items@mem.db(${plan.preset})`)
  if (!created && r && r.mode === 'merge') {
    out.note = '内容并回了已有条目，没有新建 —— 所以没给它打分层标记（不能把别人的条目改层）'
  }
  return out
}

/** 给返回打上「写进了哪张表」的标记 —— 用户要的「自己填了啥好认」 */
function tag(r, path, table) {
  if (!r || typeof r !== 'object') return { ok: true, path, table, raw: r }
  return { ...r, path, table }
}

/** 没给 topic 时按内容猜一个（很粗，只为了避免必填报错） */
function defaultTopicFor(plan, text) {
  // memos 的 topic 是**分组名**，不是内容摘要。猜不准就落到最后一个通用组
  const t = String(text)
  if (plan.which === 'agent') {
    if (/红线|禁止|不许|绝不/.test(t)) return '红线'
    if (/思考|思维|判断/.test(t)) return '思考'
    if (/毛病|容易|偏小|估不准/.test(t)) return '毛病'
    if (/交接|收尾|换会话/.test(t)) return '交接'
    return '做事'
  }
  if (/身份|学生|学号|姓名/.test(t)) return '身份'
  if (/专业|方向/.test(t)) return '专业'
  if (/偏好|喜欢|讨厌/.test(t)) return '偏好'
  if (/标准|验收/.test(t)) return '标准'
  if (/设备|机器|显卡/.test(t)) return '设备'
  return '方式'
}

/** 列出某个可写目录接受什么（给界面/CLI 做提示用） */
export function writeSpec(path) {
  try {
    const plan = planFor(path)
    if (plan.kind === 'memos') {
      return { ok: true, path: plan.path, table: `memos@${plan.which}.db`, params: ['text', 'topic', 'title'], topics: plan.topics }
    }
    // ⚠️ 交接走另一个库（handover.db）—— 这里报错表和域的话，
    //    调用方会以为「交接也是写进 mem.db 的 memory」，分库就白分了。
    const isHo = plan.domain === 'handover'
    return {
      ok: true, path: plan.path,
      table: isHo ? 'items@handover.db' : 'items@mem.db',
      params: ['text', 'title', 'category', 'force'],
      note: plan.preset
        ? `写入后会自动标成 ${plan.preset}`
        : (isHo ? '域固定为 handover（落独立库 handover.db）' : '域固定为 memory'),
    }
  } catch (e) {
    return { ok: false, error: String(e && e.message) }
  }
}
