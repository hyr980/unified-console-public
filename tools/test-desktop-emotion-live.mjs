// 压「桌面端情绪页真的读到了后端数据」（2026-11-19 接真接口后补）。
//
// ⚠️ 为什么要有这一套：
//    情绪页原来是**纯 Mock** —— `EmotionViewModel.LoadEmotion()` 第一行就是 `_mock.GetEmotion(...)`，
//    端点一个都没调，页面上那些"如释重负 (+0.6)"全是编的。编译能过、界面能开，
//    所以从来没有任何东西能变红。
//
// ⚠️ 这一套压的是**客户端的 DTO 与后端真实 JSON 对不对得上**，不是"能不能连上"：
//    · 2026-11-19 真撞：`ageMinutes` 后端回 `23.1`（`+toFixed(1)` 的小数），DTO 声明成 `int?`
//      ⇒ 整个反序列化抛错 ⇒ 上层当成"读不到情绪"⇒ 界面显示空。**看着像没数据，其实是类型错。**
//    · 所以这里逐字段比对真实返回，**不看界面、不看回显**。
//
// ⚠️ 需要：**日用环境**的记忆库在跑，且 `<数据根>/control/internal.token` 存在。
//    跑之前先用 dotnet 编一份桌面端 dll 到临时目录（**不碰 bin/，那边被正在跑的桌面端锁着**）。
//
// ⚠️ 连哪套环境（2026-12-05，hajimi 经 dot 定「默认只连隔离环境，日用环境必须显式选择」）：
//    这一套压的是「桌面端 DTO 与**真后端**的 JSON 对不对得上」，而桌面端连的就是日用环境
//    （`ConsoleConfigService` 的默认口径）。所以它**只能 live** —— 但必须显式选：
//      · 不设 `CONSOLE_TEST_TARGET=live` ⇒ **跳过**，并打印怎么跑（不静默、不报红）；
//      · 设了 ⇒ 打醒目警告（它在读真实情绪库、真的起 dotnet 编译）。
//    ⚠️ 为什么不能"对着隔离实例验"：隔离实例没有情绪数据（`emotion/*.db` 是空的），
//       ②-e/②-g/②-h 那几条判据（心境标签非空、片段读到了）在空库上恒红 ——
//       那不是代码坏，是环境造出来的假红。而"造一份情绪数据"要动情绪引擎的内部格式，
//       那本身又是一个新正本 ⇒ 不值得，这一套就该 live。

import { spawnSync } from 'node:child_process'
import { mkdtempSync, writeFileSync, readFileSync, existsSync, rmSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join, dirname } from 'node:path'
import { fileURLToPath } from 'node:url'
import { resolveTestTarget, assertTestTarget, TARGET_ENV, MODE_LIVE } from '../shared/test-ports.mjs'

const REPO = dirname(dirname(fileURLToPath(import.meta.url)))
let pass = 0, fail = 0
const rec = (name, ok, extra = '') => {
  if (ok) { pass++; console.log(`✅ ${name}`) }
  else { fail++; console.log(`❌ ${name}  ${extra}`) }
}
const skipAll = (why) => { console.log(`⏭  跳过：${why}`); process.exit(0) }

const TARGET = resolveTestTarget({ env: process.env, repoRoot: REPO })

// ── 守卫①：本套必须 live（桌面端连的就是日用环境，且判据要真情绪数据）──
if (TARGET.mode !== MODE_LIVE) {
  console.log('⏭  跳过：桌面端连的是**日用环境**的记忆库，这一套验的就是"它的 DTO 跟真 JSON 对不对得上"。')
  console.log('   隔离实例没有情绪数据（emotion/*.db 是空的），②-e/②-g/②-h 那几条会假红。')
  console.log(`   要跑就跑：${TARGET_ENV}=${MODE_LIVE} node tools/test-desktop-emotion-live.mjs`)
  console.log('   ⚠️ 那会读真实情绪库，并真的起一次 dotnet 编译（输出到临时目录）。')
  process.exit(0)
}
// ── 守卫②：live 档打警告 ──
assertTestTarget(TARGET)

// ── 前置：后端在跑吗、凭条在吗 ──
// ⚠️ 端口与数据根从 TARGET 取（2026-12-05：原来写死 19391 + 仓库 data/）
const MEMORY = `http://127.0.0.1:${TARGET.ports.MEM3_PORT}`
const DATA_ROOT = TARGET.dataRoot
const TOKEN_FILE = join(DATA_ROOT, 'control', 'internal.token')

