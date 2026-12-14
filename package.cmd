@echo off
setlocal DisableDelayedExpansion
cd /d "%~dp0" || exit /b 1
cargo build --release --locked || exit /b 1
if not defined MAKENSIS for %%F in (makensis.exe) do set "MAKENSIS=%%~$PATH:F"
if not defined MAKENSIS if exist "%ProgramFiles(x86)%\NSIS\makensis.exe" set "MAKENSIS=%ProgramFiles(x86)%\NSIS\makensis.exe"
if not defined MAKENSIS for /d %%D in ("%LOCALAPPDATA%\electron-builder\Cache\nsis\nsis-*") do if exist "%%~fD\makensis.exe" set "MAKENSIS=%%~fD\makensis.exe"
if not defined MAKENSIS (
    echo Install NSIS 3 or set MAKENSIS to the full path of makensis.exe.
    exit /b 1
)
"%MAKENSIS%" /V2 /INPUTCHARSET UTF8 installer.nsi || exit /b 1
powershell.exe -NoProfile -Command "$ErrorActionPreference = 'Stop'; $setup = Get-Item -LiteralPath 'target\SyncProxyEnv-Setup.exe'; $hash = (Get-FileHash -LiteralPath $setup.FullName -Algorithm SHA256).Hash; Set-Content -LiteralPath ($setup.FullName + '.sha256') -Encoding ascii -Value ($hash + '  ' + $setup.Name)" || exit /b 1
echo Created target\SyncProxyEnv-Setup.exe and its SHA-256 checksum.
