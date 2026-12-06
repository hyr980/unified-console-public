// 记忆库 → GitHub 私库 自动同步（后端自己推，不用人管）
//
// 设计取舍（2026-11-04）
//   · 推什么：四个库的 VACUUM INTO 快照（WAL 安全的干净副本）+ 两份文档。
//     不推 node_modules、不推 models（400M）——那些是程序，不是记忆。
//   · 多久推一次：默认 6 小时；**内容没变就不提交**（比哈希），所以一天最多 4 条 commit。
//   · 仓库会不会胀：会。所以每 SQUASH_EVERY 次提交就压一次历史（孤儿分支强推），
//     把「每天十几兆 × 无限天」变成「始终只有一份当前状态 + 少量历史」。
//   · 失败怎么办：不重试、不抛给调用方，只记日志 + 更新 /cloudsync/status 里的 lastError，
//     让下一次定时自己再来。**静默失败比报错更危险**，所以状态必须能查。
import fs from 'node:fs'
import path from 'node:path'
import crypto from 'node:crypto'
import { execFileSync } from 'node:child_process'
import { DatabaseSync } from 'node:sqlite'

// ⚠️ 这几个路径**不写死在代码里**：发行版会被部署到任意机器，
//    本机出厂用环境变量覆盖（MEM3_SYNC_DIR / MEM3_SRC），不设就落到仓库同级默认位置。
//    宿主数据根（DSH_DATA_HOME，默认 ~/.dsh-data）是唯一入口，其余都从它派生。
const DATA_HOME = process.env.DSH_DATA_HOME || path.join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data')
const SYNC_DIR = process.env.MEM3_SYNC_DIR || path.join(DATA_HOME, '同步', '记忆库云端')
const PROXY = process.env.MEM3_GIT_PROXY || 'http://127.0.0.1:7897'   // 本机直连不稳，见 git() 注释
const ASKPASS = process.env.MEM3_ASKPASS || path.join(DATA_HOME, '同步', 'askpass.cmd')   // 只有一行 `@echo %MEM3_TOKEN%`
const SRC = process.env.MEM3_SRC || path.join(DATA_HOME, '记忆库3.0')
const DBS = [
  { file: 'mem.db', dir: 'data' },
  { file: 'handover.db', dir: 'data' },
  { file: 'agent.db', dir: 'data' },
  { file: 'user.db', dir: 'data' },
]
const DOCS = ['README.md', '架构说明书.md', '分层与三插件接管方案.md', '消化作业单.md', '启动记忆库.cmd', 'models/模型清单.md']
// 代码也要推：只推库、不推代码，换台机器就装不起来（程序和数据是一对）。
// 排除 node_modules / 临时输出 / 旧备份 —— 这些是可重建的，推上去只会把仓库撑大。
const CODE = ['service/index.mjs', 'service/lib', 'service/package.json', 'plugin/lib', 'plugin/index.js',
  'plugin/package.json', 'plugin/test', 'cli', 'tools', 'gui']
const SKIP_DIR = new Set(['node_modules', '.tmp', '.git', '__pycache__'])
const SQUASH_EVERY = 24

export const CLOUDSYNC_DEFAULT_H = 6

const state = {
  lastRunAt: null,
  lastPushAt: null,
  lastCommit: null,
  lastError: null,
  pushes: 0,
  skipped: 0,
  running: false,
}

export function cloudsyncStatus() {
  return { ...state, dir: SYNC_DIR, enabled: cloudSyncEnabled() }
}

/**
 * 云同步开关 —— **唯一判据**：`MEM3_CLOUDSYNC_H` 非空且为正数才算开。
 *
 * ⚠️ 为什么手动入口也要看它（2026-11-17 gpt 验收提的第 1 条）：
 *    关掉的实例**连手动推都不许碰 3.0 正式库**。本模块的 `SRC` 是硬编码的
 *    `<MEM3_HOME>`，而传输用强推 —— 开发/验收实例一旦推一次，
 *    3.0 私库的历史就被那份实例的快照覆盖了，事后还分不清是谁推的。
 *    ⇒ 把闸设在 `pushOnce` 里（定时器与 `/cloudsync/push` 都汇到这里），
 *    而不是只拦定时器。
 */
export function cloudSyncEnabled() {
  return syncHoursFromEnv(process.env.MEM3_CLOUDSYNC_H) !== null
}

// ⚠️ 凭据：**不能碰凭据文件、也不能让弹窗跳到他桌面上**（2026-11-04 实撞：
//    git 默认的 credential manager 会弹一个「Select a credential helper」GUI 挡住他）。
//    办法：每次推之前用 `gh auth token` 现取一次票，塞进环境变量，由 askpass.cmd 读出来。
//    票只在内存/env 里，**不写 .gitconfig、不写磁盘、不出现在命令行参数里**。
function token() {
  return execFileSync('gh', ['auth', 'token'], { encoding: 'utf8', timeout: 20000 }).trim()
}

