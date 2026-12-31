// Codex 交接与换会话钩子：原话由 MCP collector 采集，记忆提炼由维护端统一完成。
import { readFileSync, realpathSync } from 'node:fs'
import { isAbsolute } from 'node:path'
import { spawn } from 'node:child_process'
import { fileURLToPath } from 'node:url'
import { loadConfig } from './lib/codex-config.mjs'
import { shouldSkipSubagentPrompt } from './lib/prompt-scope.mjs'
import { handoverRound, noteHandover } from './lib/bili-auto.mjs'

function successfulHandover(input) {
  if (input.tool_name !== 'mcp__unified_console_v4__memory_write' ||
      input.tool_input?.domain !== 'handover') return null
  const response = input.tool_response
  const result = response?.structuredContent
  if (response?.isError || result?.ok !== true || result.dryRun ||
      result.mode === 'dry-run' || !Number.isInteger(result.id)) return null
  return result.id
}

function launchSwitch(session, turn) {
  const worker = fileURLToPath(new URL('./switch-after-stop.mjs', import.meta.url))
  const child = spawn(process.execPath, [worker, session, turn], {
    detached: true, stdio: 'ignore', windowsHide: true,
  })
  child.on('error', () => {})
  child.unref()
}

export function handleHandoverHook(input, {
  config = loadConfig,
  recordHandover = noteHandover,
  getRound = handoverRound,
  launch = launchSwitch,
} = {}) {
  if (typeof input?.cwd !== 'string' || !isAbsolute(input.cwd) ||
      !input.session_id || !input.turn_id) return {}
  const cfg = config()
  if (shouldSkipSubagentPrompt(input, cfg)) return {}
  if (input.hook_event_name === 'PostToolUse' && input.tool_use_id) {
    const id = successfulHandover(input)
    if (id !== null) {
      const workspace = input.tool_input.workspace || input.cwd
      if (typeof workspace === 'string' && isAbsolute(workspace)) {
        recordHandover(cfg, input, id, workspace)
      }
    }
  } else if (input.hook_event_name === 'Stop' && input.stop_hook_active === false && cfg.biliAutoSwitch) {
    const round = getRound(cfg, input.session_id)
    const manual = input.last_assistant_message?.trimEnd().endsWith('【Codex 换会话】')
    if (round?.turn === input.turn_id && round.handover && !round.switched && (round.event || manual)) {
      launch(input.session_id, input.turn_id)
    }
  }
  return {}
}

export function runHandoverHook() {
  let output = {}
  try {
    output = handleHandoverHook(JSON.parse(readFileSync(0, 'utf8')))
  } catch {
    // 不因格式不合法或交接状态暂不可用中断回合。
  }
  process.stdout.write(JSON.stringify(output) + '\n')
}

// realpath 保证 Windows 路径大小写与 junction 不影响旧/新入口识别。
let isEntry = false
try {
  isEntry = Boolean(process.argv[1]) &&
    realpathSync(process.argv[1]) === realpathSync(fileURLToPath(import.meta.url))
} catch { /* 导入者不一定有文件入口 */ }
if (isEntry) runHandoverHook()
