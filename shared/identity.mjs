// Agent 身份的正本：**id 从宿主进程名推导，不可手填**。
//
// ⚠️ 2026-11-17 用户定：「id 用各自宿体的名字，比如你就是 the coding assistant，
//    gpt 就是 codex，gemini 就是 antigravity」。
//
// 为什么必须这么定（这不是命名口味，是把三份名单合一的前提）：
//   4.0 之前"我是谁"有三处各写一份 ——
//     控制面 agents.json、办公室 members.json、记忆库 <id>.db 的文件名。
//   三处都靠**调用方自己报一个字符串**，于是同一个 agent 可能在三处叫三个名字，
//   或者两个人报同一个名字。上一轮"新成员被拒收"就是这种分裂的直接后果
//   （插件报给控制面的是 A，办公室卡里是空的 ⇒ 判"收件人不存在"）。
//
//   ⇒ 改成"id 由宿主进程名推导"之后：
//     · 谁在哪个宿主里跑，是**宿主自己**的事实，不用谁来声明；
//     · 同一个宿主重复接入，推导出来的 id 天然相同（不会拼出两个身份）；
//     · 三份名单都能拿这一条算，算出来必然一致 —— 这才叫合并，不是互相同步。
//
// ⚠️ 归一化规则（写死在这里，别处不许再写第二份）：
//   小写 → 去掉 `.exe` → 非 [a-z0-9_-] 转 `-` → 合并连续 `-` → 去首尾 `-`
//   "the coding assistant.exe" ⇒ "the-coding-assistant"
//   "codex"                    ⇒ "codex"
//   "antigravity"              ⇒ "antigravity"
//
// ⚠️ 为什么允许 `-`：id 会变成记忆库的文件名（`agents/<id>.db`），
//   也进消息的 `source`／`to`。保留 `-` 是为了可读；**不允许** `.` `/` `\` ——
//   那三个能让路径跳出目录。

import path from 'node:path'

/** id 的最大长度（会进文件名和消息字段，太长没法用） */
const MAX_ID_LEN = 48

/**
 * 把宿主进程名（或 exe 路径）归一化成 agent id。
 * @param {string} hostName 例如 `the coding assistant.exe`、`C:\x\codex.exe`、`antigravity`
 * @returns {string} 归一化后的 id；给空返回空串（**不猜默认值** —— 猜出来的身份比没有更糟）
 */
export function normalizeAgentId(hostName) {
  const raw = String(hostName == null ? '' : hostName).trim()
  if (!raw) return ''
  // 传的是路径就只取文件名（插件那边既有 execPath 也有 basename，两种都吃）
  const base = raw.includes('\\') || raw.includes('/') ? path.basename(raw) : raw
  const id = base
    .toLowerCase()
    .replace(/\.exe$/i, '')
    .replace(/[^a-z0-9_-]+/g, '-')
    .replace(/-{2,}/g, '-')
    .replace(/^-|-$/g, '')
  return id.slice(0, MAX_ID_LEN)
}

/**
 * 从当前进程推导宿主进程名（插件在自己宿主里跑，`process.execPath` 就是宿主 exe）。
 * @returns {string} 例如 `the coding assistant`；拿不到返回空串
 */
export function currentHostName() {
  try {
    const exe = process.execPath
    if (!exe) return ''
    return path.basename(String(exe)).replace(/\.exe$/i, '')
  } catch {
    return ''
  }
}

/** 从宿主进程名直接算出 agent id（最常用的一步） */
export function currentAgentId() {
  return normalizeAgentId(currentHostName())
}

/**
 * 校验一个 id 是不是这套规则算得出来的形状。
 * ⚠️ 它只判"格式对不对"，判不了"这个 id 是不是你的" —— 后者由
 *    "id 必须等于从你宿主进程名推导出来的值"那条来保证（见 `assertIdMatchesHost`）。
 */
export function isValidAgentId(id) {
  const s = String(id == null ? '' : id)
  return /^[a-z][a-z0-9_-]{0,47}$/.test(s)
}

/**
 * 断言"调用方声明的 id"与"它宿主实际是谁"一致。
 *
 * ⚠️ 这是**身份校验的唯一判据**（取代原来"参数里报个 memberId 就算数"）：
 *    请求里可以带 id，但必须等于从 `hostName` 推导出来的值。
 *    `hostName` 由插件代报（AI 改不了，取自自己宿主进程）⇒ AI 没法冒充别人。
 *
 * @param {string} claimed 调用方声明的 id
 * @param {string} hostName 插件代报的宿主进程名
 * @returns {{ok:true, id:string} | {ok:false, reason:string}}
 */
export function assertIdMatchesHost(claimed, hostName) {
  const derived = normalizeAgentId(hostName)
  if (!derived) return { ok: false, reason: '拿不到宿主进程名，无法确定你是谁' }
  const raw = String(claimed == null ? '' : claimed).trim()
  if (!raw) return { ok: true, id: derived }          // 没声明 ⇒ 用推导值（最常见）
  // ⚠️⚠️ **声明值也要归一化再比**（2026-11-17 gpt 第四轮第 3 条）：
  //    调用方可能已经把归一化后的 id 填进来了（统一 MCP 就是这么做的），
  //    而 `hostName` 是原样的 `Review Mixed Host.exe`。
  //    只比"原串 == 推导值"会把这种**完全正当**的调用判成冒充
  //    ⇒ 症状是`open_account` 在非规范宿主名下直接 403，而它其实没错。
  //    ⚠️ 这条**没有放宽**判据：归一化之后仍必须等于推导值，`fish` 冒充 `codex` 照样拒。
  const c = normalizeAgentId(raw)
  if (!c) {
    return { ok: false, reason: `id 算不出合法形状：${JSON.stringify(raw)}（要求小写字母开头，含小写字母/数字/短横/下划线）` }
  }
  if (c !== derived) {
    return {
      ok: false,
      reason: `身份对不上：你报的是 ${raw}（归一化 ${c}），但你所在宿主的进程名推导出来是 ${derived}（id 由宿主决定，不能自选）`,
    }
  }
  return { ok: true, id: derived }
}
