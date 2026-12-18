//! Document band sizing, canvas physical-pixel resize, surface reconfiguration, and resize redraw
//! microtask scheduling for `platform::web`.

use std::{cell::Cell, rc::Rc};
use wasm_bindgen::JsCast;
use rune_window::{event_loop::EventLoopProxy, platform::web::WindowExtWebSys, window::Window};
use super::{Running, Wake, gpu, large_viewport, web_math};

/// The overscan a page's canvas carries above and below the window, in CSS points: the distance
/// the browser's compositor can scroll before Rune has to draw a new band.
const SKIRT: f32 = 256.0;

/// The largest texture side a canvas may have before a GPU says: WebGPU's default limit.
pub(super) const CPU_MAX_DIM: u32 = 8192;

/// Target geometry and format options for probing a detached WebGPU `<canvas>` before locking the
/// host `<canvas>` to `"webgpu"`.
#[derive(Clone, Copy)]
pub(super) struct ProbeTarget {
    /// Fallback physical size used only if live CSS geometry is unavailable (`0`) after
    /// `adapter.request_device(...)` resolves.
    pub(super) known_size: Option<(u32, u32)>,
    pub(super) spec_size: (f32, f32),
    pub(super) fallback_scale: f32,
    pub(super) fallback_inner_size: (u32, u32),
    pub(super) embedded: bool,
    pub(super) fit_height: bool,
    pub(super) document: bool,
    pub(super) srgb_blend: bool,
    pub(super) transparent: bool,
}

impl ProbeTarget {
    /// Captures static probe options and fallback window metrics before spawning an async WebGPU
    /// setup or recovery task; live DPR, viewport, CSS box, and document view height are sampled
    /// freshly inside [`Self::resolve_size`] after `adapter.request_device(...)` resolves.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn from_window(
        window: &Window,
        known_size: Option<(u32, u32)>,
        spec_size: (f32, f32),
        embedded: bool,
        fit_height: bool,
        document: bool,
        srgb_blend: bool,
        transparent: bool,
    ) -> Self {
        let fallback_scale = web_math::viewport_keyboard::sanitize_device_scale(window.scale_factor() as f32);
        let inner = window.inner_size();
        Self {
            known_size,
            spec_size,
            fallback_scale,
            fallback_inner_size: (inner.width, inner.height),
            embedded,
            fit_height,
            document,
            srgb_blend,
            transparent,
        }
    }

    /// Samples fresh live DPR, viewport, CSS box, hidden/detached state, and document view height
    /// once `max_dim` is known so any resize or DPR change during async device init probes the
    /// current target size.
    pub(super) fn resolve_size(self, canvas: &web_sys::HtmlCanvasElement, max_dim: u32) -> (u32, u32) {
        let fallback_scale = web_math::viewport_keyboard::sanitize_device_scale(self.fallback_scale);
        let base_scale = live_device_pixel_ratio().unwrap_or(fallback_scale);
        let live_inner_css = live_window_inner_css();
        let css = (canvas.client_width().max(0) as f32, canvas.client_height().max(0) as f32);
        let scale = if web_math::viewport_keyboard::pinch_scale_eligible(
            self.embedded,
            self.document,
            self.fit_height,
            true,
        ) {
            let css_for_pinch = if css.0 > 0.0 && css.1 > 0.0 {
                css
            } else {
                live_inner_css.unwrap_or((
                    self.fallback_inner_size.0 as f32 / fallback_scale,
                    self.fallback_inner_size.1 as f32 / fallback_scale,
                ))
            };
            web_math::viewport_keyboard::pinched_surface_scale(
                base_scale,
                super::platform::visual_viewport_scale(),
                css_for_pinch,
                max_dim,
            )
        } else {
            base_scale
        };
        let rescaled_fallback = web_math::viewport_keyboard::rescale_physical_size(
            self.fallback_inner_size,
            fallback_scale,
            scale,
        );
        let inner_w = match live_inner_css {
            Some((iw, _)) => (iw as f64 * scale as f64).round().clamp(1.0, u32::MAX as f64) as u32,
            None => rescaled_fallback.0,
        };
        let inner_h = if self.fit_height {
            if css.1 > 0.0 {
                (css.1 as f64 * scale as f64).round().clamp(1.0, u32::MAX as f64) as u32
            } else {
                0
            }
        } else {
            match live_inner_css {
                Some((_, ih)) => (ih as f64 * scale as f64).round().clamp(1.0, u32::MAX as f64) as u32,
                None => rescaled_fallback.1,
            }
        };
        let inner = (inner_w, inner_h);
        let (document_view_css, document_skirt) = if self.document {
            let (_, band) = web_math::viewport_keyboard::resolve_document_band_css(
                large_viewport(),
                live_inner_css.map(|(_, ih)| ih),
                None,
                self.fallback_inner_size.1,
                fallback_scale,
                self.known_size.is_some(),
                scale,
                SKIRT,
                max_dim,
            );
            (Some(band), 0.0)
        } else {
            (None, SKIRT)
        };
        let known_physical = self.known_size.map(|ks| {
            web_math::viewport_keyboard::rescale_physical_size(ks, fallback_scale, scale)
        });
        let hidden_or_detached = super::health::canvas_hidden_or_detached(canvas);
        web_math::startup::resolve_webgpu_probe_size(web_math::startup::WebGpuProbeSizeInput {
            known_physical,
            hidden_or_detached,
            css,
            inner,
            spec: self.spec_size,
            scale,
            fit_height: self.fit_height,
            document_view_css,
            document_skirt,
            max_dim,
        })
    }
}

