//! Embedded WGSL shader sources (`wgsl_gen.rs.inc`).
//!
//! - Non-`wasm32` targets embed raw LF `src/shaders/*.wgsl` via `include_str!`.
//! - `wasm32` embeds comment- and whitespace-stripped literals matching
//!   `rune_render_core::wgsl_minify::minify`, with `gi.wgsl` and `glass.wgsl` pre-split before
//!   stripping their `// ----` section markers. `shaders/glass.wgsl` remains byte-identical on
//!   disk so `.metallib`, `.spv`, and `.dxbc` archive keys stay unchanged.

#![forbid(unsafe_code)]

include!("wgsl_gen.rs.inc");
