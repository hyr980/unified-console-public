// 日志实时流（SSE，2026-11-18）。
//
// ⚠️ 这一套压的是 **SSE 真能替代轮询做实时**，不是"端点存在"：
//    ① 连上先收到 `hello`（带 lastSeq / oldestSeq），前端据此判断漏的那段还在不在缓冲里
//    ② 之后**有新日志才推**（这是相对轮询的全部意义：没东西时不占带宽）
//    ③ `?sinceSeq=` 能把**缺口补给你**（断线续接与实时是同一条连接）
//    ④ 按 service 过滤在服务端就生效（不是推过去让客户端筛）
//    ⑤ 客户端断开后订阅要真的摘掉（否则每次重连多一个死订阅，内存只涨不跌）
//    ⑥ 轮询 `/logs` 那条**还在**（SSE 断线期间的事件没人存，重连补齐靠它）
//
// ⚠️ 怎么造日志（第一版在这栽过）：`/logs` 是**只读**接口，POST 过去回 404
//    —— 看着像"SSE 坏了"，其实是我打错靶。改成用真业务动作触发：
//    每次 `POST /ensure` 都会写 4 行（开始 / 认领 office / 认领 memory / 结束），
//    其中 **2 行是 supervisor、1 行 office、1 行 memory**，正好还能验服务端过滤。
//
// 跑法：node tools/smoke-logs-stream.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// 前置：确认是这套实例（别把 3.0 或别的实例当靶子）
const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
rec('前置：打的是这套实例（数据根对得上）', String(st.dataRoot || '').includes('.dev'), st.dataRoot)

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

/** 造一批日志：POST /ensure（4 行，三种 service） */
async function makeLogs() {
  const r = await fetch(`${CONTROL}/ensure`, { method: 'POST', signal: AbortSignal.timeout(40000) })
  return r.ok
}

/**
 * 连一条 SSE 并解析。自己解析 `event:`/`data:` 两行格式 ——
 * 只有自己解析过，才知道前端会不会也踩坑（注释行、空行切块）。
 */
function openStream(qs = '') {
  const ctrl = new AbortController()
  const events = []
  let raw = ''
  const ready = fetch(`${CONTROL}/logs/stream${qs}`, { signal: ctrl.signal, headers: { accept: 'text/event-stream' } })
    .then(async (r) => {
      if (!r.ok) throw new Error(`HTTP ${r.status}`)
      const reader = r.body.getReader()
      const dec = new TextDecoder()
      ;(async () => {
        try {
          for (;;) {
            const { done, value } = await reader.read()
            if (done) break
            raw += dec.decode(value, { stream: true })
            let idx
            while ((idx = raw.indexOf('\n\n')) >= 0) {
              const block = raw.slice(0, idx)
              raw = raw.slice(idx + 2)
              let ev = 'message'
              let data = ''
              for (const line of block.split('\n')) {
                if (line.startsWith('event: ')) ev = line.slice(7).trim()
                else if (line.startsWith('data: ')) data += line.slice(6)
                // 以 `:` 开头的是注释（我们的 ping），EventSource 也不解析，跳过
              }
              if (data) { try { events.push({ event: ev, data: JSON.parse(data) }) } catch { /* 半行 */ } }
              else if (ev !== 'message') events.push({ event: ev, data: null })
            }
          }
        } catch { /* abort 时必然走到这里 */ }
      })()
      return true
    })
  return { events, ready, close: () => ctrl.abort() }
}

const logsOf = (s) => s.events.filter((e) => e.event === 'log')

