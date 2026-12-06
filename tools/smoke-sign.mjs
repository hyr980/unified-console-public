// 记忆写入与署名验证：两个不同 agent 各写一条，检查落库的署名、
// 以及「同一个 MCP 进程」和「另一个 MCP 进程」是否分得开。
//
// ⚠️ 这是 4.0 的核心验收之一（架构 §3「分别署名」）：
//   3.0 的 items.source 存的是「迁移／api／pool」这类**来源类型**，不是「谁写的」；
//   agent_key 3870/3874 是空串。⇒ 多个 agent 一起写之后，事后翻账分不出是哪条命出的。
//   这次要证明：署名真的落到了库里、且两个 agent 写出来的不一样。

import { spawn } from 'node:child_process'
import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const DB = join(REPO, '.dev', 'data', 'memory', 'mem.db')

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
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时 ' + method)) } }, 30000)
  })
  return {
    child,
    init: async () => {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'w', version: '0' } })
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

const stamp = Date.now()
const fishText = `【4.0 后端验收】维护 Agent 写入的一条测试记忆 ${stamp}`
const codexText = `【4.0 后端验收】Claude写入的一条测试记忆 ${stamp}`

let fishId = null, codexId = null

try {
  // ── fish 写 ──
  const f = client('fish')
  await f.init()
  const w1 = await f.call('memory_write', { text: fishText, title: `验收-fish-${stamp}`, category: '4.0验收', createCategory: true })
  rec('fish 写入', !w1.isError && (w1.data.id || w1.data.item?.id),
    `id=${w1.data.id ?? w1.data.item?.id} authorId=${w1.data.authorId} authorName=${w1.data.authorName}`)
  if (w1.isError) console.log('     ↳ 返回全文：' + JSON.stringify(w1.data))
  fishId = w1.data.id ?? w1.data.item?.id ?? null

  // ── codex 写 ──
  const c = client('codex')
  await c.init()
  const w2 = await c.call('memory_write', { text: codexText, title: `验收-codex-${stamp}`, category: '4.0验收', createCategory: true })
  rec('codex 写入', !w2.isError && (w2.data.id || w2.data.item?.id),
    `id=${w2.data.id ?? w2.data.item?.id} authorId=${w2.data.authorId} authorName=${w2.data.authorName}`)
  codexId = w2.data.id ?? w2.data.item?.id ?? null

  // ── 身份隔离：fish 搜到的结果应当带署名 ──
  // ⚠️ 判据不能用"结果里同时出现 fish 和 codex"：这个库跑过很多轮同名条目，
  //    topK=5 只取前 5 条，可能全是同一个作者的 —— 那是**测试脆弱**，不是缺陷
  //    （2026-11-17 实撞：第 N 轮跑就红）。真正要验的是：
  //    ① 检索结果**每条都带署名**（不是 null）；② 署名的 id 只能是注册过的 agent。
  const s1 = await f.call('memory_search', { query: '4.0 后端验收', topK: 20 })
  const items1 = s1.data.items || []
  rec('fish 检索能读到', items1.length >= 2,
    items1.slice(0, 5).map((i) => `${i.id}:${i.author ?? 'null'}`).join(' | '))
  const allSigned = items1.length > 0 && items1.every((i) => i.author && i.authorName)
  rec('检索结果每条都带署名', allSigned,
    items1.map((i) => `${i.author ?? 'null'}/${i.authorName ?? 'null'}`).slice(0, 6).join(' '))
  const authors = new Set(items1.map((i) => i.author))
  rec('署名只出现注册过的 agent', [...authors].every((a) => a === 'fish' || a === 'codex'),
    [...authors].join(','))

  // ⚠️ 这两条是**本轮新写的**，直接按 id 回查 —— 不受"库里有历史数据"影响
  if (fishId) {
    const g = await f.call('memory_get', { id: fishId })
    const got = g.data.item || g.data
    rec('按 id 能读回 fish 那条', String(got.id) === String(fishId), `id=${got.id} title=${got.title}`)
  }

  f.close(); c.close()
} catch (e) {
  rec('执行中断', false, String(e.message || e))
}

// ── 直接读库核对署名（不信接口的回显，信磁盘） ──
await new Promise((r) => setTimeout(r, 500))
try {
  const db = new DatabaseSync(DB, { readOnly: true })
  const rows = db.prepare(
    `SELECT id, title, source, agent_key, author_id, author_name, track FROM items WHERE title LIKE ? ORDER BY id`
  ).all(`验收-%`)
  console.log('\n库里实况：')
  for (const r of rows) {
    console.log(`  id=${r.id} author_id=${JSON.stringify(r.author_id)} author_name=${JSON.stringify(r.author_name)} source=${JSON.stringify(r.source)} title=${r.title}`)
  }

  const fishRow = rows.find((r) => r.title.includes('fish'))
  const codexRow = rows.find((r) => r.title.includes('codex'))
  rec('库里有 fish 那条', !!fishRow, fishRow ? `author=${fishRow.author_id}/${fishRow.author_name}` : '')
  rec('库里有 codex 那条', !!codexRow, codexRow ? `author=${codexRow.author_id}/${codexRow.author_name}` : '')
  rec('两条作者不同', !!(fishRow && codexRow && fishRow.author_id !== codexRow.author_id),
    fishRow && codexRow ? `${fishRow.author_id} vs ${codexRow.author_id}` : '')
  rec('作者 id 与预期相符',
    !!(fishRow && fishRow.author_id === 'fish' && codexRow && codexRow.author_id === 'codex'),
    fishRow && codexRow ? `fish=${fishRow.author_id} codex=${codexRow.author_id}` : '')
  db.close()
} catch (e) {
  rec('读库核对', false, String(e.message || e))
}

const bad = out.filter((r) => !r.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
