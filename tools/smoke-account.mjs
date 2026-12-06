// 开户一条链：一个 id 贯穿控制面／办公室／记忆库，且必须显式领、幂等、拒绝无效身份。
//
// ⚠️ 这一套是 2026-11-17 gpt 第四轮第 2／3／4 条逼出来的，三个毛病各有判据：
//    ① `open_account` 的说明写着"发卡（控制面＋办公室）"，实现只写了控制面 + 建永久层
//       ⇒ 领完卡 `office_members` 里查不到这个账户。**声明与实现不一致**，
//         而声明那个恰恰是调用方照做的依据。
//    ② 环境里给 `Review Mixed Host.exe` ⇒ 控制面记原名、记忆库记 `review-mixed-host`
//       ⇒ 同一个 agent 两个名字，正是要消灭的那种分裂。
//    ③ `x-mem3-agent: !!!` 非空但归一化是空串 ⇒ 原来兜到 `unclaimed`，真建出一个无主库。
//       "非空"只挡得住"什么都没带"，挡不住"带了个垃圾"。
//    ④ 带有效内部凭条、`?agent=` 指定目标，仍回 400 no-identity。
//       管理者是操作者、不是"某个 agent"，凭条才是那条路的凭据。
//
// 跑法：node tools/smoke-account.mjs（需要开发实例在跑：node tools/dev.mjs）

import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFile } from 'node:fs/promises'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(CONTROL + '/status', { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const token = (await readFile(join(st.dataRoot, 'control', 'internal.token'), 'utf8')).trim()

/** 起一个 MCP 进程，走完握手 → 调 open_account → 再查 office_members */
async function viaMcp(agentEnv) {
  const env = { ...process.env, CONSOLE_PORT: '29395', OFFICE_PORT: '27887', MEM3_PORT: '29391', CONSOLE_AGENT_ID: agentEnv, CONSOLE_LOG_STDOUT: '0' }
  // ⚠️ 清掉环境里那份凭条：要验的正是"MCP 自己去问控制面要 dataRoot 再读"，不是靠外面喂
  delete env.CONSOLE_INTERNAL_TOKEN
  const p = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], { env, stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true })
  const lines = createInterface({ input: p.stdout })
  let nextId = 1
  const pending = new Map()
  lines.on('line', (line) => {
    let m; try { m = JSON.parse(line) } catch { return }
    if (m.id !== undefined && pending.has(m.id)) {
      const { res, rej } = pending.get(m.id); pending.delete(m.id)
      m.error ? rej(new Error(m.error.message)) : res(m.result)
    }
  })
  const rpc = (method, params) => new Promise((res, rej) => {
    const id = nextId++
    pending.set(id, { res, rej })
    p.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时 ' + method)) } }, 20000)
  })
  const callTool = async (name, args = {}) => {
    const r = await rpc('tools/call', { name, arguments: args })
    const t = (r.content && r.content[0] && r.content[0].text) || ''
    let d; try { d = JSON.parse(t) } catch { d = t }
    return { isError: r.isError === true, data: d }
  }
  try {
    await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'acct', version: '0' } })
    p.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
    const open = await callTool('open_account', { nick: '验收账户' })
    const members = await callTool('office_members', {})
    return { open, members }
  } finally {
    lines.close(); p.stdin.end(); setTimeout(() => p.kill(), 200)
  }
}

const stamp = Date.now().toString(36)
const WHO = `acct-${stamp}`

