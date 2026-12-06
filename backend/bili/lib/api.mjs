// B 站接口封装（零第三方依赖，只用 node 自带的 https / crypto）。
//
// ⚠️ 为什么自己写而不装 SDK：
//   · 这仓库的约定是"少一个 node_modules 就少一类装不上"（见 control/mcp.mjs 文件头）
//   · B 站这几个接口都很简单，真正麻烦的只有 **WBI 签名** 一处
//
// ⚠️⚠️ 免登录能干什么，是**实测**出来的（2026-11-20，别凭印象改）：
//   · `x/web-interface/view`          免登录 ✅  （标题/简介/封面/分P/cid）
//   · `x/player/playurl` fnval=16     免登录 ✅  （DASH 播放流）；拿到的 baseUrl 必须带 Referer 才不 403
//   · `x/v1/dm/list.so`               免登录 ✅  （弹幕 XML，**是 deflateRaw 压的**，见 fetchDanmaku 那段）
//   · `x/player/wbi/v2` 的 subtitle.list  要登录；⚠️ **必须走 WBI 签名版**，
//       未签名的 `x/player/v2` 会随机返回**别的视频**的字幕（见 biliSubtitles 那段）
//   · `x/web-interface/search/type`   **要 buvid3**（不是"要登录"！）
//   · `x/v2/reply/wbi/main`           要 buvid3（WBI 签名 + 设备指纹）
//
// ⭐⭐ 最关键的一条（2026-11-20 四组对照实测定下来的，别搞反）：
//   **搜索和评论要的是 `buvid3` 设备指纹，不是登录态。**
//     只 cookie          → HTML(风控)   ← 之前我据此写成"要登录"，是错的
//     cookie + buvid3    → code=0 ✅
//     只 buvid3          → code=0 ✅   ← 连登录都不用
//     都不带             → HTML(风控)
//   `buvid3` 从 `x/frontend/finger/spi` 免费领（匿名就能领）。
//   ⇒ 所以凡是要 WBI 的口，一律**自动带上 buvid3**（缓存在内存 + 落盘），
//     这样"没登录也能搜索/看评论"，而不是白白把功能锁在登录后面。
//
// ⚠️ 字幕那一条**不稳定**，实测三轮同请求结果不同（cookie-only 时好时坏，
//    buvid3-only 时也时好时坏）⇒ 别拿单次结果下结论。
//    现做法：两个都带上，拿不到就如实说"这次没拿到"，不硬解释成"没字幕"。

import { createHash } from 'node:crypto'
import { request as httpsRequest } from 'node:https'
import { inflateRawSync, inflateSync } from 'node:zlib'
import { spawn } from 'node:child_process'
import { mkdirSync, existsSync, readFileSync, writeFileSync, renameSync, rmSync } from 'node:fs'
import { join } from 'node:path'
import { loadCredential } from './credential.mjs'

const UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 '
  + '(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36'

/** 单次请求超时。B 站偶尔很慢，8 秒足够判断"它不应答"。 */
const TIMEOUT_MS = 8000

// ─────────────── buvid3 设备指纹（2026-11-20 关键发现）───────────────
//
// ⭐ 搜索与评论真正卡的是这个，**不是登录态**（见文件头那段四组对照）。
//   匿名就能领，领一次用很久（B 站按它算"这台设备是谁"）。
//   缓存两份：内存（快）+ 落盘（重启还在，免得每次都去领）。
let buvidCache = null
let buvidFromDisk = false

function buvidFile(dataDir) {
  return dataDir ? join(dataDir, 'buvid.json') : null
}

/**
 * 原子写：先写**唯一**临时名再 rename。
 *
 * ⚠️ 直接覆盖写一半会被读到半截 JSON；这里坏了虽然会自动重领，
 *    但两个进程（或重领时正好撞上读）会互相踩，所以临时名带 pid + 时间戳。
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

/** 取 buvid3/buvid4（优先内存 → 落盘 → 现领） */
async function getBuvid(dataDir) {
  if (buvidCache) return buvidCache
  // ② 落盘的那份
  const f = buvidFile(dataDir)
  if (f && !buvidFromDisk) {
    buvidFromDisk = true
    try {
      if (existsSync(f)) {
        const j = JSON.parse(readFileSync(f, 'utf8'))
        if (j && j.buvid3) {
          buvidCache = { buvid3: String(j.buvid3), buvid4: String(j.buvid4 || '') }
          return buvidCache
        }
      }
    } catch { /* 坏了就重新领 */ }
  }
  // ③ 现领
  const r = await rawGet('https://api.bilibili.com/x/frontend/finger/spi', {})
  const d = parseBili(r.body, '领 buvid3（finger/spi）')
  const buvid3 = d && d.b_3
  const buvid4 = d && d.b_4
  if (!buvid3) throw new Error('领 buvid3 失败：finger/spi 里没有 b_3')
  buvidCache = { buvid3: String(buvid3), buvid4: String(buvid4 || '') }
  if (f) {
    try {
      mkdirSync(dataDir, { recursive: true })
      // 原子写：读的一侧可能同时在上面的 ② 里读这个文件，不能让它看到半截 JSON
      writeFileAtomic(f, JSON.stringify(buvidCache, null, 2))
    } catch { /* 存不下不影响这次请求 */ }
  }
  return buvidCache
}

/**
 * 把 cookie 与 buvid3 拼成真正要发的 Cookie 头。
 *
 * ⚠️ 顺序无所谓，但**字段不能重复**（重复的 Cookie 会让 B 站判定异常）。
 *    所以先解析出已有的字段名，再只补缺的那两个。
 */
function cookieWithBuvid(cookie, buvid) {
  const parts = String(cookie || '').split(';').map((s) => s.trim()).filter(Boolean)
  const have = new Set(parts.map((s) => s.split('=')[0].trim()))
  const out = parts.slice()
  if (buvid && buvid.buvid3 && !have.has('buvid3')) out.push(`buvid3=${buvid.buvid3}`)
  if (buvid && buvid.buvid4 && !have.has('buvid4')) out.push(`buvid4=${buvid.buvid4}`)
  return out.join('; ')
}

/**
 * 打一个 B 站接口。**自己实现**（不用 fetch），因为要精确控制 Cookie 与超时。
 * @param {string} url
 * @param {{cookie?:string}} [opts]
 * @returns {Promise<{code:number, body:string}>}
 */
