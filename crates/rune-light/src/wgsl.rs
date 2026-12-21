//! Embedded WGSL shader sources and precompiled-library BLAKE3 sentinels (`wgsl_gen.rs.inc`).
//!
//! - Non-`wasm32` targets outside release macOS/iOS (including Linux, Windows, Android, debug
//!   builds, and unit/capture tests such as `scripts/precompile-metal-shaders.sh`) embed raw LF
//!   `src/shaders/*.wgsl` via `include_str!`.
//! - `wasm32` embeds comment- and whitespace-stripped literals matching
//!   `rune_render_core::wgsl_minify::minify`, with `gi.wgsl` and `glass.wgsl` pre-split before
//!   stripping their `// ----` section markers.
//! - Release non-test `macos` and `ios` builds emit pre-joined `"b3:<64-hex>"` BLAKE3-256
//!   sentinels matching `light_native*.metallib` (`metal_table::SOURCES`), omitting raw WGSL text
//!   (including `COMMON`) from `__TEXT,__const`. `shaders/glass.wgsl` remains byte-identical on
//!   disk so `.metallib`, `.spv`, and `.dxbc` archive keys stay unchanged.

#![forbid(unsafe_code)]

include!("wgsl_gen.rs.inc");