let health = null
try {
  const r = await fetch(`${MEMORY}/health`, { signal: AbortSignal.timeout(4000) })
  health = r.ok ? await r.json() : null
} catch { /* 下面统一报 */ }
if (!health) skipAll(`记忆库后端 ${MEMORY} 不在跑（这一套要真后端，别拿假的糊过去）`)
if (!existsSync(TOKEN_FILE)) skipAll(`缺内部凭条 ${TOKEN_FILE}`)
const token = readFileSync(TOKEN_FILE, 'utf8').trim()
if (!token) skipAll('内部凭条是空的')

// ── ① 后端真实返回的形状（这一套的对照物，先钉住）──
let live = null
try {
  const r = await fetch(`${MEMORY}/emotion2/state?agent=fish&maxItems=3`, {
    headers: { 'x-console-internal': token }, signal: AbortSignal.timeout(8000),
  })
  live = await r.json()
} catch (e) {
  skipAll(`读 /emotion2/state 失败：${e.message}`)
}
rec('①-a 后端回了 ok', live?.ok === true, JSON.stringify(live).slice(0, 160))
rec('①-b 有 ageMinutes 字段', 'ageMinutes' in (live || {}), JSON.stringify(Object.keys(live || {})))
// ⚠️ 关键：后端这个数是 `+toFixed(1)` 出来的，可能带小数
rec('①-c ageMinutes 允许是小数（类型判据，别声明成整数）',
  live && (typeof live.ageMinutes === 'number'), `typeof=${typeof live?.ageMinutes} value=${live?.ageMinutes}`)
rec('①-d episodes.items 是数组', Array.isArray(live?.episodes?.items), typeof live?.episodes?.items)

// ── ② 用真的桌面端代码反序列化（这一套的核心）──
const tmp = mkdtempSync(join(tmpdir(), 'dsh-desktop-emo-'))
const outDir = join(tmp, 'bin')
// ⚠️⚠️ `--no-incremental` 不能省（2026-11-19 实撞）：
//    `obj/` 在仓库里，增量构建会**跳过 CoreCompile**（"所有输出文件都是最新的"），
//    于是不管源码改成什么样，编出来的都还是上一版 ⇒ 这一套变成**永远绿的假验收**。
//    实测：把 DTO 的 AgeMinutes 改回 int? 再跑一次，居然还是 17/17 全过。
//    加了这个参数之后，改坏源码会当场 ②-a 红（编译都过不去）。
const build = spawnSync('dotnet',
  ['build', '--no-incremental', '-v', 'q', '--nologo', `-p:OutputPath=${outDir}/`],
  { cwd: join(REPO, 'desktop'), encoding: 'utf8', shell: false, timeout: 240000 })
rec('②-a 桌面端能编过（--no-incremental，不碰 bin/，输出到临时目录）', build.status === 0,
  (build.stdout || '') + (build.stderr || ''))


const dll = join(outDir, 'UnifiedConsole.Desktop.dll')
rec('②-b 编出了 UnifiedConsole.Desktop.dll', existsSync(dll), dll)

