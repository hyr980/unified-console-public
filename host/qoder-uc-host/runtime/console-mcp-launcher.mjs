#!/usr/bin/env node
// 按包外配置拉起 console-mcp.exe，并把 stdio 原样交给 Qoder（宿主只看到一条 stdio MCP）。
// 这样插件包里不用写死机器上的二进制路径和端口。
import { spawn } from 'node:child_process'
import { loadConfig, log } from './lib.mjs'

const cfg = loadConfig()
if (!cfg.consoleMcpBin) {
  log('launcher-missing-config', { missing: 'consoleMcpBin', configFile: cfg.configFile })
  process.exit(1)
}

function portOf(url) {
  try {
    return new URL(url).port || ''
  } catch {
    return ''
  }
}

const env = { ...process.env, CONSOLE_AGENT_ID: cfg.agentId }
const controlPort = portOf(cfg.consoleUrl)
if (controlPort) env.CONSOLE_PORT = controlPort
const officePort = portOf(cfg.officeUrl)
if (officePort) env.OFFICE_PORT = officePort
if (cfg.dataRoot) env.CONSOLE_DATA_ROOT = cfg.dataRoot
Object.assign(env, cfg.consoleMcpEnv)

const child = spawn(cfg.consoleMcpBin, [], { stdio: 'inherit', env })
child.on('error', (e) => {
  log('launcher-spawn-failed', { bin: cfg.consoleMcpBin, error: String(e?.message || e) })
  process.exit(1)
})
child.on('exit', (code) => process.exit(code ?? 0))
process.on('SIGINT', () => child.kill())
process.on('SIGTERM', () => child.kill())
