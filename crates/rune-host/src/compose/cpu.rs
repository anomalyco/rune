//! CPU-side compositor frame views ([`CpuFrame`], [`CpuPaintFrame`]) for compositors and
//! [`EffectRegistry`](super::EffectRegistry) painters that opt into [`Compositor::supports_cpu`](super::Compositor::supports_cpu).

#![forbid(unsafe_code)]

use super::{EffectSlot, effect_slots_in};
use crate::render::Instance;
use crate::render::cpu_boot::{
    CpuEffectHook, CpuEffectTarget, CpuPainter, CpuPixelFormat, NeedsGpu, Painted, Scene, Target,
};
use crate::runtime::{Runtime, RuntimeCore};

/// One CPU-rendered frame handed to [`Compositor::render_cpu`](super::Compositor::render_cpu).
///
/// Mirrors [`Frame`](super::Frame) for software-rendered windows, web 2D canvases, and headless
/// `CpuFirst::Only` runs: call [`Self::draw_ui_with`] to paint Rune's UI while invoking a
/// [`CpuEffectHook`] at each visible `El::effect` slot in painter order (with
/// [`CpuEffectSite::backdrop`](crate::render::cpu_boot::CpuEffectSite::backdrop) populated when
/// `El::effect_backdrop(true)` is set).
pub struct CpuFrame<'a, S: 'static> {
    /// Target size in device pixels.
    pub size: (u32, u32),
    /// Real seconds since the previous frame (`0.0` on the first).
    pub dt: f64,
    /// CPU milliseconds `Runtime::frame` took this frame.
    pub update_ms: f64,
    /// Instances, marks, clock, pointer, element rects, and app state.
    pub rt: &'a mut Runtime<S>,
    painter: &'a mut CpuPainter,
    pixels: &'a mut [u8],
    stride: usize,
    lcd: bool,
    degraded: bool,
    effects_unchanged: bool,
    target_mutated: bool,
    result: Option<Result<Painted, NeedsGpu>>,
}

impl<'a, S: 'static> CpuFrame<'a, S> {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn new(
        painter: &'a mut CpuPainter,
        pixels: &'a mut [u8],
        size: (u32, u32),
        stride: usize,
        lcd: bool,
        degraded: bool,
        dt: f64,
        update_ms: f64,
        rt: &'a mut Runtime<S>,
    ) -> Self {
        Self {
            size,
            dt,
            update_ms,
            rt,
            painter,
            pixels,
            stride,
            lcd,
            degraded,
            effects_unchanged: false,
            target_mutated: false,
            result: None,
        }
    }

    #[doc(hidden)] pub fn finish(self) -> Result<Painted, NeedsGpu> {
        let full_rects = || {
            if self.size.0 > 0 && self.size.1 > 0 {
                vec![[0, 0, self.size.0, self.size.1]]
            } else {
                Vec::new()
            }
        };
        if let Some(res) = self.result {
            if !self.target_mutated {
                return res;
            }
            // Direct pixel mutations via `target_mut()` happened outside `CpuPainter`: invalidate
            // retained tile hashes and widen reported damage to the full frame.
            self.painter.forget();
            return res.map(|mut painted| {
                painted.rects = full_rects();
                painted.scrolled = None;
                if self.size.0 > 0 && self.size.1 > 0 {
                    painted.dirty_tiles = painted.tiles.max(1);
                }
                painted
            });
        }
        // Custom direct draw without `draw_ui`/`draw_ui_with`: invalidate retained tile hashes
        // and present the whole frame conservatively.
        self.painter.forget();
        Ok(Painted {
            rects: full_rects(),
            size: self.size,
            stride: self.stride,
            ..Painted::default()
        })
    }

    /// Key of the window rendering this frame.
    #[inline]
    pub fn window_key(&self) -> Option<&str> {
        self.rt.window_key()
    }

    /// Pixel format of the backing CPU framebuffer (`CpuPixelFormat::Bgra8Premul`).
    #[inline]
    pub const fn format(&self) -> CpuPixelFormat {
        CpuPixelFormat::Bgra8Premul
    }

    /// Row stride in bytes of the backing CPU framebuffer.
    #[inline]
    pub const fn stride(&self) -> usize {
        self.stride
    }

    /// Whether the frame blends in sRGB encoding (`App::srgb_blend`).
    #[inline]
    pub fn srgb_blend(&self) -> bool {
        self.rt.srgb_blend()
    }

    /// Packed explicit scroll-fade stops for this frame.
    #[inline]
    pub fn fade_stops(&self) -> [f32; 2] {
        self.rt.fade_stops()
    }

    /// Window clear colour for this frame's target size.
    #[inline]
    pub fn clear_color(&self) -> [f32; 4] {
        self.rt
            .core()
            .clear_color_for([self.size.0 as f32, self.size.1 as f32])
    }

    /// Iterates every `El::effect` slot in this frame's laid-out instances, in painter order.
    #[inline]
    pub fn effect_slots(&self) -> impl Iterator<Item = EffectSlot<'_>> {
        self.rt.effect_slots()
    }

    /// Finds the first `El::effect` slot tagged `mark`, in painter order.
    #[inline]
    pub fn effect_slot(&self, mark: u32) -> Option<EffectSlot<'_>> {
        self.rt.effect_slot(mark)
    }

    /// Hints that every active CPU effect slot produces identical pixels to the previous frame
    /// when its inputs and backdrop are unchanged, enabling 0-tile idle fast paths.
    #[inline]
    pub fn effects_unchanged(&mut self) {
        self.effects_unchanged = true;
    }

    /// Schedules one follow-up frame without keeping `Compositor::animating` true.
    #[inline]
    pub fn request_redraw(&mut self) {
        self.rt.core_mut().frame.request_compositor_redraw();
    }

    /// Mutable full-target pixel view for custom CPU drawing outside `draw_ui_with`.
    ///
    /// Invalidates retained tile hashes and expands reported frame damage to the full frame so
    /// direct writes outside `CpuPainter` are always presented cleanly.
    #[inline]
    pub fn target_mut(&mut self) -> CpuEffectTarget<'_> {
        self.target_mutated = true;
        CpuEffectTarget::new(self.pixels, self.stride, [0, 0, self.size.0, self.size.1])
    }

    /// Projects this typed frame into a state-free [`CpuPaintFrame`] so a non-generic
    /// [`EffectCompositor`](super::EffectCompositor) can render into it without monomorphizing `S`.
    #[inline]
    pub fn paint_frame(&mut self) -> CpuPaintFrame<'_> {
        CpuPaintFrame {
            size: self.size,
            dt: self.dt,
            update_ms: self.update_ms,
            core: self.rt.core_mut(),
            painter: self.painter,
            pixels: self.pixels,
            stride: self.stride,
            lcd: self.lcd,
            degraded: self.degraded,
            effects_unchanged: &mut self.effects_unchanged,
            target_mutated: &mut self.target_mutated,
            result: &mut self.result,
        }
    }

    /// Paints Rune's default UI pass on the CPU with no effect hook.
    #[inline]
    pub fn draw_ui(&mut self) -> Result<Painted, NeedsGpu> {
        let mut pf = self.paint_frame();
        pf.draw_ui()
    }

    /// Paints Rune's UI on the CPU, calling `hook` at each visible `El::effect` slot in painter
    /// order (with `site.backdrop` populated when `El::effect_backdrop(true)` is set).
    #[inline]
    pub fn draw_ui_with(&mut self, hook: &mut CpuEffectHook<'_>) -> Result<Painted, NeedsGpu> {
        let mut pf = self.paint_frame();
        pf.draw_ui_with(hook)
    }
}

