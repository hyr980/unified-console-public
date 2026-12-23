import test from 'node:test'
import assert from 'node:assert/strict'
import { mkdtempSync, mkdirSync, writeFileSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { memberRecallEnabled } from './recall-host-settings.mjs'

test('member overrides are independent, live, compatible with absent configuration and fail closed on damage', () => {
  const root = mkdtempSync(join(tmpdir(), 'uc-recall-hosts-'))
  try {
    mkdirSync(join(root, 'memory'))
    const file = join(root, 'memory', 'recall-host-settings.json')
    assert.equal(memberRecallEnabled(root, 'antigravity', true), true)
    assert.equal(memberRecallEnabled(root, 'codex', false), false)
    writeFileSync(file, JSON.stringify({version: 1, members: {antigravity: false, codex: true}}))
    assert.equal(memberRecallEnabled(root, 'antigravity', true), false)
    assert.equal(memberRecallEnabled(root, 'codex', false), true)
    assert.equal(memberRecallEnabled(root, 'fish', true), true)
    writeFileSync(file, JSON.stringify({version: 1, members: {antigravity: true, codex: false}}))
    assert.equal(memberRecallEnabled(root, 'antigravity', false), true)
    assert.equal(memberRecallEnabled(root, 'codex', true), false)
    writeFileSync(file, '{')
    assert.equal(memberRecallEnabled(root, 'antigravity', true), false)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
