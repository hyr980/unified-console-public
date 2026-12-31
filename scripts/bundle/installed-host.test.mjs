import assert from 'node:assert/strict'
import { execFileSync, spawn } from 'node:child_process'
import { once } from 'node:events'
import { copyFileSync, cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, writeFileSync } from 'node:fs'
import { rm } from 'node:fs/promises'
import { setTimeout as pause } from 'node:timers/promises'
import { tmpdir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { createServer } from 'node:http'
import { createServer as createNetServer } from 'node:net'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { resolveServiceBin } from '../../shared/service-bin.mjs'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..')
const exe = process.platform === 'win32' ? 'console-mcp.exe' : 'console-mcp'

function probeBin(path, flag) {
  if (!existsSync(path)) return ''
  try {
    return execFileSync(path, [flag], {
      input: '', timeout: 3000, encoding: 'utf8', windowsHide: true,
      env: { ...process.env, CONSOLE_NO_AUTO_ENSURE: '1', CONSOLE_PORT: '1' },
      stdio: ['pipe', 'pipe', 'ignore'],
    }).trim()
  } catch { return '' }
}

function findV2Binary() {
  const candidates = [
    join(root, 'desktop', 'src-tauri', 'bin', exe),
    join(root, 'rust', 'target', 'release', exe),
    join(root, 'rust', 'target', 'debug', exe),
  ]
  return candidates.find(
    p => probeBin(p, '--probe-codex-host') === 'uc-codex-host-v2' &&
      probeBin(p, '--probe-antigravity-host') === 'uc-antigravity-host-v2'
  ) || ''
}

async function freePort() {
  const srv = createNetServer()
  srv.listen(0, '127.0.0.1')
  await once(srv, 'listening')
  const port = srv.address().port
  await new Promise(ok => srv.close(ok))
  return port
}

async function withTempDir(fn) {
  const systemTemp = resolve(tmpdir())
  const dir = mkdtempSync(join(systemTemp, 'uc-host-test-'))
  try {
    return await fn(dir)
  } finally {
    if (dirname(dir) === systemTemp && basename(dir).startsWith('uc-host-test-')) {
      for (let attempt = 0; ; attempt++) {
        try {
          await rm(dir, { recursive: true, force: true })
          break
        } catch (error) {
          if (attempt >= 12 || !['EBUSY', 'EPERM', 'ENOTEMPTY'].includes(error.code)) throw error
          await pause(150)
        }
      }
    }
  }
}

async function runMcpToolsList(command, args, env, cwd, label) {
  const child = spawn(command, args, {
    cwd, env, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'],
  })
  let errors = ''
  child.stderr.setEncoding('utf8').on('data', text => { errors += text })
  const exited = once(child, 'exit')
  const lines = createInterface({ input: child.stdout })
  const response = new Promise((accept, reject) => {
    lines.on('line', (line) => {
      try {
        const event = JSON.parse(line)
        if (event.id === 2) accept(event)
      } catch (error) { reject(error) }
    })
    exited.then(([code]) => reject(new Error(label + ' exited ' + code + ': ' + errors)), reject)
  })
  const guard = setTimeout(() => {
    child.stdin.end()
    child.kill()
  }, 7000)
  try {
    for (const message of [
      { jsonrpc:'2.0', id:1, method:'initialize', params:{ protocolVersion:'2024-11-05', capabilities:{}, clientInfo:{ name:'uc-test', version:'1' } } },
      { jsonrpc:'2.0', method:'notifications/initialized' },
      { jsonrpc:'2.0', id:2, method:'tools/list' },
    ]) child.stdin.write(JSON.stringify(message) + '\n')
    const event = await response
    assert.ok(event.result?.tools?.some(t => t.name === 'console_status'), label + ': ' + JSON.stringify(event))
    child.stdin.end()
    const [code] = await exited
    assert.equal(code, 0, errors)
  } finally {
    clearTimeout(guard)
    child.stdin.end()
    if (child.exitCode === null) child.kill()
    await exited.catch(() => {})
  }
}

test('Retired Node hosts are not packaged and install fails closed without Rust v2', { timeout: 15000 }, async () => {
  await withTempDir(async (dir) => {
    for (const host of ['codex', 'antigravity']) {
      cpSync(join(root, 'host', host), join(dir, 'host', host), { recursive: true })
      assert.equal(existsSync(join(dir, 'host', host, 'mcp-entry.mjs')), false)
      assert.equal(existsSync(join(dir, 'host', host, 'host-job.mjs')), false)
      const config = JSON.parse(readFileSync(join(dir, 'host', host, 'config.json'), 'utf8'))
      assert.equal(config.transcriptIngestEnabled, false)
    }
    cpSync(join(root, 'shared'), join(dir, 'shared'), { recursive: true })
    mkdirSync(join(dir, 'scripts', 'bundle'), { recursive: true })
    const installer = join(dir, 'scripts', 'bundle', 'install-host-plugin.mjs')
    copyFileSync(join(root, 'scripts', 'bundle', 'install-host-plugin.mjs'), installer)
    const home = join(dir, 'codex-home')
    mkdirSync(home)
    const initial = 'model = "test"\n'
    writeFileSync(join(home, 'config.toml'), initial)
    assert.throws(() => execFileSync(process.execPath, [installer, '--host=codex', '--codex-home='+home], { encoding:'utf8', windowsHide:true, stdio:'pipe' }), /uc-codex-host-v2/)
    assert.equal(readFileSync(join(home, 'config.toml'), 'utf8'), initial)
    assert.equal(existsSync(join(home, 'hooks.json')), false)
    const target = join(dir, 'gemini-home', 'plugins', 'unified-console')
    assert.throws(() => execFileSync(process.execPath, [join(dir, 'host', 'antigravity', 'install.mjs'), '--profile=prod', '--target='+target], { encoding:'utf8', windowsHide:true, stdio:'pipe' }), /uc-antigravity-host-v2/)
    assert.equal(existsSync(target), false)
  })
})

test('Pure-Rust v2 Codex and Antigravity entries pass probes and tools/list without Node wrappers', { timeout: 25000 }, async (t) => {
  const v2 = findV2Binary()
  if (!v2) {
    t.skip('No v2 console-mcp binary found in bin/, release/, or debug/')
    return
  }
  assert.equal(probeBin(v2, '--probe-codex-host'), 'uc-codex-host-v2')
  assert.equal(probeBin(v2, '--probe-antigravity-host'), 'uc-antigravity-host-v2')

  await withTempDir(async (dir) => {
    const server = createServer((_req, res) => {
      res.setHeader('Content-Type', 'application/json')
      res.end(JSON.stringify({ ok: true, service: 'console-supervisor', dataRoot: join(dir, 'local', 'data') }))
    })
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const port = String(server.address().port)
    mkdirSync(join(dir, 'home'), { recursive: true })
    mkdirSync(join(dir, 'local', 'data'), { recursive: true })
    const agyCfg = join(dir, 'agy-config.json')
    writeFileSync(agyCfg, JSON.stringify({
      agentId: 'antigravity',
      dataRoot: join(dir, 'local', 'data'),
      consolePort: Number(port),
      officePort: Number(port),
      memoryPort: Number(port),
      mediaPort: Number(port),
      callbackPort: 0,
      transcriptIngestEnabled: false,
      unifiedRecallEnabled: false,
    }), 'utf8')
    try {
      const baseEnv = {
        ...process.env,
        HOME: join(dir, 'home'), USERPROFILE: join(dir, 'home'),
        APPDATA: join(dir, 'home'), LOCALAPPDATA: join(dir, 'home'),
        CODEX_HOME: join(dir, 'home'),
        CONSOLE_HOST: '127.0.0.1',
        CONSOLE_NO_AUTO_ENSURE: '1', CONSOLE_AUTO_ENSURE: 'false',
        CONSOLE_PORT: port, OFFICE_PORT: port, MEM3_PORT: port, GIT_PORT: port,
        MEDIA_PORT: port, CONSOLE_CALLBACK_PORT: '0',
        CONSOLE_DATA_ROOT: join(dir, 'local', 'data'),
      }
      await runMcpToolsList(v2, ['--codex-host'], { ...baseEnv, CONSOLE_AGENT_ID: 'codex' }, dir, 'codex-v2')
      await runMcpToolsList(v2, ['--antigravity-host'], {
        ...baseEnv, CONSOLE_AGENT_ID: 'antigravity', CONSOLE_ANTIGRAVITY_CONFIG: agyCfg,
      }, dir, 'antigravity-v2')
    } finally {
      server.closeAllConnections()
      await new Promise(ok => server.close(ok))
    }
  })
})

test('Codex installer upgrades legacy Node and v1 hybrid to pure-Rust v2, stays idempotent, and uninstalls cleanly', { timeout: 30000 }, async (t) => {
  const v2 = findV2Binary()
  if (!v2) {
    t.skip('No v2 console-mcp binary found in bin/, release/, or debug/')
    return
  }
  await withTempDir(async (dir) => {
    const toolsDir = join(dir, 'tools')
    const codexSrc = join(dir, 'host', 'codex')
    const binDir = join(dir, 'bin')
    const codexHome = join(dir, 'codex-home')
    mkdirSync(toolsDir, { recursive: true })
    mkdirSync(binDir, { recursive: true })
    mkdirSync(codexHome, { recursive: true })
    cpSync(join(root, 'host', 'codex'), codexSrc, { recursive: true })
    cpSync(join(root, 'shared'), join(dir, 'shared'), { recursive: true })
    const installer = join(toolsDir, 'install-host-plugin.mjs')
    copyFileSync(join(root, 'scripts', 'bundle', 'install-host-plugin.mjs'), installer)
    const bundledV2 = join(binDir, exe)
    copyFileSync(v2, bundledV2)

    const configPath = join(codexHome, 'config.toml')
    const hooksPath = join(codexHome, 'hooks.json')
    const legacyEntry = join(codexSrc, 'mcp-entry.mjs')
    const legacyWrapup = join(codexSrc, 'wrapup-hook.mjs')
    const legacyHandover = join(codexSrc, 'handover-hook.mjs')
    const legacyEmotion = join(codexSrc, 'emotion-hook.mjs')
    const userHookCmd = '"C:\\tools\\user-hook.exe" --keep'

    const initialConfig = [
      'model = "gpt-test"',
      '',
      '# --- UC 宿主插件（由 UC 安装器写入，标记 uc-managed）---',
      '[mcp_servers.unified_console_v4]',
      `command = ${JSON.stringify(process.execPath)}`,
      `args = [${JSON.stringify(legacyEntry)}]`,
      '',
      '[mcp_servers.unified_console_v4.env]',
      `UC_CODEX_NODE = ${JSON.stringify(process.execPath)}`,
      `UC_CODEX_JOB = ${JSON.stringify(join(codexSrc, 'host-job.mjs'))}`,
      'CONSOLE_AGENT_ID = "codex"',
      '',
    ].join('\n')
    const initialHooks = {
      hooks: {
        SessionStart: [{ matcher: 'startup', hooks: [{ type: 'command', command: '"'+process.execPath+'" "'+join(codexSrc, 'opening-hook.mjs')+'"', timeout: 5 }] }],
        Stop: [
          { hooks: [{ type: 'command', command: `"${process.execPath}" "${legacyWrapup}"`, timeout: 10, 'uc-managed': true }] },
          { hooks: [{ type: 'command', command: `"${process.execPath}" "${legacyHandover}"`, timeout: 10, 'uc-managed': true }] },
          { hooks: [{ type: 'command', command: `"${process.execPath}" "${legacyEmotion}"`, timeout: 10, 'uc-managed': true }] },
          { hooks: [{ type: 'command', command: userHookCmd, timeout: 5 }] },
        ],
      },
    }
    writeFileSync(configPath, initialConfig, 'utf8')
    writeFileSync(hooksPath, JSON.stringify(initialHooks, null, 2) + '\n', 'utf8')

    const runInstaller = (extra = []) => execFileSync(process.execPath, [
      installer, '--host=codex', `--codex-home=${codexHome}`, `--data-root=${join(dir, 'data')}`, ...extra,
    ], { encoding: 'utf8', windowsHide: true })

    // dry-run writes nothing
    runInstaller(['--dry-run'])
    assert.equal(readFileSync(configPath, 'utf8'), initialConfig)

    // Upgrade legacy Node + hybrid env -> pure-Rust v2
    runInstaller()
    const upgradedConfig = readFileSync(configPath, 'utf8')
    assert.ok(upgradedConfig.includes(`command = ${JSON.stringify(bundledV2)}`), upgradedConfig)
    assert.ok(upgradedConfig.includes('args = ["--codex-host"]'), upgradedConfig)
    assert.ok(upgradedConfig.includes('env_vars = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]'), upgradedConfig)
    assert.ok(!upgradedConfig.includes('UC_CODEX_NODE'), upgradedConfig)
    assert.ok(!upgradedConfig.includes('UC_CODEX_JOB'), upgradedConfig)

    const upgradedHooks = JSON.parse(readFileSync(hooksPath, 'utf8'))
    assert.ok(upgradedHooks.hooks.SessionStart[0].hooks[0].command.includes('--codex-opening-hook'))
    assert.equal(upgradedHooks.hooks.SessionStart[0].matcher, 'startup')
    const stopCmds = upgradedHooks.hooks.Stop.flatMap(e => e.hooks.map(h => h.command))
    assert.ok(stopCmds.includes(userHookCmd), 'must preserve user hook')
    assert.ok(!stopCmds.some(c => c.includes('wrapup-hook.mjs') || c.includes('handover-hook.mjs') || c.includes('emotion-hook.mjs')))
    assert.ok(stopCmds.some(c => c.includes('--codex-handover-hook')))
    assert.ok(stopCmds.some(c => c.includes('--codex-emotion-hook')))

    // Repeated install is idempotent
    const secondOut = runInstaller()
    assert.ok(secondOut.includes('无需改动'), secondOut)
    const afterSecondHooks = JSON.parse(readFileSync(hooksPath, 'utf8'))
    assert.deepEqual(afterSecondHooks, upgradedHooks)

    // Already-upgraded v2 without the new proxy allowlist also upgrades in place.
    const withoutProxyEnv = upgradedConfig.replace(/^env_vars = .*\r?\n/m, '')
    writeFileSync(configPath, withoutProxyEnv, 'utf8')
    runInstaller(['--dry-run'])
    assert.equal(readFileSync(configPath, 'utf8'), withoutProxyEnv)
    runInstaller()
    assert.equal(readFileSync(configPath, 'utf8'), upgradedConfig)
    // Explicit custom allowlist belongs to the user and must not be overwritten.
    const customEnv = upgradedConfig.replace(/^env_vars = .*$/m, 'env_vars = ["CUSTOM_VAR"]')
    writeFileSync(configPath, customEnv, 'utf8')
    runInstaller()
    assert.equal(readFileSync(configPath, 'utf8'), customEnv)

    // Uninstall removes only UC entries and keeps user hook
    runInstaller(['--uninstall'])
    const uninstalledConfig = readFileSync(configPath, 'utf8')
    assert.ok(!uninstalledConfig.includes('[mcp_servers.unified_console_v4]'))
    assert.ok(uninstalledConfig.includes('model = "gpt-test"'))
    const uninstalledHooks = JSON.parse(readFileSync(hooksPath, 'utf8'))
    const remainingStop = uninstalledHooks.hooks.Stop.flatMap(e => e.hooks.map(h => h.command))
    assert.deepEqual(remainingStop, [userHookCmd])
  })
})

test('Antigravity installer enables pure-Rust v2, removes hook-shim.mjs, preserves same-scope opt-ins, and stays idempotent', { timeout: 30000 }, async (t) => {
  const v2 = findV2Binary()
  if (!v2) {
    t.skip('No v2 console-mcp binary found in bin/, release/, or debug/')
    return
  }
  await withTempDir(async (dir) => {
    const agySrc = join(dir, 'host', 'antigravity')
    const binDir = join(dir, 'bin')
    const target = join(dir, 'gemini', 'config', 'plugins', 'unified-console')
    const dataRoot = join(dir, 'local', 'data')
    mkdirSync(binDir, { recursive: true })
    mkdirSync(target, { recursive: true })
    cpSync(join(root, 'host', 'antigravity'), agySrc, { recursive: true })
    cpSync(join(root, 'shared'), join(dir, 'shared'), { recursive: true })
    const bundledV2 = join(binDir, exe)
    copyFileSync(v2, bundledV2)

    // Seed an existing same-scope config with explicit opt-ins + old hook-shim.mjs
    writeFileSync(join(target, 'config.json'), JSON.stringify({
      agentId: 'antigravity',
      dataRoot,
      transcriptIngestEnabled: true,
      unifiedRecallEnabled: true,
    }, null, 2), 'utf8')
    writeFileSync(join(target, 'hook-shim.mjs'), '// legacy shim\n', 'utf8')

    const runAgyInstall = () => JSON.parse(execFileSync(process.execPath, [
      join(agySrc, 'install.mjs'), '--profile=prod', `--target=${target}`, `--data-root=${dataRoot}`,
    ], { encoding: 'utf8', windowsHide: true }))

    const first = runAgyInstall()
    assert.equal(first.runtime, 'rust')
    const mcpCfg = JSON.parse(readFileSync(join(target, 'mcp_config.json'), 'utf8'))
    assert.equal(mcpCfg.mcpServers.unified_console_v4.command, bundledV2)
    assert.deepEqual(mcpCfg.mcpServers.unified_console_v4.args, ['--antigravity-host'])
    assert.equal(mcpCfg.mcpServers.unified_console_v4.env.CONSOLE_ANTIGRAVITY_CONFIG, join(target, 'config.json'))

    const cfgAfter = JSON.parse(readFileSync(join(target, 'config.json'), 'utf8'))
    assert.equal(cfgAfter.transcriptIngestEnabled, true)
    assert.equal(cfgAfter.unifiedRecallEnabled, true)
    if (process.platform === 'win32') {
      assert.equal(existsSync(join(target, 'hook-shim.mjs')), false, 'hook-shim.mjs must be removed in pure-Rust mode')
      const cmdText = readFileSync(join(target, 'run-hook.cmd'), 'utf8')
      assert.ok(cmdText.includes('--antigravity-hook'), cmdText)
    }

    // Repeated install stays idempotent and keeps opt-ins
    const second = runAgyInstall()
    assert.equal(second.runtime, 'rust')
    assert.deepEqual(JSON.parse(readFileSync(join(target, 'mcp_config.json'), 'utf8')), mcpCfg)
    assert.equal(JSON.parse(readFileSync(join(target, 'config.json'), 'utf8')).transcriptIngestEnabled, true)
  })
})

test('Pure-Rust Antigravity dual sessions reuse callback listener, reject bad auth, and take over on holder exit', { timeout: 30000 }, async (t) => {
  const v2 = findV2Binary()
  if (!v2) {
    t.skip('No v2 console-mcp binary found in bin/, release/, or debug/')
    return
  }
  await withTempDir(async (dir) => {
    const cbPort = await freePort()
    const server = createServer((_req, res) => {
      res.setHeader('Content-Type', 'application/json')
      res.end(JSON.stringify({ ok: true, service: 'console-supervisor', dataRoot: join(dir, 'local', 'data') }))
    })
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const port = String(server.address().port)
    const dataRoot = join(dir, 'local', 'data')
    mkdirSync(join(dir, 'home'), { recursive: true })
    mkdirSync(join(dataRoot, 'control'), { recursive: true })
    const internalToken = 'test-internal-token-12345'
    writeFileSync(join(dataRoot, 'control', 'internal.token'), internalToken, 'utf8')
    const agyCfg = join(dir, 'agy-config.json')
    writeFileSync(agyCfg, JSON.stringify({
      agentId: 'antigravity',
      dataRoot,
      consolePort: Number(port),
      officePort: Number(port),
      memoryPort: Number(port),
      mediaPort: Number(port),
      callbackPort: cbPort,
      nudgeEnabled: false,
      transcriptIngestEnabled: false,
      unifiedRecallEnabled: false,
    }), 'utf8')
    const env = {
      ...process.env,
      HOME: join(dir, 'home'), USERPROFILE: join(dir, 'home'),
      APPDATA: join(dir, 'home'), LOCALAPPDATA: join(dir, 'home'),
      CONSOLE_HOST: '127.0.0.1',
      CONSOLE_NO_AUTO_ENSURE: '1', CONSOLE_AUTO_ENSURE: 'false',
      CONSOLE_PORT: port, OFFICE_PORT: port, MEM3_PORT: port, GIT_PORT: port,
      MEDIA_PORT: port, CONSOLE_CALLBACK_PORT: String(cbPort),
      CONSOLE_DATA_ROOT: dataRoot,
      CONSOLE_AGENT_ID: 'antigravity',
      CONSOLE_ANTIGRAVITY_CONFIG: agyCfg,
    }
    const spawnHost = () => {
      const child = spawn(v2, ['--antigravity-host'], { cwd: dir, env, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'] })
      child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id: 1, method: 'initialize', params: { protocolVersion: '2024-11-05', capabilities: {}, clientInfo: { name: 'uc-test', version: '1' } } }) + '\n')
      return child
    }
    const waitStatus = async (pred) => {
      const deadline = Date.now() + 12000
      while (Date.now() < deadline) {
        try {
          const r = await fetch(`http://127.0.0.1:${cbPort}/console/status`)
          if (r.ok) {
            const body = await r.json()
            if (pred(body)) return body
          }
        } catch { /* retrying */ }
        await pause(200)
      }
      throw new Error('Timed out waiting for /console/status')
    }
    const childA = spawnHost()
    let childB = null
    try {
      const st1 = await waitStatus(b => b.runtime === 'rust' && b.service === 'antigravity-console-host' && typeof b.startedAt === 'string')
      assert.equal(st1.runtime, 'rust')
      assert.equal(st1.state?.agentId, 'antigravity')

      // Start second session; it must reuse the healthy listener without changing startedAt
      childB = spawnHost()
      await pause(800)
      const stReuse = await waitStatus(b => b.runtime === 'rust' && typeof b.startedAt === 'string')
      assert.equal(stReuse.startedAt, st1.startedAt, 'second session must reuse existing callback listener')

      // Unauthenticated Office v2 wake and receipt must be rejected
      const wakeResp = await fetch(`http://127.0.0.1:${cbPort}/console/wake`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ purpose: 'office', roomId: 'room_lobby', deliveryId: 'dlv_unauth', agentId: 'antigravity', sessionId: 's1', msgId: 'm1' }),
      })
      assert.ok([401, 403].includes(wakeResp.status), 'wake must reject unauthenticated request, got ' + wakeResp.status)
      const rcptResp = await fetch(`http://127.0.0.1:${cbPort}/console/wake/receipt?deliveryId=dlv_unauth`)
      assert.ok([401, 403].includes(rcptResp.status), 'receipt must reject unauthenticated request, got ' + rcptResp.status)

      // Authenticated duplicate deliveryId is deduplicated and conflict returns 409
      const v2Body = { purpose: 'office', roomId: 'room_lobby', deliveryId: 'dlv_dup_1', eventId: 'evt_dup_1', agentId: 'antigravity', sessionId: 's1', msgId: 'msg_1' }
      const authHeaders = { 'Content-Type': 'application/json', 'X-Console-Internal': internalToken }
      const w1 = await fetch(`http://127.0.0.1:${cbPort}/console/wake`, { method: 'POST', headers: authHeaders, body: JSON.stringify(v2Body) })
      assert.equal(w1.status, 200)
      const w2 = await fetch(`http://127.0.0.1:${cbPort}/console/wake`, { method: 'POST', headers: authHeaders, body: JSON.stringify(v2Body) })
      assert.equal(w2.status, 200)
      const wConflict = await fetch(`http://127.0.0.1:${cbPort}/console/wake`, { method: 'POST', headers: authHeaders, body: JSON.stringify({ ...v2Body, msgId: 'msg_other' }) })
      assert.equal(wConflict.status, 409)
      const rcptOk = await fetch(`http://127.0.0.1:${cbPort}/console/wake/receipt?deliveryId=dlv_dup_1`, { headers: { 'X-Console-Internal': internalToken } })
      assert.equal(rcptOk.status, 200)
      const rcptJson = await rcptOk.json()
      assert.equal(rcptJson.ok, true)
      assert.equal(rcptJson.found, true)

      // Kill the holder (childA) and verify childB takes over with a fresh startedAt
      childA.kill()
      await once(childA, 'exit').catch(() => {})

      const st2 = await waitStatus(b => b.runtime === 'rust' && typeof b.startedAt === 'string' && b.startedAt !== st1.startedAt)
      assert.equal(st2.runtime, 'rust')
      assert.notEqual(st2.startedAt, st1.startedAt)
    } finally {
      for (const c of [childA, childB].filter(Boolean)) {
        try { c.stdin.end() } catch { /* ignore */ }
        if (c.exitCode === null) c.kill()
      }
      server.closeAllConnections()
      await new Promise(ok => server.close(ok))
    }
  })
})

