// Antigravity 侧的「换会话」（2026-11-22）
//
// ⚠️⚠️ **为什么这个动作在本宿主上长得和 DSH 完全不一样**（这是移植时最大的坑）：
//
//   DSH：`sessionController.create({ cwd })` —— 一句话指定工作区，宿主照办。
//   Antigravity：`agentapi new-conversation` **没有 --cwd 这个 flag**
//                （实测：`--cwd` ⇒ `flag provided but not defined: -cwd`）。
//                它只有 `--model` / `--title` / `--profile` 和正文 prompt。
//
//   ⇒ 工作区靠的是**另一个维度**：环境变量 `ANTIGRAVITY_PROJECT_ID`。
//      这不是我推的 —— 宿主自带的 `sidecar_sdk`（`index.mjs` 的 `#exec`）就是那么用的：
//        `if (projectId) env.ANTIGRAVITY_PROJECT_ID = projectId`
//      实测（2026-11-22）：
//        · 虚构 project id ⇒ 被拒 `project "…" not found` ⇒ 这个变量**真生效**
//        · 真 project id ⇒ 开出会话，回 `response.newConversation.conversationId`
//        · 回查会话库 ⇒ project_id 正是给的那个，workspace_uris 也对 ✓
//
// ⚠️⚠️ **保真度损失（必须说清，别当成 bug 去"修"）**：
//     Antigravity 的 project **是一组工作区**，不是一个工作区。
//     实测本机：两个同族工作区同属 project `311d3943…`。
//     所以开出来的新会话会**同时带上这两个工作区** —— 达不到 DSH 那种
//     "精确开在某个目录"的粒度。这是宿主决定的，改不了。
//
// ⚠️ 没有 `--cwd` ⇒ 我们只能"**按工作区反查出它属于哪个 project**"。
//    反查的数据源是会话摘要库 `conversation_summaries.db` 的 `workspace_uris` 列。
//    反查有坑（实测）：库里存的是 `file:///d%3A/unity/...`（盘符小写、冒号编码），
//    自己拼 `file:///...` 去比会**恒命中 0**、看着像"没这个项目"。
//    正确做法是把库里的 URI **解回路径**再比。

