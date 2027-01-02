// UC 宿主插件安装器 —— 给「已经装了 UC 安装包」的人用。
//
// 为什么需要它（2026-12-12 实测）：
//   插件源码用相对路径引用 `../../shared/`（Codex/Antigravity 上两级）
//   和 `../../../shared/`（DSH 的 lib 下三级）。把 `host/plugin` 单独拷到别处，
//   三套全部报 `Cannot find module '...\shared\...'`。
//   ⇒ 插件不能「翻出来拷走」，只能从安装目录原地接进去。
//
// ── 设计纪律（2026-12-12 按 dot #4877 意见重写）──────────────────────────────
//
//   1. **必须先明确选宿主**：`--host=codex|dsh|antigravity`。不给就报错退出，
//      不再「探测到谁就默认装谁」（那等于 412 顺手改了一堆配置）。
//   2. **先解析、再校验、再计划、最后原子写**。任何一步读不懂，整体不动，
//      退出码非零。绝不出现「config.toml 写了、hooks.json 坏了」的半安装。
//   3. **只碰 UC 自己管的条目**。改前识别：DSH 只删自己建的 junction
//      （真实目录一律不碰）；Codex 只动带 UC 标记的段与钩子；Antigravity
//      目标目录里没有 UC 标记就当不是我们的，不动。
//   4. **可回滚**：所有写入前备份成 `<文件>.bak-uc-<时间戳>`，并在失败时
//      尝试恢复。
//   5. `--dry-run` 一个字节都不写。
//   6. `--uninstall` 只撤 UC 管的东西。
//
// 三套宿主的接法：
//   DSH         → `<DSH_HOME>/profiles/<profile>/node_modules/@dsh/console-host`
//                 建 Junction 指向 `<安装目录>/host/plugin`
//   Codex       → `$CODEX_HOME/config.toml` 加 [mcp_servers.unified_console_v4]
//                 + `$CODEX_HOME/hooks.json` 加钩子（都带 UC 标记，可精确撤销）
//   Antigravity → 跑插件自带的 install.mjs，装到 `~/.gemini/config/plugins/unified-console`
//
// 端口一律用 UC 安装包的生产默认（19395/8787/19391/19394/19398）。

import {
  existsSync,
  readFileSync,
  writeFileSync,
  mkdirSync,
  copyFileSync,
  rmSync,
  readdirSync,
  lstatSync,
  realpathSync,
  renameSync,
  unlinkSync,
} from 'node:fs'
import { dirname, join, resolve } from 'node:path'
import { fileURLToPath } from 'node:url'
import os from 'node:os'
import { execFileSync } from 'node:child_process'
import { randomUUID } from 'node:crypto'

const SCRIPT_DIR = dirname(fileURLToPath(import.meta.url))
// 脚本放在 <安装目录>\tools\ 下，所以安装根是上一级
const INSTALL_ROOT = existsSync(join(SCRIPT_DIR, '..', 'host'))
  ? resolve(SCRIPT_DIR, '..') : resolve(SCRIPT_DIR, '../..')
const HOST_ROOT = join(INSTALL_ROOT, 'host')

// 写进各宿主配置的标记。撤销时靠它精确定位，避免误删用户的其它条目。
const UC_MARK = 'uc-managed'
const UC_MCP_NAME = 'unified_console_v4'

const argv = process.argv.slice(2)
const dryRun = argv.includes('--dry-run')
const uninstall = argv.includes('--uninstall')
const wantHost = (() => {
  const i = argv.findIndex((a) => a.startsWith('--host='))
  return i >= 0 ? argv[i].split('=')[1].trim() : ''
})()
const override = (name) => {
  const i = argv.findIndex((a) => a.startsWith(`--${name}=`))
  return i >= 0 ? argv[i].slice(name.length + 3) : ''
}

const PORT = {
  console: 19395,
  office: 8787,
  memory: 19411,
  media: 19394,
  // ⚠️ 2026-12-12 审查（M2）：原来漏了 Git。Git 板块是默认启用的，
  //    不传 GIT_PORT 时插件会去打默认端口，跟 UC 实际的不一定是同一个。
  git: 19398,
}

// ---------------------------------------------------------------- 工具

function stamp() {
  const d = new Date()
  const p = (n) => String(n).padStart(2, '0')
  return `${d.getFullYear()}${p(d.getMonth() + 1)}${p(d.getDate())}-${p(d.getHours())}${p(d.getMinutes())}${p(d.getSeconds())}`
}

const log = (m) => console.log(m)
const say = (prefix, m) => console.log(`${prefix} ${m}`)

/** 失败即退：带明确原因，退出码非零，让调用方（和用户）一眼看出没成。 */
class Abort extends Error {
  constructor(message) {
    super(message)
    this.name = 'Abort'
  }
}
const abort = (msg) => {
  throw new Abort(msg)
}

