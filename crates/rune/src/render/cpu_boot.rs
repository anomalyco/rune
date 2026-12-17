//! A window's first frame painted on the CPU, for the moment before any GPU device exists.
//!
//! Backed by [`rune_cpu_boot`] when the `cpu-boot` Cargo feature is enabled, or inert stubs when
//! disabled. `CpuPainter` stays a `#[repr(transparent)]` wrapper here so inherent `Runtime`-typed
//! helpers (such as `CpuPainter::capture_subtree`) remain in `rune` without a dependency cycle.

pub use rune_paint::needs_gpu::NeedsGpu;

#[cfg(all(
    feature = "cpu-boot",
    any(
        feature = "tooling",
        feature = "devtools",
        feature = "hot",
        all(debug_assertions, feature = "json"),
        test
    )
))]
pub(crate) mod tool;

#[cfg(not(feature = "cpu-boot"))]
mod stub;

#[cfg(all(test, feature = "cpu-boot"))]
mod cache_tests;
#[cfg(all(test, feature = "cpu-boot"))]
mod conic_tests;
#[cfg(all(test, feature = "cpu-boot"))]
mod effect_backdrop_tests;
#[cfg(all(test, feature = "cpu-boot"))]
mod effect_fallback_tests;
#[cfg(all(test, feature = "cpu-boot"))]
mod shade_tests;
#[cfg(all(test, feature = "cpu-boot"))]
mod tests;
#[cfg(all(test, feature = "cpu-boot"))]
mod turn_runtime_tests;

#[cfg(feature = "cpu-boot")]
#[doc(hidden)]
pub use rune_cpu_boot::record;
#[cfg(feature = "cpu-boot")]
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test)),
    allow(unused_imports)
)]
pub(crate) use rune_cpu_boot::{ScrollBlit, UploadPlan};
#[cfg(feature = "cpu-boot")]
#[allow(unused_imports)]
pub(crate) use rune_cpu_boot::subtree;
#[cfg(all(test, feature = "cpu-boot"))]
#[allow(unused_imports)]
pub(super) use rune_cpu_boot::{bin, effect, shade_image};
#[cfg(feature = "cpu-boot")]
pub use rune_cpu_boot::{
    CpuBackdrop, CpuEffectHook, CpuEffectSite, CpuEffectTarget, CpuPixelFormat, Drift, FillReport,
    Image, Painted, Pixels, Report, Scene, Target, attach_text, drift, drift_wanted, fill_masks,
    last_drift, paint, paint_with,
};

/// Retained-buffer CPU painter backed by [`rune_cpu_boot::CpuPainter`].
#[cfg(feature = "cpu-boot")]
#[repr(transparent)]
pub struct CpuPainter(rune_cpu_boot::CpuPainter);

#[cfg(feature = "cpu-boot")]
impl CpuPainter {
    /// Creates a painter using up to `threads` threads (the calling thread among them).
    #[inline]
    pub fn new(threads: usize) -> Self {
        Self(rune_cpu_boot::CpuPainter::new(threads))
    }

    /// Clears retained tile hashes so the next [`paint`](Self::paint) repaints every tile.
    #[inline]
    pub fn forget(&mut self) {
        self.0.forget();
    }

    /// Fills every glyph mask queued on `atlas` using this painter's worker pool.
    #[inline]
    pub fn fill_masks(&self, atlas: &mut rune_text::Atlas) -> FillReport {
        self.0.fill_masks(atlas)
    }

    /// Paints `scene` into `target`, reusing unchanged tiles from the previous frame.
    #[inline]
    pub fn paint(&mut self, scene: &Scene<'_>, target: &mut Target<'_>) -> Result<Painted, NeedsGpu> {
        self.0.paint(scene, target)
    }

    /// Paints `scene` into `target`, invoking `hook` in painter order for each visible
    /// `El::effect` slot.
    #[inline]
    pub fn paint_with(
        &mut self,
        scene: &Scene<'_>,
        target: &mut Target<'_>,
        hook: &mut CpuEffectHook<'_>,
    ) -> Result<Painted, NeedsGpu> {
        self.0.paint_with(scene, target, hook)
    }
}

#[cfg(feature = "cpu-boot")]
impl std::ops::Deref for CpuPainter {
    type Target = rune_cpu_boot::CpuPainter;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[cfg(feature = "cpu-boot")]
impl std::ops::DerefMut for CpuPainter {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

#[cfg(not(feature = "cpu-boot"))]
#[allow(unused_imports)]
pub use stub::{
    CpuBackdrop, CpuEffectHook, CpuEffectSite, CpuEffectTarget, CpuPainter, CpuPixelFormat, Drift,
    FillReport, Image, Painted, Pixels, Scene, attach_text, drift, drift_wanted, fill_masks,
    last_drift, paint, paint_with, record,
};
#[cfg(not(feature = "cpu-boot"))]
#[allow(unused_imports)]
pub(crate) use stub::{ScrollBlit, UploadPlan, subtree, tool};
#[cfg(all(test, not(feature = "cpu-boot")))]
#[allow(unused_imports)]
pub(super) use stub::bin;

/// Where `paint` writes: `width × height` pixels, four bytes each in memory order B, G, R, A,
/// `stride` bytes from one row's start to the next, row 0 at the top.
#[cfg(not(feature = "cpu-boot"))]
pub struct Target<'a> {
    #[allow(dead_code)]
    pixels: &'a mut [u8],
    #[allow(dead_code)]
    width: u32,
    #[allow(dead_code)]
    height: u32,
    #[allow(dead_code)]
    stride: usize,
}

#[cfg(not(feature = "cpu-boot"))]
impl<'a> Target<'a> {
    /// Tightly packed rows (`width * 4` bytes), as a top-down 32-bit DIB section lays them out.
    pub fn new(pixels: &'a mut [u8], width: u32, height: u32) -> Self {
        Target { pixels, width, height, stride: (width as usize).saturating_mul(4) }
    }

    /// Rows `stride` bytes apart.
    pub fn with_stride(pixels: &'a mut [u8], width: u32, height: u32, stride: usize) -> Self {
        Target { pixels, width, height, stride }
    }
}

/// How a `paint` went: each stage's time and what it drew.
#[cfg(not(feature = "cpu-boot"))]
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub threads: usize,
    /// Binning instances into tiles, on the calling thread.
    pub bin_ns: u64,
    /// Painting every tile, all threads, wall clock.
    pub raster_ns: u64,
    pub total_ns: u64,
    pub tiles: usize,
    /// Instance-tile pairs painted, and those a later opaque instance covering the whole tile
    /// made unnecessary.
    pub binned: usize,
    pub culled: usize,
    /// Tiles cleared to the clear colour (the rest begin under an opaque instance).
    pub cleared: usize,
    /// Pixels written by each path: constant spans, per-pixel shading, glyph texels.
    pub span_px: u64,
    pub shaded_px: u64,
    pub glyph_px: u64,
    /// The longest one tile took: no thread count paints faster.
    pub slowest_tile_ns: u64,
    /// Taking backdrop blurs, on the calling thread between phases.
    pub blur_ns: u64,
    /// Isolated scratch-tile layers (`Show::Render`) planned for this frame.
    pub isolated_layers: usize,
    /// Single-leaf circular cutout scopes evaluated inline (`Show::InlineCutout`).
    pub inline_cutout_layers: usize,
}
