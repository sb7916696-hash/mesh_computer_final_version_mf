param(
    [int]$ChunkId = 1,
    [int]$TotalChunks = 10,
    [int]$ItemsPerChunk = 1000
)

$sw = [System.Diagnostics.Stopwatch]::StartNew()
$hostname = [System.Net.Dns]::GetHostName()

Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Processing Chunk $ChunkId/$TotalChunks on $hostname" -ForegroundColor Cyan
Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Handling $ItemsPerChunk data records..."

$accumulator = 0
$md5 = [System.Security.Cryptography.MD5]::Create()

for ($i = 0; $i -lt $ItemsPerChunk; $i++) {
    $bytes = [System.Text.Encoding]::UTF8.GetBytes("record-$ChunkId-$i")
    $hash = $md5.ComputeHash($bytes)
    $val = [BitConverter]::ToUInt32($hash, 0)
    $accumulator = ($accumulator + $val) % 1000000007
}

$sw.Stop()
$elapsed = $sw.Elapsed.TotalSeconds
$outputFile = "chunk_${ChunkId}_result.json"

$result = [ordered]@{
    status = "SUCCESS"
    chunk_id = $ChunkId
    total_chunks = $TotalChunks
    records_processed = $ItemsPerChunk
    checksum = $accumulator
    executed_on_host = $hostname
    duration_seconds = [Math]::Round($elapsed, 3)
    timestamp = (Get-Date).ToUniversalTime().ToString("yyyy-MM-dd HH:mm:ss UTC")
}

$result | ConvertTo-Json -Depth 4 | Set-Content -Path $outputFile -Encoding UTF8
Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] Chunk $ChunkId complete in $([Math]::Round($elapsed, 3))s -> $outputFile" -ForegroundColor Green