/// The frame a resize owes, drawn in a microtask (`web_math::step_resize_redraw`).
#[derive(Clone)]
pub(super) struct ResizeRedraw {
    proxy: EventLoopProxy<Wake>,
    event: Wake,
    state: Rc<Cell<web_math::ResizeRedraw>>,
}

impl ResizeRedraw {
    pub(super) fn new(proxy: EventLoopProxy<Wake>) -> Self {
        Self::new_event(proxy, Wake::ResizeRedraw)
    }

    pub(super) fn new_event(proxy: EventLoopProxy<Wake>, event: Wake) -> Self {
        Self { proxy, event, state: Rc::default() }
    }

    pub(super) fn step(&self, event: web_math::ResizeRedrawEvent) -> Option<web_math::ResizeRedrawEffect> {
        let mut state = self.state.get();
        let effect = web_math::step_resize_redraw(&mut state, event).into_iter().next();
        self.state.set(state);
        effect
    }

    pub(super) fn resized(&self) {
        if self.step(web_math::ResizeRedrawEvent::Resized) != Some(web_math::ResizeRedrawEffect::QueueMicrotask) { return; }
        let proxy = std::panic::AssertUnwindSafe(self.proxy.clone());
        let event = self.event;
        let callback = wasm_bindgen::closure::Closure::once_into_js(move || {
            let std::panic::AssertUnwindSafe(proxy) = proxy;
            if !super::panic_hook::is_panicked() {
                proxy.send_event(event).ok();
            }
        });
        match web_sys::window() {
            Some(window) => window.queue_microtask(callback.unchecked_ref()),
            None => { self.step(web_math::ResizeRedrawEvent::Drawing); }
        }
    }

    /// The microtask ran: whether the frame is still owed.
    pub(super) fn fired(&self) -> bool {
        self.step(web_math::ResizeRedrawEvent::Fired) == Some(web_math::ResizeRedrawEffect::Draw)
    }
}

impl Running {
    fn max_dim(&self) -> u32 {
        self.draw.gpu().map_or(CPU_MAX_DIM, |side| side.gpu.device.limits().max_texture_dimension_2d.max(1))
    }

    pub(super) fn pinch_zoom_eligible(&self) -> bool {
        web_math::viewport_keyboard::pinch_scale_eligible(
            self.embedded,
            self.document,
            self.input.fit_height,
            matches!(self.draw, super::gpu::Draw::Gpu(_)),
        )
    }

    pub(super) fn current_device_scale(&self, window: &Window) -> f32 {
        let win_scale = web_math::viewport_keyboard::sanitize_device_scale(window.scale_factor() as f32);
        live_device_pixel_ratio().unwrap_or_else(|| {
            if self.input.device_scale.is_finite() && self.input.device_scale > 0.0 {
                web_math::viewport_keyboard::sanitize_device_scale(self.input.device_scale)
            } else {
                win_scale
            }
        })
    }

