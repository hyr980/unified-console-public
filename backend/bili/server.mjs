// B 站后端的 HTTP 入口（零第三方依赖，手搓路由）。
//
// ⭐ 它为什么单独成一个后端（2026-11-20 用户定：「正常把你们接到 B 站，控制台里面肯定要另外起一个后端的」）：
//   · 登录态是**一份共享资源**：三个 agent 共用同一个 B 站账号，凭据只有一份，必须有个地方统一持有
//   · B 站接口有**风控与限流**：WBI 签名、频次冷却、缓存 —— 三个 agent 各自直连必然互相踩
//   · 这些都不能塞进 `control/mcp.mjs`：那是个薄壳（见它文件头，"不自己开库、不自己检索"）
//
// ⚠️ 与办公室的关系：**只有唤醒走办公室那条通道**，其余完全独立。
//   B 站后端不碰 office 的数据根，office 也不碰它。
//
// ⚠️ 端口 19394（实测空闲，2026-11-20）。
//   19392 = 前端 Agent 宿主  19393 = codex 唤醒守护旧端口  19395 = 控制面  19391 = 记忆库
//
// 环境：
//   BILI_DATA_DIR   数据根（默认 <CONSOLE_DATA_ROOT>/bili；独立起时可用它单独指）
//   BILI_PORT       监听端口（默认 19394）

import { createServer } from 'node:http'
import { join } from 'node:path'
import { mkdirSync, readFileSync, writeFileSync, existsSync } from 'node:fs'
import { biliView, biliSubtitles, bilisearch, biliComments, biliDanmaku, biliFrames, hasSubtitle, biliRecommend, biliImage, killAllFfmpeg } from './lib/api.mjs'
import {
  markSeen, listSeen, hasSeen, loadProfile, updateProfile, writeDigest, listDigests,
} from './lib/per-agent.mjs'
import { pickForAgent } from './lib/pick.mjs'
import { qrGenerate, qrPoll } from './lib/login.mjs'
import { credentialStatus } from './lib/credential.mjs'
import { loadBiliConfig, saveBiliConfig, checkOpAllowed, SWITCHES } from './lib/settings.mjs'
import { imSessions, imMessages, imUnread, imInbox, imSend, imCheckAndNotify, imWatchState, startImWatch, stopImWatch } from './lib/im.mjs'

const PORT = Number(process.env.BILI_PORT || 19394)
const DATA_DIR = process.env.BILI_DATA_DIR
  || join(process.env.CONSOLE_DATA_ROOT || '', 'bili')

mkdirSync(DATA_DIR, { recursive: true })

/**
 * pathname → 操作名。**唯一正本**：开关拦截只读这一张。
 *
 * ⚠️ 新增接口时**必须**在这里登记，否则它不受任何开关约束（会静默绕过）。
 *    这条由 `tools/test-bili-switches.mjs` 反向检查：源码里出现的每个
 *    `/api/xxx` 都必须在这张表里有对应项，漏一个就红。
 */
const PATH_TO_OP = {
  video: 'video',
  subtitle: 'subtitle',
  'subtitle/has': 'subtitle_has',
  search: 'search',
  comments: 'comments',
  danmaku: 'danmaku',
  frames: 'frames',
  recommend: 'recommend',
  'im/sessions': 'im_sessions',
  'im/messages': 'im_messages',
  'im/unread': 'im_unread',
  'im/inbox': 'im_inbox',
  'im/send': 'im_send',
  'im/check': 'im_check',
  'im/watch': 'im_watch',
  'im/watch/state': 'im_watch',
  'seen/mark': 'seen_mark',
  'seen/list': 'seen_list',
  'seen/has': 'seen_has',
  'profile/get': 'profile_get',
  'profile/update': 'profile_update',
  'digest/write': 'digest_write',
  'digest/list': 'digest_list',
  pick: 'pick',
  'login/qr': 'login_qr',
  'login/poll': 'login_poll',
}

const startedAt = Date.now()

