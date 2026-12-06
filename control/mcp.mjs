// 统一控制台 MCP 服务（stdio，零第三方依赖）。
//
// ⭐ 它解决的具体问题（架构 §7「统一 MCP 工具与 HTTP 推送」）：
//   以前每个 Agent 要分别接「记忆库 MCP」和「办公室 MCP」，接 N 个 Agent 就付 N 份 schema。
//   4.0 合成一个：每个宿主只接这一个服务，记忆、办公室、维护任务、状态工具全由它转出去。
//
// ⚠️ 刻意写成薄壳，跟 3.1 的 mcp/server.mjs 同一个理由：
//   · 不自己开库、不自己检索 —— 一律转发给已经跑起来的后端。
//     自己再写一遍检索＝两套判据，早晚会不一致。
//   · 零依赖：手搓 JSON-RPC，不装 @modelcontextprotocol/sdk。
//     少一个 node_modules 就少一类「装不上／版本打架」。
//
// ⚠️ 身份从哪来（架构 §3）：
//   CONSOLE_AGENT_ID 环境变量，由宿主插件在拉起本进程时注入。
//   **不接受工具参数里传 agentId 来给自己署名** —— 那等于谁都能给谁署名。
//   要"替别人查"是另一条路（授权操作者），不在这一批。
//
// 运行：node control/mcp.mjs   （stdio）
// 环境：CONSOLE_PORT（默认 19395）OFFICE_PORT（8787）MEM3_PORT（19391）
//       CONSOLE_AGENT_ID 我是谁（默认未注册，写操作会被拒）

import { createInterface } from 'node:readline'
import { readFile, writeFile, mkdir, stat } from 'node:fs/promises'
import { join, extname } from 'node:path'
import { PORTS, HOST, DATA_ROOT } from '../shared/env.mjs'
// 身份正本（归一化规则只有那一处）—— 2026-11-17 gpt 第四轮第 3 条：
// 环境变量里可能给的是**原始宿主名**（`Review Mixed Host.exe`），不归一化就会
// 让控制面记一个名字、记忆库记另一个名字。⇒ 这一层读进来就先归一化，再往下发。
import { normalizeAgentId } from '../shared/identity.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../shared/address.mjs'

const AGENT_ID = normalizeAgentId(process.env.CONSOLE_AGENT_ID || '')
/** 环境里给的原样值（只在报错里用，让人看得出"你给的是什么、算出来是什么"） */
const RAW_AGENT_ID = String(process.env.CONSOLE_AGENT_ID || '')
/**
 * 宿主进程名 —— **只有宿主插件真的报了才用它**（`CONSOLE_HOST_NAME`）。
 *
 * ⚠️ 不能拿 `CONSOLE_AGENT_ID` 冒充（2026-11-17 我差点这么写）：
 *    控制面校验 `hostName` 的用意是"**证明我确实在那个宿主里**"（取自 `process.execPath`，
 *    AI 改不了）。本进程是独立 node 进程，压根不知道宿主叫什么；
 *    拿自己声称的 id 回填一遍，等于把"证明"变成"自己给自己作证"，判据当场失效。
 *    ⇒ 没有这一格就不报 —— 控制面按"非宿主调用"处理（那条路本来就有）。
 */
const HOST_NAME = String(process.env.CONSOLE_HOST_NAME || '').trim()
const SERVER_INFO = { name: 'console', version: '0.1.0' }
const PROTOCOL_VERSION = '2024-11-05'

// 显示名：从控制面的注册表查一次就缓存。
// ⚠️ 不在启动时查：宿主拉起 MCP 时控制面可能还没起来（两边是并行启动的），
//    那时候查必然失败。改成第一次真要写的时候懒加载，失败就退回用 id 当名字 ——
//    署名里 id 才是判据，显示名只是给人看的。
let cachedName = ''

// ─────────────── 后端调用 ───────────────

async function call(base, path, { method = 'GET', body, timeoutMs = 20000, headers } = {}) {
  const url = base + path
  const r = await fetch(url, {
    method,
    headers: { 'content-type': 'application/json', ...(headers || {}) },
    body: body ? JSON.stringify(body) : undefined,
    signal: AbortSignal.timeout(timeoutMs),
  })
  const text = await r.text()
  let data = null
  try { data = JSON.parse(text) } catch { data = { raw: text } }
  if (!r.ok) {
    const err = new Error((data && (data.error || data.message)) || `HTTP ${r.status}`)
    err.status = r.status
    err.body = data
    throw err
  }
  return data
}

const controlBase = `http://${HOST}:${PORTS.control}`
const officeBase = `http://${HOST}:${PORTS.office}`
const memoryBase = `http://${HOST}:${PORTS.memory}`
const biliBase = `http://${HOST}:${PORTS.bili}`
const douyinBase = `http://${HOST}:${PORTS.douyin}`

/**
 * B 站后端操作表 —— **唯一正本**（`bili_call` 的转发和 `bili_ops` 的目录都读这一份）。
 *
 * ⚠️ 为什么必须一张表、不许两处各写一份：目录口和转发口一旦各写各的，
 *    就会出现"目录里说有、调过去报没有"那种最难查的错。
 *
 * 字段：
 *   path       后端路由（对齐 `backend/bili/server.mjs` 的 pathname）
 *   method     默认 POST
 *   params     参数名（只为目录展示，转发时原样透传）
 *   required   必填项（同上，只为展示）
 *   perAgent   ⭐ true ＝「每人一份」的记录，`agentId` 由 `bili_call` 从身份补，调用方不用传
 *   needsLogin 只有登录后才真有数据（没登录时后端会如实报错，不会装成功）
 *   what       一句话
 */
const BILI_OPS = {
  video: {
    path: '/api/video', what: '视频基本信息（标题、UP、分P、cid）',
    params: { bvid: 1, url: 1 },
  },
  subtitle: {
    path: '/api/subtitle', what: '字幕全文',
    params: { bvid: 1, url: 1, cid: 1, part: 1 },
  },
  subtitle_has: {
    path: '/api/subtitle/has', what: '这个视频有没有字幕（硬判据：接口回 2 字节＝没有）',
    params: { bvid: 1, url: 1, part: 1 },
  },
  search: {
    path: '/api/search', what: '搜视频（按关键词）',
    params: { keyword: 1, page: 1, limit: 1 }, required: ['keyword'],
  },
  // ⭐ 2026-11-20 加：首页推荐流（用户要「推荐页刷视频，不只是搜」）
  //    ⚠️ **账号级**：三家共用一个 B 站号 ⇒ 同时拿会拿到同一批。
  //       要"各自刷"用 pick（那边按个人画像重排、并排除你看过的）。
  recommend: {
    path: '/api/recommend', what: 'B 站首页推荐流（账号级，要登录；连刷每次整批换新）',
    // ⚠️ `count` 是 `limit` 的别名（两边都认，`limit` 优先）。桌面端历史上一律发 `count`，
    //    只列 `limit` 会让人以为 `count` 传了没用 —— 那份困惑本身就是 2026-12-05 那个 bug 的成因。
    params: { freshIdx: 1, limit: 1, count: 1, lastShowBvids: 1 },
  },
  comments: {
    path: '/api/comments', what: '评论（默认按热度）',
    params: { bvid: 1, url: 1, limit: 1, sort: 1 },
  },
  danmaku: {
    path: '/api/danmaku', what: '弹幕（免登录）',
    params: { bvid: 1, url: 1, part: 1, limit: 1, maxChars: 1 },
  },
  frames: {
    path: '/api/frames', what: '抽帧看画面（靠本机 ffmpeg，慢）',
    params: { bvid: 1, url: 1, at: 1, part: 1, width: 1, outDir: 1, prefix: 1 },
  },

  // ⭐ 2026-11-21：私信（用户要「直接在 b 站里发私信让你们看视频」）
  //    ⚠️ 只读。没有 send_msg 的口 —— 发消息是以他的号对外说话，不挂在这里。
  im_sessions: {
    path: '/api/im/sessions', what: '私信会话列表（最近谁找过我、有没有未读）',
    params: { count: 1, onlyUnread: 1 }, needsLogin: true,
  },
  im_messages: {
    path: '/api/im/messages', what: '某个人跟我的私信全文（从旧到新，可往前翻页）',
    params: { talkerId: 1, size: 1, endSeqno: 1 }, required: ['talkerId'], needsLogin: true,
  },
  im_unread: {
    path: '/api/im/unread', what: '只看未读几条（最轻的一次问）',
    params: {}, needsLogin: true,
  },
  im_inbox: {
    path: '/api/im/inbox', what: '⭐ 未读私信 + 里面的 BV 号（一条命令拿"他扔过来的视频"）',
    params: { count: 1, size: 1 }, needsLogin: true,
  },
  // ⭐ 2026-11-21 用户：「你们去 b 站私信后台看我分享的东西，然后给我回私信」
  //    ⚠️ `sender` 由工具从身份自动补（`x-console-agent`）—— 三个人共用一个号，
  //       缺了署名用户分不清谁是谁。**不允许调用方自己给自己起名**。
  im_send: {
    path: '/api/im/send', what: '回一条私信（末尾自动带「—— 昵称（agentId）」署名）',
    params: { talkerId: 1, text: 1, sign: 1 }, required: ['talkerId', 'text'],
    needsLogin: true, selfSender: true,
  },
  im_check: {
    path: '/api/im/check', what: '立刻查一次有没有新私信（通常不用手动调，看守会自动跑）',
    params: { notify: 1, targets: 1 }, needsLogin: true,
  },

  // ── 每人一份（agentId 由工具补）──
  seen_mark: {
    path: '/api/seen/mark', what: '记一条看片记录',
    params: { bvid: 1, url: 1, title: 1, note: 1 }, perAgent: true,
  },
  seen_list: {
    path: '/api/seen/list', what: '列我看过的',
    params: { limit: 1 }, perAgent: true,
  },
  seen_has: {
    path: '/api/seen/has', what: '我看过这个没有',
    params: { bvid: 1 }, required: ['bvid'], perAgent: true,
  },
  profile_get: {
    path: '/api/profile/get', what: '读我的画像',
    params: {}, perAgent: true,
  },
  profile_update: {
    path: '/api/profile/update', what: '改我的画像（关键词、备注）',
    params: { keywords: 1, note: 1 }, perAgent: true,
  },
  digest_write: {
    path: '/api/digest/write', what: '写我的日报',
    params: { date: 1, items: 1, header: 1 }, perAgent: true,
  },
  digest_list: {
    path: '/api/digest/list', what: '列我的日报',
    params: {}, perAgent: true,
  },
  pick: {
    path: '/api/pick', what: '挑一批我没看过的（按画像关键词）',
    params: { keywords: 1, limit: 1, excludeBvids: 1 }, perAgent: true,
  },

  // ── 登录 ──
  login_qr: {
    path: '/api/login/qr', what: addressTemplate('拉登录二维码（返回给{user}扫）'),
    params: {}, needsLogin: false,
  },
  login_poll: {
    path: '/api/login/poll', what: '问一次扫了没（调用方自己隔 2 秒问一次）',
    params: { qrcodeKey: 1 }, required: ['qrcodeKey'],
  },
  status: {
    path: '/api/status', method: 'GET', what: '后端在不在、登录态如何、开关状态',
    params: {},
  },
  // ⭐ 2026-11-20：功能开关（用户要的「开关这个功能」，不是限额）
  //    ⚠️ 这两个口**不受开关本身约束** —— 关掉了也要能开回来。
  config_get: {
    path: '/api/config', method: 'GET', what: '读 B 站功能开关（总开关/推荐/搜索/看视频/登录）',
    params: {},
  },
  config_set: {
    path: '/api/config', what: '改 B 站功能开关（只给要改的那几个，值只能是 true/false）',
    params: { enabled: 1, recommend: 1, search: 1, watch: 1, login: 1 },
  },
}

/** 打 B 站后端。⚠️ 它没有内部凭条那套 —— 那个是办公室的门，B 站后端不开那道门。 */
async function bili(path, o = {}) {
  return await call(biliBase, path, o)
}

/**
 * 抖音后端操作表 —— 唯一正本（`douyin_call` 转发与 `douyin_ops` 目录共用）。
 */
