// 做梦结果的形状（schema）与落地（apply）。
//
// ⚠️ 为什么要有这个文件（2026-11-19 补，B2 ／ P2）：
//    在这之前 `POST /tasks/<id>/submit` 只把 result 原样存进 `maint_tasks.result`，
//    **全仓没有一处读它去改 items**（grep `maint_tasks.result` 只有回执和界面展示）。
//    而架构 §5 明确要求做梦「记录实际复核者、理由和时间；值得回来的进动态召回窗口」。
//    ⇒ 任务走完 = 库里一个字节没变，界面还显示「已完成」。这是状态机在说谎。
//
// ⚠️ 为什么形状要写死（P2）：
//    老文档说「result 是结构化 JSON，形状由干活那边定」—— 那是**没消费者时**才成立的写法。
//    一旦 apply 要按字段校验，这个形状就变成**接口契约**：每次重新发明一遍，
//    apply 就没法写死校验逻辑，历史任务的 result 也各是各的形状、没法批量重放、
//    没法排障。⇒ 定死在这里，`validateDreamResult()` 是唯一的判据正本。
//
// ⚠️ 判定词只有五个（别自己加同义词）：
//    revive  值得捞回近期工作 ⇒ 开回升窗口（不改 tier、不进竞争档、不动正文）
//    rewrite 内容已失真要重写 ⇒ **apply 不动它**，报 deferred，正文得人改
//    merge   与另一条可合并     ⇒ **apply 不动它**，报 deferred
//    archive 建议归档           ⇒ 默认**不动**（归档要人点头），要 apply 显式带 allowArchive
//    keep    看过、仍然成立     ⇒ 只刷新 verified_at

import { auditWrite } from '../audit.mjs'
import { setRevive, DEFAULT_REVIVE_DAYS } from './revive.mjs'
import { markPending, clearPending, sweepPending } from './dream-todo.mjs'

/** 五个判定词（唯一正本） */
export const VERDICTS = ['revive', 'rewrite', 'merge', 'archive', 'keep']

/** 价值档（只用于人看和排序，不参与任何自动决策） */
export const VALUES = ['high', 'mid', 'low']

/**
 * 校验一份做梦结果，返回 `{ ok, errors[], warnings[], result }`。
 *
 * ⚠️ 校验要**宽松到能收下历史形状，严格到能拒绝没字段的**：
 *    2026-11-19 那份真结果里每条都带 id/verdict，但 `version` 是**顶层没给、items 里也没给**
 *    （候选里存了版本）。所以 version 缺失只算 warning（apply 时按当前版本走并记一笔），
 *    缺 `id` 或缺 `verdict` 才是 error —— 那两条一缺，这条判断就落不了地。
 */
export function validateDreamResult(raw) {
  const errors = []
  const warnings = []
  const src = raw && typeof raw === 'object' ? raw : null
  if (!src) return { ok: false, errors: ['结果不是对象'], warnings, result: null }

  const items = Array.isArray(src.items) ? src.items : null
  if (!items) errors.push('缺少 items 数组（真正的逐条判断都在这里）')
  if (!items || !items.length) errors.push('items 是空的：一场做梦总要看几条')

  const seen = new Set()
  const clean = []
  for (const [i, it] of (items || []).entries()) {
    const at = `items[${i}]`
    if (!it || typeof it !== 'object') { errors.push(`${at} 不是对象`); continue }
    const id = Number(it.id)
    if (!Number.isFinite(id) || id <= 0) { errors.push(`${at} 缺 id`); continue }
    if (seen.has(id)) { errors.push(`${at} 的 id=${id} 重复了（同一批里一条只该判一次）`); continue }
    seen.add(id)
    const verdict = String(it.verdict || '')
    if (!VERDICTS.includes(verdict)) {
      errors.push(`${at}（id=${id}）verdict=${JSON.stringify(it.verdict)} 不认识，只能是 ${VERDICTS.join(' / ')}`)
      continue
    }
    if (it.version == null) warnings.push(`${at}（id=${id}）没带 version ⇒ 落地时按当前版本走，并发改动只靠审计留痕`)
    if (!String(it.reason || '').trim()) warnings.push(`${at}（id=${id}）没写 reason —— 架构要求记录理由`)
    if (verdict === 'merge' && !(Array.isArray(it.mergeWith) && it.mergeWith.length)) {
      warnings.push(`${at}（id=${id}）判了 merge 却没说跟谁合并（mergeWith）`)
    }
    clean.push({
      id,
      version: it.version == null ? null : Number(it.version),
      verdict,
      value: VALUES.includes(String(it.value || '')) ? String(it.value) : null,
      reason: String(it.reason || '').slice(0, 500),
      evidence: String(it.evidence || '').slice(0, 1000),
      mergeWith: Array.isArray(it.mergeWith) ? it.mergeWith.map(Number).filter(Number.isFinite) : [],
    })
  }

  return {
    ok: errors.length === 0,
    errors,
    warnings,
    result: {
      kind: 'dream',
      reviewedBy: src.reviewedBy ? String(src.reviewedBy) : null,
      reviewedAt: src.reviewedAt ? String(src.reviewedAt) : null,
      note: String(src.note || '').slice(0, 500),
      items: clean,
    },
  }
}