function git(args, opts = {}) {
  // -c credential.helper= 必须带：否则会回落到仓库里配的 gh 助手 → 唤起 GCM 的
  // 「Select a credential helper」弹窗，进程就挂在那儿等人点（2026-11-04 实撞，卡了两次）
  // ⚠️ 网络同理：本机直连 github:443 时通时不通（同一条命令 20 秒超时），
  //    走 7897 代理立刻连上 ⇒ 联网动作先走代理，失败再退回直连。
  const isNet = /^(push|fetch|pull|ls-remote|clone)$/.test(args[0])
  const run = (useProxy) => {
    const cfg = ['-c', 'credential.helper=']
    if (useProxy) cfg.push('-c', `http.proxy=${PROXY}`, '-c', `https.proxy=${PROXY}`)
    return execFileSync('git', [...cfg, ...args], {
      cwd: SYNC_DIR,
      encoding: 'utf8',
      stdio: ['ignore', 'pipe', 'pipe'],
      timeout: 120000,
      env: {
        ...process.env,
        MEM3_TOKEN: token(),
        GIT_ASKPASS: ASKPASS,
        GIT_TERMINAL_PROMPT: '0',
      },
      ...opts,
    }).trim()
  }
  if (!isNet) return run(false)
  try {
    return run(true)
  } catch {
    return run(false)
  }
}

/** VACUUM INTO：把正在用（带 WAL）的库压成一份干净副本，不会拿到半写状态 */
function snapshotDb(srcPath, dstPath) {
  fs.rmSync(dstPath, { force: true })
  const db = new DatabaseSync(srcPath, { readOnly: true })
  try {
    db.exec(`VACUUM INTO '${dstPath.replace(/'/g, "''")}'`)
  } finally {
    db.close()
  }
}

/** 源库指纹：mtime + 大小（连 -wal/-shm 一起看）。
 *  ⚠️ 不能拿快照文件的 sha 比 —— VACUUM INTO 每次写出来的字节都不同（头里的变更计数），
 *  那样会「每次都有变化」，天天推 19M，仓库白胀（2026-11-04 实测踩到）。 */
function sourceSig() {
  const parts = []
  for (const d of DBS) {
    for (const suffix of ['', '-wal']) {
      const p = path.join(SRC, d.dir, d.file + suffix)
      try {
        const st = fs.statSync(p)
        parts.push(`${d.file}${suffix}:${Math.round(st.mtimeMs)}:${st.size}`)
      } catch { /* 没有 wal 就算了 */ }
    }
  }
  return parts.sort().join('|')
}

let lastSig = null

/** 递归拷目录；跳过 node_modules / .tmp 之类的可重建物 */
function copyTree(src, dst) {
  if (!fs.existsSync(src)) return
  const st = fs.statSync(src)
  if (st.isFile()) {
    fs.mkdirSync(path.dirname(dst), { recursive: true })
    fs.copyFileSync(src, dst)
    return
  }
  fs.mkdirSync(dst, { recursive: true })
  for (const ent of fs.readdirSync(src, { withFileTypes: true })) {
    if (SKIP_DIR.has(ent.name)) continue
    if (ent.name.endsWith('.bak') || ent.name.includes('.bak-')) continue
    copyTree(path.join(src, ent.name), path.join(dst, ent.name))
  }
}

/**
 * 推一次。返回 {ok, pushed, reason, commit}
 * 永远不抛异常 —— 定时任务里抛出去只会让后端崩，或者让错误悄悄消失。
 */
