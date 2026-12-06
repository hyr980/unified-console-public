// 控制面的小状态库：JSON 文件 + 原子写。
//
// ⚠️ 为什么不直接上 SQLite：这里存的东西量级是「十几个 agent、几十个会话绑定」，
//    而且**必须在后端全挂的时候也能读**（服务状态页、绑定查询都要它）。
//    4.0 的两个后端各管自己的库，控制面不该再引入第三个数据库依赖。
// ⚠️ 为什么不裸写 JSON：断电写一半会得到半份 JSON，下次启动直接读不出来。
//    做法是写临时文件 → fsync → rename（rename 在同盘上是原子的），
//    进程任何时刻被砍掉，磁盘上要么是旧的完整版、要么是新的完整版。
//
// 并发：单进程（托管进程是单实例，靠控制端口互斥），所以只需要防"写一半"，
//    不需要文件锁。⚠️ 一旦将来有第二个进程写它，这个假设就破了，必须改锁。

import { mkdirSync, readFileSync, renameSync, writeFileSync, existsSync, openSync, fsyncSync, closeSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { CONTROL_DATA } from '../shared/env.mjs'

function ensureDir(p) {
  mkdirSync(dirname(p), { recursive: true })
}

/** 原子写：临时文件 → fsync → rename */
export function writeJsonAtomic(file, obj) {
  ensureDir(file)
  const tmp = `${file}.tmp-${process.pid}-${Date.now()}`
  const text = JSON.stringify(obj, null, 2) + '\n'
  writeFileSync(tmp, text, 'utf8')
  // fsync 这一步不能省：rename 只保证目录项原子，
  // 不保证内容已经落盘（Windows 上尤其明显），断电后可能拿到 0 字节文件。
  try {
    const fd = openSync(tmp, 'r+')
    try { fsyncSync(fd) } finally { closeSync(fd) }
  } catch { /* 拿不到 fd 就退化成普通写，至少 rename 还是原子的 */ }
  renameSync(tmp, file)
}

export function readJson(file, fallback) {
  try {
    if (!existsSync(file)) return fallback
    const t = readFileSync(file, 'utf8')
    if (!t.trim()) return fallback
    return JSON.parse(t)
  } catch {
    // 读坏了不抛：控制面起不来比丢一份状态更糟。调用方会看到空表。
    return fallback
  }
}

/**
 * ⚠️ 2026-11-18：`upsertAgent` 的"并发覆盖"我一度想加锁，**查完发现没必要，不加**。
 *
 * 理由（说清楚，别留个假保护在那儿）：
 *   `upsertAgent` 整段是**同步**的 —— `loadAgents()` 同步读盘、改对象、`saveAgents()` 同步写盘，
 *   中间**没有任何 await**。JS 单线程 ⇒ 这一段不可能被别的调用插进来。
 *   我原来在 `agents[id] = {...}` 前面加的"重入锁标记"纯属装样子：它挡不住任何真实情况，
 *   只会让人以为这里有保护。
 *
 *   跨进程才需要真锁，而托管是**单实例**（靠控制端口互斥），插件也不写这个文件
 *   ⇒ 目前没有第二个写者。
 *
 * ⭐ 真正该防的是**写进去的东西形状不对** —— 那个 `agents: []` 事故就是形状问题，
 *   不是并发问题。所以防在 `saveAgents()` 里（见下）。
 */

/** 控制面各状态文件的路径 */
export const FILES = {
  /** 已注册的 agent（身份正本） */
  agents: join(CONTROL_DATA, 'agents.json'),
  /** 会话绑定：谁把哪个会话设为办公入口／维护入口 */
  bindings: join(CONTROL_DATA, 'bindings.json'),
  /** 已登记的会话（宿主插件报上来的，绑定只能指向这里面的） */
  sessions: join(CONTROL_DATA, 'sessions.json'),
  /** 运行实例：本次托管是谁、起了什么、什么时候 */
  instance: join(CONTROL_DATA, 'instance.json'),
  /** 日志序号 */
  logSeq: join(CONTROL_DATA, 'log-seq.json'),
}

// ─────────────── 会话登记 ───────────────
// ⚠️ 为什么绑定要先登记会话（架构 §7「后端验证操作者、会话归属和绑定版本」）：
//    不登记的话，谁都能把绑定指向"任意字符串"。那个值会被用来当唤醒地址，
//    指向一个不存在的会话 = 通知永远送不到，而且**不报错**。
//    登记之后，绑定里的 sessionId 至少在这一刻是宿主真实报上来的。

export function loadSessions() {
  const s = readJson(FILES.sessions, { sessions: [] })
  return Array.isArray(s && s.sessions) ? s.sessions : []
}

export function saveSessions(list) {
  writeJsonAtomic(FILES.sessions, { savedAt: new Date().toISOString(), sessions: list })
}

/** 登记（或刷新）一个会话。同一 agent 同一 sessionId 只留一条。 */
export function registerSession({ agentId, sessionId, workspace, host }) {
  if (!agentId || !sessionId) throw new Error('agentId 与 sessionId 必填')
  const list = loadSessions()
  const now = new Date().toISOString()
  const i = list.findIndex((s) => s.agentId === agentId && s.sessionId === sessionId)
  const row = {
    agentId,
    sessionId,
    workspace: workspace || '',
    host: host || '',
    firstSeenAt: i >= 0 ? (list[i].firstSeenAt || now) : now,
    lastSeenAt: now,
  }
  if (i >= 0) list[i] = row
  else list.push(row)
  saveSessions(list)
  return row
}

export function hasSession(agentId, sessionId) {
  return loadSessions().some((s) => s.agentId === agentId && s.sessionId === sessionId)
}

// ─────────────── agent 注册表 ───────────────
// 身份正本放在控制面，不散落在办公室 members.json 和记忆库 agent.db 里。
// 4.0 架构 §3 定的：Agent 身份沿用已注册的稳定 ID（fish / codex / antigravity），
// 昵称和模型可以变，长期库归属只看 ID。

export function loadAgents() {
  const s = readJson(FILES.agents, { agents: {} })
  return (s && s.agents && typeof s.agents === 'object' && !Array.isArray(s.agents)) ? s.agents : {}
}

export function saveAgents(agents) {
  // ⚠️⚠️ 2026-11-18 加：**写之前先验形状**。
  //
  // 真事故（开发实例实战撞到）：`agents.json` 曾经是 `"agents": []` 空数组。
  //   旧版 `loadAgents()` 是 `return (s && s.agents) || {}` —— **空数组是 truthy**，
  //   于是把 `[]` 当合法映射返回；接着 `upsertAgent` 里 `agents[id] = {...}`
  //   往数组挂字符串键，`JSON.stringify` 只序列化下标 ⇒ 键**全丢**，
  //   写回去还是 `[]`。结果：注册接口回 `ok:true` 并带出记录，
  //   磁盘上却一个都没有 ⇒ `getAgent()` 永远 404「未注册的 agent」。
  //   最坑的是它**不报错**，只在下次查人时表现得像"这人没注册过"。
  //
  // ⇒ 现在两道防线：
  //   ① 读：`loadAgents()` 用 `!Array.isArray` 挡掉（已修）；
  //   ② 写：这里再挡一次 —— 传进来的不是"纯对象"就直接纠正成 `{}` 并报警，
  //      绝不把坏形状落到磁盘上（宁可丢一次写，也不能写出一份读不出人的文件）。
  let safe = agents
  if (!agents || typeof agents !== 'object' || Array.isArray(agents)) {
    // 保留已经能读出来的部分：如果它是数组/垃圾，就当没有
    safe = {}
    try {
      // eslint-disable-next-line no-console
      console.error(`[store] saveAgents 收到非法形状（${Array.isArray(agents) ? 'array' : typeof agents}），已纠正成空映射，本次写入可能丢数据`)
    } catch { /* 打不出来也不能让写盘失败 */ }
  }
  writeJsonAtomic(FILES.agents, { savedAt: new Date().toISOString(), agents: safe })
}

/** 注册／更新一个 agent。已存在则更新昵称、模型、宿主信息，ID 不变。 */
export function upsertAgent({ id, nick, model, host, hostName, hostPid, profile, wakeQueueDb }) {
  if (!id || typeof id !== 'string') throw new Error('agent id 必填')
  const agents = loadAgents()
  const prev = agents[id] || {}
  const now = new Date().toISOString()
  agents[id] = {
    ...prev,
    id,
    nick: nick !== undefined ? nick : (prev.nick || ''),
    model: model !== undefined ? model : (prev.model || ''),
    // ⭐ 宿主进程名（2026-11-17 合并）：身份字段之一，办公室那边也跟着读这一格。
    //    ⚠️ 只在报了值时才覆盖 —— 界面/脚本调用通常不带它，别把已有的清掉。
    hostName: hostName || prev.hostName || '',
    // ⭐⭐ 2026-11-19 加：**这个 agent 的"排队库"在哪**（目前只有 Codex 有这个东西）。
    //
    //    为什么办公室需要知道它：Codex 桌面端不监听端口，唤醒只能靠往它的
    //    `queue_1.sqlite` 里写一行。原来这条写库动作由中间那个 `wake-daemon.mjs` 做，
    //    而它一停整条唤醒就断（2026-11-19 实测：06:44 那两次推送全 `fetch failed`，
    //    就因为守护不在）。用户原话「不要中间有一个进程」⇒ 办公室自己写库。
    //
    //    ⚠️ 这个路径**不能写死**：Codex 换安装位置、换用户目录都会变，
    //       而唯一知道真值的只有 codex 自己的 `config.json`（`codexHome`）。
    //       ⇒ 由它报到控制面，办公室从这里读。
    //    ⚠️ 同 `hostName`：只在报了值时才覆盖，别把已有的清掉（别的 agent 压根没有这一格）。
    wakeQueueDb: typeof wakeQueueDb === 'string' && wakeQueueDb
      ? wakeQueueDb
      : (prev.wakeQueueDb || ''),
    hosts: prev.hosts || {},
    firstSeenAt: prev.firstSeenAt || now,
    lastSeenAt: now,
  }
  if (host) agents[id].hosts[host] = { firstSeenAt: agents[id].hosts[host]?.firstSeenAt || now, lastSeenAt: now, pid: hostPid || null, profile: profile || '' }
  saveAgents(agents)
  return agents[id]
}

export function getAgent(id) {
  return loadAgents()[id] || null
}

/**
 * 抹掉一个 agent 的身份卡 —— 连带它的会话登记和绑定。
 *
 * ⭐ 为什么需要它（2026-11-18 实撞）：生产上同一个我出现了两张卡
 *    （`the coding assistant` 和 `fish`，都叫 维护 Agent）—— 早期插件没配 `agentId`
 *    时按宿主 exe 名注册了一个，后来配了 `fish` 又注册一个，老的从没被换掉。
 *    而控制面**根本没有删除接口**（只有 list / whoami / register / bind），
 *    于是那种"幽灵卡"只能手工改 JSON 才有得治。
 *
 * ⚠️⚠️ 三条判据（少一条就会出事故）：
 *   ① **连带清干净**：只删身份卡、把会话和绑定留在那儿，就是"绑定指向一个不存在的 agent"
 *      —— 唤醒永远送不到，而且不报错（`setBinding` 那边专门为此加过 unknown-session）。
 *   ② **有数据的不许删**：这张卡如果还有**活着的绑定**或**属于它的会话**，说明它不是在用，
 *      删掉让真正在用的那个一并不见了。⇒ 调用方要显式 `force` 才允许连坐。
 *   ③ **删不存在的 id 不当成功**：回 `ok:false, code:'unknown-agent'`，
 *      别让"打错 target"看起来像"删成功了"（本项目反复踩过这个）。
 *
 * ⚠️ 它**不动记忆库**：`data/memory/agents/<id>.db` 是另一个服务的东西，
 *    这里删不到、也不该删。要清永久层请走 `/account` 那条路。本函数只在回执里如实报出
 *    「还有没有那个库文件」，让人自己决定。理由：永久层是"那个 agent 自己"的东西，
 *    删身份和删记忆是两件事，混在一起等于"删个重复卡顺手抹掉一个人的规矩"。
 *
 * @param {string} id 要抹掉的 agent id
 * @param {{force?:boolean}} opts force=true 才允许删掉还有会话/绑定的
 * @returns {{ok:true, removed:string, sessions:number, bindings:number} | {ok:false, code:string, error:string, sessions?:number, bindings?:number}}
 */
export function removeAgent(id, { force = false } = {}) {
  const key = String(id == null ? '' : id).trim()
  if (!key) return { ok: false, code: 'id-required', error: '要删哪个 agent？id 必填' }

  const agents = loadAgents()
  if (!agents[key]) return { ok: false, code: 'unknown-agent', error: `没有这个 agent：${key}` }

  const sessions = loadSessions()
  const bindings = loadBindings()
  const mySessions = sessions.filter((s) => String(s.agentId) === key)
  const myBindings = bindings.filter((b) => String(b.agentId) === key)

  // ⚠️ 判据②：还有活东西时默认拒，说清楚还剩什么，让人自己决定要不要 force
  if (!force && (mySessions.length || myBindings.length)) {
    return {
      ok: false, code: 'has-live-state',
      error: `这个 agent 名下还有 ${mySessions.length} 条会话登记、${myBindings.length} 条绑定 —— 要连坐删除请带 force:true`,
      sessions: mySessions.length, bindings: myBindings.length,
    }
  }

  // 三份状态各自原子写。⚠️ 顺序：先删"引用方"（会话、绑定）再删"被引用方"（身份），
  //    中途失败也不会留下"绑定指向已消失的 agent"那种半死状态。
  if (mySessions.length) saveSessions(sessions.filter((s) => String(s.agentId) !== key))
  if (myBindings.length) saveBindings(bindings.filter((b) => String(b.agentId) !== key))
  const next = { ...agents }
  delete next[key]
  saveAgents(next)

  return { ok: true, removed: key, sessions: mySessions.length, bindings: myBindings.length }
}

// ─────────────── 会话绑定 ───────────────
// 一个 agent 可以有多条绑定，按用途分开：'office'（办公消息入口）／'maintenance'（维护 Agent 的维护工作区）。
// 版本号用于并发改绑：提交时带读到的 version，落盘时比较，过期返回冲突（§7 会话绑定）。

export function loadBindings() {
  const s = readJson(FILES.bindings, { bindings: [] })
  return Array.isArray(s && s.bindings) ? s.bindings : []
}

export function saveBindings(list) {
  writeJsonAtomic(FILES.bindings, { savedAt: new Date().toISOString(), bindings: list })
}

export function findBinding(agentId, purpose) {
  return loadBindings().find((b) => b.agentId === agentId && b.purpose === purpose) || null
}

/**
 * 绑定／改绑。带预期版本时做乐观锁。
 * @returns {{ok:true, binding}} | {{ok:false, code:'version-conflict', current}}
 */
export function setBinding({ agentId, purpose, sessionId, host, workspace, expectedVersion }) {
  const list = loadBindings()
  const i = list.findIndex((b) => b.agentId === agentId && b.purpose === purpose)
  const cur = i >= 0 ? list[i] : null

  if (cur && expectedVersion !== undefined && expectedVersion !== null && expectedVersion !== cur.version) {
    return { ok: false, code: 'version-conflict', current: cur }
  }

  // ⚠️⚠️ host / workspace **不传就保留原值**，不能一律覆盖成空串（2026-11-22 修）。
  //    修之前的写法是 `host: host || ''`、`workspace: workspace || ''`，
  //    结果是"改一个字段顺手清掉另一个"：
  //      · `console_bind_session` 的 schema 里没有 host ⇒ 一绑就把 host 清空 ⇒ 办公室推不出唤醒；
  //      · 插件那条 `console_bind_current` 不传 workspace ⇒ 一绑就把工作区清空。
  //    两个入口互相踩，谁都写不全。判据改成：
  //      · undefined（没传这格）⇒ 沿用 cur 的值；新建时退化成 ''
  //      · null（显式要清）⇒ 清成 ''
  //      · 其它 ⇒ 按传入值（空串也算显式传了，照常清）
  const keep = (v, old) => (v === undefined ? (old === undefined || old === null ? '' : old) : (v === null ? '' : String(v)))
  const now = new Date().toISOString()
  const next = {
    agentId,
    purpose,
    sessionId,
    host: keep(host, cur ? cur.host : undefined),
    workspace: keep(workspace, cur ? cur.workspace : undefined),
    version: cur ? cur.version + 1 : 1,
    firstBoundAt: cur ? (cur.firstBoundAt || now) : now,
    boundAt: now,
  }
  // ⚠️ 回给调用方的必须是**真正落盘的那一条**（含 firstBoundAt），
  //    不能回中间态 —— 前端拿它当"当前状态"显示，缺字段就只能自己补，
  //    补出来的和库里不一致，下次改绑一比对就打架。
  if (i >= 0) list[i] = { ...list[i], ...next }
  else list.push({ ...next })
  saveBindings(list)
  return { ok: true, binding: next }
}

export function clearBinding({ agentId, purpose, expectedVersion }) {
  const list = loadBindings()
  const i = list.findIndex((b) => b.agentId === agentId && b.purpose === purpose)
  if (i < 0) return { ok: true, cleared: false }
  const cur = list[i]
  if (expectedVersion !== undefined && expectedVersion !== null && expectedVersion !== cur.version) {
    return { ok: false, code: 'version-conflict', current: cur }
  }
  list.splice(i, 1)
  saveBindings(list)
  return { ok: true, cleared: true }
}
