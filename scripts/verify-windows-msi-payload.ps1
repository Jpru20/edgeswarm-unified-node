param([Parameter(Mandatory=$true)][string]$Msi,[Parameter(Mandatory=$true)][string]$TargetDir)
$ErrorActionPreference = 'Stop'
if (!(Test-Path -LiteralPath $Msi)) { throw 'msi_artifact_missing' }
$Audit = Join-Path $TargetDir 'msi-payload-audit'
if (Test-Path -LiteralPath $Audit) {
    $Audit = Join-Path $TargetDir ('msi-payload-audit-' + [guid]::NewGuid().ToString('N').Substring(0,12))
}
Write-Host "MSI_EXTRACTION_PATH=$Audit"
New-Item -ItemType Directory -Path $Audit | Out-Null
$P = Start-Process msiexec.exe -ArgumentList "/a `"$Msi`" TARGETDIR=`"$Audit`" /qn" -Wait -PassThru
if ($P.ExitCode -ne 0) { throw "msi_extract_failed_$($P.ExitCode)" }
$Apps = @(Get-ChildItem -LiteralPath $Audit -Recurse -File -Filter 'edgeswarm-unified-node.exe')
if ($Apps.Count -ne 1) { throw 'msi_payload_exe_missing_or_ambiguous' }
$Payload = $Apps[0]
# Check both exact placement and content. A helper in the wrong directory
# cannot be used by the installer even when a recursive name search finds it.
function Get-SwarmMsiAppHash([string]$SourceExe) {
    # Tauri CLI 2.11.4, tauri-bundler/src/bundle.rs::patch_binary:
    # replace the first UNK bundle token before WiX runs, then restore the EXE.
    # Work on an in-memory copy. Require the exact complete packaged digest.
    $bytes = [IO.File]::ReadAllBytes($SourceExe)
    $from = '__TAURI_BUNDLE_TYPE_VAR_UNK'
    $to = [Text.Encoding]::ASCII.GetBytes('__TAURI_BUNDLE_TYPE_VAR_MSI')
    # One character per byte, including NUL and non-ASCII bytes, preserves offsets.
    $offset = [Text.Encoding]::GetEncoding(28591).GetString($bytes).IndexOf($from, [StringComparison]::Ordinal)
    if ($offset -lt 0) { throw 'msi_expected_tauri_unk_marker_missing' }
    [Array]::Copy($to, 0, $bytes, $offset, $to.Length)
    $digest = [Security.Cryptography.SHA256]::Create()
    try {
        $hash = [BitConverter]::ToString($digest.ComputeHash($bytes)).Replace('-','')
    } finally { $digest.Dispose() }
    Write-Host "TAURI_MSI_MARKER_OFFSET=$offset EXPECTED_MSI_SHA256=$hash"
    return $hash
}

