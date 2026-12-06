# smoke-wasm.ps1
#
# Headless end-to-end smoke test for the optical transfer receiver:
#   1. generate a deterministic input file
#   2. `ct send <input> --png <frames>` (bulk fountain profile, screen QR)
#   3. node scripts/smoke-wasm.mjs feeds every PNG as RGBA into the real
#      web/pkg/ct_wasm.js WasmReceiver and compares the decoded bytes
#   3b. one audio stream pass is rendered and decoded through WasmAudioReceiver
#      (descriptor + PCM chunk metadata check)
#   3c. `ct stream --dump` frames are fed 100 times through feed_rgba to measure the
#      wasm decode rate (fps), PCM sample count and decoded duration
#   4. `ct recv <frames>` decodes the same PNGs with the native CLI as a cross check
#
# Requires node on PATH. Run from anywhere:
#   pwsh -File scripts/smoke-wasm.ps1
#
# NOTE: ASCII only on purpose, Windows PowerShell 5.1 reads BOM-less files in the
# legacy ANSI code page.

[CmdletBinding()]
param(
    [string]$PkgDir = 'web/pkg',
    [string]$OutDir = 'out/smoke',
    [int]$Bytes = 8192
)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Root = Split-Path -Parent $PSScriptRoot
$PkgAbs = Join-Path $Root $PkgDir
$OutAbs = Join-Path $Root $OutDir
$FramesAbs = Join-Path $OutAbs 'frames'
$InputAbs = Join-Path $OutAbs 'input.txt'
$DecodedAbs = Join-Path $OutAbs 'decoded.txt'
$CliDecodedAbs = Join-Path $OutAbs 'decoded-cli.txt'
$AudioFramesAbs = Join-Path $OutAbs 'audio-frames'
$AudioManifestAbs = Join-Path $AudioFramesAbs 'audio-expect.json'
$ToneWavAbs = Join-Path $OutAbs 'tone.wav'
$BenchFramesAbs = Join-Path $OutAbs 'audio-bench'

