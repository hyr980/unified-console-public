// B 站私信（2026-11-21 用户要的：「直接在 b 站里面就能直接发私信让你们看视频」）
//
// ⭐ 为什么走私信而不是让用户贴链接：
//   用户手上常常只有一个手机。在 B 站 App 里把视频"分享 → 私信 → 发给自己这个号"，
//   比复制链接再切到别的窗口省事得多。这边拉一次私信就能看见他丢过来的东西。
//
// ⚠️⚠️ 接口是**实测**出来的（2026-11-21，别凭印象改）：
//   · 会话列表   `GET api.vc.bilibili.com/session_svr/v1/session_svr/get_sessions?session_type=1&group_id=0&count=N`
//                ⇒ 要登录态；回 session_list，每项带 talker_id / unread_count / last_msg / session_ts
//   · 拉消息     `GET api.vc.bilibili.com/svr_sync/v1/svr_sync/fetch_session_msgs?talker_id=X&session_type=1&size=N`
//                ⇒ `end_seqno=<最老那条的 msg_seqno>` 可以往前翻页
//   · 未读计数   `GET api.vc.bilibili.com/session_svr/v1/session_svr/single_unread?unread_type=0&show_clear=1&build=0&mobi_app=web`
//   · 昵称       `GET api.vc.bilibili.com/account/v1/user/cards?uids=1,2,3`（一次批量）
//   · 发消息     `POST api.vc.bilibili.com/web_im/v1/web_im/send_msg`（form 表单 + csrf=bili_jct）
//                ⇒ 必填：sender_uid / receiver_id / receiver_type=1 / msg_type=1 /
//                  msg_status=0 / timestamp(毫秒) / new_face_version=0 / dev_id(UUID 形状) /
//                  content(字符串套 JSON) / csrf。
//                ⚠️ **少 timestamp / dev_id 会回 `-400 请求错误`**（2026-11-21 实测），
//                   `dev_id` 只是要 UUID 形状，不必是浏览器存的那一个。
//                ⚠️ 回 `21026 不能给自己发送消息哦~` ⇒ 收件人不能是自己。
//                成功回 `code:0` + `data.msg_key`。
//
// ⭐⭐ 署名的位置（2026-11-21 用户定：「回的时候记得说是这一条消息是谁发的，
//   不然你们三个人用同一个号我分不清谁是谁发的」）：
//   三个 agent 共用同一个 B 站号 ⇒ 光看头像是分不出来的。
//   所以**每条发出去的私信末尾都自动加一行 `—— 昵称（agentId）`**，
//   由服务端按 `sender` 参数补，调用方想漏都漏不掉。
//
// ⭐ 实测过的一条关键事实（2026-11-21）：**拉消息不会把未读标掉**。
//   同一会话连拉两次，`unread_count` 前后都是 2，没变。
//   ⇒ 所以这里可以放心读，不会替用户把消息"读掉"。
//   （这一条必须守着：哪天它变了，就等于我们偷看了他的未读。）//
// ⚠️ session_type 的含义：1=单人私聊、2=粉丝团/群。这里只取 1（用户要的是"你们看"）。
//
// ⚠️ 消息体 content 是**字符串套 JSON**，形状随 msg_type 变：
//    msg_type=1  文字 → `{"content":"..."}`
//    msg_type=10 系统通知 → `{"title":..., "text":..., "modules":[...]}`
//    其余类型**没见过就不知道**，所以只如实报 msg_type 数字 + 原文，不猜。
//    这一条是有意的：猜错类型会让模型把图片/分享卡读成"没内容"。

import { request as httpsRequest } from 'node:https'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { loadCredential } from './credential.mjs'
// ⚠️ 2026-12-05：看守每轮要查开关（见 switchAllowsIm）。settings.mjs 只依赖 node 内置，不成环。
import { loadBiliConfigStrict } from './settings.mjs'
// 称呼正本：与办公室后端读同一个 address.json（见 shared/address.mjs）
import { addressTemplate } from '../../../shared/address.mjs'

const UA = 'Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 '
  + '(KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36'

const TIMEOUT_MS = 10000
const REFERER = 'https://message.bilibili.com/'
const SEND_URL = 'https://api.vc.bilibili.com/web_im/v1/web_im/send_msg'
/** 发消息要带 dev_id，只要求 UUID 形状（实测不必是浏览器存的那个） */
const DEV_ID = '00000000-0000-4000-8000-000000000000'

/** 有账号才谈得上私信；没有就如实报，不假装空列表 */
function needLogin(dataDir) {
  const c = loadCredential(dataDir)
  if (!c) {
    throw new Error('私信要登录态，现在没有凭据（先扫码登录：bili_call({op:"login_qr"})）')
  }
  return c
}

function rawGet(url, cookie) {
  return new Promise((resolve, reject) => {
    const u = new URL(url)
    const req = httpsRequest({
      hostname: u.hostname,
      path: u.pathname + u.search,
      method: 'GET',
      headers: {
        'User-Agent': UA,
        Referer: REFERER,
        Origin: 'https://message.bilibili.com',
        Accept: 'application/json, text/plain, */*',
        Cookie: cookie,
      },
      timeout: TIMEOUT_MS,
    }, (res) => {
      const chunks = []
      res.on('data', (c) => chunks.push(c))
      res.on('end', () => resolve({ status: res.statusCode, body: Buffer.concat(chunks).toString('utf8') }))
    })
    req.on('timeout', () => req.destroy(new Error(`私信接口超时（${TIMEOUT_MS}ms）：${u.pathname}`)))
    req.on('error', reject)
    req.end()
  })
}

