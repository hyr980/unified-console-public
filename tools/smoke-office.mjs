// 办公室消息经统一 MCP 走一次端到端：发消息 → 落账 → 读账本核对。
//
// ⚠️ 为什么必须核对账本，而不是只看接口回 ok：
//   办公室的 /api/message 有"入账成功但推送失败"这一档（收件人离线、门牌号不对）。
//   回 ok 只说明**写进账本了**，不说明对面收到了。两件事要分开验，
//   否则会把"消息没人收"误当成"链路通了"。
//
// ⚠️ 还有一道门：办公室要求成员"连着"才能调工具（没连着会被拒）。
//   这条测验的就是**被拒时的报错长什么样** —— 那是真实会遇到的第一个坎。

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync, existsSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const BOARD = join(REPO, '.dev', 'data', 'office', 'board.jsonl')

function client(agentId) {
  const child = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
    env: { ...process.env, CONSOLE_PORT: '29395', OFFICE_PORT: '27887', MEM3_PORT: '29391', CONSOLE_AGENT_ID: agentId, CONSOLE_LOG_STDOUT: '0' },
    stdio: ['pipe', 'pipe', 'inherit'],
    windowsHide: true,
  })
  let buf = ''
  const pending = new Map()
  let nextId = 1
  child.stdout.on('data', (b) => {
    buf += b.toString('utf8')
    const lines = buf.split('\n'); buf = lines.pop() || ''
    for (const line of lines) {
      if (!line.trim()) continue
      let m; try { m = JSON.parse(line) } catch { continue }
      if (m.id !== undefined && pending.has(m.id)) {
        const { resolve: res, reject } = pending.get(m.id); pending.delete(m.id)
        m.error ? reject(new Error(m.error.message)) : res(m.result)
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
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'o', version: '0' } })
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

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const boardSizeBefore = existsSync(BOARD) ? readFileSync(BOARD, 'utf8').length : 0

const c = client('fish')
try {
  await c.init()

  // ── 1. 读工具：统一 MCP 必须能连（2026-11-17 用户定「不能说不让连」）──
  // ⚠️ 判据从"成功**或**给出清楚的拒绝"改成**必须成功**：
  //    旧判据两种结果都算过，所以"新架构下 agent 一律被拒"这件事它能一直绿。
  //    这类"两个答案都能过"的断言等于没断言（跟 office-e2e 那次数探活一样）。
  const members = await c.call('office_members', {})
  rec('统一 MCP 能调办公室读工具', members.isError !== true && members.data?.ok !== false,
    members.isError || members.data?.ok === false
      ? '被拒：' + JSON.stringify(members.data).slice(0, 180)
      : `成员 ${members.data?.data?.members?.length ?? '?'} 个`)

  // ── 2. 发消息 ──
  const stamp = Date.now()
  const msg = await c.call('office_send', {
    to: ['codex'],
    type: 'chat.message',
    data: { text: `4.0 后端验收消息 ${stamp}` },
  })
  const refused = msg.isError || msg.data?.ok === false
  rec('统一 MCP 能发办公室消息', !refused,
    refused ? '被拒：' + JSON.stringify(msg.data).slice(0, 180) : `落账 seq=${msg.data?.data?.seq ?? '?'}`)

  // ── 3. 落账核对（成功了就必须真有那一行）──
  if (!refused) {
    await new Promise((r) => setTimeout(r, 300))
    const boardText = existsSync(BOARD) ? readFileSync(BOARD, 'utf8') : ''
    const hit = boardText.includes(String(stamp))
    rec('账本里真有这条消息', hit, hit ? `账本增长 ${boardText.length - boardSizeBefore} 字节` : '账本里找不到')
  } else {
    await new Promise((r) => setTimeout(r, 300))
    const afterText = existsSync(BOARD) ? readFileSync(BOARD, 'utf8') : ''
    rec('被拒时账本不应有垃圾', afterText.length === boardSizeBefore,
      `账本 ${boardSizeBefore} → ${afterText.length} 字节`)
  }

  // ── 4. 没凭条的裸调用**仍然**要被拒（不能为了"让 MCP 能连"把门整个拿掉）──
  //    ⚠️ 这一条是上一条的对照组：只验"能连"不验"别人不能连"，等于把门拆了还说装好了。
  {
    const r = await fetch('http://127.0.0.1:27887/api/call', {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ memberId: 'fish', tool: 'get_members', args: {} }),
      signal: AbortSignal.timeout(8000),
    })
    const d = await r.json().catch(() => null)
    rec('没凭条的裸调用仍被拒', !!(d && d.ok === false), JSON.stringify(d).slice(0, 160))
  }

  // ── 5. 凭条不对也要被拒 ──
  {
    const r = await fetch('http://127.0.0.1:27887/api/call', {
      method: 'POST',
      headers: { 'content-type': 'application/json', 'x-console-internal': 'not-a-real-token' },
      body: JSON.stringify({ memberId: 'fish', tool: 'get_members', args: {} }),
      signal: AbortSignal.timeout(8000),
    })
    const d = await r.json().catch(() => null)
    rec('凭条不对被拒', !!(d && d.ok === false), JSON.stringify(d).slice(0, 160))
  }
} catch (e) {
  rec('执行中断', false, String(e.message || e))
} finally {
  c.close()
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
