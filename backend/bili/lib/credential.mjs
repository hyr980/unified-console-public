// B 站凭据：扫码登录后落到 <数据根>/bili/credential.json。
//
// ⚠️ 这是**共享资源**：三个 agent 共用同一份，不是每人一份。
//    理由：B 站一个账号的登录态只有一份，复制三份只会让 Cookie 互相失效（B 站会踢掉旧会话）。
//
// ⚠️ 凭据文件**不进仓库**：落点在 `<数据根>/bili/`，而 `data/` 已 gitignore。
//    这里只做"读写 + 状态查询"，绝不把 SESSDATA 往日志/回执里带。

import { join } from 'node:path'
import {
  existsSync, readFileSync, writeFileSync, mkdirSync, statSync, renameSync, rmSync,
} from 'node:fs'

const FILE = 'credential.json'

function credPath(dataDir) {
  return join(dataDir, FILE)
}

/**
 * 原子写：先写**唯一**临时名再 rename。
 *
 * ⚠️ 为什么凭据尤其要这么写：直接覆盖时若在写一半被断（进程被杀/断电），
 *    `credential.json` 会变成半个 JSON ⇒ 下次 loadCredential 解析失败 = "掉登录"，
 *    而扫码登录一天只能少几次。临时名带 pid + 时间戳，两个进程同时写也不会互相踩。
 */
function writeFileAtomic(path, text) {
  const tmp = `${path}.tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
  try {
    writeFileSync(tmp, text, 'utf8')
    renameSync(tmp, path)
  } catch (e) {
    try { rmSync(tmp, { force: true }) } catch { /* 清不掉就算了 */ }
    throw e
  }
}

/**
 * 读凭据。**读不到就返回 null，不抛** —— 没登录是正常状态（视频信息免登录就能查）。
 * @returns {{cookie:string, savedAt:string, mid?:string, uname?:string}|null}
 */
export function loadCredential(dataDir) {
  const p = credPath(dataDir)
  if (!existsSync(p)) return null
  try {
    const j = JSON.parse(readFileSync(p, 'utf8'))
    if (!j || typeof j.cookie !== 'string' || !j.cookie.trim()) return null
    return j
  } catch {
    // 文件坏了当成没登录；**不删**它（人可能想自己看一眼哪里写坏了）
    return null
  }
}

/** 写凭据（扫码登录成功时调） */
export function saveCredential(dataDir, { cookie, mid, uname }) {
  mkdirSync(dataDir, { recursive: true })
  const obj = {
    cookie: String(cookie),
    savedAt: new Date().toISOString(),
    ...(mid ? { mid: String(mid) } : {}),
    ...(uname ? { uname: String(uname) } : {}),
  }
  // 原子写：写一半断了也不会留下半个 credential.json（那等于掉登录）
  writeFileAtomic(credPath(dataDir), JSON.stringify(obj, null, 2))
  return obj
}

/**
 * 凭据状态（**可以安全地对外暴露**：不含任何凭据内容）。
 *
 * ⚠️ 判据只说"有没有、什么时候存的、叫什么名"，从不回 SESSDATA。
 *    回执里漏一次 Cookie 就等于把它写进了对话历史和日志。
 */
export function credentialStatus(dataDir) {
  const p = credPath(dataDir)
  const c = loadCredential(dataDir)
  if (!c) {
    return {
      loggedIn: false,
      hint: '没登录。视频信息/播放地址免登录可用；字幕、搜索、评论要登录后才行。',
    }
  }
  let savedAt = c.savedAt || null
  if (!savedAt) {
    try { savedAt = statSync(p).mtime.toISOString() } catch { savedAt = null }
  }
  return {
    loggedIn: true,
    savedAt,
    ...(c.uname ? { uname: c.uname } : {}),
    ...(c.mid ? { mid: c.mid } : {}),
    // ⚠️ Cookie 里有几个关键字段，只说"齐不齐"，不说值
    hasSessData: /SESSDATA=/.test(c.cookie),
    hasBiliJct: /bili_jct=/.test(c.cookie),
  }
}
