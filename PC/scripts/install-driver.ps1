# QDisplay driver installer for Virtual Display Driver (MIT, legal open source).
# https://github.com/VirtualDrivers/Virtual-Display-Driver
#
# Installs the signed driver shipped in this folder, removes the old Parsec VDD
# if it is still present, writes QDisplay's portrait/landscape modes, and
# removes the old startup entry. Runs elevated (UAC prompt). "Start with
# Windows" is opt-in from the QDisplay window (unchecked by default).
[CmdletBinding()]
param(
    [switch]$Elevated,
    [string]$TaskName = "QDisplay"
)

$ErrorActionPreference = "Stop"
$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$LogDir = Join-Path $env:LOCALAPPDATA "QDisplay"
New-Item -ItemType Directory -Force -Path $LogDir | Out-Null
$LogFile = Join-Path $LogDir "install-driver.log"

function Log([string]$Message) {
    $line = "{0}  {1}" -f (Get-Date -Format "HH:mm:ss"), $Message
    Write-Host $line
    try { Add-Content -LiteralPath $LogFile -Value $line -Encoding UTF8 } catch { }
}

$identity = [Security.Principal.WindowsIdentity]::GetCurrent()
$principal = New-Object Security.Principal.WindowsPrincipal($identity)
$isAdmin = $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

if (-not $isAdmin) {
    $argList = @(
        "-NoProfile", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-File", "`"$PSCommandPath`"", "-Elevated"
    )
    Log "Requesting administrator approval..."
    try {
        $p = Start-Process -FilePath "powershell.exe" -Verb RunAs -ArgumentList $argList -PassThru -ErrorAction Stop
        $p.WaitForExit()
        exit $p.ExitCode
    } catch {
        Log "Elevation failed or was cancelled: $($_.Exception.Message)"
        exit 1
    }
}

Log "=== QDisplay driver setup (elevated) ==="
Log "Files: $ScriptDir"

# In a release the driver files sit next to this script (Driver\). In the
# source tree they live in PC\assets\driver.
$DriverDir = $ScriptDir
if (-not (Test-Path -LiteralPath (Join-Path $DriverDir "MttVDD.inf"))) {
    $candidate = Join-Path (Split-Path -Parent $ScriptDir) "assets\driver"
    if (Test-Path -LiteralPath (Join-Path $candidate "MttVDD.inf")) { $DriverDir = $candidate }
}
$inf = Join-Path $DriverDir "MttVDD.inf"
$cat = Join-Path $DriverDir "MttVDD.cat"
$dll = Join-Path $DriverDir "MttVDD.dll"
$nefcon = Join-Path $DriverDir "nefconw.exe"
$settingsSource = Join-Path $DriverDir "vdd_settings.xml"
foreach ($file in @($inf, $cat, $dll, $nefcon, $settingsSource)) {
    if (-not (Test-Path -LiteralPath $file)) {
        Log "Missing file: $file"
        exit 1
    }
}

# ---------------------------------------------------------------------------
# 1. Remove the proprietary Parsec VDD if it is still installed.
# ---------------------------------------------------------------------------
try {
    $parsec = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {
        ($_.FriendlyName -match "Parsec") -or ($_.InstanceId -match "PARSEC")
    }
    foreach ($dev in $parsec) {
        Log "Removing old Parsec device: $($dev.FriendlyName) [$($dev.InstanceId)]"
        & pnputil.exe /remove-device $dev.InstanceId 2>&1 | Out-Null
    }
    $enum = & pnputil.exe /enum-drivers 2>&1
    $blocks = ($enum -join "`n") -split "`r?`n`r?`n"
    foreach ($block in $blocks) {
        if ($block -match "Parsec Cloud" -and $block -match "Published Name:\s*(\S+\.inf)") {
            $oemInf = $Matches[1]
            Log "Deleting Parsec driver package $oemInf"
            & pnputil.exe /delete-driver $oemInf /uninstall /force 2>&1 | Out-Null
        }
    }
} catch {
    Log "Parsec cleanup skipped: $($_.Exception.Message)"
}

# ---------------------------------------------------------------------------
# 2. Trust the SignPath Foundation certificate used to sign the driver.
# ---------------------------------------------------------------------------
try {
    $certs = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2Collection
    $certs.Import([IO.File]::ReadAllBytes($cat))
    $certDir = Join-Path $env:TEMP "qdisplay-certs"
    New-Item -ItemType Directory -Force -Path $certDir | Out-Null
    $index = 0
    foreach ($cert in $certs) {
        # Only publisher certificates need to be trusted for driver install.
        if ($cert.Subject -match "SignPath" -or $cert.Subject -match "Virtual") {
            $cerFile = Join-Path $certDir ("cert{0}.cer" -f $index)
            [IO.File]::WriteAllBytes($cerFile, $cert.Export([Security.Cryptography.X509Certificates.X509ContentType]::Cert))
            Import-Certificate -FilePath $cerFile -CertStoreLocation "Cert:\LocalMachine\TrustedPublisher" | Out-Null
            Log "Trusted publisher certificate: $($cert.Subject)"
        }
        $index++
    }
    Remove-Item $certDir -Recurse -Force -ErrorAction SilentlyContinue
} catch {
    Log "Certificate import warning: $($_.Exception.Message)"
}

