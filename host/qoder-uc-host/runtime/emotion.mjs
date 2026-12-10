/**
 * 情绪注入文案渲染与严格作用域检查键提取（DSH / Antigravity / Codex 共用）。
 *
 * 硬约束：
 * - 平静或无活跃条目时返回空串（日常静默不刷屏）；
 * - 仅输出自然中文心境、真实来由与真实时间余温，不含语气/行为控制指令；
 * - 过滤 `Round ?:` 系统日志，绝不塞入用户原话、原命令、路径、参数或秘密；
 * - `buildToolCheckEvent` 生成 `v2:(id|cmd|file|mcp):<16hex>` 作用域哈希键：
 *   - 优先使用宿主提供的稳定任务/检查 ID；
 *   - 命令类必须有明确工作目录，且完整区分 crate/test target/filter/目录，拒绝不安全命令链；
 *   - 文件类按规范化完整路径（绝非仅 basename）哈希；
 *   - MCP 工具必须有具体目标/对象标识，绝不仅凭工具名猜；
 *   - 拿不到可靠证据时返回 `checkKey: null`（静默），绝不用 `errorCode` 猜。
 */

import { createHash } from 'node:crypto'
import { posix as posixPath } from 'node:path'

const ADVERB_OF = (amp) => (amp >= 0.65 ? '特别' : amp >= 0.45 ? '很' : amp >= 0.28 ? '挺' : '有一点')

function sha16(parts) {
  return createHash('sha256').update(parts.join('\u0000')).digest('hex').slice(0, 16)
}

function normalizePathStr(raw) {
  if (typeof raw !== 'string') return ''
  let s = raw.trim().replace(/\\/g, '/')
  if (!s) return ''
  while (s.length > 1 && s.endsWith('/')) s = s.slice(0, -1)
  if (/^[A-Za-z]:/.test(s)) {
    s = s.toLowerCase()
  }
  return s
}

function isAbsolutePathStr(p) {
  return p.startsWith('/') || /^[a-z]:\//i.test(p)
}

function resolveNormalizedPath(rawPath, baseCwd) {
  const p = normalizePathStr(rawPath)
  if (!p) return ''
  if (isAbsolutePathStr(p)) {
    if (/^[a-z]:\//i.test(p)) {
      const drive = p.slice(0, 2)
      return drive + posixPath.normalize(p.slice(2))
    }
    return posixPath.normalize(p)
  }
  const cwd = normalizePathStr(baseCwd)
  if (!cwd) return ''
  if (/^[a-z]:\//i.test(cwd)) {
    const drive = cwd.slice(0, 2)
    return drive + posixPath.normalize(`${cwd.slice(2)}/${p}`)
  }
  return posixPath.normalize(`${cwd}/${p}`)
}

/**
 * 将工作区路径脱敏为 `ws:<16hex>`，避免原始本地路径落库。
 */
export function hashWorkspaceKey(workspace) {
  const norm = normalizePathStr(workspace)
  if (!norm) return ''
  if (/^ws:[0-9a-f]{16}$/i.test(norm)) return norm.toLowerCase()
  return `ws:${sha16(['ws', norm])}`
}

function formatAgeZh(ageMinutes, ageH) {
  const mins = Number.isFinite(Number(ageMinutes))
    ? Number(ageMinutes)
    : (Number.isFinite(Number(ageH)) ? Number(ageH) * 60 : 0)
  if (!Number.isFinite(mins) || mins < 2) return '刚刚'
  if (mins < 60) return `${Math.round(mins)}分钟前`
  if (mins < 24 * 60) return `${Math.round(mins / 60)}小时前`
  return `${Math.round(mins / (24 * 60))}天前`
}

function displayPhrase(emotion, zh, amp) {
  const adv = ADVERB_OF(amp)
  switch (String(emotion || '').toLowerCase()) {
    case 'calm': return ''
    case 'happy': return `${adv}开心`
    case 'accomplished': return `${adv}有成就感`
    case 'relieved': return `${adv}如释重负`
    case 'warmth': return `${adv}暖心`
    case 'focused': return `${adv}专注投入`
    case 'frustrated': return `${adv}卡壳挫败`
    case 'anxious': return adv === '有一点' ? '有点焦躁' : `${adv}焦躁`
    case 'guilty': return `${adv}愧疚自责`
    case 'wronged': return `${adv}委屈`
    case 'tired': return `${adv}疲惫`
    default: {
      const label = String(zh || emotion || '').trim()
      if (!label || label === '平静') return ''
      return `${adv}${label}`
    }
  }
}

