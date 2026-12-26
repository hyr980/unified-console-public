/**
 * 宿主侧注册的统一控制台工具（`console_status` / `console_ensure` / `console_bind_current`）。
 *
 * 从 `host/plugin/lib/index.js` 拆出，保持工具定义、无损 JSON 约束与行为完全一致。
 */

export function createToolsRegistrar({
  ctx,
  cfg,
  st,
  base,
  call,
  ensureRunning,
  reportSession,
  snapshot,
  sessionIdOf,
  warn,
}) {
  /** 手工造工具定义（零宿主 import）：形状照 ToolsService.register 的校验要求。 */
  return function registerTools() {
    const regs = []
    const add = (def) => {
      try { regs.push(ctx.tools.register(def)) } catch (e) { warn('注册工具失败：', e.message) }
    }

    add({
      name: 'console_status',
      description: '查整套服务状态：托管实例、办公室与记忆库两路是否就绪、我自己的会话与绑定。',
      parameters: { type: 'object', properties: {} },
      output: {
        schema: { type: 'object', additionalProperties: true },
        render(_a, v) { return [{ type: 'text', text: JSON.stringify(v, null, 2) }] },
      },
      async execute(_args, exec) {
        // 顺带把会话补报一次：工具调用时才拿得到会话 id
        const sid = sessionIdOf(exec)
        if (sid) await reportSession(sid, 'console_status')
        try {
          const r = await call('/status')
          return { ok: r.ok, plugin: snapshot(), console: r.data }
        } catch (e) {
          return { ok: false, error: `连不上控制面 ${base}：${String((e && e.message) || e)}` }
        }
      },
    })

    add({
      name: 'console_ensure',
      description: '确保整套服务在跑（幂等）。已在跑就直接回状态，不会重复拉起。',
      parameters: { type: 'object', properties: {} },
      output: {
        schema: { type: 'object', additionalProperties: true },
        render(_a, v) { return [{ type: 'text', text: JSON.stringify(v, null, 2) }] },
      },
      async execute() {
        await ensureRunning('manual')
        // ⚠️ **不许出现 undefined 值**（2026-11-22 修）。
        //    宿主对工具返回值做「无损 JSON」校验：`undefined` 不是合法 JSON 值，
        //    哪怕 `JSON.stringify` 会把它丢掉，校验也在序列化之前就判死 ⇒
        //    整个工具报 `value is not lossless JSON`，用户只看得到一句没头没脑的错。
        //    原来这行是 `error: st.ensureError || undefined`，正常情况下永远触发。
        const out = { ok: st.ensureOk === true, instanceId: st.instanceId || '', services: st.services || {} }
        if (st.ensureError) out.error = String(st.ensureError)
        return out
      },
    })

    add({
      name: 'console_bind_current',
      description: '把「我现在这个会话」绑成办公消息入口（或维护入口）。这是三条入口里的“宿主插件”那一条，写的是同一份后端记录。⚠️ workspace 不传就沿用原值（2026-11-22 前是不传 ⇒ 后端覆盖成空串，会一绑定就把工作区清掉）。',
      parameters: {
        type: 'object',
        properties: {
          // ⚠️ 2026-12-13：加 garden（花园专用工作区用 purpose="garden" 绑）。
          //    后端 `set_binding` 本来就收任意 purpose，挡路的只有这个 enum。
          //    ⚠️ 这行曾被并行写同一文件的子代理覆盖过一次（猫猫审查抓到"回报说改了、源码没改"），
          //       改完必须回读确认，别只看改成功。
          purpose: { type: 'string', enum: ['office', 'maintenance', 'garden', 'media'], description: '默认 office；media=媒体值班唤醒用途绑定' },
          workspace: { type: 'string', description: '可选：这个会话所在的工作区绝对路径。不传＝沿用原值，传空串＝清空' },
        },
      },
      output: {
        schema: { type: 'object', additionalProperties: true },
        render(_a, v) { return [{ type: 'text', text: JSON.stringify(v, null, 2) }] },
      },
      async execute(args, exec) {
        const sid = sessionIdOf(exec)
        if (!sid) return { ok: false, error: '拿不到当前会话 id，绑不了' }
        await reportSession(sid, 'bind')
        const purpose = String((args && args.purpose) || 'office')
        try {
          // ⚠️ **必须带 expectedVersion**（2026-11-17 gpt 验收的交付检查）：
          //    后端只在"收到了版本"时才比（`shared/store.mjs` 的 `setBinding`），
          //    不带就等于关掉乐观锁 —— 两个入口（插件／MCP／界面）并发改绑时，
          //    后写的静默覆盖先写的，谁都不会收到冲突。
          //    做法：先读当前那条的版本，再带着它提交；读不到就不带（第一次绑定本来没版本）。
          let expectedVersion
          try {
            const cur = await call('/bindings', { timeoutMs: 4000 })
            const list = (cur.data && cur.data.bindings) || []
            const b = list.find((x) => x && x.agentId === cfg.agentId && x.purpose === purpose)
            if (b && typeof b.version === 'number') expectedVersion = b.version
          } catch { /* 读不到就让后端按"新建/无锁"处理，至少不会更糟 */ }
          // ⚠️ workspace 不能无条件塞：以前这里压根不带，后端（老版 `setBinding`）
          //    会把没传的字段覆盖成 ''，于是「用插件绑一次」＝「把 MCP 那边填好的工作区清掉」。
          //    现在后端改成"不传就沿用"，这里再把 args.workspace 透传上去，
          //    两端都说了算不了数的地方就只剩一处：谁真的传了值。
          const body = { agentId: cfg.agentId, purpose, sessionId: sid, host: st.hostPort, hostName: cfg.hostName }
          if (args && args.workspace !== undefined) body.workspace = args.workspace
          if (expectedVersion !== undefined) body.expectedVersion = expectedVersion
          const r = await call('/bindings', { method: 'POST', body })
          if (r.status === 409) {
            // 冲突要**说清楚现在是谁**，否则用户只看到"失败"，不知道下一步怎么办
            const cur = (r.data && r.data.current) || null
            return {
              ok: false,
              conflict: true,
              error: `绑定已被改过（版本冲突）：现在是 ${cur ? cur.sessionId : '未知'}（v${cur ? cur.version : '?'}）。重新执行一次即可覆盖。`,
              current: cur,
            }
          }
          // ⚠️ 不许出现 undefined 值（2026-11-22）：宿主做「无损 JSON」校验，
          //    `undefined` 不是合法 JSON 值 ⇒ 整个工具报 value is not lossless JSON。
          //    原来这里是 `error: r.ok ? undefined : ...`，成功路径必踩。
          const out = { ok: r.ok && r.data && r.data.ok !== false, binding: (r.data && r.data.binding) || null }
          if (!r.ok) out.error = JSON.stringify(r.data).slice(0, 200)
          return out
        } catch (e) {
          return { ok: false, error: `连不上控制面：${String((e && e.message) || e)}` }
        }
      },
    })

    // ⚠️⚠️ `console_switch_session` 工具**已删除**（2026-11-22 用户定：统一走 MCP）。
    //
    //    原因：前端 Agent（antigravity）那边**插件装不了工具** —— 她机器上 11 个 plugin.json
    //    没有一个能往宿主注册 Agent 可调用的工具。三家要共用同一条路，就只能落在
    //    **统一 MCP** 上（那边已有 `console_switch_session` 工具，由它敲进来）。
    //
    //    这个动作本身留在插件里（宿主才有 `sessionController.create`），入口改成
    //    HTTP 端点 `/console/switch-session`（见 `index.js` 的 `case` 那块）。
    //
    //    ⚠️ 删的是"注册工具"这一层，**不是**能力：`switchSession()` 函数原封不动，
    //       端点那一侧照样调它，包括"只有真写过交接才计连续次数"那段善后。
    //    ⚠️ 别把这段当成"功能被砍了"再给加回来 —— 两份实现必然漂，而这里已经漂过一次
    //       （同一段清理逻辑抄两遍，改一边忘一边）。

    return regs
  }
}