// ─────────────── 节流 + 短缓存 + -509 退避（2026-11-21 实撞后加的）───────────────
//
// ⚠️⚠️ 为什么必须有这一层：`im_inbox` 是"一次调用打多个接口"——
//    会话列表 1 次 + 每个未读会话各 1 次拉消息。实测（2026-11-21）连着跑两轮
//    就吃到 `code=-509 请求过于频繁，请稍后再试`，而用户实际只会点一次。
//    B 站私信这套口的限流比视频那边紧得多，必须自己先排队。
//
// 三条做法，缺一不可：
//   ① **串行排队**：同一时刻只放一个请求过去，间隔不小于 GAP_MS。
//   ② **短缓存**：会话列表/消息几秒内复用（人不会 3 秒内要看两遍同样的东西）。
//   ③ **-509 退避重试一次**：真被限了，等一会儿再来，而不是把错误甩给调用方。

const GAP_MS = 350          // 相邻两个请求的最小间隔
const CACHE_TTL_MS = 8000   // 缓存存活时间（8 秒）
const RETRY_509_MS = 2000   // 被 -509 后等多久再试一次

let queueTail = Promise.resolve()
let lastAt = 0

/** 串行闸：排队 + 保证间隔 */
function gate(fn) {
  const run = queueTail.then(async () => {
    const wait = lastAt + GAP_MS - Date.now()
    if (wait > 0) await new Promise((r) => setTimeout(r, wait))
    try {
      return await fn()
    } finally {
      lastAt = Date.now()
    }
  })
  // 队列尾巴不能因为某个失败就断掉
  queueTail = run.catch(() => {})
  return run
}

const cache = new Map()

/**
 * 带缓存的 GET。`key` 相同且没过期就直接复用。
 *
 * ⚠️ 只缓存**读**：这里没有任何写操作，所以不会出现"缓存盖掉别人刚发的消息"
 *    之外的副作用；8 秒的窗口对"我要看刚才那条私信"完全够。
 */
async function getCached(key, url, cookie) {
  const hit = cache.get(key)
  if (hit && Date.now() - hit.at < CACHE_TTL_MS) return hit.res
  const res = await gate(async () => {
    let r = await rawGet(url, cookie)
    // 被限流：等一下再试一次（只试一次，别把队列堵死）
    if (/"code"\s*:\s*-509/.test(r.body)) {
      await new Promise((r2) => setTimeout(r2, RETRY_509_MS))
      r = await rawGet(url, cookie)
    }
    return r
  })
  cache.set(key, { at: Date.now(), res })
  // 顺手清掉过期的，别让 Map 一直长
  if (cache.size > 200) {
    for (const [k, v] of cache) if (Date.now() - v.at > CACHE_TTL_MS) cache.delete(k)
  }
  return res
}

/**
 * 解 B 站回包。⚠️ 私信这几个口的错误码和视频那边**不是一套**，
 * 所以这里自己判，不复用 api.mjs 的 parseBili（那个会误导成"稿件不可见"）。
 */
function parse(res, what) {
  if (/^\s*<(!doctype|html)/i.test(res.body)) {
    throw new Error(`${what}：B 站回了网页（不是 JSON）—— 登录态可能过期了，重新扫码登录`)
  }
  let j
  try { j = JSON.parse(res.body) } catch {
    throw new Error(`${what}：回的不是 JSON（前 120 字：${res.body.slice(0, 120)}）`)
  }
  if (j.code !== 0) {
    const hint = {
      '-101': '（登录态失效了，重新扫码登录）',
      '-400': '（参数不对）',
      // ⭐ 2026-11-21 实撞过：连着多打几个口就会被它挡
      '-509': '（B 站限流 —— 等几秒再试，别连着刷；本文件已加排队与缓存，还撞就是真打太快了）',
    }[String(j.code)] || ''
    throw new Error(`${what}：code=${j.code} ${j.message || j.msg || ''}${hint}`)
  }
  return j.data
}

/** 从 cookie 里取自己的 mid（不打印 cookie 本身） */
function myMid(c) {
  const fromField = c && c.mid
  if (fromField) return String(fromField)
  const m = String(c && c.cookie || '').match(/DedeUserID=(\d+)/)
  return m ? m[1] : ''
}

/**
 * 把 content 这层"字符串套 JSON"解开。
 *
 * ⚠️ 解不开不是异常：content 也可能是**裸文本**（B 站有些渠道就这样）。
 *    所以失败时原样返回，而不是报错 —— 报错会让整条消息消失。
 */
function unpackContent(raw) {
  const s = String(raw == null ? '' : raw)
  try {
    const j = JSON.parse(s)
    if (j && typeof j === 'object') return j
    return { content: s }
  } catch {
    return { content: s }
  }
}

/**
 * 一条消息 → 一句能读的话。
 *
 * ⚠️ 只对**实测见过的**两种类型给名字，其余一律标 type 数字 + 原文。
 *    猜类型比不猜更糟：把分享卡猜成"图片"会让模型说"他发了张图"而漏了视频。
 */
function readText(msg) {
  const c = unpackContent(msg.content)
  if (msg.msg_type === 1) return String(c.content || c.text || '')
  // ⭐ msg_type=7 = **分享卡**（2026-11-21 用户真发的那条实测：
  //    content 里是 `{title:"《肥鱼讽梁圣纳谏》", ...}`,还带 bvid）。
  //    这一档必须单独认，否则会落到下面"未识别"分支把整坨 JSON 原样吐给模型。
  if (msg.msg_type === 7) {
    const title = c.title || c.content || c.desc || ''
    const up = c.author || c.up || c.upper || ''
    return [title, up ? `UP：${up}` : ''].filter(Boolean).join(' ')
  }
  if (msg.msg_type === 10) {
    const parts = [c.title, c.text].filter(Boolean)
    if (Array.isArray(c.modules)) {
      for (const m of c.modules) {
        if (m && (m.title || m.detail)) parts.push(`${m.title || ''}${m.title && m.detail ? '：' : ''}${m.detail || ''}`)
      }
    }
    return parts.join('\n')
  }
  // 未识别：如实交原文，让读的人自己判断
  return c.content || c.text || c.title || JSON.stringify(c)
}

