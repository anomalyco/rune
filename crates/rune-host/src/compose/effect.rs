//! Non-generic, state-free GPU compositor and effect registry entries for lazily loaded GPU
//! effect modules (`rune-fx`, `rune-light`, and custom wgpu passes).
//!
//! [`Compositor`](super::Compositor) is generic over the app state type `S`, which ties every
//! compositor implementation to the app's concrete `S` at compile time. [`PaintFrame`],
//! [`EffectCompositor`], [`EffectRegistry`], and [`StatelessCompositor`] project every GPU and
//! paint buffer off `RuntimeCore` without `S`, so a split chunk or dynamic module can expose a
//! plain non-generic entry point (`fn() -> Box<dyn EffectCompositor>` or
//! `fn(&mut EffectRegistry)`) and attach to any [`crate::App<S>`] or forward from any
//! [`Compositor<S>`](super::Compositor).

#![forbid(unsafe_code)]

use std::collections::HashMap;

use super::paint::{AtlasPrepareBefore, draw_default_ui};
use super::{
    CacheTrim, Compositor, CpuEffectSite, CpuFrame, CpuPaintFrame, DeviceKey, EffectSlot, Frame,
    GpuHandle, PaintBuffers, ScaledPaint, effect_slots_in,
};
use crate::frame::stage::{FrameStage, StageGuard};
use crate::render::{EffectBackdropHook, EffectSite, Instance, Renderer};
use crate::runtime::RuntimeCore;

/// State-free projection of [`Frame<'a, S>`](Frame) exposing every GPU, renderer, atlas,
/// instance, and effect-slot operation without depending on the app state type `S`.
///
/// Obtain one inside a generic [`Compositor::render`] via [`Frame::paint_frame`], or receive it
/// directly inside [`EffectCompositor::render`].
pub struct PaintFrame<'a> {
    pub device: &'a rune_gpu::Device,
    pub queue: &'a rune_gpu::Queue,
    pub encoder: &'a mut rune_gpu::CommandEncoder,
    /// The window surface or the offscreen target.
    pub target: &'a rune_gpu::TextureView,
    pub format: rune_gpu::TextureFormat,
    /// Target size in device pixels.
    pub size: (u32, u32),
    /// Real seconds since the previous frame (0 on the first).
    pub dt: f64,
    /// CPU milliseconds `Runtime::frame` took this frame.
    pub update_ms: f64,
    /// Rune's own UI renderer.
    pub ui: &'a mut Renderer,
    #[doc(hidden)] pub core: &'a mut RuntimeCore,
}

