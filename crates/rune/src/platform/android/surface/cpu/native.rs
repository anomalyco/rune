//! Android `ANativeWindow` presenter for the `CpuPainter` fallback.

#![allow(unsafe_code)]

use std::mem::MaybeUninit;
use std::ptr;

use rune_core::android_ffi::ANativeWindow;

use crate::frame::clock::FrameClock;
use crate::frame::encoded::FrameReports;
use crate::frame::stage::{FrameStage, HostObservability, StageGuard};
use crate::platform::embed::EmbedFrame;
use crate::platform::embed_frame;
use crate::platform::target_hooks::AndroidDrawTarget;
use crate::render::cpu_boot::{CpuPainter, Scene, Target, attach_text};
use crate::time::Instant;

use super::super::ChoreographerTarget;
use super::super::choreographer::choreographer_wake_after_secs;
use super::super::telemetry::{
    clear_touch_latency, deliver_sync_touch_present, deliver_touch_drawn_unavailable,
    latch_touch_latency,
};
use super::{
    ANativeWindowBuffer, ARect, CopyPixelsError, WINDOW_FORMAT_RGBA_8888, WINDOW_FORMAT_RGBX_8888,
    copy_bgra_to_rgba_checked, sanitize_cpu_surface_size, validate_buffer_layout,
};

#[link(name = "android")]
unsafe extern "C" {
    fn ANativeWindow_setBuffersGeometry(
        window: *mut ANativeWindow,
        width: i32,
        height: i32,
        format: i32,
    ) -> i32;
    fn ANativeWindow_lock(
        window: *mut ANativeWindow,
        out_buffer: *mut ANativeWindowBuffer,
        in_out_dirty_bounds: *mut ARect,
    ) -> i32;
    fn ANativeWindow_unlockAndPost(window: *mut ANativeWindow) -> i32;
}

struct PaintDone {
    started: Instant,
    encoded: Option<Instant>,
    present_returned: Option<Instant>,
    submitted: Instant,
    update_ms: f64,
    animating: bool,
}

unsafe fn set_geometry(window: *mut ANativeWindow, width: u32, height: u32) -> Result<(), String> {
    let w_i32 =
        i32::try_from(width).map_err(|_| "Android CPU surface width overflows i32".to_owned())?;
    let h_i32 =
        i32::try_from(height).map_err(|_| "Android CPU surface height overflows i32".to_owned())?;
    // SAFETY: caller guarantees `window` is a valid live `ANativeWindow*`.
    let rc =
        unsafe { ANativeWindow_setBuffersGeometry(window, w_i32, h_i32, WINDOW_FORMAT_RGBA_8888) };
    if rc != 0 {
        return Err(format!(
            "ANativeWindow_setBuffersGeometry failed with status {rc}"
        ));
    }
    Ok(())
}

