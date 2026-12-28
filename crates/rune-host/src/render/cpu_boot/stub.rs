//! Zero-overhead API-compatible stubs for `render::cpu_boot` when the `cpu-boot` feature is
//! disabled. Keeps every public and internal signature compiling across all targets and feature
//! matrices while omitting the software rasterizer from the build.

use rune_core::HashMap;
use std::marker::PhantomData;
use std::path::PathBuf;

use super::{NeedsGpu, Report, Target};
use rune_image::pixels::ImageAtlas;
use rune_paint::{BackdropFilterDraw, EffectBackdropDraw, Instance, LayerRenderEffectDraw, SpatialNode, SubtreeCapture};
use rune_text::{Atlas, FontSmoothing};

const CPU_BOOT_DISABLED: &str =
    "CPU renderer is disabled (enable the `cpu-boot` feature on `rune`)";

/// What the GPU's frame changed: pixels compared, pixels with any channel different, pixels with
/// a channel more than 2 apart, and the largest channel difference.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Drift {
    pub pixels: u64,
    pub differ: u64,
    pub over_two: u64,
    pub max: u8,
}

/// A frame's pixels in BGRA or RGBA order.
#[derive(Clone, Copy)]
pub struct Pixels<'a> {
    _marker: PhantomData<&'a [u8]>,
}

impl<'a> Pixels<'a> {
    pub fn bgra(_data: &'a [u8], _width: u32, _height: u32, _stride: usize) -> Self {
        Pixels {
            _marker: PhantomData,
        }
    }

    pub fn rgba(_data: &'a [u8], _width: u32, _height: u32, _stride: usize) -> Self {
        Pixels {
            _marker: PhantomData,
        }
    }
}

/// Whether the hand-over should measure its drift (`false` when `cpu-boot` is disabled).
pub fn drift_wanted() -> bool {
    false
}

/// No-op drift comparison when `cpu-boot` is disabled.
pub fn drift(_cpu: Pixels<'_>, _gpu: Pixels<'_>) -> Drift {
    Drift::default()
}

/// The drift the last hand-over measured (`None` when `cpu-boot` is disabled).
pub fn last_drift() -> Option<Drift> {
    None
}

/// How a `fill_masks` went.
#[derive(Clone, Debug, Default)]
pub struct FillReport {
    pub threads: usize,
    pub masks: usize,
    pub texels: u64,
    pub cover_ns: u64,
    pub copy_ns: u64,
}

/// No-op when `cpu-boot` is disabled.
pub fn attach_text(_atlas: &mut Atlas) {}

/// No-op when `cpu-boot` is disabled.
pub fn fill_masks(_atlas: &mut Atlas, _threads: usize) -> FillReport {
    FillReport::default()
}

/// One validated self-copy on a retained surface: copy `width × height` pixels from `(src_x, src_y)`
/// to `(dst_x, dst_y)`. Both source and destination rectangles lie strictly within target bounds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct ScrollBlit {
    pub src_x: u32,
    pub src_y: u32,
    pub dst_x: u32,
    pub dst_y: u32,
    pub width: u32,
    pub height: u32,
}

#[allow(dead_code)]
impl ScrollBlit {
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn src_rect(self) -> [u32; 4] {
        [
            self.src_x,
            self.src_y,
            self.src_x + self.width,
            self.src_y + self.height,
        ]
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub const fn dst_rect(self) -> [u32; 4] {
        [
            self.dst_x,
            self.dst_y,
            self.dst_x + self.width,
            self.dst_y + self.height,
        ]
    }

    #[doc(hidden)] pub const fn is_valid_for(self, size: (u32, u32)) -> bool {
        match (
            self.src_x.checked_add(self.width),
            self.src_y.checked_add(self.height),
            self.dst_x.checked_add(self.width),
            self.dst_y.checked_add(self.height),
        ) {
            (Some(src_x1), Some(src_y1), Some(dst_x1), Some(dst_y1)) => {
                self.width > 0
                    && self.height > 0
                    && (self.src_x != self.dst_x || self.src_y != self.dst_y)
                    && src_x1 <= size.0
                    && src_y1 <= size.1
                    && dst_x1 <= size.0
                    && dst_y1 <= size.1
            }
            _ => false,
        }
    }
}

/// How a host with a retained surface updates it from a painted frame.
#[allow(dead_code)]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct UploadPlan<'a> {
    pub blit: Option<ScrollBlit>,
    pub uploads: &'a [[u32; 4]],
    pub present_rects: &'a [[u32; 4]],
}

/// Pixel memory layout of [`CpuBackdrop`] and [`CpuEffectTarget`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CpuPixelFormat {
    Bgra8Premul,
}

