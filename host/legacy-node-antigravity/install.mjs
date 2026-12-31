import { mkdirSync, writeFileSync, readFileSync, existsSync, unlinkSync } from 'node:fs'
import { execFileSync } from 'node:child_process'
import os from 'node:os'
import { join, resolve } from 'node:path'
import { DEFAULTS, HOST_PLUGIN_ROOT, REPO_ROOT } from './lib/config.mjs'
// ⚠️ hostproof 端口从正本读（见 shared/hostproof-ports.mjs 文件头）：
//    原来这里手写 19396/19399/19398，其中 19396 是抖音生产默认、19397 是 DSH 门牌号
//    ⇒ 2026-12-05 整段挪到 19370~19374，这里是那组端口的第二个出口，必须跟着正本走。
import { HOSTPROOF_PORTS } from '../../shared/hostproof-ports.mjs'

const PROFILES = {
  hostproof: {
    agentId: 'antigravity',
    nick: 'Antigravity',
    model: 'gemini',
    consoleHost: '127.0.0.1',
    consolePort: HOSTPROOF_PORTS.CONSOLE_PORT,
    officePort: HOSTPROOF_PORTS.OFFICE_PORT,
    memoryPort: HOSTPROOF_PORTS.MEM3_PORT,
    mediaPort: HOSTPROOF_PORTS.MEDIA_PORT,
    dataRoot: join(REPO_ROOT, '.dev', 'hostproof', 'data'),
    callbackPort: 19392,
    injectBudget: 8000,
    injectWaitMs: 1500,
    emotionReport: true,
    autoEnsure: true,
    autoStartSupervisor: false,
  },
  prod: {
    agentId: 'antigravity',
    nick: 'Antigravity',
    model: 'gemini',
    consoleHost: '127.0.0.1',
    consolePort: 19395,
    officePort: 8787,
    memoryPort: 19391,
    // ⚠️ 这两个必须显式写：`effectiveConfig` 是 `{...DEFAULTS, ...profile}`，
    //    而 DEFAULTS 里的 bili/douyin 是**hostproof** 的号（跟 consolePort 一样是联调那组）。
    //    不写就会让 prod 继承联调端口 ⇒ 装成生产却在打 19373/19374，两套都连不上。
    mediaPort: 19394,
    dataRoot: join(REPO_ROOT, 'data'),
    callbackPort: 19392,
    injectBudget: 8000,
    injectWaitMs: 1500,
    emotionReport: true,
    autoEnsure: true,
    autoStartSupervisor: false,
  },
}

const profileArg = process.argv.find((a) => a.startsWith('--profile='))
const profileName = profileArg ? profileArg.split('=')[1] : 'hostproof'

// `--data-root=`：显式指定数据根。必须在取 `profile` 之前处理。
//
// 从安装目录接入时，将 <安装目录>/local/data 显式传给宿主。
const dataRootArg = process.argv.find((a) => a.startsWith('--data-root='))
if (dataRootArg && PROFILES[profileName]) {
  PROFILES[profileName] = { ...PROFILES[profileName], dataRoot: dataRootArg.slice('--data-root='.length) }
}

const profile = PROFILES[profileName]
if (!profile) {
  throw new Error(`Unknown profile: ${profileName}. Expected hostproof | prod`)
}

const targetArg = process.argv.find((a) => a.startsWith('--target='))
const targetDir = targetArg
  ? targetArg.split('=')[1]
  : join(os.homedir(), '.gemini', 'config', 'plugins', 'unified-console')

/**
 * 写进 `config.json` 的最终配置。
 *
 * ⚠️⚠️ **必须从 `DEFAULTS` 展开，不能用上面写死的那份**（2026-11-22 实撞）：
 *    原来只写 `PROFILES[profile]` 手列的那十几个字段 ⇒
 *    后来在 `config.mjs` 的 `DEFAULTS` 里新加的项（`biliAutoHandover` /
 *    `biliAutoThresholdPercent` / `biliAutoSwitch` / `conversationsDir`）
 *    **一个都没进 config.json** ⇒ 用户在配置里看不见、想关只能改代码。
 *    那次是"装完发现配置还是旧的"才揪出来 —— 判据：装完 grep config.json 看有没有新键。
 *
 * ⇒ 现在：`DEFAULTS` 打底 + profile 覆盖端口/数据根那几项。
 *    以后再加配置项，只改 `DEFAULTS` 一处，装完自然就在。
 */
