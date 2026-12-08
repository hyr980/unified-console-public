import assert from 'node:assert/strict'
import { buildToolCheckEvent, hashWorkspaceKey, renderMoodText } from './emotion.mjs'

// 1. Calm / empty / error responses stay silent
assert.equal(renderMoodText(null), '')
assert.equal(renderMoodText({ ok: false }), '')
assert.equal(renderMoodText({ ok: true, empty: true, episodes: 0 }), '')
assert.equal(
  renderMoodText({
    ok: true,
    episodes: 0,
    episodeView: { count: 0, activeCount: 0, empty: true, items: [], rendered: '' },
  }),
  '',
)

// 2. Explicit episodeView renders natural Chinese with real cause & time warmth
const rendered = renderMoodText({
  ok: true,
  episodes: 3,
  episodeView: {
    count: 3,
    activeCount: 1,
    empty: false,
    items: [
      {
        emotion: 'relieved',
        zh: '如释重负',
        intensity: 0.52,
        ageMinutes: 12,
        causeZh: '卡了 3 次的cargo test 检查刚跑通',
      },
    ],
    rendered: '当前心境余温：很如释重负（卡了 3 次的cargo test 检查刚跑通，12分钟前）',
  },
})
assert.equal(rendered, '当前心境余温：很如释重负（卡了 3 次的cargo test 检查刚跑通，12分钟前）')

// 3. Negative regression: 3 different cargo test scopes MUST produce 3 distinct checkKeys
const c1 = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cargo test -p console-memory' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: true,
  errorCode: 'E0308',
})
const c2 = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cargo test --test emotion_v3_check' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: false,
})
const c3 = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cargo test' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: false,
})
assert.match(c1.checkKey, /^v2:cmd:[0-9a-f]{16}$/)
assert.match(c2.checkKey, /^v2:cmd:[0-9a-f]{16}$/)
assert.match(c3.checkKey, /^v2:cmd:[0-9a-f]{16}$/)
assert.notEqual(c1.checkKey, c2.checkKey, 'package test vs --test target must not collide')
assert.notEqual(c1.checkKey, c3.checkKey, 'package test vs bare cargo test must not collide')
assert.notEqual(c2.checkKey, c3.checkKey, '--test target vs bare cargo test must not collide')
// Safe label contains NO raw crate/flag/path
assert.equal(c1.checkLabel, 'cargo test 检查')
assert.ok(!c1.checkKey.includes('console-memory') && !c1.checkKey.includes('project-a'))

// 4. Positive regression: exact same cargo scope across two different errorCodes then pass
const sameFail1 = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cargo test -p console-memory' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: true,
  errorCode: 'E0308',
})
const sameFail2 = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cargo test --package console-memory --nocapture' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: true,
  errorCode: 'E0425',
})
const samePass = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cd rust && cargo test -p console-memory' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: false,
})
const samePassExactDir = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cargo test -p console-memory' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: false,
})
assert.equal(sameFail1.checkKey, sameFail2.checkKey, 'same scope across different errorCodes must match')
assert.equal(sameFail1.checkKey, samePassExactDir.checkKey, 'same scope pass must match fail')
assert.notEqual(sameFail1.checkKey, samePass.checkKey, 'different effective cwd (rust subdir) must not collide')

// 5. Different working directories / workspaces must NOT collide
const dirA = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cargo test -p console-memory' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: true,
})
const dirB = buildToolCheckEvent({
  toolName: 'bash',
  toolInput: { command: 'cargo test -p console-memory' },
  cwd: '/repo/project-b',
  workspace: '/repo/project-b',
  isError: false,
})
assert.notEqual(dirA.checkKey, dirB.checkKey)
assert.notEqual(hashWorkspaceKey('/repo/project-a'), hashWorkspaceKey('/repo/project-b'))
assert.match(hashWorkspaceKey('/repo/project-a'), /^ws:[0-9a-f]{16}$/)

