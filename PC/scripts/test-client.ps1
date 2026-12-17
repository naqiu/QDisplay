param(
    [string]$TargetHost = "127.0.0.1",
    [int]$Port = 52380,
    [int]$Seconds = 8,
    [string]$Out = "$env:TEMP\qdisplay-test.h264"
)

$ErrorActionPreference = "Stop"
$client = New-Object System.Net.Sockets.TcpClient
$client.Connect($TargetHost, $Port)
$client.NoDelay = $true
$stream = $client.GetStream()
$stream.ReadTimeout = 10000

function Write-Packet([int]$type, [byte[]]$payload) {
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

function Read-Exact([int]$n) {
    $buf = New-Object byte[] $n
    $off = 0
    while ($off -lt $n) {
        $r = $stream.Read($buf, $off, $n - $off)
        if ($r -le 0) { throw "socket closed" }
        $off += $r
    }
    return $buf
}

$hello = @{ type = "hello"; proto = 1; name = "PowerShell test client"; pin = "" } | ConvertTo-Json -Compress
Write-Packet 1 ([Text.Encoding]::UTF8.GetBytes($hello))

$ms = New-Object System.IO.MemoryStream
$frames = 0
$keyframes = 0
$configs = 0
$welcome = $null
$sentMouse = $false
$sw = [Diagnostics.Stopwatch]::StartNew()

while ($sw.Elapsed.TotalSeconds -lt $Seconds) {
    try {
        $lenBytes = Read-Exact 4
    } catch {
        break
    }
    [Array]::Reverse($lenBytes)
    $len = [BitConverter]::ToInt32($lenBytes, 0)
    $type = (Read-Exact 1)[0]
    $payload = Read-Exact ($len - 1)

    if ($type -eq 1) {
        $json = [Text.Encoding]::UTF8.GetString($payload)
        if (-not $welcome) {
            $welcome = $json
            Write-Output "WELCOME $json"
            if (-not $sentMouse) {
                $mouse = @{ type = "mouse"; action = "move"; x = 0.5; y = 0.5 } | ConvertTo-Json -Compress
                Write-Packet 1 ([Text.Encoding]::UTF8.GetBytes($mouse))
                $sentMouse = $true
            }
        }
    } elseif ($type -eq 2) {
        $configs++
        $ms.Write($payload, 0, $payload.Length)
    } elseif ($type -eq 3 -or $type -eq 4) {
        if ($payload.Length -gt 9) {
            if ($type -eq 3) { $keyframes++ }
            $frames++
            $ms.Write($payload, 9, $payload.Length - 9)
        }
    }
    if ($frames -ge 120) { break }
}

$client.Close()
[IO.File]::WriteAllBytes($Out, $ms.ToArray())
Write-Output "frames=$frames keyframes=$keyframes configs=$configs output=$Out bytes=$($ms.Length)"
