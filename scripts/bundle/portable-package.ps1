<#
.SYNOPSIS
  组装一个**便携测试包**（不安装、不写注册表、不动正在用的实例）。

.DESCRIPTION
  目的（#4769）：验收对象是「给别人的整包」，不是源码构建成功、也不是单独 git/gh 能跑。
  这个脚本只做**文件组装**，不启动任何进程。启动由包里的「启动.cmd」负责，
  且默认使用包内自己的数据目录与独立端口。

  组成：
    UC.exe                 桌面壳（从 -DesktopExe 取，默认 desktop/src-tauri/target/release/uc-desktop.exe）
    console-*.exe          后端（从 -BinDir 取，默认 rust/target/release）
    local/data, local/models  隔离数据目录（空目录 + .uc-portable 标记）
    启动.cmd / 停止.cmd    设置本包路径与端口后启动/停止控制面
    README.txt             写明 WebView2 前置、端口、数据位置、怎么验

  三条硬约束：
    1. 包里任何文件都不许出现作者机器绝对路径（脚本只写相对路径，check-portable.mjs 会复核）
    2. 不覆盖正在运行实例的 exe（默认目标目录带时间戳，另起一套）
    3. 不启动进程、不改系统环境变量、不写注册表
#>
[CmdletBinding()]
param(
  [string]$BinDir = '',
  [string]$DesktopExe = '',
  [string]$OutDir = '',
  [int]$Port = 0,
  [string]$RepoRoot = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$script:ScriptDir = Split-Path -Parent $PSCommandPath

function Info($m) { Write-Host "  $m" }
function Step($m) { Write-Host ""; Write-Host "== $m" }

if ($RepoRoot) { $root = (Resolve-Path $RepoRoot).Path }
else { $root = (Resolve-Path (Join-Path $script:ScriptDir '..\..')).Path }

if (-not $BinDir) { $BinDir = Join-Path $root 'rust\target\release' }
if (-not $DesktopExe) { $DesktopExe = Join-Path $root 'desktop\src-tauri\target\release\uc-desktop.exe' }
if (-not $OutDir) {
  $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
  $OutDir = Join-Path (Join-Path $env:USERPROFILE 'AppData\Local\Temp') "uc-portable-$stamp"
}

Step "来源"
Info "后端目录 $BinDir"
Info "桌面程序 $DesktopExe"
Info "输出目录 $OutDir"

# ---------------------------------------------------------------- 必要性检查

$required = @(
  'console-supervisor.exe',
  'console-mcp.exe',
  'console-office.exe',
  'console-memory-v2-http.exe',
  'console-memory-v2-onnx.exe',
  'console-memory-v2-vector-index.exe',
  'console-media.exe',
  'console-git.exe'
)
$missing = @()
foreach ($exe in $required) {
  if (-not (Test-Path (Join-Path $BinDir $exe))) { $missing += $exe }
}
if ($missing.Count -gt 0) {
  throw "后端目录里缺：$($missing -join ', ')。先构建：cargo build --locked --release --workspace --manifest-path rust/Cargo.toml"
}
if (-not (Test-Path $DesktopExe)) {
  throw "找不到桌面壳：$DesktopExe。先构建：npm run build:tauri（或 desktop 下 cargo build --release）"
}

# 端口：**六个服务全要隔离**（2026-12-10 实撞：只改控制面端口时，office/memory/git/bili
# 仍用固定默认端口 8787/19391/19398/19394，子服务发现「端口被占 + 数据根不匹配」直接拒启，
# 结果是控制面起来了但 allReady 永远 false）。这里给一整段偏移，任一被占就换下一段。
function Test-PortFree($p) {
  $inUse = Get-NetTCPConnection -State Listen -LocalPort $p -ErrorAction SilentlyContinue
  return -not $inUse
}

$ports = $null
foreach ($base in @(18300, 18310, 18320, 18330, 18340, 18350, 18360, 18370, 18380)) {
  $candidate = [ordered]@{
    CONSOLE_PORT = $base + 95
    OFFICE_PORT  = $base + 87
    UC_MEMORY_V2_PORT    = $base + 91
    MEDIA_PORT   = $base + 94
    GIT_PORT     = $base + 98
  }
  if (-not $Port) {
    $allFree = $true
    foreach ($v in $candidate.Values) { if (-not (Test-PortFree $v)) { $allFree = $false; break } }
    if ($allFree) { $ports = $candidate; break }
  } else {
    # 指定了控制面端口：其余按同段推导，全部都必须是空的
    if ($Port -ne $candidate.CONSOLE_PORT) { continue }
    $ports = $candidate
    foreach ($v in $ports.Values) { if (-not (Test-PortFree $v)) { throw "端口 $v 已被占用（不能和正在跑的实例抢）" } }
    break
  }
}
if (-not $ports) { throw '找不到一整段空闲端口，用 -Port 指定控制面端口（其余按同段推导）' }
$controlPort = $ports.CONSOLE_PORT
Info ("端口段：控制面 $($ports.CONSOLE_PORT) / office $($ports.OFFICE_PORT) / memory $($ports.UC_MEMORY_V2_PORT) / media $($ports.MEDIA_PORT) / git $($ports.GIT_PORT)")

# ---------------------------------------------------------------- 目录与文件

Step '组装'
if (Test-Path $OutDir) { throw "输出目录已存在，换个名字或先删掉：$OutDir" }
$binTarget = Join-Path $OutDir 'bin'
$dataTarget = Join-Path $OutDir 'local\data'
$modelsTarget = Join-Path $OutDir 'local\models'
New-Item -ItemType Directory -Path $binTarget -Force | Out-Null
New-Item -ItemType Directory -Path $dataTarget -Force | Out-Null
New-Item -ItemType Directory -Path $modelsTarget -Force | Out-Null

foreach ($f in Get-ChildItem -File -Path $BinDir | Where-Object { $_.Name -in $required }) {
  Copy-Item $f.FullName (Join-Path $binTarget $f.Name) -Force
}
Copy-Item $DesktopExe (Join-Path $OutDir 'UC.exe') -Force
# 便携标记：桌面壳据此把数据放在包内 local/，不写 %LOCALAPPDATA%
Set-Content -Path (Join-Path $OutDir '.uc-portable') -Value 'portable' -Encoding ascii -NoNewline

# 内置 git/gh（如果已经用 scripts/bundle/bundle-git-gh.ps1 备好）
$bundleGit = Join-Path $root 'desktop\src-tauri\bin'
$binDirForGit = Join-Path $OutDir 'bin\ucbin'
if (Test-Path $bundleGit) {
  New-Item -ItemType Directory -Path $binDirForGit -Force | Out-Null
  $gitExe = Join-Path $bundleGit 'git\cmd\git.exe'
  $ghExe = Join-Path $bundleGit 'gh.exe'
  if (Test-Path $gitExe) {
    Copy-Item (Join-Path $bundleGit 'git') $binDirForGit -Recurse -Force
    Info '已带上内置 Git for Windows'
  }
  if (Test-Path $ghExe) {
    Copy-Item $ghExe (Join-Path $binDirForGit 'gh.exe') -Force
    Info '已带上内置 gh.exe'
  }
} else {
  Info '没有 desktop/src-tauri/bin（没打包内置 git/gh）：本次验收会用到系统 PATH 里的 git，属「待验」'
}

# ---------------------------------------------------------------- 启动/停止脚本

$startCmd = @"
@echo off
rem 便携测试包：只动这个目录自己的数据和端口，不碰系统环境、不碰别的实例。
setlocal
set "UC_HOME=%~dp0"
set "CONSOLE_DATA_ROOT=%UC_HOME%local\data"
set "CONSOLE_MODELS_ROOT=%UC_HOME%local\models"
rem 六个服务端口全要错开：只改控制面端口时子服务仍会用默认端口，
rem 撞上正在用的实例会以「数据根不匹配」拒启（实测 allReady 永远 false）。
set "CONSOLE_PORT=$($ports.CONSOLE_PORT)"
set "OFFICE_PORT=$($ports.OFFICE_PORT)"
set "UC_MEMORY_V2_PORT=$($ports.UC_MEMORY_V2_PORT)"
set "MEDIA_PORT=$($ports.MEDIA_PORT)"
set "GIT_PORT=$($ports.GIT_PORT)"
set "OFFICE_DOT_WAKE_ENABLED=0"
set "CONSOLE_ENABLE_DOUYIN=0"
set "NO_PROXY=127.0.0.1,localhost"
rem 验收不能借作者机器上已登录的 gh：配置目录指到包内空目录，并清掉可能继承的令牌
set "GH_CONFIG_DIR=%UC_HOME%gh-config"
set "GH_TOKEN="
set "GITHUB_TOKEN="
if not exist "%GH_CONFIG_DIR%" mkdir "%GH_CONFIG_DIR%"
if exist "%UC_HOME%bin\ucbin\git" set "UC_BIN_DIR=%UC_HOME%bin\ucbin"
echo 数据目录: %CONSOLE_DATA_ROOT%
echo 端口: 控制面 %CONSOLE_PORT% / office %OFFICE_PORT% / memory %UC_MEMORY_V2_PORT% / media %MEDIA_PORT% / git %GIT_PORT%
echo 内置 git/gh: %UC_BIN_DIR%
start "" "%UC_HOME%bin\console-supervisor.exe"
echo 控制面已拉起（看不到黑窗口是正常的）。下一步双击「打开界面.cmd」或访问 http://127.0.0.1:%CONSOLE_PORT%/health
endlocal
"@
Set-Content -Path (Join-Path $OutDir '启动.cmd') -Value $startCmd -Encoding ascii

$stopCmd = @"
@echo off
rem 只停这个包里的控制面（按可执行文件路径匹配，不动别的实例）
setlocal
set "UC_HOME=%~dp0"
powershell -NoProfile -Command "Get-CimInstance Win32_Process -Filter \"Name='console-supervisor.exe'\" | Where-Object { `$_.ExecutablePath -like (Join-Path '%UC_HOME%' 'bin*') } | ForEach-Object { Stop-Process -Id `$_.ProcessId -Force -ErrorAction SilentlyContinue; Write-Host ('已停止 ' + `$_.ProcessId) }"
endlocal
"@
# 打开界面：显式指定端口与**包内**的 WebView2 数据目录。
# 双重目的：① 桌面壳连的是本包控制面（不是默认 19395）；② 不跟机器上别的 UC 抢
# %LOCALAPPDATA%\com.hyr980.uc\EBWebView（抢到会报 WebView2 0x800700AA「资源在使用中」）。
$openCmd = @"
@echo off
rem 桌面壳自己也要六个端口（lib.rs 拿 CONSOLE_PORT/OFFICE_PORT/UC_MEMORY_V2_PORT/GIT_PORT 等），
rem 只设控制面端口的话，Git 页面会去连默认 19398（正在用的那套）——实测踩过。
setlocal
set "UC_HOME=%~dp0"
set "CONSOLE_PORT=$($ports.CONSOLE_PORT)"
set "OFFICE_PORT=$($ports.OFFICE_PORT)"
set "UC_MEMORY_V2_PORT=$($ports.UC_MEMORY_V2_PORT)"
set "MEDIA_PORT=$($ports.MEDIA_PORT)"
set "GIT_PORT=$($ports.GIT_PORT)"
set "CONSOLE_DATA_ROOT=%UC_HOME%local\data"
set "CONSOLE_MODELS_ROOT=%UC_HOME%local\models"
rem 不借作者机器的 gh 登录态
set "GH_CONFIG_DIR=%UC_HOME%gh-config"
set "GH_TOKEN="
set "GITHUB_TOKEN="
if not exist "%GH_CONFIG_DIR%" mkdir "%GH_CONFIG_DIR%"
set "WEBVIEW2_USER_DATA_FOLDER=%UC_HOME%wv2-data"
if not exist "%WEBVIEW2_USER_DATA_FOLDER%" mkdir "%WEBVIEW2_USER_DATA_FOLDER%"
start "" "%UC_HOME%UC.exe"
endlocal
"@
Set-Content -Path (Join-Path $OutDir '打开界面.cmd') -Value $openCmd -Encoding ascii
Set-Content -Path (Join-Path $OutDir '停止.cmd') -Value $stopCmd -Encoding ascii

$readme = @"
统一控制台 便携测试包
====================

这是什么
--------
一套独立的 UC 实例：后端在 bin\，桌面壳是 UC.exe，数据只在 local\ 下。
不写注册表、不装服务、不碰你正在用的那套 UC，也不改系统环境变量。

前置条件
--------
1. Windows 10/11 自带 WebView2 Runtime 一般够用；没有的话桌面端白屏，
   先装 https://developer.microsoft.com/microsoft-edge/webview2/ （系统级运行时）。
2. 不需要 Node.js / Rust / 原仓库源码 —— 包里只有编译好的 exe。

第一次启动
----------
1. 双击「启动.cmd」（控制面会以无窗口方式在后台起来）。
2. 双击「打开界面.cmd」（不要直接双击 UC.exe，否则会连默认 19395 并争用 WebView2 数据目录），界面应连到本包的控制面（端口见上面的 echo）。
3. 验证控制面：浏览器打开 http://127.0.0.1:$($ports.CONSOLE_PORT)/health 和 /status，
   看 allReady、实例 ID、dataRoot 是否指向本包的 local\data。

数据与回滚
----------
所有数据都在 local\data（记忆库、办公室、Git 归属记录）。
想回滚：停掉「停止.cmd」，整个目录删掉即可，不留残留。
不要把这个目录指向别处已有实例的数据（会互相写坏）。

Git 验收提示
------------
- 如果 bin\ucbin 里有内置 git/gh，Git 板块用的就是包里的，不依赖系统 PATH。
- 若没有 bin\ucbin，本次验的是「系统里已装 git」的情况，干净机结论不成立，要记「待验」。
"@
Set-Content -Path (Join-Path $OutDir 'README.txt') -Value $readme -Encoding utf8

Step '结果'
Info "包在 $OutDir"
Get-ChildItem -Path $OutDir -Recurse -File | Measure-Object -Property Length -Sum |
  ForEach-Object { Info ("共 " + $_.Count + " 个文件，" + [math]::Round($_.Sum / 1MB, 1) + " MB") }
Write-Host ''
Write-Host "下一步（脚本不代跑）：双击 $(Join-Path $OutDir '启动.cmd') 再开 UC.exe；核对 /health 与 /status 的实例 ID、dataRoot。"
Write-Host "离线核对：node scripts/bundle/check-portable.mjs `"$OutDir`""
