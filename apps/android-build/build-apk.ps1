# PowerShell script to build, package, align and sign MeshCompute.apk
# Uses local Android SDK Build Tools (35.0.0) and Android 36 SDK Platform
# Target: Android 7 (API 24) up to Android 16 (API 36). API 24 keeps 32-bit
# armeabi-v7a phones in range; the app ships no native libraries, so it runs on
# both 32- and 64-bit devices.

$ErrorActionPreference = "Stop"

$SdkRoot = "C:\Users\sb791\AppData\Local\Android\Sdk"
$BuildTools = "$SdkRoot\build-tools\35.0.0"
$AndroidJar = "$SdkRoot\platforms\android-36\android.jar"
$ProjectDir = "C:\meshcomputer(final-version-mf)\apps\android-build"
$DistDir = "C:\meshcomputer(final-version-mf)\installer\dist"

$Aapt2 = "$BuildTools\aapt2.exe"
$D8 = "$BuildTools\d8.bat"
$ZipAlign = "$BuildTools\zipalign.exe"
$ApkSigner = "$BuildTools\apksigner.bat"
$Javac = "C:\Program Files\Eclipse Adoptium\jdk-21.0.12.101-hotspot\bin\javac.exe"
$Keytool = "C:\Program Files\Eclipse Adoptium\jdk-21.0.12.101-hotspot\bin\keytool.exe"
$Jar = "C:\Program Files\Eclipse Adoptium\jdk-21.0.12.101-hotspot\bin\jar.exe"
$env:JAVA_HOME = "C:\Program Files\Eclipse Adoptium\jdk-21.0.12.101-hotspot"
$env:PATH = "$env:JAVA_HOME\bin;$env:PATH"

Set-Location $ProjectDir

Write-Host "=== 1. Cleaning build directories ===" -ForegroundColor Cyan
if (Test-Path "$ProjectDir\build") {
    Remove-Item -Path "$ProjectDir\build" -Recurse -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 150
}
New-Item -ItemType Directory -Path "$ProjectDir\build\compiled_res", "$ProjectDir\build\gen", "$ProjectDir\build\classes", "$ProjectDir\build\dex" -Force | Out-Null
if (-not (Test-Path $DistDir)) {
    New-Item -ItemType Directory -Path $DistDir -Force | Out-Null
}

Write-Host "=== 2. Compiling resources with aapt2 ===" -ForegroundColor Cyan
& $Aapt2 compile --dir "$ProjectDir\res" -o "$ProjectDir\build\compiled_res\resources.zip"
if ($LASTEXITCODE -ne 0) { throw "aapt2 compile failed" }

Write-Host "=== 3. Linking resources with aapt2 ===" -ForegroundColor Cyan
& $Aapt2 link `
    -I $AndroidJar `
    --manifest "$ProjectDir\AndroidManifest.xml" `
    -o "$ProjectDir\build\unaligned.apk" `
    --java "$ProjectDir\build\gen" `
    "$ProjectDir\build\compiled_res\resources.zip" `
    --auto-add-overlay
if ($LASTEXITCODE -ne 0) { throw "aapt2 link failed" }

Write-Host "=== 4. Compiling Java sources with javac ===" -ForegroundColor Cyan
$Sources = Get-ChildItem -Path "$ProjectDir\src", "$ProjectDir\build\gen" -Filter "*.java" -Recurse | ForEach-Object { $_.FullName }
& $Javac -source 17 -target 17 -encoding UTF-8 -cp "$AndroidJar" -d "$ProjectDir\build\classes" $Sources
if ($LASTEXITCODE -ne 0) { throw "javac failed" }

Write-Host "=== 5. Dexing class files with d8 ===" -ForegroundColor Cyan
$Classes = Get-ChildItem -Path "$ProjectDir\build\classes" -Filter "*.class" -Recurse | ForEach-Object { $_.FullName }
& $D8 --min-api 24 --lib $AndroidJar --output "$ProjectDir\build\dex" $Classes
if ($LASTEXITCODE -ne 0) { throw "d8 dex failed" }

Write-Host "=== 6. Adding classes.dex and normalized web assets ===" -ForegroundColor Cyan
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$zip = [System.IO.Compression.ZipFile]::Open("$ProjectDir\build\unaligned.apk", [System.IO.Compression.ZipArchiveMode]::Update)
try {
    $existing = $zip.GetEntry("classes.dex")
    if ($existing) { $existing.Delete() }
    [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, "$ProjectDir\build\dex\classes.dex", "classes.dex", [System.IO.Compression.CompressionLevel]::Optimal) | Out-Null

    $assetsRoot = "$ProjectDir\assets"
    if (Test-Path $assetsRoot) {
        $assetFiles = Get-ChildItem -Path $assetsRoot -Recurse -File
        foreach ($af in $assetFiles) {
            $rel = $af.FullName.Substring($assetsRoot.Length + 1).Replace('\', '/')
            $entryName = "assets/$rel"
            $oldEntry = $zip.GetEntry($entryName)
            if ($oldEntry) { $oldEntry.Delete() }
            [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $af.FullName, $entryName, [System.IO.Compression.CompressionLevel]::Optimal) | Out-Null
        }
    }
} finally {
    $zip.Dispose()
}

Write-Host "=== 7. Aligning APK with zipalign ===" -ForegroundColor Cyan
& $ZipAlign -p -f 4 "$ProjectDir\build\unaligned.apk" "$ProjectDir\build\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "zipalign failed" }

Write-Host "=== 8. Checking / creating signing key ===" -ForegroundColor Cyan
$Keystore = "$ProjectDir\mesh-debug.keystore"
if (-not (Test-Path $Keystore)) {
    & $Keytool -genkeypair -v `
        -keystore $Keystore `
        -storepass android `
        -alias androiddebugkey `
        -keypass android `
        -keyalg RSA `
        -keysize 2048 `
        -validity 10000 `
        -dname "CN=MeshCompute, OU=Mobile, O=MeshCompute, L=SanFrancisco, S=CA, C=US"
}

Write-Host "=== 9. Signing APK with apksigner (v1, v2, v3 schemes) ===" -ForegroundColor Cyan
$FinalApk = "$DistDir\MeshCompute-v1.0.0.apk"
& $ApkSigner sign `
    --ks $Keystore `
    --ks-pass "pass:android" `
    --ks-key-alias "androiddebugkey" `
    --key-pass "pass:android" `
    --v1-signing-enabled true `
    --v2-signing-enabled true `
    --v3-signing-enabled true `
    --out $FinalApk `
    "$ProjectDir\build\aligned.apk"
if ($LASTEXITCODE -ne 0) { throw "apksigner failed" }

Copy-Item -Path $FinalApk -Destination "$ProjectDir\MeshCompute.apk" -Force

Write-Host "`nAndroid APK successfully created and verified!" -ForegroundColor Green
Get-ChildItem -Path $FinalApk | Select-Object Name, Length, LastWriteTime | Format-Table -AutoSize
& $ApkSigner verify --verbose $FinalApk
if ($LASTEXITCODE -ne 0) { throw "apksigner verify failed" }
if (Test-Path "$FinalApk.idsig") { Remove-Item "$FinalApk.idsig" -Force }
