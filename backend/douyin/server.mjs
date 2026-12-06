// 抖音后端 HTTP 入口（零第三方依赖，对齐 backend/bili/server.mjs）
//
// 职责：
//   · 在本机 Windows 托管 douyin-open-cli.exe，统一持有登录态与功能开关
//   · 全员（含远程 Dot）经统一 MCP 调业务接口，凭据不出本机
//   · 默认端口 19396（DOUYIN_PORT），数据目录 <CONSOLE_DATA_ROOT>/douyin（DOUYIN_DATA_DIR）

import { createServer } from 'node:http'
import { join } from 'node:path'
import { mkdirSync, readFileSync, existsSync } from 'node:fs'
import { loadDouyinConfig, saveDouyinConfig, checkOpAllowed, SWITCHES } from './lib/settings.mjs'
import { probeCliInfo, refreshCliVersion, runCli, runAuthCompleteSerial, getLastQr, appendFlags } from './lib/cli.mjs'

const PORT = Number(process.env.DOUYIN_PORT || 19396)
const DATA_DIR = process.env.DOUYIN_DATA_DIR
  || join(process.env.CONSOLE_DATA_ROOT || '', 'douyin')

mkdirSync(DATA_DIR, { recursive: true })

/**
 * 内部凭条校验（改配置这类"管理入口"动作要求）。
 *
 * ⚠️ 2026-12-05 加（修复方案第 6 块「修改配置限管理入口」）：
 *    原来 `POST /api/config` **没有任何凭据校验** —— 后端只绑 127.0.0.1，
 *    所以本机任意进程都能改抖音开关（包括把 write 打开）。
 *    办公室那边有 `isInternalCall()`（bridge.js:2475），这里照同一口径补一条。
 *
 * 凭条从 `<CONSOLE_DATA_ROOT>/control/internal.token` 读（与 shared/env.mjs 的
 * INTERNAL_TOKEN_FILE 同源）。也接受环境变量直接给的那种（测试/特殊部署用）。
 * ⚠️ 读不到凭条文件 ⇒ **一律拒**（保守）：没有明确凭据就不许改配置。
 */
function expectedInternalToken() {
  if (process.env.CONSOLE_INTERNAL_TOKEN) return String(process.env.CONSOLE_INTERNAL_TOKEN)
  const root = process.env.CONSOLE_DATA_ROOT || ''
  if (!root) return ''
  try {
    return readFileSync(join(root, 'control', 'internal.token'), 'utf8').trim()
  } catch { return '' }
}

/** @returns {{ok:boolean, reason:string}} */
function isInternalCall(req) {
  const want = expectedInternalToken()
  if (!want) return { ok: false, reason: '服务器上没有可用凭条，拒绝管理操作' }
  const got = String(req.headers['x-console-internal'] || '')
  if (!got) return { ok: false, reason: '缺 x-console-internal 凭条' }
  // 定长比较，避免按字符提前退出泄露长度信息
  if (got.length !== want.length) return { ok: false, reason: '凭条不匹配' }
  let diff = 0
  for (let i = 0; i < want.length; i += 1) diff |= got.charCodeAt(i) ^ want.charCodeAt(i)
  return diff === 0 ? { ok: true, reason: '' } : { ok: false, reason: '凭条不匹配' }
}

/**
 * pathname（去掉 `/api/` 前缀）→ 操作名。唯一正本。
 * 所有业务接口都必须在此登记，否则无法通过开关检查。
 */
export const PATH_TO_OP = {
  'auth/status': 'auth_status',
  'auth/login/begin': 'auth_login_begin',
  'auth/login/complete': 'auth_login_complete',
  'auth/logout': 'auth_logout',

  'search/all': 'search_all',
  'search/video': 'search_video',
  'search/image-text': 'search_image_text',
  'search/users': 'search_users',

  'video/list': 'video_list',
  'video/get': 'video_get',
  'video/text': 'video_text',
  'video/upload': 'video_upload',
  'video/upload-image': 'video_upload_image',
  'video/publish': 'video_publish',

  'comment/list': 'comment_list',
  'comment/reply-list': 'comment_reply_list',
  'comment/create': 'comment_create',
  'comment/reply': 'comment_reply',

  'user/profile': 'user_profile',
  'user/follower-count': 'user_follower_count',
  'user/likes': 'user_likes',
  'user/favorites': 'user_favorites',
  'user/following': 'user_following',
  'user/mutuals': 'user_mutuals',

  'history/video': 'history_video',
  'history/live': 'history_live',
  'history/comment': 'history_comment',
  'history/search': 'history_search',

  'avatar/call': 'avatar_call',

  'cli/version': 'cli_version',
  'cli/check-update': 'cli_check_update',
}

const startedAt = Date.now()

function json(res, code, obj) {
  const body = JSON.stringify(obj)
  res.writeHead(code, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': Buffer.byteLength(body),
    'cache-control': 'no-store',
  })
  res.end(body)
}

