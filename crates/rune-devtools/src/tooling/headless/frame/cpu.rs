//! Retained CPU rasterizer backend (`CpuPainter`) for non-`--desktop` headless runs.
//!
//! Selected when no hard GPU host feature (`Compositor`, `GpuFrameSink`, explicit `App::gpu`,
//! `--cpu-boot`, HDR capture) is active and either `CpuFirst::Only` / `RUNE_CPU_FIRST=only` is
//! configured, or automatic GPU setup on a Vulkan-less host finds no hardware GPU and no primary
//! software GPU (`lavapipe` / WARP) with lazy software-GL rescue disabled.

use crate::frame::stage::{FrameStage, StageGuard};
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target, attach_text};
use crate::runtime::RuntimeCore;
use crate::tooling::Args;

/// Failure returned by [`super::HeadlessGpu::try_new_with_policy`], distinguishing a missing or
/// skipped adapter (eligible for automatic `HeadlessCpu` fallback) from a real GPU error (shader
/// rejection, device creation failure, OOM, device loss, or overlay init failure) that must
/// surface without silently masking driver bugs.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum HeadlessGpuInitError {
    NoAdapter(String),
    Fatal(String),
}

impl HeadlessGpuInitError {
    #[doc(hidden)] pub fn into_message(self) -> String {
        match self {
            Self::NoAdapter(msg) | Self::Fatal(msg) => msg,
        }
    }
}

/// Classifies a [`crate::render::SurfaceSetupError`] from headless GPU setup: only a missing
/// adapter (`Failure::DeviceCreate` with a `"no GPU adapter:"` message, including when lazy
/// software-GL rescue is disallowed) maps to [`HeadlessGpuInitError::NoAdapter`]; shader
/// rejection, device loss, OOM, device creation failures, and unmatched `WGPU_ADAPTER_NAME` stay
/// [`HeadlessGpuInitError::Fatal`].
#[doc(hidden)] pub fn classify_headless_gpu_setup_error(
    err: crate::render::SurfaceSetupError,
) -> HeadlessGpuInitError {
    if err.kind == crate::gpu::fallback::Failure::DeviceCreate
        && crate::gpu::is_missing_adapter_error(&err.message)
    {
        HeadlessGpuInitError::NoAdapter(err.message)
    } else {
        HeadlessGpuInitError::Fatal(err.message)
    }
}

/// Whether `HeadlessCpu` (`CpuPainter`) is eligible for this headless run when no hard GPU host
/// feature is active.
#[doc(hidden)] pub const fn headless_cpu_eligible(
    has_any_comp: bool,
    has_gpu_sink: bool,
    has_initial_gpu: bool,
    has_cpu_boot: bool,
    is_hdr: bool,
) -> bool {
    !has_any_comp && !has_gpu_sink && !has_initial_gpu && !has_cpu_boot && !is_hdr
}

/// Evaluates whether headless GPU setup may rescue a Vulkan-less Linux host with a software GL
/// adapter (`llvmpipe`/`softpipe`/`swrast`).
#[doc(hidden)] pub fn allow_headless_software_gl(cpu_fallback_eligible: bool) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::render::Gpu::allow_lazy_software_gl(cpu_fallback_eligible)
    }
    #[cfg(target_arch = "wasm32")]
    {
        !cpu_fallback_eligible
    }
}

/// Logs and emits a `SurfaceCpuFallback` diagnostic when automatic headless GPU setup falls back
/// to `CpuPainter`.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn report_headless_cpu_fallback(gpu_error: &str) {
    let msg = format!(
        "headless GPU unavailable ({gpu_error}); falling back to CpuPainter"
    );
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Surface,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
        None,
        &msg,
    );
}

fn headless_painter_threads() -> usize {
    #[cfg(not(target_arch = "wasm32"))]
    {
        crate::window::cpu_first::painter_threads()
    }
    #[cfg(target_arch = "wasm32")]
    {
        1
    }
}