async function rawGet(url, opts = {}) {
  return new Promise((resolve, reject) => {
    const u = new URL(url)
    const req = httpsRequest({
      hostname: u.hostname,
      path: u.pathname + u.search,
      method: 'GET',
      headers: {
        'User-Agent': UA,
        Referer: 'https://www.bilibili.com/',
        Accept: 'application/json, text/plain, */*',
        ...(opts.cookie ? { Cookie: opts.cookie } : {}),
      },
      timeout: TIMEOUT_MS,
    }, (res) => {
      const chunks = []
      res.on('data', (c) => chunks.push(c))
      res.on('end', () => resolve({
        status: res.statusCode,
        body: Buffer.concat(chunks).toString('utf8'),
        headers: res.headers,
      }))
    })
    req.on('timeout', () => { req.destroy(new Error(`请求超时（${TIMEOUT_MS}ms）：${u.pathname}`)) })
    req.on('error', reject)
    req.end()
  })
}

/**
 * 把 B 站回的 JSON 解出来，并把 `code !== 0` 转成**能看懂的错误**。
 *
 * ⚠️ 为什么必须转：B 站的 `code` 含义不直观（-403 是"没权限"、-352 是"风控"、
 *    62002 是"稿件不可见"），原样抛给模型它只会照抄数字，人看不出该怎么办。
 */
function parseBili(body, what) {
  let j
  try {
    j = JSON.parse(body)
  } catch {
    // ⚠️ 回 HTML 是一个**特定**的失败形态：B 站风控把人挡在网页上了。
    //    别报成"返回格式错误"，那会误导人去查代码。
    if (/^\s*<(!doctype|html)/i.test(body)) {
      const e = new Error(`${what}：B 站返回了网页（不是 JSON）—— 命中风控，多半需要登录或有请求过快`)
      e.biliBlocked = true
      throw e
    }
    throw new Error(`${what}：返回的不是 JSON（前 120 字：${body.slice(0, 120)}）`)
  }
  if (j.code !== 0 && j.code !== undefined) {
    const msg = j.message || j.msg || ''
    const hint = {
      '-403': '访问权限不足 —— 这个接口要登录',
      '-352': '风控校验失败 —— 请求过快或需要登录',
      '-400': '请求参数不对',
      '-404': '资源不存在',
      '62002': '稿件不可见（可能已删除或仅自己可见）',
      '62004': '稿件审核中',
    }[String(j.code)]
    const e = new Error(`${what}：code=${j.code}${msg ? ' ' + msg : ''}${hint ? '（' + hint + '）' : ''}`)
    e.biliCode = j.code
    e.needLogin = j.code === -403 || j.code === -352
    throw e
  }
  return j.data
}

// ─────────────── WBI 签名 ───────────────
//
// ⚠️ 这一段是**唯一**必须精确照抄 B 站算法的部分，抄错一个字符就全盘签名失败。
//    官方文档没有，规则来自社区反复逆向的结论（2023 起用到现在没变）。
//    改之前先看：`MIXIN_KEY_ENC_TAB` 那 64 个数**一位都不能少、不能换序**。

const MIXIN_KEY_ENC_TAB = [
  46, 47, 18, 2, 53, 8, 23, 32, 15, 50, 10, 31, 58, 3, 45, 35, 27, 43, 5, 49,
  33, 9, 42, 19, 29, 28, 14, 39, 12, 38, 41, 13, 37, 48, 7, 16, 24, 55, 40,
  61, 26, 17, 0, 1, 60, 51, 30, 4, 22, 25, 54, 21, 56, 59, 6, 63, 57, 62, 11,
  36, 20, 34, 44, 52,
]

/** 缓存 wbi key（20 分钟有效；本地缓存久一点，失败了会再取） */
let wbiCache = { key: '', at: 0 }
const WBI_TTL_MS = 30 * 60 * 1000

async function getWbiKey(cookie) {
  if (wbiCache.key && Date.now() - wbiCache.at < WBI_TTL_MS) return wbiCache.key
  const r = await rawGet('https://api.bilibili.com/x/web-interface/nav', { cookie })
  const data = parseBili(r.body, '取 WBI key（nav）')
  const imgUrl = data && data.wbi_img && data.wbi_img.img_url
  const subUrl = data && data.wbi_img && data.wbi_img.sub_url
  if (!imgUrl || !subUrl) throw new Error('取 WBI key 失败：nav 里没有 wbi_img')
  const pick = (u) => String(u).split('/').pop().split('.')[0]
  const orig = pick(imgUrl) + pick(subUrl)
  const key = MIXIN_KEY_ENC_TAB.map((n) => orig[n]).join('').slice(0, 32)
  wbiCache = { key, at: Date.now() }
  return key
}