    pub(super) fn resize_surface(&mut self, window: &Window, size: rune_window::dpi::PhysicalSize<u32>, scale: f32) {
        let _ = self.resize_surface_changed(window, size, scale);
    }

    pub(super) fn resize_surface_changed(&mut self, window: &Window, size: rune_window::dpi::PhysicalSize<u32>, scale: f32) -> bool {
        let prev_device_scale =
            web_math::viewport_keyboard::sanitize_device_scale(self.input.device_scale);
        let base_scale = if scale.is_finite() && scale > 0.0 {
            web_math::viewport_keyboard::sanitize_device_scale(scale)
        } else {
            self.current_device_scale(window)
        };
        self.input.device_scale = base_scale;
        let max_dim = self.max_dim();
        let doc_band = self.document.then(|| {
            let rt = self.app.rt();
            let pw = rt.page_window().1;
            let last_view = (pw.is_finite()
                && pw > 0.0
                && pw < rt.window_viewport().1 - 0.5
                && (pw - rt.viewport.1).abs() > 0.5)
                .then_some(pw);
            let view_fallback_scale = if window.inner_size().height == self.size.1 {
                prev_device_scale
            } else {
                base_scale
            };
            band_css_for_scale(window, base_scale, view_fallback_scale, last_view, true, max_dim)
        });
        let raw_css_rect = window.html_canvas().map(|c| {
            let r = c.get_bounding_client_rect();
            (r.width() as f32, r.height() as f32)
        });
        let (reported_size, css_rect) = match doc_band {
            Some((_, band)) => match raw_css_rect {
                Some((w, _)) if w.is_finite() && w > 0.0 => {
                    if band.is_finite() && band > 0.0 {
                        let band_px = (band as f64 * base_scale as f64)
                            .round()
                            .clamp(1.0, u32::MAX as f64) as u32;
                        ((size.width, band_px), Some((w, band)))
                    } else {
                        ((size.width, 0), Some((w, 0.0)))
                    }
                }
                _ => ((size.width, size.height), raw_css_rect),
            },
            None => {
                let css = raw_css_rect.or_else(|| {
                    (!self.embedded && !self.input.fit_height)
                        .then(live_window_inner_css)
                        .flatten()
                });
                ((size.width, size.height), css)
            }
        };
        let normalized_reported =
            web_math::viewport_keyboard::normalize_reported_physical_for_dpr(
                reported_size,
                css_rect,
                self.size,
                prev_device_scale,
                base_scale,
            );
        let Some(geom) = web_math::viewport_keyboard::resolve_web_surface_geometry(
            normalized_reported,
            css_rect,
            base_scale,
            self.input.pinch_scale,
            self.pinch_zoom_eligible(),
            max_dim,
        ) else {
            let was_suspended = self.suspended;
            self.suspended = true;
            self.frame_reports.clear_input();
            self.last_presented = None;
            if let Some(side) = self.draw.gpu_mut() {
                side.damage.reset();
                side.renderer.disarm_pose();
                let _ = gpu::unconfigure_surface(side);
            }
            self.reset_idle_surface();
            if let Some(cpu) = self.draw.cpu_mut() { cpu.on_host_resized(); }
            return !was_suspended;
        };
        let was_suspended = self.suspended;
        self.suspended = false;
        let prev_size = self.size;
        let prev_scale = self.app.rt().window_scale();
        let prev_vp = self.app.rt().window_viewport();
        let next = geom.physical;
        let document = self.document;
        let hidden = !self.shared.is_visible();
        let occluded = self.raf_wake.is_occluded();
        let hover_none = super::hover_none();
        let scale_changed = (geom.scale - prev_scale).abs() > 1e-6;
        let mut reconfigured = false;
        if let Some(side) = self.draw.gpu_mut() {
            let current = (side.config.width, side.config.height);
            let preserve_doc_height = document
                && web_math::viewport_keyboard::should_preserve_document_surface_height(
                    current,
                    next,
                    prev_scale,
                    geom.scale,
                    hover_none,
                    hidden || occluded || was_suspended,
                    max_dim,
                );
            match web_math::plan_web_surface_resize(
                side.backend,
                current,
                next,
                preserve_doc_height,
                hidden,
                occluded,
                gpu::surface_health(side),
            ) {
                web_math::WebResizeSurfaceAction::Configure { size: kept } => {
                    gpu::on_resized(side);
                    side.config.width = kept.0;
                    side.config.height = kept.1;
                    side.damage.reset();
                    side.renderer.disarm_pose();
                    gpu::configure_surface(side);
                    self.last_presented = None;
                    reconfigured = true;
                }
                web_math::WebResizeSurfaceAction::DeferConfigureWhileCovered { size: kept } => {
                    side.config.width = kept.0;
                    side.config.height = kept.1;
                    side.damage.reset();
                    side.renderer.disarm_pose();
                    gpu::on_covered_resized(side);
                    self.last_presented = None;
                    reconfigured = true;
                }
                web_math::WebResizeSurfaceAction::Keep => {
                    if scale_changed || current != prev_size {
                        side.damage.reset();
                        side.renderer.disarm_pose();
                        self.last_presented = None;
                    }
                }
            }
            self.size = (side.config.width, side.config.height);
            if reconfigured { self.reset_idle_surface(); }
        } else {
            if self.size != next || scale_changed { self.last_presented = None; }
            if let Some(cpu) = self.draw.cpu_mut() { cpu.on_host_resized(); }
            self.size = next;
        }
        let (actual_viewport, doc_sync) = match doc_band {
            Some((view, target_band)) => {
                let sync = web_math::viewport_keyboard::reconcile_document_surface_viewport(
                    geom,
                    self.size,
                    target_band,
                );
                set_band_height(window, sync.band_css);
                (sync.viewport, Some((sync.band_css, view)))
            }
            None => (geom.viewport, None),
        };
        // Update viewport/scale before `set_band` so `snap_band` snaps `page.top` to the new DPR.
        self.set_surface_viewport(actual_viewport, geom.scale);
        let band_moved = doc_sync.is_some_and(|(band, view)| self.app.rt_mut().set_band(band, view));
        was_suspended
            || reconfigured
            || band_moved
            || self.size != prev_size
            || (geom.scale - prev_scale).abs() > 1e-4
            || (actual_viewport.0 - prev_vp.0).abs() > 1e-3
            || (actual_viewport.1 - prev_vp.1).abs() > 1e-3
    }