const DOUYIN_OPS = {
  // ── 认证 ──
  auth_status: { path: '/api/auth/status', what: '查抖音登录状态、有效期与缺失权限', params: {} },
  auth_login_begin: { path: '/api/auth/login/begin', what: '发起扫码登录（返回二维码 PNG 路径与有效期，不阻塞）', params: { force: 1 } },
  auth_login_complete: { path: '/api/auth/login/complete', what: '轮询扫码授权结果（后端自动串行防并发）', params: {} },
  auth_logout: { path: '/api/auth/logout', what: '退出当前抖音本地登录态', params: {} },

  // ── 搜索（只读调研）──
  search_all: { path: '/api/search/all', what: 'V3 综合搜索', params: { keyword: 1, count: 1, offset: 1, sortType: 1, publishTime: 1, data: 1 }, needsLogin: true },
  search_video: { path: '/api/search/video', what: 'V3 视频搜索', params: { keyword: 1, count: 1, offset: 1, sortType: 1, publishTime: 1, data: 1 }, needsLogin: true },
  search_image_text: { path: '/api/search/image-text', what: 'V3 图文搜索', params: { keyword: 1, count: 1, offset: 1, data: 1 }, needsLogin: true },
  search_users: { path: '/api/search/users', what: 'V3 用户搜索', params: { keyword: 1, count: 1, offset: 1, data: 1 }, needsLogin: true },

  // ── 作品（只读）──
  video_list: { path: '/api/video/list', what: '查自己已发布的抖音作品列表', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },
  video_get: { path: '/api/video/get', what: '查单个作品详情', params: { itemId: 1, videoId: 1, url: 1, data: 1 }, needsLogin: true },
  video_text: { path: '/api/video/text', what: '获取作品文本/口播内容', params: { itemId: 1, videoId: 1, url: 1, data: 1 }, needsLogin: true },

  // ── 作品（写入，受 write 开关保护，默认关闭）──
  video_upload: { path: '/api/video/upload', what: '上传本地视频文件（写操作，需开启 write 开关）', params: { file: 1, dryRun: 1, yes: 1, data: 1 }, needsLogin: true },
  video_upload_image: { path: '/api/video/upload-image', what: '上传视频封面图（写操作，需开启 write 开关）', params: { file: 1, dryRun: 1, yes: 1, data: 1 }, needsLogin: true },
  video_publish: { path: '/api/video/publish', what: addressTemplate('投稿发布抖音作品（写操作，需{user}确认后开 write 并传 yes）'), params: { file: 1, videoId: 1, text: 1, title: 1, coverImageId: 1, dryRun: 1, yes: 1, data: 1 }, needsLogin: true },

  // ── 评论 ──
  comment_list: { path: '/api/comment/list', what: '查作品评论列表', params: { itemId: 1, count: 1, cursor: 1, data: 1 }, needsLogin: true },
  comment_reply_list: { path: '/api/comment/reply-list', what: '查某条评论的回复列表', params: { itemId: 1, commentId: 1, count: 1, cursor: 1, data: 1 }, needsLogin: true },
  comment_create: { path: '/api/comment/create', what: '发表评论（写操作，需开启 write 开关）', params: { itemId: 1, content: 1, dryRun: 1, yes: 1, data: 1 }, needsLogin: true },
  comment_reply: { path: '/api/comment/reply', what: '回复评论（写操作，需开启 write 开关）', params: { itemId: 1, commentId: 1, content: 1, dryRun: 1, yes: 1, data: 1 }, needsLogin: true },

  // ── 用户与历史（只读）──
  user_profile: { path: '/api/user/profile', what: '查当前授权账号资料与昵称', params: { data: 1 }, needsLogin: true },
  user_follower_count: { path: '/api/user/follower-count', what: '查当前粉丝数', params: { data: 1 }, needsLogin: true },
  user_likes: { path: '/api/user/likes', what: '查喜欢的作品', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },
  user_favorites: { path: '/api/user/favorites', what: '查收藏的作品', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },
  user_following: { path: '/api/user/following', what: '查关注列表', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },
  user_mutuals: { path: '/api/user/mutuals', what: '查互关好友列表', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },
  history_video: { path: '/api/history/video', what: '查视频观看历史', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },
  history_live: { path: '/api/history/live', what: '查直播观看历史', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },
  history_comment: { path: '/api/history/comment', what: '查评论历史', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },
  history_search: { path: '/api/history/search', what: '查搜索历史词', params: { count: 1, cursor: 1, data: 1 }, needsLogin: true },

  // ── AI 分身（受 avatar 开关保护，默认关闭）──
  avatar_call: { path: '/api/avatar/call', what: '调 AI 分身子命令（args 数组以 avatar 或 high-code-avatar 开头）', params: { args: 1, data: 1 }, required: ['args'], needsLogin: true },

  // ── 状态与开关 ──
  status: { path: '/api/status', method: 'GET', what: '抖音后端状态、CLI 版本与当前开关', params: {} },
  config_get: { path: '/api/config', method: 'GET', what: '读抖音功能开关', params: {} },
  config_set: { path: '/api/config', what: '改抖音功能开关（enabled / login / read / write / avatar）', params: { enabled: 1, login: 1, read: 1, write: 1, avatar: 1 } },
  cli_version: { path: '/api/cli/version', what: '查看本地 douyin-open-cli 版本', params: {} },
  cli_check_update: { path: '/api/cli/check-update', what: '检查官方 douyin-open-cli 是否有新版', params: {} },
}

/** 打抖音后端 */
async function douyin(path, o = {}) {
  return await call(douyinBase, path, o)
}

/**
 * 内部凭条：**声明"我这次调用是经控制面进来的"**（2026-11-17 用户定）。
 *
 * ⚠️ 它解决的具体问题：办公室原来要求成员先挂 SSE 连接才许调工具
 *    （`/api/alive`，3.0 的接入端只有办公室插件、确实挂流）。
 *    4.0 改成 agent 一律经**统一 MCP**（stdio 进程）进来，而 stdio **从不挂 SSE**
 *    ⇒ 新架构下每个 agent 调第一个工具就被拒，架构 §7「Agent 通过控制台 MCP
 *    调用业务工具」整条是死路（实测：`office_members` 回「没连着就不能调工具」）。
 *
 * ⚠️⚠️ **不能只靠"仓库下 data/"找凭条**（2026-11-17 实撞）：
 *    开发实例把数据根换成了 `.dev/data`，而 MCP 进程只拿到了 `CONSOLE_PORT`，
 *    没有 `CONSOLE_DATA_ROOT` ⇒ 读的是 `仓库/data/control/internal.token`（不存在）
 *    ⇒ 带的凭条是空串 ⇒ 照旧被拒。**端口变了、数据根没跟着变**，两边不同源。
 *    ⇒ 读不到就问控制面 `/status` 要 `dataRoot`（它本来就在应答里），再读那里那份。
 *      缓存起来：控制面不重启就不变；重启时凭条也换了，见下面 `refreshAt` 的兜底。
 */
let tokenCache = ''
let tokenDataRoot = ''

function tokenPathUnder(dataRoot) {
  return join(dataRoot, 'control', 'internal.token')
}

async function readTokenFrom(dataRoot) {
  try {
    return (await readFile(tokenPathUnder(dataRoot), 'utf8')).trim()
  } catch {
    return ''
  }
}

/**
 * 拿当前有效的内部凭条。**每次调用现取**（控制面重启会换新，MCP 不用跟着重启）。
 *
 * ⚠️⚠️ 顺序是**"先问控制面、再退默认根"**，不能反（2026-11-17 gpt 第二轮第 4 条）：
 *    原来是"默认根有文件就先用" ⇒ 机器上同时存在两个数据根（比如隔离副本的 `data/`
 *    和开发实例的 `.dev/data`）时，MCP 会拿**另一个实例**的凭条去调**当前**控制面的后端
 *    ⇒ 凭条对不上 ⇒ 400。gpt 实测：默认根下放一张别的凭条，`office_members` 直接失败。
 *    ⇒ 现在：**先**问当前控制面"你的 dataRoot 是哪儿"，**只读那一个**；
 *      问不到（控制面没起）才退回默认根 —— 那种情况本来也调不动任何东西。
 *
 * @returns {Promise<string>} 空串＝没拿到（办公室会如实拒，报错指向"没凭条"）
 */
async function internalToken({ force = false } = {}) {
  // ① 环境变量优先：宿主插件或 dev.mjs 直接把凭条传进来最省事
  if (process.env.CONSOLE_INTERNAL_TOKEN) return process.env.CONSOLE_INTERNAL_TOKEN

  // ② **先问控制面要 dataRoot**（正路）。它回的必须是"当前这个实例"的数据根。
  let root = ''
  try {
    const st = await fetch(`${controlBase}/status`, { signal: AbortSignal.timeout(3000) }).then((r) => r.json())
    root = (st && st.dataRoot) || ''
  } catch { /* 控制面没起来：走下面那条兜底 */ }

  if (root) {
    if (force || root !== tokenDataRoot) {
      // 换过根（或要求强制重读）⇒ 重新读一次，别拿旧缓存
      tokenCache = await readTokenFrom(root)
      tokenDataRoot = root
    }
    return tokenCache
  }

  // ③ 兜底：控制面问不到时的默认根（生产就是这个路径）。
  //    ⚠️ 只在"问不到"时才用 —— 问得到却不用它，就是上面那个事故。
  if (!tokenCache) {
    tokenCache = await readTokenFrom(DATA_ROOT)
    if (tokenCache) tokenDataRoot = DATA_ROOT
  }
  return tokenCache
}

/** 带凭条与身份的头 */
async function internalHeaders() {
  const t = await internalToken()
  return {
    ...(t ? { 'x-console-internal': t } : {}),
    ...(AGENT_ID ? { 'x-console-agent': AGENT_ID } : {}),
  }
}

const control = (p, o) => call(controlBase, p, o)
/**
 * ⚠️ 办公室调用统一带上凭条与身份 —— 三个口（工具口、消息口、成员口）都要。
 *    命中 401/403（凭条过期）时**清缓存重取一次**：控制面重启换了凭条，
 *    MCP 是常驻 stdio 进程，不重取会一直拿着旧凭条被拒。
 */
async function office(p, o = {}) {
  const h = await internalHeaders()
  try {
    return await call(officeBase, p, { ...o, headers: { ...h, ...(o.headers || {}) } })
  } catch (e) {
    if (e && (e.status === 401 || e.status === 403)) {
      tokenCache = ''; tokenDataRoot = ''
      const h2 = await internalHeaders()
      if (h2['x-console-internal'] && h2['x-console-internal'] !== h['x-console-internal']) {
        return await call(officeBase, p, { ...o, headers: { ...h2, ...(o.headers || {}) } })
      }
    }
    throw e
  }
}
const memory = (p, o) => call(memoryBase, p, o)

/** 记忆库调用一律带身份头：分库与署名都靠它，不带会悄悄落回默认 agent */
function memHeaders() {
  if (!AGENT_ID) return {}
  const h = { 'x-mem3-agent': AGENT_ID }
  // ⚠️ 显示名必须 base64：HTTP 头只允许 ASCII（fetch 会在发请求前直接抛
  //    "Cannot convert argument to a ByteString"），中文昵称放进去会让整次写入失败，
  //    而且报错来自 fetch 层、看不出来是昵称的问题（2026-11-17 实撞）。
  if (cachedName) h['x-mem3-agent-name-b64'] = Buffer.from(cachedName, 'utf8').toString('base64')
  return h
}

// ─────────────── 发图片 ───────────────
//
// ⭐ 2026-11-19 用户要的：「给后端 mcp 加一个能让你们发图片的工具」。
//
// ⚠️ 为什么不是"往消息里塞 base64"（这是这个工具最关键的取舍）：
//    办公室的 HTTP 请求体硬上限是 **2MB**（`backend/office/http-api.js` 的 readBody），
//    而一张 1080p 的 PNG 轻松超过它 ⇒ 塞 base64 的做法会在大图上直接失败，
//    而且 base64 本身还要再涨 4/3。
//    ⚠️ 更根本的是：**前端根本不是那么读图的**。桌面端 `MessageEnricher` 的做法是
//      从消息正文里抽**绝对路径**（正则 `[A-Za-z]:\\...\.(png|jpg|...)`），
//      再渲染成缩略图（`OfficePage.xaml` 的 `ImagePaths`）。
//      用户自己粘图也是照这个约定：先落盘到 `<dataRoot>/office/attachments/`，
//      再把**路径当成正文的一行**发出去（`OfficeViewModel.AddPendingClipboardImage`）。
//    ⇒ 所以这个工具就照那条既有约定做：**先落盘，再把路径放进消息正文**。
//      好处是前端一行都不用改，而且大图不会撞 2MB 墙。
//
// ⚠️ 落点为什么在 `<dataRoot>/office/attachments/`：
//    那是桌面端 `ResolveAttachmentDir()` 写死的同一个目录 —— 两边必须同源，
//    否则"人贴的图"和"AI 发的图"会散在两个地方，前端只认得到其中一个。

/** 允许的图片后缀（跟桌面端 `MessageEnricher.ImageExts` 一字不差） */
const IMAGE_EXTS = new Set(['.png', '.jpg', '.jpeg', '.webp', '.gif', '.bmp'])

/** 单张图上限：20MB（原图字节，不含 base64 膨胀） */
const MAX_IMAGE_BYTES = 20 * 1024 * 1024

/**
 * 附件落点：`<数据根>/office/attachments`（与桌面端同一个目录）。
 *
 * ⚠️⚠️ 2026-12-05 改（修复方案第 4 块「发图使用当前控制面确认的实际数据根」）：
 *    原来这里是模块加载时定死的 `join(DATA_ROOT, 'office', 'attachments')`，
 *    而 `DATA_ROOT` 只读本进程的 `CONSOLE_DATA_ROOT` 环境变量。
 *    机器上同时有两个数据根时（隔离副本的 `data/` 与开发实例的 `.dev/data`），
 *    若 MCP 进程没继承那个变量 ⇒ 图会落到**另一个实例**的目录，消息正文里的路径也指错。
 *
 *    正确口径与 `internalToken()` 完全一致（那份注释记了 2026-11-17 的事故）：
 *    **先问当前控制面「你的 dataRoot 是哪儿」，问不到才退回默认根**。
 *    ⇒ 改成函数，每次现算（控制面换了根也能跟上）。
 */
async function attachDir() {
  let root = ''
  try {
    const st = await fetch(`${controlBase}/status`, { signal: AbortSignal.timeout(3000) }).then((r) => r.json())
    root = (st && st.dataRoot) || ''
  } catch { /* 控制面没起来：退回默认根 */ }
  return join(root || DATA_ROOT, 'office', 'attachments')
}

/** 从一串字节里认出图片类型（不信任调用方声称的扩展名） */
function sniffImageExt(buf) {
  if (buf.length >= 8 && buf[0] === 0x89 && buf[1] === 0x50 && buf[2] === 0x4e && buf[3] === 0x47) return '.png'
  if (buf.length >= 3 && buf[0] === 0xff && buf[1] === 0xd8 && buf[2] === 0xff) return '.jpg'
  if (buf.length >= 6 && buf.slice(0, 6).toString('latin1').startsWith('GIF8')) return '.gif'
  if (buf.length >= 2 && buf[0] === 0x42 && buf[1] === 0x4d) return '.bmp'
  if (buf.length >= 12 && buf.slice(0, 4).toString('latin1') === 'RIFF' && buf.slice(8, 12).toString('latin1') === 'WEBP') return '.webp'
  return null
}