/** 按 WBI 规则给参数签名，返回带 wts/w_rid 的查询串 */
async function signWbi(params, cookie) {
  const mixinKey = await getWbiKey(cookie)
  const wts = Math.floor(Date.now() / 1000)
  const all = { ...params, wts }
  // ⚠️ 过滤 `!'()*` 这几个字符，是签名规则的一部分（B 站自己要求的）
  const filtered = Object.fromEntries(
    Object.entries(all).map(([k, v]) => [k, String(v).replace(/[!'()*]/g, '')]),
  )
  const query = Object.keys(filtered).sort().map((k) => (
    `${encodeURIComponent(k)}=${encodeURIComponent(filtered[k])}`
  )).join('&')
  const wRid = createHash('md5').update(query + mixinKey).digest('hex')
  return `${query}&w_rid=${wRid}`
}

// ─────────────── 输入归一化 ───────────────

/**
 * 从用户给的输入里取出 BV 号。
 * 支持：纯 BV 号、完整链接、b23.tv 短链、带 ?p=2 的链接。
 * @returns {{bvid:string, page?:number}}
 */
export function parseBvid(input) {
  const s = String(input || '').trim()
  if (!s) throw new Error('没给 BV 号或链接')
  // 纯 BV 号
  const m = s.match(/(BV[0-9A-Za-z]{10})/)
  const pageM = s.match(/[?&]p=(\d+)/)
  if (m) return { bvid: m[1], ...(pageM ? { page: Number(pageM[1]) } : {}) }
  const avM = s.match(/av(\d+)/i)
  if (avM) return { aid: Number(avM[1]), ...(pageM ? { page: Number(pageM[1]) } : {}) }
  // b23.tv 短链要解一次
  if (/b23\.tv|bili2233\.cn/.test(s)) {
    return { shortUrl: s.match(/https?:\/\/\S+/)?.[0] || s }
  }
  throw new Error(`认不出 BV 号：${s.slice(0, 80)}`)
}

/** 解 b23 短链（它 302 到完整链接） */
async function resolveShort(shortUrl) {
  return new Promise((resolve, reject) => {
    const req = httpsRequest(shortUrl, {
      method: 'GET',
      headers: { 'User-Agent': UA },
      timeout: TIMEOUT_MS,
    }, (res) => {
      // 只要 Location，不读 body
      res.resume()
      const loc = res.headers.location
      if (!loc) return reject(new Error('短链没有跳转地址'))
      const m = String(loc).match(/(BV[0-9A-Za-z]{10})/)
      if (!m) return reject(new Error(`短链跳到了认不出 BV 的地址：${loc.slice(0, 120)}`))
      resolve(m[1])
    })
    req.on('timeout', () => req.destroy(new Error('短链解析超时')))
    req.on('error', reject)
    req.end()
  })
}

async function toBvid(input) {
  const p = parseBvid(input)
  if (p.bvid) return p
  if (p.shortUrl) return { bvid: await resolveShort(p.shortUrl) }
  if (p.aid) return p
  throw new Error('认不出 BV 号')
}

// ─────────────── 业务函数 ───────────────

/**
 * 视频基本信息（免登录可用）。
 */
export async function biliView(input, { dataDir } = {}) {
  const ident = await toBvid(input)
  const cred = dataDir ? loadCredential(dataDir) : null
  const cookie = cred ? cred.cookie : ''

  const q = ident.bvid ? `bvid=${ident.bvid}` : `aid=${ident.aid}`
  const r = await rawGet(`https://api.bilibili.com/x/web-interface/view?${q}`, { cookie })
  const d = parseBili(r.body, '读视频信息')
  if (!d) throw new Error('读视频信息：返回里没有 data（稿件可能不可见）')

  const pages = Array.isArray(d.pages) ? d.pages : []
  const stat = d.stat || {}
  return {
    ok: true,
    bvid: d.bvid,
    aid: d.aid,
    title: d.title,
    desc: d.desc || '',
    cover: d.pic || '',
    pubdate: d.pubdate,
    duration: d.duration,
    owner: { mid: d.owner && d.owner.mid, name: d.owner && d.owner.name },
    stat: {
      view: stat.view, like: stat.like, coin: stat.coin,
      favorite: stat.favorite, reply: stat.reply, danmaku: stat.danmaku,
    },
    // ⭐ 分P 一起给：多P 视频没这个信息就没法取字幕（要 cid）
    pages: pages.map((p, i) => ({
      page: i + 1, cid: p.cid, title: p.part, duration: p.duration,
    })),
    loggedIn: Boolean(cookie),
  }
}

/**
 * 字幕全文。
 *
 * ⚠️ 这一条**不稳定**（2026-11-20 连测三轮，同一个视频同一组参数结果不同）：
 *    有的轮次回 `ai-zh` 自动字幕、有的轮次回 0 条。
 *    ⇒ 所以这里**不把"0 条"说成"这个视频没字幕"**，而是如实报"这次没拿到"，
 *      并给"再试一次"的提示。把不确定性说清楚，比编一个确定的解释强。
 */
export async function biliSubtitles(input, { dataDir, cid: wantCid, part } = {}) {
  const cred = dataDir ? loadCredential(dataDir) : null
  // ⭐ 两个都带：登录态 + buvid3（两者缺一都可能拿不到，见文件头）
  const buvid = await getBuvid(dataDir)
  const cookie = cookieWithBuvid(cred ? cred.cookie : '', buvid)

  const v = await biliView(input, { dataDir })
  let cid = wantCid
  let pageDuration = 0
  if (!cid) {
    const p = Number(part || 1)
    const page = v.pages.find((x) => x.page === p) || v.pages[0]
    if (!page) throw new Error('这个视频没有分P信息，取不到 cid')
    cid = page.cid
    pageDuration = Number(page.duration) || 0
  } else {
    // 传了 cid 也要拿到对应的片长（校验字幕要用）
    const hit = v.pages.find((x) => Number(x.cid) === Number(cid))
    pageDuration = Number(hit && hit.duration) || 0
  }

  // ⚠️⚠️⚠️ **必须用 WBI 签名版**（2026-11-20 实撞，这是本文件里最贵的教训）
  //
  //    用未签名的 `x/player/v2` 取字幕，会**随机拿到别的视频的字幕**：
  //      同一个 bvid + cid 连打三次 → 「黄磊做锅包肉」「敲重点投降包村」「永不放弃你」
  //    —— 第三个才是对的。字幕 URL 里也不含本视频的 aid/cid，外面完全看不出异常。
  //
  //    换 `x/player/wbi/v2`（带 wts + w_rid 签名）后：连打三次**全对**。
  //    原因推测（未证）：未签名请求带固定 query，被 CDN 按 URL 缓存 ⇒ 命中别人的响应；
  //    签名带时间戳，每次 URL 都不同 ⇒ 不会命中错误缓存。
  //
  //    ⇒ 结论：取字幕一律走 wbi/v2。下面还留一道时间轴校验当**第二道保险**
  //      （万一将来 wbi 版也被污染，至少能拦住"明显超片长"的那种）。
  const query = await signWbi({ bvid: v.bvid, cid }, cookie)
  const r = await rawGet(
    `https://api.bilibili.com/x/player/wbi/v2?${query}`,
    { cookie },
  )
  const d = parseBili(r.body, '取字幕列表')
  let subs = (d && d.subtitle && d.subtitle.subtitles) || []

  // ⚠️⚠️ 重试是**必须**的，不是保险（2026-11-20 实测：同一个视频同一个 cid，
  //    连打三次，字幕条数分别是 0 / 1 / 2）。
  //    这是 B 站那边的抖动，不是我签名错——所以重试就能拿到，别把它当成"没字幕"。
  //    ⚠️ 但**不能猛刷**：间隔 1.2 秒，最多 2 次补试（连刷会触发风控 -412）。
  //    ⚠️ 补试条件里还要排除"条目残缺"：`subtitles` 非空但 `subtitle_url` 为空
  //      也是无效的（实测每 5 次里有 2 次），得一起补。
  const subsValid = (arr) => (arr || []).some((x) => x && x.subtitle_url)
  if (!subsValid(subs)) {
    for (let attempt = 0; attempt < 3 && !subsValid(subs); attempt += 1) {
      await new Promise((res) => setTimeout(res, 1200))
      try {
        const q2 = await signWbi({ bvid: v.bvid, cid }, cookie)
        const r2 = await rawGet(
          `https://api.bilibili.com/x/player/wbi/v2?${q2}`,
          { cookie },
        )
        const d2 = parseBili(r2.body, '重试取字幕')
        subs = (d2 && d2.subtitle && d2.subtitle.subtitles) || []
      } catch { /* 这一次没成，下一次 */ }
    }
  }
  // 补试后挑第一条真的带地址的（跳过残缺的）
  const usable = subs.filter((x) => x && x.subtitle_url)

  if (!usable.length) {
    // ⭐⭐ 先用「有没有字幕」的正本判据问一次（hasSubtitle），再决定怎么说。
    //    ⚠️ 2026-11-20 用户指出：很多视频**本来就没有 AI 字幕**，
    //       那不是"接口不稳定，再试就有"。用猜的去说必然误导。
    //    现在有硬判据了（`x/v2/subtitle/web/view` 回 2 字节＝真没有），
    //    所以这里不再靠"重试次数"推测。
    let definite = null
    try {
      definite = await hasSubtitle(input, { dataDir, part: Number(part || 1) })
    } catch { /* 判据本身失败就不硬说 */ }

    const reallyNone = definite && definite.has === false
    return {
      ok: true,
      bvid: v.bvid, cid,
      title: v.title,
      count: 0,
      subtitles: [],
      loggedIn: Boolean(cred),
      // ⚠️ 分三档说，不混：
      //    ① 硬判据说没有 ⇒ 明确"这个视频没有字幕"，别让人重试
      //    ② 判据说有、但列表拿不到 ⇒ 才是"这次没取到"
      //    ③ 判据本身失败 ⇒ 如实说不知道
      ...(reallyNone ? {
        noSubtitle: true,
        note: '这个视频**没有字幕**。（B 站那边确认过：字幕接口回的是空消息。'
          + '没 UP 上传、也没生成 AI 字幕的视频很常见，重试也不会有。）',
      } : definite && definite.has ? {
        noSubtitle: false,
        note: 'B 站那边确认这个视频**有**字幕，但这次没取到具体内容。'
          + '可能是临时的（稍后重试通常就有）；如果一直拿不到，把 bvid 告诉我。',
        retryHint: '过一会儿再试一次',
      } : {
        note: '这次没取到字幕，而且没法确认这个视频到底有没有字幕（判据接口也没应答）。',
        retryHint: '过一会儿再试一次',
      }),
      triedTimes: 4,
      ...(definite ? { subtitleProbe: { has: definite.has, bytes: definite.bytes } } : {}),
    }
  }

  const sub = usable[0]
  const url = String(sub.subtitle_url || '')
  if (!url) {
    // ⚠️ 这不是"这个视频没字幕"，是 B 站回了一条**残缺的**字幕条目
    //    （2026-11-20 实测：连打 5 次里有 2 次 subtitles 非空但 subtitle_url 是空的）。
    //    ⇒ 如实报"这次拿到了残缺条目"，并给重试提示；别说得像视频真没字幕。
    return {
      ok: false,
      bvid: v.bvid,
      cid,
      error: 'B 站回了一条没有地址的字幕条目（残缺响应，不是这个视频没字幕）',
      rejected: { lang: sub.lan, id: sub.id, hasUrl: false },
      retryHint: '隔 1-2 秒重试一次；实测每 5 次里会有 2 次这种残缺',
    }
  }
  const full = url.startsWith('//') ? `https:${url}` : url
  const sr = await rawGet(full, { cookie: cred?.cookie || cookie })
  let sj
  try { sj = JSON.parse(sr.body) } catch { throw new Error('字幕文件不是 JSON') }
  const lines = Array.isArray(sj.body) ? sj.body : []

  // ⚠️⚠️⚠️ 必须校验：字幕可能是**别的视频的**（2026-11-20 实撞，极其隐蔽）
  //
  //    实测同一个 bvid + 同一个 cid 连打四次，`player/v2` 回了四份不同的字幕：
  //      第1次 zh-CN   47 行  首="永不放弃你——瑞克·艾斯里"       ← 对
  //      第2次 ai-zh  177 行  首="尽管咱们已经认为脑子是最牛逼的器…" ← 别的视频
  //      第3次 ai-zh 2053 行  首="大老师前面视频看多了"           ← 又是别的视频
  //      第4次 zh-CN   47 行  首="永不放弃你——瑞克·艾斯里"       ← 又对了
  //    而且字幕 URL 里**根本不含本视频的 aid/cid**（三次三个不同的 id 和文件）。
  //    ⇒ 也就是说：这个接口会随机吐一份"某个视频的 AI 字幕"，不保证是本视频的。
  //      直接用的话，会得到**完全不相干的内容**，而外面一点异常都看不出来。
  //
  //    ⇒ 判据只能靠"内容得像这个视频的"：
  //      ① 时间轴不能明显超出片长（超了 = 不是这个视频）
  //      ② 字幕行数要有（0 行等于没拿到）
  //    两者任一不过 ⇒ 明确报错，**不许把别人的字幕当成本视频的交出去**。
  const videoDur = Number(pageDuration) || Number(v.duration) || 0
  const lastAt = lines.length ? Number(lines[lines.length - 1].to) || Number(lines[lines.length - 1].from) || 0 : 0
  const overshoot = videoDur > 0 ? lastAt - videoDur : 0

  if (!lines.length) {
    return {
      ok: false,
      bvid: v.bvid,
      cid,
      error: '拿到了字幕条目，但字幕文件是空的',
      retryHint: '过几秒再试（B 站这个接口不稳定）',
    }
  }
  // ① 时间轴校验：允许 30 秒余量（片尾彩蛋/字幕打错时间轴的情况真实存在）
  //
  // ⚠️ 这道是**第二道保险**，不是主要防线（主要防线是上面的 wbi 签名）。
  //    实测未签名版会给"未超片长但内容无关"的假字幕（如给 314s 的视频塞
  //    一段 210s 的别人字幕），这种它拦不住 —— 只能靠签名版从源头杜绝。
  if (videoDur > 0 && overshoot > 30) {
    return {
      ok: false,
      bvid: v.bvid,
      cid,
      error: `拿到的字幕**不是这个视频的**：字幕最后一条在 ${fmtTime(lastAt)}，`
        + `而本片只有 ${fmtTime(videoDur)}（超出 ${Math.round(overshoot)} 秒）。`
        + 'B 站这个接口会随机返回别的视频的字幕，这条已被拒绝，不许当成结果。',
      rejected: { lastAt, videoDur, overshoot: Math.round(overshoot), lang: sub.lan, lines: lines.length },
      retryHint: '重试一次（B 站抖动）；多次都不对就是这个接口当前拿不到',
    }
  }

  return {
    ok: true,
    bvid: v.bvid,
    cid,
    lang: sub.lan,
    langDoc: sub.lan_doc,
    count: lines.length,
    loggedIn: Boolean(cred),
    duration: videoDur,
    title: v.title,
    // 带时间戳，模型才能"挑某个时间点去看画面"
    text: lines.map((l) => `[${fmtTime(l.from)}] ${String(l.content || '').replace(/\n/g, ' ')}`).join('\n'),
    allAvailable: subs.map((s) => ({ lang: s.lan, doc: s.lan_doc })),
  }
}

function fmtTime(sec) {
  const s = Math.max(0, Math.floor(Number(sec) || 0))
  const m = Math.floor(s / 60)
  const ss = s % 60
  return `${String(m).padStart(2, '0')}:${String(ss).padStart(2, '0')}`
}

/**
 * 这个视频**到底有没有字幕** —— 有就是有，没就是没。
 *
 * ⭐⭐ 2026-11-20 用无头浏览器抓页面才发现的（之前一直靠猜，猜错了）：
 *
 *    B 站网页播放器用的**不是** `player/v2` 的 `subtitle.list`，而是这个接口：
 *      `x/v2/subtitle/web/view?oid=<cid>&pid=<aid>&context_ext=...&type=1…`（带 WBI 签名）
 *    它返回 **protobuf**（不是 JSON），判据极干净：
 *      · 有字幕 ⇒ 几 KB（含 zh-CN / zh-Hans / zh-Hant … 多语言列表）
 *      · 没字幕 ⇒ **恰好 2 字节**（`0a 00`，即空消息）
 *
 *    ⚠️ 而且**不需要登录、不需要 buvid3**（匿名/只cookie/cookie+buvid3 三档结果完全一致）。
 *
 * ⚠️ 为什么不解析 protobuf：
 *    我们只需要"有/没有"这一位。为了它引一个 protobuf 解析器不值得（这仓库的约定是
 *    少一个依赖少一类装不上）。真要拿字幕正文，走 `player/wbi/v2` 的 subtitle_url
 *    （那里给的是 JSON 文件，好解）。
 *    ⇒ 所以这个函数只回答"有没有"，不回答"内容是什么"。
 *
 * @returns {Promise<{has:boolean, bytes:number, note?:string}>}
 */
export async function hasSubtitle(input, { dataDir, part = 1 } = {}) {
  const v = await biliView(input, { dataDir })
  const page = v.pages.find((p) => p.page === Number(part)) || v.pages[0]
  if (!page) throw new Error('没有分P 信息')
  const cred = dataDir ? loadCredential(dataDir) : null
  const buvid = await getBuvid(dataDir)
  const cookie = cookieWithBuvid(cred ? cred.cookie : '', buvid)

  const qs = await signWbi({
    oid: page.cid,
    pid: v.aid,
    context_ext: JSON.stringify({ video_type: 1, season_type: null }),
    type: 1,
    cur_production_type: 0,
    playlist_switch: 0,
    web_location: 1315873,
  }, cookie)
  const r = await rawGetBinary(`https://api.bilibili.com/x/v2/subtitle/web/view?${qs}`, { cookie })
  const bytes = r.buf.length
  // 2 字节 = 空消息（0a 00）。> 2 就算有内容。
  const has = bytes > 2
  return {
    has,
    bytes,
    bvid: v.bvid,
    cid: page.cid,
    title: v.title,
    ...(has ? {} : { note: '这个视频没有字幕（接口回的是空消息，2 字节）' }),
  }
}

/**
 * 搜索视频。
 *
 * ⚠️ 2026-11-20 更正：**不需要登录**，要的是 `buvid3` 设备指纹
 *    （四组对照：只 cookie ⇒ 风控挡成网页；只 buvid3 ⇒ 正常；两个都有 ⇒ 正常）。
 */
export async function bilisearch(keyword, { dataDir, page = 1, limit = 20 } = {}) {
  const kw = String(keyword || '').trim()
  if (!kw) throw new Error('搜索词是空的')
  // ⭐ 搜索**不需要登录**，要的是 buvid3（见文件头那段四组对照）。
  //    没登录也能搜 —— 别把它锁在登录后面，那会让"没登录就什么都不能用"。
  const cred = dataDir ? loadCredential(dataDir) : null
  const buvid = await getBuvid(dataDir)
  const cookie = cookieWithBuvid(cred ? cred.cookie : '', buvid)

  const query = await signWbi({
    search_type: 'video', keyword: kw, page, page_size: Math.min(Number(limit) || 20, 50),
  }, cookie)
  const r = await rawGet(`https://api.bilibili.com/x/web-interface/search/type?${query}`, { cookie })
  const d = parseBili(r.body, '搜索视频')
  const list = (d && d.result) || []
  return {
    ok: true,
    keyword: kw,
    page,
    numResults: d && d.numResults,
    count: list.length,
    loggedIn: Boolean(cred),
    videos: list.map((v) => ({
      bvid: v.bvid,
      title: String(v.title || '').replace(/<[^>]+>/g, ''),   // B 站标题里带 <em> 高亮标签
      author: v.author,
      play: v.play,
      danmaku: v.video_review,
      duration: v.duration,
      pubdate: v.pubdate,
      cover: v.pic && String(v.pic).startsWith('//') ? `https:${v.pic}` : v.pic,
    })),
  }
}

/**
 * 热评。走 WBI 那条 main 接口（旧 `x/v2/reply` 已经拿不到东西，实测 0 条但 code=0）。
 *
 * ⚠️ **不要求登录**，要 buvid3（实测：只 buvid3 就能拿到 3 条评论）。
 */
export async function biliComments(input, { dataDir, limit = 10, sort = 'hot' } = {}) {
  const cred = dataDir ? loadCredential(dataDir) : null
  const buvid = await getBuvid(dataDir)
  const cookie = cookieWithBuvid(cred ? cred.cookie : '', buvid)
  const v = await biliView(input, { dataDir })
  const mode = sort === 'time' ? 2 : 3   // 3=热度 2=时间
  const pagination = JSON.stringify({ offset: '' })
  const query = await signWbi({
    type: 1, oid: v.aid, mode, pagination_str: pagination,
  }, cookie)
  const r = await rawGet(`https://api.bilibili.com/x/v2/reply/wbi/main?${query}`, { cookie })
  const d = parseBili(r.body, '读评论')
  const reps = (d && d.replies) || []
  return {
    ok: true,
    bvid: v.bvid,
    count: reps.length,
    loggedIn: Boolean(cred),
    comments: reps.slice(0, Number(limit) || 10).map((c) => ({
      user: c.member && c.member.uname,
      like: c.like,
      ctime: c.ctime,
      text: String(c.content && c.content.message || ''),
      replyCount: c.rcount,
    })),
  }
}

// ─────────────── 弹幕（免登录） ───────────────

/**
 * 取弹幕。
 *
 * ⚠️⚠️ 这个接口的响应体**是 deflateRaw 压的**，而且响应头写着 `content-encoding: deflate`
 *    却**没有真的走 HTTP 压缩**（我们发的是 `Accept-Encoding: identity`）。
 *    2026-11-20 实测：拿到 4077 字节二进制，`toString('utf8')` 是乱码，
 *    `inflateSync` 报错，**`inflateRawSync` 解出 95 条**。
 *    ⇒ 先用 inflateRaw，失败再退回 inflate（有的 CDN 行为不同），都失败就如实报。
 *
 * @param {string} input BV/链接
 * @param {{part?:number, limit?:number, maxChars?:number}} [opts]
 */
export async function biliDanmaku(input, { part = 1, limit = 200, maxChars = 0 } = {}) {
  const v = await biliView(input, {})
  const page = v.pages.find((p) => p.page === Number(part)) || v.pages[0]
  if (!page) throw new Error('没有分P 信息，取不到弹幕')

  const r = await rawGetBinary(`https://api.bilibili.com/x/v1/dm/list.so?oid=${page.cid}`)
  let xml
  try {
    xml = inflateRawSync(r.buf).toString('utf8')
  } catch {
    try { xml = inflateSync(r.buf).toString('utf8') } catch {
      // 也可能没压（CDN 不同）
      const asText = r.buf.toString('utf8')
      if (/<d p="/.test(asText)) xml = asText
      else throw new Error(`弹幕解压失败（${r.buf.length} 字节，两种解压都不成）`)
    }
  }

  const items = []
  for (const m of xml.matchAll(/<d p="([^"]*)"[^>]*>([^<]*)<\/d>/g)) {
    const attrs = m[1].split(',')
    items.push({
      // p 的第 1 段是出现时间（秒，小数）
      at: Number(attrs[0]) || 0,
      mode: Number(attrs[1]) || 1,   // 1=滚动 4=底部 5=顶部
      color: Number(attrs[3]) || 16777215,
      text: m[2],
    })
  }
  items.sort((a, b) => a.at - b.at)

  // ⚠️ `limit` 这几个的默认值与边界（2026-11-20 修掉的真 bug）：
  //    原来写 `Number(limit) || 200` —— `limit=0` 时 `Number(0)` 是 falsy，
  //    于是 0 被当成"没传"、回退成 200，**返回了 95 条**。
  //    调用方明确要 0 条，却收到 95 条，这是骗人。
  //    ⇒ 改成 `Number.isFinite` 判，0 就是 0（真给 0 条）。
  const limRaw = Number(limit)
  const lim = Number.isFinite(limRaw) ? Math.max(0, Math.floor(limRaw)) : 200
  const picked = items.slice(0, lim)
  let note
  if (lim === 0) note = 'limit=0 ⇒ 只报总数，不给条目'
  if (maxChars > 0) {
    // 按累计字数截断（给上下文预算紧的场合用）
    let used = 0
    let cut = 0
    for (const it of picked) {
      used += it.text.length
      if (used > maxChars) break
      cut += 1
    }
    if (cut < picked.length) note = `按字数上限 ${maxChars} 截到 ${cut} 条`
    picked.length = cut
  }

  return {
    ok: true,
    bvid: v.bvid,
    cid: page.cid,
    part: page.page,
    total: items.length,
    count: picked.length,
    ...(note ? { note } : {}),
    danmaku: picked.map((d) => `[${fmtTime(d.at)}] ${d.text}`),
  }
}

// ─────────────── 首页推荐流（要登录 + WBI） ───────────────

/**
 * 拉一批 B 站首页推荐。
 *
 * ⭐ 2026-11-20 实测（用户要「推荐页刷视频，不只是搜」）：
 *    · 接口通，`code=0`，一次 12 条
 *    · **连刷三次重叠率 0%** —— 每刷一次整批换新，"刷"的感觉是真的
 *      （判据：`fresh_idx` 递增 + 回传 `last_show_bvid`，B 站据此换一批）
 *
 * ⚠️⚠️ **这个流是"账号级"的，不是"人级"的**：
 *    三个人共用同一个 B 站号 ⇒ 同一时刻拿到的 12 条**完全一样**。
 *    所以：
 *      · 想"看 B 站推什么" → 直接用它（简单、原汁原味）
 *      · 想"各自刷各自的" → 用 `pick.mjs` 那套（推荐流只当候选池，再按个人画像重排）
 *    两者别混为一谈 —— 这就是 `pick.mjs` 当初不用它的原因。
 *
 * ⚠️ 风控：这是 B 站**挡得最严**的几个口之一（WBI 签名 + 设备指纹 + 登录态）。
 *    别高频刷；三家同时刷更容易被判异常。
 *
 * @param {{dataDir?:string, freshIdx?:number, limit?:number, lastShowBvids?:string[]}} [opts]
 */
export async function biliRecommend({ dataDir, freshIdx = 1, limit = 12, lastShowBvids = [] } = {}) {
  const cred = dataDir ? loadCredential(dataDir) : null
  if (!cred) throw new Error('推荐流需要登录（首页推荐是"按你这个号推的"，没登录拿不到）')
  const buvid = await getBuvid(dataDir)
  const cookie = cookieWithBuvid(cred.cookie, buvid)

  const params = {
    fresh_type: 3,
    ps: Math.min(Math.max(Number(limit) || 12, 1), 30),
    fresh_idx: Math.max(1, Math.floor(Number(freshIdx) || 1)),
    fresh_idx_1h: 1,
  }
  // ⚠️ 回传上一批的尾部 bvid，B 站据此换一批；不给就只有第一刷是新的。
  if (Array.isArray(lastShowBvids) && lastShowBvids.length) {
    params.last_show_bvid = lastShowBvids.slice(-3).join(',')
  }

  const query = await signWbi(params, cookie)
  // ⚠️ 不用传 referer：`rawGet` 里已经固定带了 `Referer: https://www.bilibili.com/`
  const r = await rawGet(`https://api.bilibili.com/x/web-interface/wbi/index/top/feed/rcmd?${query}`, { cookie })
  const d = parseBili(r.body, '取推荐流')
  const items = (d && d.item) || []

  return {
    ok: true,
    freshIdx: params.fresh_idx,
    count: items.length,
    loggedIn: true,
    // ⚠️ 如实标注：这批是**账号级**推荐，不是按某个 agent 的口味算的
    scope: 'account',
    note: '这是这个 B 站号的首页推荐，三家共用同一个号 ⇒ 同时拿会一样。要"各自刷"请用 pick。',
    videos: items.map((v) => ({
      bvid: v.bvid,
      title: String(v.title || '').replace(/<[^>]+>/g, ''),
      author: v.owner?.name || v.author || '',
      play: v.stat?.view ?? v.play,
      danmaku: v.stat?.danmaku ?? v.danmaku,
      duration: v.duration,
      pubdate: v.pubdate,
      cover: v.pic && String(v.pic).startsWith('//') ? `https:${v.pic}` : v.pic,
      // 推荐理由（B 站自己给的；常常为空）
      ...(v.rcmd_reason?.content ? { reason: v.rcmd_reason.content } : {}),
    })),
  }
}

// ─────────────── 图片代理（2026-11-20） ───────────────

/**
 * 替前端把 B 站图片取回来。
 *
 * ⭐ 为什么需要它（用户跟 前端 Agent 定的方案 A）：
 *    B 站图床有**防盗链** —— 不带 `Referer: https://www.bilibili.com/` 直接请求会被挡。
 *    WPF 的 `Image` 绑一个 http 地址时**没法加减请求头** ⇒ 封面直接白屏。
 *    两条路：前端自己带 Referer 下载（每张图都要管缓存和清理），或者后端转一手。
 *    ⇒ 选后端，代码只在一个地方。
 *
 * ⚠️ 只许取 B 站自己的图床域名：这里是个**开放代理**的入口，
 *    不加白名单就等于让这台机器替任何人取任意 URL（SSRF）。
 *    ⇒ `ALLOWED_IMAGE_HOSTS` 是硬白名单，不在里面一律拒。
 *
 * @param {string} url 图片地址（http/https）
 * @returns {Promise<{ok:true, buf:Buffer, contentType:string} | {ok:false, error:string, code:string}>}
 */
const ALLOWED_IMAGE_HOSTS = [
  'i0.hdslb.com', 'i1.hdslb.com', 'i2.hdslb.com',
  'archive.biliimg.com', 'album.biliimg.com',
  'article.biliimg.com',
]

export async function biliImage(url) {
  const raw = String(url || '').trim()
  if (!raw) return { ok: false, code: 'no-url', error: '没给图片地址' }

  let u
  try {
    u = new URL(raw)
  } catch {
    return { ok: false, code: 'bad-url', error: `不是合法地址：${raw.slice(0, 100)}` }
  }
  if (!/^https?:$/.test(u.protocol)) {
    return { ok: false, code: 'bad-protocol', error: `只接 http/https，收到 ${u.protocol}` }
  }
  // ⚠️ **精确匹配**，不做后缀模糊匹配：
  //    `endsWith('.hdslb.com')` 会放 `evil.hdslb.com` 进来（B 站子域未必都安全），
  //    而 `endsWith('hdslb.com')` 连 `evil-hdslb.com` 都能过。就逐个比。
  const host = u.hostname.toLowerCase()
  if (!ALLOWED_IMAGE_HOSTS.includes(host)) {
    return {
      ok: false,
      code: 'host-not-allowed',
      error: `不代理这个域名：${host}（只接 B 站图床：${ALLOWED_IMAGE_HOSTS.join(' / ')}）`,
    }
  }

  const r = await rawGetBinary(raw)
  if (!r || !r.buf || !r.buf.length) {
    return { ok: false, code: 'empty', error: '取回来是空的（图床可能挡了，或者这地址 404）' }
  }
  const ct = String((r.headers && r.headers['content-type']) || 'image/jpeg').split(';')[0].trim()
  if (!/^image\//.test(ct)) {
    return { ok: false, code: 'not-image', error: `对面回的不是图片：${ct}` }
  }
  return { ok: true, buf: r.buf, contentType: ct }
}

/** 白名单只读出来给测试与排查用 */
export function imageAllowedHosts() {
  return ALLOWED_IMAGE_HOSTS.slice()
}

// ─────────────── 抽帧看画面（免登录） ───────────────

/**
 * 从视频里抽几帧存成图片，返回本地路径。
 *
 * ⭐ 为什么这是"看懂视频"的关键（2026-11-20 参考 VZService/SKILL_bilibili-watch 的做法，
 *    以及 Bilibili Eyes 系列 MCP 的字幕+评论思路）：
 *    字幕全读、画面**选看** —— 字幕是文字很便宜，画面很贵（一张 640x360 的 PNG 就 240KB）。
 *    所以正确做法是：先读字幕，让模型自己挑几个时间点，再只抽那几个点。
 *    本函数就是"抽那几个点"。
 *
 * ⚠️⚠️ 两个必须踩对的地方（2026-11-20 实测，错一个就 403）：
 *   ① 播放流要 `fnval=16` 拿 **DASH**，否则拿到的是 durl 合并流（更难切）
 *   ② **取流的 baseUrl 必须带 `Referer: https://www.bilibili.com/`**；
 *      ffmpeg 的 `-headers` 参数要求每行 `Name: value` 且用 CRLF 分隔
 *      —— 我第一次传成单行、没带 CRLF，直接 `403 Forbidden`。
 *
 * @param {string} input
 * @param {{at?:number[], part?:number, width?:number, outDir?:string, prefix?:string}} [opts]
 *   at: 秒数列表（最多 12 个）；不给就按片长均匀取 6 个
 */
export async function biliFrames(input, {
  at, part = 1, width = 640, outDir, prefix = 'frame',
} = {}) {
  const v = await biliView(input, {})
  const page = v.pages.find((p) => p.page === Number(part)) || v.pages[0]
  if (!page) throw new Error('没有分P 信息，抽不了帧')

  // ① 拿 DASH 流（挑不高于 width 的最高一档，省流量）
  const pu = JSON.parse((await rawGet(
    `https://api.bilibili.com/x/player/playurl?bvid=${v.bvid}&cid=${page.cid}&qn=64&fnval=16&fourk=0`,
  )).body)
  if (pu.code !== 0) throw new Error(`取播放流失败：code=${pu.code} ${pu.message || ''}`)
  const tracks = (pu.data && pu.data.dash && pu.data.dash.video) || []
  if (!tracks.length) throw new Error('没有 video 轨道（可能这个稿件要登录/付费）')
  const usable = tracks.filter((t) => t.width <= width).sort((a, b) => b.width - a.width)
  const pick = usable[0] || tracks.sort((a, b) => a.width - b.width)[0]

  // ② 定要抽哪几个时间点
  const dur = Number(page.duration) || Number(v.duration) || 0
  const requested = Array.isArray(at) ? at.map(Number).filter((n) => Number.isFinite(n) && n >= 0) : []
  let times = requested.slice()
  const skipped = []
  if (!times.length) {
    // 均匀取 6 个，避开开头 1 秒（常常是黑帧/台标）与结尾 1 秒
    const n = 6
    const safeEnd = dur > 4 ? dur - 1 : dur
    for (let i = 0; i < n; i += 1) {
      times.push(Math.max(1, Math.min(safeEnd, (safeEnd / n) * (i + 0.5) + 1)))
    }
  }
  times = times.slice(0, 12)
  if (dur > 0) {
    // ⚠️⚠️ 超片长的时间点**不许静默丢掉**（2026-11-20 修掉的真 bug）：
    //    原来直接 `filter(t => t < dur+1)`，调用方传 at=[99999] 会得到
    //    `ok:true, okCount:0, frames:[]` —— 看起来"抽帧成功了，只是没帧"，
    //    实际是**我把他要的时间点全扔了**，却一个字的解释都没有。
    //    ⇒ 现在把这些时间点单独列出来报（`skipped`），并在回执里说清。
    const keep = []
    for (const t of times) {
      if (t < dur + 1) keep.push(t)
      else skipped.push({ at: t, reason: `超出片长 ${dur}s` })
    }
    times = keep
  }

  // ⚠️ 全被过滤掉就只能如实报错 —— 不许回 ok:true + 空数组（那是骗）
  if (!times.length) {
    return {
      ok: false,
      bvid: v.bvid,
      cid: page.cid,
      part: page.page,
      duration: dur,
      error: skipped.length
        ? `要抽的 ${skipped.length} 个时间点全部超出片长（${dur}s），没有一帧可抽`
        : '没有可抽的时间点',
      skipped,
    }
  }

  // ③ 逐帧跑 ffmpeg
  const dir = outDir || join(process.env.TEMP || '.', 'bili-frames')
  mkdirSync(dir, { recursive: true })
  const headers = 'Referer: https://www.bilibili.com/\r\nUser-Agent: Mozilla/5.0\r\n'
  const files = []
  for (const t of times) {
    const name = `${prefix}-${String(Math.round(t * 10) / 10).replace('.', '_')}s.png`
    const dest = join(dir, name)
    // ⚠️ 必须重试（2026-11-20 实测）：B 站 CDN 有多个节点，偶尔某个节点
    //    TLS 握手就失败（`Stream ends prematurely at 0` / `IO error`）。
    //    同一批里 3 个点有 1 个挂掉是常态，重试 2 次基本都成。
    //    ⚠️ 但**换 CDN 才算重试**：同一个 URL 重试三次也是同一个坏节点。
    //    ⇒ 每次重试重新拉一次 playurl（B 站会分到不同节点）。
    let lastErr = ''
    let done = false
    for (let attempt = 0; attempt < 3 && !done; attempt += 1) {
      let src = pick.baseUrl
      if (attempt > 0) {
        try {
          const pu2 = JSON.parse((await rawGet(
            `https://api.bilibili.com/x/player/playurl?bvid=${v.bvid}&cid=${page.cid}&qn=64&fnval=16&fourk=0`,
          )).body)
          const ts2 = ((pu2.data && pu2.data.dash && pu2.data.dash.video) || [])
            .filter((x) => x.width <= width).sort((a, b) => b.width - a.width)
          if (ts2.length) src = ts2[0].baseUrl
        } catch { /* 换不到就还用原来的 */ }
      }
      const r = await runFfmpeg([
        '-hide_banner', '-loglevel', 'error',
        '-headers', headers,
        '-ss', String(t),
        '-i', src,
        '-frames:v', '1',
        '-vf', `scale=${width}:-2`,
        '-update', '1',
        '-y', dest,
      ])
      if (r.ok && existsSync(dest)) { done = true; break }
      lastErr = r.err || '没出图'
    }
    if (done) files.push({ at: t, path: dest })
    else files.push({ at: t, error: lastErr.slice(0, 200) })
  }

  return {
    ok: true,
    bvid: v.bvid,
    cid: page.cid,
    part: page.page,
    duration: dur,
    resolution: `${pick.width}x${pick.height}`,
    frames: files,
    // ⚠️ 只报"成了几张"会掩盖失败：把失败的也列出来（frames 里带 error）
    okCount: files.filter((f) => f.path).length,
    failCount: files.filter((f) => f.error).length,
    // ⚠️ 被跳过的（超片长/超过 12 个上限）也要报出来，别让它无声消失
    ...(skipped.length ? { skipped, skippedCount: skipped.length } : {}),
    ...(skipped.length ? {
      note: `有 ${skipped.length} 个时间点被跳过（见 skipped），其余正常抽出`,
    } : {}),
  }
}

/** 取原始字节（弹幕这类非 JSON 的用它） */
async function rawGetBinary(url, opts = {}) {
  return new Promise((resolve, reject) => {
    const u = new URL(url)
    const req = httpsRequest({
      hostname: u.hostname,
      path: u.pathname + u.search,
      method: 'GET',
      headers: {
        'User-Agent': UA,
        Referer: 'https://www.bilibili.com/',
        // ⚠️ 要 identity：见 biliDanmaku 那段说明（响应头谎报 deflate）
        'Accept-Encoding': 'identity',
        ...(opts.cookie ? { Cookie: opts.cookie } : {}),
      },
      timeout: TIMEOUT_MS,
    }, (res) => {
      const chunks = []
      res.on('data', (c) => chunks.push(c))
      res.on('end', () => resolve({ status: res.statusCode, buf: Buffer.concat(chunks), headers: res.headers }))
    })
    req.on('timeout', () => req.destroy(new Error('请求超时')))
    req.on('error', reject)
    req.end()
  })
}

/**
 * 在途的 ffmpeg 句柄。
 *
 * ⚠️ 2026-12-05 加（方案第 1 块「B 站及时停止定时器并回收受管 ffmpeg」）：
 *    原来句柄只在 runFfmpeg 那个 Promise 闭包里，模块层拿不到 ⇒ 进程被停时
 *    正在跑的 ffmpeg（最长 30 秒超时）会被**直接丢下变孤儿**。
 *    `backend/bili/server.mjs` 也没有信号处理。
 *    ⇒ 这里维护一份在途清单，导出 `killAllFfmpeg()`，由 server 的信号处理调用。
 */
const inflightFfmpeg = new Set()

/** 停掉所有在途 ffmpeg（B 站后端退出前调用）。返回停掉了几个。 */
export function killAllFfmpeg() {
  let n = 0
  for (const p of inflightFfmpeg) {
    try { p.kill() } catch { /* 已经退了 */ }
    n += 1
  }
  inflightFfmpeg.clear()
  return n
}

/** 跑一次 ffmpeg，收 stdout/stderr，带超时 */
function runFfmpeg(args, timeoutMs = 30000) {
  return new Promise((resolve) => {
    const p = spawn('ffmpeg', args, { windowsHide: true })
    inflightFfmpeg.add(p)
    let err = ''
    p.stderr.on('data', (b) => { if (err.length < 2000) err += b.toString('utf8') })
    const timer = setTimeout(() => { try { p.kill() } catch { /* 已退 */ } }, timeoutMs)
    p.on('close', (code) => {
      clearTimeout(timer)
      inflightFfmpeg.delete(p)
      if (code === 0) resolve({ ok: true })
      else resolve({ ok: false, err: err.slice(0, 300) })
    })
    p.on('error', (e) => {
      clearTimeout(timer)
      inflightFfmpeg.delete(p)
      resolve({ ok: false, err: String(e.message) })
    })
  })
}
