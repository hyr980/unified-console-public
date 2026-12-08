// 情绪缓存过期行为的验收（正反都能打红）。
//
// 为什么要单独测：缓存是「空闲后第一轮」才出错的那个余项（#4507），
// 只在真宿主里隔夜才能复现一次，不能靠那种方式验收。
//
// 跑：node host/plugin/lib/mood-store.test.mjs

import assert from 'node:assert/strict'
import { createMoodStore } from './index.js'
import { renderMoodInjection } from '../../../shared/emotion.mjs'

let passed = 0
const fails = []

function check(name, fn) {
  try {
    fn()
    passed += 1
    console.log(`  ok   ${name}`)
  } catch (e) {
    fails.push({ name, error: e })
    console.log(`  FAIL ${name}\n       ${e.message}`)
  }
}

console.log('情绪缓存（createMoodStore）')

const TEN_MIN = 600000

check('DSH projection sees the same mood after the age label changes', () => {
  const render = (ageMinutes, causeZh = 'build fixed') => renderMoodInjection({
    ok: true,
    episodeView: { items: [{ emotion: 'relieved', intensity: 0.52, ageMinutes, causeZh }] },
  })
  const s = createMoodStore()
  s.set(render(2), 120_000)
  const first = s.text
  s.set(render(70), 4_200_000)
  assert.equal(s.text, first)
  s.set(render(70, 'different check fixed'), 4_200_000)
  assert.notEqual(s.text, first)
  s.set(renderMoodInjection({ ok: true, episodeView: { empty: true } }), 4_200_000)
  assert.equal(s.text, '')
})

check('空缓存不算新鲜', () => {
  const s = createMoodStore()
  assert.equal(s.fresh(Date.now(), TEN_MIN), false)
})

check('写入后可读，且未过期时新鲜', () => {
  const s = createMoodStore()
  s.set('当前心境余温：很专注投入', 1_000_000)
  assert.equal(s.text, '当前心境余温：很专注投入')
  assert.equal(s.at, 1_000_000)
  assert.equal(s.fresh(1_000_000 + 60_000, TEN_MIN), true)
})

check('超过 maxAge 判过期（这正是闲置后多注入那次的判据）', () => {
  const s = createMoodStore()
  s.set('当前心境余温：很有成就感', 1_000_000)
  // 隔夜：10 分钟上限，8 小时后必须过期
  assert.equal(s.fresh(1_000_000 + 8 * 3600_000, TEN_MIN), false)
})

check('刚好等于 maxAge 仍算新鲜（边界不多不少）', () => {
  const s = createMoodStore()
  s.set('x', 1_000_000)
  assert.equal(s.fresh(1_000_000 + TEN_MIN, TEN_MIN), true)
  assert.equal(s.fresh(1_000_000 + TEN_MIN + 1, TEN_MIN), false)
})

check('拉取失败传入空串：立刻清空，不保留上一回的心情', () => {
  const s = createMoodStore()
  s.set('当前心境余温：很暖心', 1_000_000)
  s.set('', 1_000_001) // fetchMoodText 拉失败时就是这个
  assert.equal(s.text, '')
  assert.equal(s.at, 0)
  assert.equal(s.fresh(1_000_002, TEN_MIN), false)
})

check('传入非字符串/undefined 同样按失效处理', () => {
  const s = createMoodStore()
  s.set('有内容', 1_000_000)
  s.set(undefined, 1_000_001)
  assert.equal(s.text, '')
  s.set('有内容', 1_000_002)
  s.set(null, 1_000_003)
  assert.equal(s.text, '')
})

check('maxAge 传 0/负数 = 不设上限（兼容老配置，行为等同改造前）', () => {
  const s = createMoodStore()
  s.set('老行为', 1_000_000)
  assert.equal(s.fresh(1_000_000 + 999 * 3600_000, 0), true)
  assert.equal(s.fresh(1_000_000 + 999 * 3600_000, -1), true)
})

check('构造时固定 maxAge 优先于调用参数', () => {
  const s = createMoodStore({ maxAgeMs: 60_000 })
  s.set('固定上限', 1_000_000)
  assert.equal(s.fresh(1_000_000 + 30_000, TEN_MIN), true)
  assert.equal(s.fresh(1_000_000 + 120_000, TEN_MIN), false)
})

check('now 传 0/不传时按过期处理，不误判成新鲜', () => {
  const s = createMoodStore()
  s.set('文本', 1_000_000)
  assert.equal(s.fresh(0, TEN_MIN), false)
  assert.equal(s.fresh(undefined, TEN_MIN), false)
})

console.log('')
if (fails.length) {
  console.log(`失败 ${fails.length} 项 / 通过 ${passed} 项`)
  process.exitCode = 1
} else {
  console.log(`全部通过（${passed} 项）`)
}
