# One-shot verification: tests, release build, wasm build, end-to-end roundtrips,
# offline audio decode, browser sender bindings, and the Pages bundle.
#
# Usage:  powershell -NoProfile -ExecutionPolicy Bypass -File scripts\verify.ps1
#
# NOTE: ASCII only on purpose. Windows PowerShell 5.1 reads BOM-less scripts in the
# legacy ANSI code page, so non-ASCII text would be mangled. (Chinese content lives in
# the web pages and the Rust tests, not here.)
$ErrorActionPreference = 'Continue'
Set-Location (Join-Path $PSScriptRoot '..')

function Write-Step($text) { Write-Host "`n=== $text ===" -ForegroundColor Cyan }
$failures = @()

function Run-Checked([string]$label, [scriptblock]$block) {
    & $block 2>&1 | Out-Null
    if ($LASTEXITCODE -ne 0) { $failures += "$label (exit $LASTEXITCODE)"; Write-Host "    [fail] $label" -ForegroundColor Red }
    else { Write-Host "    [ok] $label" -ForegroundColor Green }
}

Write-Step '1/7 cargo test --workspace'
$testLog = cargo test --workspace 2>&1 | Out-String
$testLog.Split("`n") | Where-Object { $_ -match 'test result:' } | ForEach-Object { Write-Host ('    ' + $_.Trim()) }
# Case sensitive on purpose: "-match" is case insensitive and would match "0 failed".
if ($testLog -cmatch 'FAILED|error\[') { $failures += 'cargo test'; Write-Host '    [fail] cargo test' -ForegroundColor Red }
else { Write-Host '    [ok] cargo test --workspace' -ForegroundColor Green }

Write-Step '2/7 release build'
Run-Checked 'cargo build --release -p ct-cli' { cargo build --release -p ct-cli }
if (-not (Test-Path 'target\release\ct.exe')) { $failures += 'release binary missing' }

Write-Step '3/7 wasm build'
# Run in a child PowerShell: build-wasm.ps1 ends with `exit`.
$buildLog = powershell -NoProfile -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'build-wasm.ps1') 2>&1 | Out-String
if ($buildLog -match 'WASM\s+:' ) { Write-Host '    [ok] wasm-bindgen output generated' -ForegroundColor Green }
if (-not (Test-Path 'web\pkg\ct_wasm_bg.wasm')) { $failures += 'wasm output missing'; Write-Host '    [fail] wasm output missing' -ForegroundColor Red }

Write-Step '4/7 bulk roundtrip (PNG + PDF)'
$tmp = Join-Path (Get-Location) 'target\verify'
Remove-Item -Recurse -Force $tmp -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force -Path $tmp | Out-Null
$bytes = New-Object byte[] 6000
(New-Object System.Random 7).NextBytes($bytes)
[System.IO.File]::WriteAllBytes((Join-Path $tmp 'in.bin'), $bytes)

Run-Checked 'ct send --png' { & target\release\ct.exe send (Join-Path $tmp 'in.bin') --png (Join-Path $tmp 'frames') --profile screen }
Run-Checked 'ct recv (png)' { & target\release\ct.exe recv (Join-Path $tmp 'frames') -o (Join-Path $tmp 'out-png.bin') --force }
Run-Checked 'ct send --pdf' { & target\release\ct.exe send (Join-Path $tmp 'in.bin') --pdf (Join-Path $tmp 'sheet.pdf') }
Run-Checked 'ct recv (pdf)' { & target\release\ct.exe recv (Join-Path $tmp 'sheet.pdf') -o (Join-Path $tmp 'out-pdf.bin') --force }

$inHash = (Get-FileHash (Join-Path $tmp 'in.bin') -Algorithm SHA256).Hash
foreach ($name in 'out-png.bin', 'out-pdf.bin') {
    $path = Join-Path $tmp $name
    if (-not (Test-Path $path)) { $failures += "missing $name"; continue }
    $hash = (Get-FileHash $path -Algorithm SHA256).Hash
    if ($hash -ne $inHash) { $failures += "$name mismatch"; Write-Host "    [fail] $name mismatch" -ForegroundColor Red }
    else { Write-Host "    [ok] $name byte identical" -ForegroundColor Green }
}

