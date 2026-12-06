# build-wasm.ps1
#
# Builds the WebAssembly receiver used by web/receiver.html:
#   1. ensure the wasm32-unknown-unknown target is installed
#   2. cargo build -p ct-wasm --release --target wasm32-unknown-unknown
#   3. locate wasm-bindgen 0.2.130 (download the official Windows binary into
#      .tools/ once, fall back to `cargo install wasm-bindgen-cli` if that fails)
#   4. wasm-bindgen --target web --out-dir web/pkg
#
# The script is idempotent: running it again after editing Rust code rebuilds
# everything and reuses the cached wasm-bindgen executable.
#
# NOTE: this file is intentionally ASCII only. Windows PowerShell 5.1 reads
# BOM-less files in the legacy ANSI code page, so non-ASCII text would break the
# parser on some systems.

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$WasmBindgenVersion = '0.2.130'
$Root = Split-Path -Parent $PSScriptRoot
$ToolsDir = Join-Path $Root '.tools'
$PkgDir = Join-Path $Root 'web\pkg'
$WasmCrateDir = Join-Path $Root 'crates\ct-wasm'
$WasmArtifact = Join-Path $Root 'target\wasm32-unknown-unknown\release\ct_wasm.wasm'
$ReleaseArchive = "wasm-bindgen-$WasmBindgenVersion-x86_64-pc-windows-msvc.tar.gz"
$ReleaseUrl = "https://github.com/wasm-bindgen/wasm-bindgen/releases/download/$WasmBindgenVersion/$ReleaseArchive"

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

function Get-ToolsWasmBindgen {
    if (-not (Test-Path -LiteralPath $ToolsDir)) { return $null }
    $hit = Get-ChildItem -LiteralPath $ToolsDir -Recurse -File -Filter 'wasm-bindgen.exe' -ErrorAction SilentlyContinue |
        Sort-Object FullName |
        Select-Object -First 1
    if ($null -eq $hit) { return $null }
    return $hit.FullName
}

function Get-WasmBindgenVersionOf([string]$Exe) {
    if (-not $Exe) { return $null }
    if (-not (Test-Path -LiteralPath $Exe)) { return $null }
    try {
        $output = & $Exe --version 2>$null | Out-String
    } catch {
        return $null
    }
    if ($output -match 'wasm-bindgen\s+([0-9]+\.[0-9]+\.[0-9]+)') {
        return $Matches[1]
    }
    return $null
}

function Clear-ToolsWasmBindgen {
    if (-not (Test-Path -LiteralPath $ToolsDir)) { return }
    Get-ChildItem -LiteralPath $ToolsDir -Directory -Filter 'wasm-bindgen*' -ErrorAction SilentlyContinue |
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue
    Get-Item -LiteralPath (Join-Path $ToolsDir 'wasm-bindgen.exe') -ErrorAction SilentlyContinue |
        Remove-Item -Force -ErrorAction SilentlyContinue
}

function Save-File([string]$Uri, [string]$Destination) {
    $curl = Get-Command curl.exe -ErrorAction SilentlyContinue
    for ($attempt = 1; $attempt -le 4; $attempt++) {
        try {
            if ($null -ne $curl) {
                & $curl.Source -L --fail --retry 2 --connect-timeout 20 --max-time 300 -o $Destination $Uri
                if ($LASTEXITCODE -eq 0 -and (Test-Path -LiteralPath $Destination) -and
                    (Get-Item -LiteralPath $Destination).Length -gt 1MB) {
                    return
                }
            } else {
                Invoke-WebRequest -Uri $Uri -OutFile $Destination -UseBasicParsing -TimeoutSec 300
                if ((Test-Path -LiteralPath $Destination) -and
                    (Get-Item -LiteralPath $Destination).Length -gt 1MB) {
                    return
                }
            }
            Write-Warn "incomplete download (attempt $attempt)"
        } catch {
            Write-Warn "download failed (attempt $attempt): $($_.Exception.Message)"
        }
        Start-Sleep -Seconds (2 * $attempt)
    }
    throw "cannot download $Uri"
}

