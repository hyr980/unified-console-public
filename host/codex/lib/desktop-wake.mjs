import { startWakeServer, registerWithConsole } from './wake-endpoint.mjs'

// One callback listener per Codex host (official `codex queue` CLI wake, no app-server proxy required).
// Other MCP sessions retry ownership if the owning MCP session exits.
export function attachDesktopWake(cfg, warn = message => console.error('[codex-wake]', message)) {
  if (!cfg.callbackPort || cfg.callbackHost !== '127.0.0.1') return () => {}
  let endpoint, timer, stopped = false
  async function tick() {
    let delay = 5000
    try {
      if (!endpoint) {
        if (stopped) return
        const listener = await startWakeServer({ ...cfg, claimed: new Set() })
        if (stopped) return await listener.close()
        if (listener.reused) return
        if (!listener.server) throw new Error('callback unavailable')
        endpoint = listener
      }
      const result = await registerWithConsole(cfg, endpoint.hostPort)
      if (result.ok) delay = 60000
      else warn('registration failed: ' + result.status)
    } catch (err) { warn(err.message) }
    finally {
      if (!stopped) timer = setTimeout(tick, delay).unref()
    }
  }
  void tick()
  return async () => {
    stopped = true
    clearTimeout(timer)
    await endpoint?.close()
  }
}