export function pushOnce({ force = false } = {}) {
  if (state.running) return { ok: false, reason: 'already-running' }
  // ⚠️ 闸设在这里：定时器与 `/cloudsync/push` 都汇到本函数（见 cloudSyncEnabled 注释）
  if (!cloudSyncEnabled()) {
    return { ok: false, reason: 'disabled', disabled: true }
  }
  state.running = true
  state.lastRunAt = Date.now()
  try {
    if (!fs.existsSync(path.join(SYNC_DIR, '.git'))) {
      state.lastError = `同步目录不是 git 仓库：${SYNC_DIR}`
      return { ok: false, reason: state.lastError }
    }

    // ① 源库没动过就直接跳过（不快照、不提交、不推）
    const sig = sourceSig()
    if (sig === lastSig && !force) {
      state.skipped++
      state.lastError = null
      return { ok: true, pushed: false, reason: '源库无变化' }
    }

    // ② 快照
    fs.mkdirSync(path.join(SYNC_DIR, 'data'), { recursive: true })
    const before = []
    for (const d of DBS) {
      const src = path.join(SRC, d.dir, d.file)
      if (!fs.existsSync(src)) continue
      const dst = path.join(SYNC_DIR, 'data', d.file)
      snapshotDb(src, dst)
      before.push(d.file)
    }
    for (const doc of DOCS) {
      const src = path.join(SRC, doc)
      if (fs.existsSync(src)) { const dst = path.join(SYNC_DIR, doc); fs.mkdirSync(path.dirname(dst), { recursive: true }); fs.copyFileSync(src, dst) }
    }
    // 代码：目录递归拷，跳过可重建的东西
    for (const rel of CODE) copyTree(path.join(SRC, rel), path.join(SYNC_DIR, rel))

    // ③ 有变化才提交
    const status = git(['status', '--porcelain'])
    if (!status && !force) {
      state.skipped++
      state.lastError = null
      return { ok: true, pushed: false, reason: 'no-change' }
    }

    git(['add', '-A'])
    const stamp = new Date().toISOString().replace('T', ' ').slice(0, 19)
    const msg = `同步 ${stamp}（${before.join(' / ')}）`
    git(['commit', '-m', msg, '--allow-empty'])
    const commit = git(['rev-parse', '--short', 'HEAD'])

    // ④ 推
    git(['push', '-q', 'origin', 'HEAD:refs/heads/main', '--force'], { timeout: 300000 })

    lastSig = sig
    state.pushes++
    state.lastPushAt = Date.now()
    state.lastCommit = commit
    state.lastError = null

    // ⑤ 定期压历史（否则仓库会长到几百 M）
    if (state.pushes % SQUASH_EVERY === 0) squash()

    return { ok: true, pushed: true, commit, files: before }
  } catch (e) {
    state.lastError = String(e.stderr || e.message || e).slice(0, 500)
    return { ok: false, reason: state.lastError }
  } finally {
    state.running = false
  }
}

/** 把历史压成一条：孤儿分支 + 强推。远端永远只有「当前状态」和一条提交。 */
function squash() {
  const stamp = new Date().toISOString().slice(0, 10)
  git(['checkout', '--orphan', `fresh-${stamp}`])
  git(['add', '-A'])
  git(['commit', '-m', `历史压缩 ${stamp}：只保留当前状态`, '--allow-empty'])
  git(['branch', '-M', 'main'])
  git(['push', '-q', '-f', 'origin', 'main'])
  git(['reflog', 'expire', '--expire=now', '--all'])
  git(['gc', '--prune=now', '-q'])
  state.lastCommit = git(['rev-parse', '--short', 'HEAD'])
}

/**
 * 把 `MEM3_CLOUDSYNC_H` 解析成"隔几小时推一次"。
 *
 * ⚠️ 为什么单独一个函数（2026-11-17 实撞）：开发实例设的是 `MEM3_CLOUDSYNC_H=0`（＝关掉），
 *    而原来的写法是 `Number(process.env.MEM3_CLOUDSYNC_H || 默认值)` —— `'0'` 是**非空字符串**，
 *    `||` 根本不会走默认值，于是 `Number('0') = 0` 一路进到 `Math.max(0.1, 0)`，
 *    **0.1 小时 = 6 分钟**。配置没错，是这段代码把"关掉"读成了"每 6 分钟"。
 *    线上代价：开发实例点了关，日志里仍在每 6 分钟往 GitHub 推一次（16:33／16:59／17:05 实测三条）。
 *
 * 口径：**空、`0`、负数、非数字 ⇒ 关掉（返回 null）**；其余按小时数。
 * @returns {number|null} 小时数；null＝不挂定时器
 */
export function syncHoursFromEnv(raw, fallback = CLOUDSYNC_DEFAULT_H) {
  const s = raw === undefined || raw === null ? '' : String(raw).trim()
  if (s === '') return fallback
  const n = Number(s)
  if (!Number.isFinite(n) || n <= 0) return null
  return n
}

/**
 * 起定时器。返回 stop()。
 * ⚠️ `everyH` 非正数／非数字 ⇒ **不挂定时器**并返回一个空 stop —— 别静默退化成 6 分钟。
 */
export function startCloudSync({ everyH = CLOUDSYNC_DEFAULT_H, log = () => {} } = {}) {
  const h = Number(everyH)
  if (!Number.isFinite(h) || h <= 0) {
    log(`[cloudsync] 已关闭（everyH=${JSON.stringify(everyH)}，非正数即不推送）`)
    return () => {}
  }
  const ms = h * 3600 * 1000
  const timer = setInterval(() => {
    const r = pushOnce()
    log(`[cloudsync] ${r.pushed ? `已推 ${r.commit}` : r.reason}${r.ok ? '' : ' ✗'}`)
  }, ms)
  timer.unref?.()
  return () => clearInterval(timer)
}