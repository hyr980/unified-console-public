// 可见性：双轨 × 双层的过滤规则
//
// ⭐ 照搬 dsh-memento 的语义（`lib/snapshot.mjs` 的 visibleEntries 读过后确认；
//    PerryLink/dsh-memento，Apache-2.0，仅采纳判定规则，代码为独立实现）：
//    一条记忆对某个会话可见，必须同时满足两个条件：
//      ① agentKey 是 ''（共享层）或等于本会话的 agentKey
//      ② scope 是 user-global（全局）或 scope=workspace 且 workspaceKey 等于本会话的
//
// ⚠️ 为什么要 agentKey：不同 agentPreset（codemode / standard / ptc…）看到的东西
//    可以不一样。共享层（''）所有人都看得见，这是默认；只有明确绑了某个 preset
//    的条目才隔离 —— **空＝共享**，这个语义别搞反（2.0 那次就是被默认值坑了）。

/** 工作区键规范化：Windows 下大小写不敏感（盘符/路径大小写差异不产生两个隔离层） */
export function workspaceKey(cwd) {
  if (!cwd) return ''
  return String(cwd).replace(/\\/g, '/').replace(/\/+$/, '').toLowerCase()
}

/** agent 键规范化 */
export function agentKeyOf(preset) {
  return preset ? String(preset).trim().toLowerCase() : ''
}

/**
 * 判断单条是否对某会话可见。
 * @param entry {track, scope, workspaceKey, agentKey}
 * @param ctx {workspaceKey, agentKey}
 */
export function isVisible(entry, ctx = {}) {
  const aKey = entry.agentKey || ''
  const ctxKey = ctx.agentKey || ''
  // ① 共享层全见，或者本会话的 agent 才见
  if (!(aKey === '' || aKey === ctxKey)) return false
  // ② user-global 全见；workspace 只对本工作区可见
  if (entry.scope === 'user-global') return true
  if (entry.scope === 'workspace') {
    return workspaceKey(entry.workspaceKey) === workspaceKey(ctx.workspaceKey)
  }
  return false
}

/** 过滤可见条目 */
export function visibleEntries(entries, ctx = {}) {
  return (entries || []).filter(e => isVisible(e, ctx))
}

/**
 * SQL 版：生成 WHERE 片段与参数。
 * 给检索/快照直接用，避免把所有条目拉进内存再过滤。
 * @returns {sql, params}
 */
export function visibilitySql(ctx = {}, tableAlias = '') {
  const p = tableAlias ? `${tableAlias}.` : ''
  const params = []
  const parts = []

  // ① agentKey：'' 或等于本会话
  const ctxA = ctx.agentKey || ''
  if (ctxA) {
    parts.push(`(${p}agent_key = '' OR ${p}agent_key = ?)`)
    params.push(ctxA)
  } else {
    // 会话没给 agentKey ⇒ 只看得见共享层（不能因此看见别人的私有条目）
    parts.push(`${p}agent_key = ''`)
  }

  // ② scope：user-global 全见；workspace 只认本工作区
  const ws = workspaceKey(ctx.workspaceKey)
  if (ws) {
    parts.push(`(${p}scope = 'user-global' OR (${p}scope = 'workspace' AND LOWER(REPLACE(${p}workspace_key,'\\','/')) = ?))`)
    params.push(ws)
  } else {
    // 没给工作区 ⇒ 只能看全局层
    parts.push(`${p}scope = 'user-global'`)
  }

  return { sql: parts.length ? parts.join(' AND ') : '1=1', params }
}

/** 分组：按 (track, scope) 归堆，组内按 verified_at（没有就 indexed_at）升序 */
export function groupByTrackScope(entries) {
  const groups = new Map()
  for (const e of entries) {
    const key = `${e.track || 'agent'}/${e.scope || 'user-global'}`
    if (!groups.has(key)) groups.set(key, [])
    groups.get(key).push(e)
  }
  for (const list of groups.values()) {
    list.sort((a, b) => (a.verifiedAt || a.indexedAt || 0) - (b.verifiedAt || b.indexedAt || 0))
  }
  return groups
}