/// State-free projection of [`CpuFrame<'a, S>`](CpuFrame) handed to
/// [`EffectCompositor::render_cpu`](super::EffectCompositor::render_cpu) and
/// [`EffectPainter::prepare_cpu`](super::EffectPainter::prepare_cpu).
pub struct CpuPaintFrame<'a> {
    /// Target size in device pixels.
    pub size: (u32, u32),
    /// Real seconds since the previous frame (`0.0` on the first).
    pub dt: f64,
    /// CPU milliseconds `Runtime::frame` took this frame.
    pub update_ms: f64,
    core: &'a mut RuntimeCore,
    painter: &'a mut CpuPainter,
    pixels: &'a mut [u8],
    stride: usize,
    lcd: bool,
    degraded: bool,
    effects_unchanged: &'a mut bool,
    target_mutated: &'a mut bool,
    result: &'a mut Option<Result<Painted, NeedsGpu>>,
}

impl CpuPaintFrame<'_> {
    /// Key of the window rendering this frame.
    #[inline]
    pub fn window_key(&self) -> Option<&str> {
        self.core.window_key()
    }

    /// Pixel format of the backing CPU framebuffer (`CpuPixelFormat::Bgra8Premul`).
    #[inline]
    pub const fn format(&self) -> CpuPixelFormat {
        CpuPixelFormat::Bgra8Premul
    }

    /// Row stride in bytes of the backing CPU framebuffer.
    #[inline]
    pub const fn stride(&self) -> usize {
        self.stride
    }

    /// Whether the frame blends in sRGB encoding (`App::srgb_blend`).
    #[inline]
    pub fn srgb_blend(&self) -> bool {
        self.core.srgb_blend()
    }

    /// Packed explicit scroll-fade stops for this frame.
    #[inline]
    pub fn fade_stops(&self) -> [f32; 2] {
        self.core.fade_stops()
    }

    /// Window clear colour for this frame's target size.
    #[inline]
    pub fn clear_color(&self) -> [f32; 4] {
        self.core
            .clear_color_for([self.size.0 as f32, self.size.1 as f32])
    }

    /// Animation time in seconds (scaled by `Cx::time_scale`).
    #[inline]
    pub fn t(&self) -> f64 {
        self.core.t
    }

    /// Unscaled seconds elapsed since the first frame.
    #[inline]
    pub fn clock(&self) -> f64 {
        self.core.clock
    }

    /// Logical viewport size in view points.
    #[inline]
    pub fn viewport(&self) -> (f32, f32) {
        self.core.viewport
    }

    /// Device pixels per logical view point.
    #[inline]
    pub fn scale(&self) -> f32 {
        self.core.env.scale
    }

    /// Whether the active view environment is dark mode.
    #[inline]
    pub fn dark(&self) -> bool {
        self.core.env.system_dark
    }

    /// Current pointer position in logical view points, if inside the viewport.
    #[inline]
    pub fn pointer(&self) -> Option<(f32, f32)> {
        self.core.pointer()
    }

    /// Laid-out primitive instances emitted for the current frame.
    #[inline]
    pub fn instances(&self) -> &[Instance] {
        self.core.instances()
    }

    /// Per-instance `El::mark` values aligned with [`Self::instances`].
    #[inline]
    pub fn marks(&self) -> &[u32] {
        self.core.marks()
    }

    /// Iterates every `El::effect` slot in this frame's laid-out instances, in painter order.
    #[inline]
    pub fn effect_slots(&self) -> impl Iterator<Item = EffectSlot<'_>> {
        effect_slots_in(self.core.instances())
    }

    /// Finds the first `El::effect` slot tagged `mark`, in painter order.
    #[inline]
    pub fn effect_slot(&self, mark: u32) -> Option<EffectSlot<'_>> {
        super::find_effect_slot(self.core.instances(), mark)
    }

    /// Hints that every active CPU effect slot produces identical pixels to the previous frame.
    #[inline]
    pub fn effects_unchanged(&mut self) {
        *self.effects_unchanged = true;
    }

    /// Schedules one follow-up frame without keeping `EffectCompositor::animating` true.
    #[inline]
    pub fn request_redraw(&mut self) {
        self.core.frame.request_compositor_redraw();
    }

    /// Mutable full-target pixel view for custom CPU drawing outside `draw_ui_with`.
    ///
    /// Invalidates retained tile hashes and expands reported frame damage to the full frame so
    /// direct writes outside `CpuPainter` are always presented cleanly.
    #[inline]
    pub fn target_mut(&mut self) -> CpuEffectTarget<'_> {
        *self.target_mutated = true;
        CpuEffectTarget::new(self.pixels, self.stride, [0, 0, self.size.0, self.size.1])
    }

    /// Paints Rune's default UI pass on the CPU with no effect hook.
    pub fn draw_ui(&mut self) -> Result<Painted, NeedsGpu> {
        if *self.target_mutated {
            self.painter.forget();
        }
        if self.core.text.atlas.has_pending_fills() {
            self.painter.fill_masks(&mut self.core.text.atlas);
        }
        let scene = build_cpu_scene(
            self.core,
            self.size,
            self.lcd,
            self.degraded,
            *self.effects_unchanged,
            false,
        );
        let mut target = Target::with_stride(self.pixels, self.size.0, self.size.1, self.stride);
        let res = self.painter.paint(&scene, &mut target);
        *self.result = Some(res.clone());
        res
    }

    /// Paints Rune's UI on the CPU, invoking `hook` at each visible `El::effect` slot in painter
    /// order (with `site.backdrop` populated when `El::effect_backdrop(true)` is set).
    pub fn draw_ui_with(&mut self, hook: &mut CpuEffectHook<'_>) -> Result<Painted, NeedsGpu> {
        if *self.target_mutated {
            self.painter.forget();
        }
        if self.core.text.atlas.has_pending_fills() {
            self.painter.fill_masks(&mut self.core.text.atlas);
        }
        let scene = build_cpu_scene(
            self.core,
            self.size,
            self.lcd,
            self.degraded,
            *self.effects_unchanged,
            true,
        );
        let mut target = Target::with_stride(self.pixels, self.size.0, self.size.1, self.stride);
        let res = self.painter.paint_with(&scene, &mut target, hook);
        *self.result = Some(res.clone());
        res
    }
}

fn build_cpu_scene(
    core: &RuntimeCore,
    size: (u32, u32),
    lcd: bool,
    degraded: bool,
    effects_unchanged: bool,
    has_compositor: bool,
) -> Scene<'_> {
    let clear = core.clear_color_for([size.0 as f32, size.1 as f32]);
    let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, size, clear)
        .lcd(lcd)
        .srgb_blend(core.srgb_blend())
        .dither(core.dither())
        .fade_stops(core.fade_stops())
        .backdrop_filters(core.backdrop_filters())
        .layer_render_effects(core.layer_render_effects())
        .effect_backdrops(core.effect_backdrops())
        .native_surfaces(!core.surfaces.is_empty())
        .compositor(has_compositor)
        .effects_unchanged(effects_unchanged)
        .font_smoothing(core.font_smoothing());
    let spatial_nodes = core.spatial_nodes();
    if !spatial_nodes.is_empty() { scene = scene.spatial_nodes(spatial_nodes); }
    if degraded {
        scene = scene.degraded(true);
    }
    scene
}