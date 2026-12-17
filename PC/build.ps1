$ErrorActionPreference = "Stop"
Set-Location $PSScriptRoot

$cargo = Join-Path $env:USERPROFILE ".cargo\bin\cargo.exe"
if (-not (Test-Path $cargo)) {
    $cargo = "cargo"
}

# Minimal GNU binutils live in tools\mingw64 (about 16 MB). They are enough to
# build the GNU Rust target: rustc brings its own linker driver and libgcc.
$toolsBin = Join-Path $PSScriptRoot "tools\mingw64\bin"
$toolsLib = Join-Path $PSScriptRoot "tools\mingw64\lib"
$required = @("as.exe", "dlltool.exe", "ar.exe", "windres.exe")
$missing = $required | Where-Object { -not (Test-Path (Join-Path $toolsBin $_)) }
if ($missing -or -not (Test-Path (Join-Path $toolsLib "libgcc_eh.a"))) {
    Write-Host ""
    Write-Host "The PC build needs the small MinGW-w64 binutils in PC\tools\mingw64:" -ForegroundColor Yellow
    Write-Host "  bin\as.exe, dlltool.exe, ar.exe, windres.exe  and  lib\libgcc.a, libgcc_eh.a" -ForegroundColor Yellow
    Write-Host "They are only ~16 MB (taken from a WinLibs package). Restore that folder to build." -ForegroundColor Yellow
    throw "PC\tools\mingw64 is incomplete"
}

$sysroot = (& rustc --print sysroot 2>$null)
if (-not $sysroot) {
    throw "rustc was not found on PATH. Install Rust from https://rustup.rs"
}
$selfContained = Join-Path $sysroot "lib\rustlib\x86_64-pc-windows-gnu\bin\self-contained"

# Rust's bundled dlltool looks for as.exe next to itself; provide it there.
if ((Test-Path $selfContained) -and -not (Test-Path (Join-Path $selfContained "as.exe"))) {
    Copy-Item (Join-Path $toolsBin "as.exe") (Join-Path $selfContained "as.exe") -Force
}

# Rust's bundled linker driver (x86_64-w64-mingw32-gcc) + ld + dlltool, with
# binutils tools next on PATH. Put rustc's runtime libs for libgcc first so
# unwinding symbols resolve.
$env:PATH = "$selfContained;$toolsBin;$(Join-Path $env:USERPROFILE '.cargo\bin');$env:PATH"
$env:RUSTFLAGS = ("-L native=$toolsLib " + $env:RUSTFLAGS).Trim()

& cmd /c "`"$cargo`" build --release 2>&1"
$code = $LASTEXITCODE
if ($code -ne 0) {
    throw "cargo build failed"
}

Copy-Item (Join-Path $PSScriptRoot "target\release\QDisplay.exe") `
    (Join-Path $PSScriptRoot "QDisplay.exe") -Force

Write-Host ""
Write-Host "Built:"
Write-Host "  $(Join-Path $PSScriptRoot 'QDisplay.exe')  (single exe: tray/UI + server)"
Write-Host "Start QDisplay with: .\QDisplay.exe"
