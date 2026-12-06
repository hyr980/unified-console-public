// Codex 的统一 MCP 入口（2026-11-20）
//
// 压的是「codex 那张卡为什么没有 model」这件事修好之后**不会再坏**：
//   A. 经 entry 拉起 ⇒ 控制面磁盘上的 model 被补上
//   B. ⭐ 反向：裸 mcp.mjs（改动前的形态）⇒ model 保持空 —— 证明补上的是 entry 那一层
//   C. ⭐ entry 不许把工具表搞坏（他原本能用的 7 个必须一个不少、一个不多）
//   D. model 的真值来自 codex 自己的 config.toml（不写死）
//   E. 读不到 toml ⇒ 空串，不抛（这只是顺带补一格元数据，不许拦住启动）
//   F. config.json 里显式写 model ⇒ 压过自动探到的（联调要能锁死）
//
// ⚠️ 判据一律落在**磁盘上的 agents.json**，不看任何回执 ——
//    `4.0` 踩过太多次"HTTP 200 但其实没写进去"。
//
// ⚠️ 这一套**只能对着日用环境跑**（2026-12-05，hajimi 经 dot 定「日用环境必须显式选择」）：
//    它的判据是"控制面**磁盘上** codex 那张卡的 model 被补上了"，而那张卡就在
//    `<数据根>/control/agents.json` —— 隔离实例里的 agents.json 是另一份空文件，
//    照抄一遍等于验了个影子（真卡坏没坏还是不知道）。
//    ⇒ 两条规矩：
//      ① 必须显式 `CONSOLE_TEST_TARGET=live`，否则**直接跳过**并说明怎么跑（不静默、不报红）；
//      ② 跑起来会在 stderr 打醒目警告。
//
// ⚠️⚠️ 关于"那个 POST 写操作必须格外小心"（这一条是这次审查的重点）：
//    原实现里有一段**假的备份/还原** ——
//      ```js
//      const backup = …agents.codex…
//      process.on('exit', () => {
//        const j = JSON.parse(readFileSync(AGENTS_JSON))   // ① 重新读盘
//        if (j?.agents?.codex) j.agents.codex.model = backup.model ?? ''
//        // ② 改完**没有写回磁盘** ③ 还原的是 model 一格，不是整张卡
//      })
//      ```
//    也就是说：它只改了内存里那个对象，**一个字节都没写回**；而且即使写了，
//    `model` 之外被 `upsertAgent` 动过的 `lastSeenAt` 也还原不了。
//    真正把卡救回来的是后面那句 `await probe(ENTRY)`（重新报到一次，把真值补回去）——
//    但那一步**只在 A/B 组走完时才会执行**：任何一处抛错/超时/Ctrl-C，
//    生产那张卡就**停在 model:''**。
//    ⇒ 现在改成：真正备份整张卡 → 真正写回磁盘（原子写）→
//      并且挂在 `exit` 与 `uncaughtException`/`SIGINT` 上，**任何路径都还原**。

import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, writeFileSync, readFileSync, renameSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath, pathToFileURL } from 'node:url'
import { resolveTestTarget, assertTestTarget, TARGET_ENV, MODE_LIVE } from '../shared/test-ports.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const ENTRY = join(REPO, 'host', 'codex', 'mcp-entry.mjs')
const BARE = join(REPO, 'control', 'mcp.mjs')
const NODE = process.execPath

const TARGET = resolveTestTarget({ env: process.env, repoRoot: REPO })

// ── 守卫①：本套必须 live（判据在真实 agents.json 上）──
if (TARGET.mode !== MODE_LIVE) {
  console.log('⏭  跳过：本套验的是**日用环境那张 codex 卡**（磁盘上 agents.json 的 model 字段）。')
  console.log('   隔离实例里那份 agents.json 是另起的空文件，在那上面验等于验了个影子。')
  console.log(`   要跑就跑：${TARGET_ENV}=${MODE_LIVE} node tools/test-codex-mcp-entry.mjs`)
  console.log('   ⚠️ 那会读写日用环境的 control/agents.json（只动 codex 一张卡，跑完还原）。')
  process.exit(0)
}
// ── 守卫②：live 档打警告（不退出 —— 是显式选的）──
assertTestTarget(TARGET)

const CONTROL = `http://127.0.0.1:${TARGET.ports.CONSOLE_PORT}`
const AGENTS_JSON = join(TARGET.dataRoot, 'control', 'agents.json')

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

const { loadConfig } = await import(pathToFileURL(join(REPO, 'host', 'codex', 'lib', 'codex-config.mjs')).href)

