// agent 身份：同一个记忆库里，谁的人设卡是谁的（3.1 新增）
//
// ⚠️ 为什么要这一层（2026-11-17 用户定）：
//   3.0 的两个独立库分的是**人与人格**，不是**人格与人格** ——
//     user.db   关于用户           ← 所有 agent 看到的应该是同一份
//     agent.db  我的规矩（红线／做事／毛病…）  ← 这份只属于我
//   现在要让别的 agent 也接进来（办公室里有 codex、有Claude），
//   它们不该读到我的红线，我也不该被它们的人设卡覆盖。
//   ⇒ 主库 mem.db、user.db、交接库 handover.db 全部共享；**只有 agent.db 按 agent 分**。
//
// ⚠️ 为什么按**文件**分，不按 memos 表加 agent_key 列（用户原话「人设卡分开」）：
//   跟交接库当初必须物理分开是同一条理由 —— 字段是**约定**，约定会被某个漏掉的调用点破掉
//   （2026-11-02 就漏过：remember 判重没传 domains）。
//   分文件之后，读错库这件事根本不可能悄悄发生：路是算出来的，id 就在文件名上。
//
// ⚠️ 存量兼容（2026-11-17 改口）：默认 agent 的库**仍留在 data/agent.db**，
//   一个字节都不搬 —— 这条原来的理由（3.0 升 3.1 不写迁移脚本、不会出现「升级那天人设卡读空」）
//   依然成立，只是"谁是默认 agent"从写死的 `lead` 改成了**由宿主进程名推导**。
//   其余 agent 落在 data/agents/<id>.db。
//
//   ⚠️ 两者不是一个东西，别混：
//     · **文件名**（data/agent.db vs data/agents/<id>.db）＝ 库放哪；
//     · **id**（the-coding-assistant vs codex）＝ 这个库归谁。
//   默认 agent 的库文件叫 `agent.db` 只是历史沿革，不代表它叫 `lead`。

import { existsSync, mkdirSync, readdirSync } from 'node:fs'
import { join } from 'node:path'
import { PATHS, ROOT_DIR, dataDir, dataFile } from './paths.mjs'
import { normalizeAgentId as normalizeHostId } from '../../../../shared/identity.mjs'

// ⚠️⚠️ 这里**不能**用 `currentAgentId()` 推导（2026-11-17 差点做错）：
//    记忆库后端是**独立的 node 进程**，它的 `process.execPath` 是 `node.exe`，
//    不是宿主 exe ⇒ 推导出来所有人都是 `node`。
//    ⇒ 身份推导只发生在**宿主插件里**（插件跑在宿主进程内，execPath 就是宿主），
//      推导结果经请求头 `x-mem3-agent` 传进来（`resolveAgent` 负责取）。
//
// 那么"没有头"的时候用谁？**不猜**：
//   · 3.1 时代这里写死 `lead`（占位名），跟真实宿主对不上，已废；
//   · 现在退到一个显式标记 `unclaimed`，并让 `/agents` 把它标成 `fallback:true`，
//     任何一次"落到 fallback"的请求都会留痕 —— 这样"没人带身份"是**看得见的**，
//     而不是悄悄用一个假名字读写某人的永久层。
//
// ⚠️ 库文件层面不受影响：默认 agent 的库仍在 `data/agent.db`（见 `agentDbPath`），
//   改的只是"没有身份时叫什么"，不是"库搬到哪"。
export const DEFAULT_AGENT = 'unclaimed'

/** 库根：data/agents/，只有「非默认 agent」才在这里有文件 */
const agentsDir = () => dataFile('agents')

/**
 * 规范化 agent id。
 * ⚠️ 归一化规则**只有一处正本**（`shared/identity.mjs`），这里只是加一条本模块的语义：
 *    "给空就当默认 agent"。原来这里抄了一份 replace 链 —— 两处各写一份规则，
 *    改一处忘一处就会变成"同一个宿主在两个地方算出两个 id"（2026-11-17 明确禁止）。
 * @returns {string} 规范化后的 id；给空就返回默认 agent
 */
export function normalizeAgentId(input) {
  const id = normalizeHostId(input)
  return id || DEFAULT_AGENT
}

/** 这个 id 的库文件在哪。默认 agent 走存量文件，其余走 data/agents/ */
export function agentDbPath(agentId) {
  const id = normalizeAgentId(agentId)
  if (id === DEFAULT_AGENT) return dataFile('agent.db')
  return join(agentsDir(), `${id}.db`)
}

/** 这个 agent 的库在不在（注入/读取前先问一句，别把「没这个 agent」当成「库空」） */
export function agentDbExists(agentId) {
  try { return existsSync(agentDbPath(agentId)) } catch { return false }
}

/**
 * 建一个 agent 的库目录并返回路径 —— **只建目录，不建表**。
 * 表由 buckets.mjs 的 SCHEMA 在第一次 open 时建（CREATE TABLE IF NOT EXISTS），
 * 这里再抄一份会变成两处各写一份 schema 的经典腐烂点。
 */
export function ensureAgentDir(agentId) {
  const id = normalizeAgentId(agentId)
  const dir = agentsDir()
  if (id === DEFAULT_AGENT) {
    // 默认 agent 的库就在 data/ 根下 ⇒ 要保证的是 data/ 本身在
    if (!existsSync(dataDir())) mkdirSync(dataDir(), { recursive: true })
    return agentDbPath(id)
  }
  if (!existsSync(dir)) mkdirSync(dir, { recursive: true })
  return agentDbPath(id)
}

/**
 * 列出这台机器上所有「有人设卡」的 agent。
 * 默认 agent 永远在列表里（哪怕它的库还不存在）—— 否则前端下拉框会是空的。
 */
export function listAgents() {
  const dir = agentsDir()
  const defPath = agentDbPath(DEFAULT_AGENT)
  const out = [{ id: DEFAULT_AGENT, db: defPath, existed: existsSync(defPath) }]
  try {
    if (existsSync(dir)) {
      for (const f of readdirSync(dir)) {
        if (!f.endsWith('.db') || f.endsWith('-wal') || f.endsWith('-shm')) continue
        const id = f.slice(0, -3)
        if (id === DEFAULT_AGENT) continue
        out.push({ id, db: join(dir, f), existed: true })
      }
    }
  } catch { /* 目录读不了就当只有默认 agent，不抛 */ }
  return out
}

/**
 * 从一次请求里解析 agent 身份。
 * 优先级：显式参数 > 调用方头（x-mem3-agent）> 默认。
 * ⚠️ 刻意**不**从 URL 猜、不从上一次请求记 —— 无状态是 3.0 定的铁律
 *    （tree.mjs 文件头：「每次请求都带完整路径，后端不记你现在在哪」）。
 */
export function resolveAgent(headers, explicit) {
  if (explicit != null && String(explicit).trim()) return normalizeAgentId(explicit)
  try {
    const h = headers && (headers['x-mem3-agent'] || headers['X-Mem3-Agent'])
    if (h) return normalizeAgentId(h)
  } catch { /* 没有头就默认 */ }
  return DEFAULT_AGENT
}

export default { DEFAULT_AGENT, normalizeAgentId, agentDbPath, agentDbExists, ensureAgentDir, listAgents, resolveAgent }