impl PaintFrame<'_> {
    /// Key of the window rendering this frame.
    #[inline]
    pub fn window_key(&self) -> Option<&str> {
        self.core.window_key()
    }

    /// Key identifying this frame's GPU device (changes whenever the device is recreated).
    #[inline]
    pub fn device_key(&self) -> DeviceKey {
        self.ui.device_key()
    }

    /// Handle to this frame's device and queue for off-frame worker uploads.
    #[inline]
    pub fn gpu_handle(&self) -> Option<GpuHandle> {
        self.ui.gpu_handle()
    }

    /// The `wgpu::Instance` that created this frame's device, when owned by a Rune host.
    #[inline]
    pub fn instance(&self) -> Option<&rune_gpu::Instance> {
        self.ui.gpu_instance()
    }

    /// The `wgpu::Adapter` that created this frame's device, when owned by a Rune host.
    #[inline]
    pub fn adapter(&self) -> Option<&rune_gpu::Adapter> {
        self.ui.gpu_adapter()
    }

    /// Re-installs Rune's device-lost and uncaptured-error callbacks on `self.device`.
    #[inline]
    pub fn restore_device_callbacks(&self) {
        self.ui.restore_device_callbacks(self.device);
    }

    /// Active per-device Vulkan `wgpu::PipelineCache`.
    #[inline]
    pub fn pipeline_cache(&self) -> Option<rune_gpu::PipelineCache> {
        crate::render::wgpu_pipeline_cache(self.device)
    }

    /// Marks `self.device`'s persistent `wgpu::PipelineCache` dirty for async save.
    #[inline]
    pub fn note_pipeline_compiled(&self) {
        crate::render::note_pipeline_compiled(self.device);
    }

    /// True when the frame is sRGB-blended (`App::srgb_blend`).
    #[inline]
    pub fn srgb_blend(&self) -> bool {
        self.ui.srgb_blend()
    }

    /// Packed explicit scroll-fade stops for this frame.
    #[inline]
    pub fn fade_stops(&self) -> [f32; 2] {
        self.core.fade_stops()
    }

    /// Window clear colour in the target's linear/sRGB encoding.
    #[inline]
    pub fn clear_color(&self) -> [f32; 4] {
        self.core.clear_color()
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

    /// Finds the first `El::effect` slot in this frame tagged `mark`, in painter order.
    #[inline]
    pub fn effect_slot(&self, mark: u32) -> Option<EffectSlot<'_>> {
        super::find_effect_slot(self.core.instances(), mark)
    }

    /// Disjoint borrows of this frame's render buffers and atlases.
    #[inline]
    pub fn paint_buffers_mut(&mut self) -> PaintBuffers<'_> {
        self.core.paint_buffers_mut()
    }

    /// Stages `data` into `buffer` at `offset` through Rune's reused staging memory.
    #[inline]
    pub fn write_buffer(&mut self, buffer: &rune_gpu::Buffer, offset: u64, data: &[u8]) {
        self.ui
            .write_buffer(self.device, self.queue, self.encoder, buffer, offset, data);
    }

    /// Marks every effect slot unchanged since the previous frame (for `partial_frames`).
    #[inline]
    pub fn effects_unchanged(&mut self) {
        self.ui.effects_unchanged();
    }

    /// Schedules one follow-up frame without keeping [`EffectCompositor::animating`] true.
    #[inline]
    pub fn request_redraw(&mut self) {
        self.core.frame.request_compositor_redraw();
    }

    /// Syncs [`Self::fade_stops`] and uploads this frame's laid-out UI instances and glyph atlas
    /// into [`Self::ui`] via [`Renderer::prepare`].
    #[inline]
    pub fn prepare_ui(&mut self) {
        self.core.frame.clear_default_ui_prepared();
        let _upload = StageGuard::enter(FrameStage::Upload);
        self.ui.set_fade_stops(self.core.fade_stops());
        self.ui.set_dither(self.core.dither());
        self.ui.set_effect_backdrops(self.core.effect_backdrops());
        self.ui.set_spatial_nodes(self.core.spatial_nodes());
        let before = AtlasPrepareBefore::capture(self.core);
        let paint = self.core.paint_buffers_mut();
        self.ui
            .prepare(self.device, self.queue, paint.atlas, paint.instances, self.size);
        before.invalidate_if_evicted(self.core);
    }

    /// Uploads custom instance `lists` back to back into [`Self::ui`] via
    /// [`Renderer::prepare_lists`].
    #[inline]
    pub fn prepare_ui_lists(&mut self, lists: &[&[Instance]]) -> Vec<std::ops::Range<u32>> {
        self.core.frame.clear_default_ui_prepared();
        let _upload = StageGuard::enter(FrameStage::Upload);
        self.ui.set_fade_stops(self.core.fade_stops());
        self.ui.set_dither(self.core.dither());
        self.ui.set_effect_backdrops(&[]);
        self.ui.set_spatial_nodes(self.core.spatial_nodes());
        let before = AtlasPrepareBefore::capture(self.core);
        let paint = self.core.paint_buffers_mut();
        let out = self
            .ui
            .prepare_lists(self.device, self.queue, paint.atlas, lists, self.size);
        before.invalidate_if_evicted(self.core);
        out
    }

    /// Encodes Rune's default UI pass into [`Self::target`], cleared to [`Self::clear_color`].
    #[inline]
    pub fn draw_ui(&mut self) {
        let clear = self.core.clear_color();
        draw_default_ui(
            self.ui,
            self.device,
            self.queue,
            self.encoder,
            self.target,
            self.core,
            self.size,
            clear,
        );
    }

    /// Repaints the window's live UI into an isolated [`ScaledPaint`] at `scale`.
    pub fn paint_at_scale(&mut self, scale: f32) -> Result<ScaledPaint, String> {
        self.core.paint_at_scale(scale)
    }

    /// Repaints the window-point rectangle `rect` (`[x, y, width, height]`) into an isolated,
    /// origin-translated [`ScaledPaint`] at `scale`.
    pub fn paint_rect_at_scale(&mut self, rect: [f32; 4], scale: f32) -> Result<ScaledPaint, String> {
        self.core.paint_rect_at_scale(rect, scale)
    }

    /// Repaints the mounted element subtree named `key` into an isolated [`ScaledPaint`].
    pub fn paint_subtree_at_scale(&mut self, key: &str, scale: f32) -> Result<ScaledPaint, String> {
        self.core.paint_subtree_at_scale(key, scale)
    }

    /// Repaints the UI at `scale` and encodes it directly into `view`.
    pub fn draw_ui_at_scale(
        &mut self,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        scale: f32,
    ) -> Result<(u32, u32), String> {
        self.draw_ui_scaled(None, view, format, load, scale)
    }

    /// Repaints the window-point rectangle `rect` (`[x, y, width, height]`) at `scale` and
    /// encodes it directly into `view`.
    pub fn draw_ui_rect_at_scale(
        &mut self,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        rect: [f32; 4],
        scale: f32,
    ) -> Result<(u32, u32), String> {
        self.draw_ui_scaled(Some(rect), view, format, load, scale)
    }

    fn draw_ui_scaled(
        &mut self,
        rect: Option<[f32; 4]>,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        scale: f32,
    ) -> Result<(u32, u32), String> {
        let scaled = if let Some(mut buf) = self.core.paint.isolated_scaled_paint.take() {
            let res = match rect {
                Some(r) => self.core.paint_rect_at_scale_into(r, scale, &mut buf),
                None => self.core.paint_at_scale_into(scale, &mut buf),
            };
            if let Err(err) = res {
                self.core.paint.park_scaled_paint(buf);
                return Err(err);
            }
            buf
        } else {
            Box::new(match rect {
                Some(r) => self.core.paint_rect_at_scale(r, scale)?,
                None => self.core.paint_at_scale(scale)?,
            })
        };
        let (size, range) = (scaled.size, scaled.instance_range());
        self.draw_scaled_range_with(&scaled, view, format, load, range, &mut |_, _| {});
        self.core.paint.park_scaled_paint(scaled);
        Ok(size)
    }

    /// Draws `range` of a [`ScaledPaint`] into an app-owned `view`.
    pub fn draw_scaled_range_with(
        &mut self,
        scaled: &ScaledPaint,
        view: &rune_gpu::TextureView,
        format: rune_gpu::TextureFormat,
        load: rune_gpu::LoadOp<rune_gpu::Color>,
        range: std::ops::Range<u32>,
        hook: &mut EffectBackdropHook<'_>,
    ) {
        self.core.frame.clear_default_ui_prepared();
        let paint = self.core.paint_buffers_mut();
        #[cfg(feature = "native-surface")]
        let had_live_surfaces = !paint.surfaces.is_empty();
        self.ui.draw_scaled_target_range_with(
            self.device,
            self.queue,
            self.encoder,
            paint.images,
            paint.atlas,
            scaled,
            view,
            format,
            load,
            range,
            hook,
        );
        #[cfg(feature = "native-surface")]
        if had_live_surfaces || !scaled.surfaces.is_empty() {
            self.ui
                .prepare_surfaces(self.device, self.queue, paint.surfaces, self.size);
        }
    }

    /// Imports `surface`'s current frame onto this frame's GPU device as `wgpu::Texture` plane(s).
    #[cfg(feature = "native-surface")]
    pub fn surface_texture(
        &mut self,
        surface: &crate::NativeSurface,
    ) -> Result<Option<crate::native_surface::ImportedSurface>, String> {
        let imported = self.ui.surface_texture(self.device, self.queue, surface)?;
        if let Some(s) = &imported {
            let _ = s.encode_wait(self.encoder);
        }
        Ok(imported)
    }
}