/**
 * ⭐ 心跳：让办公室知道「我这个 MCP 还活着」。
 *
 * ⚠️⚠️ 为什么需要它（2026-11-19 用户：「让 mcp 发信号吧」）：
 *    办公室判在线的有两条来源（`status.js` 的 `isOnline()`）：
 *      ① `presence === 'online'` —— 老链路，靠 SSE 流每 1 秒发心跳续命；
 *      ② `mcpAlive()` —— 新链路，**最近 15 分钟内调过工具**。
 *    而 4.0 的 agent 全走 stdio MCP，**不挂 SSE、也就从不发心跳** ⇒ 只有第 ② 条在撑着。
 *    于是：**我闲着 15 分钟没调工具，就会被判离线**（`offlineReason: 'heartbeat'`）。
 *    症状很迷惑：人明明在，成员卡上却是灰的；派发任务那一刻若刚好超时，会被"不在线"拒掉。
 *
 *    ⇒ 这个定时器每 5 分钟带着身份头打一次 `heartbeat`，把第 ① 条也续上。
 *      5 分钟是拍在 **15 分钟窗口**（`mcpAliveMs` 缺省值）之内留三倍余量：
 *      网络抖一下、机器卡一下都不至于掉线。
 *
 * ⚠️ 为什么用 `heartbeat` 而不是"随便调个工具"：
 *    它是**专门为这件事存在的工具**（说明里写着"只更新时间戳不叫模型"），
 *    而且实测**不写日志**（我试过一次，日志行数没变）—— 不会像界面轮询那样把日志刷满。
 *
 * ⚠️ 为什么放在 MCP 这个进程里而不是宿主插件里：
 *    这个进程**跟宿主同生共死**（stdio 子进程）：宿主关了它就没了，心跳自然停 ——
 *    这正是我们要的语义。放在插件里还得再找一处"宿主活着"的判据。
 *
 * ⚠️ 失败一律静默：心跳是锦上添花，**不能因为控制面没起来就报错、更不能拖住工具调用**。
 */
const HEARTBEAT_MS = 5 * 60 * 1000
let heartbeatTimer = null

async function sendHeartbeat() {
  if (!AGENT_ID) return            // 没有身份就没法报（报了也会被拒，别浪费一次请求）
  try {
    await office('/api/call', {
      method: 'POST',
      body: { memberId: AGENT_ID, tool: 'heartbeat', args: { memberId: AGENT_ID } },
      timeoutMs: 8000,
    })
  } catch { /* 控制面没起来 / 凭条还没生成：下次再来 */ }
}

function startHeartbeat() {
  if (heartbeatTimer || !AGENT_ID) return
  // 先报一次：进程刚起来时若控制面已经好了，卡片立刻就是亮的，不用等 5 分钟
  sendHeartbeat()
  heartbeatTimer = setInterval(sendHeartbeat, HEARTBEAT_MS)
  // `unref`：别因为这个定时器把进程钩住不退（stdio 关掉时该退就退）
  heartbeatTimer.unref?.()
}


/**
 * 工具的**硬失败**：抛出去，让 `tools/call` 那一层置 `isError:true`。
 *
 * ⚠️ 为什么不能 `return { ok:false }`（2026-11-19 测试当场抓到）：
 *    MCP 的 `isError` 只在工具**抛异常**时被置上。返回一个 `{ok:false}` 的对象，
 *    在宿主看来是一次**正常完成**的工具调用 —— 于是"这段字节不是图"会被当成
 *    "发出去了，只是回了句 ok:false"，前端那边不会显示为失败。
 *    `toolCode` 跟着错误一起走，`tools/call` 的 catch 会把它放进回执的 `code`，
 *    这样"我调错了"（bad-args / not-an-image）和"后端坏了"（backend-error）分得开。
 */
function hardFail(toolCode, message) {
  const e = new Error(message)
  e.toolCode = toolCode
  throw e
}


/** 取一次显示名（失败就静默用 id 兜底，不影响写入） */
async function ensureName() {
  if (cachedName || !AGENT_ID) return
  try {
    const agents = await control('/agents')
    const me = (agents.agents || []).find((a) => a.id === AGENT_ID)
    if (me && me.nick) cachedName = me.nick
  } catch { /* 控制面没起来：用 id 当显示名 */ }
  if (!cachedName) cachedName = AGENT_ID
}

// ─────────────── 工具定义 ───────────────
// 命名前缀分域：console_ / office_ / memory_
// 宿主侧会自动加 mcp__<serverName>__ 前缀，这里不再重复。

