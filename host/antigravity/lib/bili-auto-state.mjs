// 自动交接的**落盘状态**：连续计数 + 武装标记（Antigravity 版，2026-11-22）
//
// ⚠️ 为什么单独抽一个文件，而不是写在 `hook.mjs` 和 `core.mjs` 各一份：
//    这两处都要读写同一份状态（钩子负责"武装"和"认出写了交接"，端点负责"换完结算"）。
//    各写一套必然漂 —— 这个仓库里已经因为"同一件事抄两份"出过事
//    （DSH 侧 `console_switch_session` 的善后逻辑，改一边忘一边）。
//
// ⚠️⚠️ 为什么**必须落盘**，不能像 DSH 那样放内存（这是两宿主的真差别）：
//    DSH 的插件是长驻进程，`biliAuto.armed` 放 Map 里能活整场。
//    Antigravity 的钩子**每次都是新进程**（`run-hook.cmd` → node → 读完就退），
//    内存里的东西活不过一次钩子调用。放内存 ⇒ 武装标记永远是空的 ⇒
//    "这次写交接是不是流程内的"永远分不出来。
//
// 文件：
//   · `bili-auto-chain.json`  连续计数，按工作区分桶：`{ "<小写路径>": { done, at } }`
//   · `bili-auto-armed.json`  武装标记，按会话：`{ "<sessionId>": { workspace, labeled, switch, handoverWritten, at } }`

import { join } from 'node:path'
import { statePaths } from './config.mjs'
import { readJson, writeJsonAtomic } from './state.mjs'
import { advanceChain } from './bili-auto-handover.mjs'

// ─────────────── 连续计数 ───────────────

// ⚠️ 直接用 `cfg.stateDir`，**不要** `statePaths(cfg).stateDir`：
//    `statePaths()` 返回的是**它按 stateDir 算出来的那组路径**（snapshotsDir / wakeQueueFile / …），
//    里面并不含 `stateDir` 本身 ⇒ 那样写会拿到 undefined，`join()` 当场抛。
function chainFilePath(cfg) {
  return join(cfg.stateDir, 'bili-auto-chain.json')
}

/** 读某个工作区的连续自动交接次数 */
export function readChain(cfg, workspace) {
  const all = readJson(chainFilePath(cfg), {})
  const key = String(workspace || '').toLowerCase()
  const row = all && typeof all === 'object' ? all[key] : null
  return { done: Number(row && row.done) || 0, workspace: String(workspace || '') }
}

/**
 * 连续计数的**唯一写入点**：所有迁移都走 `advanceChain`（判据在 bili-auto-handover.mjs）。
 *
 * ⚠️⚠️ 这个函数是 2026-11-22 补的。补之前 `readChain` **只读、从没人写** ——
 *    于是永远读出 `{done:0}`、永远算"第 1 次"、永远不打标签。
 *    那种 bug 不报错、不崩、日志也干净，只是功能整个不发生。验收要能抓到它（见测试 F-a）。
 *
 * @returns {{done:number, workspace:string}} 迁移后的状态
 */
export function bumpChain(cfg, workspace, evt) {
  const key = String(workspace || '').toLowerCase()
  if (!key) return { done: 0, workspace: '' }
  const file = chainFilePath(cfg)
  const all = readJson(file, {})
  const prev = all && typeof all === 'object' ? all[key] : null
  const next = advanceChain({ done: Number(prev && prev.done) || 0, workspace }, evt)
  all[key] = { done: next.done, at: new Date().toISOString() }
  writeJsonAtomic(file, all)
  return next
}

// ─────────────── 武装标记 ───────────────

function armedFilePath(cfg) {
  return join(cfg.stateDir, 'bili-auto-armed.json')
}

function readAllArmed(cfg) {
  const all = readJson(armedFilePath(cfg), {})
  return all && typeof all === 'object' ? all : {}
}

/**
 * 给某条会话打/清武装标记。传 null 就是清。
 *
 * ⚠️ 判"这次写交接是不是**手动**叫的"，只能靠"当时有没有被武装过"：
 *    · 被武装过 ⇒ B 站私信触发的那条链，写交接是流程的一部分 ⇒ 计数等换会话时结算
 *    · 没被武装过 ⇒ 用户自己叫的 ⇒ 按 README §3 **打断连续计数**（归零）
 */
export function setArmed(cfg, sessionId, value) {
  if (!sessionId) return
  const all = readAllArmed(cfg)
  if (value) all[String(sessionId)] = value
  else delete all[String(sessionId)]
  writeJsonAtomic(armedFilePath(cfg), all)
}

export function getArmed(cfg, sessionId) {
  const all = readAllArmed(cfg)
  return (sessionId && all[String(sessionId)]) || null
}

export function clearArmed(cfg, sessionId) {
  setArmed(cfg, sessionId, null)
}