    /// Re-evaluates backing-store physical size and viewport scale after a GPU/CPU mode
    /// transition (or cold start while already pinch-zoomed), returning `true` when changed.
    pub(super) fn sync_surface_scale(&mut self, window: &Window) -> bool {
        let scale = self.current_device_scale(window);
        self.resize_surface_changed(window, window.inner_size(), scale)
    }

    /// Clears a suspended `0x0` state when the canvas now has a visible, non-zero layout box
    /// (for example after a transient `0x0` startup or reveal before `ResizeObserver` fires).
    pub(in crate::platform::web) fn resume_if_laid_out(&mut self, window: &Window) -> bool {
        if !self.suspended {
            return false;
        }
        let Some(c) = window.html_canvas() else { return false };
        let css = (c.client_width().max(0) as f32, c.client_height().max(0) as f32);
        if web_math::initial_web_suspended(
            super::health::canvas_hidden_or_detached(&c),
            css,
            self.input.fit_height,
        ) {
            return false;
        }
        let _ = self.sync_surface_scale(window);
        !self.suspended
    }

    /// Unconfigures this canvas's WebGPU `GPUCanvasContext` if configured, invalidating cached
    /// presentation state so the next visible reveal forces a full repaint.
    pub(in crate::platform::web) fn unconfigure_webgpu_surface(&mut self) -> bool {
        if let Some(side) = self.draw.gpu_mut()
            && gpu::unconfigure_surface(side)
        {
            self.frame_touch.mark_full();
            self.last_presented = None;
            self.reset_idle_surface();
            return true;
        }
        false
    }

    /// Reconfigures an intentionally unconfigured WebGPU surface and marks a full repaint.
    pub(in crate::platform::web) fn reconfigure_webgpu_surface(&mut self) {
        if let Some(side) = self.draw.gpu_mut()
            && gpu::is_unconfigured(side)
        {
            side.damage.reset();
            side.renderer.disarm_pose();
            gpu::configure_surface(side);
            self.frame_touch.mark_full();
            self.last_presented = None;
            self.reset_idle_surface();
        }
    }

