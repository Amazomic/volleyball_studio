# Local non-GPU CI gate for the Rust-only Studio (Windows native).
# Builds the WASM UI module, then runs fmt, clippy (-D warnings), the full
# Rust test suite and every browser/contract Node gate that does not need
# GPU, media or Docker.
# GPU/media-dependent stage84 scripts and WSL lifecycle shells are separate
# and must be reported explicitly when skipped (see docs/TESTING.md).
param(
    [switch]$SkipRustTests,
    [switch]$ReleaseCpu,
    [switch]$ReportProgress
)
$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
$failures = @()

$gpuGates = @(
    "test_rust_parity_84.mjs",
    "test_rust_benchmark_84.mjs",
    "benchmark_rust_parity_84.mjs",
    "audit_python_baseline_84.mjs",
    "test_rust_real_media_84.mjs"
)
$gates = Get-ChildItem (Join-Path $root "scripts/ci") -Filter "*.mjs" |
    Where-Object { $gpuGates -notcontains $_.Name } |
    Sort-Object Name
$gateTotal = $gates.Count + 4
if (-not $SkipRustTests) { $gateTotal++ }
$gateCompleted = 0

function Invoke-Gate {
    param([string]$Name, [scriptblock]$Body)
    Write-Host "==> $Name"
    & $Body
    if ($LASTEXITCODE -ne 0) {
        $script:failures += $Name
        Write-Host "FAIL: $Name (exit $LASTEXITCODE)"
    }
    $script:gateCompleted++
    if ($ReportProgress) {
        Write-Host "RELEASE_GATE_PROGRESS $script:gateCompleted/$gateTotal Gates processed: $Name"
    }
}

Push-Location (Join-Path $root "rust")
try {
    # The WASM UI module is a build product (not committed); volley-app
    # embeds it via include_bytes!, so it must exist before any cargo gate.
    $metadata = cargo metadata --format-version 1 --no-deps --offline --locked
    if ($LASTEXITCODE -ne 0) { throw "Cargo metadata failed" }
    $targetDir = ($metadata | ConvertFrom-Json).target_directory
    if (-not $targetDir) { throw "Cargo target directory is missing" }
    Invoke-Gate "build wasm" {
        cargo build -p volley-web --target wasm32-unknown-unknown --release --offline --locked
        if ($LASTEXITCODE -eq 0) {
            Copy-Item (Join-Path $targetDir "wasm32-unknown-unknown/release/volley_web.wasm") `
                "volley-app/static/volley_web.wasm" -Force
        }
    }
    Invoke-Gate "cargo fmt" { cargo fmt --all -- --check }
    Invoke-Gate "cargo clippy" {
        cargo clippy --workspace --all-targets --offline --locked -- -D warnings
    }
    if (-not $SkipRustTests) {
        foreach ($dependency in @("ffmpeg", "ffprobe")) {
            & $dependency -version | Out-Null
            if ($LASTEXITCODE -ne 0) { throw "Required media test dependency failed: $dependency" }
        }
        $testArgs=@()
        if($ReleaseCpu){
            $testArgs+=@('--')
            foreach($test in @(
                'gpu_preprocess::tests::cuda_p016_rotation_preserves_expected_luma_in_device_memory',
                'gpu_preprocess::tests::cuda_nv12_preprocessing_runs_on_device',
                'gpu_preprocess::tests::cuda_nv16_p216_and_yuv444_convert_to_nv12_without_host_pixels',
                'gpu_preprocess::ffmpeg_parity_tests::gpu_person_and_ball_resizes_match_ffmpeg_reference',
                'nvdec::tests::ffmpeg_compressed_demuxer_keeps_original_pixels_in_nvdec_vram',
                'nvdec::tests::nvdec_yields_original_nv12_vram_surfaces_without_host_rgb'
            )){
                Write-Host "NOT TESTED (GPU hardware, develop only): $test"
                $testArgs+=@('--skip',$test)
            }
        }
        Invoke-Gate "cargo test" { cargo test --workspace --offline --locked @testArgs }
    }
} finally {
    Pop-Location
}

# Stage84 parity/benchmark/real-media gates need GPU, ffmpeg media and the
# frozen Python baseline; they are intentionally not part of this gate.
foreach ($gate in $gates) {
    $gateArgs = @()
    if ($gate.Name -eq "check_rust_ownership.mjs") {
        $gateArgs = @("--self-test")
    } elseif ($gate.Name -eq "check_rust_roadmap.mjs") {
        $gateArgs = @("--check", "--self-test")
    }
    Invoke-Gate $gate.Name { node $gate.FullName @gateArgs }
}

Invoke-Gate "release automation tests" { python -B (Join-Path $root "scripts/ci/test_release_volley.py") }

if ($failures.Count -gt 0) {
    Write-Host ""
    Write-Host "check-all FAILED: $($failures -join ', ')"
    exit 1
}
Write-Host ""
Write-Host "check-all PASSED: fmt, clippy, Rust tests and $($gates.Count) Node gates"