const effectiveConfig = { ...DEFAULTS, ...profile }
// Fresh installs must opt in. On an upgrade, retain an explicit opt-in only
// for the same already-authorized UC data root and agent, not a new profile.
try {
  const old = JSON.parse(readFileSync(join(targetDir, 'config.json'), 'utf8'))
  const canon = p => process.platform === 'win32' ? resolve(p).toLowerCase() : resolve(p)
  const sameScope = old.agentId === effectiveConfig.agentId &&
    typeof old.dataRoot === 'string' && old.dataRoot.trim() &&
    canon(old.dataRoot) === canon(effectiveConfig.dataRoot)
  if (sameScope) {
    if (old.transcriptIngestEnabled === true) {
      effectiveConfig.transcriptIngestEnabled = true
    }
    if (typeof old.unifiedRecallEnabled === 'boolean') {
      effectiveConfig.unifiedRecallEnabled = old.unifiedRecallEnabled
    }
    if (typeof old.subagentPromptFilter === 'boolean') {
      effectiveConfig.subagentPromptFilter = old.subagentPromptFilter
    }
    if (typeof old.summariesDbPath === 'string' && old.summariesDbPath.trim()) {
      effectiveConfig.summariesDbPath = old.summariesDbPath.trim()
    }
  }
} catch { /* missing/invalid previous configuration: keep defaults */ }

const nodeBin = process.execPath
const mcpEntry = join(HOST_PLUGIN_ROOT, 'mcp-entry.mjs')
const hookEntry = join(HOST_PLUGIN_ROOT, 'hooks', 'hook.mjs')
const isWin = process.platform === 'win32'
const mcpExeName = isWin ? 'console-mcp.exe' : 'console-mcp'
const probeAgyHost = (path) => {
  if (!existsSync(path)) return ''
  try {
    return execFileSync(path, ['--probe-antigravity-host'], {
      windowsHide: true, timeout: 3000, encoding: 'utf8', input: '',
      env: { ...process.env, CONSOLE_NO_AUTO_ENSURE: '1', CONSOLE_PORT: '1' },
      stdio: ['pipe', 'pipe', 'ignore'],
    }).trim()
  } catch { return '' }
}
const agyRustBin = ['bin', 'rust/target/release', 'rust/target/debug']
  .map((dir) => join(REPO_ROOT, dir, mcpExeName))
  .find((p) => probeAgyHost(p) === 'uc-antigravity-host-v2') || ''
const pureRust = Boolean(agyRustBin)
// On Windows, Antigravity executes hooks.json commands via `cmd /c <command>`,
// and Go's os/exec escapes embedded `"` to `\"` which cmd.exe rejects.
// Use a quote-free relative launcher in targetDir so paths with spaces or non-ASCII work cleanly.
const hookCommand = isWin
  ? 'run-hook.cmd'
  : (pureRust ? `"${agyRustBin}" --antigravity-hook` : `"${nodeBin}" "${hookEntry}"`)

mkdirSync(join(targetDir, 'skills', 'unified-console'), { recursive: true })
mkdirSync(join(targetDir, 'rules'), { recursive: true })

const pluginJson = {
  name: 'unified-console',
  displayName: 'Unified Console 4.0',
  description: 'Unified Console 4.0 adapter for Antigravity: unified MCP tools, real session registration/binding, first-turn snapshot, turn emotion reporting, and queued office notifications.',
  suggestedPrompts: [
    'Check unified console status, registered sessions, and my office binding',
    'Register and bind this Antigravity conversation to office',
    'Check office messages and active tasks in unified console',
  ],
}

