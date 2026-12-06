// 会话日志读取：后端自己从这里取「思考字数 / 步数」这类插件拿不到的量。
//
// 为什么后端读、不让插件传：
//   插件能挂的钩子只有 tools/result，拿不到 reasoning 正文（那是主模型输出，
//   不经过工具层）。而思考字数是费劲度里权重第二大的信号（0.35）。
//   让插件去猜只会失真；后端能直接读会话日志，那就后端读。
//
// ⚠️ 会话文件格式（2026-11-02 实测）：
//   一个会话＝一个目录，里面只有 session.v4.jsonl.zstd
//   **多帧 zstd**（魔数 0x28 b5 2f fd），一帧可含多行 JSON 事件。
//   事件里 data.turn 标了属于第几轮；reasoning 在
//   assistant/message 的 data.message.content[] 里 {type:'reasoning', text}。
import fs from 'node:fs'
import zlib from 'node:zlib'
import { join, dirname } from 'node:path'

const MAGIC = Buffer.from([0x28, 0xb5, 0x2f, 0xfd])
const MAX_FRAMES = 20000

/** 会话根目录（可用环境变量覆盖，测试时指到别处） */
export function sessionsRoot() {
  if (process.env.MEM3_SESSIONS_ROOT) return process.env.MEM3_SESSIONS_ROOT
  // 默认 ~/dsh-data/dsh/data（不写死盘符与用户名）
  const home = process.env.DSH_HOME
    || join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data', 'dsh', 'data')
  return join(home, 'sessions')
}

/** 解压多帧 zstd → 行数组 */
export function readZstdLines(file) {
  const buf = fs.readFileSync(file)
  let off = 0
  let frames = 0
  const chunks = []
  while (off < buf.length) {
    const rest = buf.subarray(off)
    let out
    try { out = zlib.zstdDecompressSync(rest) } catch { break }
    chunks.push(out)
    frames++
    const idx = rest.indexOf(MAGIC, 1)
    if (idx < 0) break
    off += idx
    if (frames > MAX_FRAMES) break
  }
  return Buffer.concat(chunks).toString('utf8').trim().split('\n').filter(Boolean)
}

/**
 * 按 sessionId 找会话文件。目录名可能是 `session-<uuid>` 或裸 uuid。
 * @returns {string|null}
 */
export function findSessionFile(sessionId) {
  if (!sessionId) return null
  const root = sessionsRoot()
  if (!fs.existsSync(root)) return null
  const id = String(sessionId).replace(/^session-/, '')

  // 1) 先按「session-<id>」找（DSH 现在的命名）
  const direct = []
  try {
    for (const ws of fs.readdirSync(root, { withFileTypes: true })) {
      if (!ws.isDirectory()) continue
      for (const cand of [`session-${id}`, id]) {
        const p = join(root, ws.name, cand)
        if (!fs.existsSync(p)) continue
        const f = join(p, 'session.v4.jsonl.zstd')
        if (fs.existsSync(f)) direct.push(f)
      }
    }
  } catch { /* 读不到就当没有 */ }

  if (direct.length) return direct[0]
  return null
}

/**
 * 从会话事件里汇总「每一轮」的客观事实。
 * @returns {Map<number, {turn, steps, toolCalls, toolFails, reasoningChars, lastTime}>}
 */
export function roundsOf(lines) {
  const m = new Map()
  const ensure = (t) => {
    if (!m.has(t)) m.set(t, { turn: t, steps: 0, toolCalls: 0, toolFails: 0, reasoningChars: 0, lastTime: 0 })
    return m.get(t)
  }
  for (const l of lines) {
    let j
    try { j = JSON.parse(l) } catch { continue }
    const t = j.data?.turn
    if (t == null) continue
    if (j.type === 'step/start' || j.type === 'step/end') {
      if (j.type === 'step/start') ensure(t).steps++
    }
    if (j.type === 'tool/call') ensure(t).toolCalls++
    if (j.type === 'tool/result') {
      const r = ensure(t)
      // ⭐ 2026-11-02 18:37 改（用户定）：
      //    **只把框架判定的失败算失败**（isError === true：参数错、工具不存在、执行抛异常）。
      //    用户原话：「工具都在注册表里固定着，工具描述也写好了给你看，
      //    报错就是你用不对了」⇒ 崩溃＝用错，算失败，这条成立。
      //    ⚠️ 但 `exitCode !== 0` **不算失败**：grep 没匹配、find 没找到、
      //    test 有断言失败，本来就返回 1，那是「查了，结果是没有」，不是崩溃。
      //    原来两者混在一起数，failures 被这些正常非零退出虚高。
      //    非零退出单独记 nonzeroExits，供排查用，不进结算句、不参与任何判定。
      const msg = j.data?.message
      const meta = j.data?.meta
      const exitCode = meta?.opsShell?.exitCode
      if (msg && msg.isError === true) r.toolFails++
      else if (typeof exitCode === 'number' && exitCode !== 0) r.nonzeroExits = (r.nonzeroExits || 0) + 1
    }
    if (j.type === 'assistant/message') {
      const r = ensure(t)
      for (const c of (j.data?.message?.content || [])) {
        if (c.type === 'reasoning' && c.text) r.reasoningChars += c.text.length
      }
    }
    if (j.type === 'turn/end') {
      const r = ensure(t)
      r.lastTime = j.time || 0
      // ⭐ 2026-11-02 18:33 加：这一轮是不是被用户掐断的。
      //    成败判据从「工具失败率」改成「中止与否」，需要这个事实
      //    （用户：工具是注册表里固定的，正常调用不该失败，失败率是脏信号）。
      //    日志形态：{"turn":85,"reason":{"kind":"aborted","reason":{"kind":"user"}}}
      const why = j.data?.reason
      r.aborted = why?.kind === 'aborted'
      r.abortCause = (why?.reason && why.reason.kind) || null
    }
  }
  return m
}