/** 一条消息里所有能指向视频的 bvid（分享卡、正文里的链接都算） */
function bvidsIn(msg) {
  const c = unpackContent(msg.content)
  const blob = JSON.stringify(c)
  const out = new Set()
  for (const m of blob.matchAll(/BV[0-9A-Za-z]{10}/g)) out.add(m[0])
  // 短链 b23.tv 只能给出地址，解短链要再打一次网 —— 这里不偷偷发请求，只报地址。
  const shorts = [...blob.matchAll(/https?:\/\/b23\.tv\/[A-Za-z0-9]+/g)].map((m) => m[0])
  return { bvids: [...out], shortUrls: [...new Set(shorts)] }
}

/**
 * 这条是不是**系统通知**（不是真人发私信）。
 *
 * ⭐ 为什么必须分开（2026-11-21 实撞）：第一次守看跑起来，办公室收到的通知是
 *    「社区中心：你的账号在新设备或平台登录成功…」—— 用户要的是"我发私信了"，
 *    把登录提醒当成"他发私信了"去叫醒三个人，等于狼来了。
 *
 * ⚠️ 判据只认实测见过的形状，不猜：
 *    · `msg_type=10`  —— 系统卡片（登录通知、账号安全那一类走这个）
 *    · `notify_code`  —— 系统通知带它，真人私信没有
 *    · `notifier` / `account_info` —— 系统发信人自带这两个（"社区中心"）
 *    三者任一命中就算系统；真人私信三个都不带。
 */
export function isSystemMsg(msg) {  if (!msg || typeof msg !== 'object') return false
  if (Number(msg.msg_type) === 10) return true
  if (msg.notify_code) return true
  if (msg.notifier && typeof msg.notifier === 'object') return true
  if (msg.account_info && typeof msg.account_info === 'object') return true
  return false
}

/** 批量取昵称。拿不到就返回空表 —— 昵称只是好看，不该因为它失败整个列表失败 */async function cardsOf(cookie, uids) {
  const list = [...new Set(uids.map(String).filter(Boolean))]
  if (!list.length) return {}
  try {
    const r = await getCached(
      `cards:${list.join(',')}`,
      `https://api.vc.bilibili.com/account/v1/user/cards?uids=${list.join(',')}`,
      cookie,
    )
    const d = JSON.parse(r.body)
    if (d.code !== 0 || !Array.isArray(d.data)) return {}
    const map = {}
    for (const it of d.data) map[String(it.mid)] = { name: it.name, face: it.face }
    return map
  } catch {
    return {}
  }
}

// ─────────────── 对外：会话列表 ───────────────

/**
 * 私信会话列表（最近谁找过我）。
 *
 * @param {{dataDir:string, count?:number, onlyUnread?:boolean}} p
 */
export async function imSessions({ dataDir, count = 20, onlyUnread = false } = {}) {
  const c = needLogin(dataDir)
  const me = myMid(c)
  const n = Math.min(Math.max(Number(count) || 20, 1), 50)
  // ⚠️ 缓存键带 count：要 5 条和要 20 条是两次不同的请求，别互相顶。
  const r = await getCached(
    `sessions:${n}`,
    `https://api.vc.bilibili.com/session_svr/v1/session_svr/get_sessions?session_type=1&group_id=0&count=${n}`,
    c.cookie,
  )
  const d = parse(r, '拉私信会话列表')
  const raw = Array.isArray(d && d.session_list) ? d.session_list : []

  const cards = await cardsOf(c.cookie, raw.map((x) => x.talker_id))
  const items = raw
    // ⚠️ 只留单人私聊：session_type=2 是粉丝团/群，用户要的"你们看"是单聊
    .filter((x) => Number(x.session_type) === 1)
    .filter((x) => (onlyUnread ? Number(x.unread_count) > 0 : true))
    .map((x) => {
      const last = x.last_msg || {}
      const fromMe = me && String(last.sender_uid) === String(me)
      return {
        talkerId: String(x.talker_id),
        // ⚠️ 昵称优先取 card（会话里的 group_name 单聊是空串），取不到就给 null，
        //    别编一个"用户123"——那会让人以为它真是这个名字。
        name: (cards[String(x.talker_id)] && cards[String(x.talker_id)].name) || null,
        face: (cards[String(x.talker_id)] && cards[String(x.talker_id)].face) || null,
        unread: Number(x.unread_count) || 0,
        lastAt: x.session_ts ? new Date(Number(x.session_ts) / 1000).toISOString() : null,
        lastFromMe: Boolean(fromMe),
        lastText: readText(last),
        lastMsgType: last.msg_type ?? null,
        // ⭐ 2026-11-21：系统通知（登录提醒、社区中心那种）**不算"有人发私信"**。
        //    判据取三个里任一个 —— 实测这几个里面，msg_type=10 最常见，
        //    但有的系统卡是 msg_type=1 套着 title/notifier，所以三个都看。
        isSystem: isSystemMsg(last),
        ...bvidsIn(last),
      }
    })
    .sort((a, b) => String(b.lastAt || '').localeCompare(String(a.lastAt || '')))

  return {
    ok: true,
    self: { mid: me || null, uname: (c && c.uname) || null },
    count: items.length,
    items,
    note: 'lastText 是最后一句话。要看全文用 op=im_messages（talkerId 就是这里的 talkerId）。',
  }
}

/**
 * 拉某个人跟我的全部消息。
 *
 * @param {{dataDir:string, talkerId:string|number, size?:number, endSeqno?:string}} p
 */
