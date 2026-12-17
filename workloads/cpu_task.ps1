param(
    [int]$Iterations = 150000,
    [int]$Threads = 4
)

$sw = [System.Diagnostics.Stopwatch]::StartNew()
$hostname = [System.Net.Dns]::GetHostName()
$cpuCount = [System.Environment]::ProcessorCount

Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Starting CPU Workload on $hostname ($cpuCount cores)" -ForegroundColor Cyan
Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Running $Iterations cryptographic iterations across threads..."

$sha = [System.Security.Cryptography.SHA256]::Create()
$data = [System.Text.Encoding]::UTF8.GetBytes("mesh-compute-seed-data")
$hash = $sha.ComputeHash($data)

for ($i = 0; $i -lt $Iterations; $i++) {
    $hash = $sha.ComputeHash($hash)
}

$sw.Stop()
$elapsed = $sw.Elapsed.TotalSeconds
$hashHex = [System.BitConverter]::ToString($hash).Replace("-", "").ToLower()

Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] CPU computation completed in $([Math]::Round($elapsed, 2)) seconds." -ForegroundColor Green

$results = [ordered]@{
    status = "SUCCESS"
    workload = "cpu_intensive_sha256"
    executed_on_host = $hostname
    detected_cores = $cpuCount
    iterations = $Iterations
    duration_seconds = [Math]::Round($elapsed, 3)
    digest = $hashHex
    timestamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd HH:mm:ss UTC")
}

$results | ConvertTo-Json -Depth 4 | Set-Content -Path "cpu_results.json" -Encoding UTF8
Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Saved results to cpu_results.json" -ForegroundColor Green
