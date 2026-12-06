// 抖音模块的功能开关（对齐 backend/bili/lib/settings.mjs）
//
// 设计：
//   · 开关是全局一份（所有 Agent 共用本机同一个抖音号）。
//   · 默认策略：总开关 / 登录 / 只读调研 默认开启；
//     对外写入（投稿、发评论、回复评论）和 AI 分身 默认关闭，防止未确认误操作。
//   · 文件位置：`<DOUYIN_DATA_DIR>/config.json`

import { join } from 'node:path'
import { mkdirSync, readFileSync, writeFileSync, renameSync } from 'node:fs'

const CONFIG_FILE = 'config.json'

export const DEFAULTS = {
  // ⚠️⚠️ 2026-12-05 改（修复方案第 6 块「新配置默认关闭」）：
  //    原来是 true（默认全开）。方案明确要求「抖音现在仅隔离……新配置默认关闭」。
  //    ⚠️ 这**只影响新配置**（没有 config.json 时的默认值）：
  //       已有配置文件里写了 enabled:true 的照旧读它，不会被这个改动改写。
  enabled: false,
  login: true,
  read: true,
  write: false,
  avatar: false,
  updatedAt: null,
}

/** 唯一正本：前端设置页与 /api/config 返回共用这一份描述 */
export const SWITCHES = {
  enabled: { label: '抖音总开关', what: '关掉之后除 status / config 外全部不可用' },
  login: { label: '扫码登录', what: '发起扫码、轮询登录状态、退出登录' },
  read: { label: '只读调研', what: '搜索、查作品/评论/资料/历史、查登录状态与版本' },
  write: { label: '对外写入', what: '上传视频/封面、投稿发布、发表与回复评论（默认关闭防误发）' },
  avatar: { label: 'AI 分身', what: '管理抖音 AI 分身人设、音色、场景与自建代码部署（默认关闭）' },
}

function cfgPath(dataDir) {
  return join(dataDir, CONFIG_FILE)
}

export function loadDouyinConfig(dataDir) {
  try {
    const raw = readFileSync(cfgPath(dataDir), 'utf8')
    const j = JSON.parse(raw)
    if (!j || typeof j !== 'object' || Array.isArray(j)) return { ...DEFAULTS }
    const out = { ...DEFAULTS }
    for (const k of Object.keys(DEFAULTS)) {
      if (typeof j[k] === 'boolean') out[k] = j[k]
    }
    if (typeof j.updatedAt === 'string') out.updatedAt = j.updatedAt
    return out
  } catch {
    return { ...DEFAULTS }
  }
}

export function saveDouyinConfig(dataDir, patch = {}) {
  const unknown = Object.keys(patch).filter((k) => !(k in DEFAULTS) || k === 'updatedAt')
  if (unknown.length) {
    return { ok: false, error: `没有这些开关：${unknown.join(', ')}（有：${Object.keys(SWITCHES).join(', ')}）` }
  }
  const bad = Object.entries(patch).filter(([, v]) => typeof v !== 'boolean')
  if (bad.length) {
    return { ok: false, error: `这些值不是布尔：${bad.map(([k]) => k).join(', ')}（开关只能是 true/false）` }
  }

  const cur = loadDouyinConfig(dataDir)
  const next = { ...cur }
  const changed = []
  for (const [k, v] of Object.entries(patch)) {
    if (cur[k] !== v) changed.push(k)
    next[k] = v
  }
  next.updatedAt = new Date().toISOString()

  try {
    mkdirSync(dataDir, { recursive: true })
    const tmp = `${cfgPath(dataDir)}.tmp`
    writeFileSync(tmp, JSON.stringify(next, null, 2), 'utf8')
    renameSync(tmp, cfgPath(dataDir))
  } catch (e) {
    return { ok: false, error: `写不进去：${String(e?.message || e)}` }
  }
  return { ok: true, config: next, changed }
}

/**
 * 操作名 → 所属开关。唯一正本。
 * 新增 op 时必须在这里登记，未登记一律拒绝（默认收紧，不静默放行）。
 */
export const OP_SWITCH = {
  // 认证
  auth_status: 'read',
  auth_login_begin: 'login',
  auth_login_complete: 'login',
  auth_logout: 'login',

  // 搜索（只读）
  search_all: 'read',
  search_video: 'read',
  search_image_text: 'read',
  search_users: 'read',

  // 作品（只读）
  video_list: 'read',
  video_get: 'read',
  video_text: 'read',

  // 作品（写入）
  video_upload: 'write',
  video_upload_image: 'write',
  video_publish: 'write',

  // 评论（只读 / 写入）
  comment_list: 'read',
  comment_reply_list: 'read',
  comment_create: 'write',
  comment_reply: 'write',

  // 用户与历史（只读）
  user_profile: 'read',
  user_follower_count: 'read',
  user_likes: 'read',
  user_favorites: 'read',
  user_following: 'read',
  user_mutuals: 'read',
  history_video: 'read',
  history_live: 'read',
  history_comment: 'read',
  history_search: 'read',

  // AI 分身
  avatar_call: 'avatar',

  // CLI 自检
  cli_version: 'read',
  cli_check_update: 'read',
}

export function checkOpAllowed(dataDir, op) {
  const cfg = loadDouyinConfig(dataDir)
  if (!cfg.enabled) {
    return { ok: false, reason: '抖音模块总开关已关闭（enabled=false）', switchKey: 'enabled' }
  }
  const sw = OP_SWITCH[op]
  if (!sw) {
    return { ok: false, reason: `未登记的操作：${op}`, switchKey: 'unknown' }
  }
  if (!cfg[sw]) {
    const label = SWITCHES[sw]?.label || sw
    return {
      ok: false,
      reason: `抖音「${label}」开关已关闭（${sw}=false），请先经用户确认后在配置中开启`,
      switchKey: sw,
    }
  }
  return { ok: true, config: cfg }
}
