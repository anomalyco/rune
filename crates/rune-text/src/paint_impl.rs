//! Implementation of `rune_paint::atlas::FillDriftSource` for `TextSystem`.
//!
//! `OutlineSurface for OutlineStore` and `GlyphAtlas for Atlas` live alongside those types in
//! `rune-text-raster`.

#![forbid(unsafe_code)]

use rune_paint::atlas::FillDriftSource;

use crate::TextSystem;

impl FillDriftSource for TextSystem {
    fn gpu_fills_reconstructed(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        TextSystem::gpu_fills_reconstructed(self)
    }
}
