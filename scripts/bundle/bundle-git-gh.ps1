<#
.SYNOPSIS
  可重复地准备「内置 Git for Windows + GitHub CLI」，供安装包随包携带。

.DESCRIPTION
  这是发行环节的工具，不部署、不发布、不改系统 PATH、不装到机器上。

  四档用法：
    -SelfTest                    离线自检：只证明「哈希不符要拦」这条逻辑真的会拦（不需要网络）
    -Pin [-GitTag x] [-GhTag y]  查官方发布页，把版本 / 资产名 / 官方 URL / SHA256 写进 pins.json
    -FromLocal <zip|exe>         离线组装：用你手上已有的官方安装包/压缩包，仍然校验 SHA256
    默认                          按 pins.json 下载官方资产 → 校验 → 解到暂存目录 → 生成 manifest

  产出（都在工作树里，已在 .gitignore 排掉，不会进提交）：
    desktop/src-tauri/bin/git/         Git for Windows 完整解压内容（不是单独一个 git.exe）
    desktop/src-tauri/bin/gh.exe
    desktop/src-tauri/bin/manifest.json 版本 + 每个文件的 SHA256（可重复核对）
    third-party-licenses/git-for-windows-<ver>.txt / github-cli-<ver>.txt

.NOTES
  下载外部二进制属于要单独确认的动作：默认模式下脚本会先打印「要下什么、多大、从哪下」，
  必须显式加 -Yes 才真下载。没有 -Yes 就只打印计划并退出。
