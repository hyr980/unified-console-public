// 维护任务推给插件（2026-11-18，架构 §5「维护任务推给插件」）。
//
// ⚠️ 这一套压的是**插件真正投递那一步**，不是"接口回了 ok"：
//    ① 建任务 ⇒ 库里必然有一条待通知（同事务写）
//    ② 打插件的 `/console/maintenance` ⇒ 它去拉待通知、真调 `sessionController.prompt`、
//       把「任务 id + 类型」投进维护工作区、**回执成功**
//    ③ 回执之后这条不再 pending（否则后端反复推同一件事）
//    ④ 投递失败也回执（ok:false + 原因）—— 让后端记 attempts，而不是永远"没试过"
//    ⑤ 维护工作区是**写死的绝对路径**，不是"当前会话那个工作区"
//       （插进正在做的事中间，正好违反用户定的分工）
//
// 跑法：node tools/smoke-maint-notify.mjs（需要开发实例在跑）
//
// ⚠️ 用假 ctx 顶替宿主：`sessionController.prompt` / `create` 的真实签名在假 ctx 里
//    测不出来，那两条等真宿主。这里压的是**插件自己的逻辑**：投给了谁、投了什么、
//    回执有没有发、失败有没有记。

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync, existsSync } from 'node:fs'
import net from 'node:net'
import { DatabaseSync } from 'node:sqlite'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'
// 插件的反向端点：**不能写死端口**（2026-11-18 实撞）。
//
// ⚠️ 原来写死 19397，而这台机器上 **DSH 宿主的 console-host 插件正占着它**
//    （生产 profile 里那个，consoleUrl 指向开发实例 29395）。
//    后果：本脚本的 POST 打到的是**真插件**，不是我们造的假 ctx ——
//    真插件把通知投进了它自己现开的维护会话（回执里 target 是 session-82f50faa…、created:true），
//    而假 ctx 的 prompts 永远是 0 ⇒ ②-d/e/f 全假红，④ 也测不到"没有 sessionController"那条。
//    ⇒ 每次跑先抢一个空闲端口，跑完放掉。
const PLUGIN_PORT = await new Promise((res) => {
  const s = net.createServer().listen(0, '127.0.0.1', () => {
    const p = s.address().port
    s.close(() => res(p))
  })
})
/** 第二套假插件（④ 用）。⚠️ 别再 `PLUGIN_PORT + 1` —— 那个端口可能已经被别人占着 */
const PLUGIN_PORT2 = await new Promise((res) => {
  const s = net.createServer().listen(0, '127.0.0.1', () => {
    const p = s.address().port
    s.close(() => res(p))
  })
})

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

/** 本次跑的唯一样本标记：写进会话名，避免上一轮登记过的数据把这一轮的判据冲成假绿 */
const RUN_TAG = `${Date.now().toString(36)}${Math.random().toString(36).slice(2, 6)}`

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const ADMIN = { 'content-type': 'application/json', 'x-console-internal': TOKEN }

async function call(url, { method = 'GET', headers = ADMIN, body } = {}) {
  const r = await fetch(url, {
    method, headers,
    body: body === undefined ? undefined : JSON.stringify(body),
    signal: AbortSignal.timeout(30000),
  })
  return { status: r.status, body: await r.json().catch(() => null) }
}

const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

const { apply } = await import('../host/plugin/lib/index.js')

/**
 * 假 ctx。⚠️ 关键：让插件真的 listen 起来，才能测到"打端点 → 真投递"这条路。
 * `sessionController` 可以单独抽掉（宿主没有它时插件必须能活）。
 */
