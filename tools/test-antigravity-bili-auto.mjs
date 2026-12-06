// Antigravity 侧 B 站私信自动交接的验收（2026-11-22）
//
// 本套只测**能离线验的判据**（不碰真宿主、不开真会话），压三块：
//   A. 判据层（从 DSH 移过来，一字不改 —— 三家必须同一个意思）
//   B. 上下文用量的读取（这是本宿主独有的部分：没有 tokenMeter，得解 protobuf）
//   C. 工作区 → project 反查（换会话靠它定位）
//
// ⚠️ 不测"真开一个会话"：那有副作用（会在用户界面多一个空壳），
//    只能实机验一次，判据写在 D 段注释里备查。
//
// 跑法：node tools/test-antigravity-bili-auto.mjs

import { resolve, dirname, join } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { existsSync, readdirSync, writeFileSync, mkdirSync, rmSync } from 'node:fs'
import { DatabaseSync } from 'node:sqlite'
import os from 'node:os'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const LIB = join(REPO, 'host', 'antigravity', 'lib')

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + String(detail).slice(0, 200) : ''}`)
}

// ⚠️ 不能用 `import(join(LIB, 'x.mjs'))`：ESM 在 Windows 上**不认裸盘符路径**
//    （报 ERR_UNSUPPORTED_ESM_URL_SCHEME: protocol 'd:'），必须先转成 file:// URL。
const libUrl = (f) => pathToFileURL(join(LIB, f)).href

const {
  isBiliImWake, pickBiliImWakes, judgeThreshold, handoverLabelFor,
  biliAutoReminderText, advanceChain, BILI_AUTO_OPEN_PROMPT,
} = await import(libUrl('bili-auto-handover.mjs'))
const { readContextUsage, parseGenUsage } = await import(libUrl('ctx-usage.mjs'))
const { findProjectForWorkspace } = await import(libUrl('switch-session.mjs'))

// ─────────── A. 判据层 ───────────

rec('A-a 认 B 站私信靠 eventId 里的 sys-im-（不靠正文）',
  isBiliImWake('system:sys-im-20261121232538-225') === true)
rec('A-b 办公室原生消息不算 B 站私信',
  isBiliImWake('boss:msg-1795296954403-d3106b') === false)
rec('A-c 上线提醒也不算（它也是 system，但不是私信）',
  isBiliImWake('system:online-20261122-001') === false)
rec('A-d 空/undefined 不算', isBiliImWake('') === false && isBiliImWake(undefined) === false)
rec('A-e 裸 id（没有 source: 前缀）也认', isBiliImWake('sys-im-20261121232538-225') === true)

// 批量筛选（本宿主一次可能领到几条）
{
  const wakes = [
    { eventId: 'boss:msg-1' },
    { eventId: 'system:sys-im-20261122000000-1' },
    { eventId: 'system:online-2' },
    { eventId: 'system:sys-im-20261122000001-2' },
  ]
  const picked = pickBiliImWakes(wakes)
  rec('A-f 批量里只挑出 B 站私信那几条', picked.length === 2, picked.map((x) => x.eventId).join(' / '))
  rec('A-g 挑出来的确实是那两条（不是碰巧数量对）',
    picked.every((x) => x.eventId.includes('sys-im-')), picked.map((x) => x.eventId).join(' / '))
  rec('A-h 不是数组时返回空数组（不抛）', Array.isArray(pickBiliImWakes(null)) && pickBiliImWakes(null).length === 0)
}

// 阈值
{
  rec('A-i 80% ≥ 70% ⇒ 到阈值', judgeThreshold({ usedTokens: 80, contextWindow: 100 }, 70).reached === true)
  rec('A-j 30% < 70% ⇒ 不到', judgeThreshold({ usedTokens: 30, contextWindow: 100 }, 70).reached === false)
  rec('A-k 用量拿不到 ⇒ known:false 且不提醒（不猜）',
    judgeThreshold(null, 70).known === false && judgeThreshold(null, 70).reached === false)
  rec('A-l 窗口为 0 ⇒ 也算拿不到（除零会得 Infinity，那会被当成"早超了"）',
    judgeThreshold({ usedTokens: 100, contextWindow: 0 }, 70).known === false)
  rec('A-m 百分比算得对（80/100 = 80%）', judgeThreshold({ usedTokens: 80, contextWindow: 100 }, 70).percent === 80)
  rec('A-n 阈值非法时退回默认 70',
    judgeThreshold({ usedTokens: 80, contextWindow: 100 }, NaN).reached === true)
}

// 标签
rec('A-o 连续第 1 次不打标签', handoverLabelFor({ done: 0 }) === '')
rec('A-p 连续第 2 次起打标签', handoverLabelFor({ done: 1 }) === 'B站自动交接')

// 文案：与 DSH 侧逐字一致（三家说过的话必须同一句）
{
  const plain = biliAutoReminderText({ labeled: false })
  const tagged = biliAutoReminderText({ labeled: true })
  const noSwitch = biliAutoReminderText({ labeled: false, switch: false })
  rec('A-q 文案点了「最后一个动作」（用户 2026-11-22 要求）', /最后一个动作/.test(plain), plain)
  rec('A-r 文案说清换完就结束、后面别再干别的',
    /换完这一轮就结束/.test(plain) && /不要再做别的事/.test(plain), plain)
  rec('A-s 带标签那份也有同一条约束', /最后一个动作/.test(tagged) && /换完这一轮就结束/.test(tagged), tagged)
  rec('A-t switch:false 里不出现换会话工具', !/console_switch_session/.test(noSwitch), noSwitch)
  rec('A-u switch:false 明说本轮不换', /不换会话/.test(noSwitch), noSwitch)
  rec('A-v 开场正文一字不改', BILI_AUTO_OPEN_PROMPT === '看交接（自动）', BILI_AUTO_OPEN_PROMPT)
  rec('A-w 文案里没有会变的数字（否则每轮都不同）', !/\d+%/.test(plain) && !/\d+\s*轮/.test(plain), plain)
}

// 连续计数迁移
{
  rec('A-x 自动交接 +1', advanceChain({ done: 0, workspace: 'w' }, { type: 'auto-done', workspace: 'w' }).done === 1)
  rec('A-y 手动交接打断计数（归零）',
    advanceChain({ done: 3, workspace: 'w' }, { type: 'manual-handover', workspace: 'w' }).done === 0)
  rec('A-z 换工作区先归零再算',
    advanceChain({ done: 5, workspace: 'a' }, { type: 'auto-done', workspace: 'b' }).done === 1)
}

// ─────────── B. 上下文用量读取 ───────────

// B①：拿一个真实会话验（存在才算；没有就跳过，不假绿）
{
  const convDir = join(os.homedir(), '.gemini', 'antigravity', 'conversations')
  const dbs = existsSync(convDir) ? readdirSync(convDir).filter((f) => f.endsWith('.db')) : []
  if (!dbs.length) {
    console.log('⚠️ 跳过 B①：本机找不到任何会话库')
  } else {
    // 挑最大的那个（内容最多的会话，一定有 usage）
    const { statSync } = await import('node:fs')
    const biggest = dbs
      .map((f) => ({ f, size: (() => { try { return statSync(join(convDir, f)).size } catch { return 0 } })() }))
      .sort((a, b) => b.size - a.size)[0]
    const id = biggest.f.replace(/\.db$/, '')
    const u = readContextUsage(id)
    rec('⭐ B-a 能从真实会话库读出用量（本宿主没有 tokenMeter，只能解 protobuf）',
      Boolean(u && u.usedTokens > 0 && u.contextWindow > 0), JSON.stringify(u))
    rec('B-b 百分比与 used/window 自洽',
      Boolean(u && Math.abs(u.percent - (u.usedTokens / u.contextWindow) * 100) < 0.01), u && String(u.percent))
  }
}

// B②：拿一个假会话库验边界（解不出必须返回 null，不能猜）
{
  const tmpDir = join(os.tmpdir(), `agy-ctx-probe-${process.pid}`)
  mkdirSync(tmpDir, { recursive: true })
  try {
    // 造一个"表结构对、但 data 是垃圾"的库
    const dbFile = join(tmpDir, 'fake.db')
    const db = new DatabaseSync(dbFile)
    db.exec('CREATE TABLE gen_metadata (idx INTEGER, data BLOB, size INTEGER)')
    db.prepare('INSERT INTO gen_metadata (idx, data, size) VALUES (?, ?, ?)').run(0, Buffer.from([0xff, 0xff, 0xff]), 3)
    db.close()

    const r = readContextUsage('fake', { conversationsDir: tmpDir })
    rec('⭐ B-c 解不出来 ⇒ 返回 null（绝不猜一个数出来）', r === null, JSON.stringify(r))

    const r2 = readContextUsage('__不存在的会话__', { conversationsDir: tmpDir })
    rec('B-d 会话不存在 ⇒ null（不抛）', r2 === null)

    const r3 = readContextUsage('../../etc/passwd', { conversationsDir: tmpDir })
    rec('B-e 路径穿越形态的 id 直接拒（不当成文件名拼进去）', r3 === null)

    // ⭐ B-f：**有用量但拿不到窗口大小** ⇒ 必须 null，不许拿个假窗口凑百分比
    //    ⚠️ 这条是补上的（2026-11-22 反向验收到的洞）：
    //       只测"真实会话能读出数"是不够的 —— 那条路窗口总是有的，
    //       于是"窗口缺失时是否老实返回 null"根本没被测到。
    //       反向验：把 `if (contextWindow <= 0) return null` 改成 `contextWindow = 1`，
    //       光凭 B-a 是绿的（真实会话不受影响），必须靠这条才红。
    {
      const dbFile2 = join(tmpDir, 'no-window.db')
      const db2 = new DatabaseSync(dbFile2)
      db2.exec('CREATE TABLE gen_metadata (idx INTEGER, data BLOB, size INTEGER)')
      // 手搓一段 protobuf：top.1 = m1{m1.4 = usage{usage.2 = 100}}，**故意不给 m1.9.10.4**
      const usage = Buffer.from([0x10, 100])          // usage.2 = 100（uncachedIn）
      const m1 = Buffer.concat([
        Buffer.from([0x22, usage.length]), usage,     // m1.4 = usage
      ])
      const top = Buffer.concat([
        Buffer.from([0x0a, m1.length]), m1,           // top.1 = m1
      ])
      db2.prepare('INSERT INTO gen_metadata (idx, data, size) VALUES (?, ?, ?)').run(0, top, top.length)
      db2.close()

      const r = readContextUsage('no-window', { conversationsDir: tmpDir })
      rec('⭐ B-f 有用量、但拿不到窗口大小 ⇒ null（不拿假窗口凑百分比）', r === null, JSON.stringify(r))
    }
  } finally {
    try { rmSync(tmpDir, { recursive: true, force: true }) } catch { /* ignore */ }
  }
}

// ─────────── D. 落盘状态接线（2026-11-22 补：这块原来整个没接线）───────────
//
// ⚠️⚠️ 这一段压的是**最容易被漏掉的一种错**：
//    判据写好了、测试也绿了，但**没有任何地方调用它**。
//    症状是"功能整个不发生"却不报错、不崩、日志干净 ——
//    自动交接永远打"第 1 次"标签，用户手动交接永远不打断计数。
{
  const { mkdtempSync } = await import('node:fs')
  const { tmpdir } = await import('node:os')
  const tmp = mkdtempSync(join(tmpdir(), 'agy-chain-'))
  // 造一个最小的 cfg：落盘模块只需要 stateDir
  const fakeCfg = { stateDir: tmp }
  const st = await import(libUrl('bili-auto-state.mjs'))
  const { isHandoverWrite } = await import(libUrl('bili-auto-handover.mjs'))

  try {
    // ── 落了盘才算数：读回来的东西必须是刚写的 ──
    const before = st.readChain(fakeCfg, 'D:\\ws1')
    rec('⭐ D-a 初始计数是 0', before.done === 0, JSON.stringify(before))

    // ⚠️ 这条是这次补的核心：以前 bumpChain 根本不存在，readChain 从没人写
    st.bumpChain(fakeCfg, 'D:\\ws1', { type: 'auto-done', workspace: 'D:\\ws1' })
    const after1 = st.readChain(fakeCfg, 'D:\\ws1')
    rec('⭐ D-b 自动交接 +1 真的落盘了（不是只在内存里）', after1.done === 1, JSON.stringify(after1))

    st.bumpChain(fakeCfg, 'D:\\ws1', { type: 'auto-done', workspace: 'D:\\ws1' })
    const after2 = st.readChain(fakeCfg, 'D:\\ws1')
    rec('⭐ D-c 再来一次变 2（连续第 2 次起该打标签）', after2.done === 2, JSON.stringify(after2))

    // 手动交接打断
    st.bumpChain(fakeCfg, 'D:\\ws1', { type: 'manual-handover', workspace: 'D:\\ws1' })
    const after3 = st.readChain(fakeCfg, 'D:\\ws1')
    rec('⭐ D-d 手动交接把计数归零（README §3 的断点）', after3.done === 0, JSON.stringify(after3))

    // 按工作区分桶：另一个工作区不受影响
    st.bumpChain(fakeCfg, 'D:\\ws2', { type: 'auto-done', workspace: 'D:\\ws2' })
    rec('⭐ D-e 计数按工作区分桶（ws2 从 0 起算，不被 ws1 影响）',
      st.readChain(fakeCfg, 'D:\\ws2').done === 1 && st.readChain(fakeCfg, 'D:\\ws1').done === 0,
      JSON.stringify({ ws1: st.readChain(fakeCfg, 'D:\\ws1').done, ws2: st.readChain(fakeCfg, 'D:\\ws2').done }))

    // 大小写不同的同一个工作区要落到同一个桶（Windows 路径不分大小写）
    st.bumpChain(fakeCfg, 'd:\\WS1', { type: 'auto-done', workspace: 'd:\\WS1' })
    rec('⭐ D-f 大小写不同仍是同一个桶', st.readChain(fakeCfg, 'D:\\ws1').done === 1,
      JSON.stringify(st.readChain(fakeCfg, 'D:\\ws1')))

    // ── 武装标记 ──
    rec('D-g 没武装过 ⇒ getArmed 返回 null', st.getArmed(fakeCfg, 'sess-X') === null)
    st.setArmed(fakeCfg, 'sess-X', { workspace: 'D:\\ws1', handoverWritten: false })
    const a1 = st.getArmed(fakeCfg, 'sess-X')
    rec('D-h 武装后读得回来（跨进程也读得回 —— 这是落盘的意义）',
      Boolean(a1 && a1.workspace === 'D:\\ws1' && a1.handoverWritten === false), JSON.stringify(a1))
    st.setArmed(fakeCfg, 'sess-X', { ...a1, handoverWritten: true })
    rec('D-i 标记"写过交接"也能落盘', st.getArmed(fakeCfg, 'sess-X').handoverWritten === true,
      JSON.stringify(st.getArmed(fakeCfg, 'sess-X')))
    st.clearArmed(fakeCfg, 'sess-X')
    rec('D-j 清掉之后读回 null', st.getArmed(fakeCfg, 'sess-X') === null)

    // ── isHandoverWrite：认"写交接"的判据 ──
    rec('⭐ D-k 认 memory_write + domain=handover',
      isHandoverWrite('memory_write', { domain: 'handover' }) === true)
    rec('⭐ D-l 认带 MCP 前缀的写法（宿主实际给的就是这种）',
      isHandoverWrite('mcp__unified-console-v4__memory_write', { domain: 'handover' }) === true)
    rec('⭐ D-m 不带 domain 的 memory_write **不**当成交接（宁可少算也不多算）',
      isHandoverWrite('memory_write', { text: 'x' }) === false)
    rec('D-n domain=memory 不算交接', isHandoverWrite('memory_write', { domain: 'memory' }) === false)
    rec('D-o pool_write 不算交接（竞争档没有交接这个概念）',
      isHandoverWrite('pool_write', { domain: 'handover' }) === false)
    rec('D-p 空名字不算', isHandoverWrite('', { domain: 'handover' }) === false)
    rec('⭐ D-q 认 Antigravity call_mcp_tool 包装的 memory_write + domain=handover',
      isHandoverWrite('call_mcp_tool', {
        ServerName: 'unified-console_unified_console_v4',
        ToolName: 'memory_write',
        Arguments: { domain: 'handover', text: 'x' },
      }) === true)
    rec('D-r call_mcp_tool 包装的 domain=memory 不算交接',
      isHandoverWrite('call_mcp_tool', {
        ServerName: 'unified-console_unified_console_v4',
        ToolName: 'memory_write',
        Arguments: { domain: 'memory', text: 'x' },
      }) === false)
    rec('D-s call_mcp_tool 包装的其他工具不算交接',
      isHandoverWrite('call_mcp_tool', {
        ServerName: 'unified-console_unified_console_v4',
        ToolName: 'pool_write',
        Arguments: { domain: 'handover', text: 'x' },
      }) === false)
  } finally {
    try { rmSync(tmp, { recursive: true, force: true }) } catch { /* ignore */ }
  }
}

// ─────────── E. 工作区 → project 反查 ───────────
//
// ⚠️ 这一组要查本机 Antigravity 的会话库，必须拿一个**真实存在过**的工作区才有 project 可反查，
//    所以路径从环境变量给：`TEST_KNOWN_WORKSPACE=<某个你确实用过的工作区>`。
//    没设就跳过（C-c / C-d 两条不依赖真实数据，照跑）。
{
  const KNOWN = String(process.env.TEST_KNOWN_WORKSPACE || '')
  if (KNOWN) {
    const p1 = findProjectForWorkspace(KNOWN)
    rec('⭐ C-a 能反查出已知工作区的 project', /^[0-9a-f-]{36}$/.test(p1), p1 || '(空)')
    // 反查的坑：库里存的是 file:///d%3A/...（小写盘符+编码），自己拼 URI 去比会恒 0
    const lower = KNOWN.replace(/^([A-Z]):/, (_, d) => `${d.toLowerCase()}:`)
    const p2 = findProjectForWorkspace(lower)
    rec('⭐ C-b 大小写不同也查得到（Windows 路径不分大小写）', p2 === p1, `${p1} vs ${p2}`)
    const p5 = findProjectForWorkspace(KNOWN)
    rec('C-e 同一个输入永远给同一个答案（不会今天开这边明天开那边）', p5 === p1, `${p1} vs ${p5}`)
  } else {
    console.log('（C-a / C-b / C-e 跳过：设 TEST_KNOWN_WORKSPACE 指向你用过的工作区才会跑）')
  }
  const p3 = findProjectForWorkspace('D:\\这个目录肯定不存在_abc')
  rec('C-c 不存在的目录 ⇒ 空串（找不到就不开，不瞎开）', p3 === '')
  const p4 = findProjectForWorkspace('')
  rec('C-d 空路径 ⇒ 空串', p4 === '')
}

// ─────────── D. 说明：不能离线验的那一跳 ───────────
console.log(`
（说明）"真开一个新会话"这一跳**不在本套里**：它有副作用，一调就在用户界面多一个空壳。
  2026-11-22 已实机验过一次（手工，不计入自动化）：
    agentapi new-conversation + ANTIGRAVITY_PROJECT_ID=311d3943…
    ⇒ 回执 response.newConversation.conversationId = 80e5bd20-2fe3-4e1d-be71-48dd182f8951
    ⇒ 回查会话库：project_id 正是给的那个，workspace_uris 也对
  判据备查：虚构 project ⇒ 被拒 project not found（说明这个变量真生效）；真 project ⇒ 开得出。
`)

const fail = out.filter((x) => !x.ok)
console.log(`${out.length - fail.length}/${out.length} 通过`)
if (fail.length) { console.log('失败：'); for (const f of fail) console.log('  - ' + f.name); process.exitCode = 1 }