    /// Resets the idle WebGPU swap-buffer reclaim state machine back to `Cold`.
    #[inline]
    pub(in crate::platform::web) fn reset_idle_surface(&mut self) {
        let _ = web_math::idle_surface::step_idle_surface(
            &mut self.idle_surface,
            web_math::idle_surface::IdleSurfaceEvent::Reset,
            self.idle_surface_config,
        );
    }

    /// Recomputes `idle_surface_config` for the active draw backend and resets `idle_surface`
    /// whenever the surface/device changes or leaves WebGPU.
    pub(in crate::platform::web) fn sync_idle_surface_config(&mut self) {
        let is_webgpu = !self.gpu_device_lost
            && self.draw.gpu().is_some_and(|s| {
                s.backend == rune_gpu::Backend::BrowserWebGpu && !s.gpu.is_lost()
            });
        self.idle_surface_config = web_math::idle_surface::resolve_web_idle_surface_reconfigure(
            self.idle_surface_after,
            None,
            is_webgpu,
            super::health::is_chromium_browser(),
            super::app::read_idle_surface_reconfigure_override(),
        );
        self.reset_idle_surface();
    }

    #[inline]
    fn live_webgpu_draw(&self) -> bool {
        !self.gpu_device_lost
            && matches!(
                &self.draw,
                gpu::Draw::Gpu(side)
                    if side.backend == rune_gpu::Backend::BrowserWebGpu && !side.gpu.is_lost()
            )
    }

    #[inline]
    fn step_idle_surface(&mut self, event: web_math::idle_surface::IdleSurfaceEvent) -> bool {
        web_math::idle_surface::step_idle_surface(
            &mut self.idle_surface,
            event,
            self.idle_surface_config,
        )
        .into_iter()
        .any(|e| e == web_math::idle_surface::IdleSurfaceEffect::RequestRedraw)
    }

    /// Whether the host browser document currently reports focus (`true` if unavailable).
    #[inline]
    pub(in crate::platform::web) fn document_has_focus() -> bool {
        web_sys::window()
            .and_then(|w| w.document())
            .is_none_or(|d| d.has_focus().unwrap_or(true))
    }

    /// Records a clean WebGPU frame presentation at `now` on `configure_gen`.
    #[inline]
    pub(in crate::platform::web) fn note_idle_surface_presented(
        &mut self,
        now: crate::time::Instant,
        configure_gen: u64,
    ) {
        let _ = self.step_idle_surface(web_math::idle_surface::IdleSurfaceEvent::Presented {
            now,
            configure_gen,
            window_focused: Self::document_has_focus(),
        });
    }

    /// Advances the idle surface timer at `now` on a live visible WebGPU canvas, returning `true`
    /// when reclaim transitioned to `PendingReclaim` and needs an uncapped `rAF` redraw.
    #[inline]
    pub(in crate::platform::web) fn step_idle_surface_tick(
        &mut self,
        now: crate::time::Instant,
    ) -> bool {
        if !self.live_webgpu_draw() {
            return false;
        }
        self.step_idle_surface(web_math::idle_surface::IdleSurfaceEvent::Tick { now })
    }

    /// Wake deadline for automatic idle WebGPU swap-buffer reconfiguration (`None` unless live
    /// `Draw::Gpu(BrowserWebGpu)` and armed).
    #[inline]
    pub(in crate::platform::web) fn idle_surface_wake_deadline(
        &self,
        paced: bool,
        idle: bool,
        now: crate::time::Instant,
    ) -> Option<crate::time::Instant> {
        if !self.live_webgpu_draw() {
            return None;
        }
        self.idle_surface.wake_deadline(paced, idle, now)
    }