import { execFile } from 'node:child_process'
import { existsSync } from 'node:fs'
import { join, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import os from 'node:os'
import { DatabaseSync } from 'node:sqlite'
import { DEFAULT_LS_EXE, DEFAULT_DAEMON_DIR, pickReachableHub } from './nudge.mjs'
import { BILI_AUTO_OPEN_PROMPT } from './bili-auto-handover.mjs'

/** 会话摘要库（project 与工作区的对应关系在这里） */
export const DEFAULT_SUMMARIES_DB = join(os.homedir(), '.gemini', 'antigravity', 'conversation_summaries.db')

/** 路径规范化：比较前统一成"正斜杠 + 小写"（Windows 不区分大小写） */
function normPath(p) {
  return resolve(String(p || '')).replace(/\\/g, '/').toLowerCase()
}

/**
 * 工作区 → project id。
 *
 * @param {string} workspace 绝对路径
 * @param {{dbFile?: string}} [opts]
 * @returns {string} project id；找不到返回空串
 *
 * ⚠️ 同一工作区可能命中多个 project（用户重建过项目）。这里不挑"第一个"就交差，
 *    而是**取命中数最多的那个**（最可能是用户一直在用的那个），并列时取字典序最小的
 *    —— 保证同一个输入永远给同一个答案，不会今天开这边明天开那边。
 */
export function findProjectForWorkspace(workspace, opts = {}) {
  const dbFile = opts.dbFile || DEFAULT_SUMMARIES_DB
  // ⚠️⚠️ **先判原始输入是不是空的**，不能直接 `normPath(workspace)`（2026-11-22 验收抓到）：
  //    `resolve('')` 返回的是**当前工作目录**，于是"调用方没给工作区"会被悄悄当成
  //    "用我这个进程的 cwd" —— 一旦查到某个 project，就会开在**错误的项目**里，
  //    而且一路都不报错。这正是"不许瞎开"要挡的那件事。
  if (!String(workspace || '').trim()) return ''
  const want = normPath(workspace)
  if (!want || !existsSync(dbFile)) return ''

  let db = null
  try {
    db = new DatabaseSync(dbFile, { readOnly: true })
    const rows = db.prepare('SELECT project_id, workspace_uris FROM conversation_summaries').all()
    const hits = new Map()
    for (const r of rows) {
      const pid = String(r && r.project_id || '')
      if (!pid) continue
      let list = []
      try { list = JSON.parse(r.workspace_uris || '[]') } catch { continue }
      const paths = []
      for (const u of list) {
        try { paths.push(normPath(fileURLToPath(u))) } catch { paths.push(normPath(u)) }
      }
      if (!paths.includes(want)) continue
      hits.set(pid, (hits.get(pid) || 0) + 1)
    }
    if (!hits.size) return ''
    return [...hits.entries()]
      .sort((a, b) => (b[1] - a[1]) || (a[0] < b[0] ? -1 : 1))[0][0]
  } catch {
    // ⚠️ 吞掉：换会话失败要能说清是"找不到项目"，不是崩在 sqlite 上
    return ''
  } finally {
    try { if (db) db.close() } catch { /* ignore */ }
  }
}

/**
 * 开一个新会话，并把固定开场「看交接（自动）」作为它的第一条消息。
 *
 * ⚠️ 与 DSH 的差别只在"怎么开"；**开场正文一字不差**（README §2.3），
 *    这里直接复用判据层的常量，不另写一份。
 *
 * ⚠️ 两件事合成一步：`new-conversation` 的 `<prompt>` 参数**就是**开场。
 *    DSH 那边是 `create()` + `prompt()` 两步；这里是命令本身带正文。
 *    所以不存在"会话开了但开场没投"这种半成品状态 —— 要么开成功（带开场），要么没开。
 *
 * @param {object} cfg 宿主配置（要 lsExe / daemonDir）
 * @param {{workspace: string, prompt?: string, title?: string, timeoutMs?: number}} opts
 * @returns {Promise<{ok:boolean, sessionId?:string, projectId?:string, steps?:object, error?:string, code?:string}>}
 */
export async function startNewConversation(cfg, opts = {}) {
  const workspace = String(opts.workspace || '')
  const prompt = String(opts.prompt || BILI_AUTO_OPEN_PROMPT)
  const timeoutMs = Number(opts.timeoutMs) || 30000
  const steps = { projectResolved: false, conversationStarted: false }

  // ① 找 project：没有它就没法指定"开在哪"，绝不瞎开一个（那会开在当前前台项目里）
  const projectId = findProjectForWorkspace(workspace, { dbFile: cfg.summariesDb || undefined })
  if (!projectId) {
    return Promise.resolve({
      ok: false,
      code: 'no-project-for-workspace',
      steps,
      error: `工作区 ${workspace || '(空)'} 找不到对应的 project。`
        + '换会话必须知道开在哪个项目 —— 找不到就不开，瞎开会把新会话开在当前前台项目里。',
    })
  }
  steps.projectResolved = true

  // ② 挑真实可达的存活 hub（优先同用户/父进程/最新 mtime 且本地端口真正在监听，规避 Windows PID 复用）
  const hub = await pickReachableHub(cfg.daemonDir || DEFAULT_DAEMON_DIR)
  if (!hub) {
    return {
      ok: false, code: 'no-live-hub', projectId, steps,
      error: '找不到可连通的 Antigravity hub（语言服务器没在跑或历史 hub 端口未监听）',
    }
  }

  const exe = cfg.lsExe || DEFAULT_LS_EXE
  if (!existsSync(exe)) {
    return Promise.resolve({ ok: false, code: 'no-ls-exe', projectId, hub, steps, error: `找不到 language_server.exe：${exe}` })
  }

  const args = ['agentapi', 'new-conversation', '--model', String(opts.model || 'flash')]
  if (opts.title) args.push('--title', String(opts.title))
  args.push(prompt)

  const env = {
    ...process.env,
    ANTIGRAVITY_LS_ADDRESS: `127.0.0.1:${hub.httpPort}`,
    ANTIGRAVITY_CSRF_TOKEN: hub.csrfToken,
    // ⭐ 这一行才是"开在哪个项目"的开关（没有 --cwd，只能靠它）
    ANTIGRAVITY_PROJECT_ID: projectId,
  }

  return new Promise((resolveP) => {
    // ⚠️ 用 execFile 而不是拼命令行：prompt 里可能有空格/中文/引号
    execFile(exe, args, { env, timeout: timeoutMs, windowsHide: true, maxBuffer: 1024 * 1024 }, (err, stdout, stderr) => {
      const out = String(stdout || '')
      const errOut = String(stderr || '')
      if (err) {
        return resolveP({
          ok: false, hub, projectId, steps,
          code: 'exec-failed',
          stdout: out.slice(0, 800),
          error: (errOut || err.message || String(err)).slice(0, 800),
        })
      }
      // ⚠️ 光看退出码不够：它也可能回 `{"error": "..."}` 而退出码仍是 0
      let echoed = null
      try { echoed = JSON.parse(out) } catch { echoed = null }
      if (echoed && echoed.error) {
        return resolveP({
          ok: false, hub, projectId, steps, code: 'api-error',
          stdout: out.slice(0, 800), error: String(echoed.error).slice(0, 400),
        })
      }
      // 成功回执：{ "response": { "newConversation": { "prompt": ..., "conversationId": ... } } }
      const sid = echoed?.response?.newConversation?.conversationId
      if (!sid) {
        return resolveP({
          ok: false, hub, projectId, steps, code: 'no-conversation-id',
          stdout: out.slice(0, 800),
          error: '命令成功了但回执里没有 conversationId —— 不能当成"开好了"',
        })
      }
      steps.conversationStarted = true
      resolveP({ ok: true, sessionId: String(sid), projectId, hub, steps, stdout: out.slice(0, 800) })
    })
  })
}
