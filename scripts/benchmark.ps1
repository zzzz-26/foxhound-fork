param([switch]$CpuOnly, [switch]$IncludeSparseWindows, [switch]$IncludeListStress)
$ErrorActionPreference = 'Stop'
Set-Location 'D:\Games\foxhound-fork'
$Output = Join-Path "$env:USERPROFILE\Downloads" "foxhound-offline-stage44-$(Get-Date -Format yyyyMMdd-HHmmss)"
New-Item -ItemType Directory -Path $Output -Force | Out-Null
Get-ChildItem Env:VICTORY_* | ForEach-Object { Remove-Item "Env:$($_.Name)" }
& git rev-parse HEAD | Out-File "$Output\system.txt"
& git status --short | Out-File "$Output\system.txt" -Append
& git diff --stat HEAD | Out-File "$Output\system.txt" -Append
& rustc -Vv | Out-File "$Output\system.txt" -Append
& cargo -V | Out-File "$Output\system.txt" -Append
$env:VICTORY_ADAPTER = 'RTX 4070'
$env:VICTORY_D3D12_WARP = '0'
$env:VICTORY_STAGE42_UPLOAD_BLOCKS = '1'
$env:VICTORY_STAGE42_HASH_GROUP_INDEX = '1'
$env:VICTORY_STAGE42_HASH_THREADS = '0'
$env:VICTORY_STAGE43_UPLOAD_PREWARM = '0'
$env:VICTORY_STAGE43_BOUNDED_POOL = '0'
$env:VICTORY_STAGE43_ADAPTIVE_GROUPS = '1'
$env:VICTORY_STAGE43_HASH_AUTO = '0'
$env:VICTORY_BUFFER_POOL = '0'
$env:VICTORY_GROWTH_PHYSICAL = '1'
$env:VICTORY_PRESSURE_RELATIVE = '1'
$env:VICTORY_STAGE39_STALL_LOG = '1'
$env:VICTORY_CARD_HASH_LANES = '256'
$env:VICTORY_STAGE44_LAZY_BACK = '1'
$env:VICTORY_STAGE44_POOL_RECLAIM = '1'
$env:VICTORY_STAGE44_LARGE_CARD = '0'
$env:VICTORY_STAGE44_UPLOAD_HASH_ONLY = '1'
$env:VICTORY_FRESH_OPEN = '1'
$env:VICTORY_STAGE25_FRESH_RESET = '1'
$env:VICTORY_LIST_POOL = '1'
function Run-Test {
    param([string]$Filter,[string]$Label,[switch]$Ignored)
    Write-Host "`n=== $Label ===" -ForegroundColor Cyan
    Get-ChildItem Env:VICTORY_* | Sort-Object Name | Out-File "$Output\$Label-env.txt"
    if (Get-Command nvidia-smi -ErrorAction SilentlyContinue) {
        & nvidia-smi | Out-File "$Output\$Label-gpu.txt"
    }
    $TestArgs = @('test','--release','--locked','-p','victory-gpu','--features','diagnostics','--lib',$Filter,'--','--nocapture','--test-threads=1')
    if ($Ignored) { $TestArgs += '--ignored' }
    $OldPreference = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        & cargo @TestArgs 2>&1 | Tee-Object -FilePath "$Output\$Label.log" | Out-Host
        $Code = $LASTEXITCODE
    } finally { $ErrorActionPreference = $OldPreference }
    $Summary = Select-String -Path "$Output\$Label.log" -Pattern 'test result:' | Select-Object -Last 1
    $Inconclusive = Select-String -Path "$Output\$Label.log" -Pattern 'STAGE44_INCONCLUSIVE|STAGE43_INCONCLUSIVE|STAGE42_INCONCLUSIVE|STAGE42_INCOMPLETE' | Select-Object -First 1
    "$Label exit=$Code $($Summary.Line) $($Inconclusive.Line)" | Out-File "$Output\results.txt" -Append
    if ($Code -ne 0 -or -not $Summary -or $Summary.Line -match 'ok\. 0 passed' -or $Inconclusive) {
        Write-Warning "$Label failed, ran no tests, or was inconclusive. See its log."
        return $false
    }
    return $true
}
try {
    if (-not (Run-Test stage44_ stage44-regressions)) { throw 'Stage 44 regression suite failed; other tests skipped.' }
    if (-not (Run-Test stage43_ stage43-regressions)) { throw 'Stage 43 regression suite failed; other tests skipped.' }
    if (-not $CpuOnly) {
        $Copy = Run-Test stage44_private_recorders_gpu_copy recorder-copy -Ignored
        if ($Copy) {
            $ListCounts = @(128)
            if ($IncludeListStress) { $ListCounts += 256 }
            foreach ($N in $ListCounts) {
                $env:VICTORY_STAGE44_BENCH_SHELLS = "$N"
                $Trial = 0
                foreach ($Mode in @('0','1','1','0')) {
                    $Trial++
                    $env:VICTORY_STAGE44_LAZY_BACK = $Mode
                    $null = Run-Test stage44_recorder_population "recorder-$N-$Trial-mode-$Mode" -Ignored
                }
            }
        } else { Write-Warning 'Recorder correctness failed; comparison skipped.' }
        $env:VICTORY_STAGE44_LAZY_BACK = '1'
        $env:VICTORY_BUFFER_POOL = '1'
        $env:VICTORY_STAGE43_BOUNDED_POOL = '1'
        $env:VICTORY_STAGE44_POOL_RECLAIM = '1'
        $env:VICTORY_STAGE44_LARGE_CARD = '1'
        $Copy = Run-Test stage44_large_card_gpu_copy large-card-copy -Ignored
        if ($Copy) {
            $Trial = 0
            foreach ($Mode in @('0','1','1','0')) {
                $Trial++
                $env:VICTORY_STAGE44_LARGE_CARD = $Mode
                $null = Run-Test stage42_upload_allocation_costs "large-card-$Trial-mode-$Mode" -Ignored
            }
        } else { Write-Warning 'Large-card copy unavailable or failed; allocation comparison skipped.' }
        if ($IncludeSparseWindows) {
            # Existing experimental reserved-resource route: never launches the game.
            $env:VICTORY_TILE_HEAP_MB = '16'
            $null = Run-Test stage44_sparse_window_residency sparse-windows -Ignored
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
