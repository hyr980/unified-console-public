// 称呼读取器（宿主侧共用）—— 与 backend/office/address.js **读同一个文件**
//
// ⚠️ 为什么不能直接 import 后端那个：
//    后端是 CommonJS、宿主插件是 ESM，而且**是两个独立进程**（后端由 supervisor 的壳拉起，
//    插件跑在 DSH 宿主里）。跨进程 import 不成立，只能约定"同一个文件"。
//
// 正本仍然只有一个：`<OFFICE_DATA_DIR>/address.json` 的 `{ "term": "..." }`。
//   后端读它、插件也读它 ⇒ 改一次两边同时变，不会出现"后端叫老大、插件叫用户"。
//
// 定位顺序（与 shared/env.mjs 的 OFFICE_DATA 同源）：
//   1. OFFICE_DATA_DIR  —— 后端进程的设置，插件进程里一般没有
//   2. <DATA_ROOT>/office —— 插件进程走这条（shared/env.mjs 的 OFFICE_DATA）
//   3. 仓库下 运行/数据   —— 无 CONSOLE_DATA_ROOT 时的老布局兜底
//
// 读不到/坏档/空值 ⇒ 「用户」，不抛错。称呼坏掉不该让插件起不来。

import { existsSync, readFileSync, statSync } from 'node:fs'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'

const DEFAULT_TERM = '用户'
const MAX_TERM_LEN = 16

const HERE = dirname(fileURLToPath(import.meta.url))
// ⚠️ 本文件在 <仓库根>/shared/ 下 ⇒ 仓库根就是它的上一级。
//    2026-12-05 实撞：原来写成 resolve(HERE,'..','..')，多退一层算成 D:\，
//    于是找不到 data\office\address.json，静默回落到默认「用户」——
//    而且所有显式设了 CONSOLE_DATA_ROOT 的测试都照常通过，完全看不出来。
const REPO_ROOT = resolve(HERE, '..')

function candidatePaths() {
  const list = []
  // ⭐ 正本位置统一从 CONSOLE_DATA_ROOT 推 —— 四个后端进程（office/memory/bili）都能拿到它。
  //    ⚠️ 2026-12-05 实测的坑：memory 进程只拿到 MEM3_DATA_DIR、**没有** OFFICE_DATA_DIR，
  //       若把它当第一优先，记忆库那边就永远读不到 office 里的那份 ⇒ 出现
  //       「办公室叫老大、记忆库叫用户」的错位。所以 dataRoot 这条必须排第一。
  const dataRoot = process.env.CONSOLE_DATA_ROOT
    ? resolve(process.env.CONSOLE_DATA_ROOT)
    : join(REPO_ROOT, 'data')
  list.push(join(dataRoot, 'office', 'address.json'))
  // 显式覆盖（测试/特殊部署用）优先级最高？不 —— 它是"指向别处"，放最前会盖掉正本；
  // 但显式配置本来就是想说"就用这个"，所以放最前是对的。顺序：显式 > 正本 > 老布局兜底。
  if (process.env.OFFICE_ADDRESS_CONFIG) list.unshift(resolve(process.env.OFFICE_ADDRESS_CONFIG))
  // office 进程自己那份等价路径（OFFICE_DATA_DIR 指的就是 dataRoot/office）
  if (process.env.OFFICE_DATA_DIR) list.push(resolve(process.env.OFFICE_DATA_DIR, 'address.json'))
  list.push(join(REPO_ROOT, '运行', '数据', 'address.json'))
  return list
}

function normalize(term) {
  if (typeof term !== 'string') return ''
  const t = term.trim()
  if (!t || t.length > MAX_TERM_LEN) return ''
  if (/[\r\n\t]/.test(t)) return ''
  return t
}

let cache = { term: DEFAULT_TERM, path: '', mtimeMs: 0, at: 0 }
const CACHE_MS = 2000 // 2 秒内不重复 stat：收尾提醒这种一次要拼接好几处的场景别打成 IO 热点

function pickFile() {
  for (const p of candidatePaths()) {
    try {
      if (existsSync(p)) return p
    } catch { /* 权限之类：当没有 */ }
  }
  return ''
}

export function addressLabel() {
  const now = Date.now()
  if (now - cache.at < CACHE_MS) return cache.term
  const file = pickFile()
  if (!file) {
    cache = { term: DEFAULT_TERM, path: '', mtimeMs: 0, at: now }
    return cache.term
  }
  try {
    const m = statSync(file).mtimeMs
    if (file === cache.path && m === cache.mtimeMs) {
      cache.at = now
      return cache.term
    }
    const obj = JSON.parse(readFileSync(file, 'utf8'))
    const term = normalize(obj && obj.term) || DEFAULT_TERM
    cache = { term, path: file, mtimeMs: m, at: now }
    return term
  } catch {
    // 坏档：这一轮先回默认，但也缓存 mtime 免得每次重试
    cache = { term: DEFAULT_TERM, path: file, mtimeMs: 0, at: now }
    return DEFAULT_TERM
  }
}

/** 文案里用 {user} 占位 */
export function addressTemplate(str) {
  if (typeof str !== 'string') return str
  return str.replace(/\{user\}/g, addressLabel())
}

export { DEFAULT_TERM, MAX_TERM_LEN }