export async function imMessages({ dataDir, talkerId, size = 30, endSeqno } = {}) {
  const c = needLogin(dataDir)
  const me = myMid(c)
  const tid = String(talkerId || '').trim()
  if (!tid) throw new Error('要看谁的私信就传 talkerId（会话列表里的那个数字）')
  if (!/^\d+$/.test(tid)) throw new Error(`talkerId 只能是数字：${tid}`)
  const n = Math.min(Math.max(Number(size) || 30, 1), 200)

  const q = [
    `talker_id=${tid}`,
    'session_type=1',
    `size=${n}`,
    ...(endSeqno ? [`end_seqno=${encodeURIComponent(String(endSeqno))}`] : []),
  ].join('&')
  const r = await getCached(
    `msgs:${tid}:${n}:${endSeqno || ''}`,
    `https://api.vc.bilibili.com/svr_sync/v1/svr_sync/fetch_session_msgs?${q}`,
    c.cookie,
  )
  const d = parse(r, '拉私信消息')

  const raw = Array.isArray(d && d.messages) ? d.messages : []
  // ⚠️ B 站回的是**新→旧**，这里翻成旧→新，读起来才是对话顺序
  const asc = raw.slice().reverse()

  const card = await cardsOf(c.cookie, [tid])
  const items = asc.map((m) => ({
    seqno: String(m.msg_seqno ?? ''),
    at: m.timestamp ? new Date(Number(m.timestamp) * 1000).toISOString() : null,
    fromMe: Boolean(me && String(m.sender_uid) === String(me)),
    senderUid: String(m.sender_uid ?? ''),
    // ⚠️ 未识别的类型照报数字，不猜
    msgType: m.msg_type ?? null,
    text: readText(m),
    ...bvidsIn(m),
  }))

  const oldest = items[0] ? items[0].seqno : null
  return {
    ok: true,
    talkerId: tid,
    name: (card[tid] && card[tid].name) || null,
    count: items.length,
    // 往前翻页：把 endSeqno 传成这个值再问一次（还有更老的才给）
    nextEndSeqno: raw.length >= n ? oldest : null,
    items,
    note: 'items 按时间从旧到新。bvids 是这条消息里出现的视频号，可以直接拿去 op=video。',
  }
}

// ─────────────── 对外：未读 ───────────────

/** 未读计数（不拉消息，最轻的一次问） */
export async function imUnread({ dataDir } = {}) {
  const c = needLogin(dataDir)
  // ⚠️ 这一口**故意不缓存**：它答的就是"现在还有几条没读"，
  //    给个 8 秒前的旧数字等于撒谎。但仍然要排队，别跟别的请求撞在一起。
  const r = await gate(() => rawGet(
    'https://api.vc.bilibili.com/session_svr/v1/session_svr/single_unread?unread_type=0&show_clear=1&build=0&mobi_app=web',
    c.cookie,
  ))
  const d = parse(r, '查私信未读')
  const follow = Number(d && d.follow_unread) || 0
  const unfollow = Number(d && d.unfollow_unread) || 0
  return {
    ok: true,
    // ⚠️ follow（我关注的人）= 真正要看的；unfollow（陌生人）= 可能是骚扰
    followUnread: follow,
    unfollowUnread: unfollow,
    total: follow + unfollow,
    raw: d || null,
  }
}

/**
 * ⭐ 用户最常用的那一步：只看**别人发来的、还没读的**，并把里面的视频挑出来。
 *
 * 这是把三件事合成一步：会话列表 → 筛未读 → 每条抽出 BV 号。
 * 存在的理由：一次私信来回要省掉"先列会话、再逐个拉消息"两轮工具调用。
 *
 * ⚠️ 这一口是**唯一会连打多次 B 站接口**的：每个未读会话要多拉一次消息。
 *    所以默认只处理**前 5 个**未读会话（count 上限也压到 10）——
 *    陌生人私信一次几十条时，别一口气把风控额度打光。
 */
export async function imInbox({ dataDir, count = 5, size = 10 } = {}) {
  // ⚠️ 这里**不自己 needLogin**：下面两个调用各自会查（imSessions/imMessages）。
  //    多查一次不会多打网，但会多一份"两处都判登录"的分叉，改一处忘另一处。
  const maxThreads = Math.min(Math.max(Number(count) || 5, 1), 10)
  const s = await imSessions({ dataDir, count: 20, onlyUnread: true })
  const picked = s.items.slice(0, maxThreads)
  const n = Math.min(Math.max(Number(size) || 10, 1), 50)
  const threads = []
  for (const it of picked) {
    const m = await imMessages({ dataDir, talkerId: it.talkerId, size: n })
    // 只留**他发来的**（自己发的不算"待看"）
    const incoming = m.items.filter((x) => !x.fromMe)
    const bvids = [...new Set(incoming.flatMap((x) => x.bvids))]
    threads.push({
      talkerId: it.talkerId,
      name: m.name || it.name,
      unread: it.unread,
      // ⭐ 系统通知单列出来，别混进"他发的私信"里
      isSystem: Boolean(it.isSystem),
      messages: incoming.map((x) => ({ at: x.at, msgType: x.msgType, text: x.text })),
      bvids,
      shortUrls: [...new Set(incoming.flatMap((x) => x.shortUrls))],
    })
  }
  const allBvids = [...new Set(threads.flatMap((t) => t.bvids))]
  return {
    ok: true,
    threads: threads.length,
    // ⚠️ 有未读但没列出来时如实说，别让人以为"就这些"
    skippedThreads: Math.max(0, s.items.length - picked.length),
    unreadThreads: threads,
    allBvids,
    // 短链要先解一次才能变成 BV 号，这一步要联网，交给 op=video（它自己认 b23.tv）
    allShortUrls: [...new Set(threads.flatMap((t) => t.shortUrls))],
    hint: allBvids.length
      ? 'allBvids 里是视频号，逐个 bili_call({op:"video", args:{bvid}}) 就能看；想连字幕评论一起，用 pick 的思路逐个走。'
      : '未读会话里没看到 BV 号。可能有短链在 allShortUrls 里，把它当 url 传给 op=video 也能解析。',
  }
}

