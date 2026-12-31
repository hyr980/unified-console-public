// The CLI owns login and refresh. Keep its current authorization inside this process.
import { spawn } from 'node:child_process'
import { createInterface } from 'node:readline'
import { createHash } from 'node:crypto'

async function login(cfg) {
  const child = spawn(cfg.codexExe, ['app-server', '--listen', 'stdio://'], {
    env: { ...process.env, CODEX_HOME: cfg.codexHome },
    windowsHide: true, stdio: ['pipe', 'pipe', 'ignore']
  })
  const timer = setTimeout(() => child.kill(), 8000)
  const lines = createInterface({ input: child.stdout })
  child.on('error', () => lines.close())
  child.stdin.on('error', () => lines.close())
  function write(message) {
    child.stdin.write(JSON.stringify(message) + '\n')
  }
  try {
    write({ id: 1, method: 'initialize', params: { clientInfo: { name: 'uc_dot', version: '1.0' } } })
    for await (const line of lines) {
      const response = JSON.parse(line)
      if (response.id === 1 && response.result) {
        write({ method: 'initialized' })
        write({ id: 2, method: 'getAuthStatus', params: { includeToken: true, refreshToken: false } })
      } else if (response.id === 2) {
        const status = response.result
        if (status?.authMethod !== 'chatgpt' || !status.authToken) break
        return status.authToken
      } else if (response.error) break
    }
    throw Error('Dot requires a local ChatGPT login')
  } finally {
    clearTimeout(timer)
    lines.close()
    child.kill()
  }
}

export async function openPrimary(cfg, authenticate = login, request = fetch) {
  const token = await authenticate(cfg)
  const claims = JSON.parse(Buffer.from(token.split('.')[1], 'base64url').toString())
  const auth = claims['https://api.openai.com/auth']
  const account = auth?.chatgpt_account_id
  const user = auth?.chatgpt_user_id || auth?.user_id
  if (!account || !user) throw Error('Missing ChatGPT identity')
  async function api(path, body) {
    const response = await request('https://chatgpt.com/backend-api' + path, {
      redirect: 'error', signal: AbortSignal.timeout(8000),
      method: body ? 'POST' : 'GET',
      headers: { Authorization: 'Bearer ' + token, 'ChatGPT-Account-Id': account,
        'Content-Type': 'application/json' },
      body: body ? JSON.stringify(body) : undefined
    })
    if (!response.ok) throw Error('Dot HTTP ' + response.status)
    return response.json()
  }
  const { profile } = await api('/tbo/primary')
  const room = profile?.messaging_room_id
  if (!profile?.id || profile.is_paused || profile.scope === 'shared' || profile.is_primary === false ||
      !(/^[0-9a-f]{32}$/i.test(room) || /^[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/i.test(room))) {
    throw Error('Personal Dot unavailable')
  }
  const identity = createHash('sha256').update(JSON.stringify([account, user, profile.id])).digest('hex')
  const messages = '/messaging/rooms/' + room + '/messages'
  return {
    identity, name: profile.display_name || 'Dot',
    async send(text, id) {
      try {
        const reply = await api(messages, {
          content: { text, attachments: [] }, request_id: id, idempotency_token: id
        })
        if (reply.request_id === id) return 'accepted'
      } catch { /* A lost response can still mean the message was committed. */ }
      try {
        const page = await api(messages + '?limit=20')
        if (page.items.some(message => message.request_id === id)) return 'accepted'
      } catch { /* No second submission on an ambiguous result. */ }
      return 'unknown'
    }
  }
}