function Expand-Tarball([string]$Archive, [string]$Destination) {
    $tar = Get-Command tar.exe -ErrorAction SilentlyContinue
    if ($null -eq $tar) {
        throw 'tar.exe is not available (Windows 10 1803+ ships one)'
    }
    & $tar.Source -xzf $Archive -C $Destination
    if ($LASTEXITCODE -ne 0) {
        throw "tar extraction failed (exit $LASTEXITCODE)"
    }
}

# ---------------------------------------------------------------------------
# 0. sanity checks
# ---------------------------------------------------------------------------
if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
    throw 'cargo is not on PATH; install the Rust toolchain first'
}
if (-not (Get-Command rustup -ErrorAction SilentlyContinue)) {
    throw 'rustup is not on PATH; install the Rust toolchain first'
}

$pinnedToml = Get-Content -LiteralPath (Join-Path $WasmCrateDir 'Cargo.toml') -Raw
if ($pinnedToml -notmatch [regex]::Escape($WasmBindgenVersion)) {
    throw "crates/ct-wasm/Cargo.toml does not pin wasm-bindgen $WasmBindgenVersion; update this script to match"
}

$repoRoot = (Resolve-Path -LiteralPath $Root).Path
Write-Host "Optical Transfer - wasm build" -ForegroundColor White
Write-Host "  workspace : $repoRoot"
Write-Host "  output    : web/pkg (wasm-bindgen --target web)"
Write-Host "  crate     : crates/ct-wasm (release, wasm32-unknown-unknown)"
Write-Host "  runtime   : $(if ($PSVersionTable.PSVersion.Major -ge 6) { 'PowerShell ' } else { 'Windows PowerShell ' })$($PSVersionTable.PSVersion)"

