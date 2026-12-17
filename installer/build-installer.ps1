# Builds MeshComputeSetup using Inno Setup Compiler (ISCC.exe)

$ErrorActionPreference = "Stop"

$WorkspaceRoot = "C:\meshcomputer(final-version-mf)"
$IssFile = "$WorkspaceRoot\installer\mesh-setup.iss"
$DistDir = "$WorkspaceRoot\installer\dist"

if (-not (Test-Path $DistDir)) {
    New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
}

$IsccPath = "C:\Users\sb791\AppData\Local\Programs\Inno Setup 6\ISCC.exe"
if (-not (Test-Path $IsccPath)) {
    $found = Get-Command iscc -ErrorAction SilentlyContinue
    if ($found) {
        $IsccPath = $found.Source
    } else {
        throw "Inno Setup Compiler (ISCC.exe) not found at $IsccPath"
    }
}

Write-Host "Compiling Inno Setup Script: $IssFile" -ForegroundColor Cyan
Write-Host "Using ISCC: $IsccPath" -ForegroundColor Gray

& $IsccPath $IssFile

if ($LASTEXITCODE -eq 0) {
    Write-Host "`nInstaller built successfully!" -ForegroundColor Green
    Get-ChildItem -Path $DistDir | Select-Object Name, Length, LastWriteTime | Format-Table -AutoSize
} else {
    Write-Error "ISCC failed with exit code $LASTEXITCODE"
}