    /// Handles browser window focus/blur on a WebGPU canvas: unconfigures directly when blurring
    /// an already-covered surface, or pauses/re-arms automatic idle reclaim when visible without
    /// requesting an immediate redraw.
    pub(in crate::platform::web) fn on_window_focus_changed(
        &mut self,
        focused: bool,
        now: crate::time::Instant,
    ) {
        if !self.idle_surface_config.allow_release || !self.live_webgpu_draw() {
            return;
        }
        let covered = web_math::web_surface_covered(
            !self.shared.is_visible(),
            self.suspended,
            self.raf_wake.is_occluded(),
        );
        if covered {
            if !focused {
                if self.unconfigure_webgpu_surface() {
                    self.note_covered_dirty();
                }
                self.reset_idle_surface();
            }
            return;
        }
        let event = if focused {
            web_math::idle_surface::IdleSurfaceEvent::WindowFocused { now }
        } else {
            web_math::idle_surface::IdleSurfaceEvent::WindowBlurred
        };
        let _ = self.step_idle_surface(event);
    }

    /// Handles explicit `AppHandle::release_surface_buffers` /
    /// `IslandHandle::release_surface_buffers`: unconfigures directly if already covered, or
    /// queues `PendingReclaim` + uncapped `rAF` on a visible multi-buffer WebGPU surface.
    pub(in crate::platform::web) fn request_release_surface_buffers(&mut self, window: &Window) {
        if !self.idle_surface_config.allow_release || !self.live_webgpu_draw() {
            return;
        }
        let covered = web_math::web_surface_covered(
            !self.shared.is_visible(),
            self.suspended,
            self.raf_wake.is_occluded(),
        );
        if covered {
            if self.unconfigure_webgpu_surface() {
                self.note_covered_dirty();
            }
            self.reset_idle_surface();
            return;
        }
        if self.step_idle_surface(web_math::idle_surface::IdleSurfaceEvent::ReleaseRequested) {
            self.request_redraw_uncapped(window);
        }
    }

    /// Runs at the top of browser `rAF` (`RedrawRequested`): if `PendingReclaim` is active for a
    /// live, visible, non-zero, drawable WebGPU surface whose `configure_gen` still matches,
    /// resets damage/pose, synchronously reconfigures it in place (without a preceding
    /// `unconfigure()`), and forces a whole-frame repaint in this exact `rAF`. Returns
    /// `(reclaimed, touch_was_untouched)`.
    pub(in crate::platform::web) fn prepare_idle_surface_reclaim_in_raf(&mut self) -> (bool, bool) {
        let touch_was_untouched = self.frame_touch.is_untouched();
        if !self.idle_surface.is_pending_reclaim() {
            return (false, false);
        }
        let covered = web_math::web_surface_covered(
            !self.shared.is_visible(),
            self.suspended,
            self.raf_wake.is_occluded(),
        );
        if covered {
            if self.unconfigure_webgpu_surface() {
                self.note_covered_dirty();
            }
            self.reset_idle_surface();
            return (false, false);
        }
        let current_gen = match &self.draw {
            gpu::Draw::Gpu(side)
                if !self.gpu_device_lost
                    && side.backend == rune_gpu::Backend::BrowserWebGpu
                    && !side.gpu.is_lost()
                    && side.config.width > 0
                    && side.config.height > 0
                    && gpu::surface_health(side).can_draw() =>
            {
                side.surface_generation()
            }
            _ => {
                self.reset_idle_surface();
                return (false, false);
            }
        };
        let reconfigure = web_math::idle_surface::step_idle_surface(
            &mut self.idle_surface,
            web_math::idle_surface::IdleSurfaceEvent::BeginRafReclaim {
                current_gen,
                window_focused: Self::document_has_focus(),
            },
            self.idle_surface_config,
        )
        .into_iter()
        .any(|e| e == web_math::idle_surface::IdleSurfaceEffect::ReconfigureNow);
        if !reconfigure {
            return (false, false);
        }
        if let gpu::Draw::Gpu(side) = &mut self.draw {
            side.damage.reset();
            side.renderer.disarm_pose();
            gpu::configure_surface(side);
        }
        self.frame_touch.mark_full();
        self.last_presented = None;
        self.clear_retained_present_pending();
        (true, touch_was_untouched)
    }

