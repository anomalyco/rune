//! Embedded WGSL shader sources (`wgsl_gen.rs.inc`).
//!
//! - Full non-`wasm32` (and `test`) builds embed raw LF `src/shaders/*.wgsl` via `include_str!`.
//! - `wasm32` embeds comment- and whitespace-stripped literals matching
//!   `rune_render_core::wgsl_minify::minify`, with `gi.wgsl` and `glass.wgsl` pre-split before
//!   stripping their `// ----` section markers. `shaders/glass.wgsl` remains byte-identical on
//!   disk so `.metallib`, `.spv`, and `.dxbc` archive keys stay unchanged.
//! - Compiler-free direct native builds (Apple with `metal-backend`, Windows, Linux, and Android
//!   without `wgsl-compiler` or `metal-wgsl-compiler`, outside `#[cfg(test)]`) emit pre-hashed
//!   `"b3:<64-hex>"` BLAKE3 sentinels decoded directly by `rune-gpu`'s precompiled archives,
//!   omitting `COMMON` and raw `.wgsl` text.

#![forbid(unsafe_code)]

include!("wgsl_gen.rs.inc");
