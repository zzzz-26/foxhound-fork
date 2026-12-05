param(
    [switch]$CpuOnly,
    [switch]$IncludeGpuHash,
    [switch]$IncludeExistingPool
)
$ErrorActionPreference = 'Stop'
Set-Location 'D:\Games\foxhound-fork'
$Output = Join-Path "$env:USERPROFILE\Downloads" "foxhound-offline-stage42-$(Get-Date -Format yyyyMMdd-HHmmss)"
New-Item -ItemType Directory -Path $Output -Force | Out-Null
Get-ChildItem Env:VICTORY_* | ForEach-Object { Remove-Item "Env:$($_.Name)" }
& git rev-parse HEAD | Out-File "$Output\system.txt"
& git status --short | Out-File "$Output\system.txt" -Append
& git diff --stat HEAD | Out-File "$Output\system.txt" -Append
& rustc -Vv | Out-File "$Output\system.txt" -Append
& cargo -V | Out-File "$Output\system.txt" -Append
$env:VICTORY_ADAPTER = 'RTX 4070'
$env:VICTORY_D3D12_WARP = '0'
$env:VICTORY_STAGE42_UPLOAD_BLOCKS = '0'
$env:VICTORY_STAGE42_HASH_GROUP_INDEX = '1'
$env:VICTORY_STAGE42_HASH_THREADS = '0'
$env:VICTORY_BUFFER_POOL = '0'
$env:VICTORY_STAGE42_BENCH_LISTS = '32'
$env:VICTORY_STAGE39_STALL_LOG = '1'
function Run-Test {
    param([string]$Filter,[string]$Label,[switch]$Ignored)
    Write-Host "`n=== $Label ===" -ForegroundColor Cyan
    Get-ChildItem Env:VICTORY_* | Sort-Object Name | Out-File "$Output\$Label-env.txt"
    if (Get-Command nvidia-smi -ErrorAction SilentlyContinue) {
        & nvidia-smi | Out-File "$Output\$Label-gpu.txt"
    }
    $TestArgs = @('test','--release','--locked','-p','victory-gpu','--features','diagnostics','--lib',$Filter,'--','--nocapture','--test-threads=1')
    if ($Ignored) { $TestArgs += '--ignored' }
    # Native cargo stderr includes normal progress, not just errors.
    $OldPreference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & cargo @TestArgs 2>&1 | Tee-Object -FilePath "$Output\$Label.log" | Out-Host
        $Code = $LASTEXITCODE
    } finally { $ErrorActionPreference = $OldPreference }
    $Summary = Select-String -Path "$Output\$Label.log" -Pattern 'test result:' | Select-Object -Last 1
    "$Label exit=$Code $($Summary.Line)" | Out-File "$Output\results.txt" -Append
    if ($Code -ne 0 -or -not $Summary -or $Summary.Line -match 'ok\. 0 passed') {
        Write-Warning "$Label failed or ran no tests. See its log."
        return $false
    }
    return $true
}
try {
    # Regular Stage 42 unit tests; hash correctness runs using CPU WARP.
    $Correct = Run-Test stage42_ stage42-regressions
    if (-not $Correct) { throw 'Stage 42 regression suite failed or ran no tests. Hardware benchmarks skipped.' }
    $null = Run-Test stage42_compare_group_costs cpu-compare-grouping -Ignored
    if (-not $CpuOnly) {
        $env:VICTORY_STAGE42_UPLOAD_BLOCKS = '1'
        $Copy = Run-Test stage42_upload_blocks_gpu_copy placed-upload-copy -Ignored
        if (-not $Copy) { throw 'Hardware copy test failed. Further hardware benchmarks skipped.' }
        $Trial = 0
        foreach ($Mode in @('0','1','1','0')) {
            $Trial++
            $env:VICTORY_STAGE42_UPLOAD_BLOCKS = $Mode
            $null = Run-Test stage42_upload_allocation_costs "alloc-$Trial-mode-$Mode" -Ignored
        }
        $env:VICTORY_STAGE42_UPLOAD_BLOCKS = '0'
        $null = Run-Test stage42_command_allocator_memory command-allocator-memory -Ignored
        if ($IncludeExistingPool) {
            $env:VICTORY_BUFFER_POOL = '1'
            $null = Run-Test stage42_upload_allocation_costs existing-buffer-pool -Ignored
            $env:VICTORY_BUFFER_POOL = '0'
        }
        if ($IncludeGpuHash) {
            $null = Run-Test stage42_same_digest_hash_costs gpu-same-digest-hash -Ignored
        }
    }
} catch {
    Write-Warning $_
    "STOPPED: $_" | Out-File "$Output\results.txt" -Append
} finally {
    $Zip = "$Output.zip"
    Compress-Archive -Path "$Output\*" -DestinationPath $Zip -Force
    Write-Host "`nResults saved to: $Zip" -ForegroundColor Green
}
