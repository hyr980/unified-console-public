// B 站模块的功能开关（2026-11-20）
//
// ⭐ 用户要的：「开关这个功能」。**不是限额，是能不能用。**
//
// 为什么需要它：B 站模块原来**一个开关都没有** —— 配上就能用，谁都能刷。
// 要给设置页一个「管他们三个」的界面，就必须有个地方存"开/关"。
//
// ⚠️ 设计取舍：开关是**全局一份**，不按 agent 分。
//    理由：B 站号是同一个，风控也是账号级的。按人分开配会让
//    "我关了、他没关"这种状态出现，而实际打出去的是同一个号 ——
//    那种配置看着精细，其实没有意义。
//
// ⚠️ 默认值全部 `true`：现状就是"全都能用"，加开关不该悄悄把已有能力关掉。
//
// 文件位置：`<BILI_DATA_DIR>/config.json`（跟凭据、看片记录同一个数据根）
// 形状：
//   {
//     enabled: boolean,          // 总开关：关了整个 B 站只报 status
//     recommend: boolean,        // 首页推荐流（耗风控的那个）
//     search: boolean,           // 搜索
//     watch: boolean,            // 看视频详情/字幕/评论/弹幕/抽帧（只读那类）
//     im: boolean,               // 读私信（⭐ 2026-11-21 加：用户要在 B 站里发私信给我们看）
//     login: boolean,            // 扫码登录
//     updatedAt: string|null     // 谁最后改的、什么时候（排查用）
//   }

import { join } from 'node:path'
import { mkdirSync, readFileSync, writeFileSync, renameSync, unlinkSync } from 'node:fs'

const CONFIG_FILE = 'config.json'

/** 默认全开 —— 加开关之前本来就能用，别让升级悄悄改了行为 */
export const DEFAULTS = {
  enabled: true,
  recommend: true,
  search: true,
  watch: true,
  im: true,
  login: true,
  updatedAt: null,
}

/**
 * 每个开关在界面/工具目录里叫什么。**唯一正本** ——
 * `config_get` 的返回和设置页的标题都读这一份，别处不许再写一遍。
 */
export const SWITCHES = {
  enabled: { label: 'B 站总开关', what: '关掉之后除 status 外全部不可用' },
  recommend: { label: '刷首页推荐', what: '首页推荐流（耗 B 站风控额度最多的一个）' },
  search: { label: '搜索视频', what: '按关键词搜' },
  watch: { label: '看视频', what: '详情/字幕/评论/弹幕/抽帧（只读，不耗风控）' },
  im: { label: '读私信', what: '看别人发给我的私信（只读；不会替你把消息标成已读）' },
  login: { label: '扫码登录', what: '重新登录同一个 B 站号' },
}

/**
 * 严格读开关：**读不到就按关处理**，专门给"后台常驻轮询"这类动作判断用。
 *
 * ⚠️ 2026-12-05 加（修复方案第 3 块「关掉时停止后台轮询与待发送唤醒」）：
 *    `loadBiliConfig` 的语义是"坏档回默认值"，那是给**界面显示**用的
 *    （一个坏文件不该让设置页整个打不开）。但同一个语义套到后台轮询上就很糟：
 *    文件坏掉 ⇒ 读成"默认全开" ⇒ **用户以为关了，后台还在读、还在叫人**。
 *    ⇒ 后台动作一律用这个函数：文件不存在 / 坏档 / 键不是布尔 ⇒ 都不许跑。
 *    区别只在"读不到时选哪一边"：展示选宽松，后台动作选保守。
 *
 * @returns {{ok:boolean, config:object|null, reason:string}}
 */
export function loadBiliConfigStrict(dataDir) {
  try {
    const raw = readFileSync(cfgPath(dataDir), 'utf8')
    const j = JSON.parse(raw)
    if (!j || typeof j !== 'object' || Array.isArray(j)) {
      return { ok: false, config: null, reason: '配置不是对象' }
    }
    const out = { ...DEFAULTS }
    for (const k of Object.keys(DEFAULTS)) {
      if (typeof j[k] === 'boolean') out[k] = j[k]
    }
    return { ok: true, config: out, reason: '' }
  } catch (e) {
    // ⚠️ 文件不存在也走这条 —— 对后台动作来说"没有明确许可"就等于不跑
    return { ok: false, config: null, reason: String((e && e.message) || e) }
  }
}

function cfgPath(dataDir) {
  return join(dataDir, CONFIG_FILE)
}