/** 读磁盘上 codex 那张卡的 model（判据只认这个） */
function diskModel() {
  try {
    const j = JSON.parse(readFileSync(AGENTS_JSON, 'utf8'))
    const m = j?.agents?.codex?.model
    return typeof m === 'string' ? m : null
  } catch { return null }
}

/** 把 codex 的 model 强制清空（用控制面自己的接口，保证与它内存一致） */
async function clearModel() {
  const r = await fetch(`${CONTROL}/agents`, {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ id: 'codex', nick: 'Codex', model: '' }),
    signal: AbortSignal.timeout(5000),
  })
  if (!r.ok) throw new Error(`控制面拒绝清空：HTTP ${r.status}`)
}

/** 起一个 MCP 客户端，握手 + tools/list，返回 {tools} */
function probe(file, extraEnv = {}, timeoutMs = 8000) {
  return new Promise((done) => {
    let buf = ''
    let settled = false
    const finish = () => {
      if (settled) return
      settled = true
      try { child.kill() } catch { /* ignore */ }
      done(buf)
    }
    const child = spawn(NODE, [file], {
      cwd: REPO,
      stdio: ['pipe', 'pipe', 'ignore'],
      env: {
        ...process.env,
        CONSOLE_AGENT_ID: 'codex',
        // ⚠️ 2026-12-05：端口与数据根从 TARGET 取（原来写死生产 19395/8787/19391 + 仓库 data/）
        ...TARGET.spawnEnv,
        ...extraEnv,
      },
    })
    child.stdout.on('data', (d) => {
      buf += d.toString()
      if (buf.includes('"id":2')) setTimeout(finish, 300)
    })
    child.on('error', finish)
    const send = (o) => { try { child.stdin.write(JSON.stringify(o) + '\n') } catch { /* ignore */ } }
    send({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'probe', version: '0' } } })
    send({ jsonrpc: '2.0', method: 'notifications/initialized' })
    send({ jsonrpc: '2.0', id: 2, method: 'tools/list', params: {} })
    setTimeout(finish, timeoutMs)
  })
}

function toolNamesOf(raw) {
  for (const line of raw.split('\n').filter(Boolean)) {
    try {
      const m = JSON.parse(line)
      if (m.id === 2 && m.result && Array.isArray(m.result.tools)) return m.result.tools.map((t) => t.name).sort()
    } catch { /* 不是 JSON 就跳过 */ }
  }
  return null
}

// ── 前置：控制面在不在 ──────────────────────────────────────
let controlUp = false
try {
  // ⚠️ `/status` 只收 **GET**（POST 回 404）。我第一版写成 POST，
  //    结果 A/B 两组被静默跳过、整跑还报 9/9 全绿 —— 那种"跳过了却显示通过"
  //    正是这套测试要防的事，所以判据必须真的走通一次。
  const r = await fetch(`${CONTROL}/status`, { method: 'GET', signal: AbortSignal.timeout(3000) })
  controlUp = r.ok
} catch { controlUp = false }