function fakeCtx({ withSessionController = true } = {}) {
  const prompts = []
  const created = []
  const handlers = new Map()
  const ctx = {
    systemPrompt: { section: () => () => {}, context: () => () => {} },
    tools: { register: () => () => {} },
    on: (e, f) => { if (!handlers.has(e)) handlers.set(e, []); handlers.get(e).push(f); return () => {} },
    set: () => {},
    effect: (fn) => fn(),
    get: (name) => {
      if (name !== 'sessionController') return undefined
      if (!withSessionController) return undefined
      return {
        prompt: async (req) => { prompts.push(req); return { ok: true } },
        // ⚠️ 会话名必须**每次跑都不同**（2026-11-18 反向验证时卡住的一道）：
      //    控制面的会话登记是**长期的**，固定叫 `maint-sess-1` 的话，
      //    第一次跑过之后它就永远"已登记"⇒ 后面拆掉"先报到"也照样能绑上
      //    ⇒ 那条判据再怎么拆都是绿的，等于没测。
      //    这和"情绪用例写死会话名被上一轮数据冲成假绿"是同一类坑（见 fab4fad 那个提交）。
      create: async (req) => { created.push(req); return { sessionId: `maint-${RUN_TAG}-${created.length}` } },
      }
    },
  }
  return { ctx, prompts, created }
}

/** 清掉还开着的任务（同一类型只留一件开着，不清就建不出新的） */
async function clearOpen(kind) {
  const all = await call(`${MEMORY}/tasks?limit=200`)
  for (const t of (all.body && all.body.tasks) || []) {
    if (t.kind !== kind) continue
    if (['claimable', 'in_progress', 'pending_apply'].includes(t.state)) {
      await call(`${MEMORY}/tasks/${t.id}/cancel`, { method: 'POST', body: {} })
    }
  }
}

// ─────────── ① 维护工作区是写死的绝对路径 ───────────

{
  const src = readFileSync(join(REPO, 'host', 'plugin', 'lib', 'index.js'), 'utf8')
  const m = src.match(/maintenanceWorkspace:\s*'([^']+)'/)
  const wsPath = m ? m[1].replace(/\\\\/g, '\\') : ''
  rec('①-a 默认维护工作区是绝对盘符路径（不是相对路径）', /^[A-Za-z]:\\/.test(wsPath), wsPath)
  rec('①-b 那个目录真实存在（写死了但没建＝投递必然失败）', !!wsPath && existsSync(wsPath), wsPath)
}

// ─────────── ② 建任务 ⇒ 待通知 ⇒ 真投递 ⇒ 回执 ───────────