    /// Whether a `rAF` frame that just performed an idle WebGPU surface reclaim has zero pending
    /// app work (no input, due timers, animation, dirty/stale state, captures, pending fonts, or
    /// compositor / in-canvas work) so `WebFrameHost::step_runtime` can hold the clock and repaint
    /// the retained frame directly without invoking `AppSpec::poll`.
    pub(in crate::platform::web) fn can_skip_poll_on_pure_reclaim(
        &self,
        now: crate::time::Instant,
        had_input: bool,
    ) -> bool {
        let rt = self.app.rt();
        let timer_due = rt.wall_start.is_some_and(|start| {
            let elapsed = now.saturating_duration_since(start).as_secs_f64();
            self.merged_wake_deadline()
                .is_some_and(|d| d <= elapsed + 1e-4)
        });
        !had_input
            && !timer_due
            && rt.stats.commits > 0
            && !rt.animating
            && !rt.stale()
            && !rt.needs_commit()
            && !rt.patch_pending()
            && !rt.live_pending()
            && !rt.host.urgent_frame
            && !rt.keys_queued()
            && !rt.drag_ends_pending()
            && !rt.has_pending_frame_captures()
            && !rt.has_pending_subtree_captures()
            && !rt.has_pending_after_presented()
            && !rt.text.families_behind()
            && !rt.text.full_faces_behind()
            && !rt.text.async_fallbacks_ready()
            && !rt.has_busy_retained_layers()
            && !self.app.compositor_animating()
            && !self.in_canvas.wants_redraw()
            && !self.native_views.has_pending_focus_events()
    }

    /// Reconfigures an unconfigured WebGPU surface once the canvas is visible and non-zero.
    pub(in crate::platform::web) fn ensure_webgpu_surface_configured(&mut self) {
        let covered = web_math::web_surface_covered(
            !self.shared.is_visible(),
            self.suspended,
            self.raf_wake.is_occluded(),
        );
        if !covered {
            self.reconfigure_webgpu_surface();
        }
    }

    /// Puts a page's canvas where the band it just drew starts in the document. The browser's
    /// compositor scrolls those pixels itself, at its own rate, until the window nears the band's
    /// edge and the next frame draws a new one.
    pub(super) fn sync_band(&mut self, window: &Window) {
        if !self.document { return; }
        let top = self.app.rt().page_offset();
        if self.band == Some(top) { return; }
        self.band = Some(top);
        if let Some(canvas) = window.html_canvas() {
            canvas.style().set_property("transform", super::page::fmt_translate_y(top).as_str()).ok();
        }
    }
}

fn live_device_pixel_ratio() -> Option<f32> {
    web_sys::window()
        .map(|w| w.device_pixel_ratio() as f32)
        .filter(|s| s.is_finite() && *s > 0.0)
        .map(web_math::viewport_keyboard::sanitize_device_scale)
}

fn live_window_inner_css() -> Option<(f32, f32)> {
    web_sys::window().and_then(|w| {
        let iw = w.inner_width().ok()?.as_f64()? as f32;
        let ih = w.inner_height().ok()?.as_f64()? as f32;
        (iw.is_finite() && ih.is_finite() && iw > 0.0 && ih > 0.0).then_some((iw, ih))
    })
}

/// A page's band in CSS points: `view`, how much of the document the window shows at once, and
/// `band`, the canvas that covers it. The view height is the *largest* viewport (`100lvh`), so a
/// phone's toolbar coming and going never changes the band. The skirt is clamped so the texture
/// stays inside the device's limit; a viewport already at the limit has no skirt.
pub(super) fn band_css(window: &Window, scale: f32, max_dim: u32) -> (f32, f32) {
    band_css_for_scale(window, scale, scale, None, false, max_dim)
}

fn band_css_for_scale(
    window: &Window,
    scale: f32,
    fallback_scale: f32,
    last_view_css: Option<f32>,
    canvas_is_band: bool,
    max_dim: u32,
) -> (f32, f32) {
    web_math::viewport_keyboard::resolve_document_band_css(
        large_viewport(),
        live_window_inner_css().map(|(_, ih)| ih),
        last_view_css,
        window.inner_size().height,
        fallback_scale,
        canvas_is_band,
        scale,
        SKIRT,
        max_dim,
    )
}

/// The canvas's CSS height is its band, in points.
pub(super) fn set_band_height(window: &Window, band: f32) {
    if !band.is_finite() || band <= 0.0 {
        return;
    }
    if let Some(canvas) = window.html_canvas() {
        let height = super::page::fmt_px(band);
        if canvas.style().get_property_value("height").unwrap_or_default() != height.as_str() {
            canvas.style().set_property("height", height.as_str()).ok();
        }
    }
}
