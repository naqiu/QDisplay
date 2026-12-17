#requires -Version 5.1
<#
.SYNOPSIS
    One-time setup for the open-source Virtual Display Driver used by QDisplay.

.DESCRIPTION
    QDisplay uses https://github.com/VirtualDrivers/Virtual-Display-Driver (MIT)
    instead of the proprietary Parsec virtual display.

    The driver itself must be installed first with the signed official package
    (Virtual Driver Control -> Dashboard -> Download & install). This script
    then, with administrator rights:
      * sets the persistent monitor count to 1,
      * adds common tablet resolutions (landscape and portrait),
      * asks the running driver to reload its configuration.

    The virtual monitor is persistent: QDisplay reuses it across reconnects and
    never removes it at the end of a session.

.PARAMETER Resolutions
    Extra or replacement resolutions, for example "2560x1600,1600x2560".
    Portrait variants are added automatically for every entry passed here.

.PARAMETER KeepOpen
    Wait for a key press before closing (used when the script re-launches itself
    elevated in a new window).
#>
param(
    [string[]]$Resolutions,
    [switch]$KeepOpen
)

$ErrorActionPreference = "Stop"

$DriverDir = "C:\VirtualDisplayDriver"
$SettingsPath = Join-Path $DriverDir "vdd_settings.xml"
$PipeName = "MTTVirtualDisplayPipe"
$ReleaseUrl = "https://github.com/VirtualDrivers/Virtual-Display-Driver/releases/latest"
$DefaultResolutions = @(
    "1280x800",
    "1920x1200",
    "2000x1200",
    "2560x1440",
    "2560x1600",
    "2800x1752",
    "2960x1848",
    "3000x1920",
    "3840x2160"
)

function Pause-IfRequested {
    if ($KeepOpen) {
        Write-Host ""
        Read-Host "Press Enter to close" | Out-Null
    }
}

