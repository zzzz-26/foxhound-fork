# Launch the separate replacement engine, with isolated caches and data.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$GameExe,
    [string]$Repo = 'D:\Games\foxhound-larp-engine',
    [string]$DlssDir = 'D:\Games\streamline-sdk-v2.14.16\bin\x64',
    [string]$AgilityDir = 'D:\Games\foxhound-fork\target\foxhound-windows-x64\D3D12',
    [string]$StateDir = "$env:LOCALAPPDATA\foxhound-stage69",
    [ValidateSet('performance','audit')][string]$Mode = 'performance',
    [switch]$Build,
    [switch]$OfflineBuild,
    [switch]$Release,
    [ValidateSet('series-x','series-s')][string]$Console = 'series-x',
    [ValidateRange(0,65536)][int]$StreamBudget = 0,
    [ValidateRange(0,65536)][int]$CardBudget = 0
)
$ErrorActionPreference = 'Stop'
$Repo = (Resolve-Path -LiteralPath $Repo).Path
$GameExe = (Resolve-Path -LiteralPath $GameExe).Path
$DlssDir = (Resolve-Path -LiteralPath $DlssDir).Path
$AgilityDir = (Resolve-Path -LiteralPath $AgilityDir).Path
$StateDir = [IO.Path]::GetFullPath($StateDir)
if ($StateDir -eq $Repo -or $StateDir.StartsWith($Repo.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)) { throw 'State directory must be outside the source tree.' }
if (-not (Test-Path -LiteralPath (Join-Path $Repo 'crates/larp-gpu/src/bufobj.rs'))) { throw 'This is not the migrated engine source.' }
if ($Release -and $Mode -eq 'audit') { throw 'Audit requires a diagnostics build.' }
if (-not (Test-Path -LiteralPath (Join-Path $DlssDir 'nvngx_dlss.dll'))) { throw 'DLSS model missing. Pass -DlssDir pointing to an existing folder with nvngx_dlss.dll.' }
if (-not (Test-Path -LiteralPath (Join-Path $AgilityDir 'D3D12Core.dll'))) { throw 'Agility SDK runtime missing. Pass -AgilityDir pointing to your existing D3D12 folder.' }
$Profile = if ($Release) { 'release' } else { 'diag' }
$Config = Join-Path $PSScriptRoot "foxhound-stage69-$Mode.ini"
$Settings = [ordered]@{}
foreach ($line in Get-Content -LiteralPath $Config) {
    if ($line -match '^\s*(#|$)') { continue }
    if ($line -notmatch '^(LARP_[A-Z0-9_]+)=(.*)$') { throw "Malformed setting: $line" }
    if ($Settings.Contains($Matches[1])) { throw "Duplicate setting: $($Matches[1])" }
    $Settings[$Matches[1]] = $Matches[2]
}
# Clean inherited flags so old experiments and previous Larp launches cannot contaminate the comparison.
$Saved = @{}
$Prefixes = '^(LARP_|VICTORY_)'
Get-ChildItem Env: | Where-Object { $_.Name -match $Prefixes -or $_.Name -eq 'RUST_LOG' -or $_.Name -eq 'CARGO_TARGET_DIR' } | ForEach-Object { $Saved[$_.Name] = $_.Value; Remove-Item -LiteralPath ('Env:' + $_.Name) }
Push-Location $Repo
try {
    if ($Build) {
        $BuildArgs = @('build','--locked','--profile',$Profile,'-p','larp')
        if (-not $Release) { $BuildArgs += @('--features','diagnostics') }
        if ($OfflineBuild) { $BuildArgs += '--offline' }
        & cargo @BuildArgs
        if ($LASTEXITCODE -ne 0) { throw "Build failed: $LASTEXITCODE" }
    }
    # Build.rs writes replacement shaders into target/shader-replace, not target/diag.
    $Exe = Join-Path $Repo "target/$Profile/larp.exe"
    $Shaders = Join-Path $Repo 'target/shader-replace'
    if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { throw 'Executable missing; rerun with -Build.' }
    if (-not (Get-ChildItem -LiteralPath $Shaders -Filter '*.dxil' -File -ErrorAction SilentlyContinue)) { throw 'Replacement shaders missing; build with Windows SDK DXC available.' }
    $Runtime = Join-Path (Split-Path $Exe -Parent) 'D3D12'
    New-Item -ItemType Directory -Path $Runtime -Force | Out-Null
    foreach ($dll in @('D3D12Core.dll','d3d12SDKLayers.dll')) {
        $src = Join-Path $AgilityDir $dll
        if (Test-Path -LiteralPath $src -PathType Leaf) { Copy-Item -LiteralPath $src -Destination (Join-Path $Runtime $dll) -Force }
    }
    $Settings['LARP_GAME_DIR'] = Split-Path $GameExe -Parent
    $Settings['LARP_CACHE_DIR'] = Join-Path $StateDir 'cache'
    $Settings['LARP_DATA_DIR'] = Join-Path $StateDir 'data'
    $Settings['LARP_SHADER_REPLACE'] = $Shaders
    $Settings['LARP_DLSS_PATH'] = $DlssDir
    $Settings['LARP_STREAMLINE_DIR'] = $DlssDir
    if ($Release) { $Settings['LARP_LOG'] = 'info' }
    foreach ($key in $Settings.Keys) { Set-Item -LiteralPath ('Env:' + $key) -Value $Settings[$key] }
    $Logs = Join-Path $StateDir 'logs'
    New-Item -ItemType Directory -Path $Logs -Force | Out-Null
    $Stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
    $Log = Join-Path $Logs "stage69-$Mode-$Profile-$Stamp.log"
    $RunArgs = @('run',$GameExe,'--execute','--console',$Console)
    if ($StreamBudget -gt 0) { $RunArgs += @('--stream-budget',"$StreamBudget") }
    if ($CardBudget -gt 0) { $RunArgs += @('--card-budget',"$CardBudget") }
    $Writer = [System.IO.StreamWriter]::new($Log, $false, [System.Text.UTF8Encoding]::new($false))
    $Writer.AutoFlush = $true
    $oldEap = $ErrorActionPreference
    try {
        $Writer.WriteLine("# stage69 profile=$Profile mode=$Mode console=$Console stream_budget=$StreamBudget card_budget=$CardBudget")
        $Writer.WriteLine("# exe_sha256=$((Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash.ToLowerInvariant())")
        $Writer.WriteLine("# source_commit=$(& git -C $Repo rev-parse HEAD)")
        foreach ($key in $Settings.Keys) { $Writer.WriteLine("# $key=$($Settings[$key])") }
        Write-Host "Log: $Log"
        # Windows PowerShell 5.1 represents stderr as ErrorRecords. Continue so normal tracing is captured.
        $ErrorActionPreference = 'Continue'
        & $Exe @RunArgs 2>&1 | ForEach-Object { $text = $_.ToString(); $Writer.WriteLine($text); Write-Host $text }
        $Exit = $LASTEXITCODE
        $Writer.WriteLine("# exit_code=$Exit")
    } finally { $ErrorActionPreference = $oldEap; $Writer.Dispose() }
    Write-Host "Exit $Exit. Log: $Log"
    if ($Exit -ne 0) { throw "Engine exited with code $Exit" }
} finally {
    Pop-Location
    Get-ChildItem Env: | Where-Object { $_.Name -match $Prefixes -or $_.Name -eq 'RUST_LOG' -or $_.Name -eq 'CARGO_TARGET_DIR' } | ForEach-Object { Remove-Item -LiteralPath ('Env:' + $_.Name) }
    foreach ($key in $Saved.Keys) { Set-Item -LiteralPath ('Env:' + $key) -Value $Saved[$key] }
}
