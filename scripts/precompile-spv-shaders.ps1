# Regenerates Rune's offline precompiled SPIR-V 1.3 shader archives and sorted lookup tables.
# Pass `-Check` to verify existing committed archives and tables match without rewriting.
param(
    [switch]$Check
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $RepoRoot
try {
    $toolArgs = @()
    if ($Check) {
        $toolArgs += "--check"
    }
    & cargo run --manifest-path tools/shader-precompile/Cargo.toml -- @toolArgs
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
    if (-not $Check -and (Get-Command rustfmt -ErrorAction SilentlyContinue)) {
        & rustfmt --edition 2024 `
            crates/rune-gpu/src/spv_table.rs `
            crates/rune-fx/src/spv_table.rs `
            crates/rune-light/src/spv_table.rs `
            crates/rune-media-surface/src/native_surface/spv_table.rs `
            crates/rune-media-av/src/grade/spv_table.rs
        if ($LASTEXITCODE -ne 0) {
            exit $LASTEXITCODE
        }
    }
} finally {
    Pop-Location
}