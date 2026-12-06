// 目录树：把记忆库当文件系统逛（2026-11-02 用户定）
//
// 为什么要有这一层：
//   现在写入的入口是 `/remember`（一句文本、全自动），但它**不告诉你往哪张表写**，
//   也**没有"我现在在哪"**。用户原话：「就好像我使用文件夹一样，在资源管理上面
//   也会有一个当前目录路径给我看一样，你读写之类的也是一样的，想看什么就进去
//   对应的地方去填表看表填表之类的」。
//
// 设计要点（都来自用户 2026-11-02 的定调）：
//   ① **无状态**：每次请求都带完整路径，后端不记"你现在在哪"。
//      用户原话：「你这次填完表下一次要填通通回到首页，就像我用资源管理器
//      我要是关掉了重新开起来就是得从头开始点」。
//      好处：多会话并发天然安全（两个会话各带各的路径，不会互相踩位置），
//            也就不需要 sessionId 去隔离"当前位置"。
//   ② **路径决定表**：路径就是"我要填哪张表"。不再靠 `--domain` 这种参数去猜。
//   ③ **cd .. 就是返回上一级**：每个节点都带 parent，退路是显式的。
//
// 层与目录的映射（判据写死在这里，别处不许再各写一份）：
//   /dynamic/persona      人设卡      items: pinned=1
//   /dynamic/compete      竞争档      items: event_kind IS NOT NULL（2026-11-03 起；原为 inject_kind='index'）
//   /dynamic/builtin      永久档·内置 agent.db + user.db（我的规矩 / 关于用户）
//   /dynamic/tools        工具表索引  动态层的永久档：随 DSH 工具注册表变
//   /static/memory        普通长期记忆 items: domain='memory' 且不属于上面几种
//   /static/handover      交接        items: domain='handover'
//
// ⚠️ 目录树只是**视图与路由**，不改变存储。handover 现在还在同一个 mem.db 里，
//    将来要拆独立库时，只需要改本文件里 handover 节点的 openDb()，上层不用动。

import { DatabaseSync } from 'node:sqlite'
import { existsSync } from 'node:fs'
import { PATHS, dbPath, handoverDbPath, userDbPath } from './paths.mjs'
import { agentDbPath } from './agents.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../../shared/address.mjs'

const MEM_DB = () => dbPath()
// ⚠️ 3.1：agent 桶按 agent 分文件（见 lib/agents.mjs）。默认 agent 仍走存量的 agent.db。
//    这里保留成函数形态，是因为调用方要能把 agentId 传进来；
//    `AGENT_DB()` 不给参数 = 默认 agent，跟 3.0 行为一致。
const AGENT_DB = (agentId) => agentDbPath(agentId)
const USER_DB = () => userDbPath()
// ⭐ 2026-11-02：交接已物理搬到 handover.db（见 lib/handoverdb.mjs 的注释）。
//    节点定义里用 `db: 'handover'` 标记，下面按这个选库。
const HANDOVER_DB = () => handoverDbPath()

/** 只读打开；文件不在返回 null（绝不因为缺库把调用方炸掉） */
function openRead(file) {
  if (!existsSync(file)) return null
  try {
    return new DatabaseSync(file, { readOnly: true })
  } catch {
    return null
  }
}