unsafe fn present_bgra_to_window(
    window: *mut ANativeWindow,
    src: &[u8],
    width: u32,
    height: u32,
    opaque: bool,
    geometry: &mut Option<(u32, u32)>,
) -> Result<(), String> {
    if window.is_null() {
        return Err("null ANativeWindow pointer".to_owned());
    }
    if width == 0 || height == 0 {
        return Err("zero-sized Android CPU surface".to_owned());
    }
    if *geometry != Some((width, height)) {
        // SAFETY: caller guarantees `window` is a valid live `ANativeWindow*`.
        unsafe { set_geometry(window, width, height)? };
        *geometry = Some((width, height));
    }
    let mut buf = ANativeWindowBuffer::zeroed();
    // SAFETY: `window` is a valid live `ANativeWindow*`, `buf` is valid writable storage for
    // `ANativeWindow_Buffer`, and null `inOutDirtyBounds` locks the full surface.
    let lock_rc = unsafe { ANativeWindow_lock(window, &mut buf, ptr::null_mut()) };
    if lock_rc != 0 {
        return Err(format!("ANativeWindow_lock failed with status {lock_rc}"));
    }
    let copy_res = validate_buffer_layout(
        width,
        height,
        buf.width,
        buf.height,
        buf.stride,
        buf.bits.is_null(),
        buf.format,
    )
    .and_then(|layout| {
        if src.len() < layout.src_total_bytes {
            return Err(CopyPixelsError::SourceTooSmall);
        }
        // SAFETY: `ANativeWindow_lock` returned 0, granting exclusive write access to
        // `buf.bits` until `ANativeWindow_unlockAndPost`. `validate_buffer_layout` verified
        // `buf.bits` is non-null, `buf.format` is 4-byte-per-pixel RGBA_8888 or RGBX_8888,
        // `buf.width > 0`, `buf.height > 0`, `buf.stride >= buf.width`, and
        // `layout.dst_total_bytes == buf.height * buf.stride * 4 <= isize::MAX` with no
        // integer overflow. `MaybeUninit<u8>` has alignment 1 and does not require the locked
        // native buffer or its row-stride padding to be initialized; `copy_bgra_to_rgba_checked`
        // writes only row pixels and never reads `dst`, and `src` is a disjoint Rust-owned buffer.
        let dst = unsafe {
            std::slice::from_raw_parts_mut(
                buf.bits.cast::<MaybeUninit<u8>>(),
                layout.dst_total_bytes,
            )
        };
        copy_bgra_to_rgba_checked(
            src,
            dst,
            layout,
            opaque || buf.format == WINDOW_FORMAT_RGBX_8888,
        );
        Ok(())
    });
    // SAFETY: `ANativeWindow_lock` returned 0 above and `dst` is no longer live; every
    // successful `ANativeWindow_lock` must be paired with `ANativeWindow_unlockAndPost`.
    let post_rc = unsafe { ANativeWindow_unlockAndPost(window) };
    copy_res.map_err(|err| err.to_string())?;
    if post_rc != 0 {
        return Err(format!(
            "ANativeWindow_unlockAndPost failed with status {post_rc}"
        ));
    }
    Ok(())
}

/// Shared CPU-rasterized Android surface backed by `CpuPainter` and `ANativeWindow_lock`.
pub(crate) struct CpuSurface {
    painter: CpuPainter,
    buffer: Vec<u8>,
    size_px: (u32, u32),
    geometry: Option<(u32, u32)>,
    window: *mut ANativeWindow,
    suspended: bool,
    active_page_slot: Option<usize>,
    surface_presented: bool,
    logged_degraded: bool,
}

impl CpuSurface {
    pub(crate) fn new() -> Self {
        Self {
            painter: CpuPainter::new(crate::window::cpu_first::painter_threads()),
            buffer: Vec::new(),
            size_px: (0, 0),
            geometry: None,
            window: ptr::null_mut(),
            suspended: true,
            active_page_slot: None,
            surface_presented: false,
            logged_degraded: false,
        }
    }

