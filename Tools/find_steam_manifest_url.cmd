@echo off
setlocal EnableExtensions
title Aether Steam manifest URL finder
cd /d "%~dp0.."

if not "%~1"=="" (
  powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0find_steam_manifest_url.ps1" %*
  exit /b %errorlevel%
)

:menu
echo.
echo   Aether Steam manifest URL finder
echo   --------------------------------
echo   Looks up commit-pinned Steam client manifest URLs from SteamTracking.
echo.
echo   1^) List recent Stable builds
echo   2^) Find manifest_url by build ID
echo   3^) Generate JSON snippet by build ID
echo   0^) Exit
echo.
set "CHOICE="
set /p "CHOICE=Choice: "
if errorlevel 1 goto :eof

if "%CHOICE%"=="0" goto :eof
if "%CHOICE%"=="1" goto :list
if "%CHOICE%"=="2" goto :find_url
if "%CHOICE%"=="3" goto :find_json

echo Invalid choice.
goto :menu

:list
echo.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0find_steam_manifest_url.ps1" -List -Limit 10
echo.
pause
goto :menu

:find_url
set "BUILD_ID="
set /p "BUILD_ID=Steam build ID: "
if errorlevel 1 goto :eof
if "%BUILD_ID%"=="" goto :menu
echo.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0find_steam_manifest_url.ps1" -Build "%BUILD_ID%"
echo.
pause
goto :menu

:find_json
set "BUILD_ID="
set /p "BUILD_ID=Steam build ID: "
if errorlevel 1 goto :eof
if "%BUILD_ID%"=="" goto :menu
echo.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0find_steam_manifest_url.ps1" -Build "%BUILD_ID%" -Json
echo.
pause
goto :menu
