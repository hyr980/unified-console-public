// 情绪片段（emo2_episodes）的**轮次键**：不许把整轮丢掉（2026-11-19 查出来的真缺陷）。
//
// ⚠️ 这一套压的不是算术，是**键的生成**：
//    片段键原来写死 `${sessionKey}#t${round.turn ?? 'latest'}`。
//    codex 和 antigravity **都不传 turn**（它们读不出 DSH 会话日志，只有自己那份计数器）
//    ⇒ round.turn 恒为 undefined ⇒ 同一会话的**所有轮**都变成 `#tlatest`。
//    而 `pushEpisode` 开头有一句「先删同 round_key 的旧片段」（防一轮被投多次幅度叠成 4 倍）
//    ⇒ 那条例行保护在这里反过来成了**每轮覆盖上一轮**。
//
// 实测证据（2026-11-19，生产库）：
//    antigravity  72 轮 → 只剩 **2** 条片段（两个会话各一条，都是 `#tlatest:work`）
//    codex         6 轮 → **0** 条片段
//    表象是"这两家的情绪一直是平的"，真因是片段根本没留下来。
//
// 判据要能**区分正反**，所以两条都要：
//    ① 没有 turn / roundId 的两轮必须留下**两条**片段（修好前是 1 条 —— 覆盖掉了）
//    ② 同一轮重复上报（同一个 roundId）仍然只留**一条**（防叠幅度的原意不能丢）
// ② 是防"修过头"的：只做 ① 的话，把 roundKey 整个删掉也能过 ①，
//    但那会让 fish 那条路上的一轮被投多次、幅度叠成 N 倍。
//
// 跑法：node tools/test-emotion-episode-key.mjs（不需要开发实例，不碰生产库）