# ---------------------------------------------------------------------------
# 3. Write the persistent monitor configuration.
# ---------------------------------------------------------------------------
$confDir = "C:\VirtualDisplayDriver"
try {
    $vddPath = (Get-ItemProperty -Path "HKLM:\SOFTWARE\MikeTheTech\VirtualDisplayDriver" -Name VDDPATH -ErrorAction SilentlyContinue).VDDPATH
    if ($vddPath -and (Test-Path -LiteralPath $vddPath)) { $confDir = $vddPath }
} catch { }
New-Item -ItemType Directory -Force -Path $confDir | Out-Null
$settingsTarget = Join-Path $confDir "vdd_settings.xml"
if (Test-Path -LiteralPath $settingsTarget) {
    Copy-Item -LiteralPath $settingsTarget -Destination ($settingsTarget + ".qdisplay-backup") -Force -ErrorAction SilentlyContinue
}
Copy-Item -LiteralPath $settingsSource -Destination $settingsTarget -Force
# Let the non-elevated host/tray update the display count through the driver pipe.
& icacls.exe $confDir /grant "*S-1-5-32-545:(OI)(CI)M" /T /Q 2>&1 | Out-Null
Log "Wrote $settingsTarget"

# ---------------------------------------------------------------------------
# 4. Install the driver package and create Root\MttVDD.
# ---------------------------------------------------------------------------
Log "Installing Virtual Display Driver package..."
& $nefcon --install-driver --inf-path $inf 2>&1 | ForEach-Object { Log "  $_" }
$installCode = $LASTEXITCODE
Log "nefcon --install-driver exit=$installCode"

$existing = Get-PnpDevice -ErrorAction SilentlyContinue | Where-Object {
    $_.InstanceId -match "^ROOT\\MTTVDD" -or $_.FriendlyName -eq "Virtual Display Driver"
}
if (-not $existing) {
    Log "Creating root device Root\MttVDD..."
    & $nefcon --create-device-node --hardware-id "Root\MttVDD" --class-name "Display" --class-guid "{4d36e968-e325-11ce-bfc1-08002be10318}" 2>&1 | ForEach-Object { Log "  $_" }
    Log "nefcon --create-device-node exit=$LASTEXITCODE"
}
# Binding the package to the (new or existing) device. A freshly created root
# node has no driver until the INF is explicitly installed on it.
Start-Sleep -Milliseconds 500
& pnputil.exe /add-driver $inf /install 2>&1 | ForEach-Object { Log "  $_" }
Log "pnputil add-driver /install exit=$LASTEXITCODE"
# Restart the actual instance (its number can differ on other PCs).
Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object {
    ($_.Class -eq "Display" -and $_.FriendlyName -eq "Virtual Display Driver") -or
    $_.InstanceId -match "^ROOT\\MTTVDD"
} | ForEach-Object {
    Log "Restarting device $($_.InstanceId)"
    & pnputil.exe /restart-device $_.InstanceId 2>&1 | Out-Null
}

# Wait for the monitor device to appear.
$ready = $false
for ($i = 0; $i -lt 30; $i++) {
    $dev = Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object {
        $_.FriendlyName -eq "Virtual Display Driver" -and $_.Class -eq "Display"
    }
    if ($dev) {
        Log "Virtual Display Driver is present ($($dev.InstanceId), status=$($dev.Status))"
        $ready = $true
        break
    }
    Start-Sleep -Milliseconds 500
}
if (-not $ready) {
    Log "Driver did not appear yet; trying a device scan..."
    & pnputil.exe /scan-devices 2>&1 | Out-Null
    Start-Sleep -Seconds 3
    $dev = Get-PnpDevice -PresentOnly -ErrorAction SilentlyContinue | Where-Object {
        $_.FriendlyName -eq "Virtual Display Driver" -and $_.Class -eq "Display"
    }
    if ($dev) { $ready = $true; Log "Virtual Display Driver appeared after scan ($($dev.Status))" }
}
if (-not $ready) {
    Log "ERROR: Virtual Display Driver did not install. Check setupapi.dev.log / the driver log in $confDir\Logs."
    exit 1
}

# ---------------------------------------------------------------------------
# 5. Windows Firewall: allow streaming and Wi-Fi auto-discovery on the LAN.
# ---------------------------------------------------------------------------
try {
    & netsh.exe advfirewall firewall delete rule name="QDisplay Streaming TCP" 2>&1 | Out-Null
    & netsh.exe advfirewall firewall delete rule name="QDisplay Discovery UDP" 2>&1 | Out-Null
    & netsh.exe advfirewall firewall add rule name="QDisplay Streaming TCP" dir=in action=allow protocol=TCP localport=52380-52389 profile=any 2>&1 | Out-Null
    & netsh.exe advfirewall firewall add rule name="QDisplay Discovery UDP" dir=in action=allow protocol=UDP localport=52382 profile=any 2>&1 | Out-Null
    Log "Added Windows Firewall rules for QDisplay (TCP 52380-52389, UDP 52382)"
} catch {
    Log "Firewall rule setup warning: $($_.Exception.Message)"
}

# ---------------------------------------------------------------------------
# 6. "Start with Windows" is unchecked by default. The QDisplay window owns
#    the QDisplayTray startup value when the user ticks the checkbox; remove
#    only the legacy installer-created QDisplay value.
# ---------------------------------------------------------------------------
try {
    $runKey = "HKCU:\Software\Microsoft\Windows\CurrentVersion\Run"
    if (Test-Path $runKey) {
        Remove-ItemProperty -Path $runKey -Name "QDisplay" -ErrorAction SilentlyContinue
        Log "Legacy startup entry removed (Start with Windows is opt-in in QDisplay)"
    }
} catch {
    Log "Could not clean legacy startup entry: $($_.Exception.Message)"
}

Log "Driver installation complete."
exit 0