/**
 * 取"要几条"。**唯一正本**：别再在路由里各自写 `body.limit`。
 *
 * ⚠️ 为什么要有它（2026-12-05 修的真 bug）：
 *    桌面端 `BiliApiClient.GetRecommendAsync` 一直发的是 `count`，
 *    而 `/api/recommend` 只读 `limit` ⇒ `count` 被**静默忽略**，
 *    传 `count:20` 实际永远拿默认 12 条，界面上看不出任何报错。
 *
 * 优先级规则（写死，不靠运气）：`limit` 有值就用 `limit`；否则用 `count`；
 *    都没有 ⇒ 返回 `undefined`，交给被调函数的默认值。
 *    ⇒ 同时传两个且都有值：**`limit` 赢**（`limit` 是这个接口的正式名，
 *      `count` 只是历史别名；让别名的语义随正式名走才不会有第三种结果）。
 *
 * ⚠️ 空串/`null`/`undefined` 算"没给"：`??` 不能直接连着用（`''` 会被当成有值，
 *    交给下层 `Number('')||默认` 虽然也能落到默认值，但那是**碰巧**，不是规则）。
 */
function readLimit(body, ...names) {
  for (const n of names) {
    const v = body?.[n]
    if (v === undefined || v === null || v === '') continue
    return v
  }
  return undefined
}

/** 统一的响应：所有成功都长这样，前端/调用方只需要认 `ok` */
function json(res, code, obj) {
  const body = JSON.stringify(obj)
  res.writeHead(code, {
    'content-type': 'application/json; charset=utf-8',
    'content-length': Buffer.byteLength(body),
    'cache-control': 'no-store',
  })
  res.end(body)
}

/** 读请求体（带大小闸：B 站那边用不上大请求，5MB 已经远超需要） */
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

