cd D:\Games\foxhound-fork

$Output = "$env:USERPROFILE\Downloads\foxhound-offline-stage41-$(Get-Date -Format yyyyMMdd-HHmmss)"
New-Item -ItemType Directory -Path $Output -Force | Out-Null

# Clear inherited Foxhound switches in this shell only.
Get-ChildItem Env:VICTORY_* | ForEach-Object {
    Remove-Item "Env:$($_.Name)"
}

# Record the test environment.
git rev-parse HEAD | Out-File "$Output\system.txt"
git status --short | Out-File "$Output\system.txt" -Append
git diff --stat HEAD | Out-File "$Output\system.txt" -Append
rustc -Vv | Out-File "$Output\system.txt" -Append
cargo -V | Out-File "$Output\system.txt" -Append
nvidia-smi | Out-File "$Output\system.txt" -Append

# Common memory configuration.
$env:VICTORY_ADAPTER = "RTX 4070"
$env:VICTORY_D3D12_WARP = "0"
$env:VICTORY_REFRESH_EPOCH = "1"
$env:VICTORY_REFRESH_VERSIONS = "1"
$env:VICTORY_REFRESH_RECENT = "1"
$env:VICTORY_WATCH_TRACKED_DENSE = "1"
$env:VICTORY_LIGHT_REFRESH = "1"
$env:VICTORY_GUARD_HOT = "50"
$env:VICTORY_SOFT_VIEWS = "1"
$env:VICTORY_STAGE31_FAIR_MAPPING = "1"
$env:VICTORY_STAGE38_FULL_OVERWRITE = "1"
$env:VICTORY_STAGE38_LINEAR_PUBLISH = "1"
$env:VICTORY_STAGE39_READBACK_PAGES = "1"
$env:VICTORY_STAGE39_READBACK_WARM = "1"
$env:VICTORY_STAGE40_TICKET_INDEX = "1"
$env:VICTORY_STAGE40_HOT_RANGE = "1"
$env:VICTORY_STAGE40_SPLIT_PROOF = "1"
$env:VICTORY_STAGE41_SPARSE_REFRESH = "1"
$env:VICTORY_STAGE41_BULK_RETIRE = "1"
$env:VICTORY_STAGE41_STEP_MASK = "1"
$env:VICTORY_STAGE41_DENSE_DIAG = "1"

function Run-Test {
    param(
        [string]$Package,
        [string]$Filter,
        [string]$Label,
        [string]$Features = "diagnostics",
        [switch]$Ignored
    )

    Write-Host "`n=== $Label ===" -ForegroundColor Cyan

    $TestArgs = @(
        "test", "--release", "--locked",
        "-p", $Package,
        "--features", $Features,
        "--lib", $Filter,
        "--", "--nocapture", "--test-threads=1"
    )

    if ($Ignored) {
        $TestArgs += "--ignored"
    }

    Get-ChildItem Env:VICTORY_* |
        Sort-Object Name |
        Out-File "$Output\$Label-env.txt"

    & cargo @TestArgs 2>&1 |
        Tee-Object -FilePath "$Output\$Label.log"

    $ExitCode = $LASTEXITCODE

    "$Label exit=$ExitCode" |
        Out-File "$Output\results.txt" -Append

    if ($ExitCode -ne 0) {
        Write-Warning "$Label failed. Check its log."
    }
}

# PHASE 1: Correctness checks.

Run-Test victory-gpu stage41_ stage41-regressions
Run-Test victory-gpu stage40_ stage40-gpu-regressions
Run-Test victory-hle stage40_ stage40-hle-regressions
Run-Test victory-gpu stage39_ stage39-regressions

Run-Test victory-gpu refreshed_ranges_hold_title_memory refresh-correctness

# PHASE 2: Stage 41 sparse refresh A/B comparison.
# ABBA order reduces warmup and thermal bias.

$Trial = 0
foreach ($Mode in @("0", "1", "1", "0")) {
    $Trial++
    $env:VICTORY_STAGE41_SPARSE_REFRESH = $Mode

    Run-Test victory-gpu frame_of_refreshes "refresh-$Trial-mode-$Mode" -Ignored

    Run-Test victory-gpu bytes_under_overlapping_ranges "overlap-$Trial-mode-$Mode" -Ignored
}

$env:VICTORY_STAGE41_SPARSE_REFRESH = "1"

# PHASE 3: Memory mapping A/B comparison.

foreach ($Mode in @("0", "1", "1", "0")) {
    $Trial++

    $env:VICTORY_STAGE40_TICKET_INDEX = $Mode
    $env:VICTORY_STAGE40_HOT_RANGE = $Mode
    $env:VICTORY_STAGE40_SPLIT_PROOF = $Mode

    Run-Test victory-hle map_bench "mapping-$Trial-mode-$Mode" -Ignored
}

$env:VICTORY_STAGE40_TICKET_INDEX = "1"
$env:VICTORY_STAGE40_HOT_RANGE = "1"
$env:VICTORY_STAGE40_SPLIT_PROOF = "1"

# PHASE 4: Hardware GPU measurements.

Run-Test victory-gpu stage15_card_hash_costs gpu-hash-lanes -Ignored
Run-Test victory-gpu card_compare_stage4_costs gpu-hash-variants -Ignored
Run-Test victory-gpu small_buffers_cost gpu-allocations -Ignored

# PHASE 5: GPU memory coherence checks.

$env:VICTORY_RELAY = "2"
$env:VICTORY_RELAY_COPY = "1"
$env:VICTORY_CARD_STEPS = "2"
$env:VICTORY_STAGE37_DEMAND_CONSTANTS = "1"

Run-Test victory-gpu stage37_relay_publishes_gpu_rows_before_a_consumer_reads_them gpu-readback-coherence -Ignored

Run-Test victory-gpu stage37_private_constants_only_materialize_the_selected_representation gpu-constant-coherence -Ignored

# PHASE 6: Shader correctness.

$env:VICTORY_SHADER_OPT = "1023"
$env:VICTORY_STAGE35_LDS_READ_COALESCE = "1"
$env:VICTORY_STAGE36_EXCHANGE_BATCH = "1"

Run-Test victory-shader wave64_tests shader-wave64 -Features host

# Package all results.

$Zip = "$Output.zip"

Compress-Archive -Path "$Output\*" -DestinationPath $Zip -Force

Write-Host "`nResults saved to: $Zip" -ForegroundColor Green
