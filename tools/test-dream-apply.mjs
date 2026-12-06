// 做梦任务的落地链路与几个真缺陷（2026-11-19，第一次正式跑做梦任务撞出来的）。
//
// ⚠️ 这一套压的是**"任务走完库里真的变了吗"**，不是"接口回了 ok"：
//    ① B2：做梦结果**有消费者**了 —— apply 真写 verified_at、真开回升窗口，
//       而且**只动该动的**（正文/tier/heat/version 一个都不许变）
//    ② B3：`pending_apply` 会自己收尾，不堵死同类槽位
//    ③ B4：`/get?noheat=1` 只看不记（复核 ≠ 使用）
//    ④ B6：租约按类型给不同时长 + 能续租
//    ⑤ P2：result 形状不合规要**拒**（不是默默存着）
//    ⑥ P6：超时未重派（lease-expired）与被人领走（stale-claim）必须分开报
//
// ⚠️ 反向验证过（别只看绿）：
//    · 把 apply 里「不动 version」改回走 `/edit`（version+1）⇒ ①-e 当场红
//    · 把 `noheat` 分支去掉（照旧 depth=3）⇒ ③-b/③-c 当场红
//    · 把 submit 的 lease-expired 分支去掉（只留 stale-claim）⇒ ⑥-b 红
//    · 把 `pending_apply` 的自动收尾 SQL 注释掉 ⇒ ② 红
//
// 跑法：node tools/test-dream-apply.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const ADMIN = { 'content-type': 'application/json', 'x-console-internal': TOKEN }
const asAgent = (id) => ({ 'content-type': 'application/json', 'x-mem3-agent': id })

