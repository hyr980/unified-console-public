// 账户合并：身份由宿主推导、办公室不再存身份、领卡时一起建永久层。
//
// ⚠️ 为什么要有这一套（2026-11-17 用户定）：
//   「旧的成员卡就不要了，接进去统一给新的，然后领取成员卡，然后再领取自己的个人永久层」
//   「id 用各自宿体的名字，比如你就是 the coding assistant，gpt 就是 codex」
//
//   4.0 之前"我是谁"在**三处**各写一份：控制面 agents.json、办公室 members.json、
//   记忆库 <id>.db 的文件名；三处都靠调用方自己报一个字符串 ⇒ 同一个 agent 可能
//   三处三个名字，或者两个人报同一个名字。上一轮"新成员被拒收"就是这种分裂的直接后果。
//
//   这一套压三件事：
//     ① 同一个宿主名 ⇒ 永远同一个 id（规则只有一处正本）
//     ② 声明了别的 id ⇒ 被拒（不能自称是别人）
//     ③ 领卡 ⇒ 永久层一起建好；重复领不清空
//
// 跑法：node tools/smoke-identity.mjs（不需要开发实例的同学，它是纯计算 + 两个 HTTP 口）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { readFileSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ── 1. 归一化规则（纯计算，不依赖服务）──
{
  const { normalizeAgentId, isValidAgentId, assertIdMatchesHost, currentHostName } =
    await import(pathToFileURL(join(REPO, 'shared', 'identity.mjs')).href)

  const cases = [
    ['the coding assistant.exe', 'the-coding-assistant'],
    ['<DSH_INSTALL>\\the coding assistant.exe', 'the-coding-assistant'],
    ['codex', 'codex'],
    ['antigravity', 'antigravity'],
    ['Codex CLI', 'codex-cli'],
    ['  CODEX.EXE  ', 'codex'],
  ]
  const bad = cases.filter(([i, want]) => normalizeAgentId(i) !== want)
  rec('宿主名一律归一化成同一个 id', bad.length === 0,
    bad.map(([i, w]) => `${JSON.stringify(i)} 期望 ${w} 实得 ${normalizeAgentId(i)}`).join('；') || `${cases.length} 种写法都对`)

  rec('空名字不给假身份', normalizeAgentId('') === '' && normalizeAgentId(null) === '')
  rec('id 形状校验', isValidAgentId('the-coding-assistant') && !isValidAgentId('-bad') && !isValidAgentId('a b'))
  // ⚠️ 路径分隔符必须被吃掉：id 会变成文件名，跳出目录是真事故
  rec('反斜杠／点点不进 id',
    !/[/\\]/.test(normalizeAgentId('..\\..\\etc\\passwd')) && !/\.\./.test(normalizeAgentId('../../x.exe')),
    normalizeAgentId('../../x.exe'))

  // 这条最关键：自称别人必须被拒
  const a1 = assertIdMatchesHost('codex', 'codex.exe')
  const a2 = assertIdMatchesHost('fish', 'codex.exe')
  rec('没声明 ⇒ 用推导值', a1.ok && a1.id === 'codex')
  rec('自称别人 ⇒ 被拒', !a2.ok && /对不上/.test(a2.reason), a2.ok ? '居然通过了' : a2.reason.slice(0, 80))
  rec('拿不到宿主名 ⇒ 拒', !assertIdMatchesHost('x', '').ok)

  console.log(`  （本机 currentHostName = ${JSON.stringify(currentHostName())}）`)
}

// ── 2. 控制面：声明别人的 id 要被拒、不能写进注册表 ──
{
  const post = async (p, body) => {
    const r = await fetch(CONTROL + p, {
      method: 'POST', headers: { 'content-type': 'application/json' },
      body: JSON.stringify(body), signal: AbortSignal.timeout(8000),
    })
    return { status: r.status, body: await r.json().catch(() => null) }
  }
  const tag = Date.now().toString(36)

  // 冒充：报 codex 的身份，却来自一个别的宿主名
  const fake = await post('/agents', { id: 'codex', hostName: 'antigravity.exe', nick: '冒充的' })
  rec('控制面拒绝冒名注册', fake.status === 403 && fake.body?.code === 'identity-mismatch',
    `HTTP ${fake.status} ${JSON.stringify(fake.body).slice(0, 120)}`)

  // 一致：宿主名与 id 对得上 ⇒ 通过，且以推导值为准
  const ok = await post('/agents', { id: `id-${tag}`, hostName: `ID-${tag}.exe`, nick: '测试' })
  rec('宿主名与 id 一致时通过', ok.status === 200 && ok.body?.ok !== false,
    `HTTP ${ok.status}`)
  rec('落进注册表的 id 是推导值（小写）', ok.body?.agent?.id === `id-${tag}`,
    `agent.id=${JSON.stringify(ok.body?.agent?.id)}`)

  // 带 hostName 注册后，办公室能读到这个身份字段（合并的关键：办公室没有自己那份）
  const st = await fetch(`${CONTROL}/agents`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
  const mine = (st.agents || []).find((a) => a.id === `id-${tag}`)
  rec('控制面记下了宿主进程名', !!(mine && mine.hostName), mine ? `hostName=${mine.hostName}` : '没找到这个 agent')
}

// ── 3. 领卡＝建永久层（显式、幂等、不清空）──
{
  const open = async (agent) => {
    const r = await fetch(`${MEMORY}/account/open`, {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'x-mem3-agent': agent },
      body: '{}', signal: AbortSignal.timeout(15000),
    })
    return { status: r.status, body: await r.json().catch(() => null) }
  }
  const tag = Date.now().toString(36)
  const who = `acct-${tag}`

  // 3.1 第一次：新建
  const first = await open(who)
  rec('第一次领卡建出永久层', first.status === 200 && first.body?.created === true,
    `HTTP ${first.status} ${JSON.stringify(first.body).slice(0, 140)}`)
  rec('永久层落在这个 agent 自己的文件里',
    !!(first.body?.db && first.body.db.includes(who)),
    first.body?.db || '（没回 db 路径）')

  // 3.2 第二次：不重建、不清空
  const second = await open(who)
  rec('重复领卡不清空', second.status === 200 && second.body?.created === false,
    JSON.stringify(second.body?.note || '').slice(0, 100))
  rec('两次回的是同一个库', second.body?.db === first.body?.db)

  // 3.3 身份从哪来：`x-mem3-agent` 头（插件代报），**不接受 body 里自填**
  const viaBody = await fetch(`${MEMORY}/account/open`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ agentId: 'stolen' }),
    signal: AbortSignal.timeout(15000),
  }).then(async (r) => ({ status: r.status, body: await r.json().catch(() => null) }))
  // ⚠️ 判据不是"没建成 stolen"，而是**整个请求被拒**：
  //    第一版这里能建成 `unclaimed`（resolveAgent 兜到默认值），验收只写了
  //    "不是 stolen" ⇒ 它通过了，可那个库从此没有 agent 认领。
  rec('body 里自填的身份不被采纳', !(viaBody.body && viaBody.body.agentId === 'stolen'),
    JSON.stringify(viaBody.body).slice(0, 140))
  rec('没有身份头 ⇒ 直接拒（不落 unclaimed 建库）',
    viaBody.status === 400 && viaBody.body?.code === 'no-identity',
    `HTTP ${viaBody.status} ${JSON.stringify(viaBody.body).slice(0, 120)}`)
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
