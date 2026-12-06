// 身份只有一个正本：控制面注册表（2026-11-18，交接第八节第 5 项）。
//
// ⚠️ 这一套压的是「**办公室不许自己造出一个身份**」。
//    4.0 之前"我是谁"有三处各写一份（控制面 agents.json／办公室 members.json／
//    记忆库 <id>.db）。2026-11-17 改成 id 由宿主进程名推导之后，三处能算出同一个 id；
//    但**办公室那边的写入口没收口** —— `register` 照样把 name/nick/model 写进本地卡，
//    于是拿一个控制面压根没登记的 id 调一次报到，办公室就凭空生出一张"有名字的脸"。
//
// 判据落在**磁盘上的 members.json**，不落在"接口回了什么"：
//   · 报到之后本地卡里**不许有** name/nick/model 这三格（有就是又存了身份）；
//   · 控制面没登记的成员，`get_members` 里名字必须为空（不许拿历史本地值顶）；
//   · 控制面登记过的成员，名字照常出（别把正常路径也堵死）；
//   · 控制面读不到时**允许**退回本地（这是唯一例外，见 members.js 的三态说明）。
//
// 跑法：node tools/smoke-identity-src.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync, readdirSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const OFFICE = 'http://127.0.0.1:27887'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const DATA_ROOT = st.dataRoot
const TOKEN = readFileSync(join(DATA_ROOT, 'control', 'internal.token'), 'utf8').trim()
const H = { 'content-type': 'application/json', 'x-console-internal': TOKEN }