Write-Step '5/7 audio stream dump + offline decode'
$rate = 8000
$count = $rate * 2
$ms = New-Object System.IO.MemoryStream
$bw = New-Object System.IO.BinaryWriter($ms)
$bw.Write([Text.Encoding]::ASCII.GetBytes('RIFF')); $bw.Write([int32](36 + $count * 2)); $bw.Write([Text.Encoding]::ASCII.GetBytes('WAVE'))
$bw.Write([Text.Encoding]::ASCII.GetBytes('fmt ')); $bw.Write([int32]16); $bw.Write([int16]1); $bw.Write([int16]1)
$bw.Write([int32]$rate); $bw.Write([int32]($rate * 2)); $bw.Write([int16]2); $bw.Write([int16]16)
$bw.Write([Text.Encoding]::ASCII.GetBytes('data')); $bw.Write([int32]($count * 2))
for ($i = 0; $i -lt $count; $i++) { $bw.Write([int16](9000 * [Math]::Sin(2 * [Math]::PI * 440 * $i / $rate))) }
$bw.Flush(); [System.IO.File]::WriteAllBytes((Join-Path $tmp 'tone.wav'), $ms.ToArray()); $bw.Dispose(); $ms.Dispose()

Run-Checked 'ct stream --dump' { & target\release\ct.exe stream (Join-Path $tmp 'tone.wav') --dump (Join-Path $tmp 'audioframes') }
Run-Checked 'ct recv --audio' { & target\release\ct.exe recv --audio (Join-Path $tmp 'audioframes') -o (Join-Path $tmp 'tone-dec.wav') --force }
if (-not (Test-Path (Join-Path $tmp 'tone-dec.wav'))) { $failures += 'audio wav missing' }
else { Write-Host ('    [ok] decoded audio ' + (Get-Item (Join-Path $tmp 'tone-dec.wav')).Length + ' bytes') -ForegroundColor Green }

Write-Step '6/7 browser sender bindings + ZXing fallback (node)'
$senderLog = node scripts\smoke-sender.mjs 2>&1 | Out-String
$senderLog.Split("`n") | Where-Object { $_ -match 'render:|SENDER SMOKE|\[fail\]' } | ForEach-Object { Write-Host ('    ' + $_.Trim()) }
if ($senderLog -notmatch 'SENDER SMOKE: PASSED') { $failures += 'sender smoke'; Write-Host '    [fail] sender smoke' -ForegroundColor Red }
else { Write-Host '    [ok] sender smoke (file + audio roundtrip)' -ForegroundColor Green }

$zxingLog = node scripts\smoke-zxing.mjs 2>&1 | Out-String
$zxingLog.Split("`n") | Where-Object { $_ -match 'version=|decoded_frames|ZXING SMOKE|\[fail\]' } | ForEach-Object { Write-Host ('    ' + $_.Trim()) }
if ($zxingLog -notmatch 'ZXING SMOKE: PASSED') { $failures += 'zxing smoke'; Write-Host '    [fail] zxing smoke' -ForegroundColor Red }
else { Write-Host '    [ok] zxing fallback (pixels -> bytes -> protocol)' -ForegroundColor Green }

Write-Step '7/7 GitHub Pages bundle reachable'
$proc = Start-Process -FilePath 'target\release\ct.exe' -ArgumentList 'serve-recv', '--port', '8797' -PassThru -RedirectStandardOutput (Join-Path $tmp 'serve.log')
Start-Sleep -Seconds 2
try {
    $landing = Invoke-WebRequest -Uri 'http://127.0.0.1:8797/' -UseBasicParsing -TimeoutSec 5
    $sender = Invoke-WebRequest -Uri 'http://127.0.0.1:8797/send.html' -UseBasicParsing -TimeoutSec 5
    $senderJs = Invoke-WebRequest -Uri 'http://127.0.0.1:8797/send.js' -UseBasicParsing -TimeoutSec 5
    $receiver = Invoke-WebRequest -Uri 'http://127.0.0.1:8797/receiver.html' -UseBasicParsing -TimeoutSec 5
    $wasm = Invoke-WebRequest -Uri 'http://127.0.0.1:8797/pkg/ct_wasm_bg.wasm' -UseBasicParsing -TimeoutSec 5
    # The landing page must be index.html (it links to both entry points).
    $isLanding = $landing.Content -match 'send\.html' -and $landing.Content -match 'receiver\.html'
    Write-Host ("    [ok] / $($landing.StatusCode) $($landing.RawContentLength) B; send.html $($sender.StatusCode); send.js $($senderJs.RawContentLength) B; receiver.html $($receiver.StatusCode); wasm $($wasm.RawContentLength) B") -ForegroundColor Green
    if (-not $isLanding) { $failures += 'landing page'; Write-Host '    [fail] landing page is not index.html' -ForegroundColor Red }
} catch {
    $failures += "pages bundle: $($_.Exception.Message)"
    Write-Host "    [fail] pages bundle: $($_.Exception.Message)" -ForegroundColor Red
} finally {
    Stop-Process -Id $proc.Id -Force -ErrorAction SilentlyContinue
}

Write-Host ''
if ($failures.Count -eq 0) {
    Write-Host 'VERIFY: ALL CHECKS PASSED' -ForegroundColor Green
} else {
    Write-Host ('VERIFY: FAILURES -> ' + ($failures -join '; ')) -ForegroundColor Red
    exit 1
}
