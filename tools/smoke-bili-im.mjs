// 收尾冒烟：起一份**新**的 mcp.mjs，走 stdio 真调一次 im_inbox
// 用途：证明"代码这条路是通的"，与"当前会话里那个 MCP 进程还是旧代码"区分开。
//
// ⚠️⚠️ 本套**只能对着日用环境跑**（2026-12-05，hajimi 经 dot 定「日用环境必须显式选择」）：
//    它验的是"真 B 站账号的私信能不能拉下来、署名是不是服务端补的"。
//    隔离实例里**没有登录态**（凭据在 `data/bili/credential.json`，故意不借给测试），
//    在那里跑只会得到"没登录"的报错 —— 那条红是环境造成的假红，不是代码坏了。
//    ⇒ 所以这里有两条硬规矩：
//      ① 必须显式 `CONSOLE_TEST_TARGET=live`，否则**直接跳过**并打印怎么跑（不静默、也不报红）；
//      ② 跑起来会在 stderr 打醒目警告（它连的是真实账号、真实的未读消息）。
//    ⚠️ 它只读：`im_inbox` 拉消息不改未读数，`im_send` 用了 `dry:true` 只拼不发。

import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { resolveTestTarget, assertTestTarget, TARGET_ENV, MODE_LIVE } from '../shared/test-ports.mjs'

// 仓库根从本文件位置推，不写死盘符
const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const TARGET = resolveTestTarget({ env: process.env, repoRoot: REPO })

// ── 守卫①：本套必须 live ──
if (TARGET.mode !== MODE_LIVE) {
  console.log('⏭  跳过：本套要**真实 B 站账号的私信**，隔离实例没有登录态，验不到东西。')
  console.log(`   要跑就跑：${TARGET_ENV}=${MODE_LIVE} node tools/smoke-bili-im.mjs`)
  console.log('   ⚠️ 那会连日用环境（真实账号、真实未读消息）。只读：im_inbox 不改未读数，im_send 走 dry。')
  process.exit(0)
}
// ── 守卫②：live 档打警告（不退出 —— 是显式选的）──
assertTestTarget(TARGET)

const p = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
  env: {
    ...process.env,
    CONSOLE_AGENT_ID: 'fish',
    // ⚠️ 端口与数据根**成对**从 TARGET 取（2026-12-05 改：原来四个端口 + 仓库 data/ 全写死）
    ...TARGET.spawnEnv,
  },
  stdio: ['pipe', 'pipe', 'pipe'],
})
const rl = createInterface({ input: p.stdout })
const waiters = new Map()
let id = 0
rl.on('line', (line) => {
  let m
  try { m = JSON.parse(line) } catch { return }
  if (m.id && waiters.has(m.id)) { waiters.get(m.id)(m); waiters.delete(m.id) }
})
const rpc = (method, params) => new Promise((res) => {
  const i = ++id
  waiters.set(i, res)
  p.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: i, method, params }) + '\n')
  setTimeout(() => { if (waiters.has(i)) { waiters.delete(i); res({ timeout: true }) } }, 60000)
})
const call = async (name, args) => {
  const r = await rpc('tools/call', { name, arguments: args || {} })
  const t = r?.result?.content?.[0]?.text
  return { isError: !!r?.result?.isError, data: t ? JSON.parse(t) : r }
}

await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'smoke', version: '0' } })
p.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')

const ops = await call('bili_ops')
const names = (ops.data.ops || []).map((o) => o.op)
console.log('操作数 =', ops.data.count, '｜ im 类：', names.filter((n) => n.startsWith('im_')).join(' ') || '（无）')

const inbox = await call('bili_call', { op: 'im_inbox', args: { count: 5 } })
console.log('\nim_inbox isError =', inbox.isError)
if (inbox.isError) {
  console.log('错误：', JSON.stringify(inbox.data).slice(0, 200))
} else {
  console.log('未读会话数 =', inbox.data.threads, '｜ 抽到的 BV 号 =', JSON.stringify(inbox.data.allBvids))
  for (const t of inbox.data.unreadThreads || []) {
    console.log(`  · ${t.name || t.talkerId}（未读 ${t.unread}${t.isSystem ? '，系统通知' : ''}）：${(t.messages[0]?.text || '').slice(0, 50)}`)
  }
}

// ⭐ 发私信的署名（dry：只拼不发，不往 B 站扔消息）
const dry = await call('bili_call', {
  op: 'im_send',
  args: { talkerId: '999999999999', text: '署名冒烟', dry: true },
})
console.log('\nim_send(dry) isError =', dry.isError, '｜ 正文 =', JSON.stringify(dry.data.sent))
// ⚠️ 这条是这一整套的关键：署名必须是**服务端按 MCP 身份补的**，
//    不是冒烟脚本自己塞的 —— 所以这里传的 args 里**故意没有 sender**。
// ⭐ 而且必须在**开头**（用户：「回我的时候记得先说我是谁」）——
//    末尾署名在 B 站列表里根本看不见，得点开才知道谁发的。
const sentText = String(dry.data.sent || '')
const signedRight = sentText.startsWith('【') && sentText.includes('（') && sentText.includes('\n')
console.log(signedRight ? '✅ 服务端自动补了署名，且在开头' : '❌ 署名没带或被放到了末尾')

p.kill()
process.exit(inbox.isError || !signedRight ? 1 : 0)
