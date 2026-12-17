param([ValidateSet('Install','Remove','Test','Bypass')]$Action='Install',[string]$NodePath)
$env:PSModulePath="$PSHOME\Modules;$env:PSModulePath"
$ErrorActionPreference='Stop'
$base=Join-Path ([Environment]::GetFolderPath('LocalApplicationData')) 'UnifiedConsole\CodexProxy'
$key='CODEX_CLI_PATH'
$current=[Environment]::GetEnvironmentVariable($key,'User')
$owned=$current -and $current.StartsWith("$base\",[StringComparison]::OrdinalIgnoreCase) -and (Split-Path $current -Leaf) -eq 'uc-codex-proxy-launcher.exe'
if($Action -eq 'Remove'){
 if($owned){[Environment]::SetEnvironmentVariable($key,$null,'User'); 'UC override removed'}
 $path=Join-Path ([Environment]::GetFolderPath('Desktop')) 'Codex 无代理启动.lnk'
 if(Test-Path $path){
  $shortcut=(New-Object -ComObject WScript.Shell).CreateShortcut($path)
  if($shortcut.Arguments -eq ('-NoProfile -WindowStyle Hidden -File "'+$base+'\desktop-proxy.ps1" -Action Bypass')){Remove-Item -LiteralPath $path}
 }
 return
}
$pkg=Get-AppxPackage OpenAI.Codex | Select-Object -First 1
if(!$pkg){throw 'Codex Desktop not found'}
$app=Join-Path $pkg.InstallLocation 'app\ChatGPT.exe'
if($Action -eq 'Bypass'){
 if(Get-Process ChatGPT -ErrorAction SilentlyContinue | Where-Object {$_.Path -eq $app}){
  (New-Object -ComObject WScript.Shell).Popup('Exit Codex completely first.',0,'Codex',48) | Out-Null
  return
 }
 $env:CODEX_CLI_PATH=$null
 $info=New-Object Diagnostics.ProcessStartInfo
 $info.FileName=$app
 $info.WorkingDirectory=Split-Path $app
 $info.UseShellExecute=$false
 [Diagnostics.Process]::Start($info) | Out-Null
 return
}
if(($current -and !$owned) -or [Environment]::GetEnvironmentVariable($key,'Machine')){throw 'Existing CLI override preserved'}
if(!$NodePath){$NodePath=(Get-Command node.exe).Source}
$source="$PSScriptRoot\bin\launcher-src\UcCodexProxyLauncher.cs"
$proxy="$PSScriptRoot\app-server-proxy.mjs"
$id=(Get-FileHash $source).Hash.Substring(0,12)+(Get-FileHash $proxy).Hash.Substring(0,12)+(Get-FileHash $NodePath).Hash.Substring(0,12)
$dir=Join-Path $base $id
$exe="$dir\uc-codex-proxy-launcher.exe"
New-Item $dir -ItemType Directory -Force | Out-Null
if(!(Test-Path $exe)){
 & "$env:windir\Microsoft.NET\Framework64\v4.0.30319\csc.exe" /nologo /codepage:65001 /optimize+ /define:UC_DESKTOP "/out:$exe" $source
 if($LASTEXITCODE){throw 'Launcher build failed'}
}
Copy-Item $proxy "$dir\app-server-proxy.mjs" -Force
Set-Content "$dir\node.txt" $NodePath -Encoding UTF8
$check=Join-Path $base ('check-'+[guid]::NewGuid())
$env:CODEX_HOME=$check
New-Item $env:CODEX_HOME -ItemType Directory | Out-Null
$env:UC_CODEX_PROXY_STATE_DIR="$env:CODEX_HOME\unified-console-state"
$env:CODEX_CLI_PATH=$exe
$real=Join-Path $pkg.InstallLocation "app\resources\codex.exe"
 $info=New-Object Diagnostics.ProcessStartInfo
 $info.FileName=$env:CODEX_CLI_PATH
 $info.Arguments='app-server'
 $info.UseShellExecute=$false
 $info.RedirectStandardInput=$true
 $info.RedirectStandardOutput=$true
 $info.CreateNoWindow=$true
 $proc=[Diagnostics.Process]::Start($info)
 $file="$env:UC_CODEX_PROXY_STATE_DIR\app-server-proxy.json"
 try {
  for($i=0;$i -lt 100 -and !(Test-Path -LiteralPath $file) -and !$proc.HasExited;$i++){Start-Sleep -Milliseconds 100}
  if(!(Test-Path -LiteralPath $file)){
   $proc.Refresh()
   if($proc.HasExited){$why="launcher exited, exit code $($proc.ExitCode)"}else{$why="launcher pid $($proc.Id) still running"}
   throw "Self-check failed: state file not created within 10s ($why); expected $file"
  }
  $state=Get-Content -LiteralPath $file -Raw | ConvertFrom-Json
  if((Get-Process -Id $state.childPid).Path -ne $real){throw 'CLI mismatch'}
  $status=Invoke-RestMethod "http://127.0.0.1:$($state.port)/status" -Headers @{'x-uc-proxy-token'=$state.token} -TimeoutSec 4 -MaximumRedirection 0
  if(!$status.ok){throw 'Status failed'}
  $proc.StandardInput.WriteLine('{"id":1,"method":"initialize","params":{"clientInfo":{"name":"uc_check","version":"1.0"}}}')
  $line=$proc.StandardOutput.ReadLineAsync()
  if(!$line.Wait(8000) -or !($line.Result | ConvertFrom-Json).result){throw 'Initialize failed'}
  "PASS status + initialize $real"
  $proc.StandardInput.Close()
  if(!$proc.WaitForExit(8000)){throw 'Shutdown timeout'}
  if(Test-Path -LiteralPath $file){throw 'State file left behind'}
  'PASS shutdown'
 } finally {
  # Ensure the launcher process is gone even when the body threw before graceful shutdown.
  try { if(!$proc.HasExited){ $proc.StandardInput.Close(); if(!$proc.WaitForExit(3000)){ $proc.Kill(); [void]$proc.WaitForExit(3000) } } } catch {}
  # Always remove the temporary check-<guid> CODEX_HOME (success or failure).
  try {
   if(Test-Path -LiteralPath $check){
    $resolved=(Resolve-Path -LiteralPath $check).Path
    if((Split-Path $resolved) -eq $base -and (Split-Path $resolved -Leaf) -match '^check-[a-f0-9-]{36}$'){
     Remove-Item -LiteralPath $resolved -Recurse -Force
    }
   }
  } catch { Write-Warning ("Failed to remove self-check temp dir " + $check + ": " + $_.Exception.Message) }
 }
if($Action -eq 'Install'){
 Copy-Item $PSCommandPath "$base\desktop-proxy.ps1" -Force
 $link=(New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path ([Environment]::GetFolderPath('Desktop')) 'Codex 无代理启动.lnk'))
 $link.TargetPath="$env:windir\System32\WindowsPowerShell\v1.0\powershell.exe"
 $link.Arguments='-NoProfile -WindowStyle Hidden -File "'+$base+'\desktop-proxy.ps1" -Action Bypass'
 $link.IconLocation="$app,0"
 $link.Save()
 [Environment]::SetEnvironmentVariable($key,$exe,'User')
 if([Environment]::GetEnvironmentVariable($key,'User') -ne $exe){throw 'Setting failed'}
 'UC proxy enabled. Exit Codex completely and reopen normally.'
}