/**
 * 把一份（已校验的）做梦结果落进库。
 *
 * ⚠️ **只做非破坏性的那两件事**：刷新 `verified_at`、开回升窗口。
 *    正文一个字都不动、tier 不动、event_kind 不动、热度一个字段都不碰。
 *    这是架构 §5 的原话（「其余仅更新时间，不提高实际使用热度」），也是 F2 的答案：
 *    **复核（verified_at）和使用（heat）是两本账**，这里只动前一本。
 *
 * ⚠️ 版本冲突**不自动重判**（宁可让人再看一眼）：
 *    候选里存的是"抽样那一刻"的版本号；此刻版本对不上说明中间有人改过，
 *    而做梦的判断是基于旧正文做的 ⇒ 自动应用等于拿旧判断套新内容。所以逐条报 `stale`，
 *    把当前版本回给对方，让它重看一眼再决定。
 *
 * ⚠️ `rewrite` / `merge` / `archive` 三种**不自动落地**：
 *    前两种要改正文（apply 不改正文）、archive 要人点头，默认都报 `deferred` 并说明原因。
 *    要真归档得显式传 `allowArchive: true` —— 那时候也只改 `status='archived'`。
 *
 * @returns {{applied:number, stale:number, deferred:number, failed:number, items:object[], reviveUntil:number}}
 */