if (!controlUp) {
  // ⚠️ 不许"跳过了还算通过"。A/B 是这套的核心判据，控制面不在就等于**没验**，
  //    必须让它红 —— 否则又是一条永远绿的假验收（4.0 吃过这个亏）。
  rec(`A/B 前置：控制面 ${TARGET.ports.CONSOLE_PORT} 可达（不可达 ⇒ 这两组根本没验，不许算过）`, false,
    '控制面没起来：先起托管（node tools/hostproof.mjs 或桌面端）再跑本套')
  console.log('⚠️ 控制面不通，A/B 两组跳过 —— D/E/F 的通过**不能代表 model 那条路验过了**。')
} else {
  // ── 真正备份整张卡，并且**真写回磁盘**（2026-12-05 修）──
  //
  // ⚠️⚠️ 原实现是假的：`process.on('exit')` 里重新读盘、改内存里的对象、**没有写回**。
  //    ⇒ 一旦 A/B 中途抛错/超时/被 Ctrl-C，那张卡就停在 `model:''`（生产上看得见）。
  //    真正救回来的是后面那句 `await probe(ENTRY)`，而它在那条路径上根本不会执行。
  //    ⇒ 现在：整卡深拷贝备份 + 原子写回 + 挂在所有退出路径上。
  //    ⚠️ 只碰 `agents.codex` 这一格；别人的卡、别的字段（hosts/firstSeenAt…）一个字节不动，
  //       因为写回的是**当时读到的整张 card**。
  const backupRaw = (() => { try { return readFileSync(AGENTS_JSON, 'utf8') } catch { return null } })()
  const backupCard = (() => {
    try { return JSON.parse(backupRaw).agents?.codex || null } catch { return null }
  })()

  /**
   * 把 codex 那张卡写回备份时的样子。
   *
   * ⚠️ 用「临时文件 → rename」的原子写（同 `shared/store.mjs` 的 `writeJsonAtomic`）：
   *    直接覆写有断电半份 JSON 的风险，那会让控制面下次启动读不出全部 agent。
   * ⚠️ 还原 `model` 之外，还要把 `lastSeenAt` 这类被 `upsertAgent` 顺手刷过的格子也还原 ——
   *    所以整卡替换，不逐格挑。
   * @returns {{ok:boolean, reason?:string}}
   */
  function restoreCard() {
    if (!backupCard) return { ok: false, reason: '没有备份（读不到 agents.json），不做还原' }
    try {
      const cur = JSON.parse(readFileSync(AGENTS_JSON, 'utf8'))
      if (!cur || typeof cur !== 'object') return { ok: false, reason: 'agents.json 形状不对，不敢写' }
      const agents = (cur.agents && typeof cur.agents === 'object' && !Array.isArray(cur.agents)) ? cur.agents : {}
      agents.codex = backupCard
      cur.agents = agents
      const tmp = `${AGENTS_JSON}.tmp-${process.pid}-${Date.now()}`
      writeFileSync(tmp, JSON.stringify(cur, null, 2) + '\n', 'utf8')
      renameSync(tmp, AGENTS_JSON)
      return { ok: true }
    } catch (e) {
      return { ok: false, reason: String((e && e.message) || e) }
    }
  }

  let restored = false
  const restoreOnce = () => {
    if (restored) return { ok: true }
    restored = true
    const r = restoreCard()
    if (!r.ok) process.stderr.write(`[test-codex-mcp-entry] 还原 codex 卡失败：${r.reason}\n`)
    return r
  }
  // ⚠️ 四条退出路径都挂上：正常结束、抛错、Ctrl-C、以及 uncaughtException。
  process.on('exit', restoreOnce)
  for (const sig of ['SIGINT', 'SIGTERM']) {
    process.on(sig, () => { restoreOnce(); process.exit(sig === 'SIGINT' ? 130 : 143) })
  }
  process.on('uncaughtException', (e) => {
    process.stderr.write(`[test-codex-mcp-entry] 未捕获异常，先还原再看：${String(e && e.message || e)}\n`)
    restoreOnce()
    process.exit(1)
  })

  // ── A. 经 entry ⇒ model 被补上 ──────────────────────────
  try {
    await clearModel()
    rec('A-a 起点：model 确实是空的（否则下面测的可能是旧值）', diskModel() === '', `model=${JSON.stringify(diskModel())}`)

    await probe(ENTRY)
    const afterEntry = diskModel()
    rec('⭐ A-b 经 entry 拉起 ⇒ 磁盘上 model 被补成真值', afterEntry === 'gpt-6.2-sol', `model=${JSON.stringify(afterEntry)}`)

    // ── B. 反向：裸 mcp.mjs 不补 ──────────────────────────
    await clearModel()
    await probe(BARE)
    const afterBare = diskModel()
    rec('⭐⭐ B-a 反向：裸 mcp.mjs（改动前的形态）⇒ model 仍是空', afterBare === '',
      `model=${JSON.stringify(afterBare)}`)

    // ⚠️ B-b 原来的判据是 `diskModel() === ''`，跟 B-a **一模一样** ——
    //    那样拆掉 entry 的报到它照样绿，等于没压任何东西（反向验证当场抓到）。
    //    真正的对照是"两次结果不同"：经 entry 得到了真值，裸跑没得到。
    rec('⭐ B-b 两次结果**真的不一样**（才说明差别来自 entry 那一层，不是环境巧合）',
      afterEntry === 'gpt-6.2-sol' && afterBare === '' && afterEntry !== afterBare,
      `经entry=${JSON.stringify(afterEntry)} 裸跑=${JSON.stringify(afterBare)}`)

    // 恢复正常形态：走 entry 报到一次，把真值补回去
    await probe(ENTRY)
    rec('A-c 收尾：model 已恢复成真值（不把生产卡留成空串）', diskModel() === 'gpt-6.2-sol', `model=${JSON.stringify(diskModel())}`)
  } catch (e) {
    rec('A/B 组跑完', false, String(e?.message || e))
  } finally {
    // ⚠️ 无论上面走成什么样，最后都按备份整卡还原一次（比"补个真值"更彻底：
    //    连 lastSeenAt 这些被顺手刷过的格子也回原样）。
    //    ⚠️ 判据落在**磁盘**上：写回之后再读一次确认 model 跟备份一致。
    const r = restoreOnce()
    rec('⭐ A-d 收尾：codex 那张卡已按备份**写回磁盘**（任何退出路径都不留改动）',
      r.ok && diskModel() === (backupCard ? (backupCard.model ?? null) : null),
      r.ok ? `磁盘 model=${JSON.stringify(diskModel())}／备份=${JSON.stringify(backupCard?.model)}` : r.reason)
  }
}