impl<S: 'static> Frame<'_, S> {
    /// Projects this typed frame into a state-free [`PaintFrame`] so a non-generic
    /// [`EffectCompositor`] (or lazily loaded GPU effect module) can render into it without
    /// monomorphizing over the app state `S`.
    #[inline]
    pub fn paint_frame(&mut self) -> PaintFrame<'_> {
        PaintFrame {
            device: self.device,
            queue: self.queue,
            encoder: self.encoder,
            target: self.target,
            format: self.format,
            size: self.size,
            dt: self.dt,
            update_ms: self.update_ms,
            ui: self.ui,
            core: self.rt.core_mut(),
        }
    }
}

/// Non-generic, object-safe compositor interface for state-free GPU effects and lighting passes
/// (`rune-fx`, `rune-light`, custom wgpu shaders).
///
/// Because `EffectCompositor` has no app-state generic `S`, a split chunk or dynamic plugin can
/// expose a plain non-generic constructor `fn() -> Box<dyn EffectCompositor>` and plug into any
/// [`crate::App<S>`] via [`crate::App::effect_compositor`] or [`StatelessCompositor`], or be
/// forwarded to from a generic [`Compositor::render`] via [`Frame::paint_frame`].
pub trait EffectCompositor: 'static {
    /// Device features to request when the adapter has them.
    fn features(&self) -> rune_gpu::Features {
        rune_gpu::Features::empty()
    }

    /// Draws the frame into `f.target`.
    fn render(&mut self, f: &mut PaintFrame<'_>);

    /// Whether this compositor can render frames on the CPU via [`EffectCompositor::render_cpu`].
    fn supports_cpu(&self) -> bool {
        false
    }

    /// Draws the frame on the CPU when [`EffectCompositor::supports_cpu`] returns `true`.
    fn render_cpu(&mut self, f: &mut CpuPaintFrame<'_>) {
        f.draw_ui().ok();
    }

    /// Drops GPU resources owned by this compositor when Rune drops its `wgpu::Device`.
    fn release_gpu(&mut self) {}

    /// Trims cold compositor-owned caches (see [`Compositor::trim_caches`]).
    fn trim_caches(&mut self, _trim: CacheTrim) -> bool {
        false
    }

    /// True while something this compositor draws animates on its own.
    fn animating(&self) -> bool {
        false
    }

    /// Whether the last frame drew custom content beyond [`PaintFrame::draw_ui`].
    fn draws_own(&self) -> bool {
        true
    }

    /// Opts in to partial-frame redraws (see [`Compositor::partial_frames`]).
    fn partial_frames(&self) -> bool {
        false
    }

    /// Optional summary printed after a headless run.
    fn summary(&mut self, _device: &rune_gpu::Device) -> Option<String> {
        None
    }
}

