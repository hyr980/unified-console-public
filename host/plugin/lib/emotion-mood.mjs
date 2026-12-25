/**
 * 情绪注入段（`console-mood`）与情绪轮次上报。
 *
 * 从 `host/plugin/lib/index.js` 拆出，保持行为与诊断字段完全一致。
 */

import { sessionKeyOf } from './session-utils.mjs'
import { buildToolCheckEvent, hashWorkspaceKey, renderMoodInjection } from '../../../shared/emotion.mjs'
import { makeSubagentPromptFilter } from './prompt-scope.mjs'

export function createEmotionMood({
  ctx,
  cfg,
  createMoodStore,
  memoryBase,
  resolveWorkspace,
  sessionCwd,
  sessionIdOf,
}) {
  // ─────────────── 情绪注入段（把算出来的情绪递回上下文）───────────────

  /**
   * ⭐ 2026-11-19 加（用户的方向：「能做到上报跟自动注入就行了」）。
   *
   * ⚠️ 为什么要有它：4.0 的情绪链一直只有**进**没有**出** ——
   *    工具成败、用户说的话、`feel` 手动事件都进了 `emo2_episodes`，
   *    但算出来的情绪从来没回到上下文。我自己看不见自己什么心情。
   *
   * 判据从 3.0 的 `renderMoodV2`（`plugin/lib/store.js`）搬过来，改了三处：
   *  ① **数据源换成 HTTP**：3.0 是直开 SQLite 读 `emo2_mood`/`emo2_episodes`，
   *     那是插件和库在同一台机器、同一个进程树下的做法。4.0 的插件不该直连后端的库
   *     （那是"两个服务互相摸对方的落盘"），走后端自己的 `/emotion2/state` 就行 ——
   *     衰减、隔夜清零、同名合并那些逻辑后端已经算好了。
   *  ② **用 `context` 不用 `section`**：情绪每轮都在变，section 在提示词头部，
   *     一变就把前缀缓存从那儿往后全废（3.0 当天血案）。3.0 用的也是 context。
   *  ③ **文案保留 3.0 那套"说人话"**：强度用副词（一点/挺/很/特别），
   *     不用数字 —— 数字会被当成读数，不会当成心情。原因只给最响的那一条。
   *
   * ⚠️ 拿不到就返回空串，绝不抛：情绪是锦上添花，不能因为它挂了就挡住对话。
   */
  const moodStore = createMoodStore()

  /**
   * 写入/失效情绪缓存。**所有写入口都走这里**，别各处直接赋值。
   *
   * ⚠️ 2026-12-08 加（修 #4507 余项）：`at` 以前只写不读，缓存**永不过期**。
   *    后果是长时间闲置后（后端停了、断网、隔夜）第一轮仍把上一回的旧心境
   *    当"当前"注入一次，然后才被这一轮的刷新覆盖 —— 多注入的那一次是错的。
   *    现在读取时按 `moodMaxAgeMs` 判过期；拉取失败也要显式清空，
   *    不能因为"这轮没拉到"就把上一次的文本继续当成现在的心情。
   */
  function setMoodCache(text) {
    moodStore.set(text, Date.now())
  }

  /** 缓存是否还在有效期内。0 表示从未拉到过。 */
  function moodCacheFresh() {
    return moodStore.fresh(Date.now(), cfg.moodMaxAgeMs)
  }

  /** 拉一次情绪状态，拼成一行字。**同步返回缓存**，网络在后台刷新（同 inject 段那条思路）。 */
  async function fetchMoodText() {
    try {
      const mb = await memoryBase()
      if (!mb) return ''
      const r = await fetch(`${mb}/emotion2/state?view=items&maxItems=2`, {
        headers: { 'x-mem3-agent': cfg.agentId },
        signal: AbortSignal.timeout(4000),
      })
      if (!r.ok) return ''
      const j = await r.json()
      if (!j || j.ok !== true) return ''
      return renderMoodInjection(j)
    } catch {
      return ''
    }
  }

  /**
   * 后台刷新一次情绪缓存。
   *
   * ⚠️ 拉失败时**必须清掉旧文本**（传空串进 setMoodCache）。
   *    `fetchMoodText` 拿不到就返回 ''，如果调用方写成 `if (t) set(t)`，
   *    后端一挂就永远显示最后那次成功的心情 —— 那比不显示更误导。
   */
  function refreshMoodCache() {
    fetchMoodText()
      .then((t) => { setMoodCache(t) })
      .catch(() => { setMoodCache('') })
  }

  /**
   * 注册情绪注入段（`console-mood`）。
   *
   * ⚠️ order 用 305（在注入段 -100、提醒段 303 之后）：
   *    情绪属于"运行时事实"，跟提醒同类，不该排在永久层前面。
   */
  const registerMood = () => {
    if (cfg.injectMood === false) return null
    if (typeof ctx.on !== 'function') return null
    const sp = ctx.get('systemPrompt')
    if (!sp || typeof sp.context !== 'function') return null

    // 预热：开机先拉一次，别让第一轮是空的
    refreshMoodCache()

    // ⚠️ 每轮工具结束顺手刷一次（不 await，不挡工具）——
    //    情绪是"这一轮发生的事"，等它到下一轮才更新就滞后了。
    //    但 `text()` 本身**只读缓存**、绝不发请求：宿主组装提示词时是同步调用，等不了网络。
    const offResult = () => {}

    // 子代理不是「主人」：不给它注入主人的情绪（`console-mood`）。
    const skipSubagent = makeSubagentPromptFilter(cfg)
    const offCtx = sp.context({
      name: 'console-mood',
      order: Number(cfg.moodOrder) || 305,
      text: (context) => {
        if (cfg.injectMood === false) return ''
        if (skipSubagent(context)) return ''
        // 过期就不给旧心境（见 setMoodCache 注释：闲置后首轮不许注入上一回的）
        if (!moodCacheFresh()) {
          refreshMoodCache()
          return ''
        }
        return moodStore.text || ''
      },
      interpolate: false,
    })

    const offs = []
    if (typeof offResult === 'function') offs.push(offResult)
    if (typeof offCtx === 'function') offs.push(offCtx)
    return () => {
      for (const off of offs) { try { off() } catch { /* 已释放 */ } }
    }
  }

  // ─────────────── 情绪轮次上报 ───────────────

  /**
   * 把「刚才这一轮干了什么」报给记忆库后端，让它算情绪。
   *
   * ⚠️ 为什么需要它：4.0 把情绪做成**按 agent 隔离**（每人一个 `emotion/<id>.db`），
   *    但插件侧一直没接上报口 ⇒ 真 agent 的情绪永远是空的。这不报错，只是看着像
   *    「这个 agent 心情没变化」。
   *
   * ⚠️⚠️ 轮次边界（2026-11-19 大改，实测推翻了 3.0 那条"没有真边界"的前提）：
   *    3.0 的注释说"插件能挂的钩子里没有一轮结束事件"，于是用「静默 `emotionIdleMs`
   *    算一轮」。**这个前提在 4.0 的宿主上不成立** —— `agent/turn-stopping` 就是真边界
   *    （收尾提醒早就挂在那上面了）。
   *
   *    用去抖的代价，实测出来是**整条情绪数据都偏了一格**（不是"偶尔不准"）：
   *      第 N 轮工具停 5 秒 ⇒ 插件结算 ⇒ 但第 N 轮**还没结束**（`turn/end` 还没写进会话日志）
   *      ⇒ 后端 `latestRound()` 只认已闭合轮 ⇒ 拿到的是**第 N-1 轮**
   *      ⇒ 这条记录被记成 `t(N-1)`，用的是上一轮的步数/思考字数。
   *    证据（`session-0db34afc` 34 行逐条对）：数字**全对**但每行都比自己那一轮晚 2~21 分钟；
   *    2221 条空行（`round_id=''`）**全部**落在本会话第一轮窗口内、0 例外 —— 因为第 1 轮
   *    触发时后面没有任何已闭合轮，`latestRound()` 回 null，只能拿插件那个 0。
   *
   *    ⇒ 现在：**主边挂在 `agent/turn-stopping`**（真边界），去抖那条降级为兜底
   *      （只在钩子没触发时救一次，且它自己会问后端"我这一轮闭了没"）。
   *
   * ⚠️ 兜底为什么还留着：宿主的钩子万一没触发（版本差异／异常路径），情绪就整段不动，
   *    而且"没报"和"报了但没变化"在记录上一样。留着它，最坏是晚一轮，不是丢。
   *
   * ⚠️ 失败判定**只认 `isError`**（2026-11-02 用户定的口径）：
   *    `exitCode !== 0` 不算失败 —— grep 没命中、find 没找到、test 断言失败本来就返回 1，
   *    那是「查了，结果是没有」，不是崩溃。崩溃＝用错了工具。
   */
  /**
   * 按会话累计（⚠️ 不是全局一份 —— 2026-11-18 GPT 评审指出的真 bug）。
   *
   * 原来只有一个全局 `emoAcc`：两个会话交错调工具时，
   * A 调三次 → acc{A,3}，B 调一次 → 判 `emoAcc.sessionId !== sid` ⇒ 把 A 的计数**扔掉**
   * 换成 {B,1}，A 那三次就永远结算不了。
   * 症状很隐蔽：不报错，只是"情绪偶尔不动"。
   * ⇒ 改成 Map：每个会话各累计各的、各自一个去抖定时器。
   */
  const emoAccs = new Map()      // sessionId -> { toolCalls, toolFails, startedAt }
  const emoTimers = new Map()    // sessionId -> timeout
  const EMO_ACC_MAX = 16         // 同时累计的会话上限（超出淘汰最老的那个）

  /**
   * 最近一次「被后端拒了」/「发请求失败」的留痕。
   *
   * ⚠️ 为什么需要：情绪这条链路整条都是"失败也不影响对话"的静默设计，
   *    所以"没记上"和"记上了"在外部看起来一模一样 —— 这一轮就是靠它才定位到吞数据的
   *    （`turn_stop` 诊断有、库里没行）。挂在 `/console/status` 上，排查时一眼看见原因。
   *
   * ⚠️ 必须声明在 `flushEmotion` **之前**：`let` 有暂时性死区（TDZ），
   *    写在后面会报 `Cannot access before initialization`。
   */
  let lastEmotionSkip = null
  let lastEmotionFail = null

  /**
   * 把一个会话累计的这轮报给后端。
   *
   * ⚠️⚠️ 2026-11-19 修一个我自己引入的 bug（**吞数据**，实测撞到）：
   *    原来这个函数**一进门就把累计删掉**，然后再发请求。
   *    而后端现在会回 `skipped:'round-not-closed'`（去抖报早了，那一轮还没结束）。
   *    ⇒ 去抖那条 5 秒到了先报一次 → 被拒 → **累计已经没了**
   *    ⇒ 等真正的 turn-end 到来，`acc` 是空的 ⇒ `return` ⇒ 这一轮**永远不记**。
   *    症状：turn_stop 明明触发了（诊断日志有），情绪库里却没有那一行。
   *
   *    ⇒ 改成「**后端收了才算数**」：只有确认记上了才删累计；
   *      被拒 / 网络失败都**留着**，让 turn-end 那条用同一份累计再报一次。
   *      计时器无论如何都清掉（它是"该结算了"的提醒，不是数据）。
   *
   * @param {string} sessionId
   * @param {object} opts {source: 'turn-end'|'idle-debounce', turn?: number}
   * @returns {Promise<'recorded'|'skipped'|'failed'|'empty'>}
   */
  const flushEmotion = async (sessionId, opts = {}) => {
    const acc = emoAccs.get(sessionId)
    const t = emoTimers.get(sessionId)
    if (t) { clearTimeout(t); emoTimers.delete(sessionId) }
    if (!acc || acc.toolCalls <= 0) return 'empty'     // 一个工具都没调，不算一轮
    try {
      const mb = await memoryBase()
      if (!mb) return 'failed'
      let ws = acc.workspace || ''
      if (!ws) {
        try { ws = (await resolveWorkspace(sessionId)).cwd || '' } catch { /* 拿不到就空 */ }
      }
      const r = await fetch(`${mb}/emotion2/round`, {
        method: 'POST',
        headers: { 'content-type': 'application/json', 'x-mem3-agent': cfg.agentId },
        body: JSON.stringify({
          sessionId,
          workspaceKey: hashWorkspaceKey(ws),
          roundId: opts.turn != null ? `turn-${opts.turn}` : `idle-${acc.startedAt}`,
          steps: Math.max(1, acc.steps || acc.toolCalls),
          toolCalls: acc.toolCalls,
          toolFails: acc.toolFails,
          wallAt: Date.now(),
          durationMs: acc.startedAt ? Math.max(0, Date.now() - acc.startedAt) : undefined,
          toolEvents: Array.isArray(acc.toolEvents) ? acc.toolEvents : [],
          source: opts.source || 'idle-debounce',
          ...(opts.turn != null ? { turn: opts.turn } : {}),
        }),
        signal: AbortSignal.timeout(8000),
      })
      const j = await r.json().catch(() => null)
      // ⚠️ 判据是**后端说记上了**，不是"HTTP 没报错"：
      //    skipped 那条 HTTP 200、ok:true，但它明确说"没记"。
      if (j && j.ok === true && !j.skipped) {
        emoAccs.delete(sessionId)          // 记上了，这份累计可以扔
        refreshMoodCache()
        return 'recorded'
      }
      // 没记上（报早了 / 日志没落盘）⇒ **累计留着**，等 turn-end 用同一份再报
      lastEmotionSkip = { sessionId, source: opts.source || 'idle-debounce', skipped: j && j.skipped, reason: j && j.reason, at: Date.now() }
      return 'skipped'
    } catch (e) {
      lastEmotionFail = { sessionId, source: opts.source || 'idle-debounce', error: String((e && e.message) || e), at: Date.now() }
      return 'failed'                       // 网络失败也留着累计
    }
  }

  const registerEmotionReport = () => {
    if (cfg.emotionReport === false) return null
    if (typeof ctx.on !== 'function') return null
    const offs = []

    // ① 累计：只数，不结算（结算必须等真边界）
    const isSubagent = makeSubagentPromptFilter(cfg)
    const offResult = ctx.on('tools/result', (exec, result) => {
      try {
        if (cfg.emotionReport === false) return
        if (isSubagent({ agent: exec && exec.agent })) return
        const code = result && result.error && result.error.info && result.error.info.code
        if (code === 'ABORTED' || code === 'ABORTED_BEFORE_DISPATCH') return

        const sid = sessionIdOf(exec)
        if (!sid) return
        if (!emoAccs.has(sid)) {
          // 上限保护：淘汰最早开的那一个（不是随机 —— 最早的最不可能还在进行中）
          if (emoAccs.size >= EMO_ACC_MAX) {
            const oldest = emoAccs.keys().next().value
            emoAccs.delete(oldest)
            const t = emoTimers.get(oldest)
            if (t) { clearTimeout(t); emoTimers.delete(oldest) }
          }
          emoAccs.set(sid, { steps: 0, toolCalls: 0, toolFails: 0, startedAt: Date.now(), toolEvents: [] })
        }
        const acc = emoAccs.get(sid)
        acc.steps++
        acc.toolCalls++
        const isErr = Boolean(result && result.isError === true)
        if (isErr) acc.toolFails++
        if (!Array.isArray(acc.toolEvents)) acc.toolEvents = []
        const ws = acc.workspace || sessionCwd(sid) || ''
        if (ws && !acc.workspace) acc.workspace = ws
        if (acc.toolEvents.length < 32) {
          acc.toolEvents.push(buildToolCheckEvent({
            toolName: exec && exec.name ? String(exec.name) : '',
            toolInput: exec && exec.arguments ? exec.arguments : null,
            isError: isErr,
            errorCode: code || null,
            cwd: ws,
            workspace: ws,
          }))
        }

        // ② 兜底：静默 `emotionIdleMs` 就报一次。
        //    ⚠️ 它**不该**是主路边（去抖猜出来的边界，实测会让整条数据偏一格，见文件头那段），
        //       留着只为"钩子万一没触发"时救一次。所以它带上 `source:'idle-debounce'`，
        //       让后端知道这条需要复核。
        const prev = emoTimers.get(sid)
        if (prev) clearTimeout(prev)
        emoTimers.set(sid, setTimeout(
          () => { flushEmotion(sid, { source: 'idle-debounce' }) },
          Math.max(500, Number(cfg.emotionIdleMs) || 5000),
        ))
      } catch { /* 观察失败绝不影响工具执行 */ }
    })
    if (typeof offResult === 'function') offs.push(offResult)

    // ③ 主路：真轮次边界。宿主在 `turn/end` 已经定下来之后触发这个钩子
    //    （实测：诊断日志里的 turn_stop 与会话日志里 turn/end 的时间戳毫秒级相同）。
    //    ⇒ 这时候报，后端 `latestRound()` 一定能读到闭合的那一轮。
    //
    // ⚠️ payload 形状跟 `tools/result` 不一样（是 `{ agent, turn, signal }`），
    //    所以会话 id 要过 `sessionKeyOf`（它把四种形态全吃，见 session-utils.mjs）。
    //
    // ⚠️ 这里**同步**清定时器再报：不清的话兜底那条会在几秒后再报一次同样的累计，
    //    而后端已经见过这一轮 ⇒ 同一轮记两遍。
    const offStop = ctx.on('agent/turn-stopping', (payload) => {
      try {
        if (cfg.emotionReport === false) return
        if (isSubagent(payload)) return
        const sid = sessionKeyOf(payload)
        if (!sid) return
        const t = emoTimers.get(sid)
        if (t) { clearTimeout(t); emoTimers.delete(sid) }
        // ⭐ 带上宿主给的确切轮号：后端据此**按号查**日志里那一轮，不靠"最新轮"猜
        //    （钩子刚触发时下一轮可能已经开了，"最新轮"就不再是"刚结束那轮"）。
        const turn = Number.isFinite(payload && payload.turn) ? Number(payload.turn) : undefined
        // 不 await：这是宿主的钩子，等网络会拖慢对话。情绪晚几毫秒无所谓。
        flushEmotion(sid, { source: 'turn-end', turn })
      } catch { /* 观察失败绝不影响对话 */ }
    })
    if (typeof offStop === 'function') offs.push(offStop)

    return () => {
      for (const off of offs) { try { off() } catch { /* 已释放 */ } }
    }
  }

  const getEmotionSnapshot = () => ({
    enabled: cfg.emotionReport !== false,
    idleMs: Number(cfg.emotionIdleMs) || 5000,
    pendingSessions: emoAccs.size,
    pending: [...emoAccs.entries()].map(([k, v]) => ({ sessionId: k, toolCalls: v.toolCalls, toolFails: v.toolFails })),
    lastSkip: lastEmotionSkip,
    lastFail: lastEmotionFail,
  })

  return { registerMood, registerEmotionReport, getEmotionSnapshot }
}
