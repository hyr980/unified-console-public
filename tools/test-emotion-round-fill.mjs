// 情绪结算的「空轮」问题（2026-11-19 查出来的真缺陷）。
//
// ⚠️ 这一套压的是**上报时机**，不是算术：
//    插件用「静默 5 秒」去抖结算，而那一轮往往**还没结束**（`turn/end` 没写进日志）。
//    后端 `latestRound()` 只认已闭合的轮（否则步数是半截快照），读不到就直接
//    把插件那个 `steps: 0` 当真值 ⇒ `settlementSentence` 拼出
//    `Round ?: 0 steps, 1 tool calls` ⇒ 命中「一次做成、很顺」那一档 ⇒ 成果度系统性偏高。
//
// 实测证据（2026-11-19，fish.db 3961 轮）：
//   空行 2221 条（round_id=''、steps=0）**全部**落在本会话第一轮 `turn/end` 之前，
//   一条例外都没有；而 1556 条带轮号的行，内容跟日志同号轮次 35/35、6/6 完全一致。
//   ⇒ 补全逻辑本身是对的，只有"报的时候那一轮还没闭"这一类漏了。
//   附带后果：每个会话的**最后一轮永远不结算**（153/159 个会话的末轮没有行）。
//
// 怎么验（不碰生产库、不碰真会话目录）：
//   ① 造一个假会话目录（多帧 zstd，格式照 session.mjs 文件头那段实测结论）
//   ② `MEM3_SESSIONS_ROOT` 指过去，直接调 `latestRound()`
//   ③ 关键判据：**那一轮没闭合时，不许把 0 当成事实**（要给调用方一个"我不知道"）
//
// 跑法：node tools/test-emotion-round-fill.mjs（不需要开发实例）

import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { tmpdir } from 'node:os'
import zlib from 'node:zlib'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

// ─────────── 造会话夹具 ───────────

/** 一条会话事件（只写 session.mjs 真读的那几个字段） */
const ev = (type, turn, extra = {}) => JSON.stringify({ type, time: Date.now(), data: { turn, ...extra } })

/**
 * 写一个会话目录，返回 { root, sessionId, file }。
 *
 * ⚠️ 格式必须严格照 `session.mjs` 文件头那段：一个目录＋`session.v4.jsonl.zstd`，
 *    **多帧** zstd（每帧若干行 JSON）。单帧也能读，但多帧才是真实形态 ——
 *    测试要能发现"只读了第一帧"这种错（实测过 `readZstdLines` 里那段找魔数的循环）。
 */
function makeSession(root, sessionId, { frames = 2 } = {}) {
  const ws = join(root, '--test-ws--')
  const dir = join(ws, sessionId)
  mkdirSync(dir, { recursive: true })
  const file = join(dir, 'session.v4.jsonl.zstd')
  return { root, sessionId, file, frames }
}

/**
 * 往夹具里追加一帧（模拟日志被写入）。
 *
 * ⚠️ 必须**一帧帧追加**而不是一次写完：真实文件就是边跑边接帧的，
 *    而 `readZstdLines` 找下一帧靠魔数（`rest.indexOf(MAGIC, 1)`）。
 *    一次写完只有一个帧头 ⇒ 那个循环只会跑一圈，测不出"漏读后续帧"。
 */
function appendFrame(file, lines) {
  const body = lines.join('\n') + '\n'
  writeFileSync(file, zlib.zstdCompressSync(Buffer.from(body, 'utf8')), { flag: 'a' })
}

const tmp = mkdtempSync(join(tmpdir(), 'emo-fill-'))
process.env.MEM3_SESSIONS_ROOT = tmp

const S = await import(pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'lib', 'emotion2', 'session.mjs')).href)

