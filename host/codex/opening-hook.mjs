import { readFileSync } from 'node:fs'
import { OPENING_FALLBACK } from '../../shared/opening.mjs'
import { withSessionHint } from '../../shared/session-hint.mjs'
import { loadConfig } from './lib/codex-config.mjs'
import { shouldSkipSubagentPrompt } from './lib/prompt-scope.mjs'

export async function handleOpening(input, { cfg = loadConfig(), fetchImpl = fetch, timeoutMs = 1500 } = {}) {
  if (input?.hook_event_name !== 'SessionStart' || !input.session_id
      || !['startup', 'clear', 'fork'].includes(input.source)) return {}
  if (shouldSkipSubagentPrompt(input, cfg)) return {}
  const sessionId = String(input.session_id).slice(0, 128)
  let text = withSessionHint(sessionId, OPENING_FALLBACK)
  try {
    const response = await fetchImpl(`http://${cfg.consoleHost}:${cfg.memoryPort}/inject`, {
      headers: { 'x-mem3-agent': cfg.agentId },
      signal: AbortSignal.timeout(timeoutMs),
    })
    if (response.ok) {
      const opening = await response.json()
      if (opening?.ok === true && opening.agentId === cfg.agentId && typeof opening.text === 'string' && opening.text.trim()) {
        text = withSessionHint(sessionId, opening.text)
      }
    }
  } catch { /* Memory service failure must not block Codex startup. */ }
  return { hookSpecificOutput: { hookEventName: 'SessionStart', additionalContext: text } }
}

let output = {}
try { output = await handleOpening(JSON.parse(readFileSync(0, 'utf8'))) } catch { /* Invalid hook input. */ }
process.stdout.write(JSON.stringify(output) + '\n')
