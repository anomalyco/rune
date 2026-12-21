//! Embedded WGSL shader sources (`wgsl_gen.rs.inc`).
//!
//! - Full non-`wasm32` (and `test`) builds embed raw LF `src/shaders/*.wgsl` via `include_str!`.
//! - `wasm32` embeds comment- and whitespace-stripped literals matching
//!   `rune_render_core::wgsl_minify::minify` (so `CLIP` stays byte-identical to
//!   `rune-render-core`'s minified `clip.wgsl` for linker `.rodata` merging).
//! - Compiler-free direct native builds (Apple with `metal-backend`, Windows, Linux, and Android
//!   without `wgsl-compiler` or `metal-wgsl-compiler`, outside `#[cfg(test)]`) emit pre-hashed
//!   `"b3:<64-hex>"` BLAKE3 sentinels decoded directly by `rune-gpu`'s precompiled archives,
//!   omitting `CLIP`, `COMMON`, and raw `.wgsl` text.

include!("wgsl_gen.rs.inc");