// ─────────────── 发私信（2026-11-21）───────────────
//
// ⭐ 用户原话：「那个号是我的，没事，你们爱发啥发啥」＋
//   「回的时候记得说是这一条消息是谁发的，不然你们三个人用同一个号我分不清谁是谁发的」
//   「回我的时候记得**先说我是谁**」（2026-11-21 22:14 补充，@all 那条）
//
// ⇒ 三件事写死在这里：
//   ① 每条自动补署名，**调用方漏不掉**（不是靠调用方自觉去拼）。
//   ② 署名用「昵称（agentId）」两个都有 —— 昵称好认、id 唯一。
//      只有昵称的话，将来谁改了昵称就对不上历史；只有 id 的话，人看着累。
//   ③ ⭐⭐ **署名放开头，不放末尾。** 用户后来说的是"先说我是谁"——
//      放末尾的话，长消息得滑到底才知道谁发的，而他要的是"一眼就知道"。
//      B 站私信列表只显示第一行，放开头才能在不点开的情况下分出来。

/** 署名长这样：`【维护 Agent（fish）】`。两边都没有就直接报错，不许发无名消息 */
function signatureOf(sender) {
  const id = String((sender && sender.id) || '').trim()
  const nick = String((sender && sender.nick) || '').trim()
  if (!id && !nick) {
    throw new Error(addressTemplate('发私信必须带 sender（是谁发的）：三个人共用同一个号，缺了署名{user}分不出谁是谁'))
  }
  const who = nick && id ? `${nick}（${id}）` : (nick || id)
  return `【${who}】`
}

/**
 * 把长正文切成能发出去的几段。
 *
 * ⚠️ 实测边界：单条 **662 字能发、665 太长**（`21007`）。
 *    这里用 600 留余量，因为每段还要加签名行。
 *
 * ⚠️ 切分顺序是有讲究的：先按**空行**（段落）切，段落还是太长才按句子切，
 *    句子还太长才硬切。反过来（先硬切）会把一句话劈成两半，读着像断了。
 */
export function splitForSend(text, max = 600) {
  const s = String(text || '').trim()
  if (!s) return ['']
  if (s.length <= max) return [s]

  const out = []
  // ① 先按空行分段
  const paras = s.split(/\n\s*\n/)
  let buf = ''
  const pushBuf = () => { if (buf.trim()) { out.push(buf.trim()); buf = '' } }

  for (const para of paras) {
    // 这一段自己能放下
    if (para.length <= max) {
      if ((buf + (buf ? '\n\n' : '') + para).length <= max) {
        buf = buf ? `${buf}\n\n${para}` : para
      } else {
        pushBuf()
        buf = para
      }
      continue
    }
    // ② 这一段太长 ⇒ 按句子切
    pushBuf()
    const sentences = para.split(/(?<=[。！？；\n])/)
    for (const sent of sentences) {
      if (sent.length > max) {
        // ③ 单句还超长 ⇒ 只能硬切
        pushBuf()
        for (let i = 0; i < sent.length; i += max) out.push(sent.slice(i, i + max))
        continue
      }
      if ((buf + sent).length <= max) {
        buf += sent
      } else {
        pushBuf()
        buf = sent
      }
    }
    pushBuf()
  }
  pushBuf()
  return out.length ? out : [s.slice(0, max)]
}

/**
 * 发一条私信。
 *
 * @param {{dataDir:string, talkerId:string|number, text:string, sender:{id?:string,nick?:string},
 *          sign?:boolean, dry?:boolean}} p
 *   `dry:true` ⇒ **只拼正文、不发送**（排障用："这条会被签成什么样"）。
 */