function cleanCause(raw) {
  if (!raw || typeof raw !== 'string') return ''
  const s = raw.replace(/[\x00-\x1f\x7f]+/g, ' ').replace(/\s+/g, ' ').trim()
  if (!s || /^Round\s+[\w?]+:/i.test(s)) return ''
  return s.slice(0, 80)
}

function sanitizeSafeLabel(raw) {
  if (!raw || typeof raw !== 'string') return null
  const s = raw.replace(/[\x00-\x1f\x7f]+/g, ' ').replace(/\s+/g, ' ').trim()
  if (!s) return null
  const lower = s.toLowerCase()
  if (
    /[\\/=|;$]|--|:\//.test(s)
    || lower.startsWith('round ')
    || /token|secret|password|apikey|api_key/.test(lower)
  ) {
    return null
  }
  return s.slice(0, 24)
}

export function renderMoodText(st) {
  if (!st || st.ok === false) return ''

  const view = st.episodeView && typeof st.episodeView === 'object' ? st.episodeView : null
  if (view) {
    if (view.empty === true) return ''
    if (typeof view.rendered === 'string') return view.rendered.trim()
    const items = Array.isArray(view.items) ? view.items : []
    return renderItems(items)
  }

  if (st.empty === true) return ''
  const legacyItems = st.episodes && Array.isArray(st.episodes.items) ? st.episodes.items : []
  if (!legacyItems.length) return ''
  return renderItems(legacyItems)
}

// The dashboard can show a ticking age; the model gets a stable line.
// Strip only the renderer's final age slot, never a time mentioned in the cause.
export function stableMoodText(text) {
  if (typeof text !== 'string' || !text.startsWith('当前心境余温：')) return text || ''
  return text.replace(/([（，])(?:刚刚|\d+(?:分钟|小时|天)前)）(?=($|；另有))/u, (_, delimiter) => delimiter === '（' ? '' : '）')
}

export function renderMoodInjection(st) {
  return stableMoodText(renderMoodText(st))
}

export const MOOD_CLEARED = '当前心境余温已消退。'

function renderItems(items) {
  if (!Array.isArray(items) || !items.length) return ''
  const first = items[0]
  const amp0 = Number(first?.intensity) || 0
  const phrase0 = displayPhrase(first?.emotion || first?.en, first?.zh, amp0)
  if (!phrase0) return ''
  const cause0 = cleanCause(first?.causeZh || first?.cause || '')
  const age0 = formatAgeZh(first?.ageMinutes, first?.ageH)
  const mainPart = cause0 ? `${phrase0}（${cause0}，${age0}）` : `${phrase0}（${age0}）`

  if (items.length === 1) {
    return `当前心境余温：${mainPart}`
  }

  const extras = []
  for (const x of items.slice(1)) {
    const p = displayPhrase(x?.emotion || x?.en, x?.zh, Number(x?.intensity) || 0)
    if (p) extras.push(p)
  }
  return extras.length
    ? `当前心境余温：${mainPart}；另有${extras.join('、')}`
    : `当前心境余温：${mainPart}`
}

const SHELL_TOOLS = new Set([
  'bash', 'shell', 'run_command', 'exec_command', 'execute_bash',
  'terminal', 'powershell', 'cmd', 'run_shell_command',
])

const FILE_WRITE_TOOLS = new Set([
  'write_file', 'write_to_file', 'edit_file', 'replace_file_content', 'multi_replace_file_content',
  'apply_patch', 'str_replace_editor', 'patch_file', 'create_file',
])

const READ_ONLY_TOOLS = new Set([
  'view_file', 'read_file', 'grep_search', 'find_by_name', 'list_dir',
  'glob', 'search_files', 'cat', 'ls',
])

