//! Shelf-packed glyph atlas re-exported from `rune-text-raster`, paired with the layout-walking
//! glyph and text-on-a-path emitters retained in `rune-text`.

pub use rune_text_raster::atlas::*;

pub(crate) mod baseline_cal;
pub(crate) mod glyph_emit;
pub(crate) mod path_emit;
