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

if not defined NODE_EXE (
  echo.
  echo [错误] 找不到 Node.js。
  echo 宿主插件是 .mjs 脚本，需要一个 Node 运行时（22.19 或更新）。
  echo 装一个再来：https://nodejs.org/
  echo.
  pause
  exit /b 1
)

rem ---- 版本检查：要求 22.19+（主版本 22 时次级也要 >= 19；主版本 > 22 直接放行）
rem     2026-12-12 审查（L1）：原来只比主版本 >= 22，而报错文案写的是「22.19 或更新」，
rem     两者对不上 —— Node 22.0~22.18 会被放过。这里把次级也一起比。
for /f "tokens=1,2 delims=." %%a in ('"%NODE_EXE%" -v 2^>nul') do (
  set "NODE_MAJOR=%%a"
  set "NODE_MINOR=%%b"
)
set "NODE_MAJOR=%NODE_MAJOR:v=%"
if not defined NODE_MAJOR set "NODE_MAJOR=0"
if not defined NODE_MINOR set "NODE_MINOR=0"
set "NODE_OK=0"
if %NODE_MAJOR% GTR 22 set "NODE_OK=1"
if %NODE_MAJOR% EQU 22 if %NODE_MINOR% GEQ 19 set "NODE_OK=1"
if "%NODE_OK%"=="0" (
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
