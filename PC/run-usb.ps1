param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$HostArgs
)

$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$exe = Join-Path $PSScriptRoot "qdisplay-host.exe"
if (-not (Test-Path $exe)) {
    $exe = Join-Path $PSScriptRoot "target\release\qdisplay-host.exe"
}
if (-not (Test-Path $exe)) {
    throw "qdisplay-host.exe was not found. Run .\build.ps1 first."
}

& $exe --usb @HostArgs