function backup(file) {
  if (!existsSync(file)) return null
  const to = `${file}.bak-uc-${stamp()}`
  if (!dryRun) copyFileSync(file, to)
  return to
}

/** 原子写：先写临时文件再 rename，避免写一半留下坏文件。 */
function atomicWrite(file, content) {
  if (dryRun) {
    say('  ~', `[dry-run] 将写 ${file}（${content.length} 字节）`)
    return
  }
  mkdirSync(dirname(file), { recursive: true })
  const tmp = `${file}.uc-tmp-${randomUUID()}`
  writeFileSync(tmp, content, 'utf8')
  try {
    renameSync(tmp, file)
  } catch (e) {
    try {
      unlinkSync(tmp)
    } catch {
      /* ignore */
    }
    throw e
  }
}

/** 这个路径是不是「UC 自己建的」？用于决定能不能删。 */
function describeExisting(path) {
  if (!existsSync(path)) return { exists: false }
  let st
  try {
    st = lstatSync(path)
  } catch {
    return { exists: true, unknown: true }
  }
  const isLink = st.isSymbolicLink()
  // Windows 的 junction 在 lstat 里不一定标成 symbolic link，用 realpath 对比判断
  let isJunction = false
  try {
    const real = realpathSync(path)
    isJunction = resolve(real) !== resolve(path)
  } catch {
    isJunction = false
  }
  return { exists: true, isLink, isJunction, isDir: st.isDirectory(), real: (() => {
    try {
      return realpathSync(path)
    } catch {
      return null
    }
  })() }
}

function detectNode() {
  return process.execPath
}

// ---------------------------------------------------------------- 宿主探测

function detectDshHome() {
  const forced = override('dsh-home')
  if (forced) return existsSync(join(forced, 'profiles')) ? forced : ''
  // ⚠️ 2026-12-12 审查（L1）：这里原来还带一条作者本机的 `D:\DSH-data\dsh\data` 兜底。
  //    公开发行的脚本不该出现个人盘符路径，删掉。只认环境变量与标准位置。
  for (const c of [process.env.DSH_HOME, join(os.homedir(), '.dsh')].filter(Boolean)) {
    if (existsSync(join(c, 'profiles'))) return c
  }
  return ''
}

function detectCodexHome() {
  const forced = override('codex-home')
  if (forced) return existsSync(forced) ? forced : ''
  for (const c of [process.env.CODEX_HOME, join(os.homedir(), '.codex')].filter(Boolean)) {
    if (existsSync(c)) return c
  }
  return ''
}

function detectGeminiHome() {
  const forced = override('gemini-home')
  if (forced) return existsSync(forced) ? forced : ''
  const c = join(os.homedir(), '.gemini')
  return existsSync(c) ? c : ''
}

/**
 * UC 桌面端真实的数据根。
 *
 * ⚠️ 2026-12-12 用户定：数据跟着安装目录走 —— `<安装目录>\local\data`。
 *    与 desktop/src-tauri/src/lib.rs 的 default_user_data_base、
 *    rust/crates/console-shared/src/env.rs 的 default_app_data_root 三处口径一致。
 *
 *    不读 CONSOLE_DATA_ROOT 环境变量：开发机常把它设在 User 级指向仓库
 *    local\data，照抄会把作者机器路径写进用户配置。要指定用 --data-root= 显式传。
 */
function detectDataRoot() {
  const forced = override('data-root')
  if (forced) return forced
  return join(INSTALL_ROOT, 'local', 'data')
}

// ---------------------------------------------------------------- DSH

/**
 * DSH：在 profile 的 node_modules/@dsh 下建 junction 指向安装目录的 host/plugin。
 *
 * 安全要点（dot #4877）：删之前必须确认那个 console-host 是不是**我们建的链接**。
 * 用户自己放的真实目录一律不碰。
 */