/// Immutable backdrop snapshot view stub when `cpu-boot` is disabled.
#[derive(Clone, Copy, Debug)]
pub struct CpuBackdrop<'a> {
    _marker: PhantomData<&'a [u8]>,
}

#[allow(dead_code)]
impl<'a> CpuBackdrop<'a> {
    pub const fn format(&self) -> CpuPixelFormat { CpuPixelFormat::Bgra8Premul }
    pub const fn rect(&self) -> [u32; 4] { [0; 4] }
    pub const fn width(&self) -> u32 { 0 }
    pub const fn height(&self) -> u32 { 0 }
    pub const fn stride(&self) -> usize { 0 }
    pub const fn pixels(&self) -> &'a [u8] { &[] }
    pub fn row(&self, _y: u32) -> Option<&'a [u8]> { None }
    pub fn get_bgra(&self, _x: u32, _y: u32) -> Option<[u8; 4]> { None }
    pub fn get_premul_rgba(&self, _x: u32, _y: u32) -> Option<[f32; 4]> { None }
    pub fn sample_bgra_clamped(&self, _x: i32, _y: i32) -> [u8; 4] { [0; 4] }
    pub fn sample_premul_rgba_clamped(&self, _x: i32, _y: i32) -> [f32; 4] { [0.0; 4] }
}

/// Mutable destination view stub when `cpu-boot` is disabled.
pub struct CpuEffectTarget<'a> {
    _marker: PhantomData<&'a mut [u8]>,
}

#[allow(dead_code)]
impl<'a> CpuEffectTarget<'a> {
    #[doc(hidden)] pub fn new(_pixels: &'a mut [u8], _stride: usize, _scissor: [u32; 4]) -> Self {
        Self { _marker: PhantomData }
    }
    pub const fn format(&self) -> CpuPixelFormat { CpuPixelFormat::Bgra8Premul }
    pub const fn scissor(&self) -> [u32; 4] { [0; 4] }
    pub const fn stride(&self) -> usize { 0 }
    pub fn row_mut(&mut self, _y: u32) -> Option<&mut [u8]> { None }
    pub fn get_bgra(&self, _x: u32, _y: u32) -> Option<[u8; 4]> { None }
    pub fn write_bgra(&mut self, _x: u32, _y: u32, _bgra: [u8; 4]) -> bool { false }
    pub fn write_premul_rgba(&mut self, _x: u32, _y: u32, _rgba: [f32; 4]) -> bool { false }
    pub fn blend_over_rgba(&mut self, _x: u32, _y: u32, _rgba: [f32; 4]) -> bool { false }
    pub fn blend_mode_rgba(&mut self, _x: u32, _y: u32, _rgba: [f32; 4], _mode: rune_core::BlendMode) -> bool { false }
}

/// CPU effect site stub when `cpu-boot` is disabled.
pub struct CpuEffectSite<'a> {
    pub index: u32,
    pub instance: &'a Instance,
    pub mark: u32,
    pub data: [f32; 4],
    pub scale: f32,
    pub opacity: f32,
    pub slant: f32,
    pub format: CpuPixelFormat,
    pub origin: [f32; 2],
    pub size: [u32; 2],
    pub scissor: [u32; 4],
    pub in_layer: bool,
    pub srgb_blend: bool,
    pub fade_stops: [f32; 2],
    pub backdrop: Option<CpuBackdrop<'a>>,
    pub target: CpuEffectTarget<'a>,
}

#[allow(dead_code)]
impl CpuEffectSite<'_> {
    pub fn clip_alpha(&self, _p: [f32; 2]) -> f32 { 0.0 }
    pub fn box_coverage(&self, _p: [f32; 2]) -> f32 { 0.0 }
    pub fn paint_fallback(&mut self) -> bool { false }
}

/// CPU effect hook callback type stub when `cpu-boot` is disabled.
pub type CpuEffectHook<'h> = dyn FnMut(&mut CpuEffectSite<'_>) + 'h;
/// An image atlas page stub when `cpu-boot` is disabled.
#[derive(Clone, Default)]
pub struct Image<'a> {
    _marker: PhantomData<&'a [u8]>,
}

/// One frame's draw data stub when `cpu-boot` is disabled.
pub struct Scene<'a> {
    _marker: PhantomData<&'a [Instance]>,
}

#[allow(dead_code)]
impl<'a> Scene<'a> {
    pub fn new(
        _instances: &'a [Instance],
        _atlas: &'a Atlas,
        _images: &'a ImageAtlas,
        _size: (u32, u32),
        _clear: [f32; 4],
    ) -> Self {
        Scene {
            _marker: PhantomData,
        }
    }

