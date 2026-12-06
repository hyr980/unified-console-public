// /edit 乐观锁：提交时带读到的版本，对不上就拒（2026-11-18，交接第八节第 3 项）。
//
// ⚠️ 这一套压的是「**两个人同时改一条，后到的那个不许把前一个人的改动冲掉**」。
//    没有锁的时候，两条 edit 都回 ok:true，而审计里只有两笔 edit、
//    看不出中间那一版被吃掉了 —— 这种丢失**事后查不出来**，所以只能靠判据当场挡。
//
// 判据落在**磁盘上的正文和版本号**，不落在"接口回了什么"：
//   · 冲突时正文必须**一个字都没变**（不是"回了 409 就算数"）；
//   · 冲突回执里必须带当前版本（否则它只能再发一次 /get，中间还可能又被人改）；
//   · 不带 expectedVersion 的老用法必须照旧能改（别把 CLI 的单发编辑弄坏）。
//
// 跑法：node tools/smoke-edit-lock.mjs（需要开发实例在跑）

import { join, dirname, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import { readFileSync } from 'node:fs'
import { spawn } from 'node:child_process'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const CONTROL = 'http://127.0.0.1:29395'
const MEMORY = 'http://127.0.0.1:29391'

const out = []
function rec(name, ok, detail) { out.push({ name, ok }); console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`) }

/** 统一 MCP 客户端：真起一个 stdio 进程走完握手（跟 real-host-e2e 同一套写法） */
function mcpClient() {
  const child = spawn(process.execPath, [join(REPO, 'control', 'mcp.mjs')], {
    env: {
      ...process.env,
      CONSOLE_PORT: '29395', OFFICE_PORT: '27887', MEM3_PORT: '29391',
      CONSOLE_AGENT_ID: 'lock-test', CONSOLE_LOG_STDOUT: '0',
    },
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
        const { res, rej } = pending.get(m.id); pending.delete(m.id)
        m.error ? rej(new Error(m.error.message)) : res(m.result)
      }
    }
  })
  const rpc = (method, params) => new Promise((res, rej) => {
    const id = nextId++
    pending.set(id, { res, rej })
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n')
    setTimeout(() => { if (pending.has(id)) { pending.delete(id); rej(new Error('超时 ' + method)) } }, 30000)
  })
  return {
    async init() {
      await rpc('initialize', { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'edit-lock', version: '0' } })
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', method: 'notifications/initialized' }) + '\n')
    },
    async call(name, args = {}) {
      const r = await rpc('tools/call', { name, arguments: args })
      const t = (r.content && r.content[0] && r.content[0].text) || ''
      let d; try { d = JSON.parse(t) } catch { d = t }
      return { isError: r.isError === true, data: d }
    },
    close() { child.stdin.end(); setTimeout(() => child.kill(), 300) },
  }
}

const st = await fetch(`${CONTROL}/status`, { signal: AbortSignal.timeout(5000) }).then((r) => r.json())
const TOKEN = readFileSync(join(st.dataRoot, 'control', 'internal.token'), 'utf8').trim()
const H = { 'content-type': 'application/json', 'x-console-internal': TOKEN }

const post = async (url, body) => {
  const r = await fetch(url, { method: 'POST', headers: H, body: JSON.stringify(body), signal: AbortSignal.timeout(20000) })
  return { status: r.status, body: await r.json().catch(() => null) }
}
const save = (b) => post(`${MEMORY}/save`, b)
const edit = (b) => post(`${MEMORY}/edit`, b)
// ⚠️ `/get` 回的是**扁平的条目本身**（顶层就有 id/title/body/version），
//    没有 `item` 那层壳 —— 我第一版按 `r.item.body` 读，全是 undefined，
//    于是「版本 +1」「正文改了」那几条全部误红（判据其实是对的）。
const get = async (id) => {
  const r = await fetch(`${MEMORY}/get?id=${id}`, { signal: AbortSignal.timeout(10000) })
  return r.ok ? r.json() : null
}

const tag = Date.now().toString(36)
const CAT = '4.0验收'

// ⚠️ 正文里带一个**能被认出来的标记**，冲突后用它判"是不是一个字都没动"。
const ORIGINAL = `【乐观锁验收 ${tag}】初始正文：甲乙丙丁。`
const REPLACED = `【乐观锁验收 ${tag}】初始正文：甲乙丙丁（被第一笔改过）。`

try {
  // ── 0. 造一条干净条目 ──
  const s = await save({ title: `锁-${tag}`, category: CAT, createCategory: true, body: ORIGINAL })
  const id = s.body?.id ?? s.body?.item?.id
  rec('前置：造出一条测试条目', !!id && s.status === 200, `id=${id} v=${s.body?.version}`)

  const startV = (await get(id))?.version ?? (s.body?.version ?? 1)

  // ── 1. 带对得上的版本 ⇒ 正常改，版本 +
  {
    const r = await edit({ id, replace: [{ find: '甲乙丙丁。', with: '甲乙丙丁（被第一笔改过）。' }], expectedVersion: startV, by: 'lock-test' })
    rec('版本对得上 ⇒ 改成功', r.status === 200 && r.body?.ok === true,
      `HTTP ${r.status} v=${startV}→${r.body?.version}`)
    const after = await get(id)
    rec('版本号真的 +1 了（不是回显骗人）', Number(after?.version) === startV + 1,
      `库里 v=${after?.version}（期望 ${startV + 1}）`)
    rec('正文真的改成了新的', String(after?.body || '').includes('被第一笔改过'),
      (after?.body || '').slice(0, 40))
  }

  // ── 2. 拿**旧版本**再改 ⇒ 必须拒，且一个字节都不写 ──
  //
  // ⚠️ 这一段是这一套的正题：`startV` 现在已经是过期版本了（库里是 startV+1）。
  //    没有锁的时候它会照样写进去，把第 1 步的结果冲掉。
  {
    const before = await get(id)
    const beforeBody = String(before?.body || '')
    const beforeV = Number(before?.version)

    // 故意用「在第 1 版里存在、在第 2 版里已不存在」的片段去找：
    // 这正是并发下最常见的那种误判 —— 拿旧正文算出的替换去套新正文
    const r = await edit({
      id, replace: [{ find: '甲乙丙丁。', with: '【不该出现】' }],
      expectedVersion: startV, by: 'lock-test',
    })
    rec('拿旧版本改 ⇒ 被拒（HTTP 409）', r.status === 409 && r.body?.ok === false,
      `HTTP ${r.status} code=${r.body?.code}`)
    rec('拒绝理由说清是版本冲突', String(r.body?.error || '').includes('版本冲突'),
      String(r.body?.error || '').slice(0, 90))
    rec('拒绝时带回当前版本（省它一次 /get）', Number(r.body?.current?.version) === beforeV,
      `回执 v=${r.body?.current?.version} 库里 v=${beforeV}`)

    // ⭐ 判据落在磁盘：正文与版本都不能动
    const after = await get(id)
    rec('冲突时正文一个字都没动', String(after?.body || '') === beforeBody,
      after?.body === beforeBody ? '一致' : '被改了')
    rec('冲突时版本号没涨', Number(after?.version) === beforeV,
      `v=${after?.version}（期望仍是 ${beforeV}）`)
    rec('冲突时那个"不该出现"没落进正文', !String(after?.body || '').includes('【不该出现】'),
      String(after?.body || '').slice(0, 40))
  }

  // ── 3. 不带 expectedVersion ⇒ 老行为照旧（CLI 的单发编辑不能被弄坏）──
  {
    const r = await edit({ id, append: `\n## 补（${tag}）\n\n不带版本的一笔。\n`, by: 'lock-test' })
    rec('不带 expectedVersion 仍能改（老用法没坏）', r.status === 200 && r.body?.ok === true,
      `HTTP ${r.status} v=${r.body?.version}`)
    const after = await get(id)
    rec('它的追加真落进去了', String(after?.body || '').includes('不带版本的一笔'),
      (after?.body || '').slice(-30))
  }

  // ── 4. 并发：两笔同时带同一个版本 ⇒ 只能成一笔 ──
  //
  // ⚠️ 判据不能写"两笔里有一笔 409 就行"—— 那在"两笔都 409"时也成立。
  //    要的是**恰好一笔 200、一笔 409**，且版本只涨 1。
  {
    const now = await get(id)
    const v0 = Number(now?.version)
    const [a, b] = await Promise.all([
      edit({ id, append: `\n\n并发 A ${tag}\n`, expectedVersion: v0, by: 'lock-test' }),
      edit({ id, append: `\n\n并发 B ${tag}\n`, expectedVersion: v0, by: 'lock-test' }),
    ])
    const codes = [a.status, b.status].sort((x, y) => x - y)
    rec('两笔同时改 ⇒ 恰好一笔成功、一笔冲突', codes[0] === 200 && codes[1] === 409,
      `状态码 ${a.status} / ${b.status}`)

    const after = await get(id)
    const v1 = Number(after?.version)
    rec('版本只涨了 1（后到的没覆盖成功那笔）', v1 === v0 + 1, `v ${v0}→${v1}`)
    const body = String(after?.body || '')
    const gotA = body.includes(`并发 A ${tag}`)
    const gotB = body.includes(`并发 B ${tag}`)
    rec('正文里只留下成功那一笔', gotA !== gotB,
      `A=${gotA} B=${gotB}`)

    // ⚠️ 并发那一路的冲突是**数据库挡的**（不是开头的预检），很容易漏带 `current` ——
    //    而调用方只会写一个分支，漏带的话它拿到的是 undefined，等于没告诉它该拿哪一版。
    //    ⇒ 判据：预检那一路与并发那一路的回执**形状必须一样**。
    const loser = a.status === 409 ? a : b
    rec('并发冲突的回执也带回当前版本（两条路形状一致）',
      !!loser.body?.current && Number(loser.body.current.version) === v1,
      `current=v${loser.body?.current?.version}（库里 v${v1}）`)
    rec('并发冲突的 code 也是 version-conflict', loser.body?.code === 'version-conflict',
      String(loser.body?.code))
  }

  // ── 5. 版本号给成非数字 ⇒ 400（不许被当成"没给"悄悄放行）──
  //
  // ⚠️ 这条防的是那种最省事却最危险的写法：`if (opts.expectedVersion)` 判真值。
  //    `0`／`''` 会被当成"没给" ⇒ 锁形同虚设。判据得是 `!= null`，非数字就报错。
  {
    const r = await edit({ id, append: '\n\n垃圾版本\n', expectedVersion: 'abc', by: 'lock-test' })
    rec('expectedVersion 是垃圾 ⇒ 400（不是悄悄放行）', r.status === 400 && r.body?.ok === false,
      `HTTP ${r.status} code=${r.body?.code}`)
    const after = await get(id)
    rec('垃圾版本那笔没写进正文', !String(after?.body || '').includes('垃圾版本'))
  }

  // ── 6. 版本 0 也要被当"给了"处理（真值判断会在这里漏）──
  {
    const r = await edit({ id, append: '\n\n版本0\n', expectedVersion: 0, by: 'lock-test' })
    rec('expectedVersion=0 ⇒ 算"给了"并被拒（不是当成没给）', r.status === 409,
      `HTTP ${r.status} code=${r.body?.code}`)
  }

  // ── 7. 交接库里的条目也走同一把锁（跨库那条路）──
  {
    const hs = await save({
      title: `锁-交接-${tag}`, category: CAT, createCategory: true,
      body: `【交接乐观锁 ${tag}】`, domain: 'handover',
    })
    const hid = hs.body?.id ?? hs.body?.item?.id
    rec('前置：交接库里造出一条', !!hid, `id=${hid} v=${hs.body?.version}`)
    const v = Number((await get(hid))?.version ?? 1)
    const ok1 = await edit({ id: hid, append: '\n\n交接第一笔\n', expectedVersion: v, by: 'lock-test' })
    const stale = await edit({ id: hid, append: '\n\n交接该被拒\n', expectedVersion: v, by: 'lock-test' })
    rec('交接条目：对得上能改', ok1.status === 200, `HTTP ${ok1.status}`)
    rec('交接条目：旧版本被拒', stale.status === 409, `HTTP ${stale.status} code=${stale.body?.code}`)
    const after = await get(hid)
    rec('交接条目：被拒那笔没落进去', !String(after?.body || '').includes('交接该被拒'))
  }

  // ── 8. agent 真能用上：走统一 MCP 的 memory_edit（不是直接打 HTTP）──
  //
  // ⚠️ 这一条压的是"锁**接进了 agent 的入口**"，不是"后端有这个能力"。
  //    前面 1–7 全是直接打 HTTP —— 那样验的是后端，验不到 agent 手上有没有这把锁
  //    （`memory_edit` 不存在的时候，前面全过，agent 照样没法带版本改）。
  {
    const mcp = await mcpClient()
    await mcp.init()

    // ① 带对得上的版本 ⇒ 成
    const cur = await get(id)
    const v = Number(cur?.version)
    const okEdit = await mcp.call('memory_edit', { id, append: `\n\nMCP 改的一笔 ${tag}\n`, expectedVersion: v })
    rec('经 MCP 能带版本改（锁接进了 agent 的入口）', okEdit.data?.ok !== false,
      JSON.stringify(okEdit.data).slice(0, 140))
    rec('回执说清这次是带锁的', okEdit.data?.locked === true && Number(okEdit.data?.usedVersion) === v,
      `locked=${okEdit.data?.locked} usedVersion=${okEdit.data?.usedVersion}`)

    // ② 带过期版本 ⇒ 拒，且如实回版本冲突（不是抛成"工具坏了"）
    const stale = await mcp.call('memory_edit', { id, append: `\n\nMCP 该被拒 ${tag}\n`, expectedVersion: v })
    rec('经 MCP 拿旧版本改 ⇒ 回版本冲突', stale.data?.ok === false && stale.data?.code === 'version-conflict',
      `ok=${stale.data?.ok} code=${stale.data?.code}`)
    rec('经 MCP 的冲突也带回当前版本与下一步', !!stale.data?.current && !!stale.data?.hint,
      `current=v${stale.data?.current?.version} hint=${String(stale.data?.hint || '').slice(0, 30)}`)
    const afterM = await get(id)
    rec('经 MCP 被拒那笔没落进正文', !String(afterM?.body || '').includes(`MCP 该被拒 ${tag}`))

    // ③ 不带版本 ⇒ 它自己读一次当前版本，并**明说**这次没锁
    const noV = await mcp.call('memory_edit', { id, append: `\n\nMCP 不带版本 ${tag}\n` })
    rec('不带版本也能改（它自己读了当前版本）', noV.data?.ok !== false,
      `usedVersion=${noV.data?.usedVersion}`)
    rec('回执明说这次没带锁（不许悄悄发生）',
      noV.data?.locked === false && String(noV.data?.note || '').includes('没带 expectedVersion'),
      String(noV.data?.note || '').slice(0, 60))

    mcp.close()
  }

  // ── 9. 收尾：把造出来的条目删掉，别把验收垃圾留给后面 ──
  {
    const del = await post(`${MEMORY}/remove`, { id, confirm: true, by: 'lock-test' })
    rec('（收尾）测试条目已清理', del.status === 200, `HTTP ${del.status}`)
  }
} catch (e) {
  rec('执行中断', false, String(e?.message || e))
}

const bad = out.filter((x) => !x.ok)
console.log(`\n${out.length - bad.length}/${out.length} 通过`)
process.exit(bad.length ? 1 : 0)
