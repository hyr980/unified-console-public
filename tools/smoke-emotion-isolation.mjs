// 情绪按 agent 隔离（2026-11-18，架构 §6「情绪采用各自的状态」）。
//
// ⚠️ 这一套要压的是**隔离本身**，不是"某一刻读得到情绪"：
//    ① 两个人各自上报 ⇒ **各自的状态只变各自己的**（对方一个数字都不许动）
//    ② 读一个没有记录的 agent ⇒ 回空状态，且**不许凭空造出库文件**
//        （否则前端下拉框翻一圈就在磁盘上留下一堆空库，谁也说不清哪来的）
//    ③ 身份：不带身份 ⇒ 400；用 `?agent=` 管别人 ⇒ 要内部凭条（跟 /agent/budget 同一条规矩）
//    ④ 老的 emo2_* 表**不许**再往主库 mem.db 里建 —— 分文件的判据是"主库根本不参与"，
//       只要主库还建了这几张表，就说明有某条路又写回去了
//    ⑤ 两个人各有一条完整链路（round → mood → episodes），互不串线
//
// 跑法：node tools/smoke-emotion-isolation.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync, existsSync } from 'node:fs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const DATA_ROOT = st.dataRoot
const TOKEN = readFileSync(join(DATA_ROOT, 'control', 'internal.token'), 'utf8').trim()

/** 以某个 agent 的身份打后端（模拟插件代报：身份只在头里） */
const asAgent = (id) => ({ 'content-type': 'application/json', 'x-mem3-agent': id })
/** 管理端：带内部凭条 */
const asAdmin = { 'content-type': 'application/json', 'x-console-internal': TOKEN }

