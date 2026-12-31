// Historical Node host regression reference; not a v2 runtime acceptance test.
/**
 * Isolated regression tests for all three host offline usage & context reporters:
 *   1. Antigravity (`host/legacy-node-antigravity/lib/usage-reporter.mjs`): protobuf `gen_metadata` + `steps.metadata` Timestamp + cache
 *   2. Codex (`host/legacy-node-codex/lib/usage-reporter.mjs`): rollout `session_meta.id` cross-file dedupe + daily deltas + cache
 *   3. DSH (`host/plugin/lib/usage-reporter.mjs`): RFC 8878 multi-frame zstd splitting + fork `inherited:true` `session/end-seed` cut + 4-field sum + cache
 *   4. Shared HTTP client (`shared/usage-client.mjs`): `/api/usage` & `/api/context` payload shape
 */

import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { DatabaseSync } from 'node:sqlite'
import zlib from 'node:zlib'

import { collectAntigravityUsage, parseGenTotalTokens, parseStepMetadataTimeMs } from '../host/legacy-node-antigravity/lib/usage-reporter.mjs'
import { collectCodexUsage } from '../host/legacy-node-codex/lib/usage-reporter.mjs'
import { collectDshUsage, parseDshSessionBuffer, splitZstdFrames } from '../host/plugin/lib/usage-reporter.mjs'
import { postContextSnapshot, postUsageReport, toLocalIsoDate } from '../shared/usage-client.mjs'

let passed = 0
let failed = 0
async function test(name, fn) {
  try {
    await fn()
    console.log(`  ok   ${name}`)
    passed++
  } catch (err) {
    console.error(`  FAIL ${name}: ${err && err.stack ? err.stack : err}`)
    failed++
  }
}

// ── Minimal protobuf encoder for Antigravity fixture ───────────────────────
function encodeVarint(v) {
  const out = []
  let n = BigInt(v)
  while (n >= 0x80n) {
    out.push(Number((n & 0x7fn) | 0x80n))
    n >>= 7n
  }
  out.push(Number(n))
  return Buffer.from(out)
}
function pbVarint(fn, v) {
  return Buffer.concat([encodeVarint((fn << 3) | 0), encodeVarint(v)])
}
function pbBytes(fn, buf) {
  return Buffer.concat([encodeVarint((fn << 3) | 2), encodeVarint(buf.length), buf])
}

const tmp = mkdtempSync(join(tmpdir(), 'uc-usage-test-'))

