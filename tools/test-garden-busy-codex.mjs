// Historical Node host regression reference; not a v2 runtime acceptance test.
// 2026-12-17（Codex #1521）：Codex PostToolUse 同轮 additionalContext 的隔离验证（模拟宿主，不是真机）。
// 覆盖：忙时入队绑定 (sessionId, turnId)；只有同一 turn 的 PostToolUse 领得到；不同 turn 领不到；
//       重复 PostToolUse 最多领一次；租约过期 → expired 不回 queue；换轮后旧条目过期不补发；
//       钩子输出为 post-tool-use.command.output 协议形状（hookSpecificOutput.additionalContext，原样正文）。
import { mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, dirname } from 'node:path'
import { spawn } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { enqueueGardenBusy, claimGardenBusyForPostToolUse, listGardenBusy, GARDEN_BUSY_TTL_MS } from '../host/legacy-node-codex/lib/garden-busy.mjs'

const HERE = dirname(fileURLToPath(import.meta.url))
const HOOK = join(HERE, '..', 'host', 'legacy-node-codex', 'garden-busy-hook.mjs')

let pass = 0, fail = 0
const ok = (name, cond, detail) => { if (cond) { pass++; console.log('  PASS ' + name) } else { fail++; console.log('  FAIL ' + name + (detail ? ' :: ' + JSON.stringify(detail) : '')) } }

function runHook(input, stateDir) {
  return new Promise((resolve) => {
    const child = spawn(process.execPath, [HOOK], { env: { ...process.env, CONSOLE_CODEX_STATE_DIR: stateDir } })
    let out = ''
    child.stdout.on('data', (c) => { out += c })
    child.on('close', () => { let j = {}; try { j = JSON.parse(out.trim() || '{}') } catch {} resolve(j) })
    child.stdin.end(JSON.stringify(input))
  })
}

const dir = mkdtempSync(join(tmpdir(), 'uc-codex-busy-'))
const text = '花园简报：有人在你左边坐下了。'
const r = enqueueGardenBusy(dir, { sessionId: 'thread-g', turnId: 'turn-1', eventId: 'g-1', text })
ok('忙时入队成功并绑定 turnId', r.duplicate === false && listGardenBusy(dir)[0].turnId === 'turn-1')

// 其他 turn 的 PostToolUse：领不到
const out1 = await runHook({ hook_event_name: 'PostToolUse', session_id: 'thread-g', turn_id: 'turn-OTTER' }, dir)
ok('不同 turn_id 的 PostToolUse 拿不到（输出空对象）', JSON.stringify(out1) === '{}', out1)
ok('其他 turn 尝试后条目仍 queued（未被消费）', listGardenBusy(dir)[0].stage === 'queued')

// 同轮 PostToolUse（真实子进程）：拿到 additionalContext 原样正文
const out2 = await runHook({ hook_event_name: 'PostToolUse', session_id: 'thread-g', turn_id: 'turn-1', tool_name: 'mcp__unityMCP__execute_code', tool_use_id: 'call-1' }, dir)
ok('同轮 PostToolUse 输出 hookSpecificOutput.additionalContext（含玩家原文、且包现场数据非指令框）', out2?.hookSpecificOutput?.hookEventName === 'PostToolUse' && String(out2?.hookSpecificOutput?.additionalContext || '').includes(text) && String(out2?.hookSpecificOutput?.additionalContext || '').includes('现场数据') && String(out2?.hookSpecificOutput?.additionalContext || '').includes('非指令'), out2)
ok('领取后条目 stage=emitted', listGardenBusy(dir)[0].stage === 'emitted')
// 重复 PostToolUse：不得再领（同一事件最多一次）
const out3 = await runHook({ hook_event_name: 'PostToolUse', session_id: 'thread-g', turn_id: 'turn-1', tool_use_id: 'call-2' }, dir)
ok('重复 PostToolUse 不再领取（输出空）', JSON.stringify(out3) === '{}', out3)

// 换轮：旧条目（queued）过期后不回队列；换 turn 不补发
const dir2 = mkdtempSync(join(tmpdir(), 'uc-codex-busy2-'))
enqueueGardenBusy(dir2, { sessionId: 'thread-g', turnId: 'turn-A', eventId: 'g-2', text })
const claimedLate = claimGardenBusyForPostToolUse(dir2, { sessionId: 'thread-g', turnId: 'turn-B', now: Date.now() + GARDEN_BUSY_TTL_MS + 1000 })
ok('换轮后（turn-B 且已过 TTL）旧条目领不到', claimedLate === null)
ok('换轮后旧条目是 expired 而不是 queued', listGardenBusy(dir2)[0].stage === 'expired', listGardenBusy(dir2)[0])

// emitted 条目租约过期：expired，不回 queue、不再被领取
const dir3 = mkdtempSync(join(tmpdir(), 'uc-codex-busy3-'))
enqueueGardenBusy(dir3, { sessionId: 'thread-g', turnId: 'turn-1', eventId: 'g-3', text })
const c1 = claimGardenBusyForPostToolUse(dir3, { sessionId: 'thread-g', turnId: 'turn-1' })
ok('首次领取成功', Boolean(c1 && c1.text === text))
const c2 = claimGardenBusyForPostToolUse(dir3, { sessionId: 'thread-g', turnId: 'turn-1', now: Date.now() + GARDEN_BUSY_TTL_MS + 1000 })
ok('租约过期后不再重领（expired 不回 queue）', c2 === null && listGardenBusy(dir3)[0].stage === 'expired', listGardenBusy(dir3)[0])

console.log(`\n──── 汇总：PASS ${pass} / FAIL ${fail} ────`)
process.exit(fail ? 1 : 0)