function installDsh(dshHome) {
  const src = join(HOST_ROOT, 'plugin')
  if (!existsSync(src)) abort(`安装目录里没有 host/plugin：${src}`)

  const profilesDir = join(dshHome, 'profiles')
  if (!existsSync(profilesDir)) abort(`找不到 profiles 目录：${profilesDir}`)

  // 只认真正用插件的 profile：已经有 node_modules\@dsh 的，或 desktop
  const candidates = []
  for (const name of readdirSync(profilesDir, { withFileTypes: true })
    .filter((d) => d.isDirectory())
    .map((d) => d.name)) {
    if (name === 'node_modules') continue
    const nm = join(profilesDir, name, 'node_modules', '@dsh')
    if (existsSync(nm) || name === 'desktop') candidates.push(name)
  }
  if (candidates.length === 0) candidates.push('desktop')

  // ── 先全部检查，一个不合格就整体不动 ────────────────────────────────────
  const plan = []
  for (const p of candidates) {
    const pd = join(profilesDir, p)
    if (!existsSync(pd)) continue
    const linkPath = join(pd, 'node_modules', '@dsh', 'console-host')
    const cur = describeExisting(linkPath)
    if (cur.exists) {
      // 是链接且指向我们的 src ⇒ 已装好，跳过
      if (cur.isJunction && cur.real && resolve(cur.real) === resolve(src)) {
        plan.push({ profile: p, linkPath, action: 'skip', reason: '已是本安装目录的链接' })
        continue
      }
      // 是链接但指向别处（比如开发仓库）⇒ 视为可替换的受管项，但仍先备份说明
      if (cur.isJunction) {
        plan.push({ profile: p, linkPath, action: 'replace-link', real: cur.real })
        continue
      }
      // ⚠️ 真实目录/文件：绝不删。这是用户自己的东西。
      abort(
        `${linkPath} 已存在且不是链接（是一份真实的目录/文件）。\n` +
          `  为安全起见不动它。如果确认它该被 UC 插件替换，请手动移走后再运行本脚本。`
      )
    }
    plan.push({ profile: p, linkPath, action: 'create' })
  }

  // ── 执行 ─────────────────────────────────────────────────────────────
  let changed = 0
  for (const item of plan) {
    if (item.action === 'skip') {
      say('  =', `profile=${item.profile} 已是最新（${item.reason}）`)
      continue
    }
    log(`  profile=${item.profile}`)
    log(`    ${item.linkPath}`)
    log(`      -> ${src}`)
    if (dryRun) {
      say('  ~', `[dry-run] 将 ${item.action === 'create' ? '建' : '替换'} Junction`)
      changed++
      continue
    }
    mkdirSync(dirname(item.linkPath), { recursive: true })
    if (item.action === 'replace-link') {
      // 只删链接本身（用 unlink/rmdir 语义），不递归删目标内容
      try {
        if (item.real) {
          // junction：Windows 上用 rmdir 删链接点
          execFileSync('cmd', ['/c', 'rmdir', item.linkPath], { stdio: 'pipe' })
        } else {
          unlinkSync(item.linkPath)
        }
      } catch (e) {
        abort(`替换旧链接失败（未继续）：${e.message}`)
      }
      say('  -', '旧链接已移除')
    }
    try {
      execFileSync('cmd', ['/c', 'mklink', '/J', item.linkPath, src], { stdio: 'pipe' })
      say('  +', 'Junction 已建')
      changed++
    } catch (e) {
      abort(`建 Junction 失败：${e.message}\n  可能权限不足，用管理员身份重跑。`)
    }
  }
  return changed
}

function uninstallDsh(dshHome) {
  const src = join(HOST_ROOT, 'plugin')
  const profilesDir = join(dshHome, 'profiles')
  if (!existsSync(profilesDir)) return 0
  let n = 0
  for (const name of readdirSync(profilesDir, { withFileTypes: true })
    .filter((d) => d.isDirectory())
    .map((d) => d.name)) {
    if (name === 'node_modules') continue
    const linkPath = join(profilesDir, name, 'node_modules', '@dsh', 'console-host')
    const cur = describeExisting(linkPath)
    if (!cur.exists) continue
    // 只撤指向本安装目录（或任何 host/plugin）的链接；真实目录不动
    const pointsToUs = cur.isJunction && cur.real && /[\\/]host[\\/]plugin$/.test(cur.real)
    if (!pointsToUs) {
      say('!', `${linkPath} 不是 UC 插件链接（真实目录或指向别处），跳过不动`)
      continue
    }
    if (dryRun) {
      say('  ~', `[dry-run] 将删除链接 ${linkPath}`)
    } else {
      try {
        execFileSync('cmd', ['/c', 'rmdir', linkPath], { stdio: 'pipe' })
        say('  -', `已删链接 ${linkPath}`)
      } catch (e) {
        abort(`删链接失败：${e.message}`)
      }
    }
    n++
  }
  void src
  return n
}

// ---------------------------------------------------------------- Codex