const server = createServer(async (req, res) => {
  const url = new URL(req.url, 'http://127.0.0.1')
  const pathname = url.pathname
  const method = req.method || 'GET'

  try {
    // ⭐ 健康检查 —— 判据与另外两路一致（见 supervisor/probe.mjs）：
    //    service 自报本服务名、dataRoot 自报数据根，托管靠这两条认"是不是我这套"。
    if (method === 'GET' && pathname === '/health') {
      return json(res, 200, {
        ok: true,
        service: 'bili',
        pid: process.pid,
        dataRoot: DATA_DIR,
        startedAt: new Date(startedAt).toISOString(),
        uptimeMs: Date.now() - startedAt,
        // ⚠️ 登录态**不算**就绪判据里的"必须项**：没登录也能查视频信息。
        //    这里只是如实报出来，别拿它当 alive 的意思。
        credential: credentialStatus(DATA_DIR),
      })
    }

    if (method === 'GET' && pathname === '/api/status') {
      return json(res, 200, {
        ok: true,
        service: 'bili',
        credential: credentialStatus(DATA_DIR),
        uptimeMs: Date.now() - startedAt,
        // ⭐ 2026-11-20：把开关一起报出来 —— 前端"为什么不能用"只要看这一处
        config: loadBiliConfig(DATA_DIR),
      })
    }

    // ─────────────── 功能开关（2026-11-20）───────────────
    //
    // ⚠️ 这两个口**不受开关本身约束**：`config_get` 永远能读（否则关了就没法再开回来），
    //    `config_set` 也不受约束（同理）。它们只做"读/写开关"这件事。
    if (method === 'GET' && pathname === '/api/config') {
      return json(res, 200, {
        ok: true,
        config: loadBiliConfig(DATA_DIR),
        switches: SWITCHES,
      })
    }
    if (method === 'POST' && pathname === '/api/config') {
      const body = await readBody(req)
      const r = saveBiliConfig(DATA_DIR, body && typeof body === 'object' ? body : {})
      if (!r.ok) return json(res, 400, { ok: false, error: r.error })
      return json(res, 200, { ok: true, config: r.config, changed: r.changed, switches: SWITCHES })
    }

    // ─────────────── 图片代理（2026-11-20）───────────────
    //
    // ⚠️ 这个口返回的是**图片二进制**，不是 JSON —— 别走 `json()`。
    // ⚠️ 它**不受开关约束**：关掉"看视频"只是不让刷内容，
    //    封面是已经拿到的列表的一部分，拦了反而让界面变成一片空白。
    //    只受白名单约束（见 `biliImage`）。
    if (method === 'GET' && pathname === '/api/image') {
      const target = url.searchParams.get('url') || ''
      const r = await biliImage(target)
      if (!r.ok) {
        // 失败用 400/502 但回 JSON —— 前端 Image 加载失败时看不到正文，这样排查方便
        // ⚠️ 分档要按"谁的错"：
        //    400 = 调用方给的东西不对（没给地址/地址不合法/协议不对/域名不在白名单）
        //    502 = 我们的错或对面的错（取回来是空的、对面回的不是图片）
        //    原来漏了 bad-protocol ⇒ 它掉进 502，看着像"服务坏了"，其实是参数错。
        const clientErr = ['host-not-allowed', 'bad-url', 'no-url', 'bad-protocol']
        return json(res, clientErr.includes(r.code) ? 400 : 502, { ok: false, code: r.code, error: r.error })
      }
      res.writeHead(200, {
        'content-type': r.contentType,
        'content-length': r.buf.length,
        // ⭐ 图床图片本身不变，让前端缓存住，别每次刷新都回来要一遍
        'cache-control': 'public, max-age=86400',
      })
      return res.end(r.buf)
    }

    // ─────────────── 业务口 ───────────────
    //
    // ⭐ 2026-11-20：**开关在这一处统一判，不散到每个接口里**。
    //    散着写必然漏（新增一个接口时忘了加判据，它就绕过开关了）；
    //    这里一张表把 pathname 映射到 op，`checkOpAllowed` 拿着这张表判。
    //    ⚠️ 表里没有的 pathname 不拦 —— 上面那些 config/health 口本该免疫。
    {
      const op = PATH_TO_OP[pathname.replace(/^\/api\//, '')]
      if (op) {
        const gate = checkOpAllowed(loadBiliConfig(DATA_DIR), op)
        if (!gate.allowed) {
          return json(res, 403, {
            ok: false,
            code: 'switch-off',
            switch: gate.switch,
            error: `${gate.reason}（去设置页把它打开）`,
          })
        }
      }
    }

    // 视频基本信息
    if (method === 'POST' && pathname === '/api/video') {
      const body = await readBody(req)
      const r = await biliView(body.bvid || body.url, { dataDir: DATA_DIR })
      return json(res, 200, r)
    }

    // 字幕全文
    if (method === 'POST' && pathname === '/api/subtitle') {
      const body = await readBody(req)
      const r = await biliSubtitles(body.bvid || body.url, {
        dataDir: DATA_DIR, cid: body.cid, part: body.part,
      })
      return json(res, 200, r)
    }

    // 搜索
    if (method === 'POST' && pathname === '/api/search') {
      const body = await readBody(req)
      const r = await bilisearch(body.keyword, {
        dataDir: DATA_DIR, page: body.page, limit: body.limit,
      })
      return json(res, 200, r)
    }

    // 评论
    if (method === 'POST' && pathname === '/api/comments') {
      const body = await readBody(req)
      const r = await biliComments(body.bvid || body.url, {
        dataDir: DATA_DIR, limit: body.limit, sort: body.sort,
      })
      return json(res, 200, r)
    }

    // 弹幕（免登录）
    if (method === 'POST' && pathname === '/api/danmaku') {
      const body = await readBody(req)
      const r = await biliDanmaku(body.bvid || body.url, {
        part: body.part, limit: body.limit, maxChars: body.maxChars,
      })
      return json(res, 200, r)
    }

    // ⭐ 这个视频有没有字幕（硬判据，`x/v2/subtitle/web/view` 回 2 字节＝没有）
    if (method === 'POST' && pathname === '/api/subtitle/has') {
      const body = await readBody(req)
      const r = await hasSubtitle(body.bvid || body.url, {
        dataDir: DATA_DIR, part: body.part,
      })
      return json(res, 200, r)
    }

    // 抽帧看画面（免登录，靠本机 ffmpeg）—— 这条慢，给足超时
    if (method === 'POST' && pathname === '/api/frames') {
      const body = await readBody(req)
      const r = await biliFrames(body.bvid || body.url, {
        at: body.at, part: body.part, width: body.width,
        outDir: body.outDir, prefix: body.prefix,
      })
      return json(res, 200, r)
    }

    // ⭐ 首页推荐流（要登录 + WBI）
    //
    // ⚠️ 这是**账号级**推荐：三家共用一个号 ⇒ 同时拿会一样。
    //    要"各自刷"走 `/api/pick`（那边用个人画像重排）。
    if (method === 'POST' && pathname === '/api/recommend') {
      const body = await readBody(req)
      const r = await biliRecommend({
        dataDir: DATA_DIR,
        freshIdx: body.freshIdx || body.fresh_idx,
        // ⚠️ 桌面端发的是 `count`（见 desktop/Services/BiliApiClient.cs:60-64），
        //    这里必须两个名字都认 —— 只认 `limit` 会让 `count` 被静默忽略。
        //    优先级：`limit` 优先、`count` 兜底（规则见 readLimit）。
        limit: readLimit(body, 'limit', 'count'),
        lastShowBvids: body.lastShowBvids || body.last_show_bvid,
      })
      return json(res, 200, r)
    }

    // ─────────── 私信（2026-11-21）───────────
    //
    // ⭐ 用户要的：「给刷 b 站加一个看私信功能，这样我直接在 b 站里就能发私信让你们看视频」
    //
    // ⚠️ 只读。这里**没有发私信的口** —— 发消息是以他的号对外说话，
    //    必须他逐次点头，不能因为它"只是多一个接口"就挂在读的口子后面。
    //    ⭐ 2026-11-21 改：他明确说了「那个号是我的，没事，你们爱发啥发啥」
    //       ⇒ 加了 `/api/im/send`（在下面），但**署名由服务端强制补**。
    // ⚠️ 实测（2026-11-21）：拉消息**不会**把未读标掉（前后 unread_count 都是 2），
    //    所以读是安全的。哪天这条变了，就等于我们偷看他的未读，必须回来改。
    if (method === 'POST' && pathname === '/api/im/sessions') {
      const body = await readBody(req)
      const r = await imSessions({ dataDir: DATA_DIR, count: body.count, onlyUnread: body.onlyUnread })
      return json(res, 200, r)
    }
    if (method === 'POST' && pathname === '/api/im/messages') {
      const body = await readBody(req)
      const r = await imMessages({
        dataDir: DATA_DIR, talkerId: body.talkerId, size: body.size, endSeqno: body.endSeqno,
      })
      return json(res, 200, r)
    }
    if (method === 'POST' && pathname === '/api/im/unread') {
      const r = await imUnread({ dataDir: DATA_DIR })
      return json(res, 200, r)
    }
    if (method === 'POST' && pathname === '/api/im/inbox') {
      const body = await readBody(req)
      const r = await imInbox({ dataDir: DATA_DIR, count: body.count, size: body.size })
      return json(res, 200, r)
    }

    // ⭐ 发私信（2026-11-21 用户：「那个号是我的，没事，你们爱发啥发啥」）
    //
    // ⚠️ 署名**由这里补**，不接受调用方自带：三个人共用一个号，缺了署名用户分不清谁是谁。
    //    `sender` 由 MCP 从自己的身份填（`x-console-agent`），后端只负责拼进去。
    if (method === 'POST' && pathname === '/api/im/send') {
      const body = await readBody(req)
      const r = await imSend({
        dataDir: DATA_DIR,
        talkerId: body.talkerId,
        text: body.text,
        sender: body.sender,
        sign: body.sign !== false,
        dry: body.dry === true,
      })
      return json(res, 200, r)
    }

    // 查一次有没有新私信（看守用的同一个函数，手动触发）
    if (method === 'POST' && pathname === '/api/im/check') {
      const body = await readBody(req)
      const r = await imCheckAndNotify({
        dataDir: DATA_DIR,
        targets: Array.isArray(body.targets) ? body.targets : undefined,
        notify: body.notify !== false,
        force: body.force === true,
      })
      return json(res, 200, r)
    }

    // 启停看守（排查用：能手动停掉那个定时器，不用重启整路）
    if (method === 'POST' && pathname === '/api/im/watch') {
      const body = await readBody(req)
      if (body.on === false) {
        stopImWatch()
        return json(res, 200, { ok: true, watching: false })
      }
      const r = startImWatch({
        dataDir: DATA_DIR,
        targets: Array.isArray(body.targets) ? body.targets : [],
        intervalMs: body.intervalMs,
      })
      return json(res, 200, { ...r, watching: true })
    }
    // 看守的运行账（定时器有没有在跑：`watching` + `ticks` 涨不涨）
    if (method === 'POST' && pathname === '/api/im/watch/state') {
      return json(res, 200, { ok: true, ...imWatchState() })
    }

    // ─────────── 每人一份（2026-11-20）───────────
    //
    // ⚠️ 这些口**必须**带 agentId：三个人的记录分开是硬约束，
    //    `agentId` 缺失/非法时 per-agent.mjs 会抛错（见那边 agentDir 的校验）。
    //    别在这里给个默认值兜底 —— 那样"忘了传"就会静默落进一个人的目录。

    // 记一条看片记录
    if (method === 'POST' && pathname === '/api/seen/mark') {
      const body = await readBody(req)
      return json(res, 200, markSeen(DATA_DIR, body.agentId, body))
    }
    // 列出某人看过的
    if (method === 'POST' && pathname === '/api/seen/list') {
      const body = await readBody(req)
      return json(res, 200, listSeen(DATA_DIR, body.agentId, { limit: body.limit }))
    }
    // 某人看过没有
    if (method === 'POST' && pathname === '/api/seen/has') {
      const body = await readBody(req)
      return json(res, 200, { ok: true, seen: hasSeen(DATA_DIR, body.agentId, body.bvid) })
    }

    // 读/改画像
    if (method === 'POST' && pathname === '/api/profile/get') {
      const body = await readBody(req)
      return json(res, 200, { ok: true, agentId: body.agentId, profile: loadProfile(DATA_DIR, body.agentId) })
    }
    if (method === 'POST' && pathname === '/api/profile/update') {
      const body = await readBody(req)
      return json(res, 200, updateProfile(DATA_DIR, body.agentId, {
        keywords: body.keywords, note: body.note,
      }))
    }

    // 写日报 / 列日报
    if (method === 'POST' && pathname === '/api/digest/write') {
      const body = await readBody(req)
      const r = writeDigest(DATA_DIR, body.agentId, {
        date: body.date, items: body.items, header: body.header,
      })
      // ⚠️ 2026-12-05（hajimi 经 dot #1210 定）：**保持旧 HTTP 状态码 200**，
      //    拒绝靠响应体里的显式 `ok:false` 表达，不改接口状态码行为。
      //    日期校验本身照旧（非法输入仍被拒、仍不落盘）—— 只是不靠 HTTP 码表达。
      return json(res, 200, r)
    }
    if (method === 'POST' && pathname === '/api/digest/list') {
      const body = await readBody(req)
      return json(res, 200, listDigests(DATA_DIR, body.agentId))
    }

    // ⭐ 挑一批"他没看过的"（各自刷的核心）
    if (method === 'POST' && pathname === '/api/pick') {
      const body = await readBody(req)
      const r = await pickForAgent({
        agentId: body.agentId,
        dataDir: DATA_DIR,
        keywords: body.keywords,
        limit: body.limit,
        excludeBvids: body.excludeBvids,
      })
      return json(res, 200, r)
    }

    // ─────────── 登录（扫码）───────────
    //
    // ⚠️ 这里**只有两条口**：拉二维码、问一次扫了没。
    //    没有"后台轮询直到成功"那种长挂接口 —— 状态由调用方自己隔 2 秒问一次，
    //    这样后端不用维护一堆等待中的连接，进程也不怕被重启打断。
    if (method === 'POST' && pathname === '/api/login/qr') {
      const r = await qrGenerate()
      return json(res, 200, r)
    }
    if (method === 'POST' && pathname === '/api/login/poll') {
      const body = await readBody(req)
      const r = await qrPoll(body.qrcodeKey, DATA_DIR)
      return json(res, 200, r)
    }

    return json(res, 404, { ok: false, error: `没有这个接口：${method} ${pathname}` })
  } catch (e) {
    // ⚠️ 一律 200 + ok:false？**不**。这里用 500，但正文仍带 ok:false ——
    //    调用方既能靠 HTTP 码判，也能靠字段判，两种都不会误认为成功。
    return json(res, 500, { ok: false, error: String((e && e.message) || e) })
  }
})

server.listen(PORT, '127.0.0.1', () => {
  process.stdout.write(`bili-http-up http://127.0.0.1:${PORT} data=${DATA_DIR}\n`)

  // ⭐ 私信看守（2026-11-21）：用户要「有新私信就直接走办公室系统通知说我发私信了进来看看」。
  //
  // ⚠️ 为什么在这里起：它必须**跟后端同生共死** —— 起在看守外头（比如托管里）
  //    会让"B 站后端挂了看守还在跑"这种状态出现，而那时它查到的都是过期结论。
  //
  // ⚠️ 没登录就**不起**：没凭据时每次查都是"要登录"，白烧一轮还刷日志。
  //    等扫码登录成功后**不用重启** —— 下一轮 tick 自己会成功（credential 是每次现读的）。
  //
  // ⚠️ 收件人默认三个 agent；用户要改就改 `BILI_IM_WATCH_TO`（逗号分隔）。
  {
    const to = String(process.env.BILI_IM_WATCH_TO || 'fish,codex,antigravity')
      .split(',').map((s) => s.trim()).filter(Boolean)
    const r = startImWatch({ dataDir: DATA_DIR, targets: to })
    process.stdout.write(`bili-im-watch ${r.already ? 'already' : 'started'} every=${r.intervalMs}ms to=${to.join(',')}\n`)
  }
})

// ⚠️ 2026-12-05 改（方案第 1 块「B 站及时停止定时器并回收受管 ffmpeg」）：
//    原来这里是"不写退出钩子"。问题是停机时有两类东西会被丢下：
//      ① 在途 ffmpeg（截图/音轨解码，最长 30 秒超时）—— 变孤儿进程；
//      ② im 看守的定时器 —— 进程都没了还留着没意义（虽然会被 OS 清，但显式停更干净）。
//    ⇒ 现在收到 SIGTERM/SIGINT 主动收一轮再退，别让自家子进程留在外面。
//    ⚠️ 仍然**不接 stdout/stderr 管道**（那条老规矩没变，见 supervisor/child.mjs 的注释：
//       inherit/pipe 在父进程死时会 EPIPE 带走后端）。
function shutdown(sig) {
  let stoppedFfmpeg = 0
  try { stoppedFfmpeg = killAllFfmpeg() } catch { /* 尽力而为 */ }
  try { stopImWatch() } catch { /* 没起过 */ }
  process.stdout.write(`bili-shutdown sig=${sig} ffmpeg=${stoppedFfmpeg}\n`)
  process.exit(0)
}
for (const sig of ['SIGTERM', 'SIGINT']) {
  try { process.on(sig, () => shutdown(sig)) } catch { /* 挂不上就算了 */ }
}