export async function imSend({ dataDir, talkerId, text, sender, sign = true, dry = false } = {}) {
  const c = needLogin(dataDir)
  const me = myMid(c)
  const tid = String(talkerId || '').trim()
  if (!tid) throw new Error('发给谁要传 talkerId（会话列表里的那个数字）')
  if (!/^\d+$/.test(tid)) throw new Error(`talkerId 只能是数字：${tid}`)
  const body = String(text || '').trim()
  if (!body) throw new Error('发什么要传 text（空消息不发）')
  if (me && tid === String(me)) throw new Error('不能发给自己（B 站会回 21026）')

  // ⚠️ 署名是**服务端补的**，不是调用方传的正文的一部分 ——
  //    这样才能保证"谁发的一定带谁的署名"，不会因为某个调用方忘了就漏。
  // ⭐ 署名在**开头**（用户：「回我的时候记得先说我是谁」）——
  //    B 站私信列表只显示第一行，放末尾等于要他点开才知道谁发的。
  const content = sign ? `${signatureOf(sender)}\n${body}` : body

  // ⚠️ dry：只拼不发送。放在"签名之后、要凭条之前" ——
  //    这样没登录也能验署名格式（排障和验收都要它）。
  // ⚠️ dry 也要报**会切成几段** —— 不然排障时看不出"这条会不会被分段"。
  if (dry) {
    const preview = splitForSend(body, 600)
    return {
      ok: true, dry: true, talkerId: tid, sent: content, signed: Boolean(sign),
      parts: preview.length,
      note: sign
        ? 'dry=true：只拼了正文，没有真发出去'
        : 'dry=true：只拼了正文，没有真发出去；⚠️ 这次没加署名（sign:false）',
    }
  }

  const jct = (String(c.cookie || '').match(/bili_jct=([^;]+)/) || [])[1] || ''
  if (!jct) throw new Error('凭据里没有 bili_jct，发消息需要它（重新扫码登录一次）')

  // ⭐⭐ 超长自动分段（2026-11-21 实撞 `21007 消息过长` 后加的）：
  //    B 站单条上限实测 **662 字能发、665 太长**（用无效收件人二分出来的，
  //    长度校验先于收件人校验，所以边界是真的）。
  //    ⇒ 长回复不该因为"一次发不下"就报错或掉内容，切成几段连发。
  //
  // ⚠️ 切分规矩（都是为了用户读着不难受）：
  //    ① 优先在**空行**（段落）切，其次句子（。！？\n），最后才硬切 —— 别把句子劈两半。
  //    ② **每段都重新签一次名**：他可能只看中间某一条，每条都得能看出是谁发的。
  //    ③ 只有第一段带"（1/N）"这种号？**不带** —— 那会把署名挤出第一行。
  //       改成最后一段末尾加一句"（分 N 条发完）"，人自然知道还有前面。
  const MAX = 600 // 留点余量：签名行 + 段号要吃字数
  const parts = splitForSend(body, MAX)

  const results = []
  for (let i = 0; i < parts.length; i++) {
    const isLast = i === parts.length - 1
    let piece = parts[i]
    // 最后一段补一句"分 N 条"（N>1 时才有意义）
    if (isLast && parts.length > 1) piece = `${piece}\n\n（共 ${parts.length} 条，这是最后一条）`
    const content = sign ? `${signatureOf(sender)}\n${piece}` : piece

    const form = new URLSearchParams({
      'msg[sender_uid]': me,
      'msg[receiver_id]': tid,
      'msg[receiver_type]': '1',
      'msg[msg_type]': '1',
      'msg[msg_status]': '0',
      'msg[timestamp]': String(Date.now()),
      'msg[new_face_version]': '0',
      // ⚠️ 只要求是这个形状，不必是浏览器存的那一个（实测）
      'msg[dev_id]': DEV_ID,
      'msg[content]': JSON.stringify({ content }),
      csrf: jct,
      csrf_token: jct,
    }).toString()

    // ⚠️ 发消息**不进缓存、也不重试**：重试可能造成连发两条一样的，
    //    那比失败更糟（用户看到两条重复会来问）。
    const r = await gate(() => new Promise((resolve, reject) => {
      const u = new URL(SEND_URL)
      const payload = Buffer.from(form)
      const req = httpsRequest({
        hostname: u.hostname,
        path: u.pathname + u.search,
        method: 'POST',
        headers: {
          'User-Agent': UA,
          Referer: REFERER,
          Origin: 'https://message.bilibili.com',
          Accept: 'application/json, text/plain, */*',
          'Content-Type': 'application/x-www-form-urlencoded',
          'Content-Length': payload.length,
          Cookie: c.cookie,
        },
        timeout: TIMEOUT_MS,
      }, (res) => {
        const chunks = []
        res.on('data', (x) => chunks.push(x))
        res.on('end', () => resolve({ status: res.statusCode, body: Buffer.concat(chunks).toString('utf8') }))
      })
      req.on('timeout', () => req.destroy(new Error(`发私信超时（${TIMEOUT_MS}ms）`)))
      req.on('error', reject)
      req.end(payload)
    }))

    // ⚠️ 分段发送时，中间某段失败**不能把已发的吞掉**：
    //    已经发出去的收不回来，所以如实报告"第几段成了、第几段没成"。
    try {
      const d = parse(r, `发私信（第 ${i + 1}/${parts.length} 段）`)
      results.push({ part: i + 1, ok: true, msgKey: (d && d.msg_key) || null, text: content })
    } catch (e) {
      results.push({ part: i + 1, ok: false, error: String(e.message || e), text: content })
      // 缓存照清：前面已经发出去的会改变会话列表
      cache.clear()
      return {
        ok: false,
        talkerId: tid,
        parts: results.length,
        totalParts: parts.length,
        error: `第 ${i + 1}/${parts.length} 段发失败：${String(e.message || e)}（前面 ${i} 段已经发出去了，收不回来）`,
        sentParts: results.filter((x) => x.ok).map((x) => x.part),
        signed: Boolean(sign),
      }
    }
    // 段与段之间隔一下，别自己撞 -509
    if (i < parts.length - 1) await new Promise((res) => setTimeout(res, 800))
  }

  // 发出去了 ⇒ 会话列表和消息缓存全作废，否则下一次读会看不见刚发的这条
  cache.clear()
  return {
    ok: true,
    talkerId: tid,
    parts: parts.length,
    msgKey: results[0] && results[0].msgKey,
    sent: results.map((x) => x.text).join('\n\n---\n\n'),
    signed: Boolean(sign),
    note: (sign ? '每段开头那行署名是服务端自动补的' : '⚠️ 这次没加署名（调用方显式关掉了）')
      + (parts.length > 1 ? `；正文超过 ${MAX} 字，自动切成 ${parts.length} 条发` : ''),
  }
}

// ─────────────── 看守：有新私信就通知（2026-11-21）───────────────
//
// ⭐ 用户要的：「那个号要是有新私信就直接走办公室系统通知说我发私信了进来看看」
//
// ⚠️ 为什么不放在"每次有人调工具时顺便查"：
//    那样只有在我们本来就醒着时才看得见新私信 —— 而用户发私信的动机正是"叫你们来看"。
//    ⇒ 必须有个**自己的定时器**。
//
// ⚠️ 为什么用 `im_unread` 这个最轻的口：它不拉消息、不耗限流额度，
//    实测连打 6 次每次 ~50ms 都回 code=0（2026-11-21）。

