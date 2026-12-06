// 托管层的验收：幂等启动、单实例、坏端口识别、显式停止后端口释放。
//
// ⚠️ 这些用例对应的都是「架构 §8 第 1 条」里那句「确认只启动一套、端口正确」。
//    单独测每个接口不够 —— 真正会出事的是**两个入口同时启动**、
//    **端口被别的程序占着**、**停止后残留**这三种。它们都是时序问题，
//    手工点不出来，只能脚本按顺序压。

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { createServer } from 'node:http'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const ENV = {
  CONSOLE_DATA_ROOT: join(REPO, '.dev', 'data'),
  CONSOLE_PORT: '29395',
  OFFICE_PORT: '27887',
  MEM3_PORT: '29391',
}

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const get = async (p, opts) => {
  const r = await fetch(CONTROL + p, { signal: AbortSignal.timeout(40000), ...opts })
  return { status: r.status, body: await r.json().catch(() => null) }
}

// ── 1. 并发启动：两个入口同时打 /ensure，只能有一套 ──
{
  const [a, b] = await Promise.all([
    get('/ensure', { method: 'POST' }),
    get('/ensure', { method: 'POST' }),
  ])
  const ids = new Set([a.body?.instanceId, b.body?.instanceId])
  rec('并发 ensure 只有一套实例', ids.size === 1, [...ids].join(' / '))
  rec('并发 ensure 都拿到 ready', a.body?.allReady === true && b.body?.allReady === true,
    `a=${a.body?.services?.office?.phase}/${a.body?.services?.memory?.phase} b=${b.body?.services?.office?.phase}/${b.body?.services?.memory?.phase}`)
  // 两次调用拿到的 pid 必须一样 —— 一样才说明没起第二份
  const pidA = a.body?.services?.office?.pid
  const pidB = b.body?.services?.office?.pid
  rec('并发 ensure 没有起第二份', pidA === pidB && pidA != null, `office pid ${pidA} vs ${pidB}`)
}

// ── 2. 第二个托管进程抢不到锁，且不会改坏状态 ──
{
  const child = spawn(process.execPath, [join(REPO, 'supervisor', 'index.mjs')], {
    env: { ...process.env, ...ENV, CONSOLE_LOG_STDOUT: '0' },
    stdio: ['ignore', 'pipe', 'pipe'],
    windowsHide: true,
  })
  let outText = ''
  child.stdout.on('data', (b) => { outText += b.toString('utf8') })
  const code = await new Promise((res) => {
    child.on('exit', res)
    setTimeout(() => { child.kill(); res('timeout') }, 15000)
  })
  rec('第二个托管进程自己退出', code === 0, `exit=${code} 输出=${outText.trim().slice(0, 80)}`)
  const s = await get('/status')
  rec('状态没被第二个进程改坏', s.body?.allReady === true, `instanceId=${s.body?.instanceId}`)
}

// ── 3. 端口被别的程序占着：要说清是「占用」，不能假装成功也不能自己杀 ──
//    用一个假服务占住 27888（开发实例没在用这个端口），把它指过去测识别逻辑。
//    ⚠️ 这里不真去抢 27887（那会把正在跑的办公室顶掉），
//       而是单独起一个「自报家门不对」的假服务，验证 identify 判成 foreign。
{
  const fake = createServer((req, res) => {
    res.writeHead(200, { 'content-type': 'application/json' })
    res.end(JSON.stringify({ ok: true, service: 'something-else', version: '9.9.9' }))
  })
  await new Promise((r) => fake.listen(27888, '127.0.0.1', r))
  const { identify } = await import('../supervisor/probe.mjs')
  const r = await identify(27888, 'office-bridge')
  rec('自报家门不对判成 foreign', r.state === 'foreign', r.detail)
  await new Promise((r) => fake.close(r))
}

// ── 4. 服务没起来时判成 down（不是 foreign） ──
{
  const { identify } = await import('../supervisor/probe.mjs')
  const r = await identify(27899, 'office-bridge', 400)
  rec('没人听判成 down', r.state === 'down', r.detail)
}

// ── 5. 显式停止：端口全释放 ──
{
  const r = await get('/stop', { method: 'POST' })
  rec('stop 后两路都是 stopped',
    r.body?.services?.office?.phase === 'stopped' && r.body?.services?.memory?.phase === 'stopped',
    `${r.body?.services?.office?.phase}/${r.body?.services?.memory?.phase}`)

  const { identify } = await import('../supervisor/probe.mjs')
  const o = await identify(27887, 'office-bridge', 600)
  const m = await identify(29391, 'memory3', 600)
  rec('停止后办公室端口释放', o.state === 'down', o.state)
  rec('停止后记忆库端口释放', m.state === 'down', m.state)

  // 托管自己必须还在（否则重连的客户端拿不到 stopped 状态）
  const s = await get('/status')
  rec('停止后托管仍在响应', s.status === 200 && s.body?.services?.office?.phase === 'stopped',
    `phase=${s.body?.services?.office?.phase}`)
}

// ── 6. 停止后再 ensure：能重新起来 ──
{
  const r = await get('/ensure', { method: 'POST' })
  rec('停止后 ensure 能恢复', r.body?.allReady === true,
    `${r.body?.services?.office?.phase}/${r.body?.services?.memory?.phase}`)
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
