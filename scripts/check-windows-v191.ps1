# Windows x64 preparation for the Swarm 1.9.1 candidate. Run in a separate
# PowerShell process. Uses synthetic fixtures and never launches the provider.
[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)]
    [ValidatePattern('^[0-9a-f]{40}$')]
    [string]$ExpectedCommit
)

$ErrorActionPreference = 'Stop'
$Repo = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path

function Test-SwarmRuntimeFiles {
    param([string]$Folder, [array]$Inventory, [string]$Launcher)
    if (!(Test-Path -LiteralPath $Folder -PathType Container)) { return 'MISSING' }
    $files = @(Get-ChildItem -LiteralPath $Folder -Force)
    if (!$Inventory.Count -or $files.Count -ne $Inventory.Count) {
        return "FILE_COUNT_$($files.Count)_EXPECTED_$($Inventory.Count)"
    }
    foreach ($file in $files) {
        if ($file.PSIsContainer -or $file.Extension -notin @('.exe','.dll') -or
            ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) { return 'UNEXPECTED_ENTRY' }
        $entry = @($Inventory | Where-Object { $_.file -ceq $file.Name })
        if ($entry.Count -ne 1) { return 'UNEXPECTED_FILE' }
        if ($file.Length -ne [long]$entry[0].bytes) { return "SIZE_$($file.Name)" }
        $sha = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash
        if ($sha -ne $entry[0].sha256) { return "HASH_$($file.Name)" }
        if ($file.Name -eq 'llama-server.exe' -and $sha -ne $Launcher) { return 'LAUNCHER_MISMATCH' }
    }
    if ('llama-server.exe' -notin $files.Name) { return 'NO_LAUNCHER' }
    return 'PASS'
}

function Invoke-SwarmStage {
    param([string]$Name, [string]$Program, [string[]]$Arguments, [string[]]$Markers = @())
    $out = Join-Path $Work "$Name.out.log"
    $err = Join-Path $Work "$Name.err.log"
    Write-Host "START=$Name"
    $process = Start-Process -FilePath $Program -ArgumentList $Arguments -WorkingDirectory $Repo -NoNewWindow -PassThru -RedirectStandardOutput $out -RedirectStandardError $err
    # Wait for the stage itself. A lingering descendant must not hold the checker.
    $null = $process.Handle
    while (!$process.WaitForExit(10000)) {
        $last = Get-Item -LiteralPath @($out,$err) -ErrorAction SilentlyContinue |
            Sort-Object LastWriteTimeUtc -Descending | Select-Object -First 1
        Write-Host "STAGE=$Name PID=$($process.Id) LOG=$($last.Name) BYTES=$($last.Length) UPDATED=$($last.LastWriteTime)"
    }
    if ($null -eq $process.ExitCode) { throw "${Name}_EXIT_CODE_UNAVAILABLE" }
    if ($process.ExitCode -ne 0) {
        Write-Host "LOCAL_LOGS=$out $err"
        $lines = Select-String -LiteralPath @($out,$err) -Pattern '^(error(\[E\d+\])?:|test .* FAILED$|test result:|RUNTIME_PROBE=FAIL|npm (ERR!|error) code|.*error TS\d+)' |
            Select-Object -Last 8
        foreach ($line in $lines) {
            $s = $line.Line
            if ($s -notmatch 'https?://|password|token|key=|authorization|secret') {
                Write-Host ($s.Substring(0,[Math]::Min(180,$s.Length)))
            }
        }
        throw "${Name}_EXIT_$($process.ExitCode)"
    }
    foreach ($marker in $Markers) {
        if (!(Select-String -LiteralPath $out -SimpleMatch $marker -Quiet)) { throw "${Name}_CHECK_MISSING_$marker" }
    }
    if ($Name -eq 'RUST') {
        (Select-String -LiteralPath $out -Pattern '^test result:').Line | Write-Host
    }
    Write-Host "$Name=PASS"
}

function Assert-SwarmCandidate {
    $rev = git.exe -C $Repo rev-parse HEAD
    if ($LASTEXITCODE -ne 0 -or $rev -ne $ExpectedCommit) { throw 'SOURCE_COMMIT' }
    $changes = @(git.exe -C $Repo status --porcelain --untracked-files=all)
    if ($LASTEXITCODE -ne 0 -or $changes.Count) { throw 'SOURCE_CHANGED' }
}

