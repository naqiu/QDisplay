$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

# Prefer the adb bundled with the release, then an explicit ADB env var,
# then the Android SDK, then PATH.
$adbCandidates = New-Object System.Collections.Generic.List[string]
$adbCandidates.Add((Join-Path (Split-Path -Parent $PSScriptRoot) "QDisplay-Release\bin\adb.exe"))
if ($env:ADB) { $adbCandidates.Add($env:ADB) }
$sdk = if ($env:ANDROID_HOME) { $env:ANDROID_HOME } elseif ($env:ANDROID_SDK_ROOT) { $env:ANDROID_SDK_ROOT } else { Join-Path $env:LOCALAPPDATA "Android\Sdk" }
$adbCandidates.Add((Join-Path $sdk "platform-tools\adb.exe"))
$adbCandidates.Add("adb.exe")
$adb = $adbCandidates | Where-Object { $_ -and (Test-Path -LiteralPath $_) } | Select-Object -First 1
if (-not $adb) {
    throw "adb not found. Keep the QDisplay-Release folder next to Android\, install Android platform-tools, or set the ADB environment variable."
}

# Prefer the current release APK. Fall back to build outputs if you rebuilt.
$apkCandidates = @(
    (Join-Path (Split-Path -Parent $PSScriptRoot) "QDisplay-Release\Android\QDisplay.apk"),
    (Join-Path $PSScriptRoot "QDisplay-debug.apk"),
    (Join-Path $PSScriptRoot "app\build\outputs\apk\debug\app-debug.apk")
)
$apk = $apkCandidates | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
if (-not $apk) {
    throw "QDisplay.apk not found. Expected at QDisplay-Release\Android\QDisplay.apk (or run .\build-apk.ps1)."
}

Write-Host "adb: $adb"
Write-Host "APK: $apk ($((Get-Item -LiteralPath $apk).LastWriteTime))"

& $adb start-server 2>&1 | Out-Null
$lines = & $adb devices
Write-Host ($lines -join "`n")

$authorized = @()
$unauthorized = @()
foreach ($line in $lines) {
    if ($line -match "^(\S+)\s+device\s*$") { $authorized += $Matches[1] }
    elseif ($line -match "^(\S+)\s+unauthorized") { $unauthorized += $Matches[1] }
}

if ($unauthorized.Count -gt 0) {
    throw "Device $($unauthorized -join ', ') is unauthorized. Unlock it and tap 'Allow' on the 'Allow USB debugging?' prompt, then run this again."
}
if ($authorized.Count -eq 0) {
    throw "No authorized Android device is connected. Connect the USB cable with USB debugging enabled and run this again."
}

$installed = @()
foreach ($serial in $authorized) {
    Write-Host ""
    Write-Host "Installing on $serial ..."
    & $adb -s $serial install -r $apk
    if ($LASTEXITCODE -ne 0) {
        Write-Warning "Install failed on $serial"
        continue
    }
    # USB transport: the device reaches the host through the adb reverse tunnel.
    & $adb -s $serial reverse tcp:52380 tcp:52380 | Out-Null
    & $adb -s $serial reverse tcp:52381 tcp:52381 | Out-Null
    & $adb -s $serial shell am force-stop com.qdisplay.client | Out-Null
    & $adb -s $serial shell am start -n com.qdisplay.client/.MainActivity --ez qdisplay.usb true --ei qdisplay.port 52380 | Out-Null
    $installed += $serial
}

Write-Host ""
if ($installed.Count -gt 0) {
    Write-Host "Installed and launched QDisplay on: $($installed -join ', ')"
    Write-Host "Make sure QDisplay is running on the PC (QDisplay-Release\QDisplay.exe)."
} else {
    throw "No device was installed successfully."
}
