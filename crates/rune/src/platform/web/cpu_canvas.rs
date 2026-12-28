//! A page's frames painted on the CPU (`render::cpu_boot`), from the module's first frame until
//! WebGPU takes over, and for good where it never does. The painter keeps a BGRA buffer of the
//! frame it painted last and says which rectangles changed; those go to a 2D canvas under the
//! GPU's, swizzled to RGBA into a bounded (`<= 256`-row mobile, `<= 512`-row desktop, `<= 4 MiB`) reusable JS-heap `ImageData` strip and
//! uploaded in horizontal `putImageData(imageData, 0, dstY, x0, 0, rw, chunkH)` slices
//! (`cpu_canvas.js`). The GPU's canvas lies over it, see-through until the GPU's first frame is
//! done (`web.rs`), and takes the page's input all along.

mod gl;

use std::cell::Cell;

use wasm_bindgen::{JsCast, JsValue, prelude::*};

use super::web_math::cpu_canvas::{
    CpuBackingCap, CpuBackingPrep, CpuGiveBackOutcome, NeedsGpuLogMask, WebCpuNeedsGpuAction,
    check_in_place_2d_context, classify_cpu_needs_gpu, cpu_backing_scale_for_size,
    cpu_effective_native_size, cpu_strip_height, dirty_rect_strip_slices,
    plan_cpu_backing_prep_with_dom, plan_cpu_give_back, strip_max_rows, swizzle_bgra_strip_to_rgba,
};
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
use crate::runtime::RuntimeCore;

#[wasm_bindgen(module = "/src/platform/web/cpu_canvas.js")]
extern "C" {
    #[wasm_bindgen(js_name = isMobileHost)]
    fn is_mobile_host() -> bool;
    #[wasm_bindgen(catch, js_name = putRgbaStrip)]
    fn put_rgba_strip(
        ctx: &web_sys::CanvasRenderingContext2d,
        image: &web_sys::ImageData,
        rgba_bytes: &[u8],
        x0: u32,
        dst_y: u32,
        rw: u32,
        chunk_h: u32,
    ) -> Result<bool, JsValue>;
}

pub(super) enum Backend {
    Canvas2d {
        ctx: web_sys::CanvasRenderingContext2d,
        /// Reusable bounded `w x min(h, 256)` `ImageData` strip in JS-heap memory.
        image: Option<web_sys::ImageData>,
    },
    WebGl2(gl::GlUploader),
    /// Discharged WebGL2 underlay after `give_back(true)` or `disable_gl`; replaced on next `paint`.
    Released,
}

pub(super) struct CpuCanvas {
    /// Overlay GPU canvas this sibling sits beneath (`CpuCanvas::under`), or `None` when
    /// painting directly onto the host's own inline `<canvas>` (`CpuCanvas::on`).
    over: Option<web_sys::HtmlCanvasElement>,
    canvas: web_sys::HtmlCanvasElement,
    backend: Backend,
    painter: CpuPainter,
    transparent: bool,
    /// The frame painted last, `size.0 * 4` bytes a row, B, G, R, A.
    buffer: Vec<u8>,
    size: (u32, u32),
    /// Effective device-pixel ratio used for the most recently painted `buffer`.
    scale: f32,
    /// Backing resolution cap tier (`Boot` while `PendingGpu`, `Permanent` on `CpuOnly` or
    /// fallback/recovery, `Native` when scaled backing is disabled).
    cap: CpuBackingCap,
    /// Reusable Wasm-side RGBA strip scratch (high-water, `<= 4 MiB`), freed on WebGL2/shrink/drop.
    rgba_strip: Vec<u8>,
    gl_disabled: bool,
    boot_frames: u8,
    wake: Option<super::EventLoopProxy<super::Wake>>,
    /// Whether the last painted frame used `Scene::degraded(true)` fallback mode (so hand-over
    /// drift counting skips comparing deliberately degraded CPU pixels against the GPU frame).
    last_degraded: bool,
    /// Once-per-reason console warning mask for `NeedsGpu` degradation or hold events.
    logged_needs_gpu: NeedsGpuLogMask,
    /// True when the previous CPU frame composited one or more `NativeSurface` draws onto `ctx`.
    #[cfg(all(target_os = "unknown", feature = "web-video"))]
    had_surfaces: bool,
}