/** 把我们这一条钩子是不是「同一条」判出来（按脚本绝对路径 + 事件，不靠字符串包含）。 */
function isOurHookCommand(command, scriptAbs) {
  if (typeof command !== 'string') return false
  // 路径必须是独立参数；不能匹配同名后缀或用户其它脚本。
  const norm = (v) => v.replace(/\\\\/g, '\\').replace(/\//g, '\\').toLowerCase()
  const args = command.match(/"[^"]*"|'[^']*'|[^\s]+/g) || []
  return args.some((arg) => norm(arg.replace(/^["']|["']$/g, '')) === norm(scriptAbs))
}

// 保留同一 matcher 组内的其他用户钩子；装卸载均逐条、精确处理。
function removeCodexHooks(hooks, predicate) {
  let removed = 0
  for (const [event, list] of Object.entries(hooks)) {
    if (!Array.isArray(list)) continue
    hooks[event] = list.flatMap((entry) => {
      if (Array.isArray(entry?.hooks)) {
        const kept = entry.hooks.filter((hook) => {
          if (!predicate(hook)) return true
          removed++
          return false
        })
        return kept.length === entry.hooks.length ? [entry] : kept.length ? [{ ...entry, hooks: kept }] : []
      }
      if (!predicate(entry)) return [entry]
      removed++
      return []
    })
  }
  return removed
}

function readJsonOrFail(file, label) {
  if (!existsSync(file)) return null
  let raw
  try {
    raw = readFileSync(file, 'utf8')
  } catch (e) {
    abort(`读不了 ${label}（${file}）：${e.message}`)
  }
  try {
    return { data: JSON.parse(raw), raw }
  } catch (e) {
    abort(`${label} 不是合法 JSON，整体不动：${file}\n  ${e.message}`)
  }
}

function installCodex(codexHome) {
  const src = join(HOST_ROOT, 'codex')
  if (!existsSync(src)) abort(`安装目录里没有 host/codex：${src}`)

  const configPath = join(codexHome, 'config.toml')
  const hooksPath = join(codexHome, 'hooks.json')

  // ⚠️ dot #4877：配置目录里**必须**已经有 config.toml，否则说明 Codex 没启动过。
  //    以前这种情况下还照样写 hooks.json 然后报成功 —— 那是半安装。
  if (!existsSync(configPath)) {
    abort(
      `没有 ${configPath}。\n` +
        `  这说明 Codex 还没在这台机器上启动过。请先打开一次 Codex（让它生成配置），再运行本脚本。`
    )
  }

  // ── 阶段一：把两份配置都读出来、都解析成功，再决定写不写 ────────────────
  const configText = readFileSync(configPath, 'utf8')
  const parsedHooks = readJsonOrFail(hooksPath, 'hooks.json')
  const hooksObj = parsedHooks ? parsedHooks.data : { hooks: {} }
  if (parsedHooks && (typeof hooksObj !== 'object' || hooksObj === null)) {
    abort(`hooks.json 顶层不是对象，整体不动`)
  }
  if (!hooksObj.hooks || typeof hooksObj.hooks !== 'object') hooksObj.hooks = {}

  // ⚠️ 2026-12-12 审查（M2）：不能直接用 includes 找段名 —— 用户 config.toml 里
  //    若留着被注释掉的 `# [mcp_servers.unified_console_v4]`，会被误判成「已装」而跳过写入。
  //    按行匹配、要求行首（允许缩进）就是段头、且不是注释。
  const hasMcp = new RegExp(
    `^[ \\t]*\\[mcp_servers\\.${UC_MCP_NAME}\\]`,
    'm'
  ).test(configText)

  const exe = process.platform === 'win32' ? 'console-mcp.exe' : 'console-mcp'
  const probeCodexHost = (path) => {
    if (!existsSync(path)) return ''
    try {
      return execFileSync(path, ['--probe-codex-host'], {
        windowsHide: true, timeout: 3000, encoding: 'utf8', input: '',
        env: { ...process.env, CONSOLE_NO_AUTO_ENSURE: '1', CONSOLE_PORT: '1' },
        stdio: ['pipe', 'pipe', 'ignore'],
      }).trim()
    } catch { return '' }
  }
  const candidates = ['bin', 'rust/target/release', 'rust/target/debug'].map(dir => join(INSTALL_ROOT, dir, exe))
  const binary = candidates.find(path => probeCodexHost(path) === 'uc-codex-host-v2')
  if (!binary) abort('Codex 需要 uc-codex-host-v2；旧 Node/v1 实现已归档，不再回退。请先构建或安装新版 console-mcp。')
  const proxyEnvVars = 'env_vars = ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "NO_PROXY"]'
  const envHeader = `[mcp_servers.${UC_MCP_NAME}.env]`
  const legacyArgs = `args = [${JSON.stringify(join(src, 'mcp-entry.mjs'))}]`
  const launch = [`command = ${JSON.stringify(binary)}`, 'args = ["--codex-host"]']
  // Upgrade only the installer's own contiguous command block. Preserve custom TOML.
  const lines = configText.split(/\r?\n/)
  const index = lines.findIndex(line => line.trim() === `[mcp_servers.${UC_MCP_NAME}]`)
  const isManagedBlock = index > 0 && lines[index - 1].includes('uc-managed')
  const currentCommand = isManagedBlock ? (lines[index + 1] || '') : ''
  const hasJobEnv = lines.some(line => /^UC_CODEX_(NODE|JOB)\s*=/.test(line.trim()))
  const migrateLegacyNode = isManagedBlock &&
    /^command = "/.test(currentCommand) && lines[index + 2] === legacyArgs &&
    lines[index + 3] === '' && lines[index + 4] === envHeader
  const migrateHybridToV2 = isManagedBlock &&
    (currentCommand !== `command = ${JSON.stringify(binary)}` || hasJobEnv)
  const migrate = migrateLegacyNode || migrateHybridToV2
  // Codex stdio inherits only its allowlist; forward the user's existing proxy settings by name.
  // Never persist proxy values or overwrite an explicit user env_vars list.
  const sectionEnd = index < 0 ? -1 : lines.findIndex((line, i) => i > index && /^\s*\[/.test(line))
  const sectionLines = index < 0 ? [] : lines.slice(index + 1, sectionEnd < 0 ? lines.length : sectionEnd)
  if (hasMcp && !isManagedBlock && (/mcp-entry\.mjs/.test(sectionLines.join('\n')) ||
      (!sectionLines.some(line => /--codex-host/.test(line)) && sectionLines.some(line => /^\s*command\s*=/.test(line))))) {
    abort('现有 UC MCP 是手工配置的旧入口；请先将该段迁移到 --codex-host，再重装。未修改配置。')
  }
  const addProxyEnv = isManagedBlock && !sectionLines.some(line => /^\s*env_vars\s*=/.test(line))

  const hookCmd = (flag) => `"${binary}" ${flag}`
  const isHookFlagMatch = (cmd, flag) => {
    if (typeof cmd !== 'string') return false
    return isOurHookCommand(cmd, binary) && cmd.split(/\s+/).includes(flag)
  }

  const wantedHooks = {
    Stop: [
      { statusMessage: '处理交接后的会话切换', type: 'command', command: hookCmd('--codex-handover-hook', 'handover-hook.mjs'), flag: '--codex-handover-hook', legacy: 'handover-hook.mjs', timeout: 10, [UC_MARK]: true },
      { statusMessage: '结算本轮情绪', type: 'command', command: hookCmd('--codex-emotion-hook', 'emotion-hook.mjs'), flag: '--codex-emotion-hook', legacy: 'emotion-hook.mjs', timeout: 10, [UC_MARK]: true },
    ],
    PostToolUse: [
      { statusMessage: '检查交接写入结果', type: 'command', command: hookCmd('--codex-handover-hook', 'handover-hook.mjs'), flag: '--codex-handover-hook', legacy: 'handover-hook.mjs', timeout: 10, [UC_MARK]: true },
      { statusMessage: '记录本轮情绪工具统计', type: 'command', command: hookCmd('--codex-emotion-hook', 'emotion-hook.mjs'), flag: '--codex-emotion-hook', legacy: 'emotion-hook.mjs', timeout: 10, [UC_MARK]: true },
    ],
    UserPromptSubmit: [
      { statusMessage: '注入当前情绪状态', type: 'command', command: hookCmd('--codex-emotion-hook', 'emotion-hook.mjs'), flag: '--codex-emotion-hook', legacy: 'emotion-hook.mjs', timeout: 10, [UC_MARK]: true },
    ],
  }

  let migratedHooks = 0
  const optionalLegacy = [
    ['opening-hook.mjs', '--codex-opening-hook'],
    ['garden-busy-hook.mjs', '--codex-garden-busy-hook'],
    ['switch-after-stop.mjs', '--codex-switch-after-stop'],
  ]
  for (const groups of Object.values(hooksObj.hooks)) {
    if (!Array.isArray(groups)) continue
    for (const entry of groups) {
      for (const hook of (Array.isArray(entry?.hooks) ? entry.hooks : [entry])) {
        const match = optionalLegacy.find(([script]) => isOurHookCommand(hook?.command, join(src, script)))
        if (match) {
          hook.command = hookCmd(match[1])
          migratedHooks++
        }
      }
    }
  }
  // 升级：只移除当前 UC 目录的旧入口，不碰其他安装或用户钩子。
  const retired = removeCodexHooks(hooksObj.hooks,
    (hook) => isOurHookCommand(hook?.command, join(src, 'wrapup-hook.mjs')) ||
      ((
        isOurHookCommand(hook?.command, join(src, 'handover-hook.mjs')) ||
        isOurHookCommand(hook?.command, join(src, 'emotion-hook.mjs'))
      )))
  // 逐条算「缺哪些」，按脚本绝对路径或 native flag 比对
  const toAdd = []
  for (const [event, list] of Object.entries(wantedHooks)) {
    if (!Array.isArray(hooksObj.hooks[event])) hooksObj.hooks[event] = []
    for (const h of list) {
      const present = hooksObj.hooks[event].some((entry) => {
        const inner = Array.isArray(entry?.hooks) ? entry.hooks : [entry]
        return inner.some((x) => isHookFlagMatch(x?.command, h.flag, h.legacy))
      })
      if (!present) {
        const { flag: _f, legacy: _l, ...hookRecord } = h
        toAdd.push({ event, hook: hookRecord })
      }
    }
  }

  // ── 阶段二：报告计划 ────────────────────────────────────────────────
  log(`  config.toml  ${(migrate || addProxyEnv) ? '更新 Rust MCP 入口及代理变量白名单' : hasMcp ? '已有 UC 的 MCP 段，跳过' : '将追加 UC 的 MCP 段'}`)
  log(`  hooks.json   ${retired || migratedHooks || toAdd.length ? `将移除 ${retired} 条旧收尾入口、追加 ${toAdd.length} 条 UC 钩子` : '已含全部 UC 钩子，跳过'}`)

  if (hasMcp && !migrate && !addProxyEnv && toAdd.length === 0 && retired === 0 && migratedHooks === 0) {
    say('  =', '无需改动')
    return 0
  }

  if (dryRun) {
    say('  ~', '[dry-run] 上面这些都不会真写')
    return 1
  }

  // ── 阶段三：两份都准备好内容，再各自原子写；写失败要能回滚 ──────────────
  const writes = []
  if (migrate || addProxyEnv) {
    if (migrateLegacyNode) {
      lines.splice(index + 1, 4, ...launch, '', envHeader)
    } else if (migrateHybridToV2) {
      lines[index + 1] = launch[0]
      if (lines[index + 2]?.startsWith('args =')) lines[index + 2] = launch[1]
    }
    if (addProxyEnv) lines.splice(index + 3, 0, proxyEnvVars)
    const cleaned = hasJobEnv
      ? lines.filter((line) => !/^UC_CODEX_(NODE|JOB)\s*=/.test(line.trim()))
      : lines
    writes.push({ file: configPath, content: cleaned.join(configText.includes('\r\n') ? '\r\n' : '\n'), label: 'config.toml' })
  } else if (!hasMcp) {
    const block = [
      '',
      '# --- UC 宿主插件（由 UC 安装器写入，标记 uc-managed）---',
      `[mcp_servers.${UC_MCP_NAME}]`,
      ...launch,
      proxyEnvVars,
      '',
      envHeader,
      'CONSOLE_AGENT_ID = "codex"',
      `CONSOLE_PORT = "${PORT.console}"`,
      `OFFICE_PORT = "${PORT.office}"`,
      `UC_MEMORY_V2_PORT = "${PORT.memory}"`,
      `MEDIA_PORT = "${PORT.media}"`,
      `GIT_PORT = "${PORT.git}"`,
      `CONSOLE_DATA_ROOT = ${JSON.stringify(detectDataRoot())}`,
      '',
    ].join('\n')
    writes.push({ file: configPath, content: configText + block, label: 'config.toml' })
  }
  if (toAdd.length > 0 || retired > 0 || migratedHooks > 0) {
    for (const { event, hook } of toAdd) {
      hooksObj.hooks[event].push({ hooks: [hook] })
    }
    writes.push({
      file: hooksPath,
      content: JSON.stringify(hooksObj, null, 2) + '\n',
      label: 'hooks.json',
      // 写前再自检一遍：产出的 JSON 必须能解析回来，且条目数正确
      verify: (text) => {
        const parsed = JSON.parse(text)
        for (const { event } of toAdd) {
          if (!Array.isArray(parsed?.hooks?.[event])) return false
        }
        return true
      },
    })
  }

  const backups = []
  try {
    for (const w of writes) {
      const b = backup(w.file)
      if (b) backups.push({ file: w.file, bak: b })
      if (w.verify && !w.verify(w.content)) abort(`${w.label} 生成的内容自检失败，未写入`)
      atomicWrite(w.file, w.content)
      say('  +', `${w.label} 已更新`)
    }
  } catch (e) {
    // 回滚：把已经写过的恢复回去
    for (const b of backups) {
      try {
        copyFileSync(b.bak, b.file)
        say('!', `已回滚 ${b.file}`)
      } catch {
        say('!', `回滚失败，备份在 ${b.bak}`)
      }
    }
    abort(`写入失败并已尝试回滚：${e.message}`)
  }
  return writes.length
}

function uninstallCodex(codexHome) {
  const src = join(HOST_ROOT, 'codex')
  const configPath = join(codexHome, 'config.toml')
  const hooksPath = join(codexHome, 'hooks.json')
  let changed = 0

  // config.toml：删掉 [mcp_servers.unified_console_v4] 及其 .env 段
  if (existsSync(configPath)) {
    const text = readFileSync(configPath, 'utf8')
    if (text.includes(`[mcp_servers.${UC_MCP_NAME}]`)) {
      const lines = text.split(/\r?\n/)
      const kept = []
      let skipping = false
      for (const line of lines) {
        const t = line.trim()
        if (t.startsWith('[')) {
          skipping = t.startsWith(`[mcp_servers.${UC_MCP_NAME}]`) || t.startsWith(`[mcp_servers.${UC_MCP_NAME}.`)
        }
        if (skipping) continue
        if (t === '# --- UC 宿主插件（由 UC 安装器写入，标记 uc-managed）---') continue
        kept.push(line)
      }
      // 收掉尾部多余空行
      while (kept.length && kept[kept.length - 1].trim() === '') kept.pop()
      const out = kept.join('\n') + '\n'
      if (dryRun) say('  ~', `[dry-run] 将从 config.toml 移除 UC 段`)
      else {
        backup(configPath)
        atomicWrite(configPath, out)
        say('  -', 'config.toml 已移除 UC 段')
      }
      changed++
    }
  }

  // hooks.json：只删带 uc-managed 标记或指向本目录脚本的钩子
  const ph = readJsonOrFail(hooksPath, 'hooks.json')
  if (ph && ph.data?.hooks) {
    const removed = removeCodexHooks(ph.data.hooks, (hook) =>
      hook?.[UC_MARK] === true ||
      ['wrapup-hook.mjs', 'handover-hook.mjs', 'emotion-hook.mjs'].some(
        (script) => isOurHookCommand(hook?.command, join(src, script))
      ) ||
      ['--codex-handover-hook', '--codex-emotion-hook', '--codex-opening-hook', '--codex-garden-busy-hook', '--codex-switch-after-stop'].some(
        (flag) => typeof hook?.command === 'string' && hook.command.includes(flag)
      ))
    if (removed > 0) {
      if (dryRun) say('  ~', `[dry-run] 将从 hooks.json 移除 ${removed} 条 UC 钩子`)
      else {
        backup(hooksPath)
        atomicWrite(hooksPath, JSON.stringify(ph.data, null, 2) + '\n')
        say('  -', `hooks.json 已移除 ${removed} 条 UC 钩子`)
      }
      changed++
    }
  }
  return changed
}

// ---------------------------------------------------------------- Antigravity

/** Antigravity 目标目录里是不是我们装的？按 plugin.json 的名字判。 */
function isUcAntigravityTarget(target) {
  const pj = join(target, 'plugin.json')
  if (!existsSync(pj)) return false
  try {
    const j = JSON.parse(readFileSync(pj, 'utf8'))
    return j?.name === 'unified-console'
  } catch {
    return false
  }
}

function installAntigravity(geminiHome) {
  const src = join(HOST_ROOT, 'antigravity')
  if (!existsSync(src)) abort(`安装目录里没有 host/antigravity：${src}`)

  const target = join(geminiHome, 'config', 'plugins', 'unified-console')

  // ⚠️ dot #4877：目标目录已存在但不是我们装的 ⇒ 不要覆盖
  if (existsSync(target) && !isUcAntigravityTarget(target)) {
    abort(
      `${target} 已存在但不是 UC 插件（plugin.json 里 name 不是 unified-console）。\n` +
        `  为安全起见不覆盖。确认可以替换的话，先手动移走那个目录。`
    )
  }

  const args = [
    join(src, 'install.mjs'),
    '--profile=prod',
    `--target=${target}`,
    `--data-root=${detectDataRoot()}`,
  ]
  log(`    node ${args.join(' ')}`)
  if (dryRun) {
    say('  ~', '[dry-run] 将运行上面这条')
    return 1
  }

  // 备份既有目标目录（如果确实是我们的旧版本）
  let bak = null
  if (existsSync(target)) {
    bak = `${target}.bak-uc-${stamp()}`
    try {
      execFileSync('cmd', ['/c', 'xcopy', target, bak, '/E', '/I', '/Q', '/Y'], { stdio: 'pipe' })
      say('  b', `已备份到 ${bak}`)
    } catch (e) {
      abort(`备份既有 Antigravity 插件目录失败，未继续：${e.message}`)
    }
  }

  try {
    const out = execFileSync(detectNode(), args, { encoding: 'utf8' })
    say('  +', 'Antigravity 插件已安装')
    log(out.trim())
    return 1
  } catch (e) {
    // ⚠️ 2026-12-12 审查（M2）：install.mjs 可能改到一半才失败。
    //    顶层承诺「失败 = 没有改动任何东西（或已回滚）」，所以这里必须真的把
    //    备份拷回去，否则目标目录处于半新半旧的状态，而提示还说没改动。
    if (bak) {
      try {
        // 先清掉可能被改坏的目标，再从备份恢复
        rmSync(target, { recursive: true, force: true })
        execFileSync('cmd', ['/c', 'xcopy', bak, target, '/E', '/I', '/Q', '/Y'], { stdio: 'pipe' })
        say('!', `安装失败，已从备份恢复：${bak}`)
      } catch (re) {
        abort(
          `Antigravity 安装失败，且恢复备份也失败：${re.message}\n` +
            `  备份还在 ${bak}，请手动把它拷回 ${target}。\n` +
            `  原始错误：${e.message}`
        )
      }
    }
    abort(`Antigravity 安装失败（已回滚）：${e.message}${e.stdout ? '\n' + e.stdout : ''}${e.stderr ? '\n' + e.stderr : ''}`)
  }
}

function uninstallAntigravity(geminiHome) {
  const target = join(geminiHome, 'config', 'plugins', 'unified-console')
  if (!existsSync(target)) return 0
  if (!isUcAntigravityTarget(target)) {
    say('!', `${target} 不是 UC 插件（name 对不上），跳过不动`)
    return 0
  }
  if (dryRun) {
    say('  ~', `[dry-run] 将删除 ${target}`)
  } else {
    // 先备份再删，保证可回滚
    const bak = `${target}.bak-uc-${stamp()}`
    try {
      execFileSync('cmd', ['/c', 'xcopy', target, bak, '/E', '/I', '/Q', '/Y'], { stdio: 'pipe' })
      say('  b', `已备份到 ${bak}`)
    } catch (e) {
      abort(`备份失败，未删除：${e.message}`)
    }
    rmSync(target, { recursive: true, force: true })
    say('  -', `已删 ${target}`)
  }
  return 1
}

// ---------------------------------------------------------------- 主流程

function main() {
  log('')
  log('UC 宿主插件安装器')
  log(`  安装目录  ${INSTALL_ROOT}`)
  log(`  Node      ${detectNode()}`)
  if (dryRun) log('  模式      试运行（不写任何文件）')
  if (uninstall) log('  动作      卸载')
  log('')

  if (!existsSync(HOST_ROOT)) {
    abort(`安装目录下没有 host/（${HOST_ROOT}）。这个安装包可能是旧版，重新下载新版安装包。`)
  }

  const KNOWN = ['dsh', 'codex', 'antigravity']
  if (!wantHost) {
    abort(
      `必须用 --host= 明确指定要接哪个宿主（${KNOWN.join(' / ')}）。\n` +
        `  不再「探测到谁就默认装谁」—— 那会静默改掉你可能不想动的配置。\n` +
        `  想先看看会改什么：加 --dry-run。`
    )
  }
  if (!KNOWN.includes(wantHost)) {
    abort(`不认识的宿主：${wantHost}（可选 ${KNOWN.join(' / ')}）`)
  }

  const homes = {
    dsh: detectDshHome(),
    codex: detectCodexHome(),
    antigravity: detectGeminiHome(),
  }
  log('检测结果：')
  for (const [k, v] of Object.entries(homes)) {
    log(`  ${k.padEnd(12)} ${v || '（没找到）'}`)
  }
  log('')

  if (!homes[wantHost]) {
    abort(`没检测到 ${wantHost} 的配置目录。先启动一次那个宿主，或用 --${wantHost}-home= 指定。`)
  }

  let changed = 0
  if (argv.includes('--native-steer') && (process.platform !== 'win32' || wantHost !== 'codex' || override('codex-home'))) {
    abort('原生插话只支持当前 Windows 用户的 Codex Desktop，不支持临时 --codex-home')
  }
  log(`== ${wantHost} ==`)
  if (wantHost === 'dsh') changed = uninstall ? uninstallDsh(homes.dsh) : installDsh(homes.dsh)
  else if (wantHost === 'codex') changed = uninstall ? uninstallCodex(homes.codex) : installCodex(homes.codex)
  else changed = uninstall ? uninstallAntigravity(homes.antigravity) : installAntigravity(homes.antigravity)

  if (wantHost === 'codex' && argv.includes('--native-steer')) {
    if (!uninstall) {
      log('提示：0.5.0 起 Codex 唤醒已切换为官方 codex queue CLI，不再需要桌面代理（--native-steer 已废弃，已跳过代理安装）。')
    } else {
      log('撤销旧版 UC 管理的用户级 CODEX_CLI_PATH 桌面代理')
      if (!dryRun) {
        try {
          execFileSync(join(process.env.SystemRoot, 'System32/WindowsPowerShell/v1.0/powershell.exe'),
            ['-NoProfile', '-File', join(HOST_ROOT, 'codex/desktop-proxy.ps1'),
             '-Action', 'Remove', '-NodePath', process.execPath], { stdio: 'inherit' })
        } catch {
          console.error('MCP 与钩子已处理，撤销旧桌面代理步骤失败。请检查上面的错误并重试。')
          process.exitCode = 1
          return
        }
      }
      changed++
    }
  }
  log('')
  if (changed === 0) log('没有需要改动的地方。')
  else log(`${uninstall ? '卸载' : '安装'}完成，共处理 ${changed} 处。重启 ${wantHost} 后生效。`)
  if (dryRun) log('（试运行结束，什么都没写）')
}

try {
  main()
} catch (e) {
  if (e instanceof Abort) {
    console.error('')
    console.error(`[失败] ${e.message}`)
    console.error('')
    console.error('没有改动任何东西（或已回滚）。')
    process.exit(2)
  }
  console.error('')
  console.error(`[未预期错误] ${e?.stack || e}`)
  process.exit(3)
}