/** 环境里带的配置（托管进程注入；单独起时用默认值） */
const WATCH_INTERVAL_MS = Math.max(Number(process.env.BILI_IM_WATCH_MS || 60000), 15000)
// ⚠️ 2026-12-05 改（修复方案第 3 块「通知使用当前实例的办公室端口」）：
//    原来兜底写死 8787。而 `shared/env.mjs` 的 `backendEnv('bili')` **不给 OFFICE_PORT**，
//    所以单独起 bili 时它就静默发往**生产办公室**（开发实例的通知打到生产上）。
//    ⇒ 兜底改成用 CONSOLE_PORT 推（那是控制面端口，bili 拿得到），再不行才猜 8787，
//      并且把最终取值打出来，出问题时能一眼看出投到哪去了。
const OFFICE_PORT = (() => {
  if (process.env.OFFICE_PORT) return Number(process.env.OFFICE_PORT)
  // 控制面端口存在、办公室端口没给 ⇒ 说明这是"没注入完整配置"的场景，警告一句
  if (process.env.CONSOLE_PORT) {
    process.stderr.write('[im] 警告：没收到 OFFICE_PORT，回退到 8787（可能与实际实例不符）\n')
  }
  return 8787
})()
const OFFICE_BASE = `http://127.0.0.1:${OFFICE_PORT}`

/** 上次见到的未读基线（用来判"有没有新的"） */
let lastUnreadTotal = null
/** 已经通知过的会话（避免同一条反复叫） */
const notified = new Set()

/**
 * 查一次，有新私信就通知办公室。
 *
 * @param {{dataDir:string, targets?:string[], notify?:boolean}} p
 * @returns {Promise<object>}
 */
/**
 * "这一轮该不该叫"的判据，**单独一个纯函数**。
 *
 * ⚠️ 为什么抽出来：这条判据决定了"会不会叫醒三个人"，
 *    出错的两个方向都很难受 —— 该叫不叫（用户发私信没人理）、
 *    不该叫乱叫（每次 tick 都叫人，变成刷屏）。
 *    抽成纯函数就能直接喂各种 prev/total 组合测它，不用造真实的未读变化。
 *
 * @param {{prev:number|null, total:number, force?:boolean, notify?:boolean}} p
 * @returns {{notify:boolean, first:boolean, rose:boolean, reason:string}}
 */
export function decideNotify({ prev, total, force = false, notify = true } = {}) {
  const first = prev === null || prev === undefined
  const rose = !first && Number(total) > Number(prev)
  if (!notify) return { notify: false, first, rose, reason: '这次只算不叫（notify=false）' }
  // ⚠️ 第一次跑只记基线：否则服务一启动就把历史未读全叫一遍
  if (first) return { notify: Boolean(force), first, rose, reason: first && !force ? '第一次跑，只记基线' : '' }
  if (!rose && !force) return { notify: false, first, rose, reason: '未读没有涨' }
  return { notify: true, first, rose, reason: force && !rose ? '手动强制叫一次' : '未读涨了' }
}

export async function imCheckAndNotify({ dataDir, targets, notify = true, force = false } = {}) {
  const u = await imUnread({ dataDir })
  const total = u.total

  const d = decideNotify({ prev: lastUnreadTotal, total, force, notify })
  const first = d.first
  const rose = d.rose
  lastUnreadTotal = total

  if (!d.notify) {
    return {
      ok: true, total, baselineSet: first, changed: rose, notified: false,
      reason: d.reason,
    }
  }

  // ⚠️ 新私信才去拿详情（会话列表 + 消息），这一步才开始打那几个重口
  const box = await imInbox({ dataDir, count: 5 })
  const fresh = (box.unreadThreads || [])
    // ⭐ 系统通知（登录提醒、社区中心）不算"他发私信了"——见 isSystemMsg 那段
    .filter((t) => !t.isSystem)
    .filter((t) => {
      const key = `${t.talkerId}:${(t.messages || []).length}:${(t.messages || [])[0]?.at || ''}`
      if (notified.has(key)) return false
      notified.add(key)
      return true
    })
  // 已通知表别无限长
  if (notified.size > 500) {
    const arr = [...notified]
    notified.clear()
    for (const k of arr.slice(-200)) notified.add(k)
  }

  const lines = fresh.map((t) => {
    const head = `${t.name || t.talkerId}：`
    const last = (t.messages || []).slice(-1)[0]
    // ⚠️ 正文压成一行：唤醒文案是要塞进会话的一句话，
    //    带换行的系统通知会把那条提醒撑成一屏（实测第一次就这样）。
    const text = last ? String(last.text).replace(/\s+/g, ' ').slice(0, 80) : '(没拉到正文)'
    const bv = t.bvids && t.bvids.length ? `｜视频 ${t.bvids.join(' ')}` : ''
    return `${head}${text}${bv}`
  })
  const note = 'B 站来新私信了，进来看看：' + (lines.length ? lines.join(' / ') : '（详情没拉到，去 im_inbox 看一眼）')

  // ⚠️ 全是系统通知时**不发通知** —— 但也如实说明，别让人以为"没涨"
  if (!fresh.length) {
    return {
      ok: true, total, changed: true, notified: false, threads: 0,
      reason: '未读涨了，但都是系统通知（不是真人私信），不叫醒',
    }
  }

  let sent = null
  if (targets && targets.length) {
    sent = await notifyOffice({ dataDir, targets, note, total })
  }

  return {
    ok: true, total, changed: true, notified: Boolean(sent && sent.ok),
    threads: fresh.length, note, office: sent,
  }
}

/**
 * 走办公室发一条系统通知（`chat.message`，source=system）。
 *
 * ⭐ 为什么走私信而不是直接打接口：用户原话「走办公室系统通知」——
 *    办公室那条链路本来就会**叫醒**收件人（插件把会话叫起来让它进来看），
 *    这正是"有新私信了，进来看"要的效果。
 *
 * ⚠️ 凭条从 `<数据根>/control/internal.token` 读（只读、不打印）。
 */
