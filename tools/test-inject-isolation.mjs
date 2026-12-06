// 生产永久层**串注**修复的验收（2026-11-18）。
//
// ⚠️ 这一套压的是「别人的注入里有没有我的人设」——事故形态是**多给了**，
//    而"多给"在回执上完全正常：返回 200、返回一段合法文本、长度还很好看。
//    所以判据必须是**内容归属**，不能是"接口成功"或"有内容"。
//
// 压的四条（每条都能区分正反答案）：
//   ① 主库常驻项：空 `agent_key` 但**有 author** 的条目（#1938 人设 / #3550 固定约束）
//      只该给作者本人；另一个身份读到的人设段里不许出现它。
//   ② user 桶：归属未确认的存量（迁移标成 fish/专属）不许出现在别人注入里。
//      判据是**同时**看两件事：fish 还有（说明库里有），别人没有（说明筛生效了）。
//   ③ 显式共享（`shared:1`）的 user 条目**必须**给到所有人 —— 否则就是把隔离做成了封死。
//   ④ 版本指纹按身份：改 fish 的私有永久层，fish 的版本变、别人的**不许变**
//      （变了就是"别人的会话被无谓重注、前缀缓存白废"）。
//
// ⚠️ 跑在**隔离实例**（临时数据根 + 随机端口），绝不碰生产 `data/`。
//    起服务的方式照 `test/pool.date.test.mjs` 的老办法：先设 MEM3_* 再同进程 import，
//    不用 spawn（沙箱里 spawn 会 EPERM）。
//
// 跑法：node tools/test-inject-isolation.mjs

import { mkdtempSync, mkdirSync, copyFileSync, readdirSync, rmSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { createServer } from 'node:net'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const SRC_ROOT = join(REPO, 'data', 'memory')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ── 隔离数据根：从生产**复制**一份桶库进来（只读源，不写源）──
const root = mkdtempSync(join(tmpdir(), 'inject-isolation-'))
const mem = join(root, 'memory')
mkdirSync(mem, { recursive: true })
// ⚠️ 三个库都要复制：注入要读主库常驻项（mem.db）、user 桶、以及 agents/*.db。
//    主库只复制、后续只读它 —— 这套验收不写主库任何东西。
for (const f of ['mem.db', 'user.db']) {
  const src = join(SRC_ROOT, f)
  if (existsSync(src)) copyFileSync(src, join(mem, f))
}
const srcAgents = join(SRC_ROOT, 'agents')
if (existsSync(srcAgents)) {
  // ⚠️ 不用 `cpSync(dir, ..., {recursive:true})` —— 2026-11-18 实测在 Windows 上
  //    直接让 node 以 `0xC0000409`（FastFail）**整个进程崩掉**，没有任何 JS 栈可看。
  //    改成自己 readdir 再逐个 copyFileSync：慢一点，但崩不了、错也能看见。
  mkdirSync(join(mem, 'agents'), { recursive: true })
  for (const f of readdirSync(srcAgents)) {
    if (!/\.db$/.test(f)) continue      // 只带主库文件；-wal/-shm 是运行时状态，带过去反而可能不一致
    copyFileSync(join(srcAgents, f), join(mem, 'agents', f))
  }
}

const PORT = await new Promise((r) => {
  const s = createServer()
  s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)) })
})

// ⚠️ 后端 `index.mjs` **没有导出 start/stop** —— 它在 import 时就自己 listen 了。
//    所以要做的只是：先把环境变量摆好（数据根／端口／别写 pidfile），再 import。
//    ⚠️ `MEM3_DB` 必须显式给：只设 MEM3_DATA_DIR 的话主库仍会去包根 data/mem.db，
//      那就变成"读生产主库"，跟这套要验的东西不符（paths.mjs 里 `dbPath()` 不认 DATA_DIR）。
process.env.MEM3_DATA_DIR = mem
process.env.MEM3_DB = join(mem, 'mem.db')
process.env.MEM3_PORT = String(PORT)
process.env.MEM3_NO_PIDFILE = '1'
process.env.MEM3_CLOUDSYNC_H = '0'

// ⚠️ ESM 里动态 import 绝对路径必须转成 file:// URL（`ERR_UNSUPPORTED_ESM_URL_SCHEME: protocol 'd:'`）。
await import(pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'index.mjs')).href)
// 等它真起来（起不来就别硬等）
const ready = await (async () => {
  for (let i = 0; i < 60; i += 1) {
    try {
      const r = await fetch(`http://127.0.0.1:${PORT}/health`, { signal: AbortSignal.timeout(1000) })
      if (r.ok) return true
    } catch { /* 还没起 */ }
    await new Promise((r) => setTimeout(r, 200))
  }
  return false
})()
if (!ready) {
  console.log('❌ 隔离实例起不来，这套没法跑')
  process.exit(1)
}

