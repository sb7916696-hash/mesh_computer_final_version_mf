param(
    [int]$TargetMB = 512
)

$startTime = [System.Diagnostics.Stopwatch]::StartNew()
$hostname = [System.Net.Dns]::GetHostName()
$osDesc = [System.Environment]::OSVersion.VersionString

Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Starting Memory Workload on $hostname ($osDesc)" -ForegroundColor Cyan
Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Target buffer: $TargetMB MiB" -ForegroundColor Yellow

$chunkSize = 50 * 1024 * 1024 # 50 MB
$numChunks = [Math]::Max(1, [int]($TargetMB / 50))
$buffers = New-Object System.Collections.Generic.List[byte[]]

Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Allocating $numChunks x 50 MiB blocks..."
for ($i = 0; $i -lt $numChunks; $i++) {
    $buf = New-Object byte[] $chunkSize
    # Touch pages so OS commits physical RAM
    for ($offset = 0; $offset -lt $chunkSize; $offset += 4096) {
        $buf[$offset] = [byte](($i + $offset) % 256)
    }
    $buffers.Add($buf)
}

$allocatedMB = ($buffers.Count * $chunkSize) / (1024 * 1024)
Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Committed $allocatedMB MiB in memory."

# Compute quick checksum
$checksum = 0
foreach ($b in $buffers) {
    for ($j = 0; $j -lt 10000; $j++) {
        $checksum = ($checksum + $b[$j]) % 1000000007
    }
}

$startTime.Stop()
$elapsed = $startTime.Elapsed.TotalSeconds
Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Memory computation completed in $([Math]::Round($elapsed, 2)) seconds." -ForegroundColor Green

$results = [ordered]@{
    status = "SUCCESS"
    workload = "memory_intensive_allocation"
    executed_on_host = $hostname
    platform = $osDesc
    allocated_mb = $allocatedMB
    duration_seconds = [Math]::Round($elapsed, 3)
    checksum = $checksum
    timestamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd HH:mm:ss UTC")
}

$results | ConvertTo-Json -Depth 4 | Set-Content -Path "memory_results.json" -Encoding UTF8
Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Saved results to memory_results.json" -ForegroundColor Green
