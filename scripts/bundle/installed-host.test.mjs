import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { copyFileSync, cpSync, mkdirSync, mkdtempSync, readFileSync } from 'node:fs'
import { rm } from 'node:fs/promises'
import { setTimeout as pause } from 'node:timers/promises'
import { tmpdir } from 'node:os'
import { basename, dirname, join, resolve } from 'node:path'
import { createInterface } from 'node:readline'
import { createServer } from 'node:http'
import { test } from 'node:test'
import { fileURLToPath } from 'node:url'
import { resolveServiceBin } from '../../shared/service-bin.mjs'

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..', '..')
const exe = process.platform === 'win32' ? 'console-mcp.exe' : 'console-mcp'

test('Codex and Antigravity start the bundled MCP without rust/target or user settings', { timeout: 20000 }, async () => {
  const systemTemp = resolve(tmpdir())
  const dir = mkdtempSync(join(systemTemp, 'uc-host-test-'))
  const server = createServer((_req, res) => {
    res.setHeader('Content-Type', 'application/json')
    res.end(JSON.stringify({ ok: true, service: 'console-supervisor', dataRoot: join(dir, 'local', 'data') }))
  })
  try {
    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const port = String(server.address().port)
    for (const host of ['codex', 'antigravity', 'plugin']) {
      cpSync(join(root, 'host', host), join(dir, 'host', host), { recursive: true })
    }
    cpSync(join(root, 'shared'), join(dir, 'shared'), { recursive: true })
    for (const host of ['codex', 'antigravity']) {
      const installedConfig = JSON.parse(readFileSync(join(dir, 'host', host, 'config.json'), 'utf8'))
      assert.equal(installedConfig.transcriptIngestEnabled, false, host + ' fresh installs must opt in to transcript collection')
    }
    mkdirSync(join(dir, 'bin'))
    mkdirSync(join(dir, 'home'))
    const bundled = join(dir, 'bin', exe)
    copyFileSync(join(root, 'desktop', 'src-tauri', 'bin', exe), bundled)
    assert.equal(resolveServiceBin(dir, 'console-mcp'), bundled)
    for (const host of ['codex', 'antigravity']) {
      const env = {
        ...process.env,
        HOME: join(dir, 'home'), USERPROFILE: join(dir, 'home'),
        APPDATA: join(dir, 'home'), LOCALAPPDATA: join(dir, 'home'),
        CODEX_HOME: join(dir, 'home'), PLUGIN_ROOT: '',
        CONSOLE_CODEX_CONFIG: '', CONSOLE_HOST: '127.0.0.1',
        CONSOLE_NO_AUTO_ENSURE: '1', CONSOLE_AUTO_ENSURE: 'false',
        CONSOLE_PORT: port, OFFICE_PORT: port, MEM3_PORT: port, GIT_PORT: port,
        BILI_PORT: port, DOUYIN_PORT: port, CONSOLE_CALLBACK_PORT: '0',
        CONSOLE_DATA_ROOT: join(dir, 'local', 'data'),
      }
      const child = spawn(process.execPath, [join(dir, 'host', host, 'mcp-entry.mjs')], {
        cwd: dir, env, windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'],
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
        exited.then(([code]) => reject(new Error(host + ' exited ' + code + ': ' + errors)), reject)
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
        assert.ok(event.result?.tools?.some(t => t.name === 'console_status'), host + ': ' + JSON.stringify(event))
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
  } finally {
    server.closeAllConnections()
    await new Promise(ok => server.close(ok))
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
})