#>
[CmdletBinding()]
param(
  [switch]$Pin,
  [switch]$SelfTest,
  [switch]$Yes,
  [string]$GitTag = '',
  [string]$GhTag = '',
  [string]$FromLocal = '',
  [string]$CacheDir = '',
  [string]$RepoRoot = ''
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

$script:Failures = 0
$script:ScriptDir = Split-Path -Parent $PSCommandPath
function Info($m) { Write-Host "  $m" }
function Step($m) { Write-Host ""; Write-Host "== $m" }
function Fail($m) { Write-Host "  FAIL $m" -ForegroundColor Red; $script:Failures++ }

# ---------------------------------------------------------------- 路径

function Resolve-RepoRoot {
  if ($RepoRoot) { return (Resolve-Path $RepoRoot).Path }
  # 脚本在 <repo>/scripts/bundle/ 下，往上两级就是仓库根
  # ⚠️ 不能在函数里用 $MyInvocation.MyCommand.Path：那在函数作用域里指向函数本身（没有 Path 属性）
  return (Resolve-Path (Join-Path $script:ScriptDir '..\..')).Path
}

function Get-CacheDir($root) {
  if ($CacheDir) { return $CacheDir }
  $base = $env:LOCALAPPDATA
  if (-not $base) { $base = [System.IO.Path]::GetTempPath() }
  return (Join-Path $base 'uc-bundle-cache')
}

function Get-Sha256($path) {
  (Get-FileHash -Path $path -Algorithm SHA256).Hash.ToLowerInvariant()
}

# ---------------------------------------------------------------- 自检（离线）

function Invoke-SelfTest {
  Step 'SelfTest：校验逻辑必须能拦住被篡改的文件'
  $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("uc-bundle-selftest-" + [guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    $f = Join-Path $tmp 'payload.bin'
    [System.IO.File]::WriteAllBytes($f, [byte[]](1..64))
    $good = Get-Sha256 $f
    Info "算出来的 SHA256：$good"

    # 1) 哈希一致 → 通过
    if ($good -eq (Get-Sha256 $f)) { Info 'ok  一致时校验通过' } else { Fail '一致时却没通过' }

    # 2) 文件被改 → 必须不一致
    [System.IO.File]::WriteAllBytes($f, [byte[]](1..63))
    if ((Get-Sha256 $f) -ne $good) { Info 'ok  改动后哈希变了（校验会拦住）' } else { Fail '改动后哈希没变，校验形同虚设' }

    # 3) 期望值不符 → 必须抛错
    $threw = $false
    try { Assert-Hash $f $good } catch { $threw = $true }
    if ($threw) { Info 'ok  期望值不符时 Assert-Hash 会抛错' } else { Fail '期望值不符却没抛错' }

    # 4) pins 未固定 → 必须拒绝出包
    $emptyPins = Join-Path $tmp 'pins.json'
    '{"schemaVersion":1,"gitForWindows":{"version":"","sha256":""},"githubCli":{"version":"","sha256":""}}' |
      Set-Content -Path $emptyPins -Encoding UTF8
    $pins = Get-Content -Raw -Path $emptyPins | ConvertFrom-Json
    $threw = $false
    try { Assert-Pins $pins } catch { $threw = $true }
    if ($threw) { Info 'ok  pins 没固定时会拒绝出包' } else { Fail 'pins 没固定却放行了' }
  } finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
  }
  if ($script:Failures -gt 0) { throw "SelfTest 有 $script:Failures 条没过" }
  Write-Host '  SelfTest 全部通过'
}

function Assert-Hash($path, $expect) {
  $actual = Get-Sha256 $path
  if ($actual -ne $expect.ToLowerInvariant()) {
    throw "SHA256 不符：$path`n  期望 $expect`n  实际 $actual"
  }
}

function Assert-Pins($pins) {
  foreach ($k in @('gitForWindows', 'githubCli')) {
    $p = $pins.$k
    if (-not $p -or -not $p.version -or -not $p.sha256 -or -not $p.url) {
      throw "pins.json 里 $k 还没固定（version / url / sha256 都要有）。先跑 -Pin。"
    }
  }
}

# ---------------------------------------------------------------- 固定版本（要网络）

function Get-Release($repo, $tag) {
  $headers = @{ 'User-Agent' = 'uc-bundle-pin' }
  if ($env:GITHUB_TOKEN) { $headers['Authorization'] = "Bearer $env:GITHUB_TOKEN" }
  $uri = if ($tag) { "https://api.github.com/repos/$repo/releases/tags/$tag" } else { "https://api.github.com/repos/$repo/releases/latest" }
  Invoke-RestMethod -Uri $uri -Headers $headers -TimeoutSec 60
}

function Get-AssetDigest($asset) {
  # GitHub 新版 release API 会带 digest（形如 sha256:xxxx）；没有就返回空，不猜
  if ($asset.PSObject.Properties.Name -contains 'digest' -and $asset.digest) {
    return ($asset.digest -replace '^sha256:', '').ToLowerInvariant()
  }
  return ''
}

function Invoke-Pin($root) {
  Step '固定版本：从官方 release API 读 tag / 资产 / 摘要'
  $pinsPath = Join-Path $root 'scripts\bundle\git-gh-pins.json'
  $pins = Get-Content -Raw -Path $pinsPath | ConvertFrom-Json

  $gitRel = Get-Release 'git-for-windows/git' $GitTag
  $gitAsset = $gitRel.assets | Where-Object { $_.name -match '^MinGit-.*-64-bit\.zip$' } | Select-Object -First 1
  if (-not $gitAsset) { throw "Git for Windows $($gitRel.tag_name) 没有找到 MinGit 64 位 zip 资产" }
  $gitDigest = Get-AssetDigest $gitAsset
  if (-not $gitDigest) { throw '官方资产没给 digest，无法固定 SHA256：请手工核对后填 pins.json（不猜）' }

  $ghRel = Get-Release 'cli/cli' $GhTag
  $ghAsset = $ghRel.assets | Where-Object { $_.name -match '^gh_.*_windows_amd64\.zip$' } | Select-Object -First 1
  if (-not $ghAsset) { throw "GitHub CLI $($ghRel.tag_name) 没有找到 windows_amd64 zip" }
  $ghDigest = Get-AssetDigest $ghAsset
  if (-not $ghDigest) { throw '官方 gh 资产没给 digest，无法固定 SHA256：请手工核对后填 pins.json' }

  $pins.gitForWindows = [ordered]@{
    version = ($gitRel.tag_name -replace '^v', '')
    tag     = $gitRel.tag_name
    asset   = $gitAsset.name
    url     = $gitAsset.browser_download_url
    sha256  = $gitDigest
    format  = 'zip'
    license = 'GPL-2.0'
    licenseFileInArchive = 'LICENSE.txt'
  }
  $pins.githubCli = [ordered]@{
    version = ($ghRel.tag_name -replace '^v', '')
    tag     = $ghRel.tag_name
    asset   = $ghAsset.name
    url     = $ghAsset.browser_download_url
    sha256  = $ghDigest
    license = 'MIT'
    licenseFileInArchive = 'LICENSE'
  }
  $pins.updatedAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
  $pins | ConvertTo-Json -Depth 8 | Set-Content -Path $pinsPath -Encoding UTF8
  Info "git for windows $(($pins.gitForWindows).version) ← $($gitAsset.name)"
  Info "github cli     $(($pins.githubCli).version) ← $($ghAsset.name)"
  Info "已写回 $pinsPath"
}

# ---------------------------------------------------------------- 下载 / 校验 / 组装

function Get-Asset($pins, $key, $cache) {
  $p = $pins.$key
  $dest = Join-Path $cache $p.asset
  if (Test-Path $dest) {
    Info "缓存命中 $($p.asset)"
  }
  Info "来源 $($p.url)"
  # 清单里不一定记了大小（可选字段）；没有就老实说未知，别在 StrictMode 下读不存在的属性
  $mb = if ($p.PSObject.Properties.Name -contains 'sizeBytes' -and $p.sizeBytes) {
    [math]::Round($p.sizeBytes / 1MB, 1)
  } else { $null }
  if ($mb) { Info "大小 $mb MB" } else { Info "大小 未知（清单没记）" }
  if (-not $Yes) {
    throw "没有 -Yes：按约定先打印计划、不下载。确认后再跑一次并加 -Yes。"
  }
  if (-not (Test-Path $dest)) {
    Invoke-WebRequest -Uri $p.url -OutFile $dest -UseBasicParsing -TimeoutSec 1800
  }
  Assert-Hash $dest $p.sha256
  Info "SHA256 校验通过 $($p.sha256)"
  return $dest
}

function Expand-GitArchive($archive, $target, $format) {
  # 优先走「纯数据解包」：MinGit 是普通 ZIP，Expand-Archive 即可，不执行任何外来程序。
  # 只有 PortableGit 的自解压 exe 才需要运行它（#4778 要求避免这种路线）。
  if (Test-Path $target) { Remove-Item -Recurse -Force $target }
  New-Item -ItemType Directory -Path $target -Force | Out-Null
  if ($format -eq 'zip' -or $archive -like '*.zip') {
    Expand-Archive -Path $archive -DestinationPath $target -Force
  } else {
    $p = Start-Process -FilePath $archive -ArgumentList "-o`"$target`"", '-y' -Wait -PassThru
    if ($p.ExitCode -ne 0) { throw "解压 PortableGit 失败（退出码 $($p.ExitCode)）" }
  }
  if (-not (Test-Path (Join-Path $target 'cmd\git.exe'))) { throw "解压后没找到 cmd\git.exe，包结构可能变了" }
}

function Expand-Gh($archive, $target) {
  $tmp = Join-Path ([System.IO.Path]::GetTempPath()) ("uc-gh-" + [guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $tmp -Force | Out-Null
  try {
    Expand-Archive -Path $archive -DestinationPath $tmp -Force
    $exe = Get-ChildItem -Recurse -Filter 'gh.exe' -Path $tmp | Select-Object -First 1
    if (-not $exe) { throw 'zip 里没找到 gh.exe' }
    Copy-Item $exe.FullName (Join-Path $target 'gh.exe') -Force
    # ⚠️ 许可文件要在清理临时目录之前复制出来（原来返回临时路径，finally 一删就废）
    $lic = Get-ChildItem -Recurse -Filter 'LICENSE' -Path $tmp | Select-Object -First 1
    if ($lic) { $kept = Join-Path $target 'gh-LICENSE.txt'; Copy-Item $lic.FullName $kept -Force; return $kept }
    return $null
  } finally {
    Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
  }
}

function New-Manifest($root, $pins, $stage) {
  $files = @()
  $items = [System.Collections.Generic.List[object]]::new()
  Get-ChildItem -Recurse -File -Path $stage | ForEach-Object {
    $rel = $_.FullName.Substring($stage.Length).TrimStart('\', '/').Replace('\', '/')
    $items.Add([ordered]@{ path = $rel; sha256 = (Get-Sha256 $_.FullName); bytes = $_.Length })
  }
  $files = $items.ToArray()
  [Array]::Sort($files, [System.Comparison[object]]{ param($a, $b) [System.StringComparer]::Ordinal.Compare([string]$a.path, [string]$b.path) })
  $manifest = [ordered]@{
    schemaVersion = 1
    builtAt = (Get-Date).ToUniversalTime().ToString('yyyy-MM-ddTHH:mm:ssZ')
    gitForWindows = [ordered]@{ version = $pins.gitForWindows.version; asset = $pins.gitForWindows.asset; sha256 = $pins.gitForWindows.sha256 }
    githubCli = [ordered]@{ version = $pins.githubCli.version; asset = $pins.githubCli.asset; sha256 = $pins.githubCli.sha256 }
    files = @($files)
  }
  $manifest | ConvertTo-Json -Depth 6 | Set-Content -Path (Join-Path $stage 'manifest.json') -Encoding UTF8
  Info "manifest 写了 $($files.Count) 个文件"
}

function Invoke-Bundle($root) {
  $pinsPath = Join-Path $root 'scripts\bundle\git-gh-pins.json'
  $pins = Get-Content -Raw -Path $pinsPath | ConvertFrom-Json
  Assert-Pins $pins

  $cache = Get-CacheDir $root
  New-Item -ItemType Directory -Path $cache -Force | Out-Null
  $stage = Join-Path $root 'desktop\src-tauri\bin'
  New-Item -ItemType Directory -Path $stage -Force | Out-Null
  $licDir = Join-Path $root 'third-party-licenses'
  New-Item -ItemType Directory -Path $licDir -Force | Out-Null

  Step 'Git for Windows'
  $gitArchive = if ($FromLocal -and ($FromLocal -match 'PortableGit|MinGit')) { $FromLocal } else { Get-Asset $pins 'gitForWindows' $cache }
  if ($FromLocal) { Assert-Hash $gitArchive $pins.gitForWindows.sha256 }
  $gitTarget = Join-Path $stage 'git'
  Expand-GitArchive $gitArchive $gitTarget $pins.gitForWindows.format
  Info "Git 解压到 $gitTarget"

  Step 'GitHub CLI'
  $ghArchive = if ($FromLocal -and $FromLocal -match 'gh_') { $FromLocal } else { Get-Asset $pins 'githubCli' $cache }
  if ($FromLocal) { Assert-Hash $ghArchive $pins.githubCli.sha256 }
  $ghLicense = Expand-Gh $ghArchive $stage
  Info "gh.exe 放到 $stage"

  Step '许可证文本'
  foreach ($cand in @($pins.gitForWindows.licenseFileInArchive, 'LICENSE.txt', 'COPYING', 'LICENSE')) {
    if (-not $cand) { continue }
    $try = Join-Path $gitTarget $cand
    if (Test-Path $try) { $gitLicense = $try; break }
  }
  if ($gitLicense) {


    Copy-Item $gitLicense (Join-Path $licDir ("git-for-windows-" + $pins.gitForWindows.version + '.txt')) -Force
    Info "已复制 Git 的 GPL-2.0 文本"
  } else {
    Fail "Git 包里没找到 $($pins.gitForWindows.licenseFileInArchive)，许可证文本要手工补"
  }
  if ($ghLicense) {
    Copy-Item $ghLicense (Join-Path $licDir ("github-cli-" + $pins.githubCli.version + '.txt')) -Force
    Info '已复制 gh 的 MIT 文本'
  } else {
    Fail 'gh 包里没找到 LICENSE，许可证文本要手工补'
  }

  Step 'manifest'
  New-Manifest $root $pins $stage

  if ($script:Failures -gt 0) { throw "打包有 $($script:Failures) 条没过" }
  Write-Host ''
  Write-Host '完成。产物在 desktop/src-tauri/bin/（.gitignore 已排掉，不进提交）。'
  Write-Host '下一步：按 docs/内置Git与gh.md 把 resources 接进 Tauri bundle，再在干净机跑那五条判据。'
}

# ---------------------------------------------------------------- 主流程

$root = Resolve-RepoRoot
Write-Host "仓库根：$root"

if ($SelfTest) {
  Invoke-SelfTest
  exit 0
}

if ($Pin) {
  Invoke-Pin $root
  exit 0
}

Invoke-Bundle $root
