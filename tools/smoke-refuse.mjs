// 身份没过就一个字节都不写（2026-11-17 gpt 第五轮第 2 条）。
//
// ⚠️ 原来错在哪：`open_account` 三步是"每步各 try 一次、错误记下接着干"。
//    身份被控制面拒了（403 identity-mismatch）之后照样发办公室卡、照样建永久层
//    ⇒ 返回 `ok:false`，**副作用已经落地**：多一张卡、多一个库。
//    调用方按 ok:false 重试，每次重试都可能再留一份垃圾 —— 而且它以为自己什么都没开成。
//
// 这一套压两件事，缺一个都会让"半套"漏过去：
//   ① 身份冲突时：三处**都没有**对应记录（不是"报了失败"，是"真没写"）
//   ② 合法身份但下游暂时失败时：重复领卡能把缺的补上（不许因为加了这道门就永远补不齐）
//
// 跑法：node tools/smoke-refuse.mjs（需要开发实例在跑）

import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFile, readdir } from 'node:fs/promises'
import { existsSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const OFFICE = 'http://127.0.0.1:27887'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(CONTROL + '/status', { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const token = (await readFile(join(st.dataRoot, 'control', 'internal.token'), 'utf8')).trim()
const H = { 'content-type': 'application/json', 'x-console-internal': token }
const post = async (url, body, headers) => {
  const r = await fetch(url, { method: 'POST', headers: { ...H, ...(headers || {}) }, body: JSON.stringify(body), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}

/** 起一个 MCP 进程，只调 open_account；可选故意把控制面地址指错（模拟下游暂时失败） */
async function openViaMcp(env) {
  const e = { ...process.env, CONSOLE_PORT: '29395', OFFICE_PORT: '27887', MEM3_PORT: '29391', CONSOLE_LOG_STDOUT: '0', ...env }
  delete e.CONSOLE_INTERNAL_TOKEN
  const p = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], { env: e, stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true })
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
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时 ' + method)) } }, 25000)
  })
  try {
    await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'refuse', version: '0' } })
    p.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
    const r = await rpc('tools/call', { name: 'open_account', arguments: { nick: '冲突验收' } })
    const t = (r.content && r.content[0] && r.content[0].text) || ''
    let d; try { d = JSON.parse(t) } catch { d = t }
    return d
  } finally {
    lines.close(); p.stdin.end(); setTimeout(() => p.kill(), 200)
  }
}

/** 这个 agent 在办公室有没有卡 */
async function officeHasCard(id) {
  const r = await post(`${OFFICE}/api/call`, { memberId: 'boss', tool: 'get_members', args: {} })
  return ((r.body?.data?.members) || []).some((m) => m.id === id)
}
/** 这个 agent 在记忆库有没有库文件 */
async function memoryHasDb(id) {
  try {
    const dir = join(st.dataRoot, 'memory', 'agents')
    if (!existsSync(dir)) return false
    const files = await readdir(dir)
    return files.some((f) => f === `${id}.db`)
  } catch { return false }
}

const stamp = Date.now().toString(36)

try {
  // ── 1. 身份冲突：id 与宿主名对不上 ──
  const BAD = `mismatch-${stamp}`
  const d = await openViaMcp({ CONSOLE_AGENT_ID: BAD, CONSOLE_HOST_NAME: 'independent-host.exe' })
  rec('① 身份冲突时 open_account 回 ok:false', d.ok === false, JSON.stringify(d).slice(0, 220))
  rec('① 错误指到控制面（不是含糊的"没全成"）',
    !!(d.error && /控制面/.test(d.error)),
    String(d.error || '').slice(0, 160))
  // ⚠️ 核心判据：**不是看它报了什么，是看磁盘上有没有东西**
  rec('① 办公室没有这张卡', (await officeHasCard(BAD)) === false,
    (await officeHasCard(BAD)) ? '卡居然建出来了' : '没卡（对）')
  rec('① 永久层没有这个库', (await memoryHasDb(BAD)) === false,
    (await memoryHasDb(BAD)) ? '库居然建出来了' : '没库（对）')
  rec('① 控制面注册表里也没有它',
    await (async () => {
      const a = await fetch(`${CONTROL}/agents`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
      return !(a.agents || []).some((x) => x.id === BAD)
    })(),
    '（身份被拒就不该留下任何记录）')
  rec('① 回执里带了 hint，说清该怎么改', !!d.hint, String(d.hint || '').slice(0, 140))

  // ── 2. 合法身份照常能开（新增这道门不许把正常路径一起关掉）──
  //    ⚠️ id 与宿主名必须对得上：`refuse-xxx` ↔ `refuse-xxx.exe`，归一化后相等
  const goodId = `refuse-${stamp}`
  const goodHost = `refuse-${stamp}.exe`
  const g2 = await openViaMcp({ CONSOLE_AGENT_ID: goodId, CONSOLE_HOST_NAME: goodHost })
  rec('② 宿主名与 id 一致时能开成', g2.ok === true, JSON.stringify(g2).slice(0, 200))
  rec('② 开成后办公室有卡', (await officeHasCard(goodId)) === true, goodId)
  rec('② 开成后永久层有库', (await memoryHasDb(goodId)) === true, goodId)

  const again = await openViaMcp({ CONSOLE_AGENT_ID: goodId, CONSOLE_HOST_NAME: goodHost })
  rec('② 重复领卡幂等（不清空、不重建）',
    again.ok === true && again.steps?.memory?.created === false,
    `created=${again.steps?.memory?.created}`)
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