/**
 * 探一个会话的日志状态：**有没有这个文件**、**里面有没有已闭合的轮**。
 *
 * ⚠️ 为什么要区分「文件不存在」和「文件存在但还没闭轮」（2026-11-19 查到真缺陷后加的）：
 *    原来只有一个 `latestRound()`，两种情况都回 `null` ⇒ 调用方分不清
 *    「这个 agent 的宿主不写会话日志」（比如 antigravity，它靠插件自己报数）
 *    和「日志写着呢，就是你报得太早，那一轮还没结束」。
 *    混在一起的结果：前者本该照用插件给的数，后者本该等一等 —— 只能二选一，必错一边。
 *
 * @param {string} sessionId
 * @returns {{found:boolean, closed:object|null, open:object|null, totalRounds:number, file:string|null}}
 *   found＝日志文件找到了吗；closed＝最后一轮**已闭合**的；open＝最后一轮（可能是进行中的）
 */
export function roundProbe(sessionId) {
  const none = { found: false, closed: null, open: null, totalRounds: 0, byTurn: new Map(), file: null }
  const f = findSessionFile(sessionId)
  if (!f) return none
  let arr
  // ⚠️ 声明在 try 外面：下面返回值要用它（第一版写在 try 里 ⇒ ReferenceError，测试当场炸）
  let rounds
  try {
    rounds = roundsOf(readZstdLines(f))
    if (!rounds.size) return { ...none, found: true, file: f, byTurn: rounds }
    arr = [...rounds.values()].sort((a, b) => a.turn - b.turn)
  } catch {
    // 文件在但读不动（正被写、或格式变了）：当作"不知道"，**不当作没有**
    return { ...none, found: true, file: f }
  }
  const closed = arr.filter((r) => Number(r.lastTime) > 0)
  return {
    found: true,
    closed: closed.length ? closed.at(-1) : null,
    open: arr.at(-1),
    totalRounds: arr.length,
    // ⭐ 按轮号直取（2026-11-19 加）。插件在 `agent/turn-stopping` 里能拿到**确切轮号**，
    //    拿它来查比"猜最新那轮"准得多：钩子触发的那一瞬，下一轮可能已经开始了，
    //    "最新轮"就不再是"刚结束的那轮"（第一版就是栽在这上头）。
    byTurn: rounds,
    file: f,
  }
}

/**
 * 取某个会话里最后一轮**已结束**的统计（后端用来补全插件传来的空字段）。
 *
 * ⚠️ 2026-11-02 实测坑：一开始直接取「最大 turn」，结果拿到的是**正在进行的那一轮**
 *    ——它的 lastTime 还是 0（没有 turn/end 事件），步数和工具数只是那一刻的快照。
 *    用它算出来的费劲度会系统性偏低（本轮后半段还没发生）。
 *    ⇒ 只认**有 turn/end** 的轮；全都没闭合就返回 null，让调用方别补。
 *
 * @param {string} sessionId
 * @param {object} opts {includeOpen:true 时连进行中的那轮也返回（调试用）}
 * @returns {object|null}
 */
export function latestRound(sessionId, opts = {}) {
  const f = findSessionFile(sessionId)
  if (!f) return null
  try {
    const rounds = roundsOf(readZstdLines(f))
    if (!rounds.size) return null
    const arr = [...rounds.values()].sort((a, b) => a.turn - b.turn)
    const closed = arr.filter((r) => Number(r.lastTime) > 0)
    const pick = opts.includeOpen ? arr.at(-1) : closed.at(-1)
    if (!pick) return null
    return { ...pick, file: f, totalRounds: arr.length, closedRounds: closed.length, all: arr }
  } catch {
    return null
  }
}

/**
 * 读这个会话里「用户真正打的字」。
 *
 * ⭐ 判据（2026-11-03 实测，踩过才定的）：`user/message` 里**只有 `data.source.kind === 'user'`**
 *   是真人敲的（带 rpcId + clientTimeZone）。同一个 type 下还混着六种**注入**：
 *     agent-instructions（AGENTS.md）／runtime-context（环境快照，含 memory3:mood）
 *     ／skill-catalog／time-context／tool-jobs（后台作业通知）／user-approval（审批结果）。
 *   ⇒ 光按 `type === 'user/message'` 过滤，会把 AGENTS.md 和环境快照全当成他说的话。
 *
 * ⚠️ turn 归属：user/message 事件**自身没有 data.turn**（实测 33 条全是 undefined），
 *   所以按「它前面最近的那个 turn/start」归属。
 *
 * @param {string[]} lines readZstdLines 的输出
 * @returns {Array<{seq:number,time:number,turn:number|null,text:string}>}
 */
export function userMessagesOf(lines) {
  const out = []
  let curTurn = null
  for (const l of lines) {
    let j
    try { j = JSON.parse(l) } catch { continue }
    if (j.type === 'turn/start') {
      if (j.data?.turn != null) curTurn = j.data.turn
      continue
    }
    if (j.type !== 'user/message') continue
    if (j.data?.source?.kind !== 'user') continue
    const text = (j.data?.content || []).map((c) => c.text || '').join('').trim()
    if (!text) continue
    out.push({ seq: j.seq, time: j.time, turn: curTurn, text })
  }
  return out
}

/** 按 sessionId 直接取用户消息（找不到会话就回空数组） */
export function userMessagesOfSession(sessionId) {
  const f = findSessionFile(sessionId)
  if (!f) return []
  try { return userMessagesOf(readZstdLines(f)) } catch { return [] }
}

export { MAGIC }
