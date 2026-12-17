# Regenerates Rune's offline precompiled DXBC SM 5.1 shader archives and sorted lookup tables on Windows.
# Pass `-Check` to verify existing committed archives and tables match without rewriting.
param(
    [switch]$Check
)

$ErrorActionPreference = "Stop"
$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..")
Push-Location $RepoRoot
try {
    $toolArgs = @("--dxbc")
    if ($Check) {
        $toolArgs += "--check"
    }
    & cargo run --manifest-path tools/shader-precompile/Cargo.toml -- @toolArgs
    if ($LASTEXITCODE -ne 0) {
        exit $LASTEXITCODE
    }
    if (-not $Check -and (Get-Command rustfmt -ErrorAction SilentlyContinue)) {
        & rustfmt --edition 2024 `
            crates/rune-gpu/src/builtin_dxbc/table.rs `
            crates/rune-fx/src/dxbc_table.rs `
            crates/rune-light/src/dxbc_table.rs `
            crates/rune-media-surface/src/dxbc_table.rs `
            crates/rune-media-av/src/grade/dxbc_table.rs
        if ($LASTEXITCODE -ne 0) {
            exit $LASTEXITCODE
        }
    }
} finally {
    Pop-Location
}