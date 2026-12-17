//! Shared atlas quad/page types plus inert `fill_bench` and `mask_cache` submodules.

use rune_paint::atlas::ATLAS_SIZE;

use super::outline::Outline;

#[doc(hidden)]
pub const GLIDE_PHASES: u8 = 4;

#[doc(hidden)]
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_OVERFLOW_PAGES: usize = 8;
#[doc(hidden)]
#[cfg(target_arch = "wasm32")]
pub const MAX_OVERFLOW_PAGES: usize = 4;

#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AtlasBacking {
    #[default]
    Cpu,
    Gpu,
}

#[derive(Default)]
pub struct AtlasPage {
    pub data: Vec<u8>,
    pub dirty: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug)]
pub struct GlyphQuad {
    pub rect: [f32; 4],
    pub uv: [f32; 2],
    pub ink: u32,
    pub byte: u32,
    pub color: u32,
    pub outline: Option<Outline>,
    pub lcd: bool,
}

impl GlyphQuad {
    #[inline]
    pub fn atlas_page(&self) -> usize {
        self.uv[1] as usize / ATLAS_SIZE as usize
    }

    #[inline]
    pub fn atlas_uv(&self) -> [f32; 2] {
        [self.uv[0], self.uv[1] - (self.atlas_page() * ATLAS_SIZE as usize) as f32]
    }
}

#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct PathGlyph {
    pub quad: GlyphQuad,
    pub cluster_mid: f32,
    pub pen_offset: [f32; 2],
}

#[doc(hidden)]
pub mod fill_bench {
    pub use super::super::outline::Census;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum FillLanes {
        Native,
        Portable,
        One,
    }

    pub struct FillSet;

    impl FillSet {
        pub fn decode(_bytes: &[u8]) -> Option<FillSet> { None }
        pub fn masks(&self) -> usize { 0 }
        pub fn texels(&self) -> u64 { 0 }
        pub fn bytes(&self, _lanes: FillLanes) -> Vec<u8> { Vec::new() }
        pub fn census(&self) -> Census { Census::default() }
        #[cfg(not(target_arch = "wasm32"))]
        pub fn time(&self, _threads: usize, _lanes: FillLanes) -> u64 { 0 }
    }

    #[inline]
    pub fn is_recording() -> bool {
        rune_paint::atlas::is_fill_bench_recording()
    }
}

pub mod mask_cache {
    pub const BUDGET: usize = 1 << 20;

    #[derive(Default)]
    pub struct MaskCache;

    impl MaskCache {
        pub fn decode(_bytes: &[u8]) -> MaskCache { MaskCache }
        pub fn len(&self) -> usize { 0 }
        pub fn is_empty(&self) -> bool { true }
    }

    pub fn offer(_bytes: &[u8]) {}
    pub fn save_with(_sink: fn(Vec<u8>)) {}
    pub fn build_stamp() -> Option<u64> { None }
}