export function applyDreamResult(db, {
  taskId, result, reviewer = null, allowArchive = false, reviveDays = DEFAULT_REVIVE_DAYS, now = Date.now(),
} = {}) {
  const v = validateDreamResult(result)
  if (!v.ok) {
    const e = new Error(`做梦结果不合规：${v.errors.join('；')}`)
    e.code = 'bad-result'
    e.httpStatus = 400
    e.errors = v.errors
    throw e
  }
  const clean = v.result
  const who = reviewer || clean.reviewedBy || 'unknown'

  const out = { applied: 0, stale: 0, deferred: 0, failed: 0, items: [], reviveUntil: 0 }
  const candRow = db.prepare('SELECT candidates FROM maint_tasks WHERE id = ?').get(String(taskId))
  const candVer = new Map()
  try {
    for (const c of JSON.parse(candRow?.candidates || '[]')) candVer.set(Number(c.id), Number(c.version))
  } catch { /* 老任务没候选就按"不知道版本"处理 */ }

  const applyOne = (entry) => {
    const row = db.prepare('SELECT id, version, status, title FROM items WHERE id = ?').get(entry.id)
    if (!row) return { id: entry.id, verdict: entry.verdict, status: 'failed', error: '库里没有这条了' }
    if (row.status === 'archived') {
      return { id: entry.id, verdict: entry.verdict, status: 'deferred', error: '已经归档了，做梦不覆盖归档' }
    }

    // 版本校验：候选里存的那版 vs 现在这版
    const wantVer = entry.version != null ? entry.version : candVer.get(entry.id)
    if (wantVer != null && Number(row.version) !== Number(wantVer)) {
      return {
        id: entry.id, verdict: entry.verdict, status: 'stale',
        error: `版本对不上：候选是 v${wantVer}，现在是 v${row.version} —— 中间有人改过，重看一眼再定`,
        currentVersion: Number(row.version),
      }
    }

    if (entry.verdict === 'rewrite' || entry.verdict === 'merge') {
      // ⚠️ 2026-11-19 加：挂进待办，否则下一轮照样抽到它、照样判同一句话。
      //    实测（8 件任务）：#19/#519 各被判 3 次、#20/#503/#1935 各 2 次，
      //    结论一字不变 —— 复核额度全耗在"等人动手"的条目上。
      markPending(db, {
        itemId: entry.id, verdict: entry.verdict, taskId,
        versionAt: Number(row.version), reason: entry.reason || entry.error, reviewer: who, now,
      })
      return {
        id: entry.id, verdict: entry.verdict, status: 'deferred',
        error: entry.verdict === 'rewrite'
          ? '要改正文，apply 不改正文：按 reason 手动 /edit（已挂进待办，抽样会避开它直到版本变化）'
          : `要与 ${entry.mergeWith.join(',')} 合并，apply 不做合并：手动处理后 /edit（已挂进待办）`,
      }
    }
    if (entry.verdict === 'archive' && !allowArchive) {
      markPending(db, {
        itemId: entry.id, verdict: entry.verdict, taskId,
        versionAt: Number(row.version), reason: entry.reason || entry.error, reviewer: who, now,
      })
      return {
        id: entry.id, verdict: entry.verdict, status: 'deferred',
        error: '归档要人点头：确认后带 allowArchive:true 再 apply，或手动改 status（已挂进待办）',
      }
    }

    // ---- 真落地 ----
    // ⚠️ 只写 verified_at（+ 归档时写 status），**不碰 heat 任何字段**；version 也不动 ——
    //    复用 `/edit {verified:true}` 会 version+1（items.mjs 里有 `changed.push('verified')`），
    //    而那个 +1 会让"先复核、再 apply"这条顺序自相矛盾（apply 再校验就必撞 stale）。
    //    复核是元数据，不是内容改动 ⇒ 不该吃版本号。
    const before = { body: null, summary: null }
    if (entry.verdict === 'archive') {
      db.prepare('UPDATE items SET status = ?, verified_at = ? WHERE id = ?').run('archived', now, entry.id)
    } else {
      db.prepare('UPDATE items SET verified_at = ? WHERE id = ?').run(now, entry.id)
    }
    auditWrite(db, {
      actor: `dream:${who}`, itemId: entry.id, action: 'dream-review',
      fields: entry.verdict === 'archive' ? ['verified', 'status'] : ['verified'],
      before, after: before, version: Number(row.version),
      note: `[${taskId}] ${entry.verdict}：${entry.reason || '（没写理由）'}`,
    })

    let until = 0
    if (entry.verdict === 'revive') {
      const r = setRevive(db, {
        itemId: entry.id, days: reviveDays, taskId, verdict: entry.verdict,
        reason: entry.reason, reviewer: who, now,
      })
      until = r.until
    }
    // 这条已经真落地了 ⇒ 之前挂的待办要消掉（否则"改了却还挂在待办里"）
    clearPending(db, entry.id)
    return { id: entry.id, verdict: entry.verdict, status: 'applied', title: row.title || '', reviveUntil: until || null }
  }

  // ⚠️ `node:sqlite` 的 DatabaseSync **没有** `db.transaction()`（那是 better-sqlite3 的 API）。
  //    实测：用它包住立刻 `TypeError: db.transaction is not a function` ⇒ apply 整条 500。
  //    本仓库统一是显式 BEGIN/COMMIT/ROLLBACK（见 tasks.mjs 的 createTask），照那个来。
  // ⚠️ 逐条开事务（不是整批一个大事务）：一条版本冲突不该把前面已经落地的撤掉 ——
  //    审计已经写了"这条核过"，回滚掉反而让记录和事实对不上。
  for (const entry of clean.items) {
    try {
      db.exec('BEGIN')
      let r
      try {
        r = applyOne(entry)
        db.exec('COMMIT')
      } catch (e) {
        try { db.exec('ROLLBACK') } catch { /* 已经自己回滚了 */ }
        throw e
      }
      out.items.push(r)
      if (r.status === 'applied') out.applied++
      else if (r.status === 'stale') out.stale++
      else if (r.status === 'deferred') out.deferred++
      else out.failed++
      if (r.reviveUntil) out.reviveUntil = Math.max(out.reviveUntil, Number(r.reviveUntil))
    } catch (e) {
      out.failed++
      out.items.push({ id: entry.id, verdict: entry.verdict, status: 'failed', error: String(e?.message || e) })
    }
  }
  // ⚠️ 顺手清一遍「已经不用再等」的待办（版本变过／已归档／条目没了）。
  //    不清的话这张表只会越来越长，而其中大半是"早就被人改掉的旧账"。
  try { out.pendingSwept = sweepPending(db) } catch { /* 清账失败不该让整批 apply 报错 */ }
  return out
}

export default { VERDICTS, VALUES, validateDreamResult, applyDreamResult }


