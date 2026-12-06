/**
 * 验收：绑定的 host / workspace 不许"改一个清另一个"。
 *
 * 背景（2026-11-22 的真事故）：
 *   `setBinding` 原来写的是 `host: host || ''`、`workspace: workspace || ''` ——
 *   没传的字段会被覆盖成空串。于是两个入口互相踩：
 *     · `console_bind_session` 的 schema 里没有 host ⇒ 一绑就把 host 清空 ⇒ 办公室推不出唤醒
 *     · 插件 `console_bind_current` 不传 workspace ⇒ 一绑就把工作区清空
 *   我当时只能绕过工具、直接 POST 后端才把两个字段同时写进去。
 *
 * 判据（能区分正反答案）：
 *   ① 只传 workspace ⇒ host 必须保留原值
 *   ② 只传 host      ⇒ workspace 必须保留原值
 *   ③ 两个都传      ⇒ 两个都是新值
 *   ④ 显式传 null    ⇒ 该字段清空（要能主动清，否则没法解绑地址）
 *   ⑤ 第一次绑定（无原值）只传一个 ⇒ 另一个是 ''，不能报错
 *
 * 反向验证：把 store.mjs 的 keep() 换回 `v || ''`，①②必须变红。
 *
 * 跑法：node test-bind-keep-fields.mjs
 */
import { setBinding, loadBindings, FILES } from '../shared/store.mjs'
import { writeFileSync, existsSync, copyFileSync, rmSync } from 'node:fs'

const A = 'bindkeep-test'
let pass = 0, fail = 0
const rec = (name, ok, extra) => {
  if (ok) { pass++; console.log(`✅ ${name}${extra ? '  ' + extra : ''}`) }
  else { fail++; console.log(`❌ ${name}${extra ? '  ' + extra : ''}`) }
}

// 备份真实 bindings.json，跑完还原 —— 这个验收不能污染生产绑定
const bak = FILES.bindings + '.testbak'
const had = existsSync(FILES.bindings)
if (had) copyFileSync(FILES.bindings, bak)
try {
  // 清场：先删掉本测试 agent 的历史
  const clean = () => {
    const list = loadBindings().filter((b) => b.agentId !== A)
    writeFileSync(FILES.bindings, JSON.stringify({ savedAt: new Date().toISOString(), bindings: list }, null, 2))
  }
  clean()

  // ── ① 先建立一条两个字段都有值的绑定 ──
  const b0 = setBinding({
    agentId: A, purpose: 'office', sessionId: 's0',
    host: '127.0.0.1:11111', workspace: 'D:\\ws-A',
  })
  rec('建立基线绑定（host+workspace 都有值）', b0.ok && b0.binding.host === '127.0.0.1:11111' && b0.binding.workspace === 'D:\\ws-A')
  const v0 = b0.binding.version

  // ── ② 只传 workspace ⇒ host 必须保留 ──
  const b1 = setBinding({
    agentId: A, purpose: 'office', sessionId: 's1',
    workspace: 'D:\\ws-B',                    // 只给 workspace，host 一个字符都不给
    expectedVersion: v0,
  })
  rec('只传 workspace ⇒ host 保留原值', b1.ok && b1.binding.host === '127.0.0.1:11111',
    `host=${JSON.stringify(b1.binding && b1.binding.host)}`)
  rec('只传 workspace ⇒ workspace 是新值', b1.ok && b1.binding.workspace === 'D:\\ws-B',
    `workspace=${JSON.stringify(b1.binding && b1.binding.workspace)}`)

  // ── ③ 只传 host ⇒ workspace 必须保留 ──
  const b2 = setBinding({
    agentId: A, purpose: 'office', sessionId: 's2',
    host: '127.0.0.1:22222',                  // 只给 host
    expectedVersion: b1.binding.version,
  })
  rec('只传 host ⇒ workspace 保留原值', b2.ok && b2.binding.workspace === 'D:\\ws-B',
    `workspace=${JSON.stringify(b2.binding && b2.binding.workspace)}`)
  rec('只传 host ⇒ host 是新值', b2.ok && b2.binding.host === '127.0.0.1:22222',
    `host=${JSON.stringify(b2.binding && b2.binding.host)}`)

  // ── ④ 两个都传 ⇒ 都是新值 ──
  const b3 = setBinding({
    agentId: A, purpose: 'office', sessionId: 's3',
    host: '127.0.0.1:33333', workspace: 'D:\\ws-C',
    expectedVersion: b2.binding.version,
  })
  rec('两个都传 ⇒ 两个都是新值',
    b3.ok && b3.binding.host === '127.0.0.1:33333' && b3.binding.workspace === 'D:\\ws-C',
    `host=${b3.binding && b3.binding.host} workspace=${b3.binding && b3.binding.workspace}`)

  // ── ⑤ 显式 null ⇒ 清空（要能主动清掉，否则解不掉地址）──
  const b4 = setBinding({
    agentId: A, purpose: 'office', sessionId: 's4',
    host: null,                                // 显式 null = 清空
    expectedVersion: b3.binding.version,
  })
  rec('显式 host:null ⇒ host 清空', b4.ok && b4.binding.host === '',
    `host=${JSON.stringify(b4.binding && b4.binding.host)}`)
  rec('显式 host:null ⇒ workspace 不受牵连', b4.ok && b4.binding.workspace === 'D:\\ws-C',
    `workspace=${JSON.stringify(b4.binding && b4.binding.workspace)}`)

  // ── ⑥ 第一次绑定只传一个 ⇒ 另一个是 ''，且不报错 ──
  const b5 = setBinding({ agentId: A, purpose: 'maintenance', sessionId: 'm0', host: '127.0.0.1:44444' })
  rec('首次绑定只传 host ⇒ ok 且 host 写入', b5.ok && b5.binding.host === '127.0.0.1:44444',
    JSON.stringify(b5.binding && { host: b5.binding.host, ws: b5.binding.workspace }))
  rec('首次绑定只传 host ⇒ workspace 为 \'\'，不报错', b5.ok && b5.binding.workspace === '',
    `workspace=${JSON.stringify(b5.binding && b5.binding.workspace)}`)

  // ── ⑦ 落盘之后还在（不能只是回执好看）──
  const onDisk = loadBindings().find((b) => b.agentId === A && b.purpose === 'office')
  rec('回去读盘：office 那条还在且字段完整',
    !!onDisk && onDisk.sessionId === 's4' && onDisk.workspace === 'D:\\ws-C' && onDisk.host === '',
    JSON.stringify(onDisk && { s: onDisk.sessionId, h: onDisk.host, w: onDisk.workspace }))

  console.log(`\n${pass}/${pass + fail} 通过`)
} finally {
  // 还原生产 bindings
  if (had) { copyFileSync(bak, FILES.bindings); rmSync(bak) }
  console.log('（已还原 bindings.json）')
}