/// What a CPU frame cost, for a page that asks (`globalThis.__runeCpuFrames`, an array a
/// measuring harness sets): microseconds painting and putting, and pixels put.
#[derive(Default)]
pub(super) struct Cost {
    /// Filling the frame's new glyph masks.
    pub fill_us: f64,
    /// Binning, hashing tiles and painting the changed ones.
    pub paint_us: f64,
    /// Of that, painting.
    pub raster_us: f64,
    /// Turning the changed rectangles into RGBA and putting them on the canvas.
    pub put_us: f64,
    /// Of that, turning them into RGBA.
    pub swizzle_us: f64,
    pub put_px: u64,
}

thread_local! {
    /// Whether the page asked for each frame's cost, read once.
    static STATS: Cell<Option<bool>> = const { Cell::new(None) };
    /// Whether the host is mobile/tablet (retains the 256-row strip cap), read once.
    static IS_MOBILE: Cell<Option<bool>> = const { Cell::new(None) };
}

pub(super) fn create_2d_context(
    canvas: &web_sys::HtmlCanvasElement,
    transparent: bool,
) -> Option<web_sys::CanvasRenderingContext2d> {
    let options = js_sys::Object::new();
    js_sys::Reflect::set(&options, &"alpha".into(), &JsValue::from_bool(transparent)).ok();
    // Cross-realm safe: popup 2D contexts fail opener-realm `instanceof`.
    let ctx: web_sys::CanvasRenderingContext2d = canvas
        .get_context_with_context_options("2d", &options)
        .ok()??
        .unchecked_into();
    ctx.set_image_smoothing_enabled(false);
    Some(ctx)
}

/// Reads `ctx.getContextAttributes()?.alpha` via JS reflection when exposed by the browser.
fn context_2d_alpha(ctx: &web_sys::CanvasRenderingContext2d) -> Option<bool> {
    let target: &JsValue = ctx.as_ref();
    let func = js_sys::Reflect::get(target, &"getContextAttributes".into())
        .ok()?
        .dyn_into::<js_sys::Function>()
        .ok()?;
    let attrs = func.call0(target).ok()?;
    js_sys::Reflect::get(&attrs, &"alpha".into()).ok()?.as_bool()
}

impl CpuCanvas {
    fn from_parts(
        over: Option<web_sys::HtmlCanvasElement>,
        canvas: web_sys::HtmlCanvasElement,
        ctx: web_sys::CanvasRenderingContext2d,
        transparent: bool,
    ) -> CpuCanvas {
        let gl_disabled = over.is_none();
        CpuCanvas {
            over,
            canvas,
            backend: Backend::Canvas2d { ctx, image: None },
            painter: CpuPainter::new(1),
            transparent,
            buffer: Vec::new(),
            size: (0, 0),
            scale: 1.0,
            cap: CpuBackingCap::Permanent,
            rgba_strip: Vec::new(),
            gl_disabled,
            boot_frames: 0,
            wake: None,
            last_degraded: false,
            logged_needs_gpu: NeedsGpuLogMask::default(),
            #[cfg(all(target_os = "unknown", feature = "web-video"))]
            had_surfaces: false,
        }
    }

    /// A 2D canvas laid out exactly as `over` (the GPU's), drawn under it and taking no input.
    pub(super) fn under(over: &web_sys::HtmlCanvasElement, transparent: bool) -> Option<CpuCanvas> {
        let document = over.owner_document()?;
        let canvas: web_sys::HtmlCanvasElement = document.create_element("canvas").ok()?.unchecked_into();
        let css = over.style().css_text();
        // The GPU's canvas starts see-through: this one shows.
        canvas.style().set_css_text(&format!("{css};pointer-events:none;opacity:1"));
        canvas.set_attribute("aria-hidden", "true").ok();
        canvas.set_attribute("data-rune-cpu", "").ok();
        over.parent_node()?.insert_before(&canvas, Some(over)).ok()?;
        let Some(ctx) = create_2d_context(&canvas, transparent) else {
            canvas.remove();
            return None;
        };
        Some(Self::from_parts(Some(over.clone()), canvas, ctx, transparent))
    }