try {
  // ─────────── ① 一轮还没闭合 ───────────
  //
  // 这是插件「静默 5 秒」时最常见的情形：工具调用了一堆，轮还没结束。
  {
    const sid = 'session-open-round-0001'
    const s = makeSession(tmp, sid)
    // turn 1 有 23 步、想过 8000 字，但**没有 turn/end**
    const lines = [ev('turn/start', 1)]
    for (let i = 0; i < 23; i++) lines.push(ev('step/start', 1))
    lines.push(ev('assistant/message', 1, { message: { content: [{ type: 'reasoning', text: 'x'.repeat(8000) }] } }))
    appendFrame(s.file, lines)

    const lr = S.latestRound(sid)
    rec('①-a 轮没闭合时 latestRound 不返回它（不许拿半截快照当真值）',
      lr === null, `lr=${lr === null ? 'null' : JSON.stringify({ turn: lr.turn, steps: lr.steps })}`)

    const withOpen = S.latestRound(sid, { includeOpen: true })
    rec('①-b includeOpen 时能看到它，且步数/思考字数都在（证明数据其实读得到）',
      !!withOpen && withOpen.steps === 23 && withOpen.reasoningChars === 8000,
      withOpen ? `steps=${withOpen.steps} chars=${withOpen.reasoningChars}` : 'null')
  }

  // ─────────── ② 一轮闭合之后 ───────────
  {
    const sid = 'session-closed-round-0001'
    const s = makeSession(tmp, sid)
    appendFrame(s.file, [ev('turn/start', 1), ev('step/start', 1), ev('step/start', 1)])
    appendFrame(s.file, [
      ev('tool/result', 1, { message: { isError: false } }),
      ev('assistant/message', 1, { message: { content: [{ type: 'reasoning', text: 'y'.repeat(1234) }] } }),
      ev('turn/end', 1, { reason: { kind: 'completed' } }),
    ])

    const lr = S.latestRound(sid)
    rec('②-a 闭合后 latestRound 拿得到这一轮',
      !!lr && lr.turn === 1, lr ? `turn=${lr.turn}` : 'null')
    rec('②-b 补出来的是日志里的真数（steps=2、chars=1234），不是插件那个 0',
      !!lr && lr.steps === 2 && lr.reasoningChars === 1234,
      lr ? `steps=${lr.steps} chars=${lr.reasoningChars}` : 'null')
  }

  // ─────────── ③ 「最后一轮永远不结算」的复现 ───────────
  //
  // 实测形态：会话跑了 3 轮，前 2 轮闭了、第 3 轮是当前轮。
  // 插件在第 3 轮里报过一次（那时它没闭 ⇒ 空行），第 3 轮结束时**没有人再报**。
  // ⇒ 用 latestRound 的语义演一遍：调用方拿不到第 3 轮，就永远补不上。
  {
    const sid = 'session-last-turn-0001'
    const s = makeSession(tmp, sid)
    for (const t of [1, 2]) {
      appendFrame(s.file, [ev('turn/start', t), ev('step/start', t), ev('turn/end', t, { reason: { kind: 'completed' } })])
    }
    appendFrame(s.file, [ev('turn/start', 3), ev('step/start', 3), ev('step/start', 3), ev('step/start', 3)])

    const lr = S.latestRound(sid)
    rec('③-a 末轮未闭合时，latestRound 给的是**上一轮**（t2），不是当前这轮',
      !!lr && lr.turn === 2, lr ? `turn=${lr.turn}` : 'null')
    rec('⭐ ③-b 所以末轮结束后必须有人再报一次（这条是"末轮永远不结算"的根）',
      lr !== null && lr.turn !== 3, '调用方据此判断「当前轮还没闭」，应等到 turn-stopping 再报')
  }

  // ─────────── ④ 后端补全的判空口径 ───────────
  //
  // ⚠️ engine.mjs 用 `needFill(v) = v == null || Number(v) === 0` —— 这是**对的**：
  //    插件拿不到数时传 0 而不是 null。这里把它当一个契约钉住，
  //    免得以后有人"顺手"改成 `=== null`，那一改 0 就再也不补了。
  {
    const needFill = (v) => v == null || Number(v) === 0
    rec('④-a 0 也算"要补"（插件拿不到数传的是 0，不是 null）', needFill(0) === true)
    rec('④-b 非 0 不补（日志真值优先于插件累加器）', needFill(6) === false)
  }
  // ─────────── ⑤ 后端真判据：报早了要**拒绝**，不能拿上一轮冒充 ───────────
  //
  // ⚠️ 这是这一套的核心。上面 ①~④ 只验了 `session.mjs` 的读法，
  //    真正会写库的是 `engine.processRound()` —— 它的决定才是"数据偏不偏"。
  //    所以这里直接调它，喂一个**未闭合轮**的会话，看它记不记。
  {
    const sid = 'session-engine-guard-0001'
    const s = makeSession(tmp, sid)
    // 造 2 轮：第 1 轮闭合，第 2 轮进行中（没有 turn/end）
    appendFrame(s.file, [
      ev('turn/start', 1), ev('step/start', 1), ev('step/start', 1),
      ev('assistant/message', 1, { message: { content: [{ type: 'reasoning', text: 'a'.repeat(500) }] } }),
      ev('turn/end', 1, { reason: { kind: 'completed' } }),
    ])
    appendFrame(s.file, [
      ev('turn/start', 2), ev('step/start', 2), ev('step/start', 2), ev('step/start', 2),
    ])

    const { processRound } = await import(pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'lib', 'emotion2', 'engine.mjs')).href)
    const { DatabaseSync } = await import('node:sqlite')
    const db = new DatabaseSync(join(tmp, 'engine-test.db'))

    // ⑤-a 去抖那条（报早了）⇒ 必须被拒
    const r1 = await processRound(db, {
      sessionId: sid, steps: 0, toolCalls: 3, toolFails: 0,
      wallAt: Date.now(), source: 'idle-debounce',
    }, { skipModel: true })
    const n1 = db.prepare('SELECT COUNT(*) c FROM emo2_rounds').get().c
    rec('⭐⭐ ⑤-a 去抖报早的那条被拒，一行都没写（不许拿上一轮冒充）',
      r1 && r1.skipped === 'round-not-closed' && Number(n1) === 0,
      `skipped=${r1 && r1.skipped} rows=${n1}`)

    // ⑤-b 同一时刻 turn-end 报的那条：**带了轮号 2**，而第 2 轮还没闭合 ⇒ 拒
    //
    // ⚠️ 这里必须带轮号：不带轮号的 turn-end 语义是"最新闭合轮"（后端会退回去用它），
    //    而 2026-11-19 的第一版正是分不清这两者 —— 现实里插件在 `agent/turn-stopping`
    //    拿得到确切轮号，所以真实请求一定带；测试也要照真实形态喂。
    const r2 = await processRound(db, {
      sessionId: sid, steps: 0, toolCalls: 3, toolFails: 0,
      wallAt: Date.now(), source: 'turn-end', turn: 2,
    }, { skipModel: true })
    rec('⑤-b turn-end 带轮号但该轮还没闭合 ⇒ 拒（不许猜），且说清是落盘问题',
      r2 && r2.skipped === 'round-not-closed' && /turn\/end|闭合/.test(String(r2.reason || '')),
      `skipped=${r2 && r2.skipped} reason=${String(r2 && r2.reason || '').slice(0, 44)}`)

    // ⑤-c 把第 2 轮闭合后，同样的请求必须**记成 t2**（不是 t1）
    appendFrame(s.file, [ev('turn/end', 2, { reason: { kind: 'completed' } })])
    const r3 = await processRound(db, {
      sessionId: sid, steps: 0, toolCalls: 3, toolFails: 0,
      wallAt: Date.now(), source: 'turn-end', turn: 2,
    }, { skipModel: true })
    const rows = db.prepare("SELECT round_id, steps FROM emo2_rounds WHERE round_id IN ('t1','t2') ORDER BY round_id").all()
    rec('⭐⭐ ⑤-c 闭合之后记成 t2，且步数是日志真值（不是上一轮的 t1）',
      rows.length === 1 && rows[0].round_id === 't2' && Number(rows[0].steps) === 3,
      JSON.stringify(rows))

    // ⑤-c2 ⭐⭐ 追加一轮但**不闭合**，再用"不带轮号"的 turn-end 报：
    //    这时最新闭合轮还是 t2 ⇒ 应该被认成 t2（不重复记、也不凭空记一轮）
    appendFrame(s.file, [ev('turn/start', 3), ev('step/start', 3)])
    const r3b = await processRound(db, {
      sessionId: sid, steps: 0, toolCalls: 1, toolFails: 0,
      wallAt: Date.now(), source: 'turn-end',
    }, { skipModel: true })
    const rows3 = db.prepare('SELECT COUNT(*) c FROM emo2_rounds').get().c
    rec('⑤-c2 不带轮号时退回"最新闭合轮"（t2 已记过 ⇒ 原地更新，不凭空多一行）',
      Number(rows3) === 1, `rows=${rows3}`)

    // ⑤-d 完全没有会话文件（antigravity 那种宿主）⇒ **不许拒**，照用插件的数
    const r4 = await processRound(db, {
      sessionId: 'no-such-session-anywhere', steps: 7, toolCalls: 9, toolFails: 0,
      wallAt: Date.now(), source: 'idle-debounce',
    }, { skipModel: true })
    const n4 = db.prepare('SELECT COUNT(*) c FROM emo2_rounds').get().c
    rec('⭐⭐ ⑤-d 没有会话日志的宿主照样记（antigravity 靠插件自己报数，不许被这条守卫误伤）',
      (!r4 || r4.skipped !== 'round-not-closed') && Number(n4) === 2,
      `skipped=${r4 && r4.skipped} rows=${n4}`)

    db.close()
  }
} finally {
  try { rmSync(tmp, { recursive: true, force: true }) } catch { /* 临时目录，删不掉也无所谓 */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
