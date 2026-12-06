// 反向验证（变异测试）：证明 `test-wake-split.mjs` 的断言**真的能区分正反**。
//
// ⚠️ 为什么必须做这一步：拆分是"等行为整理"，如果验收只是"跑一遍全绿"，
//    那它证明不了任何东西 —— 把判据删掉它也可能全绿。所以这里主动**制造四个缺陷**，
//    每一个都对应 dot #1217 点名的一条，要求测试**变红**；红了才说明测试咬得住。
//
// 做法：把 backend/office 整份复制到临时目录，在副本里改 bridge.js，再把测试指向副本。
//      **全程不碰工作区文件**（上一次我直接覆写工作区 bridge.js 做基线，虽然恢复了，
//      但那是拿工作树当试验场 —— 这次改成纯副本）。
//
// 跑法：node tools/test-wake-split-mutation.mjs

import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'
import { dirname, resolve, join } from 'node:path'
import { fileURLToPath } from 'node:url'
import { execFileSync } from 'node:child_process'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'wakemut-'))

const out = []
function rec(name, ok, detail) {
  out.push({ name, ok })
  console.log(`${ok ? '✅' : '❌'} ${name}${detail ? '  ' + detail : ''}`)
}

/** 复制一份后端 + 测试，返回"跑一次测试"的函数 */
function makeVariant(tag, mutate) {
  const dir = join(tmp, tag)
  fs.mkdirSync(dir, { recursive: true })
  const srcDir = join(REPO, 'backend', 'office')
  const dstDir = join(dir, 'office')
  fs.mkdirSync(dstDir, { recursive: true })
  for (const f of fs.readdirSync(srcDir)) {
    const p = join(srcDir, f)
    if (fs.statSync(p).isFile()) fs.copyFileSync(p, join(dstDir, f))
  }

  // 测试文件：把"从工作区取 bridge"换成"从副本取"
  let test = fs.readFileSync(join(REPO, 'tools', 'test-wake-split.mjs'), 'utf8')
  test = test.replace(/require\('\.\.\/backend\/office\/([a-z-]+)\.js'\)/g,
    (_m, name) => `require('${join(dstDir, name + '.js').replace(/\\/g, '/')}')`)
  test = test.replace(/require\('\.\.\/backend\/office\/bridge\.js'\)/g,
    `require('${join(dstDir, 'bridge.js').replace(/\\/g, '/')}')`)
  // 去掉基线模式那段（它要跑 git，副本里不需要）
  test = test.replace(/if \(BASELINE\) \{[\s\S]*?\n  \} else \{/, 'if (false) {\n  } else {')
  const testFile = join(dir, 'test.mjs')
  fs.writeFileSync(testFile, test, 'utf8')

  if (mutate) {
    const bridgeFile = join(dstDir, 'bridge.js')
    const before = fs.readFileSync(bridgeFile, 'utf8')
    const after = mutate(before)
    if (after === before) throw new Error(`${tag}: 变异没有生效（模式没匹配上）`)
    fs.writeFileSync(bridgeFile, after, 'utf8')
  }

  return () => {
    // ⚠️ 不能走 `execFileSync(..., {stdio:'pipe'})`：本机沙箱下 Node 用管道捕获子进程输出
    //    会直接 EPERM（AGENTS.md 记过这条边界，我这里实测撞到：输出全空、exit 也是空）。
    //    ⇒ 改成「子进程把结果写文件、父进程读文件」，不经过管道。
    const resFile = join(dir, 'result.json')
    try { fs.rmSync(resFile, { force: true }) } catch (_) { /* ignore */ }
    try {
      execFileSync(process.execPath, [testFile, '--result-file', resFile], { stdio: 'ignore' })
    } catch (_) { /* 退出码 1 是预期内的红，真正结果看文件 */ }
    let o = ''
    try { o = fs.readFileSync(resFile, 'utf8') } catch (_) { o = '' }
    if (process.env.MUT_DEBUG) console.log(`--- ${tag} 结果文件长度 ${o.length} ---`)
    const ok = /"failed":\s*0/.test(o)
    // 把**哪几条红了**也带出来：只验"变红了"不够，要验"红在该红的那条上"
    let failedNames = []
    try {
      const j = JSON.parse(o)
      failedNames = j.items.filter((x) => !x.ok).map((x) => x.name)
    } catch (_) { /* ignore */ }
    return { ok, out: o, failedNames }
  }
}

// ─────────── ⓪ 对照组：未变异的副本必须全绿 ───────────
//
// 没有这一组，下面的"变红"分不清是"变异被抓住了"还是"副本本来就跑不起来"。
{
  const run = makeVariant('control', null)
  const r = run()
  const tail = (r.out.match(/===== .* =====/) || [''])[0]
  rec('⓪ 对照组（未变异副本）⇒ 全绿（否则下面的红分不出是变异还是环境问题）',
    r.ok === true, tail)
}

// ─────────── ① 破坏"确认类不叫" ───────────
// 让 planWake 里的 isConfirmOnly 判据永远为假 ⇒ 收条也会被叫醒。
{
  const run = makeVariant('mut-confirm', (s) => {
    const target = '    if (isConfirmOnly(msg)) {\n      plan.gate = \'confirm-only\';'
    if (!s.includes(target)) throw new Error('变异①没找到锚点')
    return s.replace(target, '    if (false && isConfirmOnly(msg)) {\n      plan.gate = \'confirm-only\';')
  })
  const r = run()
  const hit = r.failedNames.filter((n) => /④-/.test(n))
  rec('⭐⭐ 变异①：让确认类照旧叫醒 ⇒ 测试变红，且红在 ④（确认类不叫）',
    r.ok === false && hit.length >= 2,
    `${hit.length} 条 ④ 红：${hit.map((x) => x.slice(0, 22)).join(' | ')}`)
}

// ─────────── ② 破坏"回声保护" ───────────
{
  const run = makeVariant('mut-echo', (s) => {
    const target = '      if (isEcho(targetId, msg)) {'
    if (!s.includes(target)) throw new Error('变异②没找到锚点')
    return s.replace(target, '      if (false && isEcho(targetId, msg)) {')
  })
  const r = run()
  const hit = r.failedNames.filter((n) => /⑤-a/.test(n))
  rec('⭐⭐ 变异②：去掉回声保护 ⇒ 测试变红，且红在 ⑤-a',
    r.ok === false && hit.length === 1, hit.map((x) => x.slice(0, 24)).join(' | '))
}

// ─────────── ③ 破坏"按目标防重" ───────────
{
  const run = makeVariant('mut-dedup', (s) => {
    const target = '      if (allWoke || alreadyWoke.has(targetId)) {'
    if (!s.includes(target)) throw new Error('变异③没找到锚点')
    return s.replace(target, '      if (false && (allWoke || alreadyWoke.has(targetId))) {')
  })
  const r = run()
  const hit = r.failedNames.filter((n) => /⑥-b/.test(n))
  rec('⭐⭐ 变异③：去掉按目标防重 ⇒ 测试变红，且红在 ⑥-b（重发会被叫第二次）',
    r.ok === false && hit.length === 1, hit.map((x) => x.slice(0, 24)).join(' | '))
}

// ─────────── ④ 破坏"叫不醒不算 delivered" ───────────
// 让推送失败也回"叫醒了"⇒ 回执会说谎。这是最该被咬住的一条。
{
  const run = makeVariant('mut-silent', (s) => {
    const target = '    if (pushed.ok) {'
    if (!s.includes(target)) throw new Error('变异④没找到锚点（pushToPlugin 那段）')
    return s.replace(target, '    if (true) {')
  })
  const r = run()
  const hit = r.failedNames.filter((n) => /⑨-a/.test(n))
  rec('⭐⭐ 变异④：叫不醒也记成 delivered（回执说谎）⇒ 测试变红，且红在 ⑨-a',
    r.ok === false && hit.length === 1, hit.map((x) => x.slice(0, 24)).join(' | '))
}

// ─────────── ⑤ 破坏"Codex 直写失败要退回 HTTP" ───────────
{
  const run = makeVariant('mut-fallback', (s) => {
    // 直写失败就 return（不退回 HTTP）
    const target = "      if (written.ok) {\n        deliveryLog.push({"
    if (!s.includes(target)) throw new Error('变异⑤没找到锚点')
    return s.replace(target, "      if (!written.ok) return { woke: false, silent: { targetId, reason: '直写失败且不退回' } };\n      if (written.ok) {\n        deliveryLog.push({")
  })
  const r = run()
  const hit = r.failedNames.filter((n) => /⑧-c/.test(n))
  rec('⭐⭐ 变异⑤：直写失败不退回 HTTP ⇒ 测试变红，且红在 ⑧-c',
    r.ok === false && hit.length === 1, hit.map((x) => x.slice(0, 24)).join(' | '))
}

const pass = out.filter((x) => x.ok).length
const fail = out.length - pass
console.log(`\n===== ${pass} 通过 / ${fail} 失败 / 共 ${out.length} =====`)
try { fs.rmSync(tmp, { recursive: true, force: true }) } catch (_) { /* ignore */ }
if (fail) process.exit(1)