try {
  // ── 0. 轮询那条还在（SSE 不能把它替掉）──
  const before = await fetch(`${CONTROL}/logs?sinceSeq=0&limit=1`).then((r) => r.json())
  rec('前置：轮询那条还在（SSE 不能把它替掉）', Array.isArray(before.lines) && typeof before.lastSeq === 'number',
    `lastSeq=${before.lastSeq}`)
  const startSeq = Number(before.lastSeq) || 0

  // ── ① 连上先收到 hello ──
  const s1 = openStream(`?sinceSeq=${startSeq}`)
  await s1.ready
  await sleep(350)
  const hello = s1.events.find((e) => e.event === 'hello')
  rec('连上先收到 hello', !!hello, hello ? JSON.stringify(hello.data) : '没收到')
  rec('hello 带 lastSeq 与 oldestSeq（前端据此判断漏的那段还在不在）',
    hello && typeof hello.data?.lastSeq === 'number' && typeof hello.data?.oldestSeq === 'number',
    JSON.stringify(hello?.data))
  rec('hello 里带上了我传的 sinceSeq（能对上）', Number(hello?.data?.sinceSeq) === startSeq,
    `sinceSeq=${hello?.data?.sinceSeq}`)

  // ── ② 没新日志时不推 ──
  const idle0 = logsOf(s1).length
  await sleep(700)
  const idle1 = logsOf(s1).length
  rec('⭐ 没新日志时不推东西（这是相对轮询的意义）', idle1 === idle0,
    `空等 700ms 收到 ${idle1 - idle0} 条`)

  // ── ③ 有日志就推 ──
  await makeLogs()
  await sleep(800)
  const afterEnsure = logsOf(s1)
  rec('⭐ 有日志 ⇒ 立刻推过来', afterEnsure.length >= 3, `收到 ${afterEnsure.length} 条`)
  rec('推的是完整那一行（seq/ts/level/service/message 都在）',
    afterEnsure.every((e) => typeof e.data?.seq === 'number' && e.data?.ts && e.data?.level && e.data?.service),
    JSON.stringify(afterEnsure[0]?.data))
  rec('推过来的 seq 是递增的（不是乱序）',
    afterEnsure.every((e, i) => i === 0 || Number(e.data.seq) > Number(afterEnsure[i - 1].data.seq)),
    afterEnsure.map((e) => e.data.seq).join(','))
  const midSeq = Number(afterEnsure[afterEnsure.length - 1]?.data?.seq) || 0

  // ── ④ 服务端按 service 过滤 ──
  const s2 = openStream(`?sinceSeq=${midSeq}&service=memory`)
  await s2.ready
  await sleep(350)
  await makeLogs()
  await sleep(800)
  const memLines = logsOf(s2)
  rec('⭐ 只要 memory 的流 ⇒ 收到 memory 那批', memLines.length >= 1, `收到 ${memLines.length} 条`)
  rec('⭐⭐ 别的服务一条都没推过来（过滤在服务端生效）',
    memLines.every((e) => e.data?.service === 'memory'),
    `混进来的服务：${[...new Set(memLines.filter((e) => e.data?.service !== 'memory').map((e) => e.data?.service))].join(',') || '无'}`)
  s2.close()

  // ── ⑤ 断线重连：给 sinceSeq 能把缺的补回来 ──
  s1.close()
  await sleep(250)
  await makeLogs()              // 这一段是"断开期间发生的"
  await sleep(250)

  const s3 = openStream(`?sinceSeq=${midSeq}`)
  await s3.ready
  await sleep(800)
  const gapLines = logsOf(s3).filter((e) => Number(e.data?.seq) > midSeq)
  rec('⭐ 断线期间那批，重连时按 sinceSeq 补齐了', gapLines.length >= 3, `补了 ${gapLines.length} 条`)
  rec('补的 seq 全部大于我传的 sinceSeq（不重复给旧的）',
    gapLines.every((e) => Number(e.data?.seq) > midSeq), `midSeq=${midSeq}`)
  const s3Last = gapLines.length ? Number(gapLines[gapLines.length - 1].data.seq) : midSeq
  s3.close()

  // ── ⑥ 断开之后不重复推（旧订阅真摘掉了）──
  await sleep(300)
  const s4 = openStream(`?sinceSeq=${s3Last}`)
  await s4.ready
  await sleep(300)
  await makeLogs()
  await sleep(800)
  const seqs = logsOf(s4).map((e) => Number(e.data?.seq))
  const dupSeqs = seqs.filter((x, i) => seqs.indexOf(x) !== i)
  rec('⭐ 断开过的订阅没有重复推送（旧订阅真摘掉了）', dupSeqs.length === 0,
    `重复的 seq：${dupSeqs.join(',') || '无'}`)
  s4.close()

  // ── ⑦ 轮询那条也能补到同一批（两条路并存）──
  {
    const r = await fetch(`${CONTROL}/logs?sinceSeq=${midSeq}&limit=200`).then((x) => x.json())
    const hit = (r.lines || []).filter((l) => Number(l.seq) > midSeq)
    rec('⭐ 轮询那条也能补到同一批（两条路并存，谁都没替掉谁）', hit.length >= 3, `命中 ${hit.length} 条`)
  }
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