impl EffectCompositor for Box<dyn EffectCompositor> {
    fn features(&self) -> rune_gpu::Features {
        (**self).features()
    }

    fn render(&mut self, f: &mut PaintFrame<'_>) {
        (**self).render(f);
    }

    fn supports_cpu(&self) -> bool {
        (**self).supports_cpu()
    }

    fn render_cpu(&mut self, f: &mut CpuPaintFrame<'_>) {
        (**self).render_cpu(f);
    }

    fn release_gpu(&mut self) {
        (**self).release_gpu();
    }

    fn trim_caches(&mut self, trim: CacheTrim) -> bool {
        (**self).trim_caches(trim)
    }

    fn animating(&self) -> bool {
        (**self).animating()
    }

    fn draws_own(&self) -> bool {
        (**self).draws_own()
    }

    fn partial_frames(&self) -> bool {
        (**self).partial_frames()
    }

    fn summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
        (**self).summary(device)
    }
}

/// Adapts any state-free [`EffectCompositor`] (including `Box<dyn EffectCompositor>`) into a
/// [`Compositor<S>`] for any app state `S`.
pub struct StatelessCompositor<C = Box<dyn EffectCompositor>>(#[doc(hidden)] pub C);

impl<C> StatelessCompositor<C> {
    /// Wraps `inner` so it can be attached to any `App<S>`.
    #[inline]
    pub fn new(inner: C) -> Self {
        Self(inner)
    }

    /// Borrows the wrapped effect compositor.
    #[inline]
    pub fn inner(&self) -> &C {
        &self.0
    }

    /// Mutably borrows the wrapped effect compositor.
    #[inline]
    pub fn inner_mut(&mut self) -> &mut C {
        &mut self.0
    }

    /// Unwraps and returns the inner effect compositor.
    #[inline]
    pub fn into_inner(self) -> C {
        self.0
    }
}

impl<S: 'static, C: EffectCompositor> Compositor<S> for StatelessCompositor<C> {
    fn features(&self) -> rune_gpu::Features {
        self.0.features()
    }

    fn render(&mut self, f: &mut Frame<'_, S>) {
        let mut paint_frame = f.paint_frame();
        self.0.render(&mut paint_frame);
    }

    fn supports_cpu(&self) -> bool {
        self.0.supports_cpu()
    }

    fn render_cpu(&mut self, f: &mut CpuFrame<'_, S>) {
        let mut paint_frame = f.paint_frame();
        self.0.render_cpu(&mut paint_frame);
    }

    fn release_gpu(&mut self) {
        self.0.release_gpu();
    }

    fn trim_caches(&mut self, trim: CacheTrim) -> bool {
        self.0.trim_caches(trim)
    }

    fn animating(&self) -> bool {
        self.0.animating()
    }

    fn draws_own(&self) -> bool {
        self.0.draws_own()
    }

    fn partial_frames(&self) -> bool {
        self.0.partial_frames()
    }

    fn summary(&mut self, device: &rune_gpu::Device) -> Option<String> {
        self.0.summary(device)
    }
}