# ---------------------------------------------------------------------------
# 1. wasm target
# ---------------------------------------------------------------------------
Write-Step 'Installing the wasm32-unknown-unknown target (no-op if present)'
Push-Location $repoRoot
try {
    rustup target add wasm32-unknown-unknown
    if ($LASTEXITCODE -ne 0) { throw "rustup target add failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}
Write-Ok 'wasm32-unknown-unknown is available'

# ---------------------------------------------------------------------------
# 2. build the crate
# ---------------------------------------------------------------------------
Write-Step 'Building ct-wasm (release, wasm32-unknown-unknown)'
Push-Location $repoRoot
try {
    cargo build -p ct-wasm --release --target wasm32-unknown-unknown
    if ($LASTEXITCODE -ne 0) { throw "cargo build failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}
if (-not (Test-Path -LiteralPath $WasmArtifact)) {
    throw "wasm artifact missing: $WasmArtifact"
}
$artifactSize = (Get-Item -LiteralPath $WasmArtifact).Length
Write-Ok ("{0} ({1:N0} bytes)" -f $WasmArtifact, $artifactSize)

# ---------------------------------------------------------------------------
# 3. wasm-bindgen executable
# ---------------------------------------------------------------------------
Write-Step "Preparing wasm-bindgen $WasmBindgenVersion"

$wasmBindgen = $null
$currentVersion = $null

$cached = Get-ToolsWasmBindgen
if ($cached) {
    $cachedVersion = Get-WasmBindgenVersionOf $cached
    if ($cachedVersion -eq $WasmBindgenVersion) {
        $wasmBindgen = $cached
        $currentVersion = $cachedVersion
        Write-Ok "reusing .tools wasm-bindgen $currentVersion"
        Write-Host "        $wasmBindgen"
    } else {
        Write-Warn "cached wasm-bindgen version '$cachedVersion' does not match, removing it"
        Clear-ToolsWasmBindgen
    }
}

if (-not $wasmBindgen) {
    $inPath = Get-Command wasm-bindgen -ErrorAction SilentlyContinue
    if ($null -ne $inPath) {
        $pathVersion = Get-WasmBindgenVersionOf $inPath.Source
        if ($pathVersion -eq $WasmBindgenVersion) {
            $wasmBindgen = $inPath.Source
            $currentVersion = $pathVersion
            Write-Ok "reusing wasm-bindgen from PATH: $currentVersion"
            Write-Host "        $wasmBindgen"
        }
    }
}

if (-not $wasmBindgen) {
    New-Item -ItemType Directory -Force -Path $ToolsDir | Out-Null
    $archive = Join-Path $ToolsDir $ReleaseArchive
    try {
        Write-Host "    downloading $ReleaseUrl"
        Save-File $ReleaseUrl $archive
        Write-Host "    extracting into .tools/"
        Expand-Tarball $archive $ToolsDir
        Remove-Item -LiteralPath $archive -Force -ErrorAction SilentlyContinue
        $wasmBindgen = Get-ToolsWasmBindgen
        $currentVersion = Get-WasmBindgenVersionOf $wasmBindgen
        if ($wasmBindgen -and $currentVersion -eq $WasmBindgenVersion) {
            Write-Ok "prebuilt wasm-bindgen $currentVersion is ready"
            Write-Host "        $wasmBindgen"
        } else {
            Write-Warn "prebuilt archive unusable (version '$currentVersion'), falling back"
            $wasmBindgen = $null
        }
    } catch {
        Write-Warn "prebuilt archive unavailable: $($_.Exception.Message)"
        $wasmBindgen = $null
    }
}

if (-not $wasmBindgen) {
    Write-Step "Fallback: cargo install wasm-bindgen-cli --version $WasmBindgenVersion --locked"
    Push-Location $repoRoot
    try {
        cargo install wasm-bindgen-cli --version $WasmBindgenVersion --locked
        if ($LASTEXITCODE -ne 0) { throw "cargo install failed (exit $LASTEXITCODE)" }
    } finally {
        Pop-Location
    }
    $candidate = Join-Path $env:USERPROFILE '.cargo\bin\wasm-bindgen.exe'
    if (-not (Test-Path -LiteralPath $candidate)) {
        $inPath = Get-Command wasm-bindgen -ErrorAction SilentlyContinue
        if ($null -ne $inPath) { $candidate = $inPath.Source }
    }
    if (-not (Test-Path -LiteralPath $candidate)) {
        throw 'cargo install finished but wasm-bindgen was not found'
    }
    $wasmBindgen = $candidate
    $currentVersion = Get-WasmBindgenVersionOf $wasmBindgen
    if ($currentVersion -ne $WasmBindgenVersion) {
        throw "wasm-bindgen version mismatch: $currentVersion != $WasmBindgenVersion"
    }
    Write-Ok "cargo-installed wasm-bindgen $currentVersion"
    Write-Host "        $wasmBindgen"
}

# ---------------------------------------------------------------------------
# 4. generate web/pkg
# ---------------------------------------------------------------------------
Write-Step 'Generating web/pkg (wasm-bindgen --target web)'
New-Item -ItemType Directory -Force -Path $PkgDir | Out-Null
Push-Location $repoRoot
try {
    & $wasmBindgen --target web --out-dir $PkgDir $WasmArtifact
    if ($LASTEXITCODE -ne 0) { throw "wasm-bindgen failed (exit $LASTEXITCODE)" }
} finally {
    Pop-Location
}

$jsFile = Join-Path $PkgDir 'ct_wasm.js'
$wasmFile = Join-Path $PkgDir 'ct_wasm_bg.wasm'
foreach ($file in @($jsFile, $wasmFile)) {
    if (-not (Test-Path -LiteralPath $file)) {
        throw "missing build output: $file"
    }
}
$wasmSize = (Get-Item -LiteralPath $wasmFile).Length

Write-Host ""
Write-Host "Build finished:" -ForegroundColor Green
Write-Host ("  JS        : {0}" -f $jsFile)
Write-Host ("  WASM      : {0} ({1:N0} bytes / {2:N1} KiB)" -f $wasmFile, $wasmSize, ($wasmSize / 1KB))
Write-Host ""
Write-Host "Run the receiver page:" -ForegroundColor White
Write-Host "  cargo run -p ct-cli -- serve-recv --port 8080"
Write-Host "  http://127.0.0.1:8080/"