/** 给前端/调用方看的目录定义。`kind` 区分三种页：目录 / 条目表 / 外部库 */
export const TREE = {
  '': {
    label: '根',
    kind: 'dir',
    hint: '先选一层：动态层（每轮在场）或静态层（靠搜）',
    children: ['dynamic', 'static'],
  },

  dynamic: {
    label: '动态层',
    kind: 'dir',
    hint: '每轮都会参与注入的层',
    children: ['dynamic/persona', 'dynamic/compete', 'dynamic/builtin', 'dynamic/tools'],
  },
  'dynamic/persona': {
    label: '人设卡',
    kind: 'items',
    hint: addressTemplate('永久档·身份内核。只许新增，改动必须先问{user}'),
    where: 'pinned = 1',
  },
  'dynamic/compete': {
    label: '竞争档',
    kind: 'items',
    hint: '每轮按分数竞争进注入的条目；category=当前状态 的会必见',
    // ⚠️ 2026-11-03：判据从 inject_kind='index' 换成 event_kind IS NOT NULL。
    //    因为 index 在 inject.mjs 里＝「参与每轮注入」，用它当池子标记会把 2459 条塞进常量注入。
    where: "event_kind IS NOT NULL",
  },
  'dynamic/builtin': {
    label: '永久档·内置',
    kind: 'dir',                                  // ⚠️ 它是**目录**，不是表：下面才分两个库
    hint: addressTemplate('两个独立库：agent（我的规矩）／user（关于{user}）'),
    children: ['dynamic/builtin/agent', 'dynamic/builtin/user'],
  },
  'dynamic/builtin/agent': {
    label: '我的规矩',
    kind: 'memos',
    hint: 'agent.db：红线、做事、思考、毛病、交接、能力',
    db: 'agent',
  },
  'dynamic/builtin/user': {
    label: addressTemplate('关于{user}'),
    kind: 'memos',
    hint: 'user.db：身份、专业、能力、标准、方式、偏好、关系、设备、兴趣',
    db: 'user',
  },
  'dynamic/tools': {
    label: '工具表索引',
    kind: 'tools',
    hint: '动态层的永久档：给我一份工具清单去搜（替换旧的"代码编排模式"）',
  },

  static: {
    label: '静态层',
    kind: 'dir',
    hint: '不注入，靠搜。具象原文都沉在这',
    children: ['static/memory', 'static/handover'],
  },
  'static/memory': {
    label: '普通长期记忆',
    kind: 'items',
    hint: '坑／手法／结论／事实。日常记东西进这里',
    // ⚠️ 2026-11-03：加 `event_kind IS NULL` —— 池子条目的 inject_kind 已改回 none，
    //    不挡的话 2459 条会一次性涌进「普通长期记忆」，把静态层淹掉。池子归 dynamic/compete。
    where: "COALESCE(domain,'memory') = 'memory' AND COALESCE(pinned,0) <> 1 AND COALESCE(inject_kind,'none') <> 'index' AND event_kind IS NULL",
  },
  'static/handover': {
    label: '交接',
    kind: 'items',
    hint: '给下一个会话的我看的过程记录。不进竞争层，写它不算"记过"',
    // ⭐ 2026-11-02：物理独立库。这就是「分库」在目录树里的落点。
    db: 'handover',
    where: "COALESCE(domain,'memory') = 'handover'",
  },
}

/** items 节点该用哪个库 —— 只有 handover 走独立库，其余全在主库 */
function itemsDbOf(node) {
  return node && node.db === 'handover' ? HANDOVER_DB() : MEM_DB()
}

/** 把 'a/b//c/' 归一成 'a/b/c'；'/' 归一成 '' */
export function normalizePath(p) {
  if (p === null || p === undefined) return ''
  const s = String(p).trim()
  if (!s || s === '/' || s === '.') return ''
  return s.replace(/^\/+/, '').replace(/\/+/, '/').replace(/\/+$/, '')
}

/** 父路径：'a/b' → 'a'；'a' → '' */
export function parentOf(p) {
  const d = normalizePath(p)
  if (!d) return null            // 根没有上级
  const i = d.lastIndexOf('/')
  return i < 0 ? '' : d.slice(0, i)
}

/**
 * 解析一个路径，返回它是什么、能干什么。
 * 路径不存在 → { ok:false, error } 且带上最近的合法上级（帮调用方纠正）。
 */