/// One registered `El::effect(mark)` slot painter inside an [`EffectRegistry`].
pub trait EffectPainter: 'static {
    /// Device features this painter needs when the adapter supports them.
    fn features(&self) -> rune_gpu::Features {
        rune_gpu::Features::empty()
    }

    /// Runs once per frame before Rune's UI pass opens (upload buffers, resize offscreen targets).
    fn prepare(&mut self, _f: &mut PaintFrame<'_>) {}

    /// Paints into Rune's render pass at an `El::effect` slot whose `site.mark` matches.
    fn draw(&mut self, pass: &mut rune_gpu::RenderPass<'_>, site: &EffectSite<'_>);

    /// Whether this painter implements [`Self::draw_cpu`] for CPU rendering.
    fn supports_cpu(&self) -> bool {
        false
    }

    /// Runs once per CPU frame before Rune's UI pass opens.
    fn prepare_cpu(&mut self, _f: &mut CpuPaintFrame<'_>) {}

    /// Paints on the CPU at an `El::effect` slot whose `site.mark` matches.
    fn draw_cpu(&mut self, _site: &mut CpuEffectSite<'_>) {}

    /// Drops GPU resources owned by this painter on device loss or release.
    fn release_gpu(&mut self) {}

    /// Trims cold painter-owned caches (see [`Compositor::trim_caches`]).
    fn trim_caches(&mut self, _trim: CacheTrim) -> bool {
        false
    }

    /// True while this painter animates continuously on its own.
    fn animating(&self) -> bool {
        false
    }
}

struct FnPainter<F>(F);

impl<F: FnMut(&mut rune_gpu::RenderPass<'_>, &EffectSite<'_>) + 'static> EffectPainter
    for FnPainter<F>
{
    fn draw(&mut self, pass: &mut rune_gpu::RenderPass<'_>, site: &EffectSite<'_>) {
        (self.0)(pass, site);
    }
}

/// Non-generic runtime registry of `El::effect(mark)` GPU slot painters.
///
/// A lazily loaded GPU effect module can export a plain non-generic installer
/// `fn install(&mut EffectRegistry)` and install its painters once loaded. While empty,
/// [`EffectRegistry`] draws Rune's default UI pass with `draws_own() == false`; once painters are
/// installed, it prepares them and dispatches each `El::effect(mark)` slot via
/// [`Renderer::draw_with`].
#[derive(Default)]
pub struct EffectRegistry {
    #[doc(hidden)] pub painters: HashMap<u32, Box<dyn EffectPainter>>,
}

impl EffectRegistry {
    /// Creates an empty effect registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Runs a plain non-generic installer function (`fn(&mut EffectRegistry)`) against this
    /// registry.
    pub fn install(&mut self, installer: fn(&mut EffectRegistry)) {
        installer(self);
    }

    /// Registers `painter` for `El::effect(mark)` slots, replacing any prior painter for `mark`.
    #[inline]
    pub fn register(&mut self, mark: u32, painter: impl EffectPainter) {
        self.register_boxed(mark, Box::new(painter));
    }

    /// Registers a pre-boxed [`EffectPainter`] for `El::effect(mark)` slots.
    #[inline(never)]
    pub fn register_boxed(&mut self, mark: u32, painter: Box<dyn EffectPainter>) {
        self.painters.insert(mark, painter);
    }

    /// Registers a closure painting `El::effect(mark)` slots.
    #[inline]
    pub fn register_fn(
        &mut self,
        mark: u32,
        draw: impl FnMut(&mut rune_gpu::RenderPass<'_>, &EffectSite<'_>) + 'static,
    ) {
        self.register_boxed(mark, Box::new(FnPainter(draw)));
    }

    /// Removes the painter registered for `mark`, returning `true` if one was present.
    pub fn unregister(&mut self, mark: u32) -> bool {
        self.painters.remove(&mark).is_some()
    }

    /// Whether a painter is currently registered for `mark`.
    pub fn contains(&self, mark: u32) -> bool {
        self.painters.contains_key(&mark)
    }

    /// Number of registered slot painters.
    pub fn len(&self) -> usize {
        self.painters.len()
    }

    /// Whether no slot painters are currently registered.
    pub fn is_empty(&self) -> bool {
        self.painters.is_empty()
    }
}

impl EffectCompositor for EffectRegistry {
    fn features(&self) -> rune_gpu::Features {
        let mut out = rune_gpu::Features::empty();
        for painter in self.painters.values() {
            out |= painter.features();
        }
        out
    }

    fn render(&mut self, f: &mut PaintFrame<'_>) {
        if self.painters.is_empty() {
            f.draw_ui();
            return;
        }
        for painter in self.painters.values_mut() {
            painter.prepare(f);
        }
        let clear = f.clear_color();
        f.prepare_ui();
        let painters = &mut self.painters;
        f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
            if let Some(painter) = painters.get_mut(&site.mark) {
                painter.draw(pass, site);
            }
        });
    }

    fn supports_cpu(&self) -> bool {
        self.painters.is_empty() || self.painters.values().all(|p| p.supports_cpu())
    }

    fn render_cpu(&mut self, f: &mut CpuPaintFrame<'_>) {
        if self.painters.is_empty() {
            f.draw_ui().ok();
            return;
        }
        for painter in self.painters.values_mut() {
            painter.prepare_cpu(f);
        }
        let painters = &mut self.painters;
        f.draw_ui_with(&mut |site| {
            if let Some(painter) = painters.get_mut(&site.mark) {
                painter.draw_cpu(site);
            }
        })
        .ok();
    }

    fn release_gpu(&mut self) {
        for painter in self.painters.values_mut() {
            painter.release_gpu();
        }
    }

    fn trim_caches(&mut self, trim: CacheTrim) -> bool {
        let mut dropped = false;
        for painter in self.painters.values_mut() {
            dropped |= painter.trim_caches(trim);
        }
        dropped
    }

    fn animating(&self) -> bool {
        self.painters.values().any(|p| p.animating())
    }

    fn draws_own(&self) -> bool {
        !self.painters.is_empty()
    }
}