async function call(url, { method = 'GET', headers = {}, body } = {}) {
  const r = await fetch(url, {
    method, headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(30000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

const tag = Date.now().toString(36)
const A = `emo-a-${tag}`
const B = `emo-b-${tag}`

/** 造一轮上报体：不用模型也能出数（没模型时成果度退回 0.5、VA 走锚点） */
function roundBody(extra = {}) {
  return {
    steps: 12, toolCalls: 15, toolFails: 0, reasoningChars: 6000,
    // 刻意不给 sessionId：这轮不读会话文件，纯算术，跑得快也不会受真实会话影响
    wallAt: Date.now(),
    ...extra,
  }
}

try {
  // ── 0. 前置：两个人一开始都没记录 ──
  {
    const a0 = await call(`${MEMORY}/emotion2/state?agent=${A}`, { headers: asAdmin })
    const b0 = await call(`${MEMORY}/emotion2/state?agent=${B}`, { headers: asAdmin })
    rec('前置：A 还没有情绪记录（回空状态，不是报错）', a0.status === 200 && a0.body?.empty === true,
      `empty=${a0.body?.empty}`)
    rec('前置：B 也还没有', b0.status === 200 && b0.body?.empty === true, `empty=${b0.body?.empty}`)

    const fa = join(DATA_ROOT, 'memory', 'emotion', `${A}.db`)
    const fb = join(DATA_ROOT, 'memory', 'emotion', `${B}.db`)
    rec('⭐ 读空状态**没有**凭空造出库文件（A）', !existsSync(fa), fa)
    rec('⭐ 读空状态**没有**凭空造出库文件（B）', !existsSync(fb), fb)
  }

  // ── 1. A 上报一轮 ⇒ 只有 A 有数 ──
  {
    const r = await call(`${MEMORY}/emotion2/round`, { method: 'POST', headers: asAgent(A), body: roundBody() })
    rec('A 带自己的身份上报 ⇒ 200', r.status === 200 && r.body?.ok === true,
      `HTTP ${r.status} ok=${r.body?.ok} err=${r.body?.error || ''}`)
    rec('回执明说这轮记在谁账上', r.body?.agentId === A, `agentId=${r.body?.agentId}`)

    const as = await call(`${MEMORY}/emotion2/state?agent=${A}`, { headers: asAdmin })
    const bs = await call(`${MEMORY}/emotion2/state?agent=${B}`, { headers: asAdmin })
    rec('A 现在有情绪状态', as.body?.empty === false, `empty=${as.body?.empty}`)
    rec('⭐ B 仍然空（同一轮上报没串到 B）', bs.body?.empty === true, `empty=${bs.body?.empty}`)
    rec('A 的库文件这时候才出现', existsSync(join(DATA_ROOT, 'memory', 'emotion', `${A}.db`)), '')
  }

  // ── 2. B 上报一轮 ⇒ 各自独立，A 的读数不变 ──
  {
    const beforeA = await call(`${MEMORY}/emotion2/state?agent=${A}`, { headers: asAdmin })
    const r = await call(`${MEMORY}/emotion2/round`, { method: 'POST', headers: asAgent(B), body: roundBody({ steps: 40, toolCalls: 60 }) })
    rec('B 上报 ⇒ 200', r.status === 200 && r.body?.ok === true, `ok=${r.body?.ok}`)
    const afterA = await call(`${MEMORY}/emotion2/state?agent=${A}`, { headers: asAdmin })
    const afterB = await call(`${MEMORY}/emotion2/state?agent=${B}`, { headers: asAdmin })

    // ⭐ 判据落在**每一样读数**上，不只看 empty：抄错库时往往"两边都有数，只是数一样"
    const pick = (s) => JSON.stringify({
      mood: s.mood ? [s.mood.v, s.mood.a, s.mood.label] : null,
      rel: s.relation ? [s.relation.affinity, s.relation.trust] : null,
      labels: (s.labels || []).map((x) => x.en),
      wallAt: s.wallAt ?? null,
    })
    rec('⭐ B 上报后 A 的状态一个字段都没动', pick(beforeA.body) === pick(afterA.body),
      `A: ${pick(afterA.body)}`)
    rec('B 自己确实有数了', afterB.body?.empty === false, `empty=${afterB.body?.empty}`)
    rec('A、B 的 wallAt 不同（各记各的时间）', afterA.body?.wallAt !== afterB.body?.wallAt,
      `A=${afterA.body?.wallAt} B=${afterB.body?.wallAt}`)
  }

  // ── 3. 库文件真的分开了（磁盘判据，不看接口回执）──
  {
    const fa = join(DATA_ROOT, 'memory', 'emotion', `${A}.db`)
    const fb = join(DATA_ROOT, 'memory', 'emotion', `${B}.db`)
    rec('两个 agent 的库是**两个不同文件**', existsSync(fa) && existsSync(fb) && fa !== fb, '')
  }

  // ── 4. 身份：不带身份 ⇒ 拒；?agent= 管别人 ⇒ 要凭条 ──
  {
    const noId = await call(`${MEMORY}/emotion2/round`, {
      method: 'POST', headers: { 'content-type': 'application/json' }, body: roundBody(),
    })
    rec('不带身份上报 ⇒ 400 no-identity（不许默默落到默认 agent）',
      noId.status === 400 && noId.body?.code === 'no-identity',
      `HTTP ${noId.status} code=${noId.body?.code}`)

    const noTok = await call(`${MEMORY}/emotion2/state?agent=${A}`, { headers: { 'content-type': 'application/json' } })
    rec('不带凭条读别人的情绪 ⇒ 403 internal-token-required',
      noTok.status === 403 && noTok.body?.code === 'internal-token-required',
      `HTTP ${noTok.status} code=${noTok.body?.code}`)

    // ⚠️ 这轮拒掉的上报**不许**留下任何痕迹
    const afterNoId = await call(`${MEMORY}/emotion2/state?agent=unclaimed`, { headers: asAdmin })
    rec('被拒的上报没有写进默认 agent 的账', afterNoId.body?.empty === true,
      `unclaimed empty=${afterNoId.body?.empty}`)

    // 带凭条就能看别人（界面用）
    const withTok = await call(`${MEMORY}/emotion2/state?agent=${A}`, { headers: asAdmin })
    rec('带凭条能读指定 agent 的情绪（界面用这条路）', withTok.status === 200 && withTok.body?.ok === true,
      `HTTP ${withTok.status}`)
  }

  // ── 5. 主库 mem.db 里**不许**再出现 emo2_* 表 ──
  //
  // ⚠️ 这条是分文件的硬判据：只要主库还建了这几张表，就说明有某条路又写回主库了
  //    （那种情况下隔离会"看着有效"，直到某天两个人同时上报才暴露）。
  {
    const { DatabaseSync } = await import('node:sqlite')
    const main = new DatabaseSync(join(DATA_ROOT, 'memory', 'mem.db'), { readOnly: true })
    let names = []
    try {
      names = main.prepare("SELECT name FROM sqlite_master WHERE type='table' AND name LIKE 'emo2_%'").all().map((r) => r.name)
    } catch { names = ['(读不到 sqlite_master)'] }
    main.close()
    rec('⭐ 主库 mem.db 里没有 emo2_* 表（情绪完全不落主库）', names.length === 0,
      names.length ? `还在主库：${names.join(',')}` : '干净')
  }

  // ── 6. /emotion2/agents 清单 ──
  {
    const r = await call(`${MEMORY}/emotion2/agents`, { headers: asAdmin })
    const ids = (r.body?.agents || []).map((x) => x.agentId)
    rec('清单里能列出有记录的 agent', r.status === 200 && ids.includes(A) && ids.includes(B),
      `共 ${ids.length} 个，含 A=${ids.includes(A)} B=${ids.includes(B)}`)
    const rowA = (r.body?.agents || []).find((x) => x.agentId === A)
    rec('清单带每个人的条数（前端下拉框直接用）', Number(rowA?.rounds) >= 1,
      `A rounds=${rowA?.rounds} episodes=${rowA?.episodes}`)
  }

  // ── 7. 收尾说明 ──
  //
  // ⚠️ 这里**删不掉**那两个测试库，如实写在这里，别假装清干净了：
  //    库是**后端进程**开着连接写的，Windows 上被占着的文件删不掉（EBUSY/EPERM，
  //    被 catch 一吞就变成"删了但其实没删"，比留着更糟）。
  //    ⇒ 测试侧只能承认这件事。真要清，得有后端侧的"关连接 + 删文件"动作，
  //      而那是**动某人的情绪历史**，属于要人点头的操作，不在这一套里顺手做。
  //    `.dev/data/memory/agents/*.db` 里同样堆着历次测试的假 agent 库，同一种账。
  {
    rec('（说明）测试库留在 .dev 数据根里，后端持连接时删不掉 —— 不是漏跑',
      true, `${A} / ${B}`)
  }
} catch (e) {
  rec('执行中断', false, String((e && e.message) || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