    /// Paints directly into `canvas` via its 2D context without inserting an underlay sibling,
    /// matching how WebGPU/WebGL2 inline islands own the host's `<canvas>` directly in flow.
    ///
    /// Per the HTML Canvas specification, the first successful `getContext` call permanently locks
    /// a `<canvas>` element to that context type (`2d` vs `webgpu`/`webgl2`) and its `alpha`
    /// mode. Returns a descriptive error if `canvas` cannot acquire a compatible 2D context so
    /// callers know to remount with a fresh `<canvas>` element when switching renderer or
    /// transparency mode.
    pub(super) fn on(
        canvas: &web_sys::HtmlCanvasElement,
        transparent: bool,
    ) -> Result<CpuCanvas, &'static str> {
        let ctx = create_2d_context(canvas, transparent);
        let actual_alpha = ctx.as_ref().and_then(context_2d_alpha);
        check_in_place_2d_context(ctx.is_some(), actual_alpha, transparent)?;
        let ctx = ctx.expect("checked above");
        canvas.set_attribute("data-rune-cpu", "").ok();
        Ok(Self::from_parts(None, canvas.clone(), ctx, transparent))
    }

    /// Configures this canvas's initial backing resolution cap tier.
    pub(super) fn with_cap(mut self, cap: CpuBackingCap) -> Self {
        self.cap = cap;
        self
    }

    /// Updates this canvas's backing resolution cap tier.
    pub(super) fn set_cap(&mut self, cap: CpuBackingCap) {
        self.cap = cap;
    }

    #[inline]
    pub(super) const fn is_transparent(&self) -> bool {
        self.transparent
    }
    /// Current backing resolution cap tier on this canvas.
    pub(super) fn cap(&self) -> CpuBackingCap {
        self.cap
    }

    /// Physical pixel size of the most recently painted CPU framebuffer.
    pub(super) fn size(&self) -> (u32, u32) {
        self.size
    }

    /// Effective device-pixel ratio of the most recently painted CPU framebuffer.
    pub(super) fn scale(&self) -> f32 {
        self.scale
    }

    /// Invalidates cached tile hashes and restores 2D context defaults when the host resized an
    /// in-place inline `<canvas>` (`CpuCanvas::on`), since mutating `canvas.width`/`height`
    /// clears the 2D backing store even if dimensions bounce back to `self.size` before paint.
    pub(super) fn on_host_resized(&mut self) {
        if self.over.is_none() {
            self.painter.forget();
            if let Backend::Canvas2d { ctx, .. } = &self.backend {
                ctx.set_image_smoothing_enabled(false);
            }
        }
    }

    /// Keeps the CPU canvas's CSS bounds aligned with `over` if its inline box changed outside
    /// `platform.js::viewport`. Leaves an in-place host canvas (`CpuCanvas::on`) untouched.
    fn sync_bounds(&self) {
        let Some(over) = &self.over else {
            return;
        };
        let src = over.style();
        let dst = self.canvas.style();
        for prop in ["width", "height", "left", "top", "transform"] {
            let value = src.get_property_value(prop).unwrap_or_default();
            if dst.get_property_value(prop).unwrap_or_default() != value {
                if value.is_empty() {
                    dst.remove_property(prop).ok();
                } else {
                    dst.set_property(prop, &value).ok();
                }
            }
        }
    }

    /// Paints the runtime's last frame at `size` physical pixels (or capped by `cap`: `<= 1.25x`
    /// / `<= 2.0M` px for `Boot`, `<= 4.0x` / `<= 8.3M` soft / `<= 8.3M` hard px for `Permanent`, keeping CSS
    /// dimensions at `100% x 100%`) and puts what changed on the canvas. Degradable GPU-only features (`LayerBlur`,
    /// `TurnedLayer`, nested `BackdropBlur`, `Effect`, `NativeSurface`, `LinearBlend`) paint live
    /// via `Scene::degraded(true)` instead of freezing frames; non-degradable reasons (`SlugText`,
    /// `OutlineGlyph`, `UnknownKind`, `Target`) log once, leave the last frame up, and return
    /// `Err(reason)`.
    pub(super) fn paint(
        &mut self,
        app: &mut dyn super::app::WebApp,
        size: (u32, u32),
        cap: CpuBackingCap,
        sync_caches: bool,
        dt: f64,
        update_ms: f64,
    ) -> Result<(Cost, bool), NeedsGpu> {
        let has_compositor = app.has_compositor();
        let cpu_comp = has_compositor && app.compositor_supports_cpu();
        debug_assert_eq!(app.rt().renderer_kind(), crate::RendererKind::Cpu);
        let rt = app.rt();
        let native_scale = rt.env.scale;
        let paint_native = cpu_effective_native_size(size, rt.viewport, native_scale);
        let backing_scale = cpu_backing_scale_for_size(paint_native, native_scale, cap.effective(!cpu_comp));
        let scaled = if !cpu_comp && backing_scale < native_scale {
            app.rt_mut().paint_at_scale(backing_scale).ok()
        } else {
            None
        };
        let (w, h, effective_scale) = match &scaled {
            Some(s) => (s.size.0.max(1), s.size.1.max(1), s.scale),
            None => (size.0.max(1), size.1.max(1), native_scale),
        };
        #[cfg(all(target_os = "unknown", feature = "web-video"))]
        let allow_gl = !self.had_surfaces
            && match &scaled {
                Some(s) => s.surfaces.is_empty(),
                None => app.rt().surfaces.is_empty(),
            };
        #[cfg(not(all(target_os = "unknown", feature = "web-video")))]
        let allow_gl = true;
        let wants_gl = self.should_promote_gl(allow_gl);
        let has_surface = match &self.backend {
            Backend::Canvas2d { image, .. } => image.is_some(),
            Backend::WebGl2(_) => true,
            Backend::Released => false,
        };
        let dom_size = (self.canvas.width(), self.canvas.height());
        let mut full_upload = false;
        match plan_cpu_backing_prep_with_dom(self.size, dom_size, (w, h), has_surface) {
            CpuBackingPrep::ResizeAndReset => {
                self.sync_bounds();
                if !matches!(self.backend, Backend::Released) {
                    self.canvas.set_width(w);
                    self.canvas.set_height(h);
                }
                self.painter.forget();
                let strip_h = cpu_strip_height(w, h, is_mobile());
                if let Backend::Canvas2d { ctx, image } = &mut self.backend {
                    ctx.set_image_smoothing_enabled(false);
                    *image = (!wants_gl)
                        .then(|| ctx.create_image_data_with_sw_and_sh(f64::from(w), f64::from(strip_h)).ok())
                        .flatten();
                    if !wants_gl && image.is_none() {
                        self.buffer = Vec::new();
                        self.rgba_strip = Vec::new();
                        self.size = (0, 0);
                        self.last_degraded = false;
                        self.canvas.set_width(0); self.canvas.set_height(0);
                        return Err(NeedsGpu::Target);
                    }
                }
                let max_strip_bytes = (w as usize).saturating_mul(strip_h as usize).saturating_mul(4);
                if self.rgba_strip.capacity() > max_strip_bytes { self.rgba_strip = Vec::new(); }
                self.buffer.clear();
                self.buffer.resize(w as usize * h as usize * 4, 0);
                self.size = (w, h);
                full_upload = true;
            }
            CpuBackingPrep::ReallocStripAndForget => {
                self.painter.forget();
                if let Backend::Canvas2d { ctx, image } = &mut self.backend && !wants_gl {
                    let strip_h = cpu_strip_height(w, h, is_mobile());
                    *image = ctx.create_image_data_with_sw_and_sh(f64::from(w), f64::from(strip_h)).ok();
                    if image.is_none() {
                        self.rgba_strip = Vec::new(); self.size = (0, 0); self.last_degraded = false;
                        return Err(NeedsGpu::Target);
                    }
                }
                full_upload = true;
            }
            CpuBackingPrep::Keep => {}
        }
        self.scale = effective_scale;
        let start = crate::time::now();
        self.painter.fill_masks(&mut app.rt_mut().text.atlas);
        let filled = crate::time::now();
        let effective_sync_caches = scaled.is_none() && sync_caches;
        let (painted, degraded, comp_animating) = if cpu_comp {
            let lcd = !self.transparent && app.rt().text.atlas.lcd;
            let first = app.render_cpu_compositor(crate::frame::compositor::CpuCompositorArgs {
                painter: &mut self.painter,
                pixels: &mut self.buffer,
                size: (w, h),
                stride: w as usize * 4,
                lcd,
                degraded: false,
                dt,
                update_ms,
            });
            match first.painted {
                Ok(painted) => (painted, false, first.animating),
                Err(reason) => match classify_cpu_needs_gpu(reason) {
                    WebCpuNeedsGpuAction::PaintDegraded(why) => {
                        if self.logged_needs_gpu.note(why) {
                            web_sys::console::warn_1(
                                &format!(
                                    "rune: web CPU canvas degraded GPU-only feature ({}) so frames stay live until GPU hand-over",
                                    why.name(),
                                )
                                .into(),
                            );
                        }
                        let deg = app.render_cpu_compositor(crate::frame::compositor::CpuCompositorArgs {
                            painter: &mut self.painter,
                            pixels: &mut self.buffer,
                            size: (w, h),
                            stride: w as usize * 4,
                            lcd,
                            degraded: true,
                            dt,
                            update_ms,
                        });
                        match deg.painted {
                            Ok(painted) => {
                                crate::marks::mark("cpu_first.degraded_paint");
                                (painted, true, deg.animating)
                            }
                            Err(non_degradable) => {
                                self.last_degraded = false;
                                if self.logged_needs_gpu.note(non_degradable) {
                                    let msg = format!("web CPU canvas cannot paint ({}); holding previous frame for GPU", non_degradable.name());
                                    web_sys::console::warn_1(&format!("rune: {msg}").into());
                                    rune_core::diagnostic::emit(
                                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                                        rune_core::diagnostic::DiagnosticSeverity::Error,
                                        rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                                        app.rt().window_key(),
                                        &msg,
                                    );
                                }
                                crate::window::cpu_first::record_needs_gpu_marks(non_degradable, None);
                                return Err(non_degradable);
                            }
                        }
                    }
                    WebCpuNeedsGpuAction::HoldPreviousFrame(why) => {
                        self.last_degraded = false;
                        if self.logged_needs_gpu.note(why) {
                            let msg = format!("web CPU canvas cannot paint ({}); holding previous frame for GPU", why.name());
                            web_sys::console::warn_1(&format!("rune: {msg}").into());
                            rune_core::diagnostic::emit(
                                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                                rune_core::diagnostic::DiagnosticSeverity::Error,
                                rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                                app.rt().window_key(),
                                &msg,
                            );
                        }
                        crate::window::cpu_first::record_needs_gpu_marks(why, None);
                        return Err(why);
                    }
                },
            }
        } else {
            let rt = app.rt();
            let (instances, backdrop_filters, effect_backdrops, fade_stops, srgb_blend, lcd_off) =
                match &scaled {
                    Some(s) => (
                        s.instances.as_slice(),
                        s.backdrop_filters.as_slice(),
                        s.effect_backdrops.as_slice(),
                        s.fade_stops,
                        s.srgb_blend,
                        self.transparent || s.grayscale_text,
                    ),
                    None => (
                        rt.instances.as_slice(),
                        rt.backdrop_filters(),
                        rt.effect_backdrops(),
                        rt.fade_stops(),
                        rt.srgb_blend(),
                        self.transparent,
                    ),
                };
            let mut scene = Scene::new(instances, &rt.text.atlas, &rt.images, (w, h), rt.clear_color_for([w as f32, h as f32]))
                .srgb_blend(srgb_blend)
                .dither(rt.dither())
                .fade_stops(fade_stops)
                .backdrop_filters(backdrop_filters).layer_render_effects(scaled.as_ref().map_or_else(|| rt.layer_render_effects(), |s| s.layer_render_effects.as_slice()))
                .effect_backdrops(effect_backdrops)
                .native_surfaces(!rt.surfaces.is_empty())
                .compositor(has_compositor)
                .font_smoothing(rt.font_smoothing());
            // `paint_at_scale` (`backing_scale < native_scale`) runs an isolated walk (`sid = 0`).
            let spatial_nodes = if scaled.is_none() { rt.spatial_nodes() } else { &[] };
            if !spatial_nodes.is_empty() { scene = scene.spatial_nodes(spatial_nodes); }
            if lcd_off { scene = scene.lcd(false); }
            match self.painter.paint(&scene, &mut Target::new(&mut self.buffer, w, h)) {
                Ok(painted) => (painted, false, false),
                Err(reason) => {
                    let cause_idx = if scaled.is_some() {
                        native_scene_for_attribution(rt, size, has_compositor, self.transparent)
                            .needs_gpu_cause()
                            .and_then(|(_, idx)| idx)
                    } else {
                        scene.needs_gpu_cause().and_then(|(_, idx)| idx)
                    };
                    match classify_cpu_needs_gpu(reason) {
                        WebCpuNeedsGpuAction::PaintDegraded(why) => {
                            if self.logged_needs_gpu.note(why) {
                                let element = rt.needs_gpu_element_label(why, cause_idx);
                                let detail = match element.as_deref() {
                                    Some(path) => format!("{}, element {path:?}", why.name()),
                                    None => why.name().to_owned(),
                                };
                                web_sys::console::warn_1(
                                    &format!(
                                        "rune: web CPU canvas degraded GPU-only feature ({detail}) so frames stay live until GPU hand-over"
                                    )
                                    .into(),
                                );
                            }
                            let degraded_scene = scene.degraded(true);
                            match self.painter.paint(&degraded_scene, &mut Target::new(&mut self.buffer, w, h)) {
                                Ok(painted) => {
                                    drop(degraded_scene);
                                    crate::marks::mark("cpu_first.degraded_paint");
                                    (painted, true, false)
                                }
                                Err(non_degradable) => {
                                    self.last_degraded = false;
                                    let block_idx = if scaled.is_some() {
                                        native_scene_for_attribution(rt, size, has_compositor, self.transparent)
                                            .degraded(true)
                                            .blocking_needs_gpu_cause()
                                            .and_then(|(_, idx)| idx)
                                    } else {
                                        degraded_scene
                                            .blocking_needs_gpu_cause()
                                            .and_then(|(_, idx)| idx)
                                    };
                                    let element = rt.needs_gpu_element_label(non_degradable, block_idx);
                                    if self.logged_needs_gpu.note(non_degradable) {
                                        let detail = match element.as_deref() {
                                            Some(path) => {
                                                format!("{}, element {path:?}", non_degradable.name())
                                            }
                                            None => non_degradable.name().to_owned(),
                                        };
                                        let msg = format!("web CPU canvas cannot paint ({detail}); holding previous frame for GPU");
                                        web_sys::console::warn_1(&format!("rune: {msg}").into());
                                        rune_core::diagnostic::emit(
                                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                                            rune_core::diagnostic::DiagnosticSeverity::Error,
                                            rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                                            rt.window_key(),
                                            &msg,
                                        );
                                    }
                                    crate::window::cpu_first::record_needs_gpu_marks(
                                        non_degradable,
                                        element.as_deref(),
                                    );
                                    return Err(non_degradable);
                                }
                            }
                        }
                        WebCpuNeedsGpuAction::HoldPreviousFrame(why) => {
                            self.last_degraded = false;
                            let element = rt.needs_gpu_element_label(why, cause_idx);
                            if self.logged_needs_gpu.note(why) {
                                let detail = match element.as_deref() {
                                    Some(path) => format!("{}, element {path:?}", why.name()),
                                    None => why.name().to_owned(),
                                };
                                let msg = format!("web CPU canvas cannot paint ({detail}); holding previous frame for GPU");
                                web_sys::console::warn_1(&format!("rune: {msg}").into());
                                rune_core::diagnostic::emit(
                                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                                    rune_core::diagnostic::DiagnosticSeverity::Error,
                                    rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                                    rt.window_key(),
                                    &msg,
                                );
                            }
                            crate::window::cpu_first::record_needs_gpu_marks(why, element.as_deref());
                            return Err(why);
                        }
                    }
                }
            }
        };
        if effective_sync_caches {
            self.painter.sync_resident_caches(&mut app.rt_mut().text.atlas.resident_caches);
        }
        self.last_degraded = degraded;
        let put = crate::time::now();
        let measure = stats_wanted();
        let Some((px, swizzle_us)) = self.upload_frame(&painted.rects, w, h, full_upload, allow_gl, measure) else {
            self.rgba_strip = Vec::new();
            self.size = (0, 0);
            self.last_degraded = false;
            self.painter.forget();
            return Err(NeedsGpu::Target);
        };
        if matches!(self.cap, CpuBackingCap::Boot) {
            self.boot_frames = self.boot_frames.saturating_add(1);
        }
        app.rt_mut().record_presented_damage_u32_at_scale(&painted.rects, effective_scale);
        #[cfg(all(target_os = "unknown", feature = "web-video"))]
        {
            let rt = app.rt();
            let surfaces = match &scaled {
                Some(s) => s.surfaces.as_slice(),
                None => rt.surfaces.as_slice(),
            };
            let mut drew_any = false;
            if let Backend::Canvas2d { ctx, .. } = &self.backend {
                for draw in surfaces {
                    if draw.surface.draw_to_canvas_2d(ctx, draw).unwrap_or(false) {
                        drew_any = true;
                    }
                }
            }
            if drew_any || self.had_surfaces {
                // Composited surfaces live on `ctx` rather than `self.buffer`; reset tile
                // hashes so the next CPU frame refreshes pixels cleanly beneath moved or cleared
                // surfaces without ghosting.
                self.painter.forget();
            }
            self.had_surfaces = drew_any;
        }
        let end = crate::time::now();
        let us = |d: std::time::Duration| d.as_secs_f64() * 1e6;
        let cost = Cost {
            fill_us: us(filled.saturating_duration_since(start)),
            paint_us: us(put.saturating_duration_since(filled)),
            raster_us: painted.report.raster_ns as f64 / 1e3,
            put_us: us(end.saturating_duration_since(put)),
            swizzle_us,
            put_px: px,
        };
        if measure {
            report(&cost);
        }
        Ok((cost, comp_animating))
    }

    /// Swizzles and uploads `rects` from `self.buffer` in bounded horizontal strips.
    ///
    /// Runs Wasm BGRA->RGBA swizzle into `self.rgba_strip` BEFORE calling `put_rgba_strip` so
    /// any `Vec` growth happens before `wasm-bindgen` creates its transient `Uint8Array` view.
    pub(super) fn upload_rects_2d(&mut self, rects: &[[u32; 4]], w: u32, h: u32, measure: bool) -> Option<(u64, f64)> {
        let Backend::Canvas2d { ctx, image } = &self.backend else { return None };
        let image = image.as_ref()?;
        let max_rows = strip_max_rows(w, is_mobile());
        let mut px = 0u64;
        let mut swizzle_us = 0.0f64;
        for &rect in rects {
            for upload in dirty_rect_strip_slices(w, h, rect, max_rows) {
                let began = measure.then(crate::time::now);
                let out_len = swizzle_bgra_strip_to_rgba(
                    &self.buffer[upload.byte_start..upload.byte_end],
                    w,
                    upload.x0,
                    upload.rw,
                    upload.rh,
                    self.transparent,
                    &mut self.rgba_strip,
                );
                if let Some(t0) = began {
                    swizzle_us += crate::time::now().saturating_duration_since(t0).as_secs_f64() * 1e6;
                }
                let Some(out_len) = out_len else {
                    return None;
                };
                match put_rgba_strip(ctx, image, &self.rgba_strip[..out_len], upload.x0, upload.y0, upload.rw, upload.rh) {
                    Ok(true) => px += u64::from(upload.rw) * u64::from(upload.rh),
                    Ok(false) | Err(_) => return None,
                }
            }
        }
        Some((px, swizzle_us))
    }

    /// Composites visible in-canvas windows and overlays onto `self.buffer`, uploads their
    /// pixel bounds, and resets tile hashes so the next CPU frame repaints cleanly beneath them.
    pub(super) fn paint_in_canvas(&mut self, windows: &mut super::windows::WebWindows, size: (u32, u32)) {
        let (w, h) = (size.0.max(1), size.1.max(1));
        if self.size != (w, h) { return; }
        let mut dirty = Vec::new();
        if !windows.paint_cpu_over(&mut self.buffer, (w, h), &mut dirty) { return; }
        #[cfg(all(target_os = "unknown", feature = "web-video"))]
        let allow_gl = !self.had_surfaces;
        #[cfg(not(all(target_os = "unknown", feature = "web-video")))]
        let allow_gl = true;
        if self.upload_frame(&dirty, w, h, false, allow_gl, false).is_none() {
            self.rgba_strip = Vec::new();
        }
        self.painter.forget();
    }

    /// Whether the most recently painted CPU frame used degraded fallback mode.
    pub(super) fn last_degraded(&self) -> bool { self.last_degraded }

    /// Fulfills any pending `Tx::capture_subtree` requests on this CPU canvas painter.
    pub(super) fn capture_pending_subtrees(&mut self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        if !rt.has_pending_subtree_captures() {
            return false;
        }
        let requests = rt.take_subtree_captures();
        let detached = rt.take_detached_captures();
        for (id, key, options) in requests {
            let res = if let Some(o) = options { self.painter.capture_subtree_with_core(rt, &key, o) } else { self.painter.capture_subtree_core(rt, &key) };
            rt.resolve_subtree_capture(id, res);
        }
        for (id, root, size, opts) in detached {
            let res = self.painter.capture_el_with_core(rt, *root, size, opts);
            rt.resolve_subtree_capture(id, res);
        }
        true
    }

    /// Releases retained CPU painter caches, scratch buffers, and — when `all == true` (tab
    /// hide or occlusion) — the BGRA framebuffer, reusable JS `ImageData` strip, and DOM
    /// `<canvas>` backing store. Reports both cache eviction (requiring `RuntimeCore::invalidate`)
    /// and backing-store release (requiring a full repaint on reveal even when no cached layer
    /// was evicted).
    pub(super) fn give_back(
        &mut self,
        all: bool,
        resident: &mut rune_core::HashMap<u64, u64>,
    ) -> CpuGiveBackOutcome {
        let evicted = self.painter.give_back(all, resident);
        if all {
            self.buffer = Vec::new();
            self.rgba_strip = Vec::new();
            self.dispose_gl_if_active();
            if let Backend::Canvas2d { image, .. } = &mut self.backend {
                *image = None;
            }
            self.size = (0, 0);
            self.last_degraded = false;
            self.canvas.set_width(0);
            self.canvas.set_height(0);
        }
        plan_cpu_give_back(all, evicted)
    }

    /// The frame painted last: B, G, R, A, `size.0 * 4` bytes a row.
    pub(super) fn pixels(&self) -> &[u8] { &self.buffer }

    /// Releases the backing store immediately and removes the sibling canvas when created via
    /// [`Self::under`], leaving an in-place host canvas in the DOM.
    pub(super) fn remove(self) {
        drop(self);
    }
}