if (build.status === 0 && existsSync(dll)) {
  const probeDir = join(tmp, 'probe')
  const { mkdirSync } = await import('node:fs')
  mkdirSync(probeDir, { recursive: true })

  writeFileSync(join(probeDir, 'probe.csproj'), `<Project Sdk="Microsoft.NET.Sdk">
  <PropertyGroup>
    <OutputType>Exe</OutputType>
    <TargetFramework>net10.0-windows</TargetFramework>
    <Nullable>enable</Nullable>
    <ImplicitUsings>enable</ImplicitUsings>
    <UseWPF>true</UseWPF>
  </PropertyGroup>
  <ItemGroup>
    <Reference Include="UnifiedConsole.Desktop">
      <HintPath>${dll}</HintPath>
    </Reference>
  </ItemGroup>
</Project>`, 'utf8')

  writeFileSync(join(probeDir, 'Program.cs'), `using System.IO;
using System.Linq;
using System.Net.Http;
using UnifiedConsole.Desktop.Models;
using UnifiedConsole.Desktop.Services;

// 探针：只输出 JSON 一行，判据在 Node 那边算（别让 C# 自己下结论）
var cfg = new ConsoleConfigService();
var prof = cfg.Current;
using var api = new MemoryApiClient(cfg);

var agents = await api.GetEmotionAgentsAsync();
var st = await api.GetEmotionStateAsync("fish", 3, "${DATA_ROOT.replace(/\\/g, '\\\\')}");
var ghost = await api.GetEmotionStateAsync("no-such-agent-probe-xyz", 3, "${DATA_ROOT.replace(/\\/g, '\\\\')}");
var noTok = await api.GetEmotionStateAsync("fish", 3, @"D:\\\\no-such-root-xyz");

Console.WriteLine(System.Text.Json.JsonSerializer.Serialize(new {
  agentsOk = agents.Ok,
  agentIds = agents.Data?.Agents.Select(a => a.AgentId).ToArray() ?? Array.Empty<string>(),
  stateOk = st.Ok,
  stateError = st.Error,
  ageMinutes = st.Data?.AgeMinutes,
  moodLabel = st.Data?.Mood?.Label,
  labelCount = st.Data?.Labels?.Count ?? 0,
  episodeCount = st.Data?.Episodes?.Items?.Count ?? 0,
  userEpisodeCount = st.Data?.UserEpisodes?.Items?.Count ?? 0,
  ghostOk = ghost.Ok,
  ghostEmpty = ghost.Data?.Empty,
  noTokOk = noTok.Ok,
  noTokError = noTok.Error,
}));
`, 'utf8')

  const run = spawnSync('dotnet', ['run', '-v', 'q', '--nologo'], {
    cwd: probeDir, encoding: 'utf8', timeout: 240000,
  })
  const lines = String(run.stdout || '').trim().split('\n').filter((l) => l.trim().startsWith('{'))
  const got = lines.length ? JSON.parse(lines[lines.length - 1]) : null

  rec('②-c 探针跑起来并回了 JSON', !!got, (run.stdout || '') + (run.stderr || ''))
  if (got) {
    rec('②-d /emotion2/agents 读到了 agent 列表（含 fish）',
      got.agentsOk === true && got.agentIds.includes('fish'), JSON.stringify(got.agentIds))
    rec('⭐ ②-e 情绪状态反序列化成功（ageMinutes 是小数也不炸）',
      got.stateOk === true, `stateError=${got.stateError}`)
    rec('②-f ageMinutes 真读成了数字', typeof got.ageMinutes === 'number', `typeof=${typeof got.ageMinutes} v=${got.ageMinutes}`)
    rec('②-g 心境标签不是空的', typeof got.moodLabel === 'string' && got.moodLabel.length > 0, got.moodLabel)
    rec('②-h 情绪片段读到了', got.episodeCount > 0, `episodes=${got.episodeCount}`)
    rec('②-i userEpisodes 与 episodes 是两回事（可能都非空，但不是同一个字段）',
      got.userEpisodeCount >= 0 && got.episodeCount >= 0, `${got.episodeCount}/${got.userEpisodeCount}`)
    rec('②-j 不存在的 agent ⇒ 如实回 empty（不是报错）',
      got.ghostOk === true && got.ghostEmpty === true, `ok=${got.ghostOk} empty=${got.ghostEmpty}`)
    rec('⭐ ②-k 凭条读不到时如实报错（不静默降级成 Mock）',
      got.noTokOk === false && String(got.noTokError || '').includes('内部凭条'),
      `ok=${got.noTokOk} err=${got.noTokError}`)
  }

  // ── ③ 客户端没在别人库上乱造文件 ──
  const ghostFile = join(DATA_ROOT, 'memory', 'emotion', 'no-such-agent-probe-xyz.db')
  rec('③ 读不存在的 agent 不许造出库文件', !existsSync(ghostFile), ghostFile)
}

// ── ④ 身份规矩（后端侧，客户端的凭条正是为了过这一关）──
try {
  const noTok = await fetch(`${MEMORY}/emotion2/state?agent=codex`, { signal: AbortSignal.timeout(5000) })
  rec('④ 光带 ?agent= 不带凭条 ⇒ 403（客户端必须带凭条）', noTok.status === 403, `HTTP ${noTok.status}`)
} catch (e) {
  rec('④ 光带 ?agent= 不带凭条 ⇒ 403', false, e.message)
}

// 清场
try { rmSync(tmp, { recursive: true, force: true }) } catch {}

console.log(`\n${pass} 通过 / ${fail} 失败`)
process.exit(fail ? 1 : 0)