    pub fn fade_stops(self, _stops: [f32; 2]) -> Self {
        self
    }

    pub fn backdrop_filters(self, _filters: &'a [BackdropFilterDraw]) -> Self {
        self
    }

    pub fn layer_render_effects(self, _effects: &'a [LayerRenderEffectDraw]) -> Self {
        self
    }

    pub fn effect_backdrops(self, _draws: &'a [EffectBackdropDraw]) -> Self {
        self
    }

    pub fn effects_unchanged(self, _unchanged: bool) -> Self {
        self
    }

    pub fn srgb_blend(self, _on: bool) -> Self {
        self
    }

    pub fn native_surfaces(self, _any: bool) -> Self {
        self
    }

    pub fn compositor(self, _has: bool) -> Self {
        self
    }

    pub fn lcd(self, _on: bool) -> Self {
        self
    }

    #[doc(hidden)]
    pub fn degraded(self, _allow: bool) -> Self {
        self
    }

    /// Enables or disables element-local TPDF dithering for gradients and soft shadows (on by default).
    pub fn dither(self, _on: bool) -> Self {
        self
    }

    pub fn font_smoothing(self, _mode: FontSmoothing) -> Self {
        self
    }

    #[doc(hidden)]
    pub fn spatial_nodes(self, _nodes: &'a [SpatialNode]) -> Self {
        self
    }

    #[doc(hidden)]
    pub fn with_outlines(self, _outlines: &'a rune_text::outline::OutlineStore) -> Self {
        self
    }

    pub fn needs_gpu(&self) -> Option<NeedsGpu> {
        Some(NeedsGpu::Target)
    }

    #[doc(hidden)] pub fn needs_gpu_cause(&self) -> Option<(NeedsGpu, Option<usize>)> {
        Some((NeedsGpu::Target, None))
    }

    #[doc(hidden)] pub fn hard_needs_gpu_cause(&self) -> Option<(NeedsGpu, Option<usize>)> {
        Some((NeedsGpu::Target, None))
    }

    #[doc(hidden)] pub fn blocking_needs_gpu_cause(&self) -> Option<(NeedsGpu, Option<usize>)> {
        Some((NeedsGpu::Target, None))
    }
}

/// Always reports [`NeedsGpu::Target`] when `cpu-boot` is disabled.
pub fn paint(
    _scene: &Scene<'_>,
    _target: &mut Target<'_>,
    _threads: usize,
) -> Result<Report, NeedsGpu> {
    Err(NeedsGpu::Target)
}

pub fn paint_with(
    _scene: &Scene<'_>,
    _target: &mut Target<'_>,
    _threads: usize,
    _hook: &mut CpuEffectHook<'_>,
) -> Result<Report, NeedsGpu> {
    Err(NeedsGpu::Target)
}

/// What a frame painted.
#[derive(Clone, Debug, Default)]
pub struct Painted {
    pub report: Report,
    pub dirty_tiles: usize,
    pub tiles: usize,
    pub rects: Vec<[u32; 4]>,
    pub scrolled: Option<([u32; 4], (i32, i32))>,
    pub hash_ns: u64,
    pub plan_ns: u64,
    pub move_ns: u64,
    #[allow(dead_code)]
    #[doc(hidden)] pub generation: u64,
    #[allow(dead_code)]
    #[doc(hidden)] pub size: (u32, u32),
    #[allow(dead_code)]
    #[doc(hidden)] pub stride: usize,
}

/// Snapshot of CPU layer-cache activity for tests when `cpu-boot` is disabled.
#[cfg(any(test, feature = "test-hooks"))]
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct LayerCacheStats {
    pub entries: usize,
    pub bytes: u64,
    pub hits: u64,
    pub misses: u64,
    pub rasterized_primitives: u64,
    pub evictions: u64,
}

/// Zero-sized painter stub when `cpu-boot` is disabled.
pub struct CpuPainter;

#[allow(dead_code)]
impl CpuPainter {
    pub fn new(_threads: usize) -> CpuPainter {
        CpuPainter
    }

