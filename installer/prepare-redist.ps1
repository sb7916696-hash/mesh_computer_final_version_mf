# Stages the third-party packages that mesh-setup.iss bundles into the Windows
# installer. Everything lands in installer\redist, which is not tracked by git.
#
#   redist\sunshine\    Sunshine portable stream host (official x64 lite zip)
#   redist\llama.cpp\   llama.cpp runtime copied from this device's WinGet package
#   redist\windows\     Moonlight player installer for Windows (WiX Burn bundle)
#   redist\android\     APKs for phones/tablets: Mesh-Compute + Moonlight
#
# Run once before compiling installer\mesh-setup.iss on a clean checkout. Safe
# to re-run: files already present with the right checksum are kept.
$ErrorActionPreference = 'Stop'

$redist = Join-Path $PSScriptRoot 'redist'
$cache = Join-Path $env:TEMP 'mesh-installer-cache'
New-Item -ItemType Directory -Path $redist, $cache -Force | Out-Null

function Get-Checked([string]$Url, [string]$Dest, [string]$Sha256) {
    $ok = (Test-Path -LiteralPath $Dest) -and
        ((Get-FileHash -LiteralPath $Dest -Algorithm SHA256).Hash -eq $Sha256)
    if (-not $ok) {
        Write-Host "Downloading $(Split-Path -Leaf $Dest)..."
        & curl.exe -fsSL --retry 3 -o $Dest $Url
        if ($LASTEXITCODE -ne 0) { throw "Download failed: $Url" }
    }
    $actual = (Get-FileHash -LiteralPath $Dest -Algorithm SHA256).Hash
    if ($actual -ne $Sha256) { throw "Checksum mismatch for $Dest`n  got      $actual`n  expected $Sha256" }
}

# --- Sunshine (stream host) -------------------------------------------------
$sunshineZip = Join-Path $cache 'Sunshine-Windows-AMD64-lite.zip'
Get-Checked 'https://github.com/LizardByte/Sunshine/releases/download/v2026.914.233613/Sunshine-Windows-AMD64-lite.zip' `
    $sunshineZip '233008E46F4C0E501A586CBFD6C4FD4A4C0D414A0B5FC7F13C070EB92EC3824B'
$sunshineDest = Join-Path $redist 'sunshine'
if (-not (Test-Path -LiteralPath (Join-Path $sunshineDest 'sunshine.exe'))) {
    $tmp = Join-Path $cache 'sunshine-extract'
    Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
    Expand-Archive -LiteralPath $sunshineZip -DestinationPath $tmp -Force
    Remove-Item -LiteralPath $sunshineDest -Recurse -Force -ErrorAction SilentlyContinue
    Move-Item -LiteralPath (Join-Path $tmp 'Sunshine') -Destination $sunshineDest
}

# --- Moonlight for Windows (player on desktops) -----------------------------
$winDir = Join-Path $redist 'windows'
New-Item -ItemType Directory -Path $winDir -Force | Out-Null
Get-Checked 'https://github.com/moonlight-stream/moonlight-qt/releases/download/v6.2.0/MoonlightSetup-6.2.0.exe' `
    (Join-Path $winDir 'MoonlightSetup-6.2.0.exe') 'EE2A1B56EC83010F4F8A275BB71892A7DC7A3BC874DFAEBE706B74D5D10831BD'

# --- Players for phones and tablets -----------------------------------------
$apkDir = Join-Path $redist 'android'
New-Item -ItemType Directory -Path $apkDir -Force | Out-Null
Get-Checked 'https://github.com/moonlight-stream/moonlight-android/releases/download/v12.2/app-nonRoot-release.apk' `
    (Join-Path $apkDir 'Moonlight-Android-v12.2.apk') 'A871F6190365386EF3AC5722A016D4DA015EE1555631EC257F6E5DC3F4A45FE0'
$meshApk = Join-Path (Split-Path -Parent $PSScriptRoot) 'installer\dist\MeshCompute-v1.0.0.apk'
if (Test-Path -LiteralPath $meshApk) {
    Copy-Item -LiteralPath $meshApk -Destination (Join-Path $apkDir 'MeshCompute-v1.0.0.apk') -Force
} else {
    Write-Warning "MeshCompute APK not found at $meshApk - build it with apps\android-build\build-apk.ps1 first."
}

# --- llama.cpp runtime (copied from the copy installed on this device) ------
# Uses the existing WinGet package rather than re-downloading anything. The
# daemon searches `{app}\llama.cpp` beside itself (llm.rs, rpc_device.rs).
$llamaDest = Join-Path $redist 'llama.cpp'
if (-not (Test-Path -LiteralPath (Join-Path $llamaDest 'llama-server.exe'))) {
    $pkg = Get-ChildItem -Path (Join-Path $env:LOCALAPPDATA 'Microsoft\WinGet\Packages') `
        -Directory -Filter 'ggml.llamacpp*' -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($pkg -and (Test-Path -LiteralPath (Join-Path $pkg.FullName 'llama-server.exe'))) {
        New-Item -ItemType Directory -Path $llamaDest -Force | Out-Null
        Copy-Item -Path (Join-Path $pkg.FullName '*') -Destination $llamaDest -Recurse -Force
    } else {
        Write-Warning 'llama.cpp runtime not found in WinGet packages; the installer compile will fail until redist\llama.cpp is supplied.'
    }
}

Write-Host ''
Write-Host 'Staged packages in installer\redist:' -ForegroundColor Cyan
Get-ChildItem -LiteralPath $redist -Recurse -File |
    Where-Object { $_.DirectoryName -eq $redist -or $_.Name -in 'sunshine.exe', 'llama-server.exe', 'ggml-rpc-server.exe', 'MoonlightSetup-6.2.0.exe', 'MeshCompute-v1.0.0.apk', 'Moonlight-Android-v12.2.apk' } |
    Select-Object Name, Length | Format-Table -AutoSize