    /// Attaches a live `ANativeWindow*` owned by `Host` (no prior Vulkan swapchain may remain
    /// connected to it).
    ///
    /// # Safety
    /// `window` must be a valid `ANativeWindow*` kept alive until [`Self::detach_surface`] or
    /// drop.
    pub(crate) unsafe fn attach_native_window(
        &mut self,
        window: *mut ANativeWindow,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<((f32, f32), f32), String> {
        if window.is_null() {
            return Err("null ANativeWindow pointer".to_owned());
        }
        let (px, logical, applied_scale, suspended) = sanitize_cpu_surface_size(viewport, scale);
        if !suspended {
            // SAFETY: caller guarantees `window` is a valid live `ANativeWindow*`.
            unsafe { set_geometry(window, px.0, px.1)? };
            self.geometry = Some(px);
        } else {
            self.geometry = None;
        }
        self.window = window;
        self.size_px = px;
        self.suspended = suspended;
        self.surface_presented = false;
        self.painter.forget();
        Ok((logical, applied_scale))
    }

    pub(crate) fn resize(&mut self, viewport: (f32, f32), scale: f32) -> Option<((f32, f32), f32)> {
        let (px, logical, applied_scale, suspended) = sanitize_cpu_surface_size(viewport, scale);
        if suspended {
            self.suspended = true;
            return None;
        }
        if px != self.size_px {
            self.size_px = px;
            self.geometry = None;
            self.painter.forget();
        }
        self.suspended = false;
        Some((logical, applied_scale))
    }

    pub(crate) fn is_attached(&self) -> bool {
        !self.window.is_null()
    }

    pub(crate) fn detach_surface(&mut self) {
        self.window = ptr::null_mut();
        self.geometry = None;
        self.suspended = true;
        self.surface_presented = false;
        self.painter.forget();
    }

    pub(crate) fn note_active_page(&mut self, slot: usize) {
        if self.active_page_slot != Some(slot) {
            self.active_page_slot = Some(slot);
            self.painter.forget();
        }
    }

    pub(crate) fn trim_memory(&mut self, release_all: bool) {
        if release_all {
            self.buffer.clear();
            self.buffer.shrink_to_fit();
            self.painter.forget();
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn draw_page(
        &mut self,
        clock: &mut FrameClock,
        page: &mut dyn AndroidDrawTarget,
        transparent: bool,
        target: ChoreographerTarget,
        refresh_hz: Option<f64>,
        capture_sink: crate::frame::capture::ReplySink,
        frame_reports: &mut FrameReports,
        observability: &HostObservability,
        touch_latency: &mut Option<Box<crate::frame::stage::TouchLatencyTracker>>,
    ) -> Result<EmbedFrame, String> {
        if self.suspended || self.window.is_null() || self.size_px.0 == 0 || self.size_px.1 == 0 {
            return Ok(EmbedFrame::default());
        }
        let mut frame_scope = observability.enter_frame(frame_reports);
        let saved_attempt = frame_scope.saved_attempt();
        if frame_reports.wanted() {
            frame_reports.set_refresh(refresh_hz);
            frame_reports.set_pacing_code(target.pacing_code());
        }
        let result = self.step_paint_and_present(
            clock,
            page,
            transparent,
            target,
            capture_sink,
            frame_reports,
            touch_latency,
        );
        frame_scope.end();
        let outcome = match result {
            Ok(done) => {
                frame_reports.set_cache_counts(page.core().cache_counts());
                let sync_touch = deliver_touch_drawn_unavailable(touch_latency, frame_reports, done.encoded);
                let _frame_seq = frame_reports.drawn_with_present(
                    done.encoded,
                    done.present_returned,
                    target.expected_present,
                    done.started,
                    done.update_ms,
                    false,
                );
                deliver_sync_touch_present(frame_reports, sync_touch);
                page.run_on_frame_drawn();
                let rt = page.core();
                let cpu_us = done
                    .submitted
                    .saturating_duration_since(done.started)
                    .as_micros() as u64;
                let keep_ticking = done.animating
                    || rt.tooltip_fading()
                    || rt.stale()
                    || rt.has_pending_input()
                    || rt.has_pending_frame_captures()
                    || rt.live_pending()
                    || rt.text.async_fallbacks_ready();
                Ok(EmbedFrame {
                    drew: true,
                    animating: keep_ticking,
                    wake_after_secs: choreographer_wake_after_secs(
                        rt,
                        target.frame_start,
                        refresh_hz,
                        crate::time::now(),
                    ),
                    cpu_us,
                })
            }
            Err(err) => {
                clear_touch_latency(touch_latency);
                Err(err)
            }
        };
        frame_reports.end_attempt(saved_attempt);
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    fn step_paint_and_present(
        &mut self,
        clock: &mut FrameClock,
        page: &mut dyn AndroidDrawTarget,
        transparent: bool,
        target: ChoreographerTarget,
        capture_sink: crate::frame::capture::ReplySink,
        frame_reports: &mut FrameReports,
        touch_latency: &mut Option<Box<crate::frame::stage::TouchLatencyTracker>>,
    ) -> Result<PaintDone, String> {
        {
            let rt = page.core_mut();
            rt.transparent = transparent;
            if rt.renderer_kind() != crate::RendererKind::Cpu
                || rt.render_tier() != Some(crate::RenderTier::SoftwareCpu)
            {
                attach_text(&mut rt.text.atlas);
                rt.invalidate_text_atlas();
                rt.images.set_gpu_device_key(None);
                rt.images.invalidate();
                rt.invalidate();
                _ = rt.set_renderer_kind(crate::RendererKind::Cpu);
                _ = rt.set_render_tier(Some(crate::RenderTier::SoftwareCpu));
                _ = rt.set_gpu_adapter_info(None);
                _ = rt.reset_shader_statuses();
                self.painter.forget();
            }
        }
        frame_reports.latch_input();
        latch_touch_latency(touch_latency, frame_reports);
        let started = crate::time::now();
        let frame_time = target.frame_start.unwrap_or(started);
        let mut stepped = (false, 0.0, 0.0);
        {
            let _runtime = StageGuard::enter(FrameStage::Runtime);
            page.with_driver(&mut |rt, app| {
                stepped = embed_frame::step_and_flush_at(
                    clock, rt, app, frame_time, started, false, true,
                );
            });
        }
        let (animating, _dt, update_ms) = stepped;
        {
            let rt = page.core_mut();
            if rt.text.atlas.has_pending_fills() {
                let _glyph = StageGuard::enter(FrameStage::GlyphAtlas);
                _ = self.painter.fill_masks(&mut rt.text.atlas);
            }
        }
        let (w, h) = self.size_px;
        let byte_len = usize::try_from(w)
            .ok()
            .and_then(|w| w.checked_mul(usize::try_from(h).ok()?))
            .and_then(|px| px.checked_mul(4))
            .filter(|&n| n <= isize::MAX as usize)
            .ok_or_else(|| "Android CPU backing buffer size overflow".to_owned())?;
        if self.buffer.len() != byte_len {
            if let Some(extra) = byte_len.checked_sub(self.buffer.len()) {
                self.buffer
                    .try_reserve(extra)
                    .map_err(|_| "failed to allocate Android CPU backing buffer".to_owned())?;
            }
            self.buffer.resize(byte_len, 0);
            self.painter.forget();
        }
        let painted = {
            let rt = page.core();
            let mut scene = Scene::new(
                &rt.instances,
                &rt.text.atlas,
                &rt.images,
                (w, h),
                rt.clear_color_for([w as f32, h as f32]),
            )
            .lcd(!transparent && rt.text.atlas.lcd)
            .srgb_blend(rt.srgb_blend())
            .dither(rt.dither())
            .fade_stops(rt.fade_stops())
            .backdrop_filters(rt.backdrop_filters())
            .layer_render_effects(rt.layer_render_effects())
            .effect_backdrops(rt.effect_backdrops())
            .native_surfaces(!rt.surfaces.is_empty())
            .compositor(page.has_compositor())
            .font_smoothing(rt.font_smoothing());
            let spatial_nodes = rt.spatial_nodes();
            if !spatial_nodes.is_empty() { scene = scene.spatial_nodes(spatial_nodes); }
            let _encode = StageGuard::enter(FrameStage::Encode);
            match self
                .painter
                .paint(&scene, &mut Target::new(&mut self.buffer, w, h))
            {
                Ok(painted) => painted,
                Err(why) if why.is_degradable() => {
                    if !self.logged_degraded {
                        self.logged_degraded = true;
                        rune_core::eprintln_lossy!(
                            "rune: android CPU fallback degraded GPU-only feature ({})",
                            why.name()
                        );
                    }
                    let degraded = scene.degraded(true);
                    self.painter
                        .paint(&degraded, &mut Target::new(&mut self.buffer, w, h))
                        .map_err(|blk| {
                            format!("CPU renderer cannot paint frame ({})", blk.name())
                        })?
                }
                Err(why) => {
                    return Err(format!("CPU renderer cannot paint frame ({})", why.name()));
                }
            }
        };
        let stride_bytes = (w as usize) * 4;
        {
            let rt = page.core_mut();
            self.painter
                .sync_resident_caches(&mut rt.text.atlas.resident_caches);
            rt.record_presented_damage_u32(&painted.rects);
            let captures = rt.take_frame_captures();
            if !captures.is_empty() {
                let mut send = |id, res| capture_sink.send(id, res);
                crate::frame::capture::capture_cpu_buffer(
                    &self.buffer,
                    (w, h),
                    stride_bytes,
                    rt.env.scale,
                    captures,
                    &mut send,
                );
            }
        }
        let encoded = frame_reports.stamp();
        if !self.surface_presented || !painted.rects.is_empty() {
            // SAFETY: `self.window` is a valid live `ANativeWindow*` guaranteed by
            // `attach_native_window` until `detach_surface`.
            unsafe {
                present_bgra_to_window(
                    self.window,
                    &self.buffer,
                    w,
                    h,
                    !transparent,
                    &mut self.geometry,
                )?;
            }
            self.surface_presented = true;
        }
        let submitted = crate::time::now();
        let present_returned = frame_reports.stamp();
        let rt = page.core_mut();
        clock.presented_core(rt, submitted);
        rt.interaction_presented(submitted, target.expected_present);
        Ok(PaintDone {
            started,
            encoded,
            present_returned,
            submitted,
            update_ms,
            animating,
        })
    }
}
