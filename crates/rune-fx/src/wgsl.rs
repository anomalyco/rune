//! Embedded WGSL shader sources (`wgsl_gen.rs.inc`).
//!
//! - Non-`wasm32` targets embed raw LF `src/shaders/*.wgsl` via `include_str!`.
//! - `wasm32` embeds comment- and whitespace-stripped literals matching
//!   `rune_render_core::wgsl_minify::minify` (so `CLIP` stays byte-identical to
//!   `rune-render-core`'s minified `clip.wgsl` for linker `.rodata` merging).

include!("wgsl_gen.rs.inc");
