/**
 * 自动收尾提醒运行时与 5 分钟空闲自动收尾扫描。
 *
 * 从 `host/plugin/lib/index.js` 拆出，纯函数判据仍在 `./reminder.js`。
 */

import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import crypto from 'node:crypto'
import {
  REMINDER_DEFAULTS, DEFAULT_IDLE_WRAPUP_EXCLUDES, classifyMemoryTool,
  newRoundState, sessionKeyOf, settleRound, reminderTextFor,
  isIdleWrapupExcluded, idleWrapupPromptTextFor,
} from './reminder.js'

export function createReminderRuntime({
  ctx,
  cfg,
  st,
  isRealHost,
  resolveWorkspace,
  sessionCwd,
  sessionIdOf,
}) {
  /**
   * 「这一轮干完活了，有没有值得记进竞争层的」。
   *
   * ⚠️ 为什么 4.0 一开始漏了它：3.0 的 `reminder.js` 当初是给**命令行 agent** 写的，
   *    4.0 换到统一 MCP 之后，判据（认 `mem3 remember` 命令行）整段失效，
   *    于是这条链路在移植时被整个跳过 —— 表现是「竞争档里永远是旧东西上上下下」，
   *    而且**没有任何报错**：不提醒本来就是合法状态，没人看得出少了什么。
   *
   * ⚠️ 轮次边界用 `agent/turn-stopping`，不是情绪那套「静默 5 秒」：
   *    前者是宿主声明的**真边界**（`docs/subsystems/core.zh.md`：轮次即将关闭、
   *    先于最后一次 steering 排空、serial 模式会被 await），后者只是近似。
   *    用真边界才不会把两轮算成一轮；用户中途插话也不会被误判成"这一轮完了"。
   *
   * ⚠️ 状态按**会话**分桶（与情绪同一教训）：全局一份时，A 干 2 轮 + B 干 1 轮
   *    会凑成 3 轮一起触发，而且 A 触发的提醒会出现在 B 的上下文里。
   */
  const REM_STATE_CAP = 64
  const remStates = new Map()   // key -> { round, gate, pending, touchedAt }

  /** 诊断日志：提醒是后台静默行为，界面上看不见，出问题只有这条能查 */
  const remindDiagFile = cfg.reminderDiagFile === '' ? ''   // 显式关掉
    : (cfg.reminderDiagFile || ((isRealHost && process.env.DSH_HOME)
      ? path.join(process.env.DSH_HOME, 'console-host', 'reminder-diag.jsonl') : ''))
  const remindDiag = (tag, obj) => {
    if (!remindDiagFile) return
    try {
      // 滚动：超 512KB 改名 .old 重开，不让它无限涨
      try {
        if (fs.statSync(remindDiagFile).size > 512 * 1024) {
          try { fs.renameSync(remindDiagFile, remindDiagFile + '.old') } catch { /* 被占用就算了 */ }
        }
      } catch { /* 文件还不存在，正常 */ }
      fs.mkdirSync(path.dirname(remindDiagFile), { recursive: true })
      fs.appendFileSync(remindDiagFile, JSON.stringify({ t: Date.now(), tag, ...obj }) + '\n', 'utf8')
    } catch { /* 诊断写不进去绝不影响主流程 */ }
  }

  /** 会话键：身份串的 sha1 前 16 位（定长、不进日志带路径、不用关心它什么结构） */
  const remKeyOf = (agentLike) => {
    const id = sessionKeyOf(agentLike)
    if (!id) return null
    try {
      return crypto.createHash('sha1').update(String(id)).digest('hex').slice(0, 16)
    } catch { return null }
  }

  const remBucket = (key) => {
    let b = remStates.get(key)
    if (!b) {
      b = {
        round: null,
        gate: { workedSinceRemind: 0, lastRemindAt: 0 },
        pending: null,
        touchedAt: Date.now(),
        idle: {
          sessionId: '',
          workspace: '',
          lastActiveAt: 0,
          dirty: false,
          triggered: false,
          inIdleTurn: false,
        },
      }
      remStates.set(key, b)
      if (remStates.size > REM_STATE_CAP) {
        let oldestKey = null
        let oldestAt = Infinity
        for (const [k, v] of remStates) if (v.touchedAt < oldestAt) { oldestAt = v.touchedAt; oldestKey = k }
        if (oldestKey) remStates.delete(oldestKey)
      }
    }
    b.touchedAt = Date.now()
    return b
  }

  const reminderPolicy = () => ({
    enabled: cfg.reminderEnabled !== false,
    every: cfg.reminderEvery ?? REMINDER_DEFAULTS.every,
    cooldownMin: cfg.reminderCooldownMin ?? REMINDER_DEFAULTS.cooldownMin,
    minTools: cfg.reminderMinTools ?? REMINDER_DEFAULTS.minTools,
    forceOnHandover: cfg.reminderOnHandover !== false,
  })

  /** `tools/result`：只累计，不结算（结算必须等真边界） */
  const onReminderToolResult = (exec) => {
    try {
      if (cfg.reminderEnabled === false) return
      const key = remKeyOf(exec)
      if (!key) return
      const b = remBucket(key)
      if (!b.round) b.round = newRoundState(key, null)
      b.round.toolCalls++
      if (b.idle && !b.idle.inIdleTurn) {
        const sid = sessionIdOf(exec)
        if (sid) b.idle.sessionId = sid
        b.idle.lastActiveAt = Date.now()
      }
      const r = classifyMemoryTool(exec && exec.name, exec && exec.arguments)
      // ⚠️ 写交接**不算**「已记过」：否则「写了交接 ⇒ 该补一句结论」永远进不去，
      //    会被"已记过"先挡掉（3.0 测试③抓到的逻辑矛盾，原样照抄结论）。
      if (r.wrote && !r.handover) b.round.wroteMemory = true
      if (r.handover) b.round.wroteHandover = true
    } catch { /* 提醒算错绝不影响工具执行 */ }
  }

  /** `agent/turn-stopping`：这一轮结束，结算一次 */
  const onReminderTurnStop = (payload) => {
    try {
      if (cfg.reminderEnabled === false) return
      const key = remKeyOf(payload)
      if (!key) {
        remindDiag('no_key', { idOf: sessionKeyOf(payload) })
        return
      }
      const b = remBucket(key)
      // ⚠️ 先清掉上一轮挂的提醒：它已经在这一轮的上下文里露过脸了。
      //    清在这里而不是注入时清 —— 注入一轮可能被调用好几次，
      //    在那里清会导致同一轮第二次组装就看不见了（3.0 原注）。
      b.pending = null
      const sid = sessionIdOf(payload)
      const now = Date.now()
      if (sid && b.idle) b.idle.sessionId = sid

      // 如果这一轮正是空闲自动收尾唤醒本身，收尾后直接锁定，绝不再重新武装（防死循环）。
      if (b.idle && b.idle.inIdleTurn) {
        b.idle.inIdleTurn = false
        b.idle.dirty = false
        b.idle.triggered = true
        b.round = null
        remindDiag('idle_wrapup_done', { key, sessionId: b.idle.sessionId || sid || null })
        return
      }

      if (!b.round) {
        // 纯文字对话轮（无工具调用）也算用户来过说话：记录活跃时间并武装 5 分钟空闲检查
        if (b.idle && (b.idle.sessionId || sid)) {
          b.idle.lastActiveAt = now
          b.idle.dirty = true
          b.idle.triggered = false
          const targetSid = b.idle.sessionId || sid
          if (targetSid && !b.idle.workspace) {
            resolveWorkspace(targetSid).then(({ cwd }) => { if (cwd) b.idle.workspace = cwd }).catch(() => {})
          }
        }
        return
      }
      const turn = payload && payload.turn
      b.round.turn = Number.isFinite(turn) ? turn : b.round.turn

      const r = settleRound(b.round, b.gate, reminderPolicy(), now)
      b.gate = r.nextGate
      if (r.remind) {
        b.pending = r.code
        b.round.reminded = true
      }

      // 更新 5 分钟空闲自动收尾状态：
      // 已写竞争档、已写交接、或已触发交接后自动收尾 ⇒ 本轮已收尾，不需要 5 分钟后再唤醒；
      // 否则（普通干活/对话结束）⇒ 武装一次 5 分钟静默收尾（除非用户再回来说话，否则只触发一次）。
      if (b.idle && (b.idle.sessionId || sid)) {
        b.idle.lastActiveAt = now
        const settledAlready = Boolean(b.round.wroteMemory || b.round.wroteHandover || r.code === 'handover')
        b.idle.dirty = !settledAlready
        b.idle.triggered = settledAlready
        const targetSid = b.idle.sessionId || sid
        if (targetSid && !b.idle.workspace) {
          resolveWorkspace(targetSid).then(({ cwd }) => { if (cwd) b.idle.workspace = cwd }).catch(() => {})
        }
      }
      remindDiag('turn_stop', {
        key,
        turn: b.round && b.round.turn,
        toolCalls: b.round && b.round.toolCalls,
        wroteMemory: b.round && b.round.wroteMemory,
        wroteHandover: b.round && b.round.wroteHandover,
        remind: r.remind,
        code: r.code || null,
        reason: r.reason,
      })
      b.round = null   // 一轮只结算一次
    } catch { /* 结算失败绝不影响对话 */ }
  }

  /**
   * 运行时上下文：只有**当前正在组装的这个会话**真该提醒时才返回文本。
   *
   * ⚠️ 走 `systemPrompt.context`（每轮现算、追加在历史尾部）而不是 `section`：
   *    section 在提示词**头部**，内容一变就把前缀缓存从那儿往后全废（3.0 当天血案）。
   *    提醒本来就是"这一轮才出现"的东西，属于 context 的语义。
   */
  const reminderContextText = (context) => {
    try {
      if (cfg.reminderEnabled === false) return ''
      const key = remKeyOf(context)
      if (!key) return ''
      const b = remStates.get(key)
      if (!b) return ''
      // ⭐ 2026-12-13（花园接入）：花园工作区要换成花园口径的文案（催"花园专用收尾工具"，
      //    而不是 `pool_write` 那套办公室口径 —— 否则花园会话会把结论记进办公室竞争档）。
      //
      // ⚠️ 这里**只能同步取工作区**（本函数是 `systemPrompt.context` 的 text 回调，必须同步返回
      //    字符串，不能 await），所以挑的来源是这两个，顺序也就固定了：
      //      ① `b.idle.workspace` —— 空闲收尾那条线已经算好并存下来的工作区，最贴近、零成本；
      //      ② `sessionCwd(b.idle.sessionId)` —— 同步读会话记录的 cwd（不查网络），
      //         给"空闲状态还没武装过、但会话记录里已经有 cwd"的情况兜底。
      //    ⚠️ 故意**不**调 `resolveWorkspace()`：它内部可能发一次 `/bindings`（4s 超时），
      //       而这里每轮组装提示词都会被调用 —— 同步回调里挂网络请求等于把对话卡住。
      //    两路都拿不到（ws 为空）⇒ `reminderTextFor` 走 office 原文案，与改动前完全一致。
      const ws = (b.idle && b.idle.workspace) || sessionCwd(b.idle && b.idle.sessionId) || ''
      return reminderTextFor(ws, b.pending)
    } catch { return '' }
  }

  /** 判断某 DSH 会话是否已被删除或归档（先查宿主内存集合，再检查原生目录） */
  const isSessionArchivedOrMissing = (sid) => {
    if (!sid || !/^session-[0-9a-zA-Z_-]{8,}$/.test(sid)) return true
    try {
      const archived = globalThis.archivedSessionIds
      if (archived) {
        if (typeof archived.has === 'function' && archived.has(sid)) return true
        if (Array.isArray(archived) && archived.includes(sid)) return true
      }
      const dshRoot = path.join(os.homedir(), '.dsh')
      const sessionsRoot = process.env.DSH_SESSIONS_DIR || path.join(dshRoot, 'sessions')
      // 检查是否已被归档到 dsh-session-archive
      const archiveDir = path.join(dshRoot, 'dsh-session-archive')
      if (fs.existsSync(archiveDir)) {
        for (const ent of fs.readdirSync(archiveDir)) {
          if (ent.includes(sid)) return true
        }
      }
      // 检查会话目录是否仍存在于 sessions/ 下
      if (fs.existsSync(sessionsRoot)) {
        for (const ent of fs.readdirSync(sessionsRoot, { withFileTypes: true })) {
          if (!ent.isDirectory()) continue
          if (fs.existsSync(path.join(sessionsRoot, ent.name, sid))) return false
        }
        return true
      }
    } catch { /* 读取失败时保守返回 false，不误杀 */ }
    return false
  }

  /** 扫描并触发一次 5 分钟空闲自动收尾（单次触发，除非用户再回去说话） */
  const scanIdleWrapups = async () => {
    if (cfg.idleWrapupEnabled === false || st.stopped) return
    const idleMs = Math.max(60_000, Number(cfg.idleWrapupMs) || (5 * 60 * 1000))
    const excludes = Array.isArray(cfg.idleWrapupExcludeWorkspaces)
      ? cfg.idleWrapupExcludeWorkspaces
      : DEFAULT_IDLE_WRAPUP_EXCLUDES
    const sc = ctx.get('sessionController')
    if (!sc || typeof sc.prompt !== 'function') return
    const now = Date.now()
    for (const [key, b] of remStates.entries()) {
      const idle = b && b.idle
      if (!idle || !idle.dirty || idle.triggered || idle.inIdleTurn) continue
      if (!idle.sessionId || !idle.lastActiveAt) continue
      if (now - idle.lastActiveAt < idleMs) continue

      let ws = idle.workspace
      if (!ws) {
        try {
          const r = await resolveWorkspace(idle.sessionId)
          if (r && r.cwd) { ws = r.cwd; idle.workspace = ws }
        } catch { /* 查不到工作区时继续检查 */ }
      }
      // 跳过上学工作区（schoolforbots）、维护区及用户配置的排除目录
      if (isIdleWrapupExcluded(ws, excludes)) {
        idle.dirty = false
        idle.triggered = true
        remindDiag('idle_wrapup_excluded', { key, sessionId: idle.sessionId, workspace: ws })
        continue
      }
      // 跳过已归档或已删除会话
      if (isSessionArchivedOrMissing(idle.sessionId)) {
        idle.dirty = false
        idle.triggered = true
        remindDiag('idle_wrapup_archived', { key, sessionId: idle.sessionId })
        continue
      }

      // 先锁定状态防止重入或重复触发；之后除非用户再回去说话，否则永不重发
      idle.triggered = true
      idle.dirty = false
      idle.inIdleTurn = true
      try {
        await sc.prompt({
          requestId: `console-idle-wrapup-${idle.sessionId}-${idle.lastActiveAt}`,
          sessionId: idle.sessionId,
          mode: 'queue',
          // ⭐ 2026-12-13（花园接入）：这里用**上面已经算好的 `ws`**（就是刚拿来判
          //    `isIdleWrapupExcluded` 的那个工作区）分流文案 —— 它已经过两路兜底
          //    （`idle.workspace` → `resolveWorkspace(...).cwd`），是本循环里唯一
          //    权威的工作区来源，不必再算一次。
          //    `ws` 为空 / 不是花园 ⇒ `idleWrapupPromptTextFor` 原样返回旧文案，
          //    与改动前的 `idleWrapupPromptText()` 逐字节一致。
          content: [{ type: 'text', text: idleWrapupPromptTextFor(ws) }],
          clientTimeZone: Intl.DateTimeFormat().resolvedOptions().timeZone,
        }, AbortSignal.timeout(15000))
        remindDiag('idle_wrapup_sent', { key, sessionId: idle.sessionId, workspace: ws || null })
      } catch (e) {
        idle.inIdleTurn = false
        remindDiag('idle_wrapup_failed', {
          key, sessionId: idle.sessionId, error: String((e && e.message) || e),
        })
      }
    }
  }

  const registerReminder = () => {
    if (cfg.reminderEnabled === false) return null
    if (typeof ctx.on !== 'function') return null
    const offs = []
    const offResult = ctx.on('tools/result', onReminderToolResult)
    if (typeof offResult === 'function') offs.push(offResult)
    const offStop = ctx.on('agent/turn-stopping', onReminderTurnStop)
    if (typeof offStop === 'function') offs.push(offStop)

    // ⚠️ 上下文段取服务同样走 `ctx.get`（点属性在服务缺失时会抛）
    const sp = ctx.get('systemPrompt')
    if (sp && typeof sp.context === 'function') {
      const offCtx = sp.context({
        name: 'console-reminder',
        order: Number(cfg.reminderOrder) || 303,
        text: reminderContextText,
        interpolate: false,
      })
      if (typeof offCtx === 'function') offs.push(offCtx)
    } else {
      // 没有这个服务 ⇒ 提醒算得出来但递不上去，要留痕（否则看起来像"永远不需要记"）
      remindDiag('no_context_service', {})
    }

    let idleTimer = null
    if (cfg.idleWrapupEnabled !== false) {
      const scanMs = Math.max(10_000, Number(cfg.idleWrapupScanMs) || 30_000)
      idleTimer = setInterval(() => {
        scanIdleWrapups().catch(() => {})
      }, scanMs)
      if (typeof idleTimer.unref === 'function') idleTimer.unref()
    }

    return () => {
      if (idleTimer) { try { clearInterval(idleTimer) } catch { /* 已清 */ } idleTimer = null }
      for (const off of offs) { try { off() } catch { /* 已释放 */ } }
    }
  }

  const getReminderSnapshot = () => ({
    enabled: cfg.reminderEnabled !== false,
    policy: reminderPolicy(),
    diagFile: remindDiagFile || null,
    /** 每个会话一个桶：累计到第几轮、挂着哪条待注入、最近什么时候动过 */
    buckets: [...remStates.entries()].map(([k, v]) => ({
      key: k,
      pending: v.pending,
      workedSinceRemind: v.gate?.workedSinceRemind ?? 0,
      lastRemindAt: v.gate?.lastRemindAt || 0,
      roundToolCalls: v.round ? v.round.toolCalls : null,
      roundWroteMemory: v.round ? v.round.wroteMemory : null,
      roundWroteHandover: v.round ? v.round.wroteHandover : null,
      touchedAt: v.touchedAt,
    })),
  })

  return { remindDiag, remKeyOf, registerReminder, getReminderSnapshot }
}
