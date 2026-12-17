param(
    [string]$TargetHost = "127.0.0.1",
    [int]$Port = 52380,
    [int]$Seconds = 4,
    [switch]$NoControl
)

$ErrorActionPreference = "Stop"

function Write-PacketTo($stream, [int]$type, [byte[]]$payload) {
    $len = $payload.Length + 1
    $buf = New-Object byte[] ($len + 4)
    $buf[0] = [byte](($len -shr 24) -band 0xff)
    $buf[1] = [byte](($len -shr 16) -band 0xff)
    $buf[2] = [byte](($len -shr 8) -band 0xff)
    $buf[3] = [byte]($len -band 0xff)
    $buf[4] = [byte]$type
    [Array]::Copy($payload, 0, $buf, 5, $payload.Length)
    $stream.Write($buf, 0, $buf.Length)
    $stream.Flush()
}

function Read-ExactFrom($stream, [int]$n) {
    $buf = New-Object byte[] $n
    $off = 0
    while ($off -lt $n) {
        $r = $stream.Read($buf, $off, $n - $off)
        if ($r -le 0) { throw "socket closed" }
        $off += $r
    }
    return $buf
}

$video = New-Object System.Net.Sockets.TcpClient
$video.Connect($TargetHost, $Port)
$video.NoDelay = $true
$videoStream = $video.GetStream()
$videoStream.ReadTimeout = 15000

$hello = @{ type = "hello"; proto = 1; name = "control test"; pin = "";
    screenWidth = 1920; screenHeight = 1200; orientation = "landscape" } |
    ConvertTo-Json -Compress
Write-PacketTo $videoStream 1 ([Text.Encoding]::UTF8.GetBytes($hello))

$lenBytes = Read-ExactFrom $videoStream 4
[Array]::Reverse($lenBytes)
$len = [BitConverter]::ToInt32($lenBytes, 0)
$type = (Read-ExactFrom $videoStream 1)[0]
$payload = Read-ExactFrom $videoStream ($len - 1)
$welcome = [Text.Encoding]::UTF8.GetString($payload)
Write-Output "WELCOME $welcome"
$json = $welcome | ConvertFrom-Json
$controlPort = [int]$json.controlPort
Write-Output "controlPort=$controlPort"

if (-not $NoControl) {
    $control = New-Object System.Net.Sockets.TcpClient
    $control.Connect($TargetHost, $controlPort)
    $control.NoDelay = $true
    $controlStream = $control.GetStream()
    Write-Output "control connected"

    $touch = @{ type = "mouse"; action = "move"; x = 0.5; y = 0.5 } | ConvertTo-Json -Compress
    Write-PacketTo $controlStream 1 ([Text.Encoding]::UTF8.GetBytes($touch))
    Write-Output "sent control mouse"
}

$sw = [Diagnostics.Stopwatch]::StartNew()
$frames = 0
while ($sw.Elapsed.TotalSeconds -lt $Seconds) {
    try {
        $lenBytes = Read-ExactFrom $videoStream 4
    } catch { break }
    [Array]::Reverse($lenBytes)
    $len = [BitConverter]::ToInt32($lenBytes, 0)
    $type = (Read-ExactFrom $videoStream 1)[0]
    $null = Read-ExactFrom $videoStream ($len - 1)
    if ($type -eq 3 -or $type -eq 4) { $frames++ }
}

if ($control) { $control.Close() }
$video.Close()
Write-Output "frames=$frames"