// 6. Same-basename files in different directories must NOT collide, and no raw path leaks
const fileA = buildToolCheckEvent({
  toolName: 'edit_file',
  toolInput: { path: 'src/a/emotion.rs' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: true,
})
const fileB = buildToolCheckEvent({
  toolName: 'edit_file',
  toolInput: { path: 'src/b/emotion.rs' },
  cwd: '/repo/project-a',
  workspace: '/repo/project-a',
  isError: false,
})
assert.match(fileA.checkKey, /^v2:file:[0-9a-f]{16}$/)
assert.match(fileB.checkKey, /^v2:file:[0-9a-f]{16}$/)
assert.notEqual(fileA.checkKey, fileB.checkKey, 'same basename in different dirs must not collide')
assert.equal(fileA.checkLabel, '文件修改')
assert.ok(!fileA.checkKey.includes('emotion.rs'))

// 7. Same MCP tool on different objects must NOT collide; missing object stays null
const mcpMain = buildToolCheckEvent({
  toolName: 'mcp_call',
  toolInput: { ToolName: 'unity_compile', Arguments: { scene: 'MainScene' } },
  cwd: '/repo/vr',
  workspace: '/repo/vr',
  isError: true,
})
const mcpLobby = buildToolCheckEvent({
  toolName: 'mcp_call',
  toolInput: { ToolName: 'unity_compile', Arguments: { scene: 'LobbyScene' } },
  cwd: '/repo/vr',
  workspace: '/repo/vr',
  isError: false,
})
const mcpNoTarget = buildToolCheckEvent({
  toolName: 'mcp_call',
  toolInput: { ToolName: 'unity_compile', Arguments: {} },
  cwd: '/repo/vr',
  workspace: '/repo/vr',
  isError: true,
})
assert.match(mcpMain.checkKey, /^v2:mcp:[0-9a-f]{16}$/)
assert.match(mcpLobby.checkKey, /^v2:mcp:[0-9a-f]{16}$/)
assert.notEqual(mcpMain.checkKey, mcpLobby.checkKey, 'different MCP objects must not collide')
assert.equal(mcpMain.checkLabel, 'MCP 检查')
assert.equal(mcpNoTarget.checkKey, null, 'MCP tool without concrete object must stay silent')

// 8. Unsafe command chains, missing cwd, secrets, or read-only tools must stay null
assert.equal(
  buildToolCheckEvent({ toolName: 'bash', toolInput: { command: 'cargo test -p console-memory' }, isError: true }).checkKey,
  null,
  'missing cwd must stay silent',
)
assert.equal(
  buildToolCheckEvent({ toolName: 'bash', toolInput: { command: 'cargo test | tee out.log' }, cwd: '/repo', isError: true }).checkKey,
  null,
  'piped command chain must stay silent',
)
assert.equal(
  buildToolCheckEvent({ toolName: 'bash', toolInput: { command: 'cargo test && echo done' }, cwd: '/repo', isError: true }).checkKey,
  null,
  'multi-command chain must stay silent',
)
assert.equal(
  buildToolCheckEvent({ toolName: 'bash', toolInput: { command: 'API_TOKEN=sk-123 cargo test' }, cwd: '/repo', isError: true }).checkKey,
  null,
  'secret env var command must stay silent',
)
assert.equal(
  buildToolCheckEvent({ toolName: 'edit_file', toolInput: { path: 'src/emotion.rs' }, isError: true }).checkKey,
  null,
  'relative file path without cwd must stay silent',
)
assert.equal(
  buildToolCheckEvent({ toolName: 'view_file', toolInput: { path: '/repo/a.rs' }, cwd: '/repo', isError: false }).checkKey,
  null,
)

// 9. Host-provided stable checkId takes precedence and is hashed safely
const hostId = buildToolCheckEvent({
  toolName: 'custom_runner',
  checkId: 'ci-job-memory-unit',
  checkLabel: '记忆单元测试',
  workspace: '/repo/project-a',
  isError: false,
})
assert.match(hostId.checkKey, /^v2:id:[0-9a-f]{16}$/)
assert.equal(hostId.checkLabel, '记忆单元测试')

// 10. Windows mixed-case workspace parity & Antigravity write_file/edit_file PascalCase Path
assert.equal(
  hashWorkspaceKey('D:\\Unified-Console\\SubDir\\'),
  hashWorkspaceKey('d:/unified-console/subdir'),
  'Windows drive paths must normalize full case consistently with Rust sanitize_workspace_key',
)
const agyWriteA = buildToolCheckEvent({
  toolName: 'write_file',
  toolInput: { Path: 'D:\\Repo\\Src\\A\\emotion.rs' },
  cwd: 'd:\\repo',
  workspace: 'D:\\Repo',
  isError: true,
})
const agyEditA = buildToolCheckEvent({
  toolName: 'edit_file',
  toolInput: { Path: 'd:/repo/src/a/emotion.rs' },
  cwd: 'D:\\Repo',
  workspace: 'd:/repo',
  isError: false,
})
const agyWriteB = buildToolCheckEvent({
  toolName: 'write_file',
  toolInput: { Path: 'D:\\Repo\\Src\\B\\emotion.rs' },
  cwd: 'D:\\Repo',
  workspace: 'D:\\Repo',
  isError: false,
})
assert.match(agyWriteA.checkKey, /^v2:file:[0-9a-f]{16}$/)
assert.equal(agyWriteA.checkKey, agyEditA.checkKey, 'write_file and edit_file on same Windows path must match')
assert.notEqual(agyWriteA.checkKey, agyWriteB.checkKey, 'different dirs on Windows must not collide')

console.log('shared/emotion.test.mjs: ALL PASSED')
