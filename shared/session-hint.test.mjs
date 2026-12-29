import assert from 'node:assert/strict'
import test from 'node:test'
import { renderSessionHint, withSessionHint } from './session-hint.mjs'

test('无会话 id 时提示为空，原文本不被改动', () => {
  assert.equal(renderSessionHint(''), '')
  assert.equal(renderSessionHint('   '), '')
  assert.equal(renderSessionHint(null), '')
  assert.equal(withSessionHint('', '原文'), '原文')
  assert.equal(withSessionHint(null, '原文'), '原文')
})

test('有会话 id 时追加一行稳定提示，且不会重复追加', () => {
  const first = withSessionHint('sess-1', '原文')
  assert.equal(first, '原文\n\n[Unified Console] 当前会话 ID=sess-1；调 memory_search / memory_get 时把 session 填成这个 ID，调 office_call(send|reply) 时把 sessionId 填成这个 ID。')
  assert.equal(withSessionHint('sess-1', first), first)
  assert.ok(first.includes('sess-1'))
})

test('空文本保持为空（不凭空造出只有提示的段落）', () => {
  assert.equal(withSessionHint('sess-1', ''), '')
})