try {
    if ($env:OS -ne 'Windows_NT' -or ![Environment]::Is64BitProcess -or $env:PROCESSOR_ARCHITECTURE -ne 'AMD64') {
        throw 'NEED_WINDOWS_X64_POWERSHELL'
    }
    foreach ($var in @('GIT_DIR','GIT_WORK_TREE','GIT_INDEX_FILE','CARGO_BUILD_TARGET','TAURI_SIGNING_PRIVATE_KEY','TAURI_SIGNING_PRIVATE_KEY_PASSWORD','TAURI_SIGNING_PRIVATE_KEY_PATH','EDGESWARM_DEFAULT_SUPABASE_URL','EDGESWARM_DEFAULT_SUPABASE_ANON_KEY','GH_TOKEN','GITHUB_TOKEN')) {
        Remove-Item -LiteralPath "Env:$var" -ErrorAction SilentlyContinue
    }
    Assert-SwarmCandidate
    $version = (Get-Content -Raw -LiteralPath (Join-Path $Repo 'src-tauri\tauri.conf.json') | ConvertFrom-Json).version
    if ($version -ne '1.9.1') { throw 'VERSION' }
    Write-Host "SWARM_WINDOWS_X64=$version SOURCE=$ExpectedCommit"
    Write-Host "CHECKOUT=$Repo"
    $Work = Join-Path (Split-Path $Repo -Parent) 'windows-checks'
    $null = New-Item -Force -ItemType Directory -Path $Work
    Write-Host "WORK=$Work"
    $env:EDGESWARM_DATA_DIR = Join-Path $Work 'fixture'
    $env:CARGO_TARGET_DIR = Join-Path $Work 'target'
    $env:CARGO_PROFILE_TEST_DEBUG = '0'
    $env:CARGO_PROFILE_DEV_DEBUG = '0'
    $env:CARGO_TERM_COLOR = 'never'
    $env:RUST_TEST_THREADS = '1'
    $env:EDGESWARM_MODEL_ROOT = Join-Path $Work 'empty-models'
    $env:GCP_BASE_URL = 'http://127.0.0.1:1'
    $env:CARGO_BUILD_JOBS = '3'
    $env:POWERSHELL_TELEMETRY_OPTOUT = '1'
    $env:TEMP = Join-Path $Work 'tmp'
    $env:TMP = $env:TEMP
    $null = New-Item -Force -ItemType Directory -Path $env:EDGESWARM_DATA_DIR,$env:TEMP

    $manifest = Get-Content -Raw -LiteralPath (Join-Path $Repo 'packaging\runtime\llama-runtime-v1.json') | ConvertFrom-Json
    $win = $manifest.targets.'windows-x64'
    if ($win.runtimeDirectory -ne 'windows-x64-v176') { throw 'RUNTIME_REVISION' }
    $runtime = Join-Path $env:USERPROFILE 'edgeswarm-runtime-build\release\windows-x64-v176'
    $folders = [ordered]@{cpu='current';vulkan='vulkan\current';cuda='cuda\current'}
    $launchers = @{cpu=$win.validatedRuntimeSha256;vulkan=$win.vulkanRuntimeSha256;cuda=$win.cudaRuntimeSha256}
    $problems = @()
    foreach ($kind in $folders.Keys) {
        $inventory = @($win.payloads.$kind)
        try {
            $result = Test-SwarmRuntimeFiles (Join-Path $runtime $folders[$kind]) $inventory $launchers[$kind]
        } catch { $result = 'READ_ERROR' }
        Write-Host "RUNTIME_$($kind.ToUpper())=$result EXPECTED_FILES=$($inventory.Count)"
        if ($result -ne 'PASS') { $problems += $kind }
    }
    Write-Host "GITHUB_CLI_PRESENT=$([bool](Get-Command gh.exe -ErrorAction SilentlyContinue))"
    try {
        Get-CimInstance Win32_VideoController -ErrorAction Stop | ForEach-Object { Write-Host "GPU=$($_.Name)" }
    } catch { Write-Host 'GPU=UNREPORTED' }
    Set-Location -LiteralPath $Repo
    foreach ($tool in @('rustc.exe','cargo.exe','node.exe','npm.cmd')) {
        if (!(Get-Command $tool -CommandType Application -ErrorAction SilentlyContinue)) { throw "MISSING_$tool" }
    }
    $hostTriple = rustc.exe --print host-tuple
    if ($LASTEXITCODE -ne 0 -or $hostTriple -ne 'x86_64-pc-windows-msvc') { throw "MSVC_TARGET_REQUIRED_$hostTriple" }
    Write-Host "RUST_HOST=$hostTriple NODE=$(node.exe --version)"
    $base = @('--locked','--manifest-path','src-tauri/Cargo.toml','--no-default-features')
    Invoke-SwarmStage 'RUST' 'cargo.exe' (@('test') + $base + @('--lib')) @(
        'test result: ok.', 'level_four_pack_binds_both_exact_artifacts_v191 ... ok',
        'smaller_only_when_required_on_unified_memory ... ok',
        'ordinary_heartbeat_success_never_grants_new_capacity ... ok',
        'accepts_two_passes_only_with_valid_outputs ... ok', 'tier_auto_3b_uses_platform_priority_v191 ... ok', 'desktop_builtin_level_two_is_qwen_only_v191 ... ok',
        'windows_35b_boundaries_and_preference ... ok',
        'windows_35b_capacity_never_grants_approval ... ok',
        'windows_35b_device_mapping_and_gpu_evidence ... ok',
        'lfm3_keeps_full_native_context_and_unrestricted_thinking ... ok',
        'requested_schema_reaches_local_http_with_both_transports_and_budgets ... ok')
    Invoke-SwarmStage 'RESOURCE_SAMPLE' 'cargo.exe' (@('test') + $base + @('--lib','native_resource_sample_v191','--','--ignored','--nocapture')) @('HARDWARE_SAMPLE_ONLY=YES')
    (Select-String -LiteralPath (Join-Path $Work 'RESOURCE_SAMPLE.out.log') -Pattern 'HARDWARE_SAMPLE_ONLY|HOST_RAM_MIB|RESOURCE_MODE').Line | Write-Host
    Invoke-SwarmStage 'UPDATE_VERIFIER' 'cargo.exe' (@('test') + $base + @('--features','dev-tools','--bin','desktop-artifact-check')) @('test result: ok.')
    Invoke-SwarmStage 'INVENTORY_TEST' 'cargo.exe' (@('test') + $base + @('--features','dev-tools','--lib','single_local_model_check_is_read_only_v191')) @('single_local_model_check_is_read_only_v191 ... ok')
    Invoke-SwarmStage 'HELPERS' 'cargo.exe' (@('build') + $base + @('--features','release-helper-common,release-helper-windows','--bin','edgeswarm-node-headless','--bin','edgeswarm-node-supervisor','--bin','edgeswarm-updater-runner'))
    $probe = @('run') + $base + @('--features','dev-tools','--bin','swarm-runtime-probe','--')
    Invoke-SwarmStage 'ELIGIBILITY' 'cargo.exe' ($probe + '--windows-eligibility') @('WINDOWS_35B_CANDIDATE=','HARDWARE_ONLY=YES')
    (Select-String -LiteralPath (Join-Path $Work 'ELIGIBILITY.out.log') -Pattern '^WINDOWS_35B_CANDIDATE=').Line | Write-Host
    Invoke-SwarmStage 'LOCAL_STREAM_AND_RESTART' 'cargo.exe' ($probe + '--selftest') @('MANAGED_MOCK_RUNTIME=PASS','SIGNED_RESTART_AND_RESUME=PASS','PRODUCTION_RUNTIME_OWNER_RESTART=PASS')
    Invoke-SwarmStage 'LOCAL_CRASH_RECOVERY' 'cargo.exe' ($probe + '--a5-crash-selftest') @('A5_PROCESS_CRASH_RECOVERY=PASS')
    Invoke-SwarmStage 'DEPENDENCIES' $env:ComSpec @('/d','/c','npm.cmd','ci','--ignore-scripts','--no-audit','--no-fund')
    Invoke-SwarmStage 'FRONTEND' $env:ComSpec @('/d','/c','npm.cmd','run','build')
    # Only a compiler smoke test. Never build an installer with resources excluded.
    $env:TAURI_CONFIG = '{"bundle":{"resources":[]}}'
    try {
        Invoke-SwarmStage 'GUI_COMPILE_ONLY' 'cargo.exe' @('build','--locked','--manifest-path','src-tauri/Cargo.toml','--bin','edgeswarm-unified-node')
    } finally { Remove-Item Env:TAURI_CONFIG -ErrorAction SilentlyContinue }
    foreach ($name in @('edgeswarm-unified-node','edgeswarm-node-headless','edgeswarm-node-supervisor','edgeswarm-updater-runner')) {
        $path = Join-Path $env:CARGO_TARGET_DIR "debug\$name.exe"
        $sha = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash
        Write-Host "PRIVATE_DEBUG=$name SHA256=$sha"
    }
    Assert-SwarmCandidate
    Write-Host 'WINDOWS_NATIVE_TESTS=PASS'
    if ($problems.Count) { throw ('RUNTIME_INPUTS_' + ($problems -join '_')) }
    Write-Host 'WINDOWS_V191_CHECK=PASS'
    Write-Host 'PACKAGED=NO INSTALLED=NO PUBLISHED=NO'
} catch {
    Write-Host ('WINDOWS_CHECK_STOP=' + $_.Exception.Message)
    exit 1
}