fn checked_bgra_len(wp: u32, hp: u32) -> Result<usize, String> {
    (wp as usize)
        .checked_mul(hp as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| format!("headless CPU target dimensions {wp}x{hp} overflow buffer size"))
}

const fn needs_gpu_bit(reason: NeedsGpu) -> u16 {
    let shift = match reason {
        NeedsGpu::LinearBlend => 0,
        NeedsGpu::NativeSurface => 1,
        NeedsGpu::SlugText => 2,
        NeedsGpu::LayerBlur => 3,
        NeedsGpu::ElementShader => 4,
        NeedsGpu::LayerMask => 5,
        NeedsGpu::LayerMotionBlur => 6,
        NeedsGpu::ScrollFadeBlur => 7,
        NeedsGpu::LayerDropShadow => 8,
        NeedsGpu::TurnedLayer => 9,
        NeedsGpu::BackdropBlur => 10,
        NeedsGpu::Effect => 11,
        NeedsGpu::OutlineGlyph => 12,
        NeedsGpu::UnknownKind => 13,
        NeedsGpu::Target => 14,
    };
    1u16 << shift
}

/// Retained CPU rasterizer and premultiplied BGRA8 target buffer for headless rendering.
#[doc(hidden)] pub struct HeadlessCpu {
    #[doc(hidden)] pub painter: CpuPainter,
    #[doc(hidden)] pub buffer: Vec<u8>,
    #[doc(hidden)] pub size: (u32, u32),
    logged_degraded: u16,
    #[doc(hidden)] pub overlay: Option<crate::input::keycaps::Overlay>,
    overlay_painter: Option<CpuPainter>,
    overlay_buffer: Vec<u8>,
}