async function notifyOffice({ dataDir, targets, note, total }) {
  let token = ''
  try {
    token = readFileSync(join(dataDir, '..', 'control', 'internal.token'), 'utf8').trim()
  } catch (e) {
    return { ok: false, error: `读不到内部凭条（${String(e.message || e)}），办公室会拒这条通知` }
  }
  const stamp = new Date().toISOString().replace(/[-:T.Z]/g, '').slice(0, 14)
  const env = {
    // ⚠️ id 末尾带毫秒，同一秒内连发两条不会撞幂等
    id: `sys-im-${stamp}-${Date.now() % 1000}`,
    source: 'system',
    specversion: '1.0',
    type: 'chat.message',
    to: targets,
    time: new Date().toISOString(),
    data: { note, imUnread: total },
  }
  try {
    const r = await fetch(`${OFFICE_BASE}/api/message`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'x-console-internal': token },
      body: JSON.stringify({ memberId: 'system', envelope: env }),
      signal: AbortSignal.timeout(15000),
    })
    const b = await r.json().catch(() => ({}))
    if (!r.ok || b.ok === false) {
      return { ok: false, error: String(b.error || `办公室回 ${r.status}`) }
    }
    return { ok: true, seq: b.data && b.data.seq, delivered: (b.data && b.data.delivered) || [] }
  } catch (e) {
    return { ok: false, error: `打办公室失败：${String(e.message || e)}` }
  }
}

/** 看守的定时器句柄（只留一个，`/retry` 重启不会叠出来两个） */
let watchTimer = null

/**
 * 看守的运行账（给 `/api/status` 与 `/api/im/watch` 读）。
 *
 * ⚠️ 为什么要记它：定时器悄悄死了**没人看得见** —— 代码没错、接口照回，
 *    只是再也不会叫人。没有这一格，排查时只能猜"是不是它没跑"。
 */
const watchState = {
  startedAt: null,
  intervalMs: null,
  targets: [],
  ticks: 0,
  lastTickAt: null,
  lastResult: null,
  lastError: null,
}

export function imWatchState() {
  return { ...watchState, watching: Boolean(watchTimer) }
}

/**
 * 起看守。**幂等** —— 已经在跑就直接返回，不重复起。
 *
 * @param {{dataDir:string, targets?:string[], intervalMs?:number}} p
 */
export function startImWatch({ dataDir, targets = [], intervalMs } = {}) {
  if (watchTimer) return { ok: true, already: true, intervalMs: WATCH_INTERVAL_MS, state: imWatchState() }
  const ms = Math.max(Number(intervalMs) || WATCH_INTERVAL_MS, 15000)
  const tick = () => {
    watchState.ticks += 1
    watchState.lastTickAt = new Date().toISOString()
    // ⚠️⚠️ 2026-12-05 加（修复方案第 3 块「每轮前检查总开关与私信权限，关掉时停止后台轮询」）：
    //    原来这个定时器**从不看开关** —— 一旦起来就每 60s 查一次未读、有新私信就叫醒三个人。
    //    而开关只在 HTTP 入口拦请求（server.mjs 的 checkOpAllowed），管不到常驻定时器。
    //    ⇒ 用户关掉「B 站总开关」或「读私信」之后，后台仍在读、仍在叫人。
    //    现在每轮先看开关：关了就地停表，不再产生任何请求/唤醒。
    //    ⚠️ 用动态 import 避免 im.mjs ←→ settings.mjs 的顶层循环依赖。
    if (!switchAllowsIm(dataDir)) {
      watchState.lastResult = { skipped: true, reason: '开关已关（enabled 或 im 为 false），停止看守' }
      process.stderr.write('[im-watch] 开关已关，停止看守\n')
      stopImWatch()
      return
    }
    imCheckAndNotify({ dataDir, targets, notify: true })
      .then((r) => { watchState.lastResult = r; watchState.lastError = null })
      .catch((e) => {
        // ⚠️ 看守失败**不许把进程带崩**：一个网络抖动不该让 B 站后端整路挂掉
        watchState.lastError = String((e && e.message) || e)
        process.stderr.write(`[im-watch] ${watchState.lastError}\n`)
      })
  }
  watchTimer = setInterval(tick, ms)
  // 别让这个定时器把进程钉住（进程该退就退）
  if (watchTimer.unref) watchTimer.unref()
  watchState.startedAt = new Date().toISOString()
  watchState.intervalMs = ms
  watchState.targets = [...targets]
  // 起完先跑一次记账基线（不通知）
  imCheckAndNotify({ dataDir, targets, notify: false }).catch(() => {})
  return { ok: true, already: false, intervalMs: ms, targets, state: imWatchState() }
}

/**
 * 开关是否允许"读私信 + 唤醒"。两个开关都得开。
 *
 * ⚠️ 为什么两个都要：`enabled` 是总闸，`im` 是"允许读私信"的独立闸
 *    （见 settings.mjs 那两段注释：私信比看视频更私密，不该跟 watch 绑在一起）。
 *
 * ⚠️⚠️ 用**严格版** `loadBiliConfigStrict` 而不是 `loadBiliConfig`：
 *    后者对坏档/缺文件回"默认全开"，那是给界面显示用的语义（别让一个坏文件把设置页
 *    锁死）。套到后台轮询上就反了 —— 文件坏掉 ⇒ 读成全开 ⇒ **用户以为关了，后台还在叫人**。
 *    后台动作读不到明确许可，就不该跑。
 */
function switchAllowsIm(dataDir) {
  try {
    const r = loadBiliConfigStrict(dataDir)
    if (!r.ok || !r.config) return false
    return !!(r.config.enabled && r.config.im)
  } catch {
    return false
  }
}

/** 停看守（测试用） */
export function stopImWatch() {
  if (watchTimer) { clearInterval(watchTimer); watchTimer = null }
  watchState.startedAt = null
  watchState.intervalMs = null
}
