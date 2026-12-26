@echo off
setlocal enabledelayedexpansion

set "ROOT_DIR=%~dp0"
if "%ROOT_DIR:~-1%"=="\" set "ROOT_DIR=%ROOT_DIR:~0,-1%"
set "DIST_DIR=%ROOT_DIR%\dist"

echo ============================================================
echo   PixelAlexMonitor - Unified Windows + Android Build
echo ============================================================

:: Ensure Cargo is on PATH
where cargo >nul 2>&1
if errorlevel 1 (
    if exist "%USERPROFILE%\.cargo\bin\cargo.exe" (
        set "PATH=%USERPROFILE%\.cargo\bin;%PATH%"
    ) else (
        echo [ERROR] Rust/Cargo not found. Install rustup ^(x86_64-pc-windows-gnu or msvc^) first.
        exit /b 1
    )
)

:: Ensure Android local.properties is configured
if not exist "%ROOT_DIR%\client-android\local.properties" (
    set "SDK_PATH="
    if defined ANDROID_HOME if exist "%ANDROID_HOME%" set "SDK_PATH=%ANDROID_HOME%"
    if not defined SDK_PATH if defined ANDROID_SDK_ROOT if exist "%ANDROID_SDK_ROOT%" set "SDK_PATH=%ANDROID_SDK_ROOT%"
    if not defined SDK_PATH if exist "%LOCALAPPDATA%\Android\Sdk" set "SDK_PATH=%LOCALAPPDATA%\Android\Sdk"

    if defined SDK_PATH (
        set "ESCAPED_SDK=!SDK_PATH:\=\\!"
        set "ESCAPED_SDK=!ESCAPED_SDK::=\:!"
        echo sdk.dir=!ESCAPED_SDK!>"%ROOT_DIR%\client-android\local.properties"
        echo [INFO] Auto-generated client-android\local.properties
    ) else (
        echo [ERROR] Android SDK not found. Set ANDROID_HOME or create client-android\local.properties.
        exit /b 1
    )
)

echo.
echo [1/3] Building Windows Host ^(PixelAlexMonitorHost.exe - Release^)...
pushd "%ROOT_DIR%\host-windows"
cargo build --release
if errorlevel 1 (
    popd
    echo [ERROR] Failed to build PixelAlexMonitorHost.exe
    exit /b 1
)
popd

echo.
echo [2/3] Building Android Client ^(PixelAlexMonitor.apk - assembleDebug^)...
pushd "%ROOT_DIR%\client-android"
call gradlew.bat assembleDebug
if errorlevel 1 (
    popd
    echo [ERROR] Failed to build PixelAlexMonitor.apk
    exit /b 1
)
popd

echo.
echo [3/3] Packaging artifacts into dist\...
if not exist "%DIST_DIR%" mkdir "%DIST_DIR%"
copy /Y "%ROOT_DIR%\host-windows\target\release\PixelAlexMonitorHost.exe" "%DIST_DIR%\PixelAlexMonitorHost.exe" >nul
if errorlevel 1 (
    echo [ERROR] Failed to copy PixelAlexMonitorHost.exe to dist\
    exit /b 1
)
copy /Y "%ROOT_DIR%\client-android\app\build\outputs\apk\debug\app-debug.apk" "%DIST_DIR%\PixelAlexMonitor.apk" >nul
if errorlevel 1 (
    echo [ERROR] Failed to copy PixelAlexMonitor.apk to dist\
    exit /b 1
)

echo.
echo ============================================================
echo   BUILD SUCCEEDED
echo   - %DIST_DIR%\PixelAlexMonitorHost.exe
echo   - %DIST_DIR%\PixelAlexMonitor.apk
echo ============================================================
exit /b 0