impl Drop for CpuCanvas {
    fn drop(&mut self) {
        self.buffer = Vec::new();
        self.rgba_strip = Vec::new();
        self.dispose_gl_if_active();
        if let Backend::Canvas2d { image, .. } = &mut self.backend {
            *image = None;
        }
        self.canvas.set_width(0);
        self.canvas.set_height(0);
        if self.over.is_some() {
            self.canvas.remove();
        } else {
            self.canvas.remove_attribute("data-rune-cpu").ok();
        }
    }
}

/// Builds a temporary `Scene` borrowing live `rt.instances` for cold-path `NeedsGpu` element
/// attribution when `CpuCanvas::paint` painted a boot-capped `ScaledPaint`.
#[cold]
#[inline(never)]
fn native_scene_for_attribution<'a>(
    rt: &'a RuntimeCore,
    size: (u32, u32),
    has_compositor: bool,
    transparent: bool,
) -> Scene<'a> {
    let mut scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, (size.0.max(1), size.1.max(1)), rt.clear_color())
        .srgb_blend(rt.srgb_blend())
        .dither(rt.dither())
        .fade_stops(rt.fade_stops())
        .backdrop_filters(rt.backdrop_filters()).layer_render_effects(rt.layer_render_effects())
        .effect_backdrops(rt.effect_backdrops())
        .native_surfaces(!rt.surfaces.is_empty())
        .compositor(has_compositor)
        .font_smoothing(rt.font_smoothing());
    let spatial_nodes = rt.spatial_nodes();
    if !spatial_nodes.is_empty() { scene = scene.spatial_nodes(spatial_nodes); }
    if transparent { scene = scene.lcd(false); }
    scene
}

/// Whether the host browser is mobile/tablet (or unknown), keeping the 256-row strip cap.
pub(super) fn is_mobile() -> bool {
    IS_MOBILE.get().unwrap_or_else(|| {
        let mobile = is_mobile_host();
        IS_MOBILE.set(Some(mobile));
        mobile
    })
}

/// Whether the page attached `globalThis.__runeCpuFrames` to collect per-frame CPU timings.
fn stats_wanted() -> bool {
    STATS.get().unwrap_or_else(|| {
        let on = js_sys::Reflect::get(&js_sys::global(), &"__runeCpuFrames".into())
            .is_ok_and(|v| js_sys::Array::is_array(&v));
        STATS.set(Some(on));
        on
    })
}

/// Appends a frame's cost to `globalThis.__runeCpuFrames`, when the page made that array.
fn report(cost: &Cost) {
    let Ok(list) = js_sys::Reflect::get(&js_sys::global(), &"__runeCpuFrames".into()) else { return };
    let list: js_sys::Array = list.unchecked_into();
    let row = js_sys::Array::new();
    for v in [cost.fill_us, cost.paint_us, cost.raster_us, cost.put_us, cost.swizzle_us, cost.put_px as f64] {
        row.push(&v.into());
    }
    list.push(&row);
}