// ── C. entry 不许改工具表 ────────────────────────────────
{
  const viaEntry = toolNamesOf(await probe(ENTRY))
  const viaBare = toolNamesOf(await probe(BARE))
  rec('C-a 经 entry 拿得到工具表', Array.isArray(viaEntry) && viaEntry.length > 0, `${viaEntry ? viaEntry.length : 0} 个`)
  rec('⭐ A-c/C-b entry 与裸 mcp 的工具表**完全一致**（改启动方式不许弄丢工具）',
    JSON.stringify(viaEntry) === JSON.stringify(viaBare),
    `entry=${JSON.stringify(viaEntry)} bare=${JSON.stringify(viaBare)}`)
  // 常驻六个必须都在（README「新会话先读这里」第 1~4 步全靠它们）
  const CORE = ['now', 'console_status', 'console_whoami', 'memory_search', 'memory_get', 'memory_write']
  const missing = CORE.filter((n) => !(viaEntry || []).includes(n))
  rec('C-c 六个常驻工具一个不少', missing.length === 0, missing.length ? `缺 ${missing.join(',')}` : '全在')
}

// ── D/E/F. model 从哪来（纯函数，不碰网络）─────────────────
{
  const tmp = mkdtempSync(join(tmpdir(), 'codex-toml-'))

  // D. 真值来自 toml
  const cfg = loadConfig()
  rec('D-a model 来自 codex 自己的 config.toml', cfg.model === 'gpt-6.2-sol', `model=${JSON.stringify(cfg.model)}`)

  // D-b. 换一个模型名 ⇒ 跟着变（证明不是写死的）
  const altHome = mkdtempSync(join(tmpdir(), 'codex-alt-'))
  writeFileSync(join(altHome, 'config.toml'), 'model = "alt-model-xyz"\n\n[section]\nmodel = "should-not-win"\n', 'utf8')
  const cfgAlt = loadConfig({ codexHome: altHome }, {})
  rec('⭐ D-b 换 toml 里的模型名 ⇒ 读出来跟着变（不是写死的）', cfgAlt.model === 'alt-model-xyz',
    `model=${JSON.stringify(cfgAlt.model)}`)

  // D-c. [section] 之后的 model 不许盖过顶层的
  rec('⭐ D-c 只认第一个 [section] 之前的 model（段落里的不算全局默认）',
    cfgAlt.model !== 'should-not-win', `model=${JSON.stringify(cfgAlt.model)}`)

  // E. 读不到 ⇒ 空串不抛
  let threw = false
  let m = null
  try { m = loadConfig({ codexHome: join(tmp, '__no_such__') }, {}).model } catch { threw = true }
  rec('E-a codexHome 指到不存在的目录 ⇒ 空串且不抛', threw === false && m === '', `model=${JSON.stringify(m)} threw=${threw}`)

  // E-b. toml 是坏内容也不抛
  writeFileSync(join(tmp, 'config.toml'), '== not toml at all ==\n\x00\x01', 'utf8')
  let threw2 = false
  try { loadConfig({ codexHome: tmp }, {}) } catch { threw2 = true }
  rec('E-b config.toml 内容是垃圾 ⇒ 不抛', threw2 === false)

  // F. config.json 显式写 ⇒ 压过自动探到的
  const cfgLock = loadConfig({ model: 'locked-model-x' })
  rec('F-a config.json 显式写 model ⇒ 压过 toml 探到的', cfgLock.model === 'locked-model-x',
    `model=${JSON.stringify(cfgLock.model)}`)

  rmSync(tmp, { recursive: true, force: true })
  rmSync(altHome, { recursive: true, force: true })
}

const pass = out.filter((x) => x.ok).length
console.log(`\n===== ${pass} 通过 / ${out.length - pass} 失败 / 共 ${out.length} =====`)
process.exit(pass === out.length ? 0 : 1)
