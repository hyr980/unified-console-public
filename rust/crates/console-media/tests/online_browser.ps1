# Set CHROME_BIN to chrome-headless-shell.exe. Requires ffmpeg on PATH.
param([string]$Browser = $env:CHROME_BIN)
$ErrorActionPreference = 'Stop'
if (-not $Browser -or -not (Test-Path -LiteralPath $Browser -PathType Leaf)) {
    throw 'Specify a Chromium headless-shell executable with -Browser'
}
$old = $env:UC_MEDIA_TEST_FIXTURE
$dir = Join-Path ([IO.Path]::GetTempPath()) ('uc-video-test-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $dir | Out-Null
Push-Location (Split-Path $PSScriptRoot -Parent)
try {
    $env:UC_MEDIA_TEST_FIXTURE = Join-Path $dir 'video.html'
    cargo test --offline -p console-media --test online_browser -- --ignored
    if ($LASTEXITCODE -ne 0) { throw 'Failed to build browser fixture' }
    $url = [uri]::new($env:UC_MEDIA_TEST_FIXTURE).AbsoluteUri
    $html = & $Browser "--user-data-dir=$dir\profile" --dump-dom --disable-gpu --no-first-run --mute-audio --disable-sync --disable-background-networking --virtual-time-budget=5000 $url
    $status = $html | Select-String '<output id="status">'
    if ($LASTEXITCODE -ne 0 -or "$status" -notmatch '<output id="status">PASS</output>') {
        throw "Video and subtitle test failed: $status"
    }
    Write-Output 'PASS: captured red video pixels and timed subtitle, rejected a mismatched ID, preserved player state.'
} finally {
    Pop-Location
    $env:UC_MEDIA_TEST_FIXTURE = $old
    $absolute = (Resolve-Path -LiteralPath $dir).Path
    if ($absolute -eq [IO.Path]::GetFullPath($dir) -and (Split-Path $absolute -Leaf) -match '^uc-video-test-[0-9a-f]{32}$') {
        Remove-Item -LiteralPath $absolute -Recurse -Force
    }
}