    #[doc(hidden)] pub fn capture_prepared_subtree(
        &mut self,
        _capture: &SubtreeCapture<FontSmoothing>,
        _key: &str,
        _atlas: &mut Atlas,
        _images: &ImageAtlas,
    ) -> Result<rune_image::Pixels, String> {
        Err(CPU_BOOT_DISABLED.to_owned())
    }

    pub fn forget(&mut self) {}

    #[doc(hidden)] pub fn has_retained_size(&self, _size: (u32, u32)) -> bool {
        false
    }

    #[doc(hidden)] pub fn sync_resident_caches(&self, _out: &mut HashMap<u64, u64>) {}

    #[doc(hidden)] pub fn trim_unused(&mut self, _resident: &mut HashMap<u64, u64>) {}

    #[doc(hidden)] pub fn give_back(&mut self, _all: bool, _resident: &mut HashMap<u64, u64>) -> bool {
        false
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn set_cache_budget(&mut self, _bytes: u64) {}

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn layer_cache_stats(&self) -> LayerCacheStats {
        LayerCacheStats::default()
    }

    pub fn fill_masks(&self, _atlas: &mut Atlas) -> FillReport {
        FillReport::default()
    }

    #[doc(hidden)] pub fn upload_plan_for<'a>(
        &'a self,
        painted: &'a Painted,
        _size: (u32, u32),
        _stride: usize,
    ) -> UploadPlan<'a> {
        UploadPlan {
            blit: None,
            uploads: &painted.rects,
            present_rects: &painted.rects,
        }
    }

    #[doc(hidden)] pub fn upload_plan<'a>(
        &'a self,
        painted: &'a Painted,
        size: (u32, u32),
    ) -> UploadPlan<'a> {
        self.upload_plan_for(painted, size, painted.stride)
    }

    pub fn paint(
        &mut self,
        _scene: &Scene<'_>,
        _target: &mut Target<'_>,
    ) -> Result<Painted, NeedsGpu> {
        Err(NeedsGpu::Target)
    }

    pub fn paint_with(
        &mut self,
        _scene: &Scene<'_>,
        _target: &mut Target<'_>,
        _hook: &mut CpuEffectHook<'_>,
    ) -> Result<Painted, NeedsGpu> {
        Err(NeedsGpu::Target)
    }
}

/// Stub for isolated CPU subtree capture when `cpu-boot` is disabled.
#[doc(hidden)] pub mod subtree {
    use super::CPU_BOOT_DISABLED;
    use rune_image::pixels::ImageAtlas;
    use rune_paint::SubtreeCapture;
    use rune_text::{Atlas, FontSmoothing};

    #[doc(hidden)] pub fn paint_prepared_subtree_pixels(
        _capture: &SubtreeCapture<FontSmoothing>,
        _key: &str,
        _atlas: &mut Atlas,
        _images: &ImageAtlas,
        _pool: Option<&()>,
    ) -> Result<rune_image::Pixels, String> {
        Err(CPU_BOOT_DISABLED.to_owned())
    }
}

/// Stub for `--cpu-boot` headless comparison tool when `cpu-boot` is disabled.
#[doc(hidden)] pub mod tool {
    use super::PathBuf;
    use crate::runtime::RuntimeCore;

    #[allow(dead_code)]
    #[doc(hidden)] pub struct Tool;

    #[allow(dead_code)]
    impl Tool {
        #[doc(hidden)] pub fn new(_dir: PathBuf, _threads: usize, _vendor: u32) -> Tool {
            Tool
        }

        #[doc(hidden)] pub fn frame(
            &mut self,
            _rt: &mut RuntimeCore,
            _size: (u32, u32),
            _k: usize,
            _update_ns: u64,
            _snap: bool,
        ) {
        }

        #[doc(hidden)] pub fn gpu(&mut self, _rgba: &[u8], _size: (u32, u32)) {}
    }
}

/// Stub for `cpu_boot::record` when `cpu-boot` is disabled.
#[doc(hidden)]
pub mod record {
    use std::marker::PhantomData;

    use super::Scene;
    use rune_paint::Instance;

    pub struct Recording;

    pub fn encode(_scene: &Scene<'_>) -> Vec<u8> {
        Vec::new()
    }

    impl Recording {
        pub fn decode(_bytes: &[u8]) -> Option<Recording> {
            None
        }

        pub fn scene(&self) -> Scene<'_> {
            Scene {
                _marker: PhantomData,
            }
        }

        pub fn instances(&self) -> &[Instance] {
            &[]
        }

        pub fn size(&self) -> (u32, u32) {
            (0, 0)
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[allow(dead_code)]
#[doc(hidden)] pub mod bin {
    use rune_paint::Instance;

    #[doc(hidden)] pub struct Layer {
        pub bounds: [i32; 4],
    }

    #[doc(hidden)] pub fn pixel_bounds(i: &Instance, w: i32, h: i32) -> [i32; 4] {
        i.pixel_bounds(w, h)
    }

    #[doc(hidden)] pub fn plan_layers(
        _instances: &[Instance],
        _viewport: (u32, u32),
    ) -> (Vec<Layer>, rune_core::fx::FxHashMap<u32, u32>) {
        (Vec::new(), rune_core::fx::FxHashMap::default())
    }
}