$ExpectedFiles = [ordered]@{}
foreach ($Name in @('edgeswarm-unified-node.exe','edgeswarm-node-headless.exe',
                    'edgeswarm-node-supervisor.exe','edgeswarm-updater-runner.exe')) {
    $ExpectedFiles[$Name] = Join-Path $TargetDir "release\$Name"
}
$ExpectedFiles['resources\windows\supervisor-task.ps1'] = Join-Path $PSScriptRoot '..\src-tauri\windows\supervisor-task.ps1'
$ExpectedFiles['resources\windows\vc_redist.x64.exe'] = Join-Path $PSScriptRoot '..\src-tauri\resources\windows\vc_redist.x64.exe'
foreach ($Relative in $ExpectedFiles.Keys) {
    $Name = Split-Path $Relative -Leaf
    $Found = @(Get-ChildItem -LiteralPath $Audit -Recurse -File -Filter $Name)
    if ($Found.Count -ne 1 -or $Found[0].FullName -ne (Join-Path $Payload.DirectoryName $Relative)) {
        throw "msi_payload_location_invalid_$Name"
    }
    if ($Relative -eq 'edgeswarm-unified-node.exe') {
        $ExpectedHash = Get-SwarmMsiAppHash $ExpectedFiles[$Relative]
    } else {
        $ExpectedHash = (Get-FileHash -LiteralPath $ExpectedFiles[$Relative] -Algorithm SHA256).Hash
    }
    $ActualHash = (Get-FileHash -LiteralPath $Found[0].FullName -Algorithm SHA256).Hash
    if (!$ExpectedHash -or $ActualHash -ne $ExpectedHash) {
        Write-Host "MSI_MISMATCH=$Name EXPECTED=$ExpectedHash ACTUAL=$ActualHash"
        throw "msi_payload_content_mismatch_$Name"
    }
    if ($Relative -eq 'edgeswarm-unified-node.exe') { Write-Host 'MSI_APP_EXACT_UNK_TO_MSI=PASS' }
    Write-Host "MSI_FILE_VERIFIED=$Name SHA256=$ActualHash"
}
$Url = [string]$env:EDGESWARM_DEFAULT_SUPABASE_URL
$Key = [string]$env:EDGESWARM_DEFAULT_SUPABASE_ANON_KEY
if ([string]::IsNullOrWhiteSpace($Url) -or [string]::IsNullOrWhiteSpace($Key)) { throw 'compiled_config_env_missing_for_payload_check' }
$BinaryText = [Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes($Payload.FullName))
if (!$BinaryText.Contains($Url)) { throw 'msi_payload_supabase_url_not_found' }
if (!$BinaryText.Contains($Key)) { throw 'msi_payload_supabase_anon_key_not_found' }
$Hash = (Get-FileHash $Payload.FullName -Algorithm SHA256).Hash
Write-Host 'MSI_PAYLOAD_CONFIG_VERIFIED=PASS'
Write-Host "CANONICAL_RUNTIME_PATH=$($Payload.FullName)"
Write-Host "CANONICAL_RUNTIME_SHA256=$Hash"
$RuntimeManifestPath =
    Join-Path $PSScriptRoot '..\packaging\runtime\llama-runtime-v1.json'

if (!(Test-Path $RuntimeManifestPath)) {
    throw "msi_payload_runtime_manifest_missing"
}

$RuntimeManifest =
    Get-Content $RuntimeManifestPath -Raw |
    ConvertFrom-Json

$ExpectedLlama =
    [string]$RuntimeManifest.targets.'windows-x64'.validatedRuntimeSha256

if ([string]::IsNullOrWhiteSpace($ExpectedLlama)) {
    throw "msi_payload_expected_llama_sha_missing"
}

$ExpectedLlama = $ExpectedLlama.ToLower()
$Llama = Get-Item -LiteralPath (Join-Path $Payload.DirectoryName 'runtime/current/llama-server.exe')
$LlamaHash = (Get-FileHash $Llama.FullName -Algorithm SHA256).Hash.ToLower()
if ($LlamaHash -ne $ExpectedLlama) {
    throw "msi_payload_llama_sha_mismatch"
}

Write-Host "MSI_LLAMA_RUNTIME_PATH=$($Llama.FullName)"
Write-Host "MSI_LLAMA_RUNTIME_SHA256=$LlamaHash"
Write-Host "MSI_BUNDLED_LLAMA_RUNTIME=PASS"

# WINDOWS_ACCELERATED_RUNTIME_PAYLOAD_VERIFY_V2
$CudaDir = Join-Path $Payload.DirectoryName 'resources/runtime/cuda/current'
$VulkanDir = Join-Path $Payload.DirectoryName 'resources/runtime/vulkan/current'
$CudaServer = Get-Item -LiteralPath (Join-Path $CudaDir 'llama-server.exe')
$CudaBackend = Get-Item -LiteralPath (Join-Path $CudaDir 'ggml-cuda.dll')
$CudaBlas = Get-Item -LiteralPath (Join-Path $CudaDir 'cublas64_12.dll')
$CudaBlasLt = Get-Item -LiteralPath (Join-Path $CudaDir 'cublasLt64_12.dll')
$CudaRuntime = Get-Item -LiteralPath (Join-Path $CudaDir 'cudart64_12.dll')
$VulkanServer = Get-Item -LiteralPath (Join-Path $VulkanDir 'llama-server.exe')
$VulkanBackend = Get-Item -LiteralPath (Join-Path $VulkanDir 'ggml-vulkan.dll')