const mcpConfigJson = {
  mcpServers: {
    unified_console_v4: {
      command: pureRust ? agyRustBin : nodeBin,
      args: pureRust ? ['--antigravity-host'] : [mcpEntry],
      env: {
        CONSOLE_AGENT_ID: profile.agentId,
        CONSOLE_PORT: String(profile.consolePort),
        OFFICE_PORT: String(profile.officePort),
        MEM3_PORT: String(profile.memoryPort),
        MEDIA_PORT: String(profile.mediaPort),
        CONSOLE_DATA_ROOT: profile.dataRoot,
        CONSOLE_CALLBACK_PORT: String(profile.callbackPort),
        ...(pureRust ? { CONSOLE_ANTIGRAVITY_CONFIG: join(targetDir, 'config.json') } : {}),
      },
    },
  },
}

const hooksJson = {
  'unified-console-lifecycle': {
    SessionStart: [
      { type: 'command', command: hookCommand, timeout: 10 },
    ],
    PreInvocation: [
      { type: 'command', command: hookCommand, timeout: 10 },
    ],
    PostToolUse: [
      {
        matcher: '*',
        hooks: [
          { type: 'command', command: hookCommand, timeout: 5 },
        ],
      },
    ],
    PostInvocation: [
      { type: 'command', command: hookCommand, timeout: 10 },
    ],
    Stop: [
      { type: 'command', command: hookCommand, timeout: 10 },
    ],
  },
}

const rulesMd = `Unified Console 4.0 is active (\`agentId=${profile.agentId}\`).
- New sessions: follow the built-in locked opening rules injected at the top of the permanent layer (source: \`${join(REPO_ROOT, 'prompts', 'opening.md')}\`) for identity, handover, Office v2, and Git attribution.
- For Office v2, use your real registered \`sessionId\` and workspace room slot: bind or hand over your own slot via \`console_bind_session({purpose:"office", sessionId, roomId?, workspace?, expectedOldSession?})\` (or \`office_call({tool:"bind_session", ...})\`) when authorized; read exact v2 notifications via \`office_call(tool="read_message", args={msgId})\`, list recent room history via \`office_call(tool="list_messages", args={roomId, limit: 10})\`, and always pass your real \`sessionId\` + explicit \`mentions\` / \`replyPolicy\` on \`send\` / \`reply\`. \`garden\` / \`media\` continue using their own \`purpose\`.
- Use UC's resident \`git_call\` (see \`git_ops\`) for all Git write operations (commit, branch, worktree, merge, push) so local attribution is preserved.
- Proactively persist learned general rules/fixes into persistent rules.
`

const skillMd = `---
name: unified-console
description: Operate Unified Console 4.0 tools, Office v2 rooms, Git attribution, and session hooks in Antigravity.
---

# Unified Console 4.0 (Antigravity)

1. **Check status & identity**: call \`console_status\` and \`console_whoami\`.
2. **Session & room slot**: use the real \`sessionId\` injected by SessionStart/PreInvocation (or \`ANTIGRAVITY_CONVERSATION_ID\`). When authorized to join or take over a workspace room, call \`console_bind_session({purpose:"office", sessionId, roomId?, workspace?, expectedOldSession?})\` or \`office_call({tool:"bind_session", ...})\` (\`garden\` / \`media\` keep their own \`purpose\`).
3. **Office v2 messaging & wake**:
   - Read exact v2 notifications with \`office_call(tool="read_message", args={msgId})\`; read recent room history with \`office_call(tool="list_messages", args={roomId, limit: 10})\` (discover rooms via \`list_rooms\`, default \`room_lobby\`; read legacy archive with \`archive_read\`).
   - When calling \`send\` or \`reply\`, pass \`roomId\`, your real \`sessionId\`, explicit \`mentions\` (use [] with none only for a room note), and \`replyPolicy\` (\`none\` | \`silent\` | \`needed\`). silent defers until the next directed read in this room (check silentMessages), none wakes without a reply, needed wakes and requests a reply.
   - Idle wakes are delivered via \`nudge.mjs\` + \`GET /console/wake/receipt\` read-only verification. Diagnostic CLI: \`node ${join(HOST_PLUGIN_ROOT, 'cli.mjs')} queue\` / \`ack <sessionId> <eventId>\`.
4. **Git & Worktree**: run Git write ops (\`commit\`, \`branch_*\`, \`worktree_*\`, \`merge*\`, \`push\`) through \`git_call\` (see \`git_ops\`) to keep local attribution.
5. **Shared memory & handover**: use \`memory_search\`, \`memory_get\`, \`memory_write\`, \`memory_call\`. Keep private permanent layer untouched unless explicitly instructed.
`

