// 会话登记与绑定的验收：绑定只能指向登记过的会话，改绑并发要报冲突。
//
// ⚠️ 这条对应架构 §7「会话绑定」里那句「后端验证操作者、会话归属和绑定版本」。
//    最容易漏的是**未登记会话**这一档：绑定里的 sessionId 会被拿去当唤醒地址，
//    指向不存在的会话 = 通知永远送不到，而且**不报错**（要等到"怎么没反应"才发现）。

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const api = async (p, opts) => {
  const r = await fetch(CONTROL + p, {
    headers: { 'content-type': 'application/json' },
    signal: AbortSignal.timeout(15000),
    ...opts,
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

function client(agentId) {
  const child = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
    env: { ...process.env, CONSOLE_PORT: '29395', OFFICE_PORT: '27887', MEM3_PORT: '29391', CONSOLE_AGENT_ID: agentId, CONSOLE_LOG_STDOUT: '0' },
    stdio: ['pipe', 'pipe', 'inherit'], windowsHide: true,
  })
  let buf = ''; const pending = new Map(); let nextId = 1
  child.stdout.on('data', (b) => {
    buf += b.toString('utf8')
    const lines = buf.split('\n'); buf = lines.pop() || ''
    for (const line of lines) {
      if (!line.trim()) continue
      let m; try { m = JSON.parse(line) } catch { continue }
      if (m.id !== undefined && pending.has(m.id)) {
        const p = pending.get(m.id); pending.delete(m.id)
        m.error ? p.reject(new Error(m.error.message)) : p.resolve(m.result)
      }
    }
  })
  const rpc = (method, params) => new Promise((res, rej) => {
    const id = nextId++
    pending.set(id, { resolve: res, reject: rej })
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时 ' + method)) } }, 20000)
  })
  return {
    init: async () => {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'b', version: '0' } })
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
    },
    call: async (name, args = {}) => {
      const r = await rpc('tools/call', { name, arguments: args })
      const t = (r.content && r.content[0] && r.content[0].text) || ''
      let d; try { d = JSON.parse(t) } catch { d = t }
      return { isError: r.isError === true, data: d }
    },
    close: () => { child.stdin.end(); setTimeout(() => child.kill(), 200) },
  }
}

const stamp = Date.now()
const sessA = `sess-A-${stamp}`
const sessB = `sess-B-${stamp}`

// ── 1. 走 MCP 登记两个会话 ──
const f = client('fish')
await f.init()
const r1 = await f.call('console_register_session', { sessionId: sessA, workspace: 'D:\\test-ws' })
rec('MCP 登记会话 A', r1.data?.ok === true, r1.data?.session?.sessionId)
const r2 = await f.call('console_register_session', { sessionId: sessB, workspace: 'D:\\test-ws' })
rec('MCP 登记会话 B', r2.data?.ok === true, r2.data?.session?.sessionId)

const ls = await f.call('console_list_sessions')
const mine = (ls.data?.sessions || []).filter((s) => s.sessionId === sessA || s.sessionId === sessB)
rec('列自己登记的会话', mine.length === 2, mine.map((s) => s.sessionId).join(','))

// ── 2. 绑到未登记的会话：必须拒，而且要说清原因 ──
const bad = await api('/bindings', {
  method: 'POST',
  body: JSON.stringify({ agentId: 'fish', purpose: 'office', sessionId: `nope-${stamp}` }),
})
rec('绑定未登记会话被拒', bad.status === 404 && bad.body?.code === 'unknown-session',
  `${bad.status} ${bad.body?.code}`)

// ── 3. 绑到登记过的：成功，版本从 1 起 ──
const ok1 = await api('/bindings', {
  method: 'POST',
  body: JSON.stringify({ agentId: 'fish', purpose: 'office', sessionId: sessA }),
})
rec('绑定登记过的会话', ok1.body?.ok === true && ok1.body?.binding?.version >= 1,
  `version=${ok1.body?.binding?.version}`)
const v1 = ok1.body?.binding?.version

// ── 4. 并发改绑：两个客户端拿同一个版本，只能一个成功 ──
const [a, b] = await Promise.all([
  api('/bindings', { method: 'POST', body: JSON.stringify({ agentId: 'fish', purpose: 'office', sessionId: sessA, expectedVersion: v1 }) }),
  api('/bindings', { method: 'POST', body: JSON.stringify({ agentId: 'fish', purpose: 'office', sessionId: sessB, expectedVersion: v1 }) }),
])
const codes = [a.status, b.status].sort()
rec('同版本并发改绑只有一个成功', codes[0] === 200 && codes[1] === 409, `状态码 ${codes.join(' / ')}`)
const conflicted = a.status === 409 ? a : b
rec('冲突带回当前绑定与版本', conflicted.body?.code === 'version-conflict' && conflicted.body?.current?.version > v1,
  `当前 version=${conflicted.body?.current?.version} session=${conflicted.body?.current?.sessionId}`)

// ── 5. 换用途互不干扰（office 与 maintenance 是两条独立的绑定）──
const m = await api('/bindings', {
  method: 'POST',
  body: JSON.stringify({ agentId: 'fish', purpose: 'maintenance', sessionId: sessB }),
})
rec('维护用途独立绑定', m.body?.ok === true && m.body?.binding?.purpose === 'maintenance', `version=${m.body?.binding?.version}`)
const all = await api('/bindings')
const fishBinds = (all.body?.bindings || []).filter((x) => x.agentId === 'fish')
rec('两种用途各一条', fishBinds.length === 2 && new Set(fishBinds.map((x) => x.purpose)).size === 2,
  fishBinds.map((x) => `${x.purpose}=${x.sessionId}`).join(' '))

// ── 6. 解除 ──
const del = await api('/bindings', { method: 'DELETE', body: JSON.stringify({ agentId: 'fish', purpose: 'maintenance' }) })
rec('解除绑定', del.body?.ok === true && del.body?.cleared === true, JSON.stringify(del.body))
const del2 = await api('/bindings', { method: 'DELETE', body: JSON.stringify({ agentId: 'fish', purpose: 'maintenance' }) })
rec('重复解除不是错误', del2.body?.ok === true && del2.body?.cleared === false, JSON.stringify(del2.body))

// ── 7. 绑定在托管重启后仍在（绑定是持久化状态，不是内存态）──
//    这里不真重启托管（会把别的测试打断），只核对落盘文件里确实有它。
{
  const { readFileSync } = await import('node:fs')
  const p = join(REPO, '.dev', 'data', 'control', 'bindings.json')
  const txt = readFileSync(p, 'utf8')
  rec('绑定已落到磁盘', txt.includes('"purpose"'), `${txt.length} 字节`)
}

f.close()

const badCount = out.filter((x) => !x.ok)
console.log(`\n${out.length - badCount.length}/${out.length} 通过`)
process.exit(badCount.length ? 1 : 0)
