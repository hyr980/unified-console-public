param([ValidateSet('Remove')]$Action='Remove')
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