try {
  // ── 1. 领卡：控制面／办公室／记忆库三处同一个 id ──
  const first = await viaMcp(WHO)
  const d1 = first.open.data || {}
  rec('open_account 成功', d1.ok === true, JSON.stringify(d1).slice(0, 200))
  rec('开成时三步都有结果（控制面／办公室／记忆库）',
    !!(d1.steps && d1.steps.control && d1.steps.office && d1.steps.memory),
    Object.keys(d1.steps || {}).join(','))
  rec('控制面记的 id ＝ 我报的', d1.steps?.control?.agent?.id === WHO, String(d1.steps?.control?.agent?.id))
  rec('记忆库建的库 ＝ 我报的', d1.steps?.memory?.agentId === WHO, String(d1.steps?.memory?.agentId))
  rec('第一次领卡是"新建永久层"', d1.steps?.memory?.created === true, String(d1.steps?.memory?.created))

  // 这条就是第 2 条的核心：领完卡，办公室成员列表里必须有它
  const list1 = (first.members.data?.data?.members) || []
  const card1 = list1.find((m) => m.id === WHO)
  rec('领卡后办公室成员列表里有这个账户', !!card1,
    card1 ? `id=${card1.id} host=${card1.host || '(无)'} presence=${card1.presence}` : '列表里没有它')
  // ⚠️ 单独一条：开户**不许**把人记成在线（卡归卡、在线归在线）
  rec('开户不会把它记成在线（不是伪造状态）', !card1 || card1.presence !== 'online',
    card1 ? `presence=${card1.presence}` : '（没卡）')

  // ── 2. 重复领：不清空、不重建 ──
  const again = await viaMcp(WHO)
  const d2 = again.data || again.open.data || {}
  rec('重复领卡不清空', d2.steps?.memory?.created === false, String(d2.steps?.memory?.created))
  rec('两次回的是同一个库', d2.steps?.memory?.db === d1.steps?.memory?.db)

  // ── 3. 非规范宿主名 ⇒ 一个归一化后的 id 贯穿三处 ──
  const mixed = await viaMcp('Review Mixed Host.exe')
  const dm = mixed.open.data || {}
  rec('非规范宿主名也能开成（不因大小写/空格被拒）', dm.ok === true, JSON.stringify(dm).slice(0, 160))
  rec('控制面用的是归一化后的 id', dm.steps?.control?.agent?.id === 'review-mixed-host',
    String(dm.steps?.control?.agent?.id))
  rec('记忆库用的也是同一个归一化 id', dm.steps?.memory?.agentId === 'review-mixed-host',
    String(dm.steps?.memory?.agentId))
  rec('三处不分叉（控制面 id ＝ 记忆库 id）',
    dm.steps?.control?.agent?.id === dm.steps?.memory?.agentId)

  // ── 4. 垃圾身份头 ⇒ 拒，且**不落 unclaimed 建库** ──
  const post = async (path, headers, body = '{}') => {
    const r = await fetch(MEMORY + path, {
      method: 'POST', headers: { 'content-type': 'application/json', ...headers },
      body, signal: AbortSignal.timeout(15000),
    })
    return { status: r.status, body: await r.json().catch(() => null) }
  }
  const junk = await post('/account/open', { 'x-mem3-agent': '!!!' })
  rec('垃圾身份头被拒（非空也不行）',
    junk.status === 400 && junk.body?.code === 'invalid-agent-id',
    `HTTP ${junk.status} ${JSON.stringify(junk.body).slice(0, 140)}`)
  rec('垃圾身份头没有建出 unclaimed 库', junk.body?.agentId !== 'unclaimed',
    `回了 agentId=${JSON.stringify(junk.body?.agentId)}`)

  const none = await post('/account/open', {})
  rec('没有身份头 ⇒ 仍拒（不落 unclaimed）',
    none.status === 400 && none.body?.code === 'no-identity',
    `HTTP ${none.status} ${JSON.stringify(none.body).slice(0, 120)}`)

  // ── 5. 管理端：带凭条 + ?agent= 就该受理（不要求管理者自己也有身份头）──
  const adminTarget = `admin-${stamp}`
  const admin = await post(`/account/open?agent=${adminTarget}`, { 'x-console-internal': token })
  rec('带凭条的管理端指定目标被受理', admin.status === 200 && admin.body?.ok === true,
    `HTTP ${admin.status} ${JSON.stringify(admin.body).slice(0, 160)}`)
  rec('管理端建的库归指定的那个 id', admin.body?.agentId === adminTarget, String(admin.body?.agentId))

  const noTok = await post(`/account/open?agent=${adminTarget}`, {})
  rec('没凭条时 ?agent= 仍拒（不能让人随便代开）',
    noTok.status === 403 && noTok.body?.code === 'internal-token-required',
    `HTTP ${noTok.status} ${JSON.stringify(noTok.body).slice(0, 120)}`)
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
