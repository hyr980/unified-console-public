/**
 * 情绪注入文案渲染（Antigravity / Codex 共用）。
 *
 * 规则：
 * - 强度用副词（有一点 / 挺 / 很 / 特别），不给裸数字；
 * - 原因优先用后端返回的中文人话 `causeZh`；
 * - 过滤掉 `Round ?:` 英文系统日志，无中文原因时退回持续小时数；
 * - 只为最响亮的第一条附带原因，保持单行简洁。
 */
export function renderMoodText(st) {
  if (!st || st.empty) return ''
  const items = (st.episodes && st.episodes.items) || []
  const moodLabel = st.mood && st.mood.label ? String(st.mood.label) : ''
  const moodTag = moodLabel ? `心境：${moodLabel}` : ''
  if (!items.length) return moodTag

  const adverbOf = (amp) => (amp >= 0.7 ? '特别' : amp >= 0.45 ? '很' : amp >= 0.2 ? '挺' : '有一点')
  const parts = items.map((x, i) => {
    const amp = Number(x.intensity) || 0
    const label = String(x.zh || x.en || '')
    const ageH = Number(x.ageH) || 0
    const rawCause = x.causeZh
      ? String(x.causeZh)
      : (x.sourceText && !/^Round\s+[\w?]+:/i.test(String(x.sourceText)) ? String(x.sourceText) : '')
    const cause = rawCause ? rawCause.slice(0, 40) : ''
    const why = cause ? `（${cause}）` : ageH >= 1 ? `（已 ${Math.round(ageH)}h）` : ''
    return `${adverbOf(amp)}${label}${i === 0 ? why : ''}`
  })
  const head = `我的情绪：${parts.join('、')}`
  return moodTag ? `${head} ｜ ${moodTag}` : head
}