impl HeadlessCpu {
    #[inline(never)]
    #[doc(hidden)] pub fn try_new(
        size: (f32, f32),
        scale: f32,
        args: &Args,
    ) -> Result<(Box<Self>, (u32, u32)), String> {
        #[cfg(any(test, feature = "test-hooks"))]
        super::super::run_pool::note_headless_cpu_init();

        let (wp, hp) = super::super::dims_px(size, scale);
        let len = checked_bgra_len(wp, hp)?;
        let overlay = if args.keys.is_some() || args.pointer {
            let mut ov = crate::input::keycaps::Overlay::try_new(
                size,
                scale,
                args.keys,
                args.keys_theme,
                args.pointer,
            )?;
            ov.set_srgb_blend(true);
            Some(ov)
        } else {
            None
        };
        Ok((
            Box::new(Self {
                painter: CpuPainter::new(headless_painter_threads()),
                buffer: vec![0u8; len],
                size: (wp, hp),
                logged_degraded: 0,
                overlay,
                overlay_painter: None,
                overlay_buffer: Vec::new(),
            }),
            (wp, hp),
        ))
    }

    /// Configures `rt` for CPU rendering (`RendererKind::Cpu`, CPU image backing, `fill_masks`)
    /// and clears any stale `El::cache()` residency entries from a previous renderer.
    #[doc(hidden)] pub fn attach_runtime(&self, rt: &mut RuntimeCore) {
        rt.set_renderer_kind(crate::RendererKind::Cpu);
        rt.set_gpu_adapter_info(None);
        attach_text(&mut rt.text.atlas);
        let had_caches = !rt.text.atlas.resident_caches.is_empty()
            || !rt.text.atlas.resident_cache_tiles.is_empty();
        if had_caches {
            rt.text.atlas.resident_caches.clear();
            rt.text.atlas.resident_cache_tiles.clear();
            rt.invalidate();
        }
    }

    #[doc(hidden)] pub fn resize(
        &mut self,
        logical_size: (f32, f32),
        scale: f32,
        wp: u32,
        hp: u32,
        args: &Args,
    ) -> Result<(), String> {
        if self.size != (wp, hp) {
            let len = checked_bgra_len(wp, hp)?;
            self.buffer = vec![0u8; len];
            self.size = (wp, hp);
            self.painter.forget();
            self.overlay_buffer.clear();
            if let Some(p) = self.overlay_painter.as_mut() {
                p.forget();
            }
        }
        if self.overlay.is_some() {
            let mut ov = crate::input::keycaps::Overlay::try_new(
                logical_size,
                scale,
                args.keys,
                args.keys_theme,
                args.pointer,
            )?;
            ov.set_srgb_blend(true);
            self.overlay = Some(ov);
        }
        Ok(())
    }

    #[doc(hidden)] pub fn forget(&mut self) {
        self.painter.forget();
        if let Some(p) = self.overlay_painter.as_mut() {
            p.forget();
        }
    }

    /// Fills any queued glyph masks on `rt` and returns `Some(hard_reason)` if `rt`'s current
    /// frame contains a non-degradable `NeedsGpu` blocker (`SlugText`, `OutlineGlyph`,
    /// `UnknownKind`) that requires promoting to `HeadlessGpu`.
    #[doc(hidden)] pub fn prepare_and_check_blocker(&mut self, rt: &mut RuntimeCore) -> Option<NeedsGpu> {
        if rt.text.atlas.has_pending_fills() {
            let _masks = StageGuard::enter(FrameStage::GlyphAtlas);
            self.painter.fill_masks(&mut rt.text.atlas);
        }
        let (wp, hp) = self.size;
        let clear = rt.clear_color_for([wp as f32, hp as f32]);
        let scene = build_scene(rt, (wp, hp), clear).degraded(true);
        scene.blocking_needs_gpu_cause().map(|(why, _)| why)
    }

    /// Paints `app` into the retained premultiplied BGRA8 buffer, routing CPU-capable compositors
    /// through `render_cpu_compositor` and returning whether the compositor requests another frame.
    #[doc(hidden)] pub fn paint_app(
        &mut self,
        app: &mut dyn super::super::app::HeadlessApp,
        dt: f64,
        update_ms: f64,
    ) -> Result<bool, NeedsGpu> {
        if !(app.has_compositor() && app.compositor_supports_cpu()) {
            return self.paint_runtime(app.rt_mut()).map(|()| false);
        }
        {
            let rt = app.rt_mut();
            if rt.text.atlas.has_pending_fills() {
                let _masks = StageGuard::enter(FrameStage::GlyphAtlas);
                self.painter.fill_masks(&mut rt.text.atlas);
            }
        }
        let (wp, hp) = self.size;
        let expected = (wp as usize).saturating_mul(hp as usize).saturating_mul(4);
        if self.buffer.len() != expected {
            self.buffer.resize(expected, 0);
            self.painter.forget();
        }
        let lcd = {
            let rt = app.rt();
            !rt.transparent && rt.text.atlas.lcd
        };
        let stride = wp as usize * 4;
        let outcome = {
            let _encode = StageGuard::enter(FrameStage::Encode);
            let first = app.render_cpu_compositor(crate::frame::compositor::CpuCompositorArgs {
                painter: &mut self.painter,
                pixels: &mut self.buffer,
                size: (wp, hp),
                stride,
                lcd,
                degraded: false,
                dt,
                update_ms,
            });
            match first.painted {
                Ok(_) => Ok((None, first.animating)),
                Err(why) if why.is_degradable() => {
                    let deg = app.render_cpu_compositor(crate::frame::compositor::CpuCompositorArgs {
                        painter: &mut self.painter,
                        pixels: &mut self.buffer,
                        size: (wp, hp),
                        stride,
                        lcd,
                        degraded: true,
                        dt,
                        update_ms,
                    });
                    match deg.painted {
                        Ok(_) => Ok((Some(why), deg.animating)),
                        Err(hard) => Err(hard),
                    }
                }
                Err(hard) => Err(hard),
            }
        };
        match outcome {
            Ok((degraded, animating)) => {
                if let Some(reason) = degraded {
                    self.log_degraded_once(reason);
                }
                self.painter.sync_resident_caches(&mut app.rt_mut().text.atlas.resident_caches);
                Ok(animating)
            }
            Err(hard) => Err(hard),
        }
    }

    /// Paints `rt` into the retained premultiplied BGRA8 buffer, retrying with
    /// `Scene::degraded(true)` and emitting a one-time diagnostic when a degradable `NeedsGpu`
    /// modifier is encountered. Returns `Err(hard)` only if a non-degradable blocker remains.
    #[doc(hidden)] pub fn paint_runtime(&mut self, rt: &mut RuntimeCore) -> Result<(), NeedsGpu> {
        if rt.text.atlas.has_pending_fills() {
            let _masks = StageGuard::enter(FrameStage::GlyphAtlas);
            self.painter.fill_masks(&mut rt.text.atlas);
        }
        let (wp, hp) = self.size;
        let expected = (wp as usize).saturating_mul(hp as usize).saturating_mul(4);
        if self.buffer.len() != expected {
            self.buffer.resize(expected, 0);
            self.painter.forget();
        }
        let clear = rt.clear_color_for([wp as f32, hp as f32]);
        let scene = build_scene(rt, (wp, hp), clear);
        let mut target = Target::new(&mut self.buffer, wp, hp);
        let painted = {
            let _encode = StageGuard::enter(FrameStage::Encode);
            match self.painter.paint(&scene, &mut target) {
                Ok(_) => Ok(None),
                Err(why) if why.is_degradable() => {
                    let degraded = scene.degraded(true);
                    match self.painter.paint(&degraded, &mut target) {
                        Ok(_) => Ok(Some(why)),
                        Err(hard) => Err(hard),
                    }
                }
                Err(hard) => Err(hard),
            }
        };
        match painted {
            Ok(degraded) => {
                if let Some(reason) = degraded {
                    self.log_degraded_once(reason);
                }
                self.painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
                Ok(())
            }
            Err(hard) => Err(hard),
        }
    }

    /// Answers any pending `Tx::capture_frame*` requests from the retained premultiplied BGRA8
    /// buffer.
    #[doc(hidden)] pub fn answer_captures(&self, rt: &mut RuntimeCore, scale: f32) {
        let captures = rt.take_frame_captures();
        if !captures.is_empty() {
            let stride = (self.size.0 as usize) * 4;
            crate::frame::capture::capture_cpu_buffer(
                &self.buffer,
                self.size,
                stride,
                scale,
                captures,
                &mut |id, res| rt.answer_frame_capture(id, res),
            );
        }
    }

    /// Advances the optional `--keys` / `--pointer` overlay without drawing (used when an
    /// intermediate frame skips rasterization).
    #[doc(hidden)] pub fn tick_overlay_only(&mut self, rt: &RuntimeCore, real_t: f64, dt: f64, dark: bool) {
        if let Some(ov) = self.overlay.as_mut() {
            let _mask = crate::frame::stage::mask_outer_scope();
            let surface_dark = rt.effective_color_scheme().surface_dark(rt.backdrop_dark(), dark);
            let _ = ov.frame(real_t, dt, surface_dark);
        }
    }

    /// Produces premultiplied BGRA8 bytes for the current frame, applying optional overlay fade
    /// opacity and `--keys` / `--pointer` overlay compositing without disturbing the retained
    /// `CpuPainter` buffer.
    #[doc(hidden)] pub fn compose_bgra(
        &mut self,
        rt: &RuntimeCore,
        real_t: f64,
        dt: f64,
        dark: bool,
        opacity: f32,
    ) -> Vec<u8> {
        let mut raw = self.buffer.clone();
        if opacity < 1.0 - 1e-4 {
            let factor = opacity.clamp(0.0, 1.0);
            for byte in &mut raw {
                *byte = (f32::from(*byte) * factor).round().clamp(0.0, 255.0) as u8;
            }
        }
        if let Some(ov) = self.overlay.as_mut() {
            let _mask = crate::frame::stage::mask_outer_scope();
            let surface_dark = rt.effective_color_scheme().surface_dark(rt.backdrop_dark(), dark);
            let ort = ov.frame(real_t, dt, surface_dark);
            if !ort.instances.is_empty() {
                let (wp, hp) = self.size;
                let painter = self.overlay_painter.get_or_insert_with(|| CpuPainter::new(1));
                if ort.text.atlas.has_pending_fills() {
                    painter.fill_masks(&mut ort.text.atlas);
                }
                let expected = (wp as usize).saturating_mul(hp as usize).saturating_mul(4);
                if self.overlay_buffer.len() != expected {
                    self.overlay_buffer.resize(expected, 0);
                    painter.forget();
                }
                let ov_scene = build_scene(ort.core(), (wp, hp), [0.0; 4]).lcd(false).degraded(true);
                if painter.paint(&ov_scene, &mut Target::new(&mut self.overlay_buffer, wp, hp)).is_ok() {
                    blend_premul_bgra_over(&mut raw, &self.overlay_buffer);
                }
            }
        }
        raw
    }

    /// Converts the current painted frame (with optional opacity and keycap overlay) from
    /// premultiplied BGRA8 to straight sRGB RGBA8 for PNG, video, strip, and `FrameSink` outputs.
    #[doc(hidden)] pub fn to_srgb_rgba8(
        &mut self,
        rt: &RuntimeCore,
        real_t: f64,
        dt: f64,
        dark: bool,
        opacity: f32,
    ) -> Vec<u8> {
        let raw = self.compose_bgra(rt, real_t, dt, dark, opacity);
        bgra_premul_to_straight_srgb_rgba8(raw)
    }

    fn log_degraded_once(&mut self, reason: NeedsGpu) {
        let bit = needs_gpu_bit(reason);
        if (self.logged_degraded & bit) != 0 {
            return;
        }
        self.logged_degraded |= bit;
        let msg = format!(
            "headless CpuPainter degraded GPU-only feature {} (set RUNE_CPU_FIRST=off to force GPU)",
            reason.name()
        );
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
            None,
            &msg,
        );
    }
}