export function resolvePath(p) {
  const path = normalizePath(p)
  const node = TREE[path]
  if (!node) {
    // 试着找上级，告诉调用方"你大概想去哪"
    const up = parentOf(path)
    return {
      ok: false,
      path,
      error: `没有这个目录：${path || '/'}`,
      parent: up,
      suggestions: up !== null && TREE[up] ? (TREE[up].children || []) : Object.keys(TREE).filter((k) => k),
    }
  }
  const parent = parentOf(path)
  return {
    ok: true,
    path,
    label: node.label,
    kind: node.kind,
    hint: node.hint,
    parent,                                  // ← 用户要的「返回上一级」
    parentLabel: parent !== null && TREE[parent] ? TREE[parent].label : null,
    children: (node.children || []).map((c) => ({
      path: c,
      label: TREE[c] ? TREE[c].label : c,
      kind: TREE[c] ? TREE[c].kind : '?',
    })),
    actions: actionsFor(node.kind),
  }
}

/** 这种节点允许哪些动作 —— 调用方据此决定界面上给什么按钮 */
function actionsFor(kind) {
  if (kind === 'dir') return ['ls', 'cd']
  if (kind === 'items') return ['ls', 'read', 'search', 'write', 'edit', 'remove']
  if (kind === 'memos') return ['ls', 'read', 'write', 'edit']
  if (kind === 'tools') return ['ls', 'search']
  return ['ls']
}

/** 目录里有多少条（只算数，不取正文） */
export function countIn(path, opts = {}) {
  const p = normalizePath(path)
  const node = TREE[p]
  if (!node) return { ok: false, error: `没有这个目录：${p}` }

  if (node.kind === 'items') {
    const db = openRead(itemsDbOf(node))
    if (!db) return { ok: false, error: '库不存在' }
    try {
      const n = db.prepare(`SELECT COUNT(*) AS n FROM items WHERE status='active' AND (${node.where})`).get().n
      return { ok: true, path: p, count: n }
    } catch (e) {
      return { ok: false, error: String(e && e.message) }
    } finally { try { db.close() } catch {} }
  }

  if (node.kind === 'memos') {
    const file = node.db === 'agent' ? AGENT_DB(opts.agentId) : USER_DB()
    const db = openRead(file)
    if (!db) return { ok: false, error: '库不存在' }
    try {
      const n = db.prepare("SELECT COUNT(*) AS n FROM memos WHERE status='active'").get().n
      return { ok: true, path: p, count: n }
    } catch (e) {
      return { ok: false, error: String(e && e.message) }
    } finally { try { db.close() } catch {} }
  }

  return { ok: true, path: p, count: null }   // 目录/工具表不算条数
}

/**
 * 列出目录内容。
 * - 目录节点：子目录 + 每层条数
 * - items 节点：这一页的条目
 * - memos 节点：两个库的条目
 */
