#!/bin/sh
# Regenerates Rune's offline precompiled SPIR-V 1.3 shader archives and sorted lookup tables:
# - Core:       crates/rune-gpu/src/shaders/builtin_vulkan.spv  + crates/rune-gpu/src/spv_table.rs
# - Effects:    crates/rune-gpu/src/shaders/effects_vulkan.spv  + crates/rune-gpu/src/spv_table.rs
# - rune-fx:    crates/rune-fx/src/shaders/fx_vulkan.spv        + crates/rune-fx/src/spv_table.rs
# - rune-light: crates/rune-light/src/shaders/light_vulkan.spv  + crates/rune-light/src/spv_table.rs
# - rune-media (surface): crates/rune-media-surface/shaders/vulkan/surface_vulkan.spv + crates/rune-media-surface/src/native_surface/spv_table.rs
# - rune-media (grade):   crates/rune-media-av/shaders/vulkan/grade_vulkan.spv      + crates/rune-media-av/src/grade/spv_table.rs
#
# Pass `--check` to verify existing committed archives and tables match without rewriting.
set -eu

cd "$(dirname "$0")/.."

cargo run --manifest-path tools/shader-precompile/Cargo.toml -- "$@"

case " $* " in
    *" --check "*) exit 0 ;;
esac

if command -v rustfmt >/dev/null 2>&1; then
    rustfmt --edition 2024 \
        crates/rune-gpu/src/spv_table.rs \
        crates/rune-fx/src/spv_table.rs \
        crates/rune-light/src/spv_table.rs \
        crates/rune-media-surface/src/native_surface/spv_table.rs \
        crates/rune-media-av/src/grade/spv_table.rs
fi