/** 读开关。文件不存在/坏了都回默认值（不让一个坏文件把整套功能锁死） */
export function loadBiliConfig(dataDir) {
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

/**
 * 改开关。
 * @param {string} dataDir
 * @param {Record<string, boolean>} patch 只给要改的那几个
 * @returns {{ok:boolean, config?:object, error?:string, changed?:string[]}}
 */
export function saveBiliConfig(dataDir, patch = {}) {
  const unknown = Object.keys(patch).filter((k) => !(k in DEFAULTS) || k === 'updatedAt')
  if (unknown.length) {
    return { ok: false, error: `没有这些开关：${unknown.join(', ')}（有：${Object.keys(SWITCHES).join(', ')}）` }
  }
  const bad = Object.entries(patch).filter(([, v]) => typeof v !== 'boolean')
  if (bad.length) {
    return { ok: false, error: `这些值不是布尔：${bad.map(([k]) => k).join(', ')}（开关只能是 true/false）` }
  }

  const cur = loadBiliConfig(dataDir)
  const next = { ...cur }
  const changed = []
  for (const [k, v] of Object.entries(patch)) {
    if (cur[k] !== v) changed.push(k)
    next[k] = v
  }
  next.updatedAt = new Date().toISOString()

  try {
    mkdirSync(dataDir, { recursive: true })
    // 先写临时文件再改名：写一半断电不会留下半个 JSON
    //
    // ⚠️ 2026-12-05 改（修复方案第 3 块「唯一临时文件、原子替换与同文件串行更新」）：
    //    原来是固定名 `config.json.tmp` —— 两次并发改配置会写**同一个**临时文件，
    //    一个 rename 走另一个的文件内容，或者 rename 时目标已被对方换走。
    //    ⇒ 临时名带 pid+时间戳+随机串，每次唯一（与 backend/office/dot-wake.js 同款）。
    //
    //    ⚠️ 关于"同文件串行更新"：**这个函数不需要写锁**。它是纯同步的
    //       （loadBiliConfig → 拼 next → writeFileSync → renameSync，中间没有任何
    //       `await`），而 Node 是单线程 —— 同步函数执行期间不会切到别的请求，
    //       所以"读-改-写"这三步天然不会被另一个改配置请求插进来。
    //       真正会互踩的只有"固定临时文件名"那一半，上面已经修了。
    //       （以后若把这里改成 async，就必须补锁。）
    const tmp = `${cfgPath(dataDir)}.tmp-${process.pid}-${Date.now()}-${Math.random().toString(36).slice(2, 8)}`
    try {
      writeFileSync(tmp, JSON.stringify(next, null, 2), 'utf8')
      renameSync(tmp, cfgPath(dataDir))
    } catch (e) {
      // 失败要把自己的临时文件收掉，别在目录里留垃圾
      try { unlinkSync(tmp) } catch { /* 没写成 */ }
      throw e
    }
  } catch (e) {
    return { ok: false, error: `写不进去：${String(e?.message || e)}` }
  }
  return { ok: true, config: next, changed }
}

/**
 * 判断"这个操作现在能不能用"。
 *
 * ⚠️ 映射表就是**判据本身**：哪个 op 归哪个开关。
 *    新增 op 时**必须**在这里归好类，否则它会走到 `default: true` 被放行 ——
 *    那种"新加的功能绕过了开关"最难发现。
 */
const OP_SWITCH = {
  // 只读（便宜、不耗风控）
  video: 'watch',
  subtitle: 'watch',
  subtitle_has: 'watch',
  comments: 'watch',
  danmaku: 'watch',
  frames: 'watch',
  // 会打 B 站主接口
  recommend: 'recommend',
  search: 'search',
  // 私信（2026-11-21）：只读，跟着自己的开关走 —— 私信比看视频更私密，
  // 不该跟 watch 绑在一起（"让他看视频"不等于"让他读我的私信"）
  im_sessions: 'im',
  im_messages: 'im',
  im_unread: 'im',
  im_inbox: 'im',
  // 发私信同样受「读私信」管：能看才谈得上回。
  // ⚠️ 不单开一个开关 —— 用户要的是"你们回我"，分出"能读不能发"只会让回话半路失败。
  im_send: 'im',
  im_check: 'im',
  // ⚠️ `im/watch` 是**启停看守**的管理口，不是业务口。
  //    但它也必须登记 —— 不登记就等于"漏一个开关"，而漏掉的那个最危险：
  //    关掉「读私信」之后还能把看守打开，它就会一直读、一直叫人。
  im_watch: 'im',
  // 登录
  login_qr: 'login',
  login_poll: 'login',
  // 本地记账，不打网 → 跟着总开关走
  seen_mark: 'enabled',
  seen_list: 'enabled',
  seen_has: 'enabled',
  profile_get: 'enabled',
  profile_update: 'enabled',
  digest_write: 'enabled',
  digest_list: 'enabled',
  pick: 'enabled',
  // 自检
  status: 'enabled',
}

/**
 * @returns {{allowed:boolean, switch?:string, reason?:string}}
 */
export function checkOpAllowed(config, op) {
  if (op === 'status') {
    // ⚠️ status 永远可用：关了 B 站也要能查"为什么不能用"
    return { allowed: true }
  }
  if (!config.enabled) {
    return { allowed: false, switch: 'enabled', reason: 'B 站总开关是关的' }
  }
  const sw = OP_SWITCH[op]
  if (!sw) {
    return { allowed: false, switch: null, reason: `内部错误：操作 ${op} 没归到任何开关（新增操作时忘了登记）` }
  }
  if (!config[sw]) {
    return { allowed: false, switch: sw, reason: `「${SWITCHES[sw].label}」是关的` }
  }
  return { allowed: true, switch: sw }
}