const MAX_BODY = 5 * 1024 * 1024
function readBody(req) {
  return new Promise((resolve, reject) => {
    let size = 0
    const chunks = []
    req.on('data', (c) => {
      size += c.length
      if (size > MAX_BODY) {
        reject(new Error(`请求体超过 ${MAX_BODY} 字节`))
        req.destroy()
        return
      }
      chunks.push(c)
    })
    req.on('end', () => {
      const raw = Buffer.concat(chunks).toString('utf8')
      if (!raw) return resolve({})
      try { resolve(JSON.parse(raw)) } catch { reject(new Error('请求体不是合法 JSON')) }
    })
    req.on('error', reject)
  })
}

async function dispatchBusiness(op, body) {
  const dataOpt = body?.data !== undefined ? { data: body.data } : {}

  switch (op) {
    // ── 认证 ──
    case 'auth_status':
      return runCli(DATA_DIR, ['auth', 'status'], { timeoutMs: 45000 })
    case 'auth_login_begin': {
      const args = ['auth', 'login', '--begin']
      if (body.force) args.push('--force')
      return runCli(DATA_DIR, args, { timeoutMs: 45000 })
    }
    case 'auth_login_complete':
      return runAuthCompleteSerial(DATA_DIR, { timeoutMs: 45000 })
    case 'auth_logout':
      return runCli(DATA_DIR, ['auth', 'logout'], { timeoutMs: 30000 })

    // ── 搜索 ──
    case 'search_all':
    case 'search_video':
    case 'search_image_text':
    case 'search_users': {
      const sub = {
        search_all: 'all',
        search_video: 'video',
        search_image_text: 'image-text',
        search_users: 'users',
      }[op]
      const args = ['search', sub]
      appendFlags(args, body, {
        keyword: '--keyword',
        count: '--count',
        offset: '--offset',
        sortType: '--sort-type',
        publishTime: '--publish-time',
        searchId: '--search-id',
      })
      return runCli(DATA_DIR, args, dataOpt)
    }

    // ── 作品（读）──
    case 'video_list': {
      const args = ['video', 'list']
      appendFlags(args, body, { count: '--count', cursor: '--cursor' })
      return runCli(DATA_DIR, args, dataOpt)
    }
    case 'video_get': {
      const args = ['video', 'get']
      appendFlags(args, body, { videoId: '--video-id', itemId: '--video-id' })
      return runCli(DATA_DIR, args, dataOpt)
    }
    case 'video_text': {
      const args = ['video', 'text']
      appendFlags(args, body, { videoId: '--video-id', itemId: '--video-id' })
      return runCli(DATA_DIR, args, dataOpt)
    }

    // ── 作品（写）──
    case 'video_upload': {
      const args = ['video', 'upload']
      appendFlags(args, body, { file: '--file', dryRun: '--dry-run', yes: '--yes' })
      return runCli(DATA_DIR, args, { ...dataOpt, timeoutMs: 180000 })
    }
    case 'video_upload_image': {
      const args = ['video', 'upload-image']
      appendFlags(args, body, { file: '--file', dryRun: '--dry-run', yes: '--yes' })
      return runCli(DATA_DIR, args, { ...dataOpt, timeoutMs: 90000 })
    }
    case 'video_publish': {
      const args = ['video', 'publish']
      appendFlags(args, body, {
        file: '--file',
        videoId: '--video-id',
        text: '--text',
        title: '--title',
        coverImageId: '--cover-image-id',
        dryRun: '--dry-run',
        yes: '--yes',
      })
      return runCli(DATA_DIR, args, { ...dataOpt, timeoutMs: 180000 })
    }

    // ── 评论 ──
    case 'comment_list': {
      const args = ['comment', 'list']
      appendFlags(args, body, {
        videoId: '--video-id',
        itemId: '--video-id',
        pageSize: '--page-size',
        count: '--page-size',
        pageToken: '--page-token',
        cursor: '--page-token',
      })
      return runCli(DATA_DIR, args, dataOpt)
    }
    case 'comment_reply_list': {
      const args = ['comment', 'reply-list']
      appendFlags(args, body, {
        videoId: '--video-id',
        itemId: '--video-id',
        commentId: '--comment-id',
        pageSize: '--page-size',
        count: '--page-size',
        pageToken: '--page-token',
        cursor: '--page-token',
      })
      return runCli(DATA_DIR, args, dataOpt)
    }
    case 'comment_create': {
      const args = ['comment', 'create']
      appendFlags(args, body, { itemId: '--item-id', content: '--content', dryRun: '--dry-run', yes: '--yes' })
      return runCli(DATA_DIR, args, dataOpt)
    }
    case 'comment_reply': {
      const args = ['comment', 'reply']
      appendFlags(args, body, {
        itemId: '--item-id',
        commentId: '--comment-id',
        content: '--content',
        dryRun: '--dry-run',
        yes: '--yes',
      })
      return runCli(DATA_DIR, args, dataOpt)
    }

    // ── 用户与历史 ──
    case 'user_profile':
      return runCli(DATA_DIR, ['user', 'profile'], dataOpt)
    case 'user_follower_count':
      return runCli(DATA_DIR, ['user', 'follower-count'], dataOpt)
    case 'user_likes':
    case 'user_favorites':
    case 'user_following':
    case 'user_mutuals': {
      const sub = op.replace('user_', '')
      const args = ['user', sub]
      appendFlags(args, body, { count: '--count', cursor: '--cursor' })
      return runCli(DATA_DIR, args, dataOpt)
    }
    case 'history_video':
    case 'history_live':
    case 'history_comment':
    case 'history_search': {
      const sub = op.replace('history_', '')
      const args = ['history', sub]
      appendFlags(args, body, {
        count: '--count',
        cursor: '--cursor',
        startTime: '--start-time',
        endTime: '--end-time',
      })
      return runCli(DATA_DIR, args, dataOpt)
    }

    // ── AI 分身（统一受控转发，仅允许 avatar / high-code-avatar 前缀）──
    case 'avatar_call': {
      const rawArgs = Array.isArray(body.args) ? body.args.map(String) : []
      if (!rawArgs.length || (rawArgs[0] !== 'avatar' && rawArgs[0] !== 'high-code-avatar')) {
        return { ok: false, code: 'bad-args', error: 'avatar_call 的 args 必须以 avatar 或 high-code-avatar 开头' }
      }
      return runCli(DATA_DIR, rawArgs, dataOpt)
    }

    // ── CLI 自检 ──
    case 'cli_version':
      return runCli(DATA_DIR, ['--version'], { timeoutMs: 30000 })
    case 'cli_check_update':
      return runCli(DATA_DIR, ['self', 'update', '--check'], { timeoutMs: 45000 })

    default:
      return { ok: false, code: 'not-found', error: `未实现的操作：${op}` }
  }
}

