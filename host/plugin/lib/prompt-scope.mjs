/**
 * 子代理提示词过滤。
 *
 * UC 的几处提示词注入（永久层 `console-memory`、情绪 `console-mood`、统一召回
 * `console-unified-recall`、B 站自动交接 `console-bili-auto`）都是给「主人」这个
 * 顶层会话准备的。DSH 的子代理（`subagent` / `subagent_fork` 派出的会话）应该有自己的
 * 简短身份，不带这些个人记忆和提醒。这里提供一个纯函数判定，供各注入点在
 * `text(context)` 里同步调用；拿不到上下文或不是子代理时一律返回 false（不误伤顶层会话）。
 *
 * 判据来自 DSH 会话头：`header.origin === 'subagent'`，或 `header.delegationDepth > 0`。
 * 注意 `parentSession` 单独不够：官方文档说普通 fork / rewind 历史也可能带它。
 */

/** 从 system-prompt 的 assemble context 里取会话头（兼容 agent.session / context.session）。 */
export function sessionHeaderOf(context) {
  try {
    const agent = (context && (context.agent || context.scope)) || null
    const session = (context && context.session) || (agent && agent.session) || null
    if (!session || typeof session !== 'object') return null
    if (session.header && typeof session.header === 'object') return session.header
    if (session.meta && typeof session.meta === 'object') return session.meta
    return null
  } catch {
    return null
  }
}

function isPositiveDepth(v) {
  if (typeof v === 'number') return Number.isFinite(v) && v > 0
  if (typeof v === 'string' && v.trim() !== '') {
    const n = Number(v.trim())
    return Number.isFinite(n) && n > 0
  }
  return false
}

/** 当前组装上下文是不是子代理会话。取不到信息时返回 false（保持既有行为）。 */
export function isSubagentPromptContext(context) {
  try {
    if (context && typeof context === 'object') {
      if (context.origin === 'subagent') return true
      if (isPositiveDepth(context.delegationDepth)) return true
    }
    const agent = (context && (context.agent || context.scope)) || null
    // 有的调用方直接把 agent 传进来（例如 pre-step 的 { agent }）
    if (agent && typeof agent === 'object') {
      if (agent.origin === 'subagent') return true
      if (isPositiveDepth(agent.delegationDepth)) return true
    }
    const header = sessionHeaderOf(context)
    if (!header) return false
    if (header.origin === 'subagent') return true
    if (isPositiveDepth(header.delegationDepth)) return true
    return false
  } catch {
    return false
  }
}

/**
 * 包一层配置判据：只有 cfg.subagentPromptFilter !== false 时才过滤。
 * 默认开启（未配置也算开启）。
 */
export function makeSubagentPromptFilter(cfg) {
  return (context) => {
    try {
      if (cfg && cfg.subagentPromptFilter === false) return false
      return isSubagentPromptContext(context)
    } catch {
      return false
    }
  }
}
