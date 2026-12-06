// 维护提醒 —— 3.0 版。对应 2.0 的 `提醒.mjs`
//
// ⭐ 设计意图（用户 2026-10-07 定，3.0 照搬）：
//    把「该维护记忆了」这件事**挂到接口输出上** —— 我在调记忆库 ⇒ 说明我在干活 ⇒ 这时提醒才有意义。
//    不用改提示词、不破前缀缓存，提醒只在干活时冒出来，天然不吵。
//
// ⏱ 阈值按**小时**算（用户 2026-10-07 改：按天算等于永不触发）
// 🔄 **提醒过就重置倒计时**：所以每项记两个时间 ——「最后X」（我真做过）＋「最后X·提醒」（提醒过我）
//    判断用两者中较新的 ⇒ 不吵，但"真做过"的时间不丢。
import { readFileSync, writeFileSync, mkdirSync, existsSync } from 'node:fs'
import { join, dirname } from 'node:path'

const HOUR = 3600000
// 记忆库数据根：环境变量优先，默认 ~/dsh-data（不写死盘符）
const MEM3_HOME = process.env.DSH_DATA_HOME || join(process.env.USERPROFILE || process.env.HOME || '.', 'dsh-data')
const REC = process.env.MEM3_REMIND_REC || join(MEM3_HOME, '记忆库3.0', 'data', '.维护记录.json')

/** 到期规则（单位＝小时，改这里就行） */
export const RULES = [
  { key: '最后体检', label: '体检', how: '跑一次 /checkup', hours: 12 },
  { key: '最后投递', label: '投递', how: '有没有该记下来的东西？投一次', hours: 8 },
  { key: '最后整理', label: '整理', how: '合并同类／清理过期条目', hours: 72 },
]

const alertKey = (k) => k + '·提醒'

function toTime(s) {
  if (!s) return null
  const t = s.length === 10 ? new Date(s + 'T00:00:00') : new Date(s)
  return isNaN(t.getTime()) ? null : t
}
function showTime(s) {
  return !s ? '从没记过' : (s.length === 10 ? s : s.slice(0, 16).replace('T', ' '))
}

export function readRec() {
  try { return JSON.parse(readFileSync(REC, 'utf8')) } catch { return {} }
}

/** 记一笔（key 用 RULES 里的 key） */
export function touch(key, when) {
  const rec = readRec()
  rec[key] = when || new Date().toISOString()
  mkdirSync(dirname(REC), { recursive: true })
  writeFileSync(REC, JSON.stringify(rec, null, 2) + '\n', 'utf8')
  return rec[key]
}

/** 算出到期的项。判断基准＝「真做过」与「提醒过」中较新的那个 */
export function dueList(now = Date.now()) {
  const rec = readRec()
  const out = []
  for (const r of RULES) {
    const tDo = toTime(rec[r.key])
    const tAlert = toTime(rec[alertKey(r.key)])
    const base = Math.max(tDo ? tDo.getTime() : 0, tAlert ? tAlert.getTime() : 0)
    if (!base) { out.push({ ...r, last: null, over: null }); continue }
    const over = Math.floor((now - base) / HOUR)
    if (over > r.hours) out.push({ ...r, last: rec[r.key], alertAt: rec[alertKey(r.key)], over })
  }
  return out
}

/**
 * 提醒块 —— 挂到接口输出上用。
 * @param reset true（默认）= 提醒过就重置倒计时。只读查询想不打扰就传 false。
 */
export function remindText(scriptName = 'API', { reset = true } = {}) {
  const due = dueList()
  if (!due.length) return null
  const lines = [`⏰ 记忆维护提醒（来自 ${scriptName}）`]
  for (const d of due) {
    const when = d.last
      ? `上次做过 ${showTime(d.last)}（已过 ${d.over} 小时，线 ${d.hours} 小时）`
      : `从没记过（线 ${d.hours} 小时）`
    const again = d.alertAt ? `；上次提醒 ${showTime(d.alertAt)}` : ''
    lines.push(`  · ${d.label}：${when}${again} ⇒ ${d.how}`)
  }
  lines.push('  （提醒过就重新计时；不在干活时不会打扰）')
  if (reset) for (const d of due) touch(alertKey(d.key))
  return lines.join('\n')
}