fn build_scene(rt: &RuntimeCore, size: (u32, u32), clear: [f32; 4]) -> Scene<'_> {
    let mut scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, clear)
        .lcd(!rt.transparent && rt.text.atlas.lcd)
        .srgb_blend(rt.srgb_blend())
        .dither(rt.dither())
        .fade_stops(rt.fade_stops())
        .backdrop_filters(rt.backdrop_filters())
        .layer_render_effects(rt.layer_render_effects())
        .effect_backdrops(rt.effect_backdrops())
        .native_surfaces(!rt.surfaces.is_empty())
        .compositor(false)
        .font_smoothing(rt.font_smoothing());
    let spatial_nodes = rt.spatial_nodes();
    if !spatial_nodes.is_empty() { scene = scene.spatial_nodes(spatial_nodes); }
    scene
}

/// Converts premultiplied BGRA8 pixels from `CpuPainter` into straight sRGB RGBA8 pixels.
#[doc(hidden)] pub fn bgra_premul_to_straight_srgb_rgba8(raw: Vec<u8>) -> Vec<u8> {
    let mut rgba = crate::tooling::record::decode_readback_to_srgb_rgba8(
        raw,
        rune_gpu::TextureFormat::Bgra8Unorm,
        true,
    );
    crate::render::surface_alpha::premul_to_straight_rgba(&mut rgba, false, false);
    rgba
}

/// Composites premultiplied BGRA8 `src` over premultiplied BGRA8 `dst` in place.
fn blend_premul_bgra_over(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
        let sa = u16::from(s[3]);
        if sa == 0 {
            continue;
        }
        if sa == 255 {
            *d = *s;
            continue;
        }
        let inv = 255 - sa;
        for i in 0..4 {
            let out = u16::from(s[i]) + ((u16::from(d[i]) * inv + 127) / 255);
            d[i] = out.min(255) as u8;
        }
    }
}
