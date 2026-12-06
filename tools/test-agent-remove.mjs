// 抹掉 agent 身份卡的接口 + id 格式校验（2026-11-18）。
//
// ⚠️ 压的真事故：生产上同一个我出现两张卡 —— `the coding assistant`（07:22，
//    早期插件没配 agentId 时按宿主 exe 名注册的）和 `fish`（12:12）。
//    老的从没被换掉，而控制面**根本没有删除接口**，只能手改 JSON。
//    而且 `the coding assistant` 带空格 —— `isValidAgentId` 明明定义了，全项目没人调。
//
// ⚠️ 判据三条（少一条就会出下一个事故）：
//   ① **连带清干净**：删了身份卡却把会话/绑定留着 = 绑定指向不存在的 agent，
//      唤醒永远送不到且不报错。判据要看**磁盘**，不看回执。
//   ② **有活东西要拒**：默认（不带 force）遇到会话/绑定必须拒，回 409 + 说清剩多少。
//      这条最容易被写成"反正删完就好" —— 那样一个还在用的身份会被误删。
//   ③ **删不存在的 id 不许当成功**：404 unknown-agent，不是 200。
//   另压：id 格式校验在**两条注册路**上都生效（`/agents` 和 `/sessions`）。
//
// 跑法：node tools/test-agent-remove.mjs（自己起隔离托管，不碰生产）