if (!$CudaServer) { throw "msi_payload_cuda_llama_server_missing" }
if (!$CudaBackend) { throw "msi_payload_ggml_cuda_missing" }
if (!$CudaBlas) { throw "msi_payload_cublas_missing" }
if (!$CudaBlasLt) { throw "msi_payload_cublaslt_missing" }
if (!$CudaRuntime) { throw "msi_payload_cudart_missing" }
if (!$VulkanServer) { throw "msi_payload_vulkan_llama_server_missing" }
if (!$VulkanBackend) { throw "msi_payload_ggml_vulkan_missing" }

Write-Host "MSI_CUDA_SERVER_PATH=$($CudaServer.FullName)"
Write-Host "MSI_CUDA_BACKEND_PATH=$($CudaBackend.FullName)"
Write-Host "MSI_VULKAN_SERVER_PATH=$($VulkanServer.FullName)"
Write-Host "MSI_VULKAN_BACKEND_PATH=$($VulkanBackend.FullName)"
Write-Host "MSI_CUDA_RUNTIME_PAYLOAD=PASS"
Write-Host "MSI_VULKAN_RUNTIME_PAYLOAD=PASS"

# WINDOWS_V176_MSI_FULL_RUNTIME_PAYLOAD_VERIFY
if ($RuntimeManifest.targets.'windows-x64'.fundingRuntimeRevision -eq 'windows-b12102-funding-v176') {
    $RuntimeRoots = [ordered]@{
        cpu = $Llama.DirectoryName
        vulkan = $VulkanServer.DirectoryName
        cuda = $CudaServer.DirectoryName
    }
    $Pinned = $RuntimeManifest.targets.'windows-x64'.payloads
    foreach ($Backend in $RuntimeRoots.Keys) {
        $Files = @(Get-ChildItem -LiteralPath $RuntimeRoots[$Backend] -Force -File)
        $Expected = @($Pinned.$Backend)
        if ($Files.Count -ne $Expected.Count -or $Expected.Count -eq 0) {
            throw "msi_runtime_payload_count_mismatch_$Backend"
        }
        foreach ($File in $Files) {
            $Match = @($Expected | Where-Object { $_.file -ceq $File.Name })
            $Sha = (Get-FileHash -LiteralPath $File.FullName -Algorithm SHA256).Hash.ToLower()
            if ($Match.Count -ne 1 -or $Match[0].sha256 -ne $Sha -or [long]$Match[0].bytes -ne $File.Length) {
                throw "msi_runtime_payload_hash_mismatch_${Backend}_$($File.Name)"
            }
        }
        Write-Host "MSI_RUNTIME_PAYLOAD_HASHES_${Backend}=PASS"
    }
}

# These files have already passed placement and SHA-256 checks above.
Write-Host "MSI_HEADLESS_PATH=$(Join-Path $Payload.DirectoryName 'edgeswarm-node-headless.exe')"
Write-Host "MSI_SUPERVISOR_PATH=$(Join-Path $Payload.DirectoryName 'edgeswarm-node-supervisor.exe')"
Write-Host "MSI_SUPERVISOR_TASK_PATH=$(Join-Path $Payload.DirectoryName 'resources/windows/supervisor-task.ps1')"
Write-Host "MSI_UPDATER_RUNNER_PATH=$(Join-Path $Payload.DirectoryName 'edgeswarm-updater-runner.exe')"
Write-Host 'MSI_HEADLESS_PAYLOAD=PASS'
Write-Host 'MSI_SUPERVISOR_PAYLOAD=PASS'
Write-Host 'MSI_SUPERVISOR_TASK_PAYLOAD=PASS'
Write-Host 'MSI_UPDATER_RUNNER_PAYLOAD=PASS'
Write-Host 'MSI_VC_REDIST_PAYLOAD=PASS'