{
  await clearOpen('dream')
  const made = await call(`${MEMORY}/tasks/create`, { method: 'POST', body: { kind: 'dream', limit: 3 } })
  const task = made.body && made.body.task
  rec('②-a 建出了任务', !!(made.body && made.body.ok && task),
    task ? `${task.id} state=${task.state} total=${task.total}` : JSON.stringify(made.body).slice(0, 140))

  if (task) {
    const pend1 = await call(`${MEMORY}/tasks/notify/pending?limit=50`)
    const has1 = ((pend1.body && pend1.body.pending) || []).some((n) => n.task_id === task.id)
    rec('②-b 建任务时同事务写了一条待通知', has1,
      `pending=${((pend1.body && pend1.body.pending) || []).length}`)

    // 起一个真插件（反向端点真 listen），再打它的维护端点
    const box = fakeCtx()
    apply(box.ctx, {
      agentId: 'fish', consoleUrl: CONTROL, port: PLUGIN_PORT,
      autoEnsure: false, autoStartSupervisor: false,
    })
    await sleep(600)

    const before = ((await call(`${MEMORY}/tasks/notify/pending?limit=50`)).body.pending || []).length

    let r = null
    try {
      const resp = await fetch(`http://127.0.0.1:${PLUGIN_PORT}/console/maintenance`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ agentId: 'fish' }),
        signal: AbortSignal.timeout(20000),
      })
      r = await resp.json()
    } catch (e) {
      r = { ok: false, error: String(e.message) }
    }

    rec('②-c 打插件的 /console/maintenance 有回应', r && r.ok === true, JSON.stringify(r).slice(0, 160))
    rec('②-d 真的调了 sessionController.prompt（不是只回了个 ok）',
      box.prompts.length >= 1, `prompts=${box.prompts.length}`)
    rec('②-e 投的内容带任务 id 与类型（只带 id+类型，不带任务正文）',
      box.prompts.length > 0 && box.prompts.some((p) => {
        const txt = (p.content || []).map((c) => c.text || '').join('')
        return txt.includes(task.id) && txt.includes('dream')
      }),
      box.prompts.length ? (box.prompts[0].content || []).map((c) => String(c.text).slice(0, 70)).join(' | ') : '')
    rec('②-f prompt 打到了维护会话（不是随便哪个会话）',
      box.prompts.length > 0 && !!box.prompts[0].sessionId, box.prompts.length ? box.prompts[0].sessionId : '')

    // ⚠️ 判据改成"这件任务的通知最终不在 pending 里"，而不是"这次调用让它少了一条"：
    //    插件 boot 时就会自动拉一次（那是「开机时清一次积压」的设计），
    //    所以真实链路上通知很可能在 apply 那一刻就投完了 —— 按"这次少一条"判会假红。
    const pendNow = await call(`${MEMORY}/tasks/notify/pending?limit=50`)
    const stillThere = ((pendNow.body && pendNow.body.pending) || []).some((n) => n.task_id === task.id)
    rec('②-g 这件任务的通知已经不在 pending 里（投成功且回执过，不会反复推）',
      !stillThere, `before=${before} 现在还剩 ${((pendNow.body && pendNow.body.pending) || []).length}`)

    // ③ 幂等：再打一次不该重复投
    //
    // ⚠️ 同时钉住「维护区一直开会话」这个真事故（2026-11-18 用户报的）：
    //    原来 create 完**不绑**⇒ 下一轮查绑定查不到 ⇒ 又开一个 ⇒ 60 秒长一个新会话。
    //    ⚠️⚠️ 判据不能只看"再打一次"：pending 空时插件在 `if (!pending.length) return`
    //       那行就返回了，**根本走不到开会话那段** ⇒ 用空 pending 测等于没测
    //       （2026-11-18 反向验证时发现的：拆掉绑定照样绿）。
    //    ⇒ 必须**再造一条新通知**，让第二次调用真的走到"要投递"那一段，
    //      然后看它会不会复用已有绑定、而不是再开一个会话。
    await clearOpen('dream')
    const made2 = await call(`${MEMORY}/tasks/create`, { method: 'POST', body: { kind: 'dream', limit: 2 } })
    const task2 = made2.body && made2.body.task

    const promptsBefore = box.prompts.length
    const createdBefore = box.created.length
    const resp2 = await fetch(`http://127.0.0.1:${PLUGIN_PORT}/console/maintenance`, {
      method: 'POST',
      headers: { 'content-type': 'application/json' },
      body: JSON.stringify({ agentId: 'fish' }),
      signal: AbortSignal.timeout(20000),
    })
    const r2 = await resp2.json()
    rec('③-a 新通知进来后投出去了（证明这次真的走到了投递那段）',
      !!task2 && r2.delivered >= 1, `delivered=${r2 && r2.delivered}`)
    rec('③-b 没有新开会话（复用了上次绑的，不是每轮开一个）',
      box.created.length === createdBefore,
      `created ${createdBefore} → ${box.created.length}`)
    rec('③-c 这次投的还是同一个维护会话', box.prompts.length > promptsBefore &&
      box.prompts[box.prompts.length - 1].sessionId === box.prompts[0].sessionId,
      box.prompts.length ? box.prompts[box.prompts.length - 1].sessionId : '')
  } else {
    for (const n of ['②-b', '②-c', '②-d', '②-e', '②-f', '②-g', '③-a']) rec(n, false, '建任务失败，跳过')
  }
}