const post = async (url, body) => {
  const r = await fetch(url, { method: 'POST', headers: H, body: JSON.stringify(body), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}
const officeCall = (memberId, tool, args) => post(`${OFFICE}/api/call`, { memberId, tool, args })

/** 直接读磁盘上的 members.json（不信接口回显） */
function readCards() {
  try { return JSON.parse(readFileSync(join(DATA_ROOT, 'office', 'members.json'), 'utf8')) } catch { return {} }
}
/** 直接读控制面注册表 */
function readAgents() {
  try {
    const s = JSON.parse(readFileSync(join(DATA_ROOT, 'control', 'agents.json'), 'utf8'))
    return (s && s.agents) || {}
  } catch { return {} }
}

const tag = Date.now().toString(36)
const GHOST = `ghost-${tag}`   // 只在办公室报到、控制面永不登记

try {
  // ── 0. 前置：这个 id 确实不在控制面里 ──
  rec('前置：控制面里没有这个 id', !readAgents()[GHOST], `id=${GHOST}`)

  // ── 1. 只经办公室报到（控制面完全不知情）⇒ 本地卡不许落身份 ──
  {
    const r = await officeCall(GHOST, 'register', {
      memberId: GHOST, sessionId: `sess-${tag}`,
      name: 'FAKE.exe', nick: '假名', model: 'm9',
    })
    rec('报到被受理（建卡是允许的）', r.body?.ok !== false, JSON.stringify(r.body?.data?.card || r.body).slice(0, 120))

    const card = readCards()[GHOST]
    rec('本地卡建出来了（有地方挂运行时状态）', !!card, card ? `joined=${card.joined}` : '没这张卡')

    // ⭐ 这一条是正题：三格身份一个都不许落盘
    const leaked = ['name', 'nick', 'model'].filter((k) => card && card[k] !== undefined && card[k] !== '')
    rec('本地卡里没有存下身份（name/nick/model 三格都空）', leaked.length === 0,
      leaked.length ? `漏了 ${leaked.join('、')}：${leaked.map((k) => `${k}=${JSON.stringify(card[k])}`).join(' ')}` : '三格都干净')

    // 回执里也不该把它当成身份来源
    const echoed = r.body?.data?.card || {}
    rec('报到回执里也没有那三格', !echoed.name && !echoed.nick && !echoed.model,
      `name=${JSON.stringify(echoed.name)} nick=${JSON.stringify(echoed.nick)} model=${JSON.stringify(echoed.model)}`)
  }

  // ── 2. 读的时候也不许把身份补出来 ──
  //
  // ⚠️ 只验"没落盘"不够：`identityOf()` 如果还拿本地卡兜底，
  //    那"卡上干净、读出来却有名字"照样是身份没收回办公室。
  //    ⇒ 判据落在 `get_members` 的输出上。
  {
    const g = await officeCall('boss', 'get_members', {})
    const me = ((g.body?.data?.members) || []).find((m) => m.id === GHOST)
    rec('控制面没登记的人，读出来名字为空', !!me && !me.name && !me.nick && !me.model,
      me ? `name=${JSON.stringify(me.name)} nick=${JSON.stringify(me.nick)} model=${JSON.stringify(me.model)}` : '名单里没有他')
    // ⚠️ 但卡本身要在（"有这个人"和"知道它叫什么"是两件事）
    rec('但它仍然在成员清单里（有卡 ≠ 有身份）', !!me)
  }

  // ── 3. 控制面登记过的人，名字照常出（别把正常路径也堵死）──
  {
    // 造一个"控制面 + 办公室都有"的正常成员：先经控制面登记，再报到
    const NORMAL = `src-${tag}`
    await post(`${CONTROL}/agents`, { id: NORMAL, nick: '正主', model: 'model-y' })
    await officeCall(NORMAL, 'register', { memberId: NORMAL, sessionId: `sess-${tag}` })

    // ⚠️ 必须等控制面那份注册表**缓存过期**再读（`identityOf` 那边缓存 2 秒）。
    //    不等的话读到的是"这人还不存在"那一刻的快照 —— 那是**测试时序**，
    //    不是实现错（我第一版就栽在这：红了两条，手工等 3 秒再读就全对）。
    //    ⚠️ 但等待也要有上限：不能靠"多睡一会总能过"来掩盖真问题，
    //       所以下面还要有一条"等够之后仍然读得到"的断言。
    await new Promise((r) => setTimeout(r, 2400))

    const g = await officeCall('boss', 'get_members', {})
    const me = ((g.body?.data?.members) || []).find((m) => m.id === NORMAL)
    rec('控制面登记过的人，昵称照常显示', me?.nick === '正主', me ? `nick=${JSON.stringify(me.nick)}` : '没卡')
    rec('模型也从控制面来', me?.model === 'model-y', me ? `model=${JSON.stringify(me.model)}` : '')

    // ⭐ 反证：改本地卡上的旧名字**不该**影响读出来的结果
    const cards = readCards()
    rec('（确认）本地卡上本来没有这人的身份', !!cards[NORMAL] && cards[NORMAL].nick === undefined,
      cards[NORMAL] ? `本地卡键：${Object.keys(cards[NORMAL]).join(',')}` : '')
  }

  // ── 4. 控制面里 hostName 是空 ⇒ 界面就该看到空，不许回退本地旧值 ──
  //
  // ⚠️ 这一条是实撞出来的：`fish` 在控制面里 `hostName: ""`，
  //    而它本地卡上历史上存过 `name: "fish"` —— 老代码写的是
  //    `a.hostName || card.name`，于是空串一路漏回本地，身份又回到办公室里。
  {
    const g = await officeCall('boss', 'get_members', {})
    const me = ((g.body?.data?.members) || []).find((m) => m.id === 'fish')
    if (me) {
      const agents = readAgents()
      if (agents.fish && agents.fish.hostName === '') {
        rec('控制面 hostName 为空 ⇒ 读出来也是空（没漏回本地旧值）', !me.name,
          `name=${JSON.stringify(me.name)}（控制面 hostName=""）`)
      } else {
        rec('（控制面里 fish 的 hostName 不是空，这条按控制面值比）', me.name === (agents.fish?.hostName || null),
          `name=${JSON.stringify(me.name)} 控制面=${JSON.stringify(agents.fish?.hostName)}`)
      }
    } else {
      rec('（fish 不在清单里，跳过这条对照）', true, '')
    }
  }

  // ── 5. 界面要能分清"没登记"和"没填昵称" ──
  //
  // ⚠️ 这两种情况在数据上长得一样（nick 都是 null），但**该给用户看的话完全不同**：
  //    前者是"这台机器上这个人根本没接入过"，后者是"接入了、只是没起昵称"。
  //    后端必须把来源明说，否则界面只能猜 —— 猜错就会把"没接入的人"显示成"没起名字"。
  {
    const g = await officeCall('boss', 'get_members', {})
    const members = (g.body?.data?.members) || []
    const ghost = members.find((m) => m.id === GHOST)
    rec('没登记的人带 identityFrom=not-registered', ghost?.identityFrom === 'not-registered',
      `identityFrom=${JSON.stringify(ghost?.identityFrom)}`)
    rec('每个成员都带这格（界面不用为 boss 单开分支）',
      members.length > 0 && members.every((m) => typeof m.identityFrom === 'string'),
      members.filter((m) => typeof m.identityFrom !== 'string').map((m) => m.id).join(',') || '全都有')
  }

  // ── 6. 头像仍然留在办公室（它不是身份字段）──
  // ⚠️ 这条防的是"矫枉过正"：把 icon 也一起外移会破坏接入手续
  //    （`compareCard` 要拿 id/joined/name/icon 四格比对，见 bridge.js）。
  //    头像的来路是**客户端传图存下来的**，控制面 `upsertAgent` 根本没有这一格。
  //    ⚠️ 所以这一条必须**真的传一张图进去**再看它落没落盘 ——
  //       只查"库里本来有没有 icon"等于什么都没验（我第一版就是这么写的，永远看不出对错）。
  {
    const ICON_AGENT = `icon-${tag}`
    await post(`${CONTROL}/agents`, { id: ICON_AGENT, nick: '带图的', model: 'x' })
    // 1x1 透明 PNG 的 base64 —— 够小、合法、不用引外部文件
    const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg=='
    await officeCall(ICON_AGENT, 'register', { memberId: ICON_AGENT, sessionId: `sess-${tag}`, icon: png })

    const card = readCards()[ICON_AGENT]
    rec('头像仍然存在办公室（接入手续要用它，它不是身份）',
      !!card && card.icon === png,
      card ? `icon 长度=${String(card.icon || '').length}（期望 ${png.length}）` : '没这张卡')

    // ⚠️ 同时确认它**没有**把身份也一起带进来
    const leaked = ['name', 'nick', 'model'].filter((k) => card && card[k] !== undefined && card[k] !== '')
    rec('传图那次也没有顺带存下身份', leaked.length === 0, leaked.join('、') || '干净')

    const anyWithHost = Object.keys(readCards()).some((id) => readCards()[id] && readCards()[id].host)
    rec('门牌号仍存在办公室（控制面判不了"现在推得到哪"）', anyWithHost)
  }
} catch (e) {
  rec('执行中断', false, String(e?.message || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
