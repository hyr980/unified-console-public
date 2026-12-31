// Single bounded job invoked over stdio by console-mcp. No listener or timers survive the job.
import { loadConfig } from './lib/codex-config.mjs'
import { startWakeServer } from './lib/wake-endpoint.mjs'
import { collectCodexWorkspaces } from './lib/workspaces.mjs'
import { queueDbPath } from './lib/codex-queue.mjs'
import { dotListener } from './lib/dot-member.mjs'
import { join } from 'node:path'

async function run(job) {
  const cfg = loadConfig()
  switch (job.task) {
    case 'config': {
      const dispatch = await startWakeServer({ ...cfg, dispatchOnly: true })
      const status = await dispatch({ method: 'GET', url: '/console/status' })
      return {
        status: status.data, stateDir: cfg.stateDir, dataRoot: cfg.dataRoot,
        callbackPort: cfg.callbackHost === '127.0.0.1' ? cfg.callbackPort : 0,
        consoleUrl: cfg.consoleUrl, transcript: cfg.transcriptIngestEnabled,
        identity: { id: cfg.agentId, nick: cfg.nick, model: cfg.model, wakeQueueDb: queueDbPath(cfg) },
        workspaces: collectCodexWorkspaces(cfg.codexHome)
      }
    }
    case 'usage': {
      const { reportCodexUsage } = await import('./lib/usage-reporter.mjs')
      await reportCodexUsage(cfg)
      return {}
    }
    case 'transcript': {
      const { createCodexTranscriptCollector } = await import('./lib/transcript-collector.mjs')
      await createCodexTranscriptCollector({
        agentId: cfg.agentId, memoryUrl: cfg.memoryUrl, codexHome: cfg.codexHome,
        stateFile: process.env.CONSOLE_CODEX_TRANSCRIPT_STATE || join(cfg.stateDir, 'transcript-collector-state.json'),
      }).scanOnce()
      return {}
    }
    case 'callback': {
      const dot = dotListener(cfg, job.host, job.key)
      const claimed = new Set(job.claimed)
      const dispatch = await startWakeServer({ ...cfg, dispatchOnly: true, claimed, dotWake: dot.wake })
      const result = await dispatch(job.request, job.body)
      return { ...result, claimed: [...claimed] }
    }
    default: throw Error('Unknown Codex host job')
  }
}

let input = ''
process.stdin.setEncoding('utf8')
for await (const chunk of process.stdin) input += chunk
try {
  const result = await run(JSON.parse(input))
  process.stdout.write(JSON.stringify(result))
} catch {
  process.exitCode = 1
}