const readmeMd = `# Unified Console 4.0 Antigravity Plugin

Installed profile: \`${profileName}\`
- Agent ID: \`${profile.agentId}\`
- Control Port: \`${profile.consolePort}\`
- Office Port: \`${profile.officePort}\`
- Memory Port: \`${profile.memoryPort}\`
- Data Root: \`${profile.dataRoot}\`
- Host Callback Port: \`${profile.callbackPort}\`
`

writeFileSync(join(targetDir, 'plugin.json'), JSON.stringify(pluginJson, null, 2) + '\n', 'utf8')
writeFileSync(join(targetDir, 'config.json'), JSON.stringify(effectiveConfig, null, 2) + '\n', 'utf8')
writeFileSync(join(targetDir, 'mcp_config.json'), JSON.stringify(mcpConfigJson, null, 2) + '\n', 'utf8')
writeFileSync(join(targetDir, 'hooks.json'), JSON.stringify(hooksJson, null, 2) + '\n', 'utf8')
if (isWin) {
  if (pureRust) {
    const runHookCmd = `@echo off\r\nset "CONSOLE_ANTIGRAVITY_CONFIG=%~dp0config.json"\r\n"${agyRustBin}" --antigravity-hook\r\n`
    writeFileSync(join(targetDir, 'run-hook.cmd'), runHookCmd, 'utf8')
    try { if (existsSync(join(targetDir, 'hook-shim.mjs'))) unlinkSync(join(targetDir, 'hook-shim.mjs')) } catch { /* ignore */ }
  } else {
    const hookShimJs = `import { pathToFileURL } from 'node:url'\nawait import(pathToFileURL(${JSON.stringify(hookEntry)}).href)\n`
    const runHookCmd = `@echo off\r\n"${nodeBin}" "%~dp0hook-shim.mjs"\r\n`
    writeFileSync(join(targetDir, 'hook-shim.mjs'), hookShimJs, 'utf8')
    writeFileSync(join(targetDir, 'run-hook.cmd'), runHookCmd, 'utf8')
  }
}
writeFileSync(join(targetDir, 'rules', 'AGENTS.md'), rulesMd, 'utf8')
writeFileSync(join(targetDir, 'skills', 'unified-console', 'SKILL.md'), skillMd, 'utf8')
writeFileSync(join(targetDir, 'README.md'), readmeMd, 'utf8')

// ⚠️ 不把安装后的 config.json 写回仓库 host/antigravity/：
//    那份配置里 dataRoot 是**本机绝对路径**，写回就等于把本机目录固化进源码，
//    发行版会带着别人的盘符走。仓库里的 config.json 只留可移植的相对默认值。
//    需要直接跑 CLI 时，用 `--profile=prod` 装一次，或用 CONSOLE_ANTIGRAVITY_CONFIG 指定配置。

console.log(JSON.stringify({
  ok: true,
  profile: profileName,
  runtime: pureRust ? 'rust' : 'node',
  targetDir,
  files: [
    'plugin.json',
    'config.json',
    'mcp_config.json',
    'hooks.json',
    ...(isWin ? (pureRust ? ['run-hook.cmd'] : ['hook-shim.mjs', 'run-hook.cmd']) : []),
    'rules/AGENTS.md',
    'skills/unified-console/SKILL.md',
    'README.md',
  ],
}, null, 2))
