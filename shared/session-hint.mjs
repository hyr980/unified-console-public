/**
 * 三端共用的会话提示文案。
 *
 * 背景：MCP 进程是每个 agent 常驻一个，拿不到「当前是哪场会话」；插件又改不了
 * 模型已生成的工具参数。所以唯一能走通的路径是把当前 sessionId 注入进模型上下文，
 * 由模型在调用记忆工具时把这个值填进可选的 `session` 参数。
 *
 * ⚠️ 这段文案只在「有真实 sessionId」时才追加；文案必须稳定（同一会话内不变化），
 *    否则会破坏 DSH 注入段的前缀缓存。
 */
export function renderSessionHint(sessionId) {
  const sid = typeof sessionId === 'string' ? sessionId.trim() : ''
  if (!sid) return ''
  return `[Unified Console] 当前会话 ID=${sid}；调 memory_search / memory_get 时把 session 填成这个 ID，调 office_call(send|reply) 时把 sessionId 填成这个 ID。`
}

/** 把会话提示追加到一段注入文本末尾（幂等；没有 sessionId 或文本为空时原样返回）。 */
export function withSessionHint(sessionId, text) {
  const s = typeof text === 'string' ? text : ''
  const hint = renderSessionHint(sessionId)
  if (!hint || !s) return s
  if (s.includes(hint)) return s
  return `${s}\n\n${hint}`
}