try {
  // 1. Antigravity
  await test('Antigravity: protobuf usage.2 + usage.5 + usage.3 + steps.metadata Timestamp + subagent db + cache', () => {
    const dir = join(tmp, 'agy')
    mkdirSync(dir, { recursive: true })
    const day1Sec = Math.floor(new Date(2026, 11, 24, 10, 0, 0).getTime() / 1000)
    const day2Sec = Math.floor(new Date(2026, 11, 25, 14, 0, 0).getTime() / 1000)

    const makeGen = (inp, out, cacheRead) => {
      const usage = Buffer.concat([pbVarint(2, inp), pbVarint(3, out), pbVarint(5, cacheRead)])
      const m1 = pbBytes(4, usage)
      return pbBytes(1, m1)
    }
    const makeMeta = (sec) => pbBytes(1, Buffer.concat([pbVarint(1, sec), pbVarint(2, 500000000)]))

    const db1Path = join(dir, 'main-session.db')
    const db1 = new DatabaseSync(db1Path)
    db1.exec('CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB); CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB);')
    db1.prepare('INSERT INTO gen_metadata VALUES (?, ?)').run(1, makeGen(100, 40, 200))
    db1.prepare('INSERT INTO steps VALUES (?, ?)').run(1, makeMeta(day1Sec))
    db1.prepare('INSERT INTO gen_metadata VALUES (?, ?)').run(2, makeGen(50, 20, 30))
    db1.prepare('INSERT INTO steps VALUES (?, ?)').run(2, makeMeta(day2Sec))
    db1.close()

    const db2Path = join(dir, 'subagent-session.db')
    const db2 = new DatabaseSync(db2Path)
    db2.exec('CREATE TABLE gen_metadata (idx INTEGER PRIMARY KEY, data BLOB); CREATE TABLE steps (idx INTEGER PRIMARY KEY, metadata BLOB);')
    db2.prepare('INSERT INTO gen_metadata VALUES (?, ?)').run(1, makeGen(10, 5, 15))
    db2.prepare('INSERT INTO steps VALUES (?, ?)').run(1, makeMeta(day2Sec))
    db2.close()

    assert.equal(parseGenTotalTokens(makeGen(100, 40, 200)), 340)
    assert.equal(toLocalIsoDate(parseStepMetadataTimeMs(makeMeta(day1Sec))), '2026-12-24')

    const cacheFile = join(tmp, 'agy-cache.json')
    const res1 = collectAntigravityUsage({ conversationsDir: dir, cacheFile, agentId: 'antigravity' })
    assert.equal(res1.totalTokens, 470) // 340 + 100 + 30
    assert.deepEqual(res1.perDay, [
      { date: '2026-12-24', tokens: 340 },
      { date: '2026-12-25', tokens: 130 },
    ])

    // Second run hits cache identically
    const res2 = collectAntigravityUsage({ conversationsDir: dir, cacheFile, agentId: 'antigravity' })
    assert.deepEqual(res2, res1)
  })

  // 2. Codex
  await test('Codex: cross-file session_id dedupe max + per-day delta + archived_sessions + cache', () => {
    const home = join(tmp, 'codex')
    mkdirSync(join(home, 'sessions', '2026', '12'), { recursive: true })
    mkdirSync(join(home, 'archived_sessions'), { recursive: true })

    const tDay1 = new Date(2026, 11, 24, 9, 0, 0).toISOString()
    const tDay2 = new Date(2026, 11, 25, 11, 0, 0).toISOString()

    // Session A spans two rollout files (resumed across days)
    writeFileSync(
      join(home, 'archived_sessions', 'rollout-a-part1.jsonl'),
      [
        JSON.stringify({ type: 'session_meta', payload: { id: 'sess-A' } }),
        JSON.stringify({ timestamp: tDay1, payload: { type: 'token_count', info: { total_token_usage: { total_tokens: 1000 } } } }),
      ].join('\n') + '\n',
    )
    writeFileSync(
      join(home, 'sessions', '2026', '12', 'rollout-a-part2.jsonl'),
      [
        JSON.stringify({ type: 'session_meta', payload: { id: 'sess-A' } }),
        JSON.stringify({ timestamp: tDay1, payload: { type: 'token_count', info: { total_token_usage: { total_tokens: 1000 } } } }),
        JSON.stringify({ timestamp: tDay2, payload: { type: 'token_count', info: { total_token_usage: { total_tokens: 1600 } } } }),
      ].join('\n') + '\n',
    )
    // Independent subagent rollout Session B (zstd-compressed .jsonl.zst)
    const subBText = [
      JSON.stringify({ type: 'session_meta', payload: { id: 'sess-B' } }),
      JSON.stringify({ timestamp: tDay2, payload: { type: 'token_count', info: { total_token_usage: { total_tokens: 250 } } } }),
    ].join('\n') + '\n'
    writeFileSync(
      join(home, 'sessions', '2026', '12', 'rollout-b.jsonl.zst'),
      zlib.zstdCompressSync(Buffer.from(subBText, 'utf8')),
    )

    const cacheFile = join(tmp, 'codex-cache.json')
    const res1 = collectCodexUsage({ codexHome: home, cacheFile, agentId: 'codex' })
    // Total: max(sess-A)=1600 + max(sess-B)=250 = 1850 (NOT 1000+1600+250)
    assert.equal(res1.totalTokens, 1850)
    // Per-day: day1=1000, day2=(1600-1000)+250=850
    assert.deepEqual(res1.perDay, [
      { date: '2026-12-24', tokens: 1000 },
      { date: '2026-12-25', tokens: 850 },
    ])

    const res2 = collectCodexUsage({ codexHome: home, cacheFile, agentId: 'codex' })
    assert.deepEqual(res2, res1)
  })

  // 3. DSH
  await test('DSH: RFC 8878 multi-frame zstd + fork inherited end-seed cut + 4-field sum + subagent', () => {
    const sessionsRoot = join(tmp, 'dsh-sessions')
    const s1Dir = join(sessionsRoot, 'ws1', 'sess-forked')
    const s2Dir = join(sessionsRoot, 'ws1', 'sess-subagent')
    mkdirSync(s1Dir, { recursive: true })
    mkdirSync(s2Dir, { recursive: true })

    const tDay1 = new Date(2026, 11, 24, 15, 0, 0).getTime()
    const tDay2 = new Date(2026, 11, 25, 16, 0, 0).getTime()

    // Frame 1: inherited history (seq <= 10) + end-seed(inherited:true, seq=10)
    const frame1Text = [
      JSON.stringify({
        seq: 5,
        time: tDay1,
        type: 'assistant/message',
        data: { usage: { input: 9999, output: 9999, cacheRead: 0, cacheWrite: 0 } },
      }),
      JSON.stringify({ seq: 10, time: tDay1, type: 'session/end-seed', data: { inherited: true } }),
    ].join('\n') + '\n'

    // Frame 2: real post-fork assistant/message (missing totalTokens, has reasoningTokens which must NOT be added) + compaction/summary
    const frame2Text = [
      JSON.stringify({
        seq: 11,
        time: tDay1,
        type: 'assistant/message',
        data: { usage: { input: 100, output: 50, cacheRead: 200, cacheWrite: 25, reasoningTokens: 777 } },
      }),
      JSON.stringify({
        seq: 12,
        time: tDay2,
        type: 'compaction/summary',
        data: { usage: { input: 40, output: 10, cacheRead: 0, cacheWrite: 5 } },
      }),
    ].join('\n') + '\n'

    const z1 = zlib.zstdCompressSync(Buffer.from(frame1Text, 'utf8'))
    const z2 = zlib.zstdCompressSync(Buffer.from(frame2Text, 'utf8'))
    const combined = Buffer.concat([z1, z2])
    assert.equal(splitZstdFrames(combined).length, 2)

    const parsed1 = parseDshSessionBuffer(combined, tDay2)
    // Only seq > 10 counted: (100+50+200+25=375) + (40+10+0+5=55) = 430
    assert.equal(parsed1.totalTokens, 430)

    writeFileSync(join(s1Dir, 'session.v4.jsonl.zstd'), combined)

    // Subagent session
    const subText = JSON.stringify({
      seq: 1,
      time: tDay2,
      type: 'assistant/message',
      data: { usage: { input: 10, output: 10, cacheRead: 0, cacheWrite: 0 } },
    }) + '\n'
    writeFileSync(join(s2Dir, 'session.v4.jsonl.zstd'), zlib.zstdCompressSync(Buffer.from(subText, 'utf8')))

    const cacheFile = join(tmp, 'dsh-cache.json')
    const res1 = collectDshUsage({ sessionsRoot, cacheFile, agentId: 'fish' })
    assert.equal(res1.totalTokens, 450) // 430 + 20
    assert.deepEqual(res1.perDay, [
      { date: '2026-12-24', tokens: 375 },
      { date: '2026-12-25', tokens: 75 },
    ])

    const res2 = collectDshUsage({ sessionsRoot, cacheFile, agentId: 'fish' })
    assert.deepEqual(res2, res1)
  })

  // 4. Shared HTTP reporter payload check
  await test('Shared HTTP client posts slim usage & context snapshot payloads', async () => {
    const calls = []
    const mockFetch = async (url, init) => {
      calls.push({ url, body: JSON.parse(init.body) })
      return { ok: true, status: 200 }
    }
    const r1 = await postUsageReport('http://127.0.0.1:8787', {
      agentId: 'antigravity',
      totalTokens: 1234,
      perDay: [{ date: '2026-12-25', tokens: 1234 }],
    }, { fetchImpl: mockFetch })
    assert.equal(r1.ok, true)
    assert.equal(calls[0].url, 'http://127.0.0.1:8787/api/usage')
    assert.equal(calls[0].body.totalTokens, 1234)

    const r2 = await postContextSnapshot('http://127.0.0.1:8787', {
      sessionId: 'sess-1',
      agentId: 'antigravity',
      used: 42000,
      window: 100000,
    }, { fetchImpl: mockFetch })
    assert.equal(r2.ok, true)
    assert.equal(calls[1].url, 'http://127.0.0.1:8787/api/context')
    assert.equal(calls[1].body.ratio, 0.42)
  })
} finally {
  rmSync(tmp, { recursive: true, force: true })
}

console.log(`\n${passed} passed, ${failed} failed`)
if (failed > 0) process.exit(1)
