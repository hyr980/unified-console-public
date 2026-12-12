@echo off
chcp 936 >nul
setlocal
rem UC 宿主插件安装器（Windows 启动器）
rem 真正的逻辑在同目录的 install-host-plugin.mjs。

set "TOOLS_DIR=%~dp0"

rem ---- 找 Node（22.19+）。依次试：PATH 里的 node、常见安装位置
set "NODE_EXE="
for %%N in (node.exe) do if not defined NODE_EXE set "NODE_EXE=%%~$PATH:N"
if not defined NODE_EXE if exist "%ProgramFiles%\nodejs\node.exe" set "NODE_EXE=%ProgramFiles%\nodejs\node.exe"
if not defined NODE_EXE if exist "%LOCALAPPDATA%\Programs\nodejs\node.exe" set "NODE_EXE=%LOCALAPPDATA%\Programs\nodejs\node.exe"
if not defined NODE_EXE if exist "D:\node22LTS\node.exe" set "NODE_EXE=D:\node22LTS\node.exe"

if not defined NODE_EXE (
  echo.
  echo [错误] 找不到 Node.js。
  echo 宿主插件是 .mjs 脚本，需要一个 Node 运行时（22.19 或更新）。
  echo 装一个再来：https://nodejs.org/
  echo.
  pause
  exit /b 1
)

rem ---- 版本检查：主版本必须 >= 22
for /f "tokens=1 delims=." %%v in ('"%NODE_EXE%" -v 2^>nul') do set "NODE_MAJOR=%%v"
set "NODE_MAJOR=%NODE_MAJOR:v=%"
if not defined NODE_MAJOR set "NODE_MAJOR=0"
if %NODE_MAJOR% LSS 22 (
  echo.
  echo [错误] Node 版本太旧：找的是 "%NODE_EXE%"
  "%NODE_EXE%" -v
  echo 插件要求 22.19 或更新，请升级后再跑。
  echo.
  pause
  exit /b 1
)

echo.
echo 用 Node: "%NODE_EXE%"
"%NODE_EXE%" "%TOOLS_DIR%install-host-plugin.mjs" %*

echo.
pause
endlocal