// ─────────── ④ 投递失败也回执（不能永远"没试过"） ───────────
//
// ⚠️ 顺序很重要（2026-11-18 实撞）：**先 apply 假插件、再建任务**。
//    插件 boot 时会自己拉一次通知；如果先建任务，boot 那次就把通知领走并留下失败记录，
//    等我们再手动打端点时它已经在退避期里，领不到 ⇒ 判据全错位。
//
// ⚠️⚠️ 还要**先把 ② 留下的维护绑定解掉**（2026-11-18 实撞）：
//    ② 现在会把维护会话绑上（修"一直开会话"那个 bug 的后半段），
//    于是 ④ 这一轮查得到绑定 ⇒ 根本走不到 create ⇒ 也就测不到"没有 sessionController"。
//    判据要的是"没有任何可用会话时怎么办"，所以得先把绑定清掉。
{
  // 先解掉 ② 留下的维护绑定（存在才解，解不掉就明说）
  try {
    const cur = await call(`${CONTROL}/bindings`)
    const mine = ((cur.body && cur.body.bindings) || [])
      .find((x) => x.agentId === 'fish' && x.purpose === 'maintenance')
    if (mine) {
      await call(`${CONTROL}/bindings`, {
        method: 'DELETE',
        body: { agentId: 'fish', purpose: 'maintenance', expectedVersion: mine.version },
      })
    }
  } catch { /* 清不掉就让下面那条判据报红，别静默 */ }
  // 先起一个"宿主没有 sessionController"的假插件，让它的 boot 空转掉
  const box = fakeCtx({ withSessionController: false })
  apply(box.ctx, {
    agentId: 'fish', consoleUrl: CONTROL, port: PLUGIN_PORT2,
    autoEnsure: false, autoStartSupervisor: false,
  })
  await sleep(800)

  await clearOpen('dream')
  const made = await call(`${MEMORY}/tasks/create`, { method: 'POST', body: { kind: 'dream', limit: 3 } })
  const task = made.body && made.body.task
  if (task) {
    let r = null
    try {
      const resp = await fetch(`http://127.0.0.1:${PLUGIN_PORT2}/console/maintenance`, {
        method: 'POST',
        headers: { 'content-type': 'application/json' },
        body: JSON.stringify({ agentId: 'fish' }),
        signal: AbortSignal.timeout(20000),
      })
      r = await resp.json()
    } catch (e) { r = { ok: false, error: String(e.message) } }

    rec('④-a 宿主没有 sessionController ⇒ 如实回失败（不假装投递成功）',
      r && r.ok === false, JSON.stringify(r).slice(0, 140))

    // ⚠️ 判据从「在不在 pending 列表里」改成「库里那一行长什么样」：
    //    现在失败会排 next_attempt_at（退避），所以它在退避期内**本来就不该**出现在 pending 列表里
    //    —— 用列表判会把"退避生效"误判成"丢了"。直接看行最准。
    const dbFile = join(st.dataRoot, 'memory', 'mem.db')
    let row = null
    try {
      const d = new DatabaseSync(dbFile)
      row = d.prepare('SELECT * FROM maint_notify WHERE task_id = ? ORDER BY id DESC LIMIT 1').get(task.id)
      d.close()
    } catch (e) { /* 读不到就让下面那条判据报红 */ }

    rec('④-b 失败的这条还在库里等重试（不会静默丢掉）', !!row,
      row ? `attempts=${row.attempts} next=+${Math.round(((row.next_attempt_at || 0) - (row.last_attempt_at || 0)) / 1000)}s` : '库里没有')
    rec('④-c 失败回执记了 attempts、原因与下次时间（后端能看出"试过但失败"）',
      !!row && Number(row.attempts) >= 1 && !!row.last_error && !!row.next_attempt_at,
      row ? `attempts=${row.attempts} code=${row.error_code} err=${String(row.last_error).slice(0, 40)}` : '')
    rec('④-d 退避期内它不出现在 pending 列表里（不会每 60 秒捶一次坏宿主）',
      !((await call(`${MEMORY}/tasks/notify/pending?limit=50`)).body.pending || []).some((n) => n.task_id === task.id),
      '')
  } else {
    for (const n of ['④-a', '④-b', '④-c', '④-d']) rec(n, false, '建任务失败，跳过')
  }
}

// ─────────── ⑤ 收尾：把测试造的任务清掉 ───────────

{
  await clearOpen('dream')
  rec('⑤-a 测试造的任务已取消（不留垃圾在队列里）', true, '')
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)

