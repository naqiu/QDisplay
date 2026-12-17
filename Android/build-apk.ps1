$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

if (-not $env:JAVA_HOME) {
    $studioJbr = "C:\Program Files\Android\Android Studio\jbr"
    if (Test-Path $studioJbr) {
        $env:JAVA_HOME = $studioJbr
    }
}

if (-not $env:ANDROID_HOME) {
    if ($env:ANDROID_SDK_ROOT) {
        $env:ANDROID_HOME = $env:ANDROID_SDK_ROOT
    } elseif (Test-Path (Join-Path $env:LOCALAPPDATA "Android\Sdk")) {
        $env:ANDROID_HOME = Join-Path $env:LOCALAPPDATA "Android\Sdk"
    }
}

if (-not $env:ANDROID_HOME) {
    throw "Android SDK not found. Set ANDROID_HOME."
}

# Run through cmd so Gradle's stderr notes (for example javac deprecation
# warnings) are not promoted to terminating PowerShell errors.
& cmd /c ".\gradlew.bat --no-daemon assembleDebug 2>&1"
if ($LASTEXITCODE -ne 0) {
    throw "Gradle build failed"
}

Copy-Item "app\build\outputs\apk\debug\app-debug.apk" "QDisplay-debug.apk" -Force
Write-Host ""
Write-Host "APK: $(Join-Path $PSScriptRoot 'QDisplay-debug.apk')"
Write-Host "Install over USB with: .\install-usb.ps1"
