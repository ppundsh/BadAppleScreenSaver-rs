@echo off
setlocal
title Bad Apple!! rs - Uninstall

rem Remove the idle-watcher autostart for the *invoking* user before elevating (HKCU of an
rem over-the-shoulder admin would be a different hive).
reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v BadAppleScreenSaver-rs /f >nul 2>&1
reg delete "HKCU\Software\BadAppleScreenSaver-rs" /f >nul 2>&1

echo [1/4] Checking Administrator privileges...
net session >nul 2>&1
if %errorlevel% neq 0 (
    echo Requesting Administrator privileges...
    rem Pass the invoking user's profile folders so per-user data of *this* user is removed
    rem even when UAC elevates with a different (over-the-shoulder) admin account.
    powershell -NoProfile -ExecutionPolicy Bypass -Command "Start-Process -FilePath $env:ComSpec -ArgumentList '/c','\"\"%~f0\" \"%APPDATA%\" \"%LOCALAPPDATA%\"\"' -Verb RunAs"
    exit /b
)

set "USER_APPDATA=%~1"
set "USER_LOCALAPPDATA=%~2"
if "%USER_APPDATA%"=="" set "USER_APPDATA=%APPDATA%"
if "%USER_LOCALAPPDATA%"=="" set "USER_LOCALAPPDATA=%LOCALAPPDATA%"

echo [2/4] Stopping running screensaver / idle-watcher processes...
taskkill /F /IM BadAppleScreenSaver-rs.scr >nul 2>&1
taskkill /F /IM BadAppleScreenSaver-rs.exe >nul 2>&1

echo [3/4] Removing installed .scr files...
if exist "%SystemRoot%\System32\BadAppleScreenSaver-rs.scr" del /F /Q "%SystemRoot%\System32\BadAppleScreenSaver-rs.scr"
if exist "%SystemRoot%\SysWOW64\BadAppleScreenSaver-rs.scr" del /F /Q "%SystemRoot%\SysWOW64\BadAppleScreenSaver-rs.scr"
del /F /Q "%SystemRoot%\System32\BadAppleScreenSaver-rs.scr.old-*" >nul 2>&1

echo [4/4] Clearing screensaver registry entry, config, video cache and staged updates...
powershell -NoProfile -Command "$p='HKCU:\Control Panel\Desktop'; $v=(Get-ItemProperty -Path $p -Name 'SCRNSAVE.EXE' -ErrorAction SilentlyContinue).'SCRNSAVE.EXE'; if ($v -and ($v -like '*BadAppleScreenSaver-rs*')) { Remove-ItemProperty -Path $p -Name 'SCRNSAVE.EXE' -ErrorAction SilentlyContinue }"
rem Config lives in %APPDATA%\BadAppleScreenSaver-rs (older docs said "BadAppleScreenSaver").
if exist "%USER_APPDATA%\BadAppleScreenSaver-rs" rmdir /S /Q "%USER_APPDATA%\BadAppleScreenSaver-rs"
if exist "%USER_APPDATA%\BadAppleScreenSaver" rmdir /S /Q "%USER_APPDATA%\BadAppleScreenSaver"
rem Extracted MP4 cache + staged updates.
if exist "%USER_LOCALAPPDATA%\BadAppleScreenSaver-rs" rmdir /S /Q "%USER_LOCALAPPDATA%\BadAppleScreenSaver-rs"

echo.
echo Uninstall complete!
pause
