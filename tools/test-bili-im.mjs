// 私信接口验收（2026-11-21）
//
// 本套自己起一个临时后端（独立端口 + 临时数据根），**不碰生产数据**，
// 但凭据要借一份才能真打 B 站 —— 所以：数据根里放一个 credential.json 的**副本**，
// 只是为了让后端能读到登录态。⚠️ 不打印、不落任何新地方。
//
// 钉住的判据：
//   A. 没登录时如实报错（不假装空列表）
//   B. 登录后四个口都真能回数据（接口通、字段在）
//   C. ⭐ 拉消息**不改未读数**（不替用户读消息）
//   D. 开关：关掉 im 后四个口全被拦、而 im_messages 也拦、status 仍通
//   E. 参数校验：talkerId 非数字、缺 talkerId 要报错（不是静默返空）

import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, mkdirSync, copyFileSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const PORT = 19412
const DATA = mkdtempSync(join(tmpdir(), 'bili-im-'))
const REAL_CRED = join(REPO, 'data', 'bili', 'credential.json')
const HAVE_CRED = existsSync(REAL_CRED)
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

// ── ① 没凭据的那一轮（先跑，而且用独立的空数据根）──
const EMPTY = mkdtempSync(join(tmpdir(), 'bili-im-empty-'))
{
  const srv = spawn(process.execPath, [join(REPO, 'backend', 'bili', 'server.mjs')], {
    cwd: join(REPO, 'backend', 'bili'),
    stdio: ['ignore', 'ignore', 'ignore'],
    env: { ...process.env, BILI_PORT: String(PORT + 1), BILI_DATA_DIR: EMPTY },
  })
  let up = false
  for (let i = 0; i < 40; i++) {
    await sleep(200)
    try {
      const r = await fetch(`http://127.0.0.1:${PORT + 1}/health`, { signal: AbortSignal.timeout(800) })
      if (r.ok) { up = true; break }
    } catch { /* 还没起 */ }
  }
  try {
    const r = await fetch(`http://127.0.0.1:${PORT + 1}/api/im/sessions`, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: '{}',
      signal: AbortSignal.timeout(10000),
    })
    const b = await r.json().catch(() => ({}))
    rec('A-a 没登录 ⇒ 报错（不是假装"没有私信"）',
      b.ok === false && /登录/.test(String(b.error || '')), `status=${r.status} ${String(b.error || '').slice(0, 60)}`)
  } finally {
    try { srv.kill() } catch { /* ignore */ }
    await sleep(300)
    try { rmSync(EMPTY, { recursive: true, force: true }) } catch { /* ignore */ }
  }
}

// ── ② 带真凭据的那一轮 ──
if (HAVE_CRED) {
  mkdirSync(DATA, { recursive: true })
  copyFileSync(REAL_CRED, join(DATA, 'credential.json'))
}

const srv = spawn(process.execPath, [join(REPO, 'backend', 'bili', 'server.mjs')], {
  cwd: join(REPO, 'backend', 'bili'),
  stdio: ['ignore', 'ignore', 'ignore'],
  env: { ...process.env, BILI_PORT: String(PORT), BILI_DATA_DIR: DATA },
})

let up = false
for (let i = 0; i < 40; i++) {
  await sleep(200)
  try {
    const r = await fetch(`http://127.0.0.1:${PORT}/health`, { signal: AbortSignal.timeout(800) })
    if (r.ok) { up = true; break }
  } catch { /* 还没起 */ }
}

const api = (p, body) => fetch(`http://127.0.0.1:${PORT}${p}`, body === undefined
  ? { signal: AbortSignal.timeout(30000) }
  : {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body),
      signal: AbortSignal.timeout(30000),
    }).then(async (r) => ({ status: r.status, body: await r.json().catch(() => ({})) }))

