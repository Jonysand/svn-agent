@echo off
setlocal EnableExtensions

rem Self-updating stdio launcher for svn-agent.
rem - Keeps stdout pure for MCP JSON-RPC (all download/log output goes to stderr or NUL).
rem - Installs into %LOCALAPPDATA%\SvnCliForAgent\bin (override with SVNAGENT_INSTALL_DIR).

set "PKG_VERSION=0.1.2"
set "PKG_SHA256=5CCFB3190BD8D109200CDCB6AE5EC87800A62F80B01BBF8EF2508E2BDBEF90BE"
set "PKG_URL=https://github.com/Jonysand/svn-agent/releases/download/v%PKG_VERSION%/svn-agent-%PKG_VERSION%-windows-x64.zip"

if "%SVNAGENT_INSTALL_DIR%"=="" (
  set "INSTALL_DIR=%LOCALAPPDATA%\SvnCliForAgent\bin"
) else (
  set "INSTALL_DIR=%SVNAGENT_INSTALL_DIR%"
)
set "EXE=%INSTALL_DIR%\svn-agent.exe"
set "VER_FILE=%INSTALL_DIR%\VERSION.txt"

set "CUR_VER="
if exist "%VER_FILE%" (
  for /f "usebackq delims=" %%V in ("%VER_FILE%") do set "CUR_VER=%%V"
)

set "NEED_INSTALL=0"
if not exist "%EXE%" set "NEED_INSTALL=1"
if not "%CUR_VER%"=="%PKG_VERSION%" set "NEED_INSTALL=1"

if "%NEED_INSTALL%"=="0" goto :run

set "WORK=%TEMP%\svn-agent-bootstrap-%RANDOM%-%RANDOM%"
mkdir "%WORK%" >nul 2>nul
if errorlevel 1 (
  >&2 echo [svn-agent] failed to create temp directory
  exit /b 1
)
set "ZIP=%WORK%\pkg.zip"
set "UNPACK=%WORK%\pkg"
mkdir "%UNPACK%" >nul 2>nul

>&2 echo [svn-agent] downloading v%PKG_VERSION% ...
curl.exe -fsSL --retry 3 --connect-timeout 10 -o "%ZIP%" "%PKG_URL%" >nul
if errorlevel 1 (
  >&2 echo [svn-agent] download failed: %PKG_URL%
  goto :cleanup_fail
)

set "ACTUAL_HASH="
call :get_sha256 "%ZIP%" ACTUAL_HASH
if /i not "%ACTUAL_HASH%"=="%PKG_SHA256%" (
  >&2 echo [svn-agent] SHA256 mismatch: expected %PKG_SHA256% got %ACTUAL_HASH%
  goto :cleanup_fail
)

tar.exe -xf "%ZIP%" -C "%UNPACK%" >nul
if errorlevel 1 (
  >&2 echo [svn-agent] failed to extract archive
  goto :cleanup_fail
)

mkdir "%INSTALL_DIR%" >nul 2>nul
if not exist "%EXE%" goto :copy_files
rem If existing exe is locked by a running process, rename it aside first.
copy /Y "%UNPACK%\svn-agent.exe" "%INSTALL_DIR%\svn-agent.exe.new" >nul 2>nul
move /Y "%INSTALL_DIR%\svn-agent.exe" "%INSTALL_DIR%\svn-agent.exe.old.%RANDOM%" >nul 2>nul
move /Y "%INSTALL_DIR%\svn-agent.exe.new" "%INSTALL_DIR%\svn-agent.exe" >nul 2>nul
if not exist "%EXE%" copy /Y "%UNPACK%\svn-agent.exe" "%EXE%" >nul

:copy_files
for %%F in ("%UNPACK%\*") do (
  if /i not "%%~nxF"=="VERSION.txt" copy /Y "%%F" "%INSTALL_DIR%\" >nul 2>nul
)
copy /Y "%UNPACK%\VERSION.txt" "%VER_FILE%" >nul 2>nul

rmdir /s /q "%WORK%" >nul 2>nul
goto :run

:cleanup_fail
rmdir /s /q "%WORK%" >nul 2>nul
exit /b 1

:run
rem Hand stdin/stdout/stderr directly to svn-agent.exe via cmd native call (no PowerShell pipeline).
if "%~1"=="" (
  call "%EXE%" mcp
) else (
  call "%EXE%" %*
)
exit /b %errorlevel%

:get_sha256
rem Uses native certutil.exe (no PowerShell dependency)
setlocal EnableDelayedExpansion
set "HASH_LINE="
for /f "skip=1 delims=" %%L in ('certutil.exe -hashfile "%~1" SHA256 2^>nul') do (
  if not defined HASH_LINE set "HASH_LINE=%%L"
)
set "HASH_LINE=!HASH_LINE: =!"
endlocal & set "%~2=%HASH_LINE%"
goto :eof