import { mkdtempSync, readFileSync, rmSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { createServer } from 'node:net'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

// ── 隔离数据根 + 隔离端口：绝不碰生产 data/ ──
const root = mkdtempSync(join(tmpdir(), 'agent-remove-'))
const pick = () => new Promise((r) => {
  const s = createServer()
  s.listen(0, '127.0.0.1', () => { const p = s.address().port; s.close(() => r(p)) })
})
const PORT = await pick()
// ⚠️ 只起**控制面**（supervisor），不起两个后端：
//    这套只验身份卡与会话/绑定的增删，跟办公室/记忆库无关。
//    `ensureRunning` 会因为端口没人应答而报 failed —— 那不影响 /agents 这几条路由。
process.env.CONSOLE_DATA_ROOT = root
process.env.CONSOLE_PORT = String(PORT)
process.env.OFFICE_PORT = String(await pick())
process.env.MEM3_PORT = String(await pick())
process.env.CONSOLE_NO_AUTOSTART = '1'

await import(pathToFileURL(join(REPO, 'supervisor', 'index.mjs')).href)
const up = await (async () => {
  for (let i = 0; i < 80; i += 1) {
    try {
      const r = await fetch(`http://127.0.0.1:${PORT}/health`, { signal: AbortSignal.timeout(1000) })
      if (r.ok) return true
    } catch { /* 还没起 */ }
    await new Promise((r) => setTimeout(r, 150))
  }
  return false
})()
if (!up) { console.log('❌ 隔离控制面起不来'); process.exit(1) }

const BASE = `http://127.0.0.1:${PORT}`
const H = { 'content-type': 'application/json' }
async function req(method, p, body) {
  const r = await fetch(BASE + p, {
    method, headers: H, body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(10000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

/** 直接从磁盘读三份状态 —— 判据要落在盘上，不信回执 */
const disk = () => ({
  agents: (() => { try { return JSON.parse(readFileSync(join(root, 'control', 'agents.json'), 'utf8')).agents || {} } catch { return {} } })(),
  sessions: (() => { try { return JSON.parse(readFileSync(join(root, 'control', 'sessions.json'), 'utf8')).sessions || [] } catch { return [] } })(),
  bindings: (() => { try { return JSON.parse(readFileSync(join(root, 'control', 'bindings.json'), 'utf8')).bindings || [] } catch { return [] } })(),
})

try {
  // ── ① id 格式校验：两条注册路都要拦 ──
  {
    const bad = 'the coding assistant'      // 真事故里那个带空格的 id
    const a = await req('POST', '/agents', { id: bad, nick: '维护 Agent' })
    rec('⭐⭐ /agents POST 拒绝带空格的 id（原来会建出幽灵卡）',
      a.status === 400 && a.body?.code === 'invalid-agent-id', `HTTP ${a.status} ${a.body?.code || ''}`)
    rec('    磁盘上确实没建出那张卡', !disk().agents[bad], JSON.stringify(Object.keys(disk().agents)))

    const s = await req('POST', '/sessions', { agentId: bad, sessionId: 'sess-1' })
    rec('⭐⭐ /sessions POST 也拦（这是注册身份的第二条路）',
      s.status === 400 && s.body?.code === 'invalid-agent-id', `HTTP ${s.status} ${s.body?.code || ''}`)
    rec('    磁盘上既没建卡也没建会话',
      !disk().agents[bad] && !disk().sessions.some((x) => x.agentId === bad), '')
  }

  // ── ② 正常建卡（合法 id）──
  const GHOST = 'ghost-test'
  const LIVE = 'live-test'
  {
    const a = await req('POST', '/agents', { id: GHOST, nick: '幽灵' })
    const b = await req('POST', '/agents', { id: LIVE, nick: '在用的' })
    rec('（前置）两张合法卡建起来了', a.body?.ok === true && b.body?.ok === true,
      `${GHOST} / ${LIVE}`)
  }

  // ── ③ 有活东西时默认拒（这条防"误删还在用的身份"）──
  {
    await req('POST', '/sessions', { agentId: LIVE, sessionId: 'sess-live-1' })
    const r = await req('DELETE', `/agents/${LIVE}`)
    rec('⭐⭐ 名下有会话时默认拒（409 has-live-state）',
      r.status === 409 && r.body?.code === 'has-live-state', `HTTP ${r.status} ${r.body?.code || ''}`)
    rec('⭐ 拒的时候说清还剩几条（人要能判断要不要 force）',
      Number(r.body?.sessions) >= 1, `sessions=${r.body?.sessions} bindings=${r.body?.bindings}`)
    rec('⭐ 被拒之后卡还在（拒 = 什么都没动）', !!disk().agents[LIVE], '')
  }

  // ── ④ 干净的卡：删得掉，且真的从盘上没了 ──
  {
    const r = await req('DELETE', `/agents/${GHOST}`)
    rec('⭐ 没有会话/绑定的卡能删', r.status === 200 && r.body?.ok === true, `HTTP ${r.status}`)
    rec('⭐⭐ 磁盘上真没了（判据落盘，不看回执）', !disk().agents[GHOST],
      JSON.stringify(Object.keys(disk().agents)))
  }

  // ── ⑤ force：连坐删干净，不留"绑定指向不存在的 agent"──
  {
    // 给 LIVE 加一条绑定（模拟"真的在用"）
    await req('POST', '/bindings', { agentId: LIVE, purpose: 'office', sessionId: 'sess-live-1' })
    const before = disk()
    rec('（前置）LIVE 有 1 条会话 + 1 条绑定',
      before.sessions.some((s) => s.agentId === LIVE) && before.bindings.some((b) => b.agentId === LIVE),
      `sessions=${before.sessions.filter((s) => s.agentId === LIVE).length} bindings=${before.bindings.filter((b) => b.agentId === LIVE).length}`)

    const r = await req('DELETE', `/agents/${LIVE}?force=1`)
    rec('force 后删成功', r.status === 200 && r.body?.ok === true, `HTTP ${r.status}`)

    const after = disk()
    rec('⭐⭐ 会话被连带清掉（不许留孤会话）', !after.sessions.some((s) => s.agentId === LIVE),
      `剩 ${after.sessions.filter((s) => s.agentId === LIVE).length} 条`)
    rec('⭐⭐ 绑定被连带清掉（否则绑定指向不存在的 agent，唤醒静默送不到）',
      !after.bindings.some((b) => b.agentId === LIVE),
      `剩 ${after.bindings.filter((b) => b.agentId === LIVE).length} 条`)
    rec('⭐ 身份卡本身也没了', !after.agents[LIVE], '')
  }

  // ── ⑥ 删不存在的 id 不许当成功 ──
  {
    const r = await req('DELETE', '/agents/no-such-agent-xyz')
    rec('⭐⭐ 删不存在的 id ⇒ 404 unknown-agent（不是 200）',
      r.status === 404 && r.body?.code === 'unknown-agent', `HTTP ${r.status} ${r.body?.code || ''}`)
  }
} finally {
  try { rmSync(root, { recursive: true, force: true }) } catch {}
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