/** Tokenize a single simple shell command. Returns null if quotes are unbalanced or shell operators exist. */
function tokenizeSimpleCommand(cmdStr) {
  const s = cmdStr.trim()
  if (!s) return null
  // Reject newlines, pipes, redirections, semicolons, subshells, globs/background
  if (/[\r\n|;><`$]/.test(s) || /(?:^|[^&])&(?:[^&]|$)/.test(s)) return null

  const tokens = []
  let cur = ''
  let quote = ''
  for (let i = 0; i < s.length; i++) {
    const ch = s[i]
    if (quote) {
      if (ch === quote) {
        quote = ''
      } else {
        cur += ch
      }
    } else if (ch === '\'' || ch === '"') {
      quote = ch
    } else if (/\s/.test(ch)) {
      if (cur) {
        tokens.push(cur)
        cur = ''
      }
    } else {
      cur += ch
    }
  }
  if (quote) return null
  if (cur) tokens.push(cur)
  return tokens.length ? tokens : null
}

const CARGO_VALUE_FLAGS = new Set([
  '-p', '--package', '--manifest-path', '--bin', '--test', '--example',
  '--bench', '--features', '--target', '--profile', '--filter',
])
const CARGO_BOOL_FLAGS = new Set([
  '--lib', '--bins', '--tests', '--examples', '--benches', '--workspace',
  '--all-targets', '--all-features', '--no-default-features', '--release',
  '--no-run', '--doc', '--all',
])
const CARGO_NOISE_FLAGS = new Set([
  '-q', '--quiet', '-v', '-vv', '--verbose', '--nocapture', '--show-output',
])

function canonicalizeCargo(tokens, effectiveCwd) {
  const sub = (tokens[1] || '').toLowerCase()
  if (!['test', 'check', 'build', 'clippy', 'run'].includes(sub)) return null

  const scopeFlags = []
  const positionals = []
  const extraArgs = []
  let afterDoubleDash = false

  for (let i = 2; i < tokens.length; i++) {
    const tok = tokens[i]
    if (!afterDoubleDash && tok === '--') {
      afterDoubleDash = true
      continue
    }
    if (afterDoubleDash) {
      if (tok === '--nocapture' || tok === '--show-output') continue
      extraArgs.push(tok)
      continue
    }
    if (CARGO_NOISE_FLAGS.has(tok) || tok.startsWith('--color=') || tok.startsWith('--message-format=')) {
      continue
    }
    if (tok === '--color' || tok === '--message-format') {
      i += 1
      continue
    }
    if (CARGO_BOOL_FLAGS.has(tok)) {
      scopeFlags.push(tok)
      continue
    }
    if (CARGO_VALUE_FLAGS.has(tok)) {
      if (i + 1 >= tokens.length) return null
      let val = tokens[++i]
      if (tok === '--manifest-path') {
        val = resolveNormalizedPath(val, effectiveCwd)
        if (!val) return null
      }
      const normFlag = tok === '-p' ? '--package' : tok
      scopeFlags.push(`${normFlag}=${val}`)
      continue
    }
    const eqIdx = tok.indexOf('=')
    if (eqIdx > 0 && tok.startsWith('-')) {
      const k = tok.slice(0, eqIdx)
      let v = tok.slice(eqIdx + 1)
      if (CARGO_VALUE_FLAGS.has(k)) {
        if (k === '--manifest-path') {
          v = resolveNormalizedPath(v, effectiveCwd)
          if (!v) return null
        }
        const normFlag = k === '-p' ? '--package' : k
        scopeFlags.push(`${normFlag}=${v}`)
        continue
      }
      return null // Unrecognized flag with '=' => do not guess
    }
    if (tok.startsWith('-')) {
      return null // Unrecognized flag => do not guess
    }
    positionals.push(tok)
  }

  scopeFlags.sort()
  return {
    canonical: ['cmd', 'cargo', sub, effectiveCwd, scopeFlags.join('&'), positionals.join(','), extraArgs.join(',')],
    checkLabel: `cargo ${sub} 检查`,
  }
}

function canonicalizeSimpleTargetCmd(bin, tokens, effectiveCwd) {
  const args = tokens.slice(1)
  if (['npm', 'pnpm', 'yarn'].includes(bin)) {
    const sub = (args[0] || '').toLowerCase()
    if (!['test', 'run', 'build', 'lint', 'check'].includes(sub)) return null
    if (sub === 'run' && !args[1]) return null
    return {
      canonical: ['cmd', bin, effectiveCwd, ...args],
      checkLabel: `${bin} 检查`,
    }
  }
  if (bin === 'go') {
    const sub = (args[0] || '').toLowerCase()
    if (!['test', 'build', 'vet'].includes(sub)) return null
    return {
      canonical: ['cmd', 'go', sub, effectiveCwd, ...args.slice(1)],
      checkLabel: `go ${sub} 检查`,
    }
  }
  if (bin === 'dotnet') {
    const sub = (args[0] || '').toLowerCase()
    if (!['test', 'build'].includes(sub)) return null
    return {
      canonical: ['cmd', 'dotnet', sub, effectiveCwd, ...args.slice(1)],
      checkLabel: `dotnet ${sub} 检查`,
    }
  }
  if (bin === 'pytest' || bin === 'tsc') {
    return {
      canonical: ['cmd', bin, effectiveCwd, ...args],
      checkLabel: `${bin} 检查`,
    }
  }
  if (bin === 'node' && (args.includes('--test') || args.includes('--check') || (args[0] && /\.m?js$/i.test(args[0])))) {
    return {
      canonical: ['cmd', 'node', effectiveCwd, ...args],
      checkLabel: 'node 检查',
    }
  }
  return null
}

function extractScopedCommandCheck(rawCmd, baseCwd, workspaceKey) {
  if (typeof rawCmd !== 'string') return null
  const trimmed = rawCmd.trim()
  if (!trimmed) return null
  const normCwd = normalizePathStr(baseCwd)
  // 缺少明确工作目录时宁可不生成键
  if (!normCwd) return null

  // 仅允许单条命令，或至多前置一个 `cd <dir> && <single_cmd>`
  let effectiveCwd = normCwd
  let cmdPart = trimmed
  if (trimmed.includes('&&')) {
    const parts = trimmed.split('&&').map((s) => s.trim())
    if (parts.length !== 2) return null
    const cdTokens = tokenizeSimpleCommand(parts[0])
    if (!cdTokens || cdTokens[0] !== 'cd' || cdTokens.length !== 2) return null
    const nextCwd = resolveNormalizedPath(cdTokens[1], normCwd)
    if (!nextCwd) return null
    effectiveCwd = nextCwd
    cmdPart = parts[1]
  }

  const tokens = tokenizeSimpleCommand(cmdPart)
  if (!tokens) return null

  // 剥离前置非敏感环境变量；遇到敏感环境变量名直接放弃生成键
  let startIdx = 0
  while (startIdx < tokens.length && /^[A-Za-z_][A-Za-z0-9_]*=/.test(tokens[startIdx])) {
    const envName = tokens[startIdx].split('=')[0].toLowerCase()
    if (/token|secret|password|key|auth|cookie/.test(envName)) return null
    startIdx += 1
  }
  const cmdTokens = tokens.slice(startIdx)
  if (!cmdTokens.length) return null

  const bin = cmdTokens[0].replace(/^.*[\\/]/, '').toLowerCase()
  const parsed = bin === 'cargo'
    ? canonicalizeCargo(cmdTokens, effectiveCwd)
    : canonicalizeSimpleTargetCmd(bin, cmdTokens, effectiveCwd)
  if (!parsed) return null

  return {
    checkKey: `v2:cmd:${sha16([workspaceKey, ...parsed.canonical])}`,
    checkLabel: parsed.checkLabel,
  }
}

const MCP_TARGET_FIELDS = [
  'targetId', 'objectId', 'entityId', 'scene', 'scenePath', 'assetPath',
  'projectPath', 'filePath', 'file_path', 'path', 'target', 'component',
  'prefab', 'guid', 'id', 'name', 'key', 'manifestPath', 'package',
]

function extractScopedMcpCheck(shortTool, effectiveArgs, baseCwd, workspaceKey) {
  if (!effectiveArgs || typeof effectiveArgs !== 'object') return null
  const pairs = []
  for (const field of MCP_TARGET_FIELDS) {
    const val = effectiveArgs[field]
    if (typeof val === 'string' && val.trim()) {
      let normVal = val.trim()
      if (/path|file/i.test(field)) {
        const resolved = resolveNormalizedPath(normVal, baseCwd)
        // 相对路径缺 cwd 时不可靠，直接拒绝
        if (!resolved) return null
        normVal = resolved
      }
      pairs.push(`${field}=${normVal}`)
    } else if (typeof val === 'number' && Number.isFinite(val)) {
      pairs.push(`${field}=${val}`)
    }
  }
  // 没有明确目标/对象标识时绝不仅凭工具名猜键
  if (!pairs.length) return null
  pairs.sort()
  return {
    checkKey: `v2:mcp:${sha16(['mcp', workspaceKey, shortTool, ...pairs])}`,
    checkLabel: 'MCP 检查',
  }
}

function cleanErrorCode(raw) {
  if (!raw) return null
  const s = String(raw).replace(/[\x00-\x1f\x7f]+/g, '').trim()
  return s ? s.slice(0, 32) : null
}

/**
 * 从三宿主真实工具字段构造脱敏且严格区分作用域的 `ToolCheckEvent`。
 * - 绝不用 `errorCode` 或仅工具名生成 `checkKey`；
 * - 绝不把原命令、路径、参数或秘密放进 `checkKey` 或 `checkLabel`；
 * - 拿不到可靠作用域/目标证据时返回 `checkKey: null`（静默）。
 */
export function buildToolCheckEvent({
  toolName = '',
  toolInput = null,
  isError = false,
  errorCode = null,
  cwd = '',
  workspace = '',
  checkId = '',
  taskId = '',
  checkLabel = '',
} = {}) {
  const inputObj = toolInput && typeof toolInput === 'object' ? toolInput : {}
  const innerName = typeof inputObj.ToolName === 'string'
    ? inputObj.ToolName
    : (typeof inputObj.toolName === 'string' ? inputObj.toolName : '')
  const effectiveTool = (innerName || String(toolName || '')).trim()
  const effectiveArgs = (inputObj.Arguments && typeof inputObj.Arguments === 'object')
    ? inputObj.Arguments
    : ((inputObj.arguments && typeof inputObj.arguments === 'object') ? inputObj.arguments : inputObj)

  const ok = !isError
  const errCode = cleanErrorCode(errorCode)
  const effectiveCwd = String(
    effectiveArgs.cwd || effectiveArgs.Cwd || effectiveArgs.workdir || effectiveArgs.workingDirectory || cwd || workspace || '',
  ).trim()
  const wsKey = hashWorkspaceKey(workspace || cwd || effectiveCwd)

  // 1. 优先使用宿主可靠提供的稳定任务/检查 ID
  const explicitId = String(checkId || taskId || effectiveArgs.checkId || effectiveArgs.taskId || '').trim()
  if (explicitId && !/^(err|error|exit)[_:]/i.test(explicitId)) {
    return {
      tool: effectiveTool.slice(0, 48),
      checkKey: `v2:id:${sha16(['id', wsKey, explicitId])}`,
      checkLabel: sanitizeSafeLabel(checkLabel) || '指定检查项',
      ok,
      errorCode: errCode,
    }
  }

  if (!effectiveTool) {
    return { tool: '', checkKey: null, checkLabel: null, ok, errorCode: errCode }
  }

  const lower = effectiveTool.toLowerCase()
  const shortTool = lower.replace(/^mcp__[^_]+__/, '')

  if (READ_ONLY_TOOLS.has(shortTool)) {
    return { tool: effectiveTool.slice(0, 48), checkKey: null, checkLabel: null, ok, errorCode: errCode }
  }

  // 2. 受支持的命令工具：必须有明确目录，且完整区分 crate/test target/filter/目录
  if (SHELL_TOOLS.has(shortTool)) {
    const cmd = effectiveArgs.command || effectiveArgs.cmd || effectiveArgs.CommandLine || effectiveArgs.script || ''
    const extracted = extractScopedCommandCheck(cmd, effectiveCwd, wsKey)
    return {
      tool: effectiveTool.slice(0, 48),
      checkKey: extracted ? extracted.checkKey : null,
      checkLabel: extracted ? extracted.checkLabel : null,
      ok,
      errorCode: errCode,
    }
  }

  // 3. 文件修改工具：必须按规范化完整路径区分，同名不同路径不串，且不落原始路径
  if (FILE_WRITE_TOOLS.has(shortTool)) {
    const filePath = effectiveArgs.TargetFile || effectiveArgs.target_file || effectiveArgs.file_path || effectiveArgs.filePath || effectiveArgs.Path || effectiveArgs.path || ''
    const resolved = resolveNormalizedPath(filePath, effectiveCwd)
    if (!resolved) {
      return { tool: effectiveTool.slice(0, 48), checkKey: null, checkLabel: null, ok, errorCode: errCode }
    }
    return {
      tool: effectiveTool.slice(0, 48),
      checkKey: `v2:file:${sha16(['file', wsKey, resolved])}`,
      checkLabel: '文件修改',
      ok,
      errorCode: errCode,
    }
  }

  // 4. 具名 MCP 工具：必须带明确对象/目标参数，缺目标宁可静默
  const mcpCheck = extractScopedMcpCheck(shortTool, effectiveArgs, effectiveCwd, wsKey)
  return {
    tool: effectiveTool.slice(0, 48),
    checkKey: mcpCheck ? mcpCheck.checkKey : null,
    checkLabel: mcpCheck ? mcpCheck.checkLabel : null,
    ok,
    errorCode: errCode,
  }
}