export function ls(path, opts = {}) {
  const p = normalizePath(path)
  const node = TREE[p]
  if (!node) return { ok: false, error: `没有这个目录：${p || '/'}` }

  const limit = Math.min(Math.max(Number(opts.limit) || 30, 1), 200)
  const offset = Math.max(Number(opts.offset) || 0, 0)

  // ── 目录：列子目录 ──
  if (node.kind === 'dir') {
    const children = (node.children || []).map((c) => {
      const sub = TREE[c] || {}
      const cnt = countIn(c, { agentId: opts.agentId })
      return { path: c, label: sub.label || c, kind: sub.kind || '?', count: cnt.ok ? cnt.count : null }
    })
    return { ok: true, path: p, label: node.label, kind: 'dir', parent: parentOf(p), children }
  }

  // ── items：列条目 ──
  if (node.kind === 'items') {
    const db = openRead(itemsDbOf(node))
    if (!db) return { ok: false, error: '库不存在' }
    try {
      const total = db.prepare(`SELECT COUNT(*) AS n FROM items WHERE status='active' AND (${node.where})`).get().n
      const rows = db.prepare(`
        SELECT id, title, category, COALESCE(domain,'memory') AS domain,
               importance, COALESCE(tier,'dynamic') AS tier,
               COALESCE(inject_kind,'none') AS injectKind, pinned,
               mtime, summary_head AS summaryHead
        FROM items
        WHERE status='active' AND (${node.where})
        ORDER BY id DESC
        LIMIT ? OFFSET ?
      `).all(limit, offset)
      return {
        ok: true, path: p, label: node.label, kind: 'items', parent: parentOf(p),
        total, offset, limit,
        hasMore: offset + rows.length < total,
        items: rows.map((r) => ({
          id: r.id, title: r.title, category: r.category, domain: r.domain,
          importance: r.importance, tier: r.tier, pinned: r.pinned === 1,
          mtime: r.mtime, summary: r.summaryHead,
        })),
      }
    } catch (e) {
      return { ok: false, error: String(e && e.message) }
    } finally { try { db.close() } catch {} }
  }

  // ── memos：列两个库 ──
  if (node.kind === 'memos') {
    const file = node.db === 'agent' ? AGENT_DB(opts.agentId) : USER_DB()
    const db = openRead(file)
    if (!db) return { ok: false, error: '库不存在' }
    try {
      const total = db.prepare("SELECT COUNT(*) AS n FROM memos WHERE status='active'").get().n
      const rows = db.prepare(`
        SELECT id, topic, content, detail, created_at, updated_at
        FROM memos WHERE status='active'
        ORDER BY topic, id LIMIT ? OFFSET ?
      `).all(limit, offset)
      return {
        ok: true, path: p, label: node.label, kind: 'memos', parent: parentOf(p),
        total, offset, limit,
        hasMore: offset + rows.length < total,
        items: rows.map((r) => ({
          id: r.id, topic: r.topic, content: r.content, detail: r.detail,
          createdAt: r.created_at, updatedAt: r.updated_at,
        })),
      }
    } catch (e) {
      return { ok: false, error: String(e && e.message) }
    } finally { try { db.close() } catch {} }
  }

  // ── tools：列工具清单 ──
  if (node.kind === 'tools') {
    // 工具台账在 tool_calls（用了什么）与 tool_lessons（反复失败的经验）
    const db = openRead(MEM_DB())
    if (!db) return { ok: false, error: '主库不存在' }
    try {
      const used = db.prepare(`
        SELECT tool, COUNT(*) AS n, SUM(CASE WHEN ok=0 THEN 1 ELSE 0 END) AS fails,
               MAX(ts) AS lastAt
        FROM tool_calls GROUP BY tool ORDER BY n DESC LIMIT ?
      `).all(limit)
      const lessons = db.prepare(`
        SELECT id, tool, kind, fails, calls, status, created_at
        FROM tool_lessons ORDER BY created_at DESC LIMIT ?
      `).all(limit)
      return {
        ok: true, path: p, label: node.label, kind: 'tools', parent: parentOf(p),
        tools: used.map((r) => ({ tool: r.tool, calls: r.n, fails: r.fails || 0, lastAt: r.lastAt })),
        lessons: lessons.map((r) => ({ id: r.id, tool: r.tool, kind: r.kind, fails: r.fails, calls: r.calls, status: r.status })),
      }
    } catch (e) {
      return { ok: false, error: String(e && e.message) }
    } finally { try { db.close() } catch {} }
  }

  return { ok: false, error: `这个目录不支持 ls：${p}` }
}

/** 这个路径能不能往里写 */
export function canWrite(path) {
  const p = normalizePath(path)
  const node = TREE[p]
  if (!node) return { ok: false, error: `没有这个目录：${p || '/'}` }
  if (node.kind === 'items' || node.kind === 'memos') return { ok: true, path: p, kind: node.kind }
  return { ok: false, error: `${node.label || p} 不是可以写入的表（kind=${node.kind}）` }
}