import { mkdtempSync, rmSync } from 'node:fs'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { tmpdir } from 'node:os'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const tmp = mkdtempSync(join(tmpdir(), 'emo-key-'))
try {
  const { processRound } = await import(
    pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'lib', 'emotion2', 'engine.mjs')).href
  )
  const { DatabaseSync } = await import('node:sqlite')

  /**
   * 喂一轮，返回这一轮之后片段总数。
   *
   * ⚠️ 这里固定 `aborted: true`：这才是**不依赖模型**也能产生片段的入口。
   *    `engine` 的"值得记"判据是「出事 or 真难且办成」，
   *    而成果分走模型、`skipModel` 下恒 0.5；费劲度要凑到 0.85 极难。
   *    唯一稳的负性入口是 `aborted`（被用户中途掐断）—— 见 engine 的 `abortedBump`：
   *    "被掐断是强社交信号，不看门槛，直接投一条负性"。
   *
   * ⚠️⚠️ 第一版我用的是 `toolFails: 3`（以为"出事"就够），实测**一条片段都没产生**，
   *    于是 9 条判据里 7 条红、2 条假绿（空数组上比"键里没有 latest"永远成立）。
   *    这就是"判据要先能产生数据，否则正反都看不在眼里"。
   */
  async function feed(db, round) {
    await processRound(db, {
      sessionId: round.sessionId,
      steps: round.steps ?? 5,
      toolCalls: round.toolCalls ?? 5,
      toolFails: round.toolFails ?? 3,
      aborted: round.aborted !== false,
      wallAt: round.wallAt,
      ...(round.turn != null ? { turn: round.turn } : {}),
      ...(round.roundId ? { roundId: round.roundId } : {}),
      ...(round.source ? { source: round.source } : {}),
    }, { skipModel: true })
    return db.prepare('SELECT COUNT(*) c FROM emo2_episodes').get().c
  }

  // ─────────── ① 没有 turn / roundId 的两轮：必须留两条 ───────────
  //
  // 真实形态：antigravity / codex 上报时只有 sessionId + 计数，没有轮号。
  // 修好前这两轮会撞同一个 `#tlatest`，第二条把第一条删掉 ⇒ 只剩 1 条。
  {
    const db = new DatabaseSync(join(tmp, 'no-turn.db'))
    const sid = 'sess-no-turn-0001'
    const t1 = Date.now() - 60_000
    const t2 = Date.now()

    const n1 = await feed(db, { sessionId: sid, wallAt: t1 })
    rec('①-a 第一轮产生一条片段', n1 === 1, `episodes=${n1}`)

    const n2 = await feed(db, { sessionId: sid, wallAt: t2 })
    rec('⭐⭐ ①-b 第二轮**不被上一轮覆盖**（修好前这里是 1，第二条把第一条删了）',
      n2 === 2, `episodes=${n2}`)

    const keys = db.prepare('SELECT round_key FROM emo2_episodes ORDER BY created_at').all().map((r) => r.round_key)
    rec('①-c 两条的 round_key 不同（不是同一个 #tlatest）',
      keys.length === 2 && keys[0] !== keys[1], JSON.stringify(keys))
    rec('①-d round_key 里不再出现 `latest`（那是"所有轮挤在一起"的记号）',
      keys.every((k) => !String(k).includes('latest')), JSON.stringify(keys))

    db.close()
  }

  // ─────────── ② 同一轮重复上报：仍然只留一条 ───────────
  //
  // ⚠️ 防"修过头"：把去重整个删掉也能过 ①，但那会让一轮被投多次 ⇒ 幅度叠成 N 倍。
  //    fish 那条路（读得到日志）每轮都有稳定的 `t${turn}`，必须继续原地覆盖。
  {
    const db = new DatabaseSync(join(tmp, 'same-round.db'))
    const sid = 'sess-same-round-0001'

    const n1 = await feed(db, { sessionId: sid, wallAt: Date.now(), roundId: 't7' })
    rec('②-a 带 roundId 的第一条记下了', n1 === 1, `episodes=${n1}`)

    const n2 = await feed(db, { sessionId: sid, wallAt: Date.now(), roundId: 't7' })
    rec('⭐⭐ ②-b 同一 roundId 再报一次 ⇒ 原地替换，不新增（防幅度叠成 2 倍）',
      n2 === 1, `episodes=${n2}`)

    const n3 = await feed(db, { sessionId: sid, wallAt: Date.now(), roundId: 't8' })
    rec('②-c 换一个 roundId ⇒ 是新的一轮，要留下第二条',
      n3 === 2, `episodes=${n3}`)

    db.close()
  }

  // ─────────── ③ 有 turn（读得到日志的宿主）用 t${turn}，键要稳定 ───────────
  {
    const db = new DatabaseSync(join(tmp, 'with-turn.db'))
    const sid = 'sess-with-turn-0001'

    const n1 = await feed(db, { sessionId: sid, wallAt: Date.now(), turn: 3, roundId: 't3' })
    const k1 = db.prepare('SELECT round_key FROM emo2_episodes LIMIT 1').get()?.round_key
    rec('③-a 带轮号那条的 round_key 里含 t3', /t3/.test(String(k1)), String(k1))

    // 同样的轮再报：墙钟变了，但键必须跟着 roundId 走、不能跟着时间走
    await new Promise((r) => setTimeout(r, 15))
    const n2 = await feed(db, { sessionId: sid, wallAt: Date.now(), turn: 3, roundId: 't3' })
    rec('⭐⭐ ③-b 同一轮重报时键不跟墙钟变（跟了就会每报一次多一条）',
      n2 === n1, `before=${n1} after=${n2}`)

    db.close()
  }

  // ─────────── ④ emo2_rounds.round_id 不许落成空串 ───────────
  //
  // ⚠️ 为什么单独压：空串有两个实际后果，都不是"看着难看"而已
  //    ① 唯一索引写的是 `WHERE round_id <> ''` ⇒ 空串**不被约束**，
  //       同一轮被报两次就真多两行（`emo2_rounds` 是情绪结算的账，多一行就是多算一次）
  //    ② 事后没法按轮查：`WHERE round_id=''` 会把整个会话的行全捞出来
  //    实测撞到的：codex 6/6 全空、antigravity 69/69 全空。
  //
  //    ⚠️ 判据不是"不等于空串"就够 —— 还要跟片段键**同口径**：
  //       同一轮在 emo2_rounds 和 emo2_episodes 里必须是同一个键，
  //       否则"按轮对账"（拿轮表对片段表）永远对不上。
  {
    const db = new DatabaseSync(join(tmp, 'round-id.db'))
    const sid = 'sess-round-id-0001'

    await feed(db, { sessionId: sid, wallAt: Date.now() })
    const r1 = db.prepare('SELECT round_id FROM emo2_rounds').get()
    rec('⭐⭐ ④-a 不传 roundId 时 round_id 也不是空串（空串会绕过唯一索引）',
      !!r1 && String(r1.round_id || '').length > 0, JSON.stringify(r1))

    const ep1 = db.prepare('SELECT round_key FROM emo2_episodes').get()
    // ⚠️ 格式是 `<sessionId>#<键>`（见 engine 的 roundKeyEp），所以判"包含"不判"以它开头"。
    //    第一版我写成 startsWith ⇒ 当场红，而红的原因是我的断言写反了、不是实现错。
    // ⚠️⚠️ 但**光判 includes 是假绿**：`String(anything).includes('')` 恒为 true，
    //    退回旧写法（round_id 落空串）时这条照样绿 —— 反向验证时实测撞到。
    //    ⇒ 必须先把"round_id 非空"当前提，再判包含。
    rec('④-b round 表与片段表用的是同一个轮次键（能按轮对账）',
      !!r1 && !!ep1
        && String(r1.round_id || '').length > 0
        && String(ep1.round_key).includes(String(r1.round_id)),
      `round_id=${r1 && r1.round_id} / round_key=${ep1 && ep1.round_key}`)

    // ④-c 第二轮的 round_id 必须跟第一轮不同（不能所有轮共用一个兜底值）
    const firstId = String(r1.round_id)
    await feed(db, { sessionId: sid, wallAt: Date.now() + 1000 })
    const ids = db.prepare('SELECT round_id FROM emo2_rounds ORDER BY id').all().map((r) => String(r.round_id))
    rec('⭐⭐ ④-c 两轮拿到两个不同的 round_id（共用兜底值等于把两轮糊成一轮）',
      ids.length === 2 && ids[0] !== ids[1], JSON.stringify(ids))

    db.close()
  }
} finally {
  try { rmSync(tmp, { recursive: true, force: true }) } catch { /* 临时目录，删不掉也无所谓 */ }
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
