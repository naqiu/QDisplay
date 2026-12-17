@echo off
setlocal
rem Install the current QDisplay APK on every connected USB Android device
rem (USB debugging must be on and the device authorized), set up adb reverse
rem and launch the app. Double-click this file.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0install-usb.ps1"
if errorlevel 1 (
  echo.
  pause
) else (
  timeout /t 2 /nobreak >nul
)