const BASE = `http://127.0.0.1:${PORT}`
const asAgent = (id) => ({ 'content-type': 'application/json', 'x-mem3-agent': id })
async function get(path, headers) {
  const r = await fetch(BASE + path, { headers, signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}
async function post(path, headers, body) {
  const r = await fetch(BASE + path, {
    method: 'POST', headers, body: JSON.stringify(body ?? {}), signal: AbortSignal.timeout(20000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

/** 一段注入文本里「永久层（每轮必给）」那一段（不含竞争档） */
function permanentPart(text) {
  const s = String(text || '')
  const i = s.indexOf('## 永久层')
  if (i < 0) return ''
  const j = s.indexOf('## 竞争档', i)
  return j < 0 ? s.slice(i) : s.slice(i, j)
}

const OTHER = `other-${Date.now().toString(36).slice(-6)}`
// ⚠️ 判据用**条目 id**（`#1938` / `#3550`），不用正文片段：
//    `lineOf` 渲染的是 `summary`，而 #1938 的 summary 是「我是谁：蓝色 维护 Agent…」，
//    正文开头那句「我是蓝色 维护 Agent」根本不出现在注入文本里 —— 拿它当判据会假红。
//    id 是唯一的，而且注入行里带 `#1938 ` 这个前缀，拿它区分正反答案最干净。
const ROW_PERSONA = '#1938'      // 人设卡（pinned=1，agent_key 空，author=fish）
const ROW_RULE = '#3550'         // 固定约束（inject_kind=always，同上）
const MARK_USER_PRIVATE = '学号'  // user 桶里归属未确认的存量之一
const MARK_SHARED = `显式共享标记-${Date.now().toString(36)}`

try {
  // ── 0. 前置：另一个身份要有库（开户走它自己那条路）──
  {
    const a = await post('/account/open', asAgent(OTHER), {})
    rec('前置：另一个身份开好了户', a.body?.ok === true, `agentId=${a.body?.agentId}`)
  }

  // ── ① 主库常驻项：别人的永久层里不许出现我的人设 ──
  {
    const mine = await get('/inject?since=', asAgent('fish'))
    const other = await get('/inject?since=', asAgent(OTHER))
    const mineP = permanentPart(mine.body?.text)
    const otherP = permanentPart(other.body?.text)

    rec('⭐ fish 自己的注入里有人设卡（前提：库里确实有）',
      mineP.includes(ROW_PERSONA), `永久层 ${mine.body?.permanentChars} 字符`)
    rec('⭐ fish 自己的注入里有那条固定约束', mineP.includes(ROW_RULE), '')
    rec('⭐⭐ 别人的永久层里**没有**我的人设卡（串注已断）',
      !otherP.includes(ROW_PERSONA), otherP.includes(ROW_PERSONA) ? '仍然串进来了！' : '干净')
    rec('⭐⭐ 别人的永久层里**没有**我那条固定约束',
      !otherP.includes(ROW_RULE), otherP.includes(ROW_RULE) ? '仍然串进来了！' : '干净')
  }

  // ── ② user 桶：归属未确认的存量只归 fish ──
  {
    const mine = await get('/inject?since=', asAgent('fish'))
    const other = await get('/inject?since=', asAgent(OTHER))
    const mineP = permanentPart(mine.body?.text)
    const otherP = permanentPart(other.body?.text)
    rec('fish 还读得到「关于用户」的存量（说明库里确实有这些条目）',
      mineP.includes(MARK_USER_PRIVATE), '')
    rec('⭐⭐ 别人的注入里读不到归属未确认的 user 存量',
      !otherP.includes(MARK_USER_PRIVATE), otherP.includes(MARK_USER_PRIVATE) ? '泄漏了！' : '干净')
  }

  // ── ③ 显式共享的必须给到所有人（别把隔离做成封死）──
  {
    const w = await post('/bucket/user/save', asAgent('fish'), {
      topic: '偏好', content: `${MARK_SHARED}：所有 agent 都该知道的一条`, shared: true,
    })
    rec('（前置）fish 写了一条显式共享的', w.body?.ok === true && w.body?.shared === true,
      `id=${w.body?.id} shared=${w.body?.shared}`)

    const other = await get('/inject?since=', asAgent(OTHER))
    const otherP = permanentPart(other.body?.text)
    rec('⭐⭐ 显式共享那条**给到了别人**（不是把隔离做成封死）',
      otherP.includes(MARK_SHARED), otherP.includes(MARK_SHARED) ? '到了' : '没到（隔离过头）')
  }

  // ── ④ 版本指纹按身份：我改自己的，别人不该动 ──
  {
    const vFish1 = (await get('/inject?since=', asAgent('fish'))).body?.version
    const vOther1 = (await get('/inject?since=', asAgent(OTHER))).body?.version
    rec('两个身份当前版本号不同（指纹本来就按身份算）', vFish1 !== vOther1, `fish=${vFish1} other=${vOther1}`)

    // 改 fish 的私有永久层
    const before = await get('/bucket/agent/list', asAgent('fish'))
    const target = (before.body?.items || []).find((m) => m.status === 'active')
    if (!target) {
      rec('（前置）fish 私有永久层里有可改的条目', false, '一条都没有，④ 无法验')
    } else {
      const e = await post('/bucket/agent/edit', asAgent('fish'), {
        id: target.id, content: `${target.content}（版本指纹验收-${Date.now().toString(36)}）`,
      })
      rec('（前置）改成功', e.body?.ok === true, `id=${target.id} v${e.body?.version}`)

      const vFish2 = (await get('/inject?since=', asAgent('fish'))).body?.version
      const vOther2 = (await get('/inject?since=', asAgent(OTHER))).body?.version
      rec('⭐⭐ 改 fish 私有层 ⇒ fish 的版本变了（该重注的会重注）', vFish1 !== vFish2, `${vFish1} → ${vFish2}`)
      rec('⭐⭐ 改 fish 私有层 ⇒ 别人的版本**没变**（别人不被无谓重注）',
        vOther1 === vOther2, `${vOther1} → ${vOther2}`)
    }
  }

  // ── ⑤ 带 since 再来一次：说清楚"不用重注"（协议真跑起来了）──
  {
    const first = await get('/inject?since=', asAgent('fish'))
    const v = first.body?.version
    const again = await get(`/inject?since=${v}`, asAgent('fish'))
    rec('⭐⭐ 带着同一版 since 再来 ⇒ 回 needInject:false、不发文本（协议不再是死代码）',
      again.body?.needInject === false && Number(again.body?.chars) === 0,
      `needInject=${again.body?.needInject} chars=${again.body?.chars}`)
  }
  // ── ⑤ 竞争档是**共用**的：永久档的隔离不许蔓延到竞争档 ──
  //
  // ⚠️ 2026-11-18 GPT 评审指出的真回归：我第一版把 `visibleToAgent` 放在分档**之前**，
  //    于是 `agent_key` 为空、署名是我的那些**普通竞争条目**也被按作者筛掉了。
  //    架构第 10 条是「动态层及以下共用，条目分别署名」—— 署名只用于事后分账，
  //    不是可见性判据。
  //
  // ⚠️⚠️ 这条**必须走纯函数**，不能靠 HTTP 端到端：
  //    实测过，`/pool` 写进去的条目 `inject_kind='none'` ⇒ 压根不进 `selectInjections`，
  //    而且生产库现在**真正符合"竞争档"判据的条目数是 0**（都是 none）。
  //    拿接口去验，正反两种代码都会绿 —— 那种"绿"是假的。
  //    ⇒ 直接喂构造出来的条目给 `selectInjections`，判据才立得住。
  {
    const { selectInjections } = await import(pathToFileURL(join(REPO, 'backend', 'memory', 'service', 'lib', 'protocol', 'inject.mjs')).href)
    // 造三条：① 我署名的普通竞争条目（该对所有人可见）② 显式点名只给我的（别人该看不到）
    //        ③ 我署名的常驻条目（别人**不该**看到 —— 那是已经修好的隔离）
    const mk = (o) => ({
      id: o.id, title: `t${o.id}`, summary: `t${o.id}`, category: '测试',
      pinned: 0, injectKind: 'dynamic', importance: 3, agentKey: '', authorKey: 'fish',
      stability: 0, lastReview: 0, readCount: 0, ...o,
    })
    const entries = [
      mk({ id: 9001, summary: '竞争档-我署名-该共享' }),
      mk({ id: 9002, summary: '竞争档-点名只给fish', agentKey: 'fish' }),
      mk({ id: 9003, summary: '常驻-我署名-只给我', pinned: 1 }),
    ]
    const asOther = selectInjections(entries, { agentId: 'codex' }, { budgetChars: 8000 })
    const asMe = selectInjections(entries, { agentId: 'fish' }, { budgetChars: 8000 })

    rec('⭐⭐ 别人看得到我署名的**普通竞争条目**（竞争档共用，没被按作者屏蔽）',
      String(asOther.text || '').includes('9001'),
      `别人竞争档 ${asOther.competingChars} 字符`)
    rec('⭐ 别人看不到**点名只给我**的竞争条目（显式点名优先于"共用"）',
      !String(asOther.text || '').includes('9002'), '')
    rec('⭐⭐ 别人看不到我署名的**常驻**条目（永久档的隔离没被放宽）',
      !String(asOther.text || '').includes('9003'), '')
    rec('⭐ 我自己三条都看得到（自己那条不许被自己的新判据误伤）',
      ['9001', '9002', '9003'].every((k) => String(asMe.text || '').includes(k)),
      `我的永久档 ${asMe.permanentChars} 字符 / 竞争档 ${asMe.competingChars} 字符`)
  }
} finally {
  // 后端是 import 时自己 listen 的，没有导出的 stop ⇒ 直接退出进程（临时数据根整份删掉）
  try { rmSync(root, { recursive: true, force: true }) } catch {}
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
// ⚠️ 必须硬退：后端是自己 listen 的，进程里有活着的 server 句柄（还有 zstd/模型句柄），
//    自然退出会挂住；这里已经跑完断言了。
process.exit(pass === out.length ? 0 : 1)