test('L3 templates in host-templates/README.md parse and run isolated Hooks without inherited MCP env', { timeout: 25000 }, async (t) => {
  if (process.platform !== 'win32') {
    t.skip('Template .cmd launcher verification is Windows-specific')
    return
  }
  const v2 = findV2Binary()
  if (!v2) {
    t.skip('No v2 console-mcp binary found in bin/, release/, or debug/')
    return
  }
  const readme = readFileSync(join(root, 'docs', 'guide', 'host-templates', 'README.md'), 'utf8')
  const extractFence = (anchor, lang) => {
    const startIdx = readme.indexOf(anchor)
    assert.ok(startIdx >= 0, 'Missing anchor in README: ' + anchor)
    const re = new RegExp('```' + lang + '\\r?\\n([\\s\\S]*?)\\r?\\n```')
    const slice = readme.slice(startIdx)
    const match = slice.match(re)
    assert.ok(match, 'Missing fenced ' + lang + ' block after ' + anchor)
    return match[1]
  }

  await withTempDir(async (dir) => {
    const hits = []
    const server = createServer((req, res) => {
      hits.push(`${req.method} ${req.url}`)
      res.setHeader('Content-Type', 'application/json')
      if (req.url?.startsWith('/inject')) {
        res.end(JSON.stringify({ ok: true, agentId: req.headers['x-mem3-agent'] || 'codex', needInject: true, version: 'v1', text: 'isolated-inject-ok' }))
      } else {
        res.end(JSON.stringify({ ok: true, service: 'console-supervisor', dataRoot: join(dir, 'data') }))
      }
    })
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const port = String(server.address().port)
    const testRootPosix = dir.replace(/\\/g, '/')
    const binDirWin = dirname(v2)
    const subst = (text) => text
      .replaceAll('<TEST_ROOT>', testRootPosix)
      .replaceAll('<UC_BIN_DIR>', binDirWin.replace(/\\/g, '/'))
      .replaceAll('29395', port)
      .replaceAll('27887', port)
      .replaceAll('29391', port)
      .replaceAll('29394', port)
      .replaceAll('29398', port)

    try {
      const codexDir = join(dir, 'codex-plugin')
      const codexHome = join(dir, 'codex-home')
      const agyDir = join(dir, 'agy-plugin')
      const agyHome = join(dir, 'agy-home')
      const fakeUserProfile = join(dir, 'fake-user')
      mkdirSync(codexDir, { recursive: true })
      mkdirSync(codexHome, { recursive: true })
      mkdirSync(agyDir, { recursive: true })
      mkdirSync(agyHome, { recursive: true })
      mkdirSync(join(dir, 'data'), { recursive: true })
      mkdirSync(fakeUserProfile, { recursive: true })

      // Parse & write Codex L3 files from README
      const codexCfg = JSON.parse(subst(extractFence('`codex-plugin/config.json`', 'json')))
      writeFileSync(join(codexDir, 'config.json'), JSON.stringify(codexCfg, null, 2), 'utf8')
      const codexCmd = subst(extractFence('`codex-plugin/run-codex-hook.cmd`', 'bat'))
      writeFileSync(join(codexDir, 'run-codex-hook.cmd'), codexCmd, 'utf8')
      const codexHooks = JSON.parse(subst(extractFence('`hooks.json`（与安装器生成的', 'json')))
      assert.ok(Array.isArray(codexHooks.hooks?.Stop))
      assert.ok(codexHooks.hooks.Stop[0].hooks[0].command.includes('run-codex-hook.cmd'))

      // Parse & write Antigravity L3 files from README
      const agyCfg = JSON.parse(subst(extractFence('`agy-plugin/config.json`', 'json')))
      writeFileSync(join(agyDir, 'config.json'), JSON.stringify(agyCfg, null, 2), 'utf8')
      const agyMcp = JSON.parse(subst(extractFence('`agy-plugin/mcp_config.json`', 'json')))
      assert.equal(agyMcp.mcpServers.unified_console_v4.env.CONSOLE_ANTIGRAVITY_DATA, `${testRootPosix}/agy-plugin/plugin_data`)
      const agyHooks = JSON.parse(subst(extractFence('`agy-plugin/hooks.json`', 'json')))
      assert.equal(agyHooks['unified-console-lifecycle'].SessionStart[0].command, 'run-hook.cmd')
      const agyCmd = subst(extractFence('`agy-plugin/run-hook.cmd`', 'bat'))
      writeFileSync(join(agyDir, 'run-hook.cmd'), agyCmd, 'utf8')

      // Completely clean env: NO CONSOLE_*, NO CODEX_HOME, NO PLUGIN_* inherited
      const cleanEnv = {
        PATH: process.env.PATH || process.env.Path || '',
        SystemRoot: process.env.SystemRoot || 'C:\\Windows',
        COMSPEC: process.env.COMSPEC || 'C:\\Windows\\System32\\cmd.exe',
        TEMP: process.env.TEMP || tmpdir(),
        TMP: process.env.TMP || tmpdir(),
        USERPROFILE: fakeUserProfile,
        HOME: fakeUserProfile,
      }

      const runCmdAsync = (cmdArgs, cwd, stdinJson) => new Promise((accept, reject) => {
        const child = spawn('cmd.exe', ['/c', ...cmdArgs], {
          cwd, env: cleanEnv, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'],
        })
        let stdout = ''
        let stderr = ''
        child.stdout.setEncoding('utf8').on('data', d => { stdout += d })
        child.stderr.setEncoding('utf8').on('data', d => { stderr += d })
        const timer = setTimeout(() => { child.kill(); reject(new Error('hook timed out: ' + cmdArgs.join(' '))) }, 8000)
        child.on('error', e => { clearTimeout(timer); reject(e) })
        child.on('close', code => {
          clearTimeout(timer)
          if (code === 0) accept(stdout)
          else reject(new Error(`hook exited ${code}: ${stderr || stdout}`))
        })
        child.stdin.end(JSON.stringify(stdinJson))
      })

      // Execute Codex opening hook from an unrelated CWD with zero inherited MCP env
      const codexHookOut = await runCmdAsync(
        [join(codexDir, 'run-codex-hook.cmd'), '--codex-opening-hook'],
        fakeUserProfile,
        { hook_event_name: 'SessionStart', session_id: 'sess-codex-l3-1', cwd: dir, source: 'startup' },
      )
      assert.ok(codexHookOut.includes('isolated-inject-ok'), 'Codex hook must receive mock /inject: ' + codexHookOut)
      const codexHits = hits.length
      assert.ok(hits.some(h => h.startsWith('GET /inject')), 'Expected Codex hook to hit mock /inject, got: ' + JSON.stringify(hits))

      // Execute Antigravity SessionStart hook with CWD = agy-plugin and zero inherited MCP env
      await runCmdAsync(
        ['run-hook.cmd'],
        agyDir,
        { hook_event_name: 'SessionStart', conversationId: 'sess-agy-l3-1', workspacePaths: [dir] },
      )
      assert.ok(hits.length > codexHits, 'Expected Antigravity hook to hit isolated mock server, got: ' + JSON.stringify(hits))
      assert.ok(existsSync(join(agyDir, 'plugin_data', 'scopes')), 'Antigravity hook must write state under isolated plugin_data')
      assert.equal(existsSync(join(fakeUserProfile, '.gemini', 'antigravity', 'plugin_data')), false, 'Must not leak into fake HOME/.gemini')
    } finally {
      server.closeAllConnections()
      await new Promise(ok => server.close(ok))
    }
  })
})
