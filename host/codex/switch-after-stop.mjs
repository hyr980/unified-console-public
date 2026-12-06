import { appendFileSync } from 'node:fs'
import { join } from 'node:path'
import { loadConfig } from './lib/codex-config.mjs'
import { handoverRound } from './lib/bili-auto.mjs'
import { switchCodexSession } from './lib/switch-session.mjs'

const [session, turn] = process.argv.slice(2)
const cfg = loadConfig()
async function switchAfterStop() {
  const round = handoverRound(cfg, session)
  if (round?.turn !== turn || !round.handover || round.switched) return
  const response = await fetch(cfg.consoleUrl + '/bindings', { signal: AbortSignal.timeout(3000) })
  if (!response.ok) throw new Error('读取办公室绑定失败：HTTP ' + response.status)
  const { bindings } = await response.json()
  const binding = bindings?.find((item) => item.agentId === 'codex' && item.purpose === 'office')
  return switchCodexSession({ fromSessionId: session, binding })
}

let result
try {
  result = await switchAfterStop()
} catch (error) {
  result = { ok: false, error: error.message }
}
if (result) appendFileSync(join(cfg.stateDir, 'switch-after-stop.jsonl'),
  JSON.stringify({ at: new Date().toISOString(), session, turn, ...result }) + '\n')