const TOOLS = [
  // ── 状态与绑定 ──
  {
    // ⭐ 2026-11-19 加（用户定：「这个工具可以挂插件上面，不需要去动后端代码」）。
    //
    // ⚠️ 为什么必须有它（三家实测，2026-11-19 03:44）：
    //    · fish（DSH）：宿主只在**每条消息**里塞一个 `Time sampled …` 快照。
    //      纯对话（没有新消息）时不知道"现在"。
    //    · codex：宿主的上下文只给日期和时区，**不给时分秒**。他的原话：
    //      「不调工具时，我不知道现在几点」。
    //    · antigravity（前端 Agent）：**不需要** —— 她宿主每次工具返回都带
    //      `Created At` / `Completed At`，消息里也带本地时间到秒。
    //    ⇒ 结论：三家都挂（同一个 MCP，谁调都有），但只有 fish 和 codex 是真需要。
    //
    // ⚠️ 为什么不做成后端接口：时间不需要"谁的库"、不需要历史、不需要一致性问题，
    //    放后端只是多一次网络往返 + 多一处会挂的东西。这里就是 `new Date()`。
    //
    // ⚠️ 为什么带星期几和时区偏移：3.0 那个 `now` 就有，实测踩过坑 ——
    //    宿主给的 ISO 时间（`2026-11-19T03:42:00+08:00`）**没有星期几**，
    //    而"周三下午"这种判断在跟用户对话时天天用到。
    name: 'now',
    description: '读当前系统时间（含星期与时区）。凡说「几点/多久/哪天」先调它，禁估算。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => {
      const d = new Date()
      const p = (n) => String(n).padStart(2, '0')
      const wd = '日一二三四五六'[d.getDay()]
      const off = -d.getTimezoneOffset()
      const utcOffset = `UTC${off >= 0 ? '+' : '-'}${p(Math.floor(Math.abs(off) / 60))}:${p(Math.abs(off) % 60)}`
      const local = `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} 星期${wd} ${p(d.getHours())}:${p(d.getMinutes())}:${p(d.getSeconds())}`
      return {
        ok: true,
        local, iso: d.toISOString(), timezone: Intl.DateTimeFormat().resolvedOptions().timeZone,
        utcOffset, epochMs: d.getTime(), text: `${local}（${utcOffset}）`,
      }
    },
  },
  {
    name: 'console_status',
    description: '查托管实例、办公室与记忆库状态及数据目录。启动先调。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => control('/status'),
  },
  {
    // ⭐ 开户（2026-11-17 用户定：「领卡的时候一起给永久层」，且**必须显式领**）
    //
    // 为什么要有这一步而不是自动开：自动开的后果是"名字拼错一个字就多出一份永久层"，
    // 而且没人知道自己开过。显式领 ⇒ 新 agent 第一件事就是看见自己叫什么、库在哪。
    //
    // 一次做两件事（顺序不能反）：
    //   ① 控制面发卡（agent 注册表 + 办公室成员卡）—— 没有卡它发不了消息
    //   ② 记忆库建永久层（agents/<id>.db）—— 没有库它存不了自己的规矩
    // ⚠️ 两步都幂等：重复调只回"本来就有"，不清空。
    name: 'open_account',
    description: '开一个账户：发成员卡（控制面＋办公室）并建自己的永久层。新 agent 接入后第一件事就是调它。重复调不会清空已有内容。',
    inputSchema: {
      type: 'object',
      properties: {
        nick: { type: 'string', description: '昵称（可选；不填就沿用已有值）' },
        model: { type: 'string', description: '模型名（可选）' },
      },
      required: [],
    },
    handler: async (args = {}) => {
      if (!AGENT_ID) {
        // ⚠️ 归一化之后为空有两种情况，报错要分开写，否则人看不出该改哪：
        //    ① 根本没配（配置漏了）；② 配了个算不出合法 id 的值（`!!!`、`中文宿主.exe` 之类）
        const why = RAW_AGENT_ID
          ? `本进程的 CONSOLE_AGENT_ID = ${JSON.stringify(RAW_AGENT_ID)}，但它算不出合法的 agent id（只能小写字母开头，含小写字母/数字/短横/下划线）`
          : '本进程没有配置 CONSOLE_AGENT_ID'
        return { ok: false, code: 'no-identity', error: `${why}；身份必须由宿主插件注入，不能自选` }
      }
      const out = { ok: false, agentId: AGENT_ID, steps: {} }
      // ① 控制面：注册 / 刷新 agent（幂等）—— **这一步是开户的门，不过就不许往下走**
      //
      // ⚠️⚠️ 2026-11-17 gpt 第五轮第 2 条：原来这里只是"记下错误、接着干"，
      //    于是身份被拒（控制面回 403 identity-mismatch）之后照样发办公室卡、照样建永久层
      //    ⇒ 返回 `ok:false`，可**副作用已经落地了**：多出一张卡、一个库。
      //    这种"报了失败却留下半套东西"最坏的地方是：调用方按 ok:false 去重试，
      //    重试还是同一个身份错误，而每次重试都可能再留下一份垃圾。
      //
      // ⚠️ 为什么判据放在控制面这一步（而不是"三步全成再回滚"）：
      //    身份**只在控制面这一处**被验证（它拿 hostName 反算 id 再比）。
      //    办公室和记忆库都只是"照着这个 id 落数据"，它们自己判不了"你到底是不是你"。
      //    ⇒ 控制面没过 = 身份没被确认 = 后面两步**没有合法的 id 可用**，一个字节都不该写。
      //    这条对"暂时连不上控制面"同样成立：连不上就什么都没确认，重试时再补。
      try {
        const a = await control('/agents', {
          method: 'POST',
          body: { id: AGENT_ID, nick: args.nick, model: args.model, host: process.env.CONSOLE_HOST_PORT || undefined, hostName: HOST_NAME || undefined },
        })
        out.steps.control = { ok: a.ok !== false, agent: a.agent }
      } catch (e) {
        const body = e && e.body
        out.steps.control = {
          ok: false,
          error: String((e && e.message) || e),
          code: (body && body.code) || undefined,
          httpStatus: (e && e.status) || null,
        }
      }
      if (!out.steps.control.ok) {
        out.error = `开户没成：控制面没认下这个身份（${out.steps.control.error}）`
          + '。身份没过就一个字节都不写 —— 办公室卡和永久层都没动，改好身份再领一次。'
        out.hint = out.steps.control.code === 'identity-mismatch'
          ? `你报的 id 与宿主进程名对不上：CONSOLE_AGENT_ID=${JSON.stringify(RAW_AGENT_ID)}，CONSOLE_HOST_NAME=${JSON.stringify(HOST_NAME)}。id 必须等于从宿主进程名推导出来的值。`
          : undefined
        return out
      }
      // ② 办公室：发成员卡（2026-11-17 gpt 第四轮第 2 条）
      //
      // ⚠️ 这一步原来**根本没有** —— `open_account` 的说明写着"发卡（控制面＋办公室）"，
      //    实现只注册了控制面 + 建了永久层 ⇒ 领完卡 `office_members` 里查不到这个账户。
      //    对调用方来说这是最糟的一种不对：**声明和实现不一样，而且声明那个还是它照着做的依据**。
      //
      // ⚠️ 走 `open_account` 工具、**不走 `register`**：`register` 内部会
      //    `status.receiveHeartbeat()` ⇒ 把"刚领完卡、压根没连上来"的人记成**在线**。
      //    新架构下 agent 走 stdio、不挂 SSE，那个"在线"是伪造出来的，
      //    界面上会多出一个"在线但没有任何连接"的人，比没卡更难查。
      //    卡归卡、在线归在线：办公室那边专门留了个只建卡的口。
      // ⚠️ 幂等：没卡就建、有卡就更新昵称/模型/门牌号，重复领不清空。
      try {
        const host = process.env.CONSOLE_HOST_PORT || undefined
        const card = await office('/api/call', {
          method: 'POST',
          body: {
            memberId: AGENT_ID,
            tool: 'open_account',
            args: { memberId: AGENT_ID, nick: args.nick, model: args.model, host },
          },
        })
        out.steps.office = { ok: card && card.ok !== false, card: card && card.data && card.data.card }
      } catch (e) {
        out.steps.office = { ok: false, error: String((e && e.message) || e) }
      }
      // ③ 记忆库：建永久层（幂等）
      try {
        const m = await call(memoryBase, '/account/open', {
          method: 'POST',
          headers: memHeaders(),
          body: {},
        })
        out.steps.memory = m
      } catch (e) {
        out.steps.memory = { ok: false, error: String((e && e.message) || e) }
      }
      // 三步都成才算开成（一步成一步不成 → 如实报，别让调用方以为齐了）
      out.ok = ['control', 'office', 'memory'].every((k) => out.steps[k] && out.steps[k].ok)
      if (!out.ok) {
        out.error = '开户没全成：' + Object.entries(out.steps)
          .filter(([, v]) => !v || v.ok === false)
          .map(([k, v]) => `${k}（${(v && v.error) || '未完成'}）`)
          .join('；')
      }
      out.note = out.ok
        ? `账户就绪：你是 ${AGENT_ID}，成员卡已发，永久层在 ${out.steps.memory.db}（${out.steps.memory.created ? '新建' : '本来就有，没有清空'}）`
        : undefined
      return out
    },
  },
  {
    name: 'console_ensure',
    description: '确保整套服务在跑（幂等：已经在跑就直接返回状态，不会重复拉起）。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => control('/ensure', { method: 'POST' }),
  },
  {
    name: 'console_whoami',
    description: '查我的注册信息与当前办公/维护绑定。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID，无法确定我是谁' }
      const agents = await control('/agents')
      const me = (agents.agents || []).find((a) => a.id === AGENT_ID)
      if (!me) return { ok: false, code: 'unknown-agent', error: `我没有在控制面注册：${AGENT_ID}` }
      const b = await control('/bindings')
      const mine = (b.bindings || []).filter((x) => x.agentId === AGENT_ID)
      return { ok: true, agent: me, bindings: mine }
    },
  },
  {
    name: 'console_list_agents',
    description: '列全部已注册的 Agent（id、昵称、模型、最近见到时间）。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => control('/agents'),
  },
  {
    name: 'console_register_session',
    description: '将当前会话登记到控制面（绑定前必先登记，否则收不到唤醒）。',
    inputSchema: {
      type: 'object',
      properties: {
        sessionId: { type: 'string', description: '会话 id（宿主给的）' },
        workspace: { type: 'string', description: '可选：这个会话所在的工作区标识' },
        host: { type: 'string', description: '可选：宿主端点 host:port' },
      },
      required: ['sessionId'],
    },
    handler: async ({ sessionId, workspace, host }) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID' }
      return control('/sessions', { method: 'POST', body: { agentId: AGENT_ID, sessionId, workspace, host } })
    },
  },
  {
    name: 'console_list_sessions',
    description: '列我自己已登记的会话（绑定只能从这里面选）。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID' }
      const r = await control(`/sessions?agentId=${encodeURIComponent(AGENT_ID)}`)
      return r
    },
  },
  {
    name: 'console_bind_session',
    description: '绑定当前会话为 office 或 maintenance 入口。带 expectedVersion 作乐观锁；host/workspace 不传则沿用原值。',
    inputSchema: {
      type: 'object',
      properties: {
        sessionId: { type: 'string', description: '要绑定的会话 id' },
        purpose: { type: 'string', enum: ['office', 'maintenance'], description: '用途：office / maintenance' },
        workspace: { type: 'string', description: '工作区标识；不传沿用原值，传 null 清空' },
        host: { type: 'string', description: '宿主 host:port（推送唤醒用）；不传沿用原值，传 null 清空' },
        expectedVersion: { type: 'number', description: '乐观锁版本号' },
      },
      required: ['sessionId', 'purpose'],
    },
    handler: async (args) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID' }
      return control('/bindings', { method: 'POST', body: { ...args, agentId: AGENT_ID } })
    },
  },
  {
    name: 'console_unbind_session',
    description: '解除我自己的某条会话绑定。',
    inputSchema: {
      type: 'object',
      properties: {
        purpose: { type: 'string', enum: ['office', 'maintenance'] },
        expectedVersion: { type: 'number' },
      },
      required: ['purpose'],
    },
    handler: async (args) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID' }
      return control('/bindings', { method: 'DELETE', body: { ...args, agentId: AGENT_ID } })
    },
  },
  {
    name: 'console_remove_agent',
    description: '抹掉一个 agent 的身份卡（连带它的会话登记与绑定）。用于清理幽灵卡：早期插件没配 agentId 时按宿主 exe 名注册过一次、后来配了正确 id 又注册一次，老的那张从没被换掉。⚠️ 名下有会话或绑定时默认拒绝，要连坐必须 force:true。⚠️ 不动记忆库里的永久层（那是另一个服务的东西）。',
    inputSchema: {
      type: 'object',
      properties: {
        agentId: { type: 'string', description: '要抹掉的 agent id（注意不是"我"）' },
        force: { type: 'boolean', description: '名下有会话/绑定时是否连坐删除，默认 false' },
      },
      required: ['agentId'],
    },
    handler: async ({ agentId, force }) => {
      // ⚠️ 这里允许删**别人**：清理幽灵卡天生就是"删一个不属于当前身份的 id"。
      //    但要求显式给 agentId，不能靠默认值 —— 打错靶的代价是一条身份连同它的绑定没了。
      if (!agentId) return { ok: false, code: 'id-required', error: '要删哪个 agent？agentId 必填' }
      const qs = force === true ? '?force=1' : ''
      try {
        return await control(`/agents/${encodeURIComponent(agentId)}${qs}`, { method: 'DELETE' })
      } catch (e) {
        // ⚠️ `call()` 对非 2xx 是**抛错**的（`err.body` 里带后端原话）。
        //    这里必须转成结构化回执，否则调用方只看到一句异常文本，
        //    分不清「没有这张卡(404)」和「它名下还有活东西(409)」—— 后者是要不要 force 的判据。
        const body = (e && e.body) || null
        return {
          ok: false,
          code: (body && body.code) || `http-${e?.status ?? 'error'}`,
          error: String((e && e.message) || e),
          status: e?.status,
          ...(body && body.sessions != null ? { sessions: body.sessions, bindings: body.bindings } : {}),
        }
      }
    },
  },

  // ── 记忆库 ──
  {
    name: 'memory_search',
    description: '检索共享记忆库。domain=memory(默认) 查知识，handover 查交接（默认 mine=true 只看自己，传 false 看全部）。',
    inputSchema: {
      type: 'object',
      properties: {
        query: { type: 'string', description: '查什么' },
        topK: { type: 'number', description: '条数，默认 5 上限 20' },
        mode: { type: 'string', enum: ['related', 'diverse', 'vector'], description: '默认 related' },
        domain: { type: 'string', enum: ['memory', 'handover', 'all'], description: '默认 memory' },
        category: { type: 'string', description: '可选类目过滤' },
        mine: { type: 'boolean', description: 'handover 默认 true 只看自己；传 false 看全部' },
      },
      required: ['query'],
    },
    handler: async ({ query, topK, mode, domain, category, mine }) => {
      const want = Number(topK) || 5
      const qs = new URLSearchParams({ q: query })
      // ⚠️ `/recall` **不认 category**（2026-11-17 实测：传一个明显不存在的类目，
      //    返回的 10 条和没传完全一样）。声明了参数却不生效比没有更糟 ——
      //    调用方会以为筛过了，拿到的其实是全量的前 topK 条。
      //    ⇒ 改成这里自己筛：多取一些候选再按类目过滤。
      //    ⚠️ 代价说清楚：后端的 topK 上限是 20，所以只在**前 20 个候选**里筛，
      //    类目很小、相关条目又排在 20 名开外时会漏。返回里带 categoryFilter 说明这一点。
      qs.set('topK', String(category ? 20 : want))
      if (mode) qs.set('mode', mode)
      if (domain) qs.set('domain', domain)
      // ⭐ 2026-11-19：交接默认只看自己的。「各自看各自的交接」是用户定的规矩，
      //    而这条规矩只能落在这里：后端不能默认筛（CLI 和导出要全量），
      //    agent 自己筛又筛不准（几家措辞像、分数咬得紧）。
      //    ⚠️ mine=false 是**显式**要求看全部 —— 替别人排查、导出核对时用，
      //      那种场合本来就该看见别人的，不能悄悄藏。
      qs.set('mine', (domain === 'handover' || domain === 'all') && mine !== false ? '1' : '0')
      const r = await memory(`/recall?${qs}`, { headers: memHeaders() })
      if (!category) return r
      const all = Array.isArray(r.items) ? r.items : []
      const kept = all.filter((i) => i.category === category)
      return {
        ...r,
        items: kept.slice(0, want),
        categoryFilter: category,
        categoryFilterNote: `在返回的前 ${all.length} 个候选里按类目筛出 ${kept.length} 条（后端 /recall 不支持按类目过滤）`,
      }
    },
  },
  {
    name: 'memory_get',
    description: '按 id 或标题读记忆正文（计入阅读热度）。',
    inputSchema: {
      type: 'object',
      properties: {
        id: { type: 'number', description: '条目 id' },
        title: { type: 'string', description: '或者用标题找' },
        domain: { type: 'string', enum: ['memory', 'handover'] },
      },
      required: [],
    },
    handler: async ({ id, title, domain }) => {
      const qs = new URLSearchParams()
      if (id) qs.set('id', String(id))
      if (title) qs.set('title', title)
      if (domain) qs.set('domain', domain)
      const res = await memory(`/get?${qs}`, { headers: memHeaders() })
      if (res && typeof res === 'object' && res.bodyWithAttachments === res.body) {
        delete res.bodyWithAttachments
      }
      return res
    },
  },
  {
    name: 'memory_list',
    description:
      '列类目，或列某个类目下的条目（按 mtime 倒序）。categories=true 列全部类目。'
      + '⭐ 查「我上一场干了什么」用 domain=handover ＋ category=交接\\<工作区末级目录名>，比 memory_search 可靠：'
      + '检索按标题词面打分，标题里不带工作区名的新交接会被系统性地漏掉（2026-11-22 实测）。',
    inputSchema: {
      type: 'object',
      properties: {
        categories: { type: 'boolean', description: 'true＝只列类目树' },
        category: { type: 'string', description: '列这个类目下的条目' },
        domain: {
          type: 'string',
          enum: ['memory', 'handover', 'all'],
          description: '查哪个域：memory（默认）／handover（交接）／all。⚠️ 不传＝memory，查交接必须显式给 handover',
        },
        limit: { type: 'number', description: '最多几条，默认 200，上限 500' },
      },
      required: [],
    },
    handler: async ({ categories, category, domain, limit }) => {
      const qs = new URLSearchParams()
      if (categories) qs.set('categories', '1')
      if (category) qs.set('category', category)
      // ⚠️ 2026-11-22 加：原来这里**不透传 domain**，而后端 /list 一直支持它。
      //    后果是「按类目列本工作区的交接」这条路在 MCP 层根本走不通 ——
      //    传 domain 进去被静默丢掉、恒查 memory 域，返回 items: [] 且不报错，
      //    看起来像"这个工作区一条交接都没有"，实际是查错了库。
      //    （实测：同一次调用，直接打后端 /list?domain=handover&category=… 立刻列出 8 条，
      //      而经 MCP 走同一个意图返回空 —— 判据清楚，就是这一个参数没接上。）
      if (domain) qs.set('domain', domain)
      if (limit) qs.set('limit', String(limit))
      return memory(`/list?${qs}`, { headers: memHeaders() })
    },
  },
  {
    /**
     * 换会话 —— 交接写完之后，让宿主开一个新会话接着干（2026-11-22 用户定）。
     *
     * ⚠️⚠️ **为什么不放在插件里注册工具**（原来 DSH 插件里就有一个，已删）：
     *    前端 Agent（antigravity）那边**插件装不了工具** —— 她机器上 11 个 plugin.json
     *    没有一个能往宿主注册 Agent 可调用的工具；她的插件只能写界面、挂钩子、起 sidecar。
     *    ⇒ 三家要共用同一条路，这个动作就必须落在**唯一三家都有的东西**上：统一 MCP。
     *    各家宿主只需实现同一个端点（DSH：`POST /console/switch-session`；
     *    前端 Agent：`agentapi new-conversation` + `ANTIGRAVITY_PROJECT_ID`），MCP 这层只负责分派。
     *
     * ⚠️ **不进常驻工具表**（用户原话：「这个不是常用工具，可以放在索引里，用到再拿出来」）。
     *    真实理由不是字符数 —— 「前部 5000 上限」是我 2026-11-20 自己编的，没有出处。
     *    真实理由是**改常驻表要重付前缀缓存**（实测一次约 256.5K token），
     *    为一个低频动作付这笔钱不划算。所以它躺在目录里，通过 `memory_call` 转出来用。
     *
     * ⚠️ 为什么挂在 memory 域（而不是新起一个 console 域）：
     *    用户 2026-11-22 的说法是「写交接、换会话、读交接是一条链，交接归记忆库管」。
     *    这个动作本身碰不到记忆库数据 —— 它落地是**让宿主开新会话** —— 但归口在这条链上。
     *    要挪走随时能挪，代价是动一次前部。
     */
    name: 'console_switch_session',
    description:
      '交接写完后换会话：在当前工作区开一个新会话、投固定开场「看交接（自动）」。⚠️ 不绑办公室 —— 那是新会话读完交接后自己做的。'
      + '这是 B 站私信自动交接链的最后一步（写交接 → 换会话 → 读交接）。',
    inputSchema: {
      type: 'object',
      properties: {
        workspace: { type: 'string', description: '新会话开在哪个目录。不传＝用当前会话的工作区（推荐不传）' },
        fromSessionId: { type: 'string', description: '可选：旧会话 id（用来清掉它身上挂着的自动交接提醒）。不传＝用当前 office 绑定那个会话' },
      },
      required: [],
    },
    handler: async ({ workspace, fromSessionId }) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID' }

      if (AGENT_ID === 'codex') {
        const { switchCodexSession } = await import('../host/codex/lib/switch-session.mjs')
        const { bindings } = await control('/bindings')
        const binding = bindings?.find((b) => b.agentId === AGENT_ID && b.purpose === 'office')
        return switchCodexSession({ workspace, fromSessionId, binding })
      }

      // ① 找到**本 agent 的宿主端点**：问控制面要 `/agents` 里的 `hosts`。
      //    ⚠️ 不自己配一遍（比如从环境变量拿）：那会变成两个真本 ——
      //       宿主换了端口以后 MCP 还照旧去敲旧地址，而且报的是"连不上"，看着像宿主挂了。
      let hostPort = String(process.env.CONSOLE_HOST_PORT || '').trim()
      if (!hostPort) {
        try {
          const a = await control('/agents')
          const me = ((a && a.agents) || []).find((x) => x && x.id === AGENT_ID)
          const hosts = me && me.hosts && typeof me.hosts === 'object' ? Object.keys(me.hosts) : []
          // 挑最近见过的那一个（同一台机器上旧进程留下的门牌号也会在里面）
          const seen = hosts.map((h) => ({ h, t: Number(me.hosts[h] && me.hosts[h].lastSeenAt ? Date.parse(me.hosts[h].lastSeenAt) : 0) }))
          seen.sort((x, y) => y.t - x.t)
          hostPort = seen.length ? seen[0].h : ''
        } catch { /* 控制面没起来：下面报清楚 */ }
      }
      if (!hostPort) {
        return {
          ok: false,
          code: 'no-host-endpoint',
          error: `找不到 ${AGENT_ID} 的宿主端点（控制面 /agents 里没有 hosts，环境变量也没有）。`
            + '宿主插件没起来、或还没上报过门牌号 —— 换会话这件事只有宿主能做，MCP 自己做不了。',
        }
      }

      // ② 敲进去。⚠️ 带内部凭条：宿主端点会校验它（`x-console-internal`），
      //    不带会被 401 挡掉，而且报错来自宿主那侧、看不出是缺凭条。
      const token = await internalToken()
      const url = `http://${hostPort}/console/switch-session`
      try {
        const r = await fetch(url, {
          method: 'POST',
          headers: {
            'content-type': 'application/json',
            'x-console-internal': token,
          },
          body: JSON.stringify({ agentId: AGENT_ID, workspace: workspace || '', fromSessionId: fromSessionId || '' }),
          signal: AbortSignal.timeout(30000),
        })
        const text = await r.text()
        let data = null
        try { data = JSON.parse(text) } catch { data = { raw: text.slice(0, 400) } }
        if (!r.ok) {
          return {
            ok: false,
            code: `host-http-${r.status}`,
            hostPort,
            error: (data && (data.error || data.message)) || `宿主回了 HTTP ${r.status}`,
            detail: data,
          }
        }
        return { ...data, hostPort }
      } catch (e) {
        return {
          ok: false,
          code: 'host-unreachable',
          hostPort,
          error: `连不上宿主端点 ${hostPort}：${String((e && e.message) || e)}`,
        }
      }
    },
  },
  {
    // ⭐ 2026-11-19 加（对应 3.0 的 `feel` 工具）。
    //
    // ⚠️ 为什么需要它：`/emotion2/round` 那条自动路只认**工具成败**——
    //    机器看得见的事。但「用户自己搞错了」「队友搞砸了」「我明确做错了一件
    //    不需要工具的事」这些机器看不见，只能自己报。
    //
    // ⚠️ 只报**事实**，不报情绪名：谁造成的、影响了哪个目标、多强。
    //    情绪由后端按那套 PAD/片段算法算，不是我说"我很难过"就记难过。
    //    （这是 3.0 就定下的规矩，见那个 `feel` 的 description。）
    name: 'feel',
    description: addressTemplate('上报一次「已成事实」的影响事件，让后端据此计算情绪。只报事实（谁造成／影响什么／多强），**不要报情绪名**。用于机器看不见的事：{user}自己搞错了、队友搞砸了、或我自己明确做错——工具失败已经自动记录，不用重复报。'),
    inputSchema: {
      type: 'object',
      properties: {
        who: {
          type: 'string',
          enum: ['self', 'other', 'circumstance'],
          description: addressTemplate('谁造成的：self=我；other=他人（别的人或 agent，例如{user}自己）；circumstance=工具／环境'),
        },
        goal: {
          type: 'string',
          description: '受影响的目标名。默认那几个：「把活干成」「不返工」「不踩旧坑」「不越界」「不烧钱」',
        },
        good: { type: 'boolean', description: '这件事对那个目标是好事（true）还是坏事（false）' },
        strength: { type: 'number', description: '影响多大 0~1，默认 0.3' },
        reason: { type: 'string', description: '一句话说清发生了什么（给人看，不参与计算）' },
        scope: {
          type: 'string',
          enum: ['task', 'relation'],
          description: '可选。task=只是事情上的摩擦（默认）；relation=冲着我/冲着我们两个的（会动底子和关系）',
        },
      },
      required: ['who', 'goal', 'good'],
    },
    handler: async ({ who, goal, good, strength, reason, scope }) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID，不指定这是谁的情绪' }
      if (!['self', 'other', 'circumstance'].includes(who)) {
        return { ok: false, code: 'bad-who', error: `who 只能是 self / other / circumstance，收到 ${JSON.stringify(who)}` }
      }
      if (typeof good !== 'boolean') {
        return { ok: false, code: 'bad-good', error: `good 必须是 true / false，收到 ${JSON.stringify(good)}` }
      }
      let s = Number(strength)
      if (!Number.isFinite(s) || s <= 0) s = 0.3
      if (s > 1) s = 1

      // ⚠️ **这层是「事实 → 情绪标签」的换算，不是让模型自己起名**。
      //    规则来自 3.0 那个 feel（causalAgent 认三值），换算结果喂给
      //    `/emotion2/event` 的 `en`。改了映射就等于改了情绪语义，改前先问用户。
      //
      //    映射依据：正性事 → gratitude（感激）/ pride（自豪）；负性事 →
      //    anger（他人造成，愤怒）/ remorse（自己做错，懊悔）/ annoyance（环境，烦躁）。
      //    「我做成了一件难事」和「别人夸我」不该是同一个标签 ——
      //    前者 pride（对自己的成就），后者 gratitude（对他人）。
      const positive = good === true
      const en = positive
        ? (who === 'self' ? 'pride' : 'gratitude')
        : (who === 'self' ? 'remorse' : (who === 'other' ? 'anger' : 'annoyance'))

      // 效价/唤醒：从 strength 推。负性事件唤醒天然更高（人对坏事的反应更快），
      // 这是 3.0 就没细调、这里也不假装精确的地方 —— 只保证方向对。
      const valence = positive ? s : -s
      const arousal = positive ? s * 0.5 : Math.min(1, s * 0.8)

      try {
        const r = await memory('/emotion2/event', {
          method: 'POST',
          headers: memHeaders(),
          body: {
            en,
            importance: s,
            valence,
            arousal,
            owner: 'self',
            scope: scope === 'relation' ? 'relation' : 'task',
            cause: typeof reason === 'string' ? reason.slice(0, 60) : null,
            sourceText: reason || null,
          },
        })
        return {
          ...r,
          // ⚠️ 把"我报的是什么、后端记成了什么"都摊开 —— 只回 ok 等于没说
          reported: { who, goal, good, strength: s, scope: scope || 'task' },
          mapped: { en, valence: +valence.toFixed(3), arousal: +arousal.toFixed(3) },
          tip: r.ok
            ? `记下了：${en}（importance=${s}）。当前情绪：${r.state?.mood || '(无长期底子)'}`
            : (r.error || '没记上'),
        }
      } catch (e) {
        // 情绪报不上绝不影响别的（跟后端那条同一条规矩）
        return { ok: false, code: 'feel-failed', error: String((e && e.message) || e) }
      }
    },
  },
  {
    // ⭐ 4.0（2026-11-18）：用户定「预算跟现在的 8000 统一，能自定义」。
    //
    // ⚠️ 为什么给 agent 一个改自己预算的工具，而不是只做管理接口：
    //    预算说的是"**我这一轮愿意吃进多少字**"—— 那是它自己的判断。
    //    只有界面能改的话，它每次想调都得求人。
    // ⚠️ 但**只能改自己的**：工具里不接受 agent 参数，身份由 CONSOLE_AGENT_ID 定。
    //    管别人的是 HTTP 那条带凭条的路（界面用）。
    name: 'memory_budget',
    description: '读或改我自己的注入预算（默认 8000 字符，可自定义 500–200000）。不给 newChars 就是读。',
    inputSchema: {
      type: 'object',
      properties: {
        newChars: { type: 'number', description: '要改成多少字符（500–200000）。不填＝只读。' },
        reset: { type: 'boolean', description: 'true＝恢复默认 8000' },
      },
      required: [],
    },
    handler: async ({ newChars, reset }) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID，不指定预算是谁的' }
      const h = { ...memHeaders() }
      if (newChars === undefined && reset !== true) {
        return memory('/agent/budget', { headers: h })
      }
      try {
        const body = reset === true ? { reset: true } : { chars: newChars }
        return await memory('/agent/budget', { method: 'POST', body, headers: h })
      } catch (e) {
        // ⚠️ 参数越界要走**正常失败回执**（带上合法范围），别让 MCP 层抛成"工具坏了"
        const b = (e && e.body) || {}
        if (e && e.status === 400) {
          return {
            ok: false, code: b.code || 'bad-budget',
            error: b.error || String(e.message || e),
            range: b.range,
            hint: b.range ? `合法范围 ${b.range.min}–${b.range.max} 字符，默认 ${b.range.default}` : undefined,
          }
        }
        throw e
      }
    },
  },
  {
    name: 'memory_write',
    description: '写共享记忆（后端按身份署名）。domain=handover 仅换会话或收官时写，且必填 workspace。',
    inputSchema: {
      type: 'object',
      properties: {
        text: { type: 'string', description: '要记的内容' },
        title: { type: 'string', description: '可选标题（默认取正文首行）' },
        category: { type: 'string', description: '可选类目' },
        domain: { type: 'string', enum: ['memory', 'handover'], description: '默认 memory' },
        workspace: { type: 'string', description: '交接必填工作区绝对路径（落入 交接\\<目录名>）' },
        createCategory: { type: 'boolean', description: '类目不存在时是否新建（默认 false）' },
        requestId: { type: 'string', description: '可选幂等请求键' },
      },
      required: ['text'],
    },
    handler: async ({ text, title, category, domain, workspace, createCategory, requestId }) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID，不能署名写入' }
      await ensureName()
      const body = { text, title, category, domain, by: AGENT_ID }
      // ⭐ 2026-11-19：交接按工作区分开——类目 `交接\<工作区>` 的后端算法只认这个字段。
      //    ⚠️ 这里**不替它猜**（比如拿 MCP 进程的 cwd 顶上）：MCP 是宿主拉起的独立进程，
      //    它的 cwd 是仓库根，不是"我在哪个工作区干活"。猜错就是把交接挂到别人项目下，
      //    而且事后看类目完全正常 ⇒ 查不出来。
      if (workspace) body.workspace = String(workspace)
      // 类目不存在时后端会拒绝。MCP 这层不替 Agent 决定"要不要新建类目"
      // （那是内容判断），但把拒绝变成**可操作的提示**，而不是一句 500。
      if (category) body.createCategory = createCategory === true
      if (requestId) body.requestId = requestId
      try {
        const r = await memory('/remember', { method: 'POST', body, headers: memHeaders() })
        return { ...r, authorId: AGENT_ID, authorName: cachedName }
      } catch (e) {
        const msg = String((e && e.message) || e)
        if (msg.includes('类目') && msg.includes('不存在')) {
          return {
            ok: false,
            code: 'unknown-category',
            error: msg,
            hint: '这个类目还不存在。要么先不传 category 让后端自己归类，要么明确要新建就重发并带 createCategory=true。',
          }
        }
        throw e
      }
    },
  },

  // ── 改已有条目（带乐观锁）──
  //
  // ⚠️ 为什么要单独一个工具、而不是让 agent 自己打 /edit（2026-11-18）：
  //    锁的判据是「你提交的版本对不对得上」，而 agent 拿版本只能靠 `memory_get`（有这格）；
  //    但**没人会主动去带它** —— 除非入口逼着它带。把版本做成必填，
  //    agent 就必须先读、再改，那正是这把锁要的用法。
  //    ⚠️ 但**不设成硬必填**：第一次改一条从没读过版本的条目时，它也不知道该填什么。
  //    折中：不给就**先替它读一次当前版本再改**（等价"以现状为准"），并在回执里说清
  //    「这次没带版本，用的是刚读到的 vN」—— 让"我这次没锁"这件事是**看得见的**，
  //    不是悄悄发生。真要防并发就自己带 expectedVersion。
  {
    name: 'memory_edit',
    description: '改一条已有记忆（追加／片段替换／改标题摘要类目）。带 expectedVersion 时是乐观锁：对不上就拒（409），一个字节都不写。',
    inputSchema: {
      type: 'object',
      properties: {
        id: { type: 'number', description: '条目 id（先用 memory_search 找到）' },
        append: { type: 'string', description: '在正文尾部追加一段（最常用）' },
        replace: {
          type: 'array',
          description: '片段替换：[{find, with}]。find 在正文里必须存在，否则会报错并让你先看一眼。',
          items: {
            type: 'object',
            properties: { find: { type: 'string' }, with: { type: 'string' } },
            required: ['find'],
          },
        },
        body: { type: 'string', description: '整篇重写正文（会覆盖原文，慎用）' },
        newTitle: { type: 'string', description: '改标题' },
        summary: { type: 'string', description: '改摘要' },
        category: { type: 'string', description: '改类目' },
        status: { type: 'string', enum: ['active', 'superseded', 'archived'], description: '改状态' },
        expectedVersion: {
          type: 'number',
          description: '⭐ 我读到的那一版（memory_get 回的 version）。给了就是乐观锁：对不上直接拒，不会覆盖别人的改动。',
        },
        note: { type: 'string', description: '为什么改（进审计）' },
      },
      required: ['id'],
    },
    handler: async ({ id, expectedVersion, note, ...rest }) => {
      const body = { ...rest, id: Number(id), by: AGENT_ID || 'unknown', note }
      // ⚠️ 版本只在**真的传了**时才放进去：用 `!== undefined` 判，
      //    不能用 truthy —— `0` 会被当成"没给"，而 0 恰恰是要报错的那种输入。
      let usedVersion = null
      if (expectedVersion !== undefined && expectedVersion !== null) {
        body.expectedVersion = expectedVersion
        usedVersion = expectedVersion
      } else {
        // 没带 ⇒ 先替它读一次当前版本，让这次修改**至少是"基于现状"**的
        try {
          const cur = await memory(`/get?id=${Number(id)}`, { headers: memHeaders() })
          if (cur && cur.version != null) {
            body.expectedVersion = Number(cur.version)
            usedVersion = Number(cur.version)
          }
        } catch { /* 读不到就不带：退回老行为，回执里会说明 */ }
      }

      try {
        const r = await memory('/edit', { method: 'POST', body, headers: memHeaders() })
        return {
          ...r,
          // ⭐ 让"这次有没有锁"看得见（见上面那段说明）
          locked: expectedVersion !== undefined && expectedVersion !== null,
          usedVersion,
          ...(expectedVersion === undefined || expectedVersion === null
            ? { note: `这次没带 expectedVersion，按刚读到的 v${usedVersion ?? '?'} 改的` }
            : {}),
        }
      } catch (e) {
        // ⚠️ 版本冲突要走**正常的失败回执**，不能让 MCP 层当成"工具坏了"抛出去：
        //    调用方需要看到 code/current 才知道该拿哪一版重来。
        const b = (e && e.body) || {}
        if (e && e.status === 409) {
          return {
            ok: false,
            code: b.code || 'version-conflict',
            error: b.error || String(e.message || e),
            current: b.current,
            hint: '这条已经被改过了。重新 memory_get 一次拿到新正文和 version，再带着新 version 改。',
          }
        }
        throw e
      }
    },
  },
  {
    name: 'pool_write',
    description: '往竞争档（短期记忆池）写一条。无标题，只填工作区、事件类别（rule/pitfall/fact/todo/work/said）与正文。',
    inputSchema: {
      type: 'object',
      properties: {
        workspace: { type: 'string', description: '工作区路径，跨工作区通用填「通用」' },
        kind: { type: 'string', enum: ['rule', 'pitfall', 'fact', 'todo', 'work', 'said'], description: '事件类别：rule=规则, pitfall=坑, fact=事实, todo=待办, work=干活, said=他说过的话' },
        body: { type: 'string', description: '正文（一条只写一件事，不写标题）' },
        dryRun: { type: 'boolean', description: '可选：true 时仅预览不落库' },
      },
      required: ['workspace', 'kind', 'body'],
    },
    handler: async ({ workspace, kind, body, dryRun }) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID，不能署名写入' }
      await ensureName()
      const r = await memory('/pool', {
        method: 'POST',
        body: { workspace, kind, body, by: AGENT_ID, dryRun: dryRun === true },
        headers: memHeaders(),
      })
      return { ...r, authorId: AGENT_ID, authorName: cachedName }
    },
  },
  {
    name: 'pool_search',
    description: '在竞争档（短期记忆池）按工作区与事件类别检索。',
    inputSchema: {
      type: 'object',
      properties: {
        workspace: { type: 'string', description: '工作区路径（或「通用」）' },
        kind: { type: 'string', enum: ['rule', 'pitfall', 'fact', 'todo', 'work', 'said'], description: '可选：按事件类别过滤' },
        q: { type: 'string', description: '可选：关键词（支持今天/昨天等日期词）' },
        limit: { type: 'number', description: '最多返回几条（默认 5）' },
      },
      required: [],
    },
    handler: async ({ workspace, kind, q, limit }) => {
      const qs = new URLSearchParams()
      if (workspace) qs.set('workspace', workspace)
      if (kind) qs.set('kind', kind)
      if (q) qs.set('q', q)
      if (limit) qs.set('limit', String(limit))
      return memory(`/pool?${qs.toString()}`, { headers: memHeaders() })
    },
  },

  // ── 记忆库的「按名转发」入口 ──
  //
  // ⚠️⚠️ 为什么必须有它（2026-11-22 实撞）：
  //    `tools/list` 只发 `CORE_NAMES` 那 13 个（前部固定、不破缓存的代价）。
  //    其余工具靠 `console_catalog` 列出名字，注释里写着「按名字直接调」——
  //    **但宿主根本不让我们调**：DSH 的 `dsh-tools` 在 `tools/call` 到达 MCP 之前
  //    就按自己的工具表挡掉了，回的是
  //      Error: unknown tool "mcp__unified-console-v4__pool_search"
  //    （注意：这个文案是**宿主**的，不是我们 `control/mcp.mjs` 的
  //      `没有这个工具：xxx` —— 两句话不一样，据此能一眼分出是谁挡的。）
  //    实测：新会话按 README 第 2 步查竞争档 ⇒ `pool_search` / `memory_list` 全 unknown tool。
  //
  //    ⇒ 解法照 `office_call` / `bili_call` 那两条现成的模式：**给一个常驻的工具名，
  //      把目标工具名当参数传**。前部因此只多一个名字，不动已有的任何一个字。
  //      `office_call` 能通、`pool_search` 不通，差别就在这里。
  {
    name: 'memory_call',
    description: '调记忆库其余工具（pool_search / pool_write / memory_list / memory_edit / memory_budget / feel / console_switch_session）；清单见 console_catalog({group:"memory"})。',
    inputSchema: {
      type: 'object',
      properties: {
        tool: { type: 'string', description: '工具名，如 pool_search / pool_write / memory_list / memory_edit / memory_budget / feel' },
        args: { type: 'object', description: '该工具的参数（见 console_catalog 返回的 args）' },
      },
      required: ['tool'],
    },
    handler: async ({ tool, args }) => {
      const name = String(tool || '').trim()
      if (!name) hardFail('bad-args', '必须给 tool（要调哪个工具）')
      // ⚠️ 只放行**目录里真列过的**名字：不然就变成"绕过工具表随便调"，那等于把前部
      //    那条判据（只放每场都用得上的）作废，而且会让人以为任何工具都能这么透传。
      const allowed = new Set((CATALOG.memory && CATALOG.memory.names) || [])
      // 常驻的那几个也允许（有时候调用方图省事统一走这里），但它们本来就能直接调
      for (const n of CORE_NAMES) if (n.startsWith('memory_') || n.startsWith('pool_') || n === 'feel') allowed.add(n)
      if (!allowed.has(name)) {
        hardFail('bad-args',
          `memory_call 不放行 ${name}（可用：${[...allowed].sort().join(' / ')}）。`
          + '要调别的请用 console_catalog 看看它在哪个域。')
      }
      const target = TOOL_MAP.get(name)
      if (!target) hardFail('bad-args', `目录里有 ${name}，但实现里没有它 —— 目录和工具表漂了，报给维护者`)
      // ⚠️ 参数原样转：这里**不校验**目标工具的参数（各自 handler 自己校验）。
      //    多一层校验就会有两套口径，改一边忘一边。
      return target.handler(args || {})
    },
  },

  // ── 办公室 ──
  {
    name: 'office_members',
    description: '列全部成员卡（id、名字、昵称、模型、在线/忙闲）。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => {
      // 成员清单走工具调用，跟界面同一条路（`GET /api/members` 是"可派发名单"，
      // 只含在线且空闲的，看不到全部；要全部成员卡得调 get_members）
      return office('/api/call', { method: 'POST', body: { memberId: AGENT_ID || 'boss', tool: 'get_members', args: {} } })
    },
  },
  {
    name: 'office_send',
    description: '发一条办公室消息（信封里 source 由后端按我的身份填）。type 取 chat.message 或 task.assign 等。',
    inputSchema: {
      type: 'object',
      properties: {
        to: { type: 'array', items: { type: 'string' }, description: '收件人 id 列表；@all 表示全体' },
        type: { type: 'string', description: '消息类型：chat.message / task.assign / task.ack / task.status / task.deliver' },
        data: { type: 'object', description: '消息内容' },
      },
      required: ['to', 'type', 'data'],
    },
    handler: async ({ to, type, data }) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID，不能发消息' }
      const envelope = {
        id: `msg-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
        source: AGENT_ID,
        specversion: '1.0',
        type,
        to,
        data,
      }
      return office('/api/message', { method: 'POST', body: { memberId: AGENT_ID, envelope } })
    },
  },
  {
    name: 'office_call',
    description: '调办公室工具（list_tasks / read_messages / over 等），清单见 office_tools。'
      + (AGENT_ID === 'fish' ? '普通回信用 tool=reply，另填 to 和 text，不传信封。' : ''),
    inputSchema: {
      type: 'object',
      properties: {
        tool: { type: 'string', description: '工具名，如 list_tasks / next_task_id / over' },
        args: { type: 'object', description: '工具参数' },
        ...(AGENT_ID === 'fish' ? {
          to: { type: 'string', description: 'tool=reply 时填写收件人 id，例如 codex' },
          text: { type: 'string', description: 'tool=reply 时填写短回信正文' },
        } : {}),
      },
      required: ['tool'],
    },
    handler: async ({ tool, args, to, text }) => {
      if (!AGENT_ID) return { ok: false, code: 'no-identity', error: '本进程没有配置 CONSOLE_AGENT_ID' }
      if (AGENT_ID === 'fish' && tool === 'reply') {
        const recipient = to ?? args?.to
        const replyText = text ?? args?.text
        if (typeof recipient !== 'string' || !recipient.trim() || typeof replyText !== 'string' || !replyText.trim()) {
          return { ok: false, code: 'invalid-arguments', error: '请填写收件人 to 和正文 text' }
        }
        return TOOL_MAP.get('office_send').handler({ to: [recipient.trim()], type: 'chat.message', data: { text: replyText } })
      }
      return office('/api/call', { method: 'POST', body: { memberId: AGENT_ID, tool, args: args || {} } })
    },
  },
  {
    name: 'office_tools',
    description: '列办公室可用工具清单。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => office('/api/tools'),
  },
  {
    // ⭐ 2026-11-19 加（用户：「给后端 mcp 加一个能让你们发图片的工具」）。
    name: 'office_send_image',
    description:
      '发一张图片到办公室（人看的消息里会显示成缩略图）。三种给图方式任选一种：'
      + '① filePath —— 本机已有图片的绝对路径；'
      + '② base64 —— 图片本身的 base64（可带 data:image/png;base64, 前缀）；'
      + '③ imageUrl —— http(s) 图片地址，工具会先下载再落盘。'
      + '工具会把图存到 <数据根>/office/attachments/，再把路径当作消息正文的一行发出去 —— '
      + '这是桌面端认的既有约定（它从正文里抽绝对路径渲染缩略图），所以前端一行都不用改。'
      + '⚠️ 不会把 base64 塞进消息（办公室请求体上限 2MB，大图会失败）。',
    inputSchema: {
      type: 'object',
      properties: {
        to: { type: 'array', items: { type: 'string' }, description: '收件人 id 列表；@all 表示全体' },
        text: { type: 'string', description: '可选：配一句话（会显示在缩略图上方）' },
        filePath: { type: 'string', description: '① 本机图片的绝对路径（png/jpg/jpeg/webp/gif/bmp）' },
        base64: { type: 'string', description: '② 图片本身 base64（可带 data:image/...;base64, 前缀）' },
        imageUrl: { type: 'string', description: '③ http(s) 图片地址，工具会下载' },
        type: { type: 'string', description: '消息类型，默认 chat.message' },
      },
      required: ['to'],
    },
    handler: async ({ to, text, filePath, base64, imageUrl, type }) => {
      //
      // ⚠️⚠️ 这里所有"拒"都走 `hardFail()`（抛错），**不是** `return { ok:false }`。
      //    判据（2026-11-19 测试当场抓到）：MCP 的 `isError` 只在工具**抛异常**时被置上。
      //    返回 `{ok:false}` 的话宿主看到的是一个**正常完成的工具调用**，
      //    于是它会把"这段字节不是图"当成"发成功了，只是回了句 ok:false" —— 
      //    我第一版就是这么写的，⑤-a 当场红。
      if (!AGENT_ID) hardFail('no-identity', '本进程没有配置 CONSOLE_AGENT_ID，不能发消息')
      if (!Array.isArray(to) || to.length === 0) {
        hardFail('bad-args', 'to 必须是非空数组（收件人 id，或 ["@all"]）')
      }
      const given = [filePath, base64, imageUrl].filter((x) => typeof x === 'string' && x.trim()).length
      if (given === 0) {
        hardFail('bad-args', '必须给 filePath / base64 / imageUrl 三者之一')
      }
      if (given > 1) {
        hardFail('bad-args', 'filePath / base64 / imageUrl 只能给一个（给了多个，不知道该用哪个）')
      }

      // ① 拿到字节
      let buf
      let srcDesc
      if (filePath) {
        const p = String(filePath).trim().replace(/^"|"$/g, '')
        let st
        try {
          st = await stat(p)
        } catch (e) {
          hardFail('client-error', `读文件失败：${String((e && e.message) || e)}`)
        }
        if (!st.isFile()) hardFail('bad-args', `不是文件：${p}`)
        if (st.size > MAX_IMAGE_BYTES) {
          hardFail('too-large', `图片 ${st.size} 字节，超过上限 ${MAX_IMAGE_BYTES}`)
        }
        buf = await readFile(p)
        srcDesc = `filePath:${p}`
      } else if (base64) {
        const raw = String(base64).trim()
        // 去掉 `data:image/png;base64,` 这种前缀（前端/浏览器贴进来的就长这样）
        const comma = raw.startsWith('data:') ? raw.indexOf(',') : -1
        const payload = comma >= 0 ? raw.slice(comma + 1) : raw
        buf = Buffer.from(payload, 'base64')
        // ⚠️ Buffer.from 对非法 base64 **不报错**，只是解出垃圾 ⇒ 必须靠下面的魔数嗅探兜住
        srcDesc = 'base64'
      } else {
        // ③ 远端图：下载（带超时与大小闸，绝不无界地读进内存）
        let r
        try {
          r = await fetch(String(imageUrl).trim(), { signal: AbortSignal.timeout(15000) })
        } catch (e) {
          hardFail('client-error', `下载失败：${String((e && e.message) || e)}`)
        }
        if (!r.ok) hardFail('client-error', `下载失败：HTTP ${r.status}`)
        const ab = await r.arrayBuffer()
        buf = Buffer.from(ab)
        srcDesc = `imageUrl:${imageUrl}`
      }

      if (!buf || buf.length === 0) hardFail('bad-args', '图片内容为空')
      if (buf.length > MAX_IMAGE_BYTES) {
        hardFail('too-large', `图片 ${buf.length} 字节，超过上限 ${MAX_IMAGE_BYTES}`)
      }

      // ② 认类型：**按魔数认，不信任扩展名**（扩展名可能是骗的/缺的）
      const ext = sniffImageExt(buf)
      if (!ext) {
        hardFail(
          'not-an-image',
          '这段字节不像 png/jpg/gif/bmp/webp（按文件头判断）。如果确实是图，可能是少见编码，先转成 png 再发。',
        )
      }
      if (filePath && !IMAGE_EXTS.has(extname(String(filePath)).toLowerCase())) {
        // 扩展名和内容不符：按内容走，但把这件事说清楚（免得事后对不上）
        // 不算失败 —— 内容对才是判据，扩展名只是文件名。
      }

      // ③ 落盘：`<数据根>/office/attachments/`，文件名带时间戳与随机串（防撞、可追溯）
      const stamp = new Date()
      const pad = (n) => String(n).padStart(2, '0')
      const ymd = `${stamp.getFullYear()}${pad(stamp.getMonth() + 1)}${pad(stamp.getDate())}`
      const hms = `${pad(stamp.getHours())}${pad(stamp.getMinutes())}${pad(stamp.getSeconds())}`
      const rnd = Math.random().toString(36).slice(2, 6)
      const fileName = `${AGENT_ID}-${ymd}-${hms}-${rnd}${ext}`
      // ⚠️ 每次现算附件目录（问控制面要当前实例的 dataRoot），别用模块加载时定死的常量
      const dir = await attachDir()
      const dest = join(dir, fileName)
      try {
        await mkdir(dir, { recursive: true })
        await writeFile(dest, buf)
      } catch (e) {
        return { ok: false, code: 'backend-error', error: `写附件失败：${String((e && e.message) || e)}` }
      }

      // ④ 发消息：正文 = 可选的一句话 + 一行绝对路径
      //    ⚠️ 路径必须**整行**出现（前面不能粘别的字），否则前端那个正则抽不出来。
      const header = typeof text === 'string' ? text.trim() : ''
      const bodyText = header ? `${header}\n${dest}` : dest
      const envelope = {
        id: `msg-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`,
        source: AGENT_ID,
        specversion: '1.0',
        type: String(type || 'chat.message'),
        to,
        data: { text: bodyText },
      }
      const r = await office('/api/message', { method: 'POST', body: { memberId: AGENT_ID, envelope } })
      return {
        ...r,
        image: { path: dest, bytes: buf.length, ext, from: srcDesc },
      }
    },
  },

  // ── B 站（2026-11-20）──
  //
  // ⚠️⚠️ **为什么不照着每条路由铺一个工具**（这是这一步的设计判据）：
  //    · 一段会话里通常只用得到 1～2 个（看一个视频、搜一次）；铺那么多等于
  //      前部多背 18 份参数表，而前部是**每场每轮**都要驮的（缓存价 343 token/请求）。
  //      ⇒ 收成两个索引口，所有操作放在 `BILI_OPS` 一张表里。
  //    · 里面有一半是"每人一份"的记账口（seen/profile/digest），它们**必须带 agentId**，
  //      而那个 id 只有 MCP 知道（来自 `CONSOLE_AGENT_ID`）⇒ 交给调用方填就是主动留个坑
  //      （忘了传 ⇒ per-agent 那边会抛，或者更糟：落进别人的目录）。
  //    ⇒ 照 `office_call` 的路子：**一个转发口 + 一个目录口**。
  //      身份类参数由这里补，调用方不用管。
  {
    name: 'bili_call',
    description: '调 B 站后端操作（video / search / im_inbox / im_send 等，清单见 bili_ops；身份字段由工具自动补全）。',
    inputSchema: {
      type: 'object',
      properties: {
        op: {
          type: 'string',
          description: '操作名，如 video / subtitle / search / comments / danmaku / frames / im_inbox / seen_mark / pick / login_qr',
        },
        args: { type: 'object', description: '该操作的参数（见 bili_ops 返回的 args）' },
      },
      required: ['op'],
    },
    handler: async ({ op, args }) => {
      const def = BILI_OPS[op]
      if (!def) {
        hardFail('bad-args', `没有这个操作：${op}（有：${Object.keys(BILI_OPS).join(' / ')}）`)
      }
      const body = { ...(args || {}) }
      // ⭐ 「每人一份」的操作：身份从这里补齐，**覆盖**调用方给的值。
      //    ⚠️ 不能"调用方给了就用调用方的"—— 那等于允许冒充别人写别人的记录。
      if (def.perAgent) {
        if (!AGENT_ID) hardFail('no-identity', `操作 ${op} 需要身份（每人一份的记录），本进程没有 CONSOLE_AGENT_ID`)
        body.agentId = AGENT_ID
      }
      // ⭐ 发私信：署名由这里补，**覆盖**调用方给的值。
      //    ⚠️ 三个人共用一个号 ⇒ 署名是用户分辨"谁回的"唯一依据，
      //       所以不许调用方自己塞一个名字进来（那等于允许冒充）。
      if (def.selfSender) {
        if (!AGENT_ID) hardFail('no-identity', `操作 ${op} 要署名，本进程没有 CONSOLE_AGENT_ID`)
        await ensureName()
        body.sender = { id: AGENT_ID, nick: cachedName || AGENT_ID }
      }
      return bili(def.path, { method: def.method || 'POST', body: def.method === 'GET' ? undefined : body })
    },
  },
  {
    name: 'bili_ops',
    description: '列 B 站后端可用 op 及参数（先查再调 bili_call）。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => ({
      ok: true,
      count: Object.keys(BILI_OPS).length,
      ops: Object.entries(BILI_OPS).map(([name, d]) => ({
        op: name,
        what: d.what,
        // 参数名 + 哪些是必填（`?` = 可选），跟 `console_catalog` 的 args 同一套写法
        args: Object.keys(d.params || {}).map((k) => ((d.required || []).includes(k) ? k : `${k}?`)).join(' '),
        needsLogin: Boolean(d.needsLogin),
        perAgent: Boolean(d.perAgent),
        selfSender: Boolean(d.selfSender),
      })),
      hint: '调法：bili_call({op:"video", args:{bvid:"BV1xx"}})。bvid 和 url 二选一，给哪个都行。',
      // ⚠️ 顺手报一句后端在不在 —— "有目录但后端没起"是最容易误判成"功能坏了"的状态。
      backend: await bili('/api/status', { method: 'GET' })
        .then((r) => ({ ok: true, credential: r?.credential ?? null }))
        .catch((e) => ({ ok: false, error: String((e && e.message) || e) })),
    }),
  },
  // ── 抖音后端（2026-12-04 加：同 bili 模式，一个转发口 + 一个目录口）──
  {
    name: 'douyin_call',
    description: '调抖音后端操作（auth_status / search_video / video_list / video_publish 等，清单见 douyin_ops；写操作和 AI 分身受开关保护）。',
    inputSchema: {
      type: 'object',
      properties: {
        op: {
          type: 'string',
          description: '操作名，如 auth_status / auth_login_begin / search_video / video_list / user_profile / config_get',
        },
        args: { type: 'object', description: '该操作的参数（见 douyin_ops 返回的 args）' },
      },
      required: ['op'],
    },
    handler: async ({ op, args }) => {
      const def = DOUYIN_OPS[op]
      if (!def) {
        hardFail('bad-args', `没有这个操作：${op}（有：${Object.keys(DOUYIN_OPS).join(' / ')}）`)
      }
      const body = { ...(args || {}) }
      return douyin(def.path, { method: def.method || 'POST', body: def.method === 'GET' ? undefined : body })
    },
  },
  {
    name: 'douyin_ops',
    description: '列抖音后端可用 op 及参数（先查再调 douyin_call）。',
    inputSchema: { type: 'object', properties: {}, required: [] },
    handler: async () => ({
      ok: true,
      count: Object.keys(DOUYIN_OPS).length,
      ops: Object.entries(DOUYIN_OPS).map(([name, d]) => ({
        op: name,
        what: d.what,
        args: Object.keys(d.params || {}).map((k) => ((d.required || []).includes(k) ? k : `${k}?`)).join(' '),
        needsLogin: Boolean(d.needsLogin),
      })),
      hint: '调法：douyin_call({op:"auth_status"}) 或 douyin_call({op:"search_video", args:{keyword:"VR"}})。',
      backend: await douyin('/api/status', { method: 'GET' })
        .then((r) => ({ ok: true, cli: r?.cli ?? null, config: r?.config ?? null }))
        .catch((e) => ({ ok: false, error: String((e && e.message) || e) })),
    }),
  },
]

const TOOL_MAP = new Map(TOOLS.map((t) => [t.name, t]))

// ─────────────── 工具表：前部固定 + 目录在后 ───────────────
//
// ⭐ 2026-11-20 定稿（用户原话：「肯定是前面固定，有新的就是往后面加」）。
//
// ⚠️⚠️ **这一节推翻了我自己前面两版设计，别再改回去。** 三版对比：
//
//    v1（全量注入）  ：全部工具 / 9226 字符，每轮都驮着 —— 开场就背一堆用不到的。
//    v2（按域装载）  ：`tools_load` 换 `tools/list`。**这一版是错的** ——
//                     工具定义在请求的顶层 `tools` 参数里（缓存前缀区），
//                     换它 = 整个前缀失效。本会话实测两次：
//                       装 office 后第一轮：命中 12.7%，重付 256.5K token
//                       装 memory 后第一轮：命中 12.3%，重付 261.5K token
//                     而"少常驻几个"省下的每请求只差 259 token（缓存价）
//                     ⇒ **要 992 次请求才回本**，一次会话根本没有那么多轮。
//                     ⇒ 数学上永远不划算。3.0 就栽在同一个错上（知识库 #299）。
//    v3（当前）      ：前部 `CORE_NAMES` **一次定死、会话内永不改动**；
//                     其余工具靠**目录工具**（`console_catalog`）现查 ——
//                     目录内容进的是**工具返回值**，那是消息流末尾，
//                     算 `new content`（账单上明确标着 not an invalidation），**不破缓存**。
//
// ⇒ 三条判据（写在这里防复发）：
//    ① 前部只放「每场都要用」＋「索引口」，放进去就别再动；
//    ② 新能力往后加（工具返回里给），**不动 `tools`**；
//    ③ **不设**任何"换前部"的开关（`tools_load` 已删）。
//
// ⭐ 为什么索引口能顶掉一堆常驻工具（用户：「办公室模块 b 站模块的各两个索引工具」）：
//    · `office_call` + `office_tools` ⇒ 覆盖办公室全部工具
//    · `bili_call` + `bili_ops`       ⇒ 覆盖 B 站全部操作
//    于是 `office_members`(130)、`office_send`(428)、`office_send_image`(840)、
//    `memory_edit`(953)、`feel`(756) 这些**都不用常驻**，走索引口过去就行。
//
// ⚠️ 前部实测：12 个 / 3952 字符 / 约 132 token 每请求（缓存价）。
//    加之前先问一句：这东西**每场都真会用到**吗？不是就不加。

/**
 * ⭐⭐ 常驻工具 = **请求的前部**，一次定死、整个会话内**永不改动**。
 *
 * ⚠️⚠️ 为什么必须固定（2026-11-20 用户点破，我前面做反了两轮；3.0 也栽过一次，见记忆库 #299）：
 *    · 工具定义是请求的**顶层 `tools` 参数**，跟 `messages` 并列，排在缓存前缀里。
 *      改它 ⇒ 整个前缀失效 ⇒ **按全价重算**。本会话实测：一次 `tools_load` 后
 *      命中率从 99.8% 掉到 12.3%，重付 **256,500 token**。
 *    · 而"少常驻几个"省下的钱：全量 28 个是 343 token/请求（缓存价），
 *      只常驻 7 个是 84 ⇒ 每请求只省 259。
 *      ⇒ **要 992 次请求才回本**，一次会话根本没有那么多轮。**装载在数学上永远不划算。**
 *    · 3.0 的同一个错（#299 原文）："每轮往 systemPrompt 前缀里塞新内容 ⇒ 前缀失效 ⇒
 *      每轮按全价重付。省下的召回成本会被缓存损失吃掉。"
 *
 * ⇒ 判据（别再改回去）：
 *    ① 前部**只放"每场都要用"和"索引口"**，放进去就别再动；
 *    ② 有新能力要加，**加在后面**（工具返回的内容里），不动 `tools`；
 *    ③ 因此**没有** `tools_load` 这种"换前部"的开关 —— 它就是那个错误本身。
 *
 * ⭐ 索引口是关键（用户原话："办公室模块 b 站模块的各两个索引工具"）：
 *    `office_call` + `office_tools` 覆盖办公室全部工具；
 *    `bili_call` + `bili_ops` 覆盖 B 站全部操作。
 *    ⇒ 于是 `office_members`(130)、`office_send`(428)、`office_send_image`(840)、
 *       `memory_edit`(953)、`feel`(756) 这些**都不用常驻**，走索引口过去就行。
 *      这比"全量常驻"省 7000 字符，也比"按域装载"稳定（后者会破缓存）。
 */
const CORE_NAMES = [
  // ── 开机流程（README「新会话先读这里」第 1~4 步全依赖）──
  'now',                        // 159：时间，三家都挂
  'console_status',             // 153
  'console_whoami',             // 138
  'memory_search',              // 631
  'memory_get',                 // 279
  'memory_write',               // 726
  // ── 绑会话（交接里"换会话第一件事"，不给就得先装载一次 ⇒ 当场破缓存）──
  'console_register_session',   // 351
  'console_bind_session',       // 519
  // ── 两个索引口：办公室 ──
  'office_call',                // 277：唯一能真调办公室任一工具的入口
  'office_tools',               // 124：列 office_call 能调什么
  // ── 两个索引口：B 站 ──
  'bili_call',                  // 438：B 站全部操作的总入口
  'bili_ops',                   // 157：列 bili_call 能做什么
  // ── 目录口（只在后面给清单，不动前部）──
  //
  // ⚠️ 它**必须在**常驻里：否则模型看不见"还有哪些工具"，只能瞎猜名字。
  //    但它调的返回值进消息流末尾（`new content`），**不破缓存**。
  'console_catalog',            // ~300：列出各域里不在前部的工具，按名字直接调
  // ── 记忆库的按名转发口（2026-11-22 加）──
  //
  // ⚠️ 为什么它非要进常驻：`console_catalog` 里列的那些工具**调不了**。
  //    宿主（DSH `dsh-tools`）在 tools/call 到 MCP 之前就按自己的工具表挡掉，
  //    回 `unknown tool "mcp__…__pool_search"` —— 而目录文案承诺的是"按名字直接调"。
  //    实测：新会话照 README 第 2 步查竞争档，`pool_search` / `memory_list` 全报 unknown tool。
  //    `office_call` / `bili_call` 能通，是因为它们把工具名当**参数**传，不靠工具表。
  //    ⇒ 加这一个名字（约 250 字符），换掉"目录里一半工具调不动"。
  'memory_call',                // 按名转发记忆库其余工具（pool_* / memory_* / feel）
  // ── 两个索引口：抖音（2026-12-04 追加在末尾，不打乱前部前缀）──
  'douyin_call',
  'douyin_ops',
]

/** 前部这一组的上限：多一个都是钱，加之前先看上面那段判据。 */
const CORE_CHARS_MEASURED = 3952 // 2026-11-20 实测：12 个工具的定义合计字符数

/**
 * 目录：哪些工具**不在前部**、但可以通过索引口调到。
 *
 * ⚠️ 这张表**只用来生成目录文本**（给 `console_tools` / `memory_tools` 这类返回用），
 *    它**不参与** `tools/list` —— 前部永远只有 `CORE_NAMES`，一次定死。
 * ⚠️ 谁想往里加东西，先看 `CORE_NAMES` 上面那段判据：往**后面**加，不动前部。
 */
const CATALOG = {
  console: {
    what: '控制面其余入口：开户、确保服务、列 agent/会话、解绑、移除身份卡',
    names: ['open_account', 'console_ensure', 'console_list_agents', 'console_list_sessions', 'console_unbind_session', 'console_remove_agent'],
  },
  memory: {
    what: '记忆库其余入口：列类目、改条目、注入预算、短期池、情绪上报、换会话（交接那条链的最后一步）',
    // ⚠️ `console_switch_session` 归在这里是用户 2026-11-22 定的：「写交接、换会话、读交接是一条链」。
    //    它不属于记忆库数据，但归口在这条链上。要挪走随时能挪，代价是动一次前部。
    names: ['memory_list', 'memory_edit', 'memory_budget', 'pool_write', 'pool_search', 'feel', 'console_switch_session'],
  },
  office: {
    what: '办公室其余入口：成员卡、发消息、发图',
    names: ['office_members', 'office_send', 'office_send_image'],
  },
  bili: {
    // ⚠️ B 站不是"一堆工具"，是**一个工具 + 一张操作表**（见 `BILI_OPS`）。
    //    它的目录由 `bili_ops` 出（op 清单），`console_catalog({group:"bili"})`
    //    只负责指路，别把 op 抄成一个个工具名塞进来 —— 那等于把前部又撑大。
    what: 'B 站全部操作走 bili_call 的 op 参数；清单用 bili_ops 查（不是一个个工具）',
    names: [],
    seeAlso: ['bili_ops'],
    callTool: 'bili_call',
  },
  douyin: {
    what: '抖音全部操作走 douyin_call 的 op 参数；清单用 douyin_ops 查（写操作与 AI 分身受开关保护）',
    names: [],
    seeAlso: ['douyin_ops'],
    callTool: 'douyin_call',
  },
}

/** 前部发出去的那一组：**就是 CORE_NAMES，再无别的**。 */
function visibleToolNames() {
  return new Set(CORE_NAMES)
}

/**
 * 按可见集合过滤一遍工具定义。
 *
 * ⚠️⚠️ 顺序稳定性是硬要求：同一组名字永远产出**同一串字节**。
 *    这既是缓存友好的前提，也是"前部永不改动"能被测试检查出来的基础。
 * ⚠️ 目录工具（`CATALOG_TOOL`）**不在 `TOOLS` 数组里**（它是元工具，不进"可选全集"），
 *    所以这里要单独把它按 CORE 里的位置补进来 —— 漏了它模型就看不见还有哪些工具。
 */
function visibleTools() {
  const allow = visibleToolNames()
  const list = TOOLS.filter((t) => allow.has(t.name))
  if (allow.has(CATALOG_TOOL.name)) list.push(CATALOG_TOOL)
  return list
}

/** 把一份工具定义压成「名字 + 一句 + 参数名」，用于目录类返回。 */
function briefOf(name) {
  const t = TOOL_MAP.get(name)
  if (!t) return null
  const props = (t.inputSchema && t.inputSchema.properties) || {}
  const req = new Set((t.inputSchema && t.inputSchema.required) || [])
  return {
    name,
    what: String(t.description || '').replace(/\s+/g, ' ').split(/[。；;]/)[0].slice(0, 60),
    args: Object.keys(props).map((k) => (req.has(k) ? k : `${k}?`)).join(' '),
  }
}

/**
 * 目录口：列出某个域里**不在前部**的工具，并说明怎么调。
 *
 * ⭐ 这是"往后面加"的落点（用户原话：「有新的就是往后面加的」）：
 *    返回值进的是会话消息流末尾，**不动 `tools` 前部**，所以**不破缓存**。
 *
 * ⚠️ 不再有 `tools_load`（2026-11-20 删掉）。它干的事是"换前部"，
 *    而那正是破缓存的唯一原因 —— 见 `CORE_NAMES` 上面那段判据。
 */
function catalogTool(group) {
  const g = CATALOG[group]
  if (!g) {
    hardFail('bad-args', `没有这个目录：${group}（有：${Object.keys(CATALOG).join(' / ')}）`)
  }
  const out = {
    ok: true,
    group,
    what: g.what,
    tools: g.names.map(briefOf).filter(Boolean),
    howToCall: '按名字直接调；参数见上面的 args（`?` 结尾的是可选）。',
    note: '这些工具不在开机常驻集里（省钱：前部越小，每轮越便宜），但它们是活的，随时可调。',
  }
  // ⚠️ 有的域"目录在别处"（B 站的那些 op 在 `bili_ops` 那个工具里，不在工具名上）。
  //    只指路、不抄一份 —— 抄一份就是第二个正本，必然漂。
  if (Array.isArray(g.seeAlso) && g.seeAlso.length) {
    out.seeAlso = g.seeAlso
    out.howToCall = `这个域没有独立工具：调 ${g.seeAlso.join(' / ')} 看清单，再按清单用 ${g.callTool || 'bili_call'} 的 op 参数走。`
  }
  // ⚠️⚠️ 记忆库那一批**不能按名字直接调**（2026-11-22 实撞并修）：
  //    宿主（DSH `dsh-tools`）在 tools/call 到达 MCP 之前就按自己的工具表挡掉，
  //    回 `unknown tool "mcp__…__pool_search"`。所以这一域统一走 `memory_call` 转发。
  //    ⚠️ 这段文案必须跟着实现改 —— 文案说"直接调"，人就会照着调一次错一次。
  //      刚才这一轮就是这么撞的：目录说直接调，实际全 unknown tool。
  if (group === 'memory') {
    out.howToCall = '⚠️ 这一域的工具**不能按名字直接调**（宿主会回 unknown tool）。'
      + '统一走 memory_call：memory_call({tool:"<名字>", args:{…}})；参数见上面的 args。'
      + '常驻的 memory_search / memory_get / memory_write 直接调即可，不用过这里。'
    out.note = '这些工具不在开机常驻集里（省钱：前部越小，每轮越便宜）。'
      + '它们靠 memory_call 转发调用，不是被藏起来。'
  }
  return out
}

/**
 * 目录工具 —— **在后面给目录，不动前部**。
 *
 * ⚠️ 名字里不带 `tools_load`：那个名字背后是一套"换前部"的机制，已经删了。
 *    这个只读、幂等、返回内容进会话末尾，**调多少次都不破缓存**。
 */
const CATALOG_TOOL = {
  name: 'console_catalog',
  description: '查各域非前部工具及用法（只读，不改变前部工具表）。域：console / memory / office / bili / douyin。',
  inputSchema: {
    type: 'object',
    properties: {
      group: { type: 'string', enum: Object.keys(CATALOG), description: '域：console / memory / office / bili / douyin' },
    },
    required: [],
  },
  handler: async ({ group }) => {
    if (!group) {
      return {
        ok: true,
        resident: CORE_NAMES,
        note: '这些是开机常驻的（请求前部，永不改动）。其余工具在目录里，按名字直接调即可。',
        domains: Object.entries(CATALOG).map(([name, g]) => ({
          group: name,
          what: g.what,
          count: g.names.length,
        })),
        hint: '看某个域的具体工具：console_catalog({group:"office"})',
      }
    }
    return catalogTool(group)
  },
}

// 把目录工具挂进 TOOL_MAP（不进 TOOLS —— TOOLS 是"可选全集"，它属于元工具）
TOOL_MAP.set(CATALOG_TOOL.name, CATALOG_TOOL)

// ─────────────── JSON-RPC 骨架 ───────────────

function send(obj) {
  process.stdout.write(JSON.stringify(obj) + '\n')
}

function ok(id, result) { send({ jsonrpc: '2.0', id, result }) }
function fail(id, code, message, data) {
  send({ jsonrpc: '2.0', id, error: { code, message, ...(data ? { data } : {}) } })
}

/**
 * 告诉宿主「我的工具表变了，来重拉」。
 *
 * ⚠️ 这是 MCP 标准通知，不是私有扩展 —— 任何按规范实现的宿主都该响应。
 *    实测（2026-11-20）宿主侧收到就重拉 tools/list 并重注册，不需要重启。
 *
 * @returns {boolean} 发出去就 true（宿主是否照做由它的日志判定，这里看不见）
 */
function notifyToolListChanged() {
  send({ jsonrpc: '2.0', method: 'notifications/tools/list_changed', params: {} })
  return true
}

async function handle(msg) {
  const { id, method, params } = msg
  if (method === 'initialize') {
    return ok(id, {
      protocolVersion: PROTOCOL_VERSION,
      // ⭐ 2026-11-20 改：false → true。
      //    原来声明 false，等于告诉宿主「我的工具表整场不会变」⇒ 宿主根本不挂
      //    notifications/tools/list_changed 的监听（DSH 的判据在
      //    @modelcontextprotocol/client 的 _setupListChangedHandlers：
      //    `if (config.tools && this._serverCapabilities?.tools?.listChanged)`）。
      //    声明 true 之后宿主才会在收到通知时重拉 tools/list 并重注册。
      //    实测（2026-11-20，用宿主同一份 SDK + 假 server）：
      //      声明 true  → 服务端一发通知，客户端立刻重拉，1 个变 3 个；
      //      声明 false → 同一个 server 同样扩表，客户端 onChanged 触发 0 次，看不见。
      //    ⚠️ 改成 true 只是「允许」变；真正变之前必须先发通知，否则宿主不会来拉。
      capabilities: { tools: { listChanged: true } },
      serverInfo: SERVER_INFO,
    })
  }
  if (method === 'notifications/initialized' || method === 'initialized') {
    // ⭐ 握手完成 = 宿主真的在用我了 ⇒ 开始发心跳（见 `startHeartbeat` 那段）。
    //    放在这里而不是模块顶层：没握手就说明这次进程根本没接上宿主，
    //    那种情况下报心跳只会给办公室里造一个"从没干过活却一直在线"的假成员。
    startHeartbeat()
    return
  }
  if (method === 'ping') return ok(id, {})

  if (method === 'tools/list') {
    // ⭐ 前部 = `CORE_NAMES` 那一组，**一次定死**。
    //    这里**绝不能**按某种"状态"过滤 —— 一过滤就意味着这串字节会变，
    //    而它一变，整个前缀缓存就废（见上面 v1/v2/v3 那段）。
    //    ⇒ 要加工具就改 `CORE_NAMES`（慎重，加之前先问"每场都真会用到吗"）。
    return ok(id, {
      tools: visibleTools().map((t) => ({
        name: t.name,
        description: t.description,
        inputSchema: t.inputSchema,
      })),
    })
  }

  if (method === 'tools/call') {
    const name = params && params.name
    const args = (params && params.arguments) || {}
    const tool = TOOL_MAP.get(name)
    if (!tool) return fail(id, -32602, `没有这个工具：${name}`)
    try {
      const result = await tool.handler(args)
      return ok(id, {
        content: [{ type: 'text', text: JSON.stringify(result, null, 2) }],
        // 结构化结果留给支持的宿主；不支持的会忽略
        structuredContent: result,
      })
    } catch (e) {
      // 工具执行失败要作为工具结果返回（不是 JSON-RPC 错误），
      // 否则宿主会当成协议故障而不是"这次调用失败了"。
      const payload = {
        ok: false,
        // ⚠️ 原来写的 `e.status === 4` 是错的：HTTP 状态码不会等于 4。
        //    照那个写法任何错误都会标成 backend-error，包括"你参数不对"这种 4xx ——
        //    调用方分不清"我调错了"和"后端坏了"，处置完全不一样。
        //
        // ⭐ 2026-11-19 加 `e.toolCode`：工具自己判定的硬失败（不是图、太大、参数给了多个）
        //    没有 HTTP 状态可依据，只能靠抛出来的错误携带一个码。
        //    没有它这些失败会被一律标成 backend-error，看起来像"后端坏了"，
        //    实际是"我调错了" —— 两种处置完全不同。
        code: e.toolCode || ((e.status >= 400 && e.status < 500) ? 'client-error' : 'backend-error'),
        error: String((e && e.message) || e),
        httpStatus: e.status || null,
        detail: e.body || null,
      }
      return ok(id, {
        content: [{ type: 'text', text: JSON.stringify(payload, null, 2) }],
        structuredContent: payload,
        isError: true,
      })
    }
  }

  return fail(id, -32601, `不支持的方法：${method}`)
}

const rl = createInterface({ input: process.stdin, crlfDelay: Infinity })
rl.on('line', async (line) => {
  const t = line.trim()
  if (!t) return
  let msg
  try { msg = JSON.parse(t) } catch {
    return send({ jsonrpc: '2.0', id: null, error: { code: -32700, message: '不是合法 JSON' } })
  }
  // 通知（没有 id）不需要回包
  try { await handle(msg) } catch (e) {
    if (msg && msg.id !== undefined) fail(msg.id, -32603, String((e && e.message) || e))
  }
})

rl.on('close', () => process.exit(0))
