// 抖音后端最小验收测试（隔离临时端口与临时数据目录，不碰生产实例）
// 运行：node tools/test-douyin.mjs

import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { mkdtempSync, rmSync, existsSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, resolve, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { OP_SWITCH } from '../backend/douyin/lib/settings.mjs'

const REPO = resolve(dirname(fileURLToPath(import.meta.url)), '..')
const SERVER = join(REPO, 'backend', 'douyin', 'server.mjs')
const CLI_BIN = join(REPO, 'data', 'douyin', 'bin', 'douyin-open-cli.exe')
const TEST_PORT = 29496
const BASE = `http://127.0.0.1:${TEST_PORT}`

const tmpRoot = mkdtempSync(join(tmpdir(), 'douyin-test-'))
const tmpAuth = join(tmpRoot, 'auth')

async function req(path, opts = {}) {
  const res = await fetch(`${BASE}${path}`, {
    method: opts.method || 'GET',
    headers: opts.body ? { 'content-type': 'application/json' } : undefined,
    body: opts.body ? JSON.stringify(opts.body) : undefined,
  })
  const text = await res.text()
  let json = null
  try { json = JSON.parse(text) } catch { /* ignore */ }
  return { status: res.status, json, text }
}

async function waitHealth(ms = 5000) {
  const deadline = Date.now() + ms
  while (Date.now() < deadline) {
    try {
      const r = await req('/health')
      if (r.status === 200 && r.json?.ok) return r.json
    } catch { /* wait */ }
    await new Promise((r) => setTimeout(r, 120))
  }
  throw new Error('douyin server did not become healthy in time')
}

let passed = 0
function ok(name) {
  passed += 1
  console.log(`  ✓ ${name}`)
}

const child = spawn(process.execPath, [SERVER], {
  env: {
    ...process.env,
    DOUYIN_PORT: String(TEST_PORT),
    DOUYIN_DATA_DIR: tmpRoot,
    DOUYIN_CLI_BIN: CLI_BIN,
    DOUYIN_OPEN_CLI_AUTH_DIR: tmpAuth,
  },
  stdio: ['ignore', 'pipe', 'pipe'],
})

let stderrBuf = ''
child.stderr.on('data', (c) => { stderrBuf += String(c) })

try {
  console.log('[test-douyin] 启动隔离测试实例...')
  const health = await waitHealth()
  assert.equal(health.service, 'douyin')
  assert.equal(health.dataRoot, tmpRoot)
  assert.equal(health.cli?.installed, existsSync(CLI_BIN))
  ok(`/health 秒回正常 (service=douyin, installed=${health.cli?.installed}, version=${health.cli?.version || 'warming'})`)

  // 1. 状态与默认开关
  const st = await req('/api/status')
  assert.equal(st.status, 200)
  assert.equal(st.json.config.enabled, true)
  assert.equal(st.json.config.login, true)
  assert.equal(st.json.config.read, true)
  assert.equal(st.json.config.write, false)
  assert.equal(st.json.config.avatar, false)
  ok('默认开关策略正确（enabled/login/read=true, write/avatar=false）')

  // 2. 写操作默认被拒
  const pubBlocked = await req('/api/video/publish', { method: 'POST', body: { text: 'test' } })
  assert.equal(pubBlocked.status, 403)
  assert.equal(pubBlocked.json.code, 'switch-disabled')
  assert.equal(pubBlocked.json.switch, 'write')
  ok('投稿写操作默认被 write 开关拦截 (403)')

  // 3. AI 分身默认被拒
  const avBlocked = await req('/api/avatar/call', { method: 'POST', body: { args: ['avatar', 'biz', 'list'] } })
  assert.equal(avBlocked.status, 403)
  assert.equal(avBlocked.json.code, 'switch-disabled')
  assert.equal(avBlocked.json.switch, 'avatar')
  ok('AI 分身默认被 avatar 开关拦截 (403)')

  // 4. 关总开关拦截只读，重开恢复
  const off = await req('/api/config', { method: 'POST', body: { enabled: false } })
  assert.equal(off.status, 200)
  const verBlocked = await req('/api/cli/version', { method: 'POST', body: {} })
  assert.equal(verBlocked.status, 403)
  assert.equal(verBlocked.json.switch, 'enabled')
  const on = await req('/api/config', { method: 'POST', body: { enabled: true } })
  assert.equal(on.status, 200)
  ok('总开关关闭/恢复生效')

  // 5. CLI 真实穿透测试
  if (existsSync(CLI_BIN)) {
    const ver = await req('/api/cli/version', { method: 'POST', body: {} })
    assert.equal(ver.status, 200)
    assert.equal(ver.json.ok, true)
    assert.match(ver.json.text || '', /douyin-open-cli version \d+\.\d+\.\d+/)
    ok(`CLI 版本接口穿透成功 (${ver.json.text})`)

    const auth = await req('/api/auth/status', { method: 'POST', body: {} })
    assert.equal(auth.status, 200)
    assert.equal(auth.json.ok, true)
    assert.equal(auth.json.data.logged_in, false)
    ok('auth_status 真实穿透成功 (logged_in=false)')
  }

  // 6. 检查 OP_SWITCH 覆盖
  assert.ok(Object.keys(OP_SWITCH).length >= 25)
  ok(`OP_SWITCH 登记完整 (${Object.keys(OP_SWITCH).length} 项)`)

  console.log(`[test-douyin] 全部通过 (${passed}/${passed})`)
} finally {
  child.kill('SIGTERM')
  try { rmSync(tmpRoot, { recursive: true, force: true }) } catch { /* ignore */ }
  if (stderrBuf.trim()) console.error('[stderr]', stderrBuf.trim())
}
