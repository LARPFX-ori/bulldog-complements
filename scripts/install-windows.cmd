@echo off
setlocal enabledelayedexpansion

REM Installs Bulldog Complements OpenFX (.ofx.bundle) plugins on Windows via CMD.
REM Usage:
REM   install-windows.cmd [TargetDir]
REM Default TargetDir: C:\Program Files\Common Files\OFX\Plugins

set "SCRIPT_DIR=%~dp0"
if "%SCRIPT_DIR:~-1%"=="\" set "SCRIPT_DIR=%SCRIPT_DIR:~0,-1%"

set "TARGET_DIR=%~1"
if "%TARGET_DIR%"=="" set "TARGET_DIR=C:\Program Files\Common Files\OFX\Plugins"

set "SOURCE_DIR="
if exist "%SCRIPT_DIR%\BulldogContinuus.ofx.bundle" (
    set "SOURCE_DIR=%SCRIPT_DIR%"
) else if exist "%SCRIPT_DIR%\..\dist\BulldogContinuus.ofx.bundle" (
    for %%I in ("%SCRIPT_DIR%\..\dist") do set "SOURCE_DIR=%%~fI"
) else if exist "%CD%\BulldogContinuus.ofx.bundle" (
    set "SOURCE_DIR=%CD%"
)

if "%SOURCE_DIR%"=="" (
    echo [ERROR] Could not locate Bulldog*.ofx.bundle directories.
    echo Extract the release archive first or run from the repository root after packaging into dist\.
    exit /b 1
)

echo Installing Bulldog Complements OpenFX bundles:
echo   Source: %SOURCE_DIR%
echo   Target: %TARGET_DIR%

if not exist "%TARGET_DIR%" (
    mkdir "%TARGET_DIR%" 2>nul
    if errorlevel 1 (
        echo [ERROR] Failed to create "%TARGET_DIR%". Run this script as Administrator or pass a user-writable TargetDir.
        exit /b 1
    )
)

set "COUNT=0"
for /D %%B in ("%SOURCE_DIR%\Bulldog*.ofx.bundle") do (
    set "NAME=%%~nxB"
    set "DEST=%TARGET_DIR%\!NAME!"
    if exist "!DEST!" rmdir /S /Q "!DEST!" 2>nul
    xcopy "%%~fB" "!DEST!\" /E /I /Y /Q >nul
    if errorlevel 1 (
        echo [ERROR] Failed to copy !NAME! into "%TARGET_DIR%". Try running as Administrator.
        exit /b 1
    )
    echo   Installed !NAME!
    set /a COUNT+=1
)

if "%COUNT%"=="0" (
    echo [ERROR] No Bulldog*.ofx.bundle directories found in "%SOURCE_DIR%".
    exit /b 1
)

echo.
echo Done (%COUNT% bundles installed). Restart your OpenFX host (Neoveg, DaVinci Resolve, VEGAS Pro, Natron, etc.).
exit /b 0
