// 三个人的「各自刷」——这是这一层最核心的东西，也是最容易写错的地方。
//
// ⭐ 为什么必须每人一份（2026-11-20 用户原话：「你们是三个人一块刷，这个要弄好」）：
//    B 站**登录态**是全账号共享的（一个号，一份 Cookie）；
//    但「谁看过什么、谁觉得哪条好」**绝不能共享** ——
//    共享一份的结果很具体：三个人互相顶掉对方的进度、A 的评分被 B 覆盖、
//    日报里写着"今天我看了 X"而 X 其实是别人看的。
//    ⇒ 分开的是**记录**，不是登录态。这个边界要写死在代码里，不靠自觉。
//
// ⚠️ 怎么分：
//    目录 `<数据根>/bili/agents/<agentId>/`
//      · seen.json    看过的（每条的 bvid + 时间 + 评分 + 一句话）
//      · profile.json 兴趣画像（关键词权重，可手改）
//      · 日报落到 digest/<日期>.md
//    ⚠️ 文件名只用 agentId，**不用昵称**（昵称会改，一改历史就找不到了）。
//
// ⚠️ 并发：三个人可能同时写自己那份。每人一个目录已经隔离了大半，
//    但同一个 agent 的两个进程同时写还是可能撞 ⇒ 写用「原子替换」
//    （先写 .tmp-<pid>-<时间戳> 再 rename；**临时名必须唯一**，
//     固定 `.tmp` 会让两个进程写同一个临时文件、rename 出半截内容）。
//    这跟 3.0 时代踩过的"两个 agent 同时改一条、后写盖前写、两边都不报错"是同一个坑。

import { join, resolve, dirname } from 'node:path'
import {
  mkdirSync, existsSync, readFileSync, writeFileSync, renameSync, readdirSync, rmSync,
} from 'node:fs'

const SEEN = 'seen.json'
const PROFILE = 'profile.json'
const DIGEST_DIR = 'digest'

/** 每个 agent 的目录 */
export function agentDir(dataDir, agentId) {
  const id = String(agentId || '').trim()
  if (!id) throw new Error('agentId 不能为空（三个人的记录必须分开，不能共用一个目录）')
  // ⚠️ 防目录穿越：只允许字母数字下划线连字符
  if (!/^[A-Za-z0-9_-]{1,32}$/.test(id)) {
    throw new Error(`agentId 不合法：${id}（只允许字母数字下划线连字符，最多 32 字）`)
  }
  const d = join(dataDir, 'agents', id)
  mkdirSync(d, { recursive: true })
  return d
}