const server = createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1')
  const pathname = url.pathname
  const method = req.method || 'GET'

  try {
    // 健康检查：快速返回，供 supervisor/probe.mjs 800ms 内识别
    if (method === 'GET' && pathname === '/health') {
      const cli = probeCliInfo(DATA_DIR)
      return json(res, 200, {
        ok: true,
        service: 'douyin',
        pid: process.pid,
        dataRoot: DATA_DIR,
        startedAt: new Date(startedAt).toISOString(),
        uptimeMs: Date.now() - startedAt,
        cli,
      })
    }

    if (method === 'GET' && pathname === '/api/status') {
      const cli = probeCliInfo(DATA_DIR)
      const out = {
        ok: true,
        service: 'douyin',
        cli,
        uptimeMs: Date.now() - startedAt,
        config: loadDouyinConfig(DATA_DIR),
        qr: getLastQr(),
      }
      if (url.searchParams.get('checkAuth') === '1' && cli.installed) {
        out.auth = await runCli(DATA_DIR, ['auth', 'status'], { timeoutMs: 45000 })
      }
      return json(res, 200, out)
    }

    // 功能开关（不受开关本身约束）
    if (method === 'GET' && pathname === '/api/config') {
      return json(res, 200, {
        ok: true,
        config: loadDouyinConfig(DATA_DIR),
        switches: SWITCHES,
      })
    }
    if (method === 'POST' && pathname === '/api/config') {
      // ⚠️ 2026-12-05 加：改配置属管理动作，要内部凭条（方案第 6 块「修改配置限管理入口」）
      const gate = isInternalCall(req)
      if (!gate.ok) {
        return json(res, 403, { ok: false, error: `改配置需要内部凭条：${gate.reason}` })
      }
      const body = await readBody(req)
      const r = saveDouyinConfig(DATA_DIR, body)
      return json(res, r.ok ? 200 : 400, r)
    }

    // 最近一次扫码登录生成的二维码 PNG（供桌面端直接渲染）
    if (method === 'GET' && pathname === '/api/qr') {
      const qr = getLastQr()
      if (!qr || !existsSync(qr.path)) {
        return json(res, 404, { ok: false, error: '当前没有可用的登录二维码，请先调用 auth_login_begin' })
      }
      const buf = readFileSync(qr.path)
      res.writeHead(200, {
        'content-type': 'image/png',
        'content-length': buf.length,
        'cache-control': 'no-store',
      })
      return res.end(buf)
    }

    // 业务接口：统一经 PATH_TO_OP + 开关拦截
    if (pathname.startsWith('/api/')) {
      const rel = pathname.slice('/api/'.length)
      const op = PATH_TO_OP[rel]
      if (!op) {
        return json(res, 404, { ok: false, error: `未知路由：${pathname}` })
      }
      const allowed = checkOpAllowed(DATA_DIR, op)
      if (!allowed.ok) {
        return json(res, 403, { ok: false, code: 'switch-disabled', error: allowed.reason, switch: allowed.switchKey })
      }
      const body = method === 'GET' ? {} : await readBody(req)
      const result = await dispatchBusiness(op, body)
      return json(res, 200, result)
    }

    return json(res, 404, { ok: false, error: `未找到路由：${pathname}` })
  } catch (e) {
    return json(res, 500, { ok: false, error: String((e && e.message) || e) })
  }
})

server.listen(PORT, '127.0.0.1', () => {
  process.stdout.write(`[douyin] listening on http://127.0.0.1:${PORT} (data=${DATA_DIR})\n`)
  refreshCliVersion(DATA_DIR).catch(() => {})
})