function Write-Step([string]$Message) {
    Write-Host ""
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Write-Ok([string]$Message) {
    Write-Host "    [ok] $Message" -ForegroundColor Green
}

function Write-Warn([string]$Message) {
    Write-Host "    [warn] $Message" -ForegroundColor Yellow
}

function Get-Sha256([string]$Path) {
    return (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash
}

# 3.2 s of 330 Hz at 8 kHz mono 16 bit, used as `ct stream` input for the benchmark.
function New-ToneWav([string]$Path, [int]$Rate, [double]$Seconds, [double]$Frequency) {
    $count = [int]($Rate * $Seconds)
    $dataSize = $count * 2
    $stream = New-Object System.IO.MemoryStream
    $writer = New-Object System.IO.BinaryWriter($stream)
    try {
        $ascii = [System.Text.Encoding]::ASCII
        $writer.Write($ascii.GetBytes('RIFF'))
        $writer.Write([int](36 + $dataSize))
        $writer.Write($ascii.GetBytes('WAVEfmt '))
        $writer.Write([int]16)
        $writer.Write([int16]1)
        $writer.Write([int16]1)
        $writer.Write([int]$Rate)
        $writer.Write([int]($Rate * 2))
        $writer.Write([int16]2)
        $writer.Write([int16]16)
        $writer.Write($ascii.GetBytes('data'))
        $writer.Write([int]$dataSize)
        for ($i = 0; $i -lt $count; $i++) {
            $value = [int16](12000 * [Math]::Sin(2 * [Math]::PI * $Frequency * $i / $Rate))
            $writer.Write($value)
        }
        $writer.Flush()
        [System.IO.File]::WriteAllBytes($Path, $stream.ToArray())
    } finally {
        $writer.Dispose()
        $stream.Dispose()
    }
}

# ---------------------------------------------------------------------------
# 0. prerequisites
# ---------------------------------------------------------------------------
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'cargo is not on PATH'
}
$node = Get-Command node -ErrorAction SilentlyContinue
if ($null -eq $node) {
    throw 'node is not on PATH; install Node.js to run the wasm smoke test'
}

New-Item -ItemType Directory -Force -Path $OutAbs | Out-Null

$pkgJs = Join-Path $PkgAbs 'ct_wasm.js'
$pkgWasm = Join-Path $PkgAbs 'ct_wasm_bg.wasm'
if (-not (Test-Path -LiteralPath $pkgJs) -or -not (Test-Path -LiteralPath $pkgWasm)) {
    Write-Step 'web/pkg is missing, running scripts/build-wasm.ps1 first'
    & (Join-Path $PSScriptRoot 'build-wasm.ps1')
    if ($LASTEXITCODE -ne 0) { throw "build-wasm.ps1 failed (exit $LASTEXITCODE)" }
}

# ---------------------------------------------------------------------------
# 1. deterministic input file (pseudo random printable ASCII: gzip cannot cheat)
# ---------------------------------------------------------------------------
Write-Step "Creating $Bytes bytes of deterministic test data"
$builder = New-Object System.Text.StringBuilder
$state = 20261206
for ($i = 0; $i -lt $Bytes; $i++) {
    $state = (($state * 1103515245) + 12345) -band 0x7FFFFFFF
    [void]$builder.Append([char](32 + ($state % 95)))
}
$utf8 = New-Object System.Text.UTF8Encoding($false)
[System.IO.File]::WriteAllText($InputAbs, $builder.ToString(), $utf8)
$inputSize = (Get-Item -LiteralPath $InputAbs).Length
Write-Ok ("{0} ({1:N0} bytes)" -f $InputAbs, $inputSize)

if (Test-Path -LiteralPath $FramesAbs) {
    Remove-Item -LiteralPath $FramesAbs -Recurse -Force
}

# ---------------------------------------------------------------------------
# 2. encode with the real CLI
# ---------------------------------------------------------------------------
Write-Step 'Encoding PNG frames with cargo run -p ct-cli -- send --png'
Push-Location $Root
try {
    cargo run -p ct-cli --quiet -- send $InputAbs --png $FramesAbs --profile screen
    if ($LASTEXITCODE -ne 0) { throw "ct send failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}
$frameCount = @(Get-ChildItem -LiteralPath $FramesAbs -Filter '*.png' -File).Count
if ($frameCount -eq 0) { throw 'ct send produced no PNG frames' }
Write-Ok "$frameCount PNG frames in $FramesAbs"

# ---------------------------------------------------------------------------
# 3. decode those exact PNGs through the wasm module (node)
# ---------------------------------------------------------------------------
Write-Step 'Feeding PNGs through web/pkg/ct_wasm.js (node smoke test)'
& $node.Source (Join-Path $Root 'scripts\smoke-wasm.mjs') `
    --pkg $PkgAbs --frames $FramesAbs --expect $InputAbs --out $DecodedAbs
if ($LASTEXITCODE -ne 0) { throw "wasm smoke test failed (exit $LASTEXITCODE)" }

$inputHash = Get-Sha256 $InputAbs
$decodedHash = Get-Sha256 $DecodedAbs
if ($inputHash -ne $decodedHash) {
    throw "wasm decode mismatch: $decodedHash != $inputHash"
}
Write-Ok "wasm decoded file matches the original (sha256 $($inputHash.Substring(0, 16))...)"

# ---------------------------------------------------------------------------
# 3b. audio profile through the same wasm bundle
# ---------------------------------------------------------------------------
Write-Step 'Rendering one pass of audio stream frames and decoding them through wasm'
if (Test-Path -LiteralPath $AudioFramesAbs) {
    Remove-Item -LiteralPath $AudioFramesAbs -Recurse -Force
}
Push-Location $Root
try {
    cargo run -q -p ct-wasm --example make_audio_frames -- $AudioFramesAbs
    if ($LASTEXITCODE -ne 0) { throw "make_audio_frames failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}
& $node.Source (Join-Path $Root 'scripts\smoke-audio-wasm.mjs') `
    --pkg $PkgAbs --frames $AudioFramesAbs --manifest $AudioManifestAbs
if ($LASTEXITCODE -ne 0) { throw "audio wasm smoke test failed (exit $LASTEXITCODE)" }
Write-Ok 'audio descriptor, chunk metadata and PCM passthrough verified in wasm'

# ---------------------------------------------------------------------------
# 3c. wasm audio decode rate benchmark
# ---------------------------------------------------------------------------
Write-Step 'Measuring wasm audio decode rate with `ct stream --dump` frames'
New-ToneWav $ToneWavAbs 8000 3.2 330.0
if (Test-Path -LiteralPath $BenchFramesAbs) {
    Remove-Item -LiteralPath $BenchFramesAbs -Recurse -Force
}
Push-Location $Root
try {
    cargo run -q -p ct-cli -- stream $ToneWavAbs --dump $BenchFramesAbs --seconds 3
    if ($LASTEXITCODE -ne 0) { throw "ct stream --dump failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}
$benchFrameCount = @(Get-ChildItem -LiteralPath $BenchFramesAbs -Filter '*.png' -File).Count
if ($benchFrameCount -eq 0) { throw 'ct stream --dump produced no frames' }
$benchOutput = & $node.Source (Join-Path $Root 'scripts\bench-decode-wasm.mjs') `
    --pkg $PkgAbs --frames $BenchFramesAbs --iterations 100 --wav $ToneWavAbs
$benchExit = $LASTEXITCODE
$benchOutput | ForEach-Object { Write-Host $_ }
if ($benchExit -ne 0) { throw "decode benchmark failed (exit $benchExit)" }
$benchText = $benchOutput -join "`n"
$benchFps = $null
$benchPcm = $null
$benchMean = $null
$benchDataFrameFps = $null
if ($benchText -match '"fps"\s*:\s*([0-9.]+)') { $benchFps = [double]$Matches[1] }
if ($benchText -match '"pcmSamples"\s*:\s*([0-9]+)') { $benchPcm = [long]$Matches[1] }
if ($benchText -match '"meanMs"\s*:\s*([0-9.]+)') { $benchMean = [double]$Matches[1] }
if ($benchText -match '"size"\s*:\s*"1160x1160"[^}]*?"frameFps"\s*:\s*([0-9.]+)') {
    $benchDataFrameFps = [double]$Matches[1]
}
if ($null -eq $benchFps) { throw 'could not parse the benchmark output' }
if ($benchFps -lt 8) {
    Write-Warn ("wasm audio decode {0} fps ({1} ms/frame) is BELOW the 8 fps target" -f $benchFps, $benchMean)
} else {
    $detail = ''
    if ($null -ne $benchDataFrameFps) { $detail = ", 1160x1160 data frames at $benchDataFrameFps fps" }
    Write-Ok ("wasm audio decode {0} fps ({1} ms/frame{2}), {3} PCM samples from {4} frames" -f $benchFps, $benchMean, $detail, $benchPcm, $benchFrameCount)
}

# ---------------------------------------------------------------------------
# 4. cross check with the native CLI decoder
# ---------------------------------------------------------------------------
Write-Step 'Cross checking the same frames with cargo run -p ct-cli -- recv'
Push-Location $Root
try {
    cargo run -p ct-cli --quiet -- recv $FramesAbs --out $CliDecodedAbs --force
    if ($LASTEXITCODE -ne 0) { throw "ct recv failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}
$cliHash = Get-Sha256 $CliDecodedAbs
if ($cliHash -ne $inputHash) {
    throw "native CLI decode mismatch: $cliHash != $inputHash"
}
Write-Ok 'native CLI decoder produced the same bytes'

$wasmSize = (Get-Item -LiteralPath $pkgWasm).Length
Write-Host ""
Write-Host "SMOKE TEST PASSED" -ForegroundColor Green
Write-Host ("  input      : {0} bytes" -f $inputSize)
Write-Host ("  frames     : {0} PNG ({1})" -f $frameCount, $FramesAbs)
Write-Host ("  wasm       : {0} bytes" -f $wasmSize)
Write-Host ("  sha256     : {0}" -f $inputHash)
Write-Host ("  decoded    : {0}" -f $DecodedAbs)
Write-Host ("  cli decoded: {0}" -f $CliDecodedAbs)
Write-Host ("  wasm decode: {0} fps ({1} ms/frame), {2} PCM samples ({3} stream frames)" -f $benchFps, $benchMean, $benchPcm, $benchFrameCount)
if ($null -ne $benchDataFrameFps) {
    Write-Host ("  data frames: 1160x1160 at {0} fps" -f $benchDataFrameFps)
}