function Test-Administrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = New-Object Security.Principal.WindowsPrincipal($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Test-DriverInstalled {
    if (Test-Path "\\.\pipe\$PipeName") {
        return $true
    }
    try {
        $devices = Get-PnpDevice -Class Display -ErrorAction Stop
        return [bool]($devices | Where-Object {
            $_.FriendlyName -match "Virtual Display Driver" -or
            $_.InstanceId -match "MTTVDD"
        })
    } catch {
        return $false
    }
}

function Send-VddCommand {
    param([string]$Command)
    try {
        $pipe = New-Object System.IO.Pipes.NamedPipeClientStream(
            ".", $PipeName,
            [System.IO.Pipes.PipeDirection]::InOut,
            [System.IO.Pipes.PipeOptions]::None)
        try {
            $pipe.Connect(3000)
            $bytes = [Text.Encoding]::Unicode.GetBytes($Command + "`0")
            $pipe.Write($bytes, 0, $bytes.Length)
            $pipe.Flush()
        } finally {
            $pipe.Dispose()
        }
        return $true
    } catch {
        return $false
    }
}

function Get-DefaultSettingsXml {
    $url = "https://raw.githubusercontent.com/VirtualDrivers/Virtual-Display-Driver/master/" +
           "Virtual%20Display%20Driver%20(HDR)/vdd_settings.xml"
    try {
        $response = Invoke-WebRequest -Uri $url -UseBasicParsing -TimeoutSec 20
        if ($response.Content -match "<vdd_settings>") {
            return $response.Content
        }
    } catch {
    }
    return $null
}

function Add-ResolutionNode {
    param(
        [System.Xml.XmlDocument]$Document,
        [System.Xml.XmlElement]$Parent,
        [int]$Width,
        [int]$Height,
        [int]$Refresh
    )
    $resolution = $Document.CreateElement("resolution")
    foreach ($pair in @(@("width", $Width), @("height", $Height), @("refresh_rate", $Refresh))) {
        $node = $Document.CreateElement($pair[0])
        $node.InnerText = [string]$pair[1]
        [void]$resolution.AppendChild($node)
    }
    [void]$Parent.AppendChild($resolution)
}

# ---- Elevate ---------------------------------------------------------------
if (-not (Test-Administrator)) {
    Write-Host "Virtual Display Driver setup needs administrator rights." -ForegroundColor Yellow
    Write-Host "Approve the Windows prompt to continue..."
    $quotedScript = '"' + $PSCommandPath + '"'
    $argLine = "-NoProfile -ExecutionPolicy Bypass -File $quotedScript -KeepOpen"
    if ($Resolutions) {
        $argLine += " -Resolutions `"$($Resolutions -join ',')`""
    }
    try {
        Start-Process -FilePath "powershell.exe" -Verb RunAs -ArgumentList $argLine | Out-Null
    } catch {
        Write-Host "Elevation was cancelled or failed: $($_.Exception.Message)" -ForegroundColor Red
        Write-Host "Right-click PowerShell, choose 'Run as administrator', then run:" -ForegroundColor Yellow
        Write-Host "  powershell -ExecutionPolicy Bypass -File `"$PSCommandPath`"" -ForegroundColor Yellow
        Pause-IfRequested
        exit 1
    }
    exit 0
}

# ---- Check the driver ------------------------------------------------------
$installed = Test-DriverInstalled
if (-not $installed) {
    Write-Host ""
    Write-Host "Virtual Display Driver was not found on this PC." -ForegroundColor Yellow
    Write-Host ""
    Write-Host "Install the signed open-source driver first (free, MIT licence):" -ForegroundColor Cyan
    Write-Host "  1. Open $ReleaseUrl"
    Write-Host "  2. Download 'VirtualDriverControl-*-x64.exe' and run it."
    Write-Host "  3. Dashboard -> Display driver lifecycle -> Download & install."
    Write-Host "  4. Wait until Control shows 'Driver online'."
    Write-Host "  5. Run this script again to configure a persistent tablet monitor."
    Write-Host ""
    Write-Host "Alternative (manual): VirtualDisplayDriver-x64.Driver.Only.zip from the"
    Write-Host "same release, installed through Device Manager -> Add legacy hardware."
    Write-Host ""
    Write-Host "QDisplay no longer uses the Parsec virtual display adapter."
    Pause-IfRequested
    exit 1
}

Write-Host "Virtual Display Driver detected." -ForegroundColor Green

# ---- Write persistent monitor settings -------------------------------------
if (-not (Test-Path $DriverDir)) {
    New-Item -ItemType Directory -Path $DriverDir -Force | Out-Null
}

if (-not (Test-Path $SettingsPath)) {
    Write-Host "Creating $SettingsPath from the upstream defaults..."
    $defaultXml = Get-DefaultSettingsXml
    if (-not $defaultXml) {
        Write-Host "Could not download the default settings file." -ForegroundColor Red
        Write-Host "Open Virtual Driver Control once (it creates vdd_settings.xml), then rerun."
        Pause-IfRequested
        exit 1
    }
    Set-Content -LiteralPath $SettingsPath -Value $defaultXml -Encoding UTF8
}

Copy-Item -LiteralPath $SettingsPath -Destination "$SettingsPath.qdisplay-backup" -Force

try {
    [xml]$doc = Get-Content -LiteralPath $SettingsPath -Raw -Encoding UTF8
} catch {
    Write-Host "Could not parse ${SettingsPath}: $($_.Exception.Message)" -ForegroundColor Red
    Write-Host "Restore the backup $SettingsPath.qdisplay-backup or let Virtual Driver Control recreate it."
    Pause-IfRequested
    exit 1
}

if (-not $doc.DocumentElement -or $doc.DocumentElement.Name -ne "vdd_settings") {
    Write-Host "$SettingsPath does not look like a Virtual Display Driver settings file." -ForegroundColor Red
    Pause-IfRequested
    exit 1
}

$root = $doc.DocumentElement

# monitors/count = 1 (persistent monitor)
$monitors = $root.SelectSingleNode("monitors")
if (-not $monitors) {
    $monitors = $doc.CreateElement("monitors")
    [void]$root.PrependChild($monitors)
}
$countNode = $monitors.SelectSingleNode("count")
if (-not $countNode) {
    $countNode = $doc.CreateElement("count")
    [void]$monitors.AppendChild($countNode)
}
$countNode.InnerText = "1"

# resolutions: common tablet panels, both orientations
if ($Resolutions -and $Resolutions.Count -gt 0) {
    $wanted = @()
    foreach ($item in $Resolutions) {
        foreach ($part in ($item -split "[,;\s]+")) {
            if ($part -match '^\d+x\d+$') { $wanted += $part }
        }
    }
} else {
    $wanted = $DefaultResolutions
}
if ($wanted.Count -eq 0) {
    $wanted = $DefaultResolutions
}

$final = New-Object System.Collections.Generic.List[string]
foreach ($entry in $wanted) {
    $parts = $entry.ToLower().Split("x")
    $w = [int]$parts[0]
    $h = [int]$parts[1]
    foreach ($size in @(@($w, $h), @($h, $w))) {
        # Windows requires even dimensions for H.264/desktop duplication.
        $ew = $size[0] - ($size[0] % 2)
        $eh = $size[1] - ($size[1] % 2)
        $key = "${ew}x${eh}"
        if (-not $final.Contains($key)) {
            $final.Add($key)
        }
    }
}

$resolutionsNode = $root.SelectSingleNode("resolutions")
if (-not $resolutionsNode) {
    $resolutionsNode = $doc.CreateElement("resolutions")
    [void]$root.AppendChild($resolutionsNode)
}
$resolutionsNode.RemoveAll()
foreach ($key in $final) {
    $parts = $key.Split("x")
    Add-ResolutionNode -Document $doc -Parent $resolutionsNode `
        -Width ([int]$parts[0]) -Height ([int]$parts[1]) -Refresh 60
}

# UTF-8 without BOM: the driver's tiny XML parser rejects a BOM.
$settings = New-Object System.Xml.XmlWriterSettings
$settings.Indent = $true
$settings.IndentChars = "    "
$settings.Encoding = New-Object System.Text.UTF8Encoding($false)
$writer = [System.Xml.XmlWriter]::Create($SettingsPath, $settings)
try {
    $doc.Save($writer)
} finally {
    $writer.Dispose()
}

$acl = Get-Acl -LiteralPath $SettingsPath
Write-Host "Configured $SettingsPath" -ForegroundColor Green
Write-Host "  monitor count : 1 (persistent)"
Write-Host "  resolutions   : $($final -join ', ')"
Write-Host "  backup        : $SettingsPath.qdisplay-backup"

# Ask the running driver to reload settings. The pipe command rewrites the
# monitor count itself and restarts the adapter; if this fails, a reboot or
# toggling the adapter in Device Manager applies the XML.
if (Send-VddCommand "SETDISPLAYCOUNT 1") {
    Write-Host "Asked the driver to reload its configuration." -ForegroundColor Green
    Start-Sleep -Seconds 4
} else {
    Write-Host "Driver pipe is not answering yet. Reboot Windows (or disable and re-enable" -ForegroundColor Yellow
    Write-Host "'Virtual Display Driver' in Device Manager) to apply the settings." -ForegroundColor Yellow
}

Write-Host ""
Write-Host "Verify with:" -ForegroundColor Cyan
Write-Host "  PC\qdisplay-host.exe --vdd-info"
Write-Host "Then start QDisplay with --virtual (the tray app does this automatically)."
Pause-IfRequested