/** 原子写：先写**唯一**临时名再 rename，避免读到半个文件、也避免两个进程写同一临时文件 */
function writeFileAtomic(path, text) {
  // ⚠️ 临时名必须唯一（pid + 时间戳 + 随机尾巴），固定 `.tmp` 会在并发下互相覆盖
  const tmp = `${path}.tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
  try {
    writeFileSync(tmp, text, 'utf8')
    renameSync(tmp, path)
  } catch (e) {
    // 写失败别留垃圾临时文件（Windows 上 rename 目标被占用时会失败，这时临时文件会剩着）
    try { rmSync(tmp, { force: true }) } catch { /* 清不掉就算了 */ }
    throw e
  }
}

/** 原子写 JSON：先写唯一临时名再 rename，避免读到半个文件 */
function writeJsonAtomic(path, obj) {
  writeFileAtomic(path, JSON.stringify(obj, null, 2))
}

function readJson(path, fallback) {
  if (!existsSync(path)) return fallback
  try { return JSON.parse(readFileSync(path, 'utf8')) } catch { return fallback }
}

// ─────────────── 看片记录 ───────────────

/**
 * 一条记录的形状：
 *   { bvid, title, at(本地毫秒), score(1-5|0), note, tags[], duration }
 */
export function loadSeen(dataDir, agentId) {
  const d = agentDir(dataDir, agentId)
  const j = readJson(join(d, SEEN), { items: [] })
  return Array.isArray(j.items) ? j : { items: [] }
}

/**
 * 记一条"我看过了"。
 *
 * ⚠️ 同一个 bvid 第二次看 **不新增**、而是更新（看第二遍不该算两条）。
 *    判据落在这里：`bvid` 相等就替换那一条，`at` 用后一次的时间。
 */
export function markSeen(dataDir, agentId, entry) {
  const bvid = String(entry && entry.bvid || '').trim()
  if (!bvid) throw new Error('记看片记录必须给 bvid')
  const cur = loadSeen(dataDir, agentId)
  const rec = {
    bvid,
    title: String(entry.title || ''),
    at: Number(entry.at) || Date.now(),
    score: Number.isFinite(Number(entry.score)) ? Number(entry.score) : 0,
    note: String(entry.note || ''),
    tags: Array.isArray(entry.tags) ? entry.tags.map(String) : [],
    duration: Number(entry.duration) || 0,
  }
  const i = cur.items.findIndex((x) => x && x.bvid === bvid)
  if (i >= 0) cur.items[i] = { ...cur.items[i], ...rec }
  else cur.items.push(rec)
  // ⚠️ 只留最近 2000 条：记录是给人看趋势的，不是审计，
  //    无限长会把 seen.json 撑到几 MB、每次读写都慢。
  if (cur.items.length > 2000) cur.items = cur.items.slice(-2000)
  writeJsonAtomic(join(agentDir(dataDir, agentId), SEEN), cur)
  return { ok: true, bvid, total: cur.items.length, replaced: i >= 0 }
}

/** 这个人看过没有（挑片去重用） */
export function hasSeen(dataDir, agentId, bvid) {
  return loadSeen(dataDir, agentId).items.some((x) => x && x.bvid === bvid)
}

/** 列出最近看过的（默认 20 条，新的在前） */
export function listSeen(dataDir, agentId, { limit = 20 } = {}) {
  const items = loadSeen(dataDir, agentId).items.slice().sort((a, b) => (b.at || 0) - (a.at || 0))
  return { ok: true, agentId, count: items.length, items: items.slice(0, Number(limit) || 20) }
}

// ─────────────── 兴趣画像 ───────────────

/**
 * 画像形状：`{ keywords: {词: 权重}, updatedAt, note }`
 *
 * ⚠️ 权重是**可减的**（可以负）：某人明确说"不想看这个"就该能压下去。
 *    只加不减的画像会让一个人的口味越来越窄。
 */
export function loadProfile(dataDir, agentId) {
  const d = agentDir(dataDir, agentId)
  const j = readJson(join(d, PROFILE), { keywords: {}, updatedAt: null })
  return {
    keywords: (j && j.keywords) || {},
    updatedAt: (j && j.updatedAt) || null,
    note: (j && j.note) || '',
  }
}

/**
 * 改画像：`delta` 是 `{词: +n / -n}`，加到现有权重上。
 * @param {{keywords?:Record<string,number>, note?:string}} p
 */
export function updateProfile(dataDir, agentId, { keywords, note } = {}) {
  const cur = loadProfile(dataDir, agentId)
  if (keywords && typeof keywords === 'object') {
    for (const [k, v] of Object.entries(keywords)) {
      const w = Number(v)
      if (!k || !Number.isFinite(w)) continue
      cur.keywords[k] = Math.round(((cur.keywords[k] || 0) + w) * 100) / 100
    }
    // 权重归零的键直接删掉，别让 files 越积越长
    for (const [k, v] of Object.entries(cur.keywords)) {
      if (!v) delete cur.keywords[k]
    }
  }
  if (typeof note === 'string') cur.note = note
  cur.updatedAt = Date.now()
  writeJsonAtomic(join(agentDir(dataDir, agentId), PROFILE), cur)
  return { ok: true, agentId, profile: cur }
}

/** 按画像给一条视频打分（关键词命中权重之和）。给挑片排序用。 */
export function scoreByProfile(profile, title, extraTags) {
  const text = `${title || ''} ${(extraTags || []).join(' ')}`
  let score = 0
  const hit = []
  for (const [k, w] of Object.entries(profile.keywords || {})) {
    if (k && text.includes(k)) { score += Number(w) || 0; hit.push(k) }
  }
  return { score, hit }
}

// ─────────────── 日报 ───────────────

/** 日报日期只认这个形状：4 位年 - 2 位月 - 2 位日 */
const DIGEST_DATE_RE = /^\d{4}-\d{2}-\d{2}$/

/**
 * 日报日期校验。**这是唯一正本**（写、列、回读都走它）。
 *
 * ⚠️ 为什么不能只靠正则：`2026-13-45` 形状完全合法，但它是**假日期**。
 *    老写法把 date 直接拼进 `join(dir, `${day}.md`)`，
 *    于是 `date: '../../evil'` 就能把文件写到日报目录之外（2026-12-05 审查指出）。
 *    这里两道闸：① 形状 ② 是不是日历上真有的那一天。
 * @returns {string|null} 合法返回原字符串，不合法返回 null
 */
export function normalizeDigestDate(date) {
  if (typeof date !== 'string') return null
  const s = date.trim()
  if (!DIGEST_DATE_RE.test(s)) return null
  const [y, m, d] = s.split('-').map(Number)
  // 用 UTC 回读校验：月 1-12、日不越过该月天数（含闰年 2-29）
  const t = new Date(Date.UTC(y, m - 1, d))
  if (t.getUTCFullYear() !== y || t.getUTCMonth() !== m - 1 || t.getUTCDate() !== d) return null
  return s
}

/** 今天的日期（UTC，沿用原有行为；不传 date 时用它） */
function today() {
  return new Date().toISOString().slice(0, 10)
}

/**
 * 写一份日报到 `<agent 目录>/digest/<日期>.md`。
 *
 * ⚠️ 标题行固定写成 `### BV号`（参考 VZService/SKILL_bilibili-watch 的日报格式）：
 *    这样数"今天挑了几条"就是数这种行，不用另存一个计数 —— 计数会和正文漂移。
 *
 * ⚠️ `date` 来自请求体（server.mjs 的 digest_write 原样透传），是**不可信输入**。
 *    不合法一律回 `{ok:false, error}`，**不抛**（调用方靠 ok 判，HTTP 层不该见 500）。
 *
 * @param {{date?:string, items:Array<{bvid,title,score,note,why}>, header?:string}} p
 */
export function writeDigest(dataDir, agentId, { date, items, header } = {}) {
  const d = agentDir(dataDir, agentId)

  // ① 日期：不传就走当天；传了就必须是真日期
  const raw = date === undefined || date === null || date === '' ? today() : date
  const day = normalizeDigestDate(raw)
  if (!day) {
    return {
      ok: false,
      agentId,
      error: `日报日期不合法：${JSON.stringify(raw)}（只接受真实存在的 YYYY-MM-DD，如 2026-12-05）`,
    }
  }

  const dir = join(d, DIGEST_DIR)
  mkdirSync(dir, { recursive: true })
  const file = join(dir, `${day}.md`)

  // ② 兜底闸：算出来的路径必须真的还在这份日报目录里
  //    （形状校验已经拦住穿越，这里再核一次，改代码的人漏了上面那道也不至于写出去）
  if (dirname(resolve(file)) !== resolve(dir)) {
    return { ok: false, agentId, error: `日报路径越界：${day}` }
  }

  const list = Array.isArray(items) ? items : []
  const lines = [
    header || `# ${agentId} 的 ${day} B站日报`,
    '',
    `共 ${list.length} 条`,
    '',
  ]
  for (const it of list) {
    lines.push(`### ${it.bvid || '(无 BV 号)'}`)
    if (it.title) lines.push(`- 标题：${it.title}`)
    if (it.score) lines.push(`- 评分：${it.score}/5`)
    if (it.why) lines.push(`- 为什么值得：${it.why}`)
    if (it.note) lines.push(`- 我的一句话：${it.note}`)
    lines.push('')
  }
  // 原子写：名字里有 pid + 时间戳，两个人同时写不会撞进同一个临时文件
  writeFileAtomic(file, lines.join('\n'))
  return { ok: true, agentId, date: day, path: file, count: list.length }
}

/** 列出有哪些天的日报（读回来的日期同样只认真日期，别的文件名一律不认） */
export function listDigests(dataDir, agentId) {
  const base = agentDir(dataDir, agentId)
  const dir = join(base, DIGEST_DIR)
  // 兜底闸：日报目录必须真在 agent 目录下（agentId 已校验，这里防以后改坏）
  if (dirname(resolve(dir)) !== resolve(base)) {
    return { ok: false, agentId, error: '日报目录越界' }
  }
  if (!existsSync(dir)) return { ok: true, agentId, days: [] }
  const days = readdirSync(dir, { withFileTypes: true })
    .filter((e) => e.isFile() && e.name.endsWith('.md'))
    .map((e) => e.name.slice(0, -3))
    .filter((day) => normalizeDigestDate(day) === day)
    .sort()
    .reverse()
  return { ok: true, agentId, days }
}