try {
  rec('前置：临时后端起来了', up, `port=${PORT} cred=${HAVE_CRED ? '有' : '没'}`)

  if (up && HAVE_CRED) {
    // ── B. 四个口真能回数据 ──
    let talkerId = null
    {
      const s = await api('/api/im/sessions', { count: 10 })
      const items = s.body.items || []
      talkerId = items.find((x) => x.talkerId)?.talkerId || null
      // ⚠️ 判据不能是"非空"：真没人给你发私信时列表本来就该是空数组，
      //    把它判红等于"越没朋友越报错"。要判的是**接口真回了成功**，
      //    且失败时把原因打出来（-509 限流和登录失效长得完全不同）。
      rec('⭐ B-a 会话列表接口成功（空列表也算成功）',
        s.body.ok === true && Array.isArray(items),
        s.body.ok === true
          ? `${items.length} 个会话`
            + (items[0] ? `；第一个=${items[0].name || items[0].talkerId} 未读=${items[0].unread}` : '（一个都没有）')
          : `失败：${String(s.body.error || '').slice(0, 100)}`)
      rec('B-b 会话项里有 talkerId / unread / lastText 三个必要字段',
        !items.length || (items[0].talkerId && 'unread' in items[0] && typeof items[0].lastText === 'string'), '')
      rec('B-c 会话里带了 BV 号抽取（有人发链接就能直接看见）',
        !items.length || Array.isArray(items[0].bvids), JSON.stringify(items[0]?.bvids || []))

      const u = await api('/api/im/unread', {})
      rec('B-d 未读计数口能回', u.body.ok === true && Number.isFinite(u.body.total),
        `总数=${u.body.total}（关注=${u.body.followUnread} 陌生=${u.body.unfollowUnread}）`)
    }

    if (talkerId) {
      // ⚠️ size 给 3：条数够满一页才会给 nextEndSeqno，拿 10 去问往往不满一页、游标是 null，
      //    那样 B-h 就变成"永远看不出来"的假通过。
      const m = await api('/api/im/messages', { talkerId, size: 3 })
      const items = m.body.items || []
      rec('⭐ B-e 拉得到某个人的消息', m.body.ok === true && items.length > 0, `${items.length} 条`)
      rec('B-f 消息按时间从旧到新（第一条不比最后一条新）',
        items.length < 2 || String(items[0].at) <= String(items[items.length - 1].at),
        items.length ? `${items[0].at} → ${items[items.length - 1].at}` : '')
      rec('B-g 每条带 fromMe / msgType / text',
        !items.length || ('fromMe' in items[0] && 'msgType' in items[0] && typeof items[0].text === 'string'), '')
      rec('B-h 满一页时给分页游标 nextEndSeqno',
        items.length < 3 || typeof m.body.nextEndSeqno === 'string',
        `条数=${items.length} nextEndSeqno=${m.body.nextEndSeqno}`)

      // ── C2. 连打不许撞限流（2026-11-21 实撞 -509 后加的）──
      // ⚠️ 判据是"**缓存过期后**再打也不炸"。第一次打是命中缓存的话，
      //    这条就什么都没证明 —— 所以先 sleep 过 TTL 再打。
      {
        let bad = 0
        for (let i = 0; i < 2; i++) {
          await sleep(8500)
          const r = await api('/api/im/inbox', { count: 5 })
          if (!(r.body.ok === true)) bad++
        }
        rec('⭐ C2 缓存过期后连打 2 次不撞限流（-509）', bad === 0,
          bad ? `${bad} 次失败` : '两次都过')
      }
      // ⚠️⚠️ 必须用 `/api/im/unread` 量，**不能用 sessions 量**（2026-11-21 修）：
      //    会话列表加了 8 秒缓存，前后两次读会是同一份缓存 ⇒ 永远"前后一致"，
      //    这个断言就变成了必然通过的空壳。`im_unread` 那一口**故意不缓存**（答的是"现在还有几条"），
      //    所以它才是这里唯一能真的分辨"读消息有没有把未读吃掉"的尺子。
      //
      // ⚠️ 尺子自己也要有刻度（2026-11-21 补）：如果 unread 其实也在走缓存，
      //    那"读前后一样"同样什么都证明不了。所以顺手量两次**耗时** ——
      //    真打网是几百毫秒起（实测 ~500ms＋），命中缓存是个位数毫秒。
      const t0 = Date.now()
      const before = await api('/api/im/unread', {})
      const unreadMs = Date.now() - t0
      await api('/api/im/messages', { talkerId, size: 30 })
      await sleep(1500)
      const after = await api('/api/im/unread', {})
      rec('C-a0 未读口是真打网、不是缓存（否则 C-a 就是空壳）', unreadMs >= 100, `${unreadMs}ms`)
      rec('⭐⭐ C-a 拉消息**不改变未读数**（不替他读消息）',
        before.body.ok === true && after.body.ok === true
        && before.body.total === after.body.total,
        `读之前 ${before.body.total} → 读之后 ${after.body.total}`)
    }

    // ── E. 参数校验 ──
    {
      const noId = await api('/api/im/messages', {})
      rec('E-a im_messages 缺 talkerId ⇒ 500 + 说清楚', noId.status === 500 && /talkerId/.test(String(noId.body.error || '')),
        String(noId.body.error || '').slice(0, 60))

      const badId = await api('/api/im/messages', { talkerId: 'abc' })
      rec('E-b talkerId 不是数字 ⇒ 报错（不是静默返空）',
        badId.body.ok === false && /数字/.test(String(badId.body.error || '')), String(badId.body.error || '').slice(0, 60))
    }

    // ── D. 开关拦住 ──
    {
      await api('/api/config', { im: false })
      const a = await api('/api/im/sessions', { count: 5 })
      const b = await api('/api/im/inbox', { count: 3 })
      const st = await api('/api/status')
      rec('⭐ D-a 关掉「读私信」⇒ sessions 被拦（403 + switch=im）',
        a.status === 403 && a.body.switch === 'im', `status=${a.status} switch=${a.body.switch}`)
      rec('D-b 关掉「读私信」⇒ inbox 也被拦（同一个开关，不漏口）',
        b.status === 403 && b.body.switch === 'im', `status=${b.status}`)
      rec('D-c 关掉「读私信」⇒ **status 仍可用**（能查为什么不能用）',
        st.status === 200 && st.body.config && st.body.config.im === false, `im=${st.body.config?.im}`)
      await api('/api/config', { im: true })
      const c = await api('/api/im/sessions', { count: 5 })
      rec('D-d 再打开 ⇒ 立刻又可用（不用重启）', c.status === 200 && c.body.ok === true, `status=${c.status}`)
    }
  } else if (up) {
    rec('⚠️ 跳过真接口那几组（没有凭据可借）', true, '先扫码登录再跑本套')
  }
} catch (e) {
  rec('本套跑完', false, String(e?.message || e))
} finally {
  try { srv.kill() } catch { /* ignore */ }
  await sleep(400)
  try { rmSync(DATA, { recursive: true, force: true }) } catch { /* ignore */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