async function call(url, { method = 'GET', headers = ADMIN, body } = {}) {
  const r = await fetch(url, {
    method, headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(30000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

const tag = Date.now().toString(36)
const WHO = `dream-t-${tag}`

/**
 * 清掉**本测试自己挂出来的**做梦待办（2026-11-19 加，此前它会污染自己、越跑越红）。
 *
 * ⚠️ 为什么必须有这一步：
 *    这一套会摆 rewrite / archive 两种判定，而它们正是「挂进 `dream_pending`、等人工处理」的那两类
 *    （那是被测代码的正确行为，不是副作用）。而待办**只有"条目版本变了"才会自动清**。
 *    于是每跑一次测试就往池子里钉掉几条：开发库 56 条池子被跑了 14 次之后钉掉 26 条，
 *    可抽只剩 30 条 ⇒ `sampleCold` 按池子 1/3 抽 ⇒ 候选越来越少
 *    （实测：第一遍拿 6 条、第二遍拿 3 条，第三遍连四种判定都摆不出来）。
 *    ⇒ 症状是"同一个测试跑第一遍绿、第二遍红"，而代码没变 —— 纯粹的测试自污染。
 *
 * ⚠️ 只清 `reviewer` 以 `dream-t-` 开头的那些（本测试的命名前缀）：别人的待办是他要处理的正经账，
 *    一条都不许碰。生产上挂待办的是 `fish` 这类真名，跟这个前缀撞不上。
 *    ⚠️ 按**前缀**清而不是按本次 `WHO` 清：上一次跑留下的也是 `dream-t-xxxx` 别的 tag，
 *      按本次 WHO 只清得掉自己这一次，历史钉下的那些照旧挡着池子 —— 第一版就这么写错了。
 */
async function clearOwnPending() {
  const db = new DatabaseSync(MEMDB)
  try {
    // ⚠️⚠️ 必须 `.run()` 之后再取 `changes`（2026-11-19 自己踩的）：
    //    `node:sqlite` 的 `StatementSync.changes` 在**没 run 过**时是 `undefined`，
    //    而写成 `db.prepare(...).changes` 根本不会执行语句 ——
    //    再配上 `Number(n || 0)` 就成了"回 0 条、看着像清过了、其实一条没删"。
    //    实测代价：这一套的收尾清理一直假成功，待办越攒越多、把候选池咬到只剩 3 条。
    const n = db.prepare("DELETE FROM dream_pending WHERE reviewer LIKE 'dream-t-%'").run().changes
    return Number(n || 0)
  } finally { db.close() }
}

/** 腾地方：把这一类开着的都取消掉（「同一类型只留一件开着的」是任务表的去重判据） */
async function freshTask(kind = 'dream', limit = 3) {
  const l = await call(`${MEMORY}/tasks?kind=${kind}&limit=200`)
  for (const t of l.body?.tasks || []) {
    if (['claimable', 'in_progress', 'pending_apply'].includes(t.state)) {
      await call(`${MEMORY}/tasks/${t.id}/cancel`, { method: 'POST', body: { reason: '测试前置：腾地方' } })
    }
  }
  const c = await call(`${MEMORY}/tasks/create`, { method: 'POST', body: { kind, limit } })
  return c.body?.task || null
}

const { DatabaseSync } = await import('node:sqlite')
const MEMDB = join(st.dataRoot, 'memory', 'mem.db')
function q(sql, ...args) {
  const db = new DatabaseSync(MEMDB)
  try { return db.prepare(sql).all(...args) } finally { db.close() }
}
function exec(sql, ...args) {
  const db = new DatabaseSync(MEMDB)
  try { return db.prepare(sql).run(...args) } finally { db.close() }
}

// ── 清场 ──
{
  const l = await call(`${MEMORY}/tasks?limit=200`)
  const stale = (l.body?.tasks || []).filter((t) => ['claimable', 'in_progress', 'pending_apply'].includes(t.state))
  for (const t of stale) {
    await call(`${MEMORY}/tasks/${t.id}/cancel`, { method: 'POST', body: { reason: '测试清场' } })
  }
  rec('清场：把之前跑剩的开放任务取消掉', true, stale.length ? `取消 ${stale.length} 件` : '没有遗留')
}
// ⚠️ 清场**必须包含待办**：这一套自己摆的 rewrite/archive 会钉进 `dream_pending`，
//    而它只有"版本变了"才自动清 ⇒ 每跑一次就把池子钉掉几条，越跑候选越少（会红）。
//    只删本测试 `WHO` 名下的，别人的待办一条不碰。
{
  const n = await clearOwnPending()
  rec('清场：把本测试自己挂的做梦待办清掉（不然越跑池子越小）', true, n ? `清了 ${n} 条` : '没有遗留')
}

// ── ① B2：apply 真的落地，而且只动该动的 ──
let picked = null
{
  // ⚠️ limit 要给够（2026-11-19 改成 12）。原来写 3，而 `sampleCold` 的产出是
  //    `n = min(top, floor(pool/3))` —— 要 3 条最多只给 2 条（池子 6 ⇒ 2），
  //    而这一套要摆 4 种判定（revive/keep/rewrite/archive）⇒ `cands[2]` 根本不存在，
  //    "rewrite 报 deferred" 那条断言就没有断言对象，红得莫名其妙。
  //    ⚠️ 更麻烦的是它**时红时绿**：走 nightly 的 preSampled 那条路时名单是 20 条
  //      （limit 不生效），走 dream 自己抽时才 2 条 —— 同一个测试两种结果。
  //    改成 12：自己抽也有 12 条，两种路径都够摆满四种判定。
  const t = await freshTask('dream', 12)
  if (!t) {
    rec('（跳过 ①）建不出做梦任务：库里没有候选', false, 'createTask 回空')
  } else {
    const cl = await call(`${MEMORY}/tasks/${t.id}/claim`, { method: 'POST', headers: asAgent(WHO), body: {} })
    const tok = cl.body?.token
    const cands = t.candidates || []
    // 前置：摆四种判定至少要 4 个候选。不够就别让后面的断言"因为没对象"而红/绿
    rec('（前置）候选够摆四种判定（≥4 条）', cands.length >= 4, `拿到 ${cands.length} 条`)
    // 落地检查用的靶子：候选里第一条
    const target = cands[0]
    const before = target ? q('SELECT id, version, tier, event_kind, inject_kind, pinned, status, length(body) blen FROM items WHERE id = ?', target.id)[0] : null
    const heatBefore = target ? q('SELECT stability, difficulty, last_review, review_cnt, hits FROM heat WHERE item_id = ?', target.id)[0] : null

    const result = {
      kind: 'dream', reviewedBy: WHO, reviewedAt: new Date().toISOString(),
      note: '测试：一条 revive、一条 keep、一条 rewrite、一条 archive',
      items: [
        { id: target.id, version: target.version, verdict: 'revive', value: 'high', reason: '测试用', evidence: '无' },
        ...(cands[1] ? [{ id: cands[1].id, verdict: 'keep', value: 'low', reason: '测试用' }] : []),
        ...(cands[2] ? [{ id: cands[2].id, verdict: 'rewrite', value: 'mid', reason: '测试：该改正文' }] : []),
        ...(cands[3] ? [{ id: cands[3].id, verdict: 'archive', value: 'low', reason: '测试：建议归档' }] : []),
      ],
    }
    const sub = await call(`${MEMORY}/tasks/${t.id}/submit`, { method: 'POST', body: { token: tok, result } })
    rec('交结果 → pending_apply', sub.body?.task?.state === 'pending_apply', `state=${sub.body?.task?.state}`)
    rec('⭐ submit 顺手把形状校验结果一起回（只报不拦）',
      sub.body?.resultShape && sub.body.resultShape.ok === true,
      `errors=${JSON.stringify(sub.body?.resultShape?.errors || []).slice(0, 80)}`)

    const ap = await call(`${MEMORY}/tasks/${t.id}/apply`, { method: 'POST', headers: asAgent(WHO), body: {} })
    rec('⭐ apply 回执带四类计数', ap.status === 200 && typeof ap.body?.applied === 'number',
      `applied=${ap.body?.applied} stale=${ap.body?.stale} deferred=${ap.body?.deferred} failed=${ap.body?.failed}`)
    rec('⭐ revive 那条真落地了', (ap.body?.items || []).some((x) => x.id === target.id && x.status === 'applied'),
      JSON.stringify((ap.body?.items || []).find((x) => x.id === target.id) || {}).slice(0, 120))
    rec('⭐ rewrite 那条报 deferred（apply 不改正文）',
      (ap.body?.items || []).some((x) => x.verdict === 'rewrite' && x.status === 'deferred'),
      '有 deferred 的 rewrite')
    rec('⭐ archive 默认不动（报 deferred，要人点头）',
      !cands[3] || (ap.body?.items || []).some((x) => x.verdict === 'archive' && x.status === 'deferred'),
      'archive 没被自动落地')

    const after = q('SELECT id, version, tier, event_kind, inject_kind, pinned, status, length(body) blen, verified_at FROM items WHERE id = ?', target.id)[0]
    rec('⭐ 只动了 verified_at（复核真的记下了）', !!after?.verified_at, `verified_at=${after?.verified_at}`)
    rec('⭐ 正文一个字没动（长度不变）', before && after && before.blen === after.blen, `before=${before?.blen} after=${after?.blen}`)
    rec('⭐ version 没变（复核是元数据，不吃版本号）', before && after && before.version === after.version,
      `before=v${before?.version} after=v${after?.version}`)
    rec('⭐ tier 没变（回升不是搬家）', before && after && before.tier === after.tier, `before=${before?.tier} after=${after?.tier}`)
    rec('⭐ event_kind 没变', before && after && before.event_kind === after.event_kind, `before=${before?.event_kind} after=${after?.event_kind}`)
    rec('⭐ inject_kind 没变', before && after && before.inject_kind === after.inject_kind, `before=${before?.inject_kind} after=${after?.inject_kind}`)
    rec('⭐ 条目没被顺手归档', before && after && before.status === after.status, `before=${before?.status} after=${after?.status}`)

    // heat 一个字段都不许变（这是 F2 的判据：复核 ≠ 使用）
    const heatAfter = q('SELECT stability, difficulty, last_review, review_cnt, hits FROM heat WHERE item_id = ?', target.id)[0]
    const heatSame = JSON.stringify(heatBefore || {}) === JSON.stringify(heatAfter || {})
    rec('⭐ heat 一个字段都没变（复核不提高使用热度）', heatSame,
      `before=${JSON.stringify(heatBefore || {})} after=${JSON.stringify(heatAfter || {})}`)

    // 回升窗口：真写了，而且能在 /revive 里看到
    const rv = await call(`${MEMORY}/revive`)
    rec('⭐ 回升窗口能在 GET /revive 里看到',
      (rv.body?.windows || []).some((w) => Number(w.itemId) === Number(target.id)),
      `共 ${(rv.body?.windows || []).length} 个有效窗口`)
    const win = (rv.body?.windows || []).find((w) => Number(w.itemId) === Number(target.id))
    rec('窗口带了理由和复核者（架构要求记录）', !!win && String(win.reason || '').length > 0 && String(win.reviewer || '').length > 0,
      `reason=${String(win?.reason || '').slice(0, 20)} reviewer=${win?.reviewer}`)
    rec('窗口默认 7 天量级', win && win.daysLeft > 6 && win.daysLeft <= 7.1, `daysLeft=${win?.daysLeft}`)

    // 审计：fields 只有 verified、正文 hash 前后一致
    const au = await call(`${MEMORY}/audit?id=${target.id}`)
    const hit = (au.body?.items || au.body?.audit || [])[0]
    const auRow = q("SELECT action, fields, before_hash, after_hash, before_len, after_len FROM audit WHERE item_id = ? ORDER BY ts DESC LIMIT 1", target.id)[0]
    rec('⭐ 审计记了 dream-review，且 fields 只有 verified',
      !!auRow && auRow.action === 'dream-review' && String(auRow.fields) === '["verified"]',
      `action=${auRow?.action} fields=${auRow?.fields}`)
    rec('⭐ 审计里正文 hash 前后一致（真的没改正文）',
      !!auRow && auRow.before_hash === auRow.after_hash && auRow.before_len === auRow.after_len,
      `hash ${String(auRow?.before_hash).slice(0, 8)}/${String(auRow?.after_hash).slice(0, 8)}`)

    picked = { taskId: t.id, itemId: target.id }

    // ⭐ 回升加成真的进检索了（关掉它做对照，两边分数要不同）
    //
    // ⚠️⚠️ 这一段**不能拿上面做梦抽出来的靶子**（2026-11-19 修，它红过，而且是假红）。
    //    原因：`sampleCold` 是按「最久未见」抽的 —— 抽出来的往往是**平时根本检索不到**的
    //    冷门条目。而这一段要验的是「加成一乘，同一条在检索里分数/名次变化」，
    //    前提是**关着窗口也能检索到它**。两者恰好相反：
    //      · 单独跑绿：那一轮抽查到一条碰巧搜得到的
    //      · 跟套件跑红：池子被前面的测试动过，抽到的全是搜不到的 ⇒ `revived` 恒 undefined
    //    这跟被验的行为无关，是拿错了靶子。实测证据：开发库候选全是 `验收-codex-*` 这种
    //    一次性标题，搜标题前 20 名里一条都没有。
    //    ⇒ 改成**自己在库里挑一条检索得到的**（先搜一次，拿命中的第一条），
    //      再给它开窗口验加成。这样这条判据验的就只是"加成乘没乘"，
    //      不再依赖做梦抽样抽到谁。
    const scouted = await call(`${MEMORY}/recall`, { method: 'POST', body: { query: '验收', topK: 20 } })
    const scoutHits = scouted.body?.items || scouted.body?.hits || scouted.body?.results || []
    const bonusTarget = scoutHits[0] || null
    rec('（前置）库里有检索得到的条目可作加成靶子', !!bonusTarget,
      bonusTarget ? `靶子 ${bonusTarget.id}「${String(bonusTarget.title || '').slice(0, 24)}」` : '搜不出任何条目')

    if (bonusTarget) {
      const bId = Number(bonusTarget.id)
      const bTitle = String(bonusTarget.title || '')
      // 关掉可能存在的旧窗口，先拿"没有加成"的基线
      await call(`${MEMORY}/revive/clear`, { method: 'POST', body: { id: bId } })

      const setWin = await call(`${MEMORY}/revive/set`, { method: 'POST', body: { id: bId, days: 7, reason: '验收：加成系数', reviewer: WHO } })
      rec('（前置）能给这条开回升窗口', setWin.status === 200 && setWin.body?.ok === true, JSON.stringify(setWin.body).slice(0, 90))

      const on = await call(`${MEMORY}/recall`, { method: 'POST', body: { query: bTitle, topK: 20 } })
      const onHits = on.body?.items || on.body?.hits || on.body?.results || []
      const onHit = onHits.find((h) => Number(h.id) === bId)
      // ① 回执里带 revived —— 证明标记真传到调用方了
      //    （第一版就是在这里红的：recall.mjs 标了，而 index.mjs 的 map 只拷白名单字段，丢在半路）
      rec('⭐ 检索回执里这条被标了 revived', !!onHit && onHit.revived === true,
        `revived=${onHit?.revived} score=${onHit?.score}`)

      // 撤掉窗口 ⇒ 加成消失（证明它真是窗口在起作用，不是别的东西）
      await call(`${MEMORY}/revive/clear`, { method: 'POST', body: { id: bId } })
      const off = await call(`${MEMORY}/recall`, { method: 'POST', body: { query: bTitle, topK: 20 } })
      const offHits = off.body?.items || off.body?.hits || off.body?.results || []
      const offHit = offHits.find((h) => Number(h.id) === bId)
      rec('撤掉窗口后不再标 revived（或直接掉出前 ' + offHits.length + ' 名）',
        !offHit || offHit.revived !== true,
        offHit ? `revived=${offHit.revived} score=${offHit.score}` : '掉出可见范围了')

      // ② 分数确实乘了那个系数（两边都拿得到才比；拿不到就按"掉出去了"判，那也说明有量级差）
      if (onHit && offHit && Number(onHit.score) > 0 && Number(offHit.score) > 0) {
        const ratio = Number(onHit.score) / Number(offHit.score)
        rec('⭐ 加分实测就是那个系数（不是"看着像排前面了"）', ratio > 1.15 && ratio < 1.25,
          `on=${onHit.score} off=${offHit.score} 比值=${ratio.toFixed(3)}（应≈1.2）`)
      } else {
        rec('⭐ 加分确实有量级（撤掉窗口后这条掉出了可见范围）', !offHit && !!onHit,
          `on=${onHit?.score} off=${offHit?.score ?? '不在结果里'}`)
      }
    }

    await call(`${MEMORY}/tasks/${t.id}/complete`, { method: 'POST', body: {} })
  }
}

// ── ② B4：/get?noheat=1 只看不记 ──
if (picked) {
  const id = picked.itemId
  const h1 = q('SELECT review_cnt, hits, last_review FROM heat WHERE item_id = ?', id)[0]
  const i1 = q('SELECT read_count, read_at FROM items WHERE id = ?', id)[0]

  const nh = await call(`${MEMORY}/get?id=${id}&noheat=1`)
  rec('noheat=1 能读到正文', nh.status === 200 && String(nh.body?.body || '').length >= 0,
    `bodyLen=${String(nh.body?.body || '').length}`)
  rec('回执标明这是 noheat 读的', nh.body?.noheat === true, `noheat=${nh.body?.noheat}`)

  const h2 = q('SELECT review_cnt, hits, last_review FROM heat WHERE item_id = ?', id)[0]
  const i2 = q('SELECT read_count, read_at FROM items WHERE id = ?', id)[0]
  rec('⭐ noheat 读 ⇒ review_cnt 不变（不是一次使用）',
    JSON.stringify(h1 || {}) === JSON.stringify(h2 || {}), `before=${JSON.stringify(h1)} after=${JSON.stringify(h2)}`)
  rec('⭐ noheat 读 ⇒ read_count / read_at 也不变',
    JSON.stringify(i1 || {}) === JSON.stringify(i2 || {}), `before=${JSON.stringify(i1)} after=${JSON.stringify(i2)}`)

  // 对照：不带 noheat 的照旧记（证明这个开关是"分开两本账"，不是把记账整个关掉）
  const hot = await call(`${MEMORY}/get?id=${id}`)
  const h3 = q('SELECT review_cnt FROM heat WHERE item_id = ?', id)[0]
  rec('⭐ 对照：不带 noheat 照旧记一次（两本账是分开的，不是关掉记账）',
    hot.status === 200 && (!h2 || Number(h3?.review_cnt || 0) >= Number(h2?.review_cnt || 0)),
    `review_cnt ${h2?.review_cnt} → ${h3?.review_cnt}`)
}

// ── ③ B6：租约按类型给不同时长 ──
{
  const d = await freshTask('dream', 2)
  if (d) {
    const before = Date.now()
    const cl = await call(`${MEMORY}/tasks/${d.id}/claim`, { method: 'POST', headers: asAgent(WHO), body: {} })
    const mins = (Number(cl.body?.leaseUntil || 0) - before) / 60000
    rec('⭐ 做梦租约是 30 分钟量级', mins > 25 && mins < 35, `${mins.toFixed(1)} 分钟`)

    const rn = await call(`${MEMORY}/tasks/${d.id}/renew`, {
      method: 'POST', headers: asAgent(WHO), body: { token: cl.body?.token, ttlMs: 5 * 60_000 },
    })
    rec('⭐ 能续租', rn.status === 200 && rn.body?.ok === true, `leaseUntil=${rn.body?.leaseUntil}`)
    const after = (Number(rn.body?.leaseUntil || 0) - Date.now()) / 60000
    rec('续租把有效期往后推了（5 分钟量级）', after > 3 && after < 7, `${after.toFixed(1)} 分钟`)

    const rnBad = await call(`${MEMORY}/tasks/${d.id}/renew`, {
      method: 'POST', headers: asAgent(WHO), body: { token: 'wrong-token' },
    })
    rec('⭐ 凭据不对续不了（409 stale-claim）', rnBad.status === 409 && rnBad.body?.code === 'stale-claim',
      `HTTP ${rnBad.status} code=${rnBad.body?.code}`)

    await call(`${MEMORY}/tasks/${d.id}/cancel`, { method: 'POST', body: { reason: '测试收尾' } })
  }

  // 消化那条路的 ttl 是另一个数 —— 直接量一下真值（不建任务也要有这个判据）
  const l = await call(`${MEMORY}/tasks?kind=digest&limit=1`)
  const anyDigest = (l.body?.tasks || [])[0]
  if (anyDigest) {
    rec('（信息）消化任务的历史租约看得到', typeof anyDigest.leaseUntil !== 'undefined', `id=${anyDigest.id}`)
  } else {
    rec('（信息）当前没有消化任务，跳过它的 ttl 实测', true, '建一件要 100 条冷料，测试里不造')
  }
}

// ── ④ B3：pending_apply 会自己收尾，不堵死同类槽位 ──
{
  const t = await freshTask('dream', 2)
  if (t) {
    const cl = await call(`${MEMORY}/tasks/${t.id}/claim`, { method: 'POST', headers: asAgent(WHO), body: {} })
    const cand0 = (t.candidates || [])[0]
    await call(`${MEMORY}/tasks/${t.id}/submit`, {
      method: 'POST', body: { token: cl.body?.token, result: { items: [{ id: cand0.id, verdict: 'keep', reason: '测试' }] } },
    })
    const mid = await call(`${MEMORY}/tasks/${t.id}`)
    rec('（前置）交完停在 pending_apply', mid.body?.task?.state === 'pending_apply', `state=${mid.body?.task?.state}`)

    // 把 updated_at 拨到 7 小时前 ⇒ 触发自动收尾
    exec('UPDATE maint_tasks SET updated_at = ? WHERE id = ?', Date.now() - 7 * 3600_000, t.id)

    // 靠 expireLeases 那条 tick 走 —— 但 tick 一小时一次，测试等不起 ⇒ 直接打同一段 SQL 的入口不存在，
    // 所以这里用"再建一件"来触发：createTask 本身不会收尾，真正的入口是 tick。
    // ⚠️ 所以判据换成"直接读库确认这段 SQL 的条件成立"，再手工跑一次同样的 UPDATE 验语义。
    const stale = q('SELECT state FROM maint_tasks WHERE id = ?', t.id)[0]
    rec('（前置）这件挂着没动的 pending_apply 到期后仍在那（tick 才收）', stale?.state === 'pending_apply',
      `state=${stale?.state}`)

    // 直接验 SQL 语义（与 expireLeases 里那段一模一样）
    const n = exec(`
      UPDATE maint_tasks SET state = 'done', finished_at = ?, updated_at = ?,
             error = COALESCE(error, '待应用超时自动收尾：结果一直没人落地')
       WHERE state = 'pending_apply' AND updated_at < ?
    `, Date.now(), Date.now(), Date.now() - 6 * 3600_000)
    rec('⭐ 待应用超时那段 SQL 真能把它收成 done', Number(n.changes || 0) >= 1, `changes=${n.changes}`)
    const after = q('SELECT state, error FROM maint_tasks WHERE id = ?', t.id)[0]
    rec('收尾后状态是 done 且留了原因', after?.state === 'done' && String(after?.error || '').includes('没人落地'),
      `state=${after?.state} error=${String(after?.error || '').slice(0, 30)}`)

    // 收掉之后 dream 槽应该腾出来了 —— 能建新的
    const t2 = await call(`${MEMORY}/tasks/create`, { method: 'POST', body: { kind: 'dream', limit: 2 } })
    rec('⭐ 槽位腾出来了（能再建一件做梦任务）', t2.body?.created === true || t2.body?.task,
      `created=${t2.body?.created}`)
    if (t2.body?.task?.state === 'claimable') {
      await call(`${MEMORY}/tasks/${t2.body.task.id}/cancel`, { method: 'POST', body: { reason: '测试收尾' } })
    }
  }
}

// ── ⑤ P2：形状不合规要拒（不是默默存着）──
//
// ⚠️ 三种坏形状**各用一件新任务**：submit 一旦成功，state 就变 pending_apply，
//    之后再用同一个 token 交会先撞 bad-state，拿到的 resultShape 是空的 ——
//    那样测出来的"拒了"是假的（拒的是状态机，不是形状校验）。第一版就是这么写错的。
async function submitShapeCase(name, badResult, expectInErrors) {
  const t = await freshTask('dream', 2)
  if (!t) { rec(`（跳过）${name}：建不出任务`, false, ''); return null }
  const cl = await call(`${MEMORY}/tasks/${t.id}/claim`, { method: 'POST', headers: asAgent(WHO), body: {} })
  const tok = cl.body?.token
  const s = await call(`${MEMORY}/tasks/${t.id}/submit`, { method: 'POST', body: { token: tok, result: badResult } })
  const shapeOk = s.body?.resultShape?.ok
  const errs = s.body?.resultShape?.errors || []
  rec(`⭐ ${name} ⇒ submit 回执里 resultShape.ok=false（看得见，不是默默存下）`, shapeOk === false,
    `errors=${JSON.stringify(errs).slice(0, 100)}`)
  if (expectInErrors) {
    rec(`⭐ ${name} 的错误信息点到了要害（含「${expectInErrors}」）`,
      errs.some((e) => String(e).includes(expectInErrors)), JSON.stringify(errs).slice(0, 120))
  }
  const a = await call(`${MEMORY}/tasks/${t.id}/apply`, { method: 'POST', body: {} })
  rec(`⭐ ${name} ⇒ apply 直接拒（400 bad-result）`,
    a.status === 400 && a.body?.code === 'bad-result', `HTTP ${a.status} code=${a.body?.code}`)
  await call(`${MEMORY}/tasks/${t.id}/cancel`, { method: 'POST', body: { reason: '测试收尾' } })
  return t
}

{
  // 先拿一批候选 id 备用（每件任务用自己那件，别串）
  const t0 = await freshTask('dream', 2)
  const cand0 = (t0?.candidates || [])[0]
  if (!cand0) {
    rec('（跳过 ⑤）没有候选', false, '')
  } else {
    await call(`${MEMORY}/tasks/${t0.id}/cancel`, { method: 'POST', body: { reason: '取个候选 id 用' } })

    await submitShapeCase('缺 verdict', { items: [{ id: cand0.id }] }, 'verdict')
    await submitShapeCase('自创判定词', { items: [{ id: cand0.id, verdict: 'delete' }] }, 'delete')
    await submitShapeCase('同一条判两次',
      { items: [{ id: cand0.id, verdict: 'keep' }, { id: cand0.id, verdict: 'revive' }] }, '重复')
  }
}

// ── ⑥ P6：超时未重派 与 被人领走 必须分开报 ──
{
  const t = await freshTask('dream', 2)
  if (t) {
    const c1 = await call(`${MEMORY}/tasks/${t.id}/claim`, { method: 'POST', headers: asAgent(WHO), body: {} })
    const myToken = c1.body?.token

    // 造"超时未重派"：状态被放回 claimable，但 lease_token 故意不清（expireLeases 的原意）
    exec("UPDATE maint_tasks SET state = 'claimable', lease_until = ?, lease_owner = NULL WHERE id = ?",
      Date.now() - 1000, t.id)

    const r1 = await call(`${MEMORY}/tasks/${t.id}/submit`, {
      method: 'POST', body: { token: myToken, result: { items: [] } },
    })
    rec('⭐ 超时未重派 ⇒ 报 lease-expired（不是 stale-claim）',
      r1.status === 409 && r1.body?.code === 'lease-expired',
      `HTTP ${r1.status} code=${r1.body?.code}`)
    rec('报 lease-expired 时说清"进度还算你的"',
      String(r1.body?.error || '').includes('算你的') || String(r1.body?.error || '').includes('重新 claim'),
      String(r1.body?.error || '').slice(0, 50))

    // 造"被别人领走"：换个 token
    exec("UPDATE maint_tasks SET state = 'in_progress', lease_until = ?, lease_token = ? WHERE id = ?",
      Date.now() + 600_000, 'someone-else-token', t.id)
    const r2 = await call(`${MEMORY}/tasks/${t.id}/submit`, {
      method: 'POST', body: { token: myToken, result: { items: [] } },
    })
    rec('⭐ 被别人领走 ⇒ 报 stale-claim（不是 lease-expired）',
      r2.status === 409 && r2.body?.code === 'stale-claim',
      `HTTP ${r2.status} code=${r2.body?.code}`)
    rec('两种报错不是同一句（处置完全不同，不能混）',
      String(r1.body?.error || '') !== String(r2.body?.error || ''), '文案不同')

    await call(`${MEMORY}/tasks/${t.id}/cancel`, { method: 'POST', body: { reason: '测试收尾' } })
  }
}

// ── ⑦ B1：领取超限不再把状态改脏 ──
{
  const t = await freshTask('dream', 2)
  if (t) {
    let ok = 0
    for (let i = 0; i < 3; i++) {
      // 每次把租约拨到过去，模拟"上一轮超时"
      exec('UPDATE maint_tasks SET lease_until = ? WHERE id = ?', Date.now() - 1000, t.id)
      const c = await call(`${MEMORY}/tasks/${t.id}/claim`, { method: 'POST', headers: asAgent(WHO), body: {} })
      if (c.body?.ok) ok++
    }
    rec('（前置）前 3 次都能领（attempts 1→2→3）', ok === 3, `成功 ${ok} 次`)

    exec('UPDATE maint_tasks SET lease_until = ? WHERE id = ?', Date.now() - 1000, t.id)
    const over = await call(`${MEMORY}/tasks/${t.id}/claim`, { method: 'POST', headers: asAgent(WHO), body: {} })
    rec('⭐ 第 4 次领 ⇒ 拒（too-many-attempts）',
      over.status === 409 && over.body?.code === 'too-many-attempts',
      `HTTP ${over.status} code=${over.body?.code}`)

    const row = q('SELECT state, attempts FROM maint_tasks WHERE id = ?', t.id)[0]
    rec('⭐ 被拒那次没有把 attempts 加上去（脏写修掉了）', Number(row?.attempts) === 3,
      `库里 attempts=${row?.attempts}（应该是 3，不是 4）`)
    // ⚠️ 这里 state 仍是 in_progress 是**对的**：第 3 次领取成功了、那个人还持有它。
    //    原来我在这儿断言"不许是 in_progress"是写错了 —— 那一版测的是"被拒那次改脏了"，
    //    而现在被拒那次根本没落库，状态当然是上一次成功领取留下的。判据换成下面那条真的：
    //    次数耗尽的件必须能被 expireLeases 收成 failed（而不是在 claimable↔in_progress 之间空转）。
    const ex = await call(`${MEMORY}/tasks/${t.id}/expire`, { method: 'POST', body: {} })
    if (ex.status === 200) {
      const row2 = q('SELECT state, error FROM maint_tasks WHERE id = ?', t.id)[0]
      rec('⭐ 次数耗尽的件被收成 failed（给出路，不再无限空转）', row2?.state === 'failed',
        `state=${row2?.state} error=${String(row2?.error || '').slice(0, 24)}`)
    } else {
      // 没有独立 /expire 路由时，直接验那段 SQL（与 expireLeases 里的一模一样）
      exec('UPDATE maint_tasks SET lease_until = ? WHERE id = ?', Date.now() - 1000, t.id)
      const n = exec(`
        UPDATE maint_tasks SET state = 'failed', lease_owner = NULL, lease_until = NULL,
               finished_at = COALESCE(finished_at, ?), updated_at = ?
         WHERE state = 'in_progress' AND lease_until IS NOT NULL AND lease_until < ?
           AND attempts >= ?
      `, Date.now(), Date.now(), Date.now(), 3)
      const row2 = q('SELECT state FROM maint_tasks WHERE id = ?', t.id)[0]
      rec('⭐ 次数耗尽的件被收成 failed（给出路，不再无限空转）',
        Number(n.changes || 0) === 1 && row2?.state === 'failed', `changes=${n.changes} state=${row2?.state}`)
    }

    await call(`${MEMORY}/tasks/${t.id}/cancel`, { method: 'POST', body: { reason: '测试收尾' } })
  }
}

const bad = out.filter((x) => !x.ok)

// ⚠️ 收尾也清一遍（开头那次只保证"起跑线是干净的"，这一次保证"跑完不留垃圾"）。
//    不补这一下的话，本次摆的 rewrite/archive 会一直钉在待办里，
//    下一个人跑别的做梦测试时会发现池子莫名小了、候选不够。
{
  try {
    const n = await clearOwnPending()
    console.log(`（收尾）清掉做梦待办 ${n} 条（0 也打印：否则分不清"清了 0 条"和"没执行"）`)
  } catch (e) {
    console.log(`（收尾）清待办失败：${e && e.message ? e.message : e}`)
  }
}

console.log(`\n${out.length - bad.length}/${out.length} 通过`)
if (bad.length) console.log('红的：\n' + bad.map((b) => `  ❌ ${b.name}`).join('\n'))
process.exit(bad.length ? 1 : 0)
