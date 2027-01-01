//! Windows live overlay integration on `CpuPainter` + `UpdateLayeredWindowIndirect` (`ULW_ALPHA`),
//! creating zero `wgpu`/GPU objects.

use crate::RendererKind;
use crate::overlay::{
    Availability, OverlayApp, OverlayCore, fade_alpha, frame, keys, placement, presence,
};
use crate::platform::win32::layered::{self, RealLayeredSeam};
use crate::window::DriverBridge;

use super::{
    CpuPaintEngine, CpuPaintOutcome, OverlayBackendChoice, OverlayTarget,
    format_surface_description, select_overlay_backend,
};

fn cpu_overlay_threads() -> usize {
    std::thread::available_parallelism().map_or(2, |n| n.get()).clamp(1, 4)
}

/// Live state of a Windows transparent overlay running permanently on `CpuPainter` +
/// `UpdateLayeredWindowIndirect` (`ULW_ALPHA`).
#[doc(hidden)] pub struct CpuOverlay {
    #[doc(hidden)] pub a11y: Option<crate::a11y_host::Adapter>,
    #[doc(hidden)] pub poll_pace: crate::window::poll_pace::PollPace,
    #[doc(hidden)] pub pace_grid: Option<crate::window::poll_pace::VSyncGrid>,
    #[doc(hidden)] pub engine: CpuPaintEngine<RealLayeredSeam>,
    #[doc(hidden)] pub window: std::sync::Arc<winit::window::Window>,
    #[doc(hidden)] pub scale: f32,
    #[doc(hidden)] pub size: (u32, u32),
}

impl OverlayCore {
    /// Whether this overlay should run on the Windows CPU layered path right now.
    #[doc(hidden)] pub fn uses_cpu_layered(&mut self, app: &dyn OverlayApp) -> bool {
        let requested = if cfg!(feature = "cpu-boot") {
            self.requested_renderer
        } else {
            crate::RendererKind::Gpu
        };
        let choice = select_overlay_backend(
            OverlayTarget::current(),
            requested,
            app.has_compositor(),
            self.cpu_layered_failed,
        );
        if choice == OverlayBackendChoice::GpuCompositorOverride && !self.compositor_override_logged {
            self.compositor_override_logged = true;
            let msg = format!(
                "overlay {} requested RendererKind::Cpu together with a Compositor; \
                 ignoring RendererKind::Cpu and running on GPU",
                self.name
            );
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                Some(self.name),
                &msg,
            );
        }
        choice.is_cpu_layered()
    }

    #[doc(hidden)] pub fn has_cpu(&self) -> bool {
        self.cpu.is_some()
    }

    fn cpu_window_origin(&self, window: &winit::window::Window) -> (i32, i32) {
        window
            .outer_position()
            .ok()
            .or(self.origin)
            .map_or((0, 0), |p| (p.x, p.y))
    }

    /// Creates the Windows layered overlay window and CPU painter without touching `gpu_pool`.
    /// Returns `true` if CPU setup succeeded, or `false` if it failed or fell back to GPU.
    #[doc(hidden)] pub fn prepare_cpu(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &winit::event_loop::ActiveEventLoop,
        showing: bool,
    ) -> bool {
        use winit::platform::windows::WindowAttributesExtWindows;

        if self.cpu.is_some() || (!showing && self.defers_gpu()) { return true; }
        self.fit_for_show_in(app, Some(event_loop));
        self.resolve_size(event_loop);
        let flags = layered::window_attrs_for_cpu_layered();
        let mut attrs = self
            .base_window_attributes(flags.transparent)
            .with_visible(false)
            .with_skip_taskbar(true)
            .with_undecorated_shadow(false)
            .with_no_redirection_bitmap(flags.no_redirection_bitmap)
            .with_drag_and_drop(false);
        if let Some(p) = placement::position(event_loop, self.at, &self.options, self.pointer_edge) {
            attrs = attrs.with_position(p);
        }
        let window = match crate::platform::win32::dark_mode::with_system_theme_query(|| event_loop.create_window(attrs)) {
            Ok(window) => std::sync::Arc::new(window),
            Err(error) => {
                self.fail(app, format!("could not create its window: {error}"));
                return false;
            }
        };
        super::subscribe_cpu_window(
            &window,
            crate::window::displays::track,
            crate::platform::text_scale::follow,
        );
        crate::platform::accent::follow(&window);
        crate::platform::scroll_bars::follow(&window);
        crate::platform::preferences::follow_windows_dark(&window);
        self.dark = crate::window::resolve_window_dark(
            None,
            crate::platform::preferences::reread_dark(),
            window.theme(),
        );
        app.rt_mut().set_system_dark(self.dark);
        if self.cursor.is_none() {
            self.cursor = Some(crate::cursor::os::OsCursor::new());
        }
        window
            .set_cursor_hittest(self.options.input.resolved(self.interactive) == crate::OverlayInput::All)
            .ok();
        let wake = crate::sync::lock_unpoisoned(&self.shared.wake).clone();
        let native = match crate::platform::win32::OverlayWindow::new_layered_cpu(
            &window,
            self.interactive,
            &self.options,
            wake.clone(),
        ) {
            Ok(native) => native,
            Err(error) => {
                drop(window);
                self.fallback_from_cpu_layered(app, event_loop, showing, error);
                return false;
            }
        };
        if self.options.keys.takes_keys() {
            let paste_wake = wake.clone();
            crate::platform::win32::wm_paste::install(&window, move || {
                if let Some(w) = &paste_wake {
                    w();
                }
            });
        }
        // A new surface must build its first view without the previous adapter's tree.
        app.rt_mut().a11y_deactivate();
        self.reset_a11y_focus();
        let a11y = if crate::a11y::env_a11y_disabled() {
            None
        } else {
            wake.and_then(|w| crate::a11y_host::Adapter::new(&window, self.wrap_a11y_wake(w)))
        };
        if a11y.is_none() {
            self.a11y_woken = None;
        }
        let scale = crate::window::backing_scale(&window);
        let size = layered::bounded_layered_size(self.at.size, scale);
        let mut engine = CpuPaintEngine::new(RealLayeredSeam, cpu_overlay_threads());
        if let Err(error) = engine.presenter.ensure_surface(size) {
            drop(native);
            drop(a11y);
            drop(window);
            self.fallback_from_cpu_layered(app, event_loop, showing, error);
            return false;
        }
        crate::sync::lock_unpoisoned(&self.shared.native).1 = crate::OverlayCapabilities::placed(
            native.capture_exclusion(),
            keys::keys_support(self.options.keys, true),
            crate::OverlaySupport::Supported,
        );
        self.native = Some(native);
        {
            let rt = app.rt_mut();
            crate::render::cpu_boot::attach_text(&mut rt.text.atlas);
            rt.transparent = true;
            rt.set_viewport(self.at.size, scale);
            crate::overlay::surface::apply_attached_cpu_renderer(rt);
            #[cfg(feature = "windows-system-material")]
            rt.paint.set_windows_acrylic_materials(false);
        }
        *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(None));
        self.place_window(app.rt_mut(), event_loop, &window);
        self.cpu = Some(CpuOverlay {
            a11y,
            poll_pace: crate::window::poll_pace::PollPace::default(),
            pace_grid: None,
            engine,
            window,
            scale,
            size,
        });
        self.sync_raw_handles();
        self.sync_window_backdrop(app.rt_mut(), false);
        crate::sync::lock_unpoisoned(&self.shared.failure).take();
        self.set_availability_notify(app, Availability::Available);
        if !self.animate_reveal {
            app.rt_mut().settle_reveal();
        }
        self.dirty = true;
        self.idle = true;
        if self.options.prewarm && !(showing && self.defers_gpu()) {
            app.frame(0.0);
            app.rt_mut().settle_reveal();
            app.frame(0.0);
            self.clock.hold(crate::time::now());
            self.publish_regions(app.rt());
        }
        if !self.surface.announced() && let Some(created) = &mut self.on_created {
            self.surface.announce();
            let (window_number, capabilities) = *crate::sync::lock_unpoisoned(&self.shared.native);
            created(crate::OverlayCreated { window_number, capabilities });
        }
        true
    }

    /// One-shot fallback from a failed Windows CPU layered setup to the normal GPU overlay path.
    fn fallback_from_cpu_layered(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &winit::event_loop::ActiveEventLoop,
        showing: bool,
        error: String,
    ) {
        let msg = format!(
            "overlay {} CPU layered setup failed ({error}); falling back to GPU",
            self.name
        );
        eprintln!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Overlay,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
            Some(self.name),
            &msg,
        );
        self.cpu_layered_failed = true;
        self.release_cpu();
        {
            let rt = app.rt_mut();
            rt.set_renderer_kind(RendererKind::Gpu);
            crate::overlay::surface::clear_detached_render_tier(rt);
        }
        self.prepare(app, event_loop, showing);
    }

    /// Shows a Windows CPU layered overlay, painting frame 1 into the DIB before revealing so
    /// initial `UpdateLayeredWindowIndirect` errors fall back cleanly before showing a blank window.
    /// Returns `true` if handled on CPU, or `false` if it fell back to the GPU path.
    #[doc(hidden)] pub fn show_cpu(
        &mut self,
        app: &mut dyn OverlayApp,
        event_loop: &winit::event_loop::ActiveEventLoop,
        fade: std::time::Duration,
    ) -> bool {
        let fading = self.presence.fading();
        let prev_size = self.at.size;
        self.resolve_size(event_loop);
        if self.cpu.is_none() && !self.prepare_cpu(app, event_loop, true) {
            return !self.cpu_layered_failed;
        }
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return true };
        self.resume_live(app);
        let prev_origin = self.origin;
        if prev_size != self.at.size { self.resized(app, event_loop); }
        if !fading { self.settle_before_reveal(app.rt_mut()); }
        if self.position_owner.is_managed() { self.place_window(app.rt_mut(), event_loop, &window); }
        else { self.sync_origin(app.rt_mut(), &window); }
        let scale = self.take_show_scale(crate::window::backing_scale(&window), self.origin != prev_origin);
        self.rescale_cpu(app, scale);
        if let Some(cpu) = self.cpu.as_mut() { cpu.engine.invalidate_full(); }
        let now = crate::time::now();
        let (animating, _dt) = frame::step(app, &mut self.clock, now, false);
        if let Some(next) = self.take_live_fit_resize(app.rt_mut()) {
            self.apply_content_resize_cpu(app, Some(event_loop), next);
        }
        self.sync_cpu_after_step(app);
        crate::window::shell_hooks::system_material_announce(&mut self.on_materials, app.rt());
        let origin = self.origin.map_or_else(|| self.cpu_window_origin(&window), |p| (p.x, p.y));
        let Some(hwnd) = crate::platform::win32::hwnd(&window) else {
            self.fallback_from_cpu_layered(app, event_loop, true, "overlay window has no HWND".into());
            return false;
        };
        let outcome = {
            let Some(cpu) = self.cpu.as_mut() else { return true };
            let size = cpu.size;
            cpu.engine.paint_and_present(self.name, hwnd as isize, origin, size, 255, app.rt_mut())
        };
        let mut presented = false;
        match outcome {
            CpuPaintOutcome::Presented { degraded, .. } => {
                presented = true;
                *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(degraded));
            }
            CpuPaintOutcome::Unchanged { degraded } => {
                *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(degraded));
                self.frame_reports.unchanged(None);
            }
            CpuPaintOutcome::HeldPreviousFrame { .. } => {}
            CpuPaintOutcome::FrameOneUnavailable { message, .. } => {
                self.frame_reports.skipped(crate::FrameSkip::Surface);
                self.fail(app, message);
                return true;
            }
            CpuPaintOutcome::SeamFailed { error, .. } => {
                self.frame_reports.skipped(crate::FrameSkip::Surface);
                self.fallback_from_cpu_layered(app, event_loop, true, error);
                return false;
            }
        }
        self.show_window(app, &window, fade);
        self.sync_window_backdrop(app.rt_mut(), true);
        frame::record_presented(false, app.rt().text.async_fallbacks_unresolved());
        let after_ids = app.rt_mut().take_after_presented();
        self.record_overlay_presented(app, after_ids, Some(crate::frame::after_presented::WaitKind::NextTurn { ready: false }));
        self.note_overlay_committed(app, false, true);
        let effects = self.presence.step(presence::Event::Show, self.release);
        self.carry_out(app, effects);
        self.after_hidden_shown(app);
        self.publish_screen_transform(app.rt());
        self.hidden_pace.reset();
        self.backoff_step(crate::window::BackoffEvent::Revealed);
        let submitted = crate::time::now();
        self.meter.presented();
        self.note_presented(submitted);
        if presented {
            let _seq = self.frame_reports.drawn(Some(submitted), None, now, 0.0);
            app.run_on_frame_drawn();
        }
        self.dirty = false;
        self.idle = frame::idle_after(app.rt(), animating, None);
        self.runtime_idle = self.idle;
        self.pace_cpu_after_present(submitted);
        true
    }

    /// Steps a fading-out Windows CPU overlay's `SourceConstantAlpha` without repainting `CpuPainter`.
    #[doc(hidden)] pub fn fade_cpu(&mut self, alpha: u8) {
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return };
        let Some(hwnd) = crate::platform::win32::hwnd(&window) else { return };
        let origin = self.cpu_window_origin(&window);
        if let Some(cpu) = self.cpu.as_mut()
            && let Err(error) = cpu.engine.present_fade(hwnd as isize, origin, alpha)
        {
            let msg = format!("overlay {} CPU layered fade failed: {error}", self.name);
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Error,
                rune_core::diagnostic::DiagnosticCode::OverlayPresentFailed,
                Some(self.name),
                &msg,
            );
        }
    }

    /// Frees the retained DIB buffer when a CPU overlay finishes hiding.
    #[doc(hidden)] pub fn on_hide_cpu(&mut self) {
        if let Some(cpu) = self.cpu.as_mut() {
            cpu.engine.on_hide();
            let _ = cpu.poll_pace.step(crate::window::poll_pace::PollPaceEvent::Reset);
            cpu.pace_grid = None;
        }
    }

    /// Rescales a live CPU overlay after a size or monitor DPI change.
    #[doc(hidden)] pub fn rescale_cpu(&mut self, app: &mut dyn OverlayApp, scale: f32) {
        let Some(cpu) = self.cpu.as_mut() else { return };
        let next_size = layered::bounded_layered_size(self.at.size, scale);
        if (cpu.scale - scale).abs() < f32::EPSILON && cpu.size == next_size {
            if (app.rt().window_scale() - scale).abs() > f32::EPSILON {
                app.rt_mut().set_viewport(self.at.size, scale);
                self.publish_screen_transform(app.rt());
                self.dirty = true;
            }
            return;
        }
        (cpu.scale, cpu.size) = (scale, next_size);
        cpu.engine.invalidate_full();
        app.rt_mut().set_viewport(self.at.size, scale);
        self.publish_screen_transform(app.rt());
        self.dirty = true;
        self.release_frame_hold();
    }

    /// Resizes a live CPU overlay window and refreshes placement/origin/scale.
    #[doc(hidden)] pub fn resized_cpu(&mut self, app: &mut dyn OverlayApp, event_loop: &winit::event_loop::ActiveEventLoop) {
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return };
        let _size = window.request_inner_size(winit::dpi::LogicalSize::new(self.at.size.0 as f64, self.at.size.1 as f64));
        if self.position_owner.is_managed() { self.place_window(app.rt_mut(), event_loop, &window); }
        else { self.sync_origin(app.rt_mut(), &window); }
        self.rescale_cpu(app, crate::window::backing_scale(&window));
    }

    /// Releases the CPU overlay's DIB, a11y adapter, Win32 subclass, and window in safe order.
    #[doc(hidden)] pub fn release_cpu(&mut self) {
        let cpu = self.cpu.take();
        self.clear_screen_transform();
        if let Some(CpuOverlay { a11y, engine, window, .. }) = cpu {
            self.clear_raw_handles();
            drop(a11y);
            drop(engine);
            self.drop_target.clear(Some(&window));
            self.native.take();
            self.backdrop_tracker = Default::default();
            drop(window);
            *crate::sync::lock_unpoisoned(&self.shared.surface) = None;
        }
    }

    fn sync_cpu_after_step(&mut self, app: &mut dyn OverlayApp) {
        if let Some(backdrop) = app.rt_mut().host.window_backdrop_request.take() {
            self.window_backdrop = backdrop;
            self.sync_window_backdrop(app.rt_mut(), false);
        }
        self.take_window_requests(app.rt_mut());
        self.begin_drag_out(app.rt_mut());
        self.sync_drop_feedback(app.rt_mut());
        self.clipboard.flush_core(app.rt_mut());
        if self.options.keys.takes_keys() && let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) {
            let focused = window.has_focus();
            crate::input::host_events::sync_ime(&window, app.rt_mut(), &mut self.ime, focused);
        }
        self.publish_regions(app.rt());
    }

    fn pace_cpu_after_present(&mut self, submitted: crate::time::Instant) {
        if self.idle {
            self.backoff.step(crate::window::BackoffEvent::Lapsed);
            self.meter.set_pacing(crate::Pacing::Idle);
            return;
        }
        let next_tick = if let Some(cpu) = self.cpu.as_mut() {
            let mhz = cpu
                .window
                .current_monitor()
                .and_then(|m| m.refresh_rate_millihertz());
            let grid = crate::platform::win32::vsync_grid(submitted, mhz, cpu.pace_grid);
            cpu.pace_grid = grid;
            grid.map_or(submitted + crate::window::TIMER_FRAME, |g| {
                crate::window::poll_pace::next_tick(submitted, g)
            })
        } else {
            submitted + crate::window::TIMER_FRAME
        };
        self.backoff.step(crate::window::BackoffEvent::At(next_tick));
        self.meter.set_pacing(crate::Pacing::Unpaced);
    }

    /// Draws one frame on the Windows CPU layered path and paces animating frames via
    /// `PollPace` + `vsync_grid` (stopping all wakes when idle). Always returns `false` so the
    /// event loop sleeps until the next vblank tick instead of spinning `ControlFlow::Poll`.
    #[doc(hidden)] pub fn draw_cpu(&mut self, app: &mut dyn OverlayApp, event_loop: Option<&winit::event_loop::ActiveEventLoop>) -> bool {
        let now = crate::time::now();
        self.presence_due(app, now);
        if !self.presence.drawing() {
            crate::haptics::flush_live(app.rt_mut(), false);
            return false;
        }
        self.apply_input(app.rt());
        if self.cpu.is_none() { return false; }
        self.tick_frame_hold(now);
        let gate = frame::Gate {
            prewarm: false, occluded: false, awaiting_frame: false,
            dirty: self.dirty
                || app.rt().has_input_waiting()
                || app.rt().has_pending_after_presented()
                || self.after_committed.has_waiting_commit(),
            idle: self.idle, retry: self.backoff.deadline(),
            missed_this_turn: self.turn_frame.missed(),
            held: self.frame_hold.is_holding(),
        };
        if !matches!(frame::turn(gate, crate::time::now), frame::Turn::Draw) {
            self.open_popup(app);
            self.open_file_dialog(app);
            return false;
        }
        self.backoff_step(crate::window::BackoffEvent::Lapsed);
        self.meter.redraw(true);
        let frame_now = crate::time::now();
        let (animating, _dt) = frame::step(app, &mut self.clock, frame_now, false);
        let _ = app.rt_mut().take_hold_frame();
        self.reset_frame_hold();
        if let Some(next) = self.take_live_fit_resize(app.rt_mut()) {
            self.apply_content_resize_cpu(app, event_loop, next);
        }
        self.sync_cpu_after_step(app);
        crate::window::shell_hooks::system_material_announce(&mut self.on_materials, app.rt());
        let alpha = match self.presence {
            presence::Presence::FadingOut { until, length, .. } => {
                fade_alpha(until, length, frame_now)
            }
            _ => 255,
        };
        let Some(window) = self.cpu.as_ref().map(|c| c.window.clone()) else { return false };
        let origin = self.origin.map_or_else(|| self.cpu_window_origin(&window), |p| (p.x, p.y));
        let Some(hwnd) = crate::platform::win32::hwnd(&window) else {
            self.fail_waiting_after_committed(app);
            return false;
        };
        let prev_degraded = self.cpu.as_ref().and_then(|c| c.engine.active_degraded());
        let outcome = {
            let Some(cpu) = self.cpu.as_mut() else { return false };
            let size = cpu.size;
            cpu.engine.paint_and_present(self.name, hwnd as isize, origin, size, alpha, app.rt_mut())
        };
        let mut presented = false;
        let mut committed = false;
        match outcome {
            CpuPaintOutcome::Presented { degraded, .. } => {
                presented = true;
                committed = true;
                if degraded != prev_degraded {
                    *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(degraded));
                }
                frame::record_presented(false, app.rt().text.async_fallbacks_unresolved());
            }
            CpuPaintOutcome::Unchanged { degraded } => {
                committed = true;
                if degraded != prev_degraded {
                    *crate::sync::lock_unpoisoned(&self.shared.surface) = Some(format_surface_description(degraded));
                }
                self.frame_reports.unchanged(None);
            }
            CpuPaintOutcome::HeldPreviousFrame { .. } => {}
            CpuPaintOutcome::FrameOneUnavailable { message, .. } => {
                self.frame_reports.skipped(crate::FrameSkip::Surface);
                self.fail(app, message);
            }
            CpuPaintOutcome::SeamFailed { error, .. } => {
                self.frame_reports.skipped(crate::FrameSkip::Surface);
                let msg = format!("overlay {} CPU layered present failed: {error}", self.name);
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::OverlayPresentFailed,
                    Some(self.name),
                    &msg,
                );
            }
        }
        self.note_overlay_committed(app, false, committed);
        let submitted = crate::time::now();
        crate::haptics::flush_live(app.rt_mut(), true);
        if presented {
            let after_ids = app.rt_mut().take_after_presented();
            self.record_overlay_presented(app, after_ids, Some(crate::frame::after_presented::WaitKind::NextTurn { ready: false }));
            self.meter.presented();
            self.note_presented(submitted);
            let _seq = self.frame_reports.drawn(Some(submitted), None, frame_now, 0.0);
            app.run_on_frame_drawn();
            if app.rt().has_pending_subtree_captures() {
                let rt = app.rt_mut();
                let requests = rt.take_subtree_captures();
                let detached = rt.take_detached_captures();
                for (id, key, options) in requests {
                    let res = match (self.cpu.as_mut(), options) {
                        (Some(cpu), Some(o)) => cpu.engine.painter.capture_subtree_with_core(rt, &key, o),
                        (Some(cpu), None) => cpu.engine.painter.capture_subtree_core(rt, &key),
                        (None, Some(o)) => rt.capture_subtree_pixels_with_core(&key, o),
                        (None, None) => rt.capture_subtree_pixels_core(&key),
                    };
                    rt.resolve_subtree_capture(id, res);
                }
                for (id, root, size, opts) in detached {
                    let res = match self.cpu.as_mut() {
                        Some(cpu) => cpu.engine.painter.capture_el_with_core(rt, *root, size, opts),
                        None => rt.capture_el_pixels_with_core(*root, size, opts),
                    };
                    rt.resolve_subtree_capture(id, res);
                }
                self.dirty = true;
            }
        }
        self.dirty = false;
        self.idle = frame::idle_after(app.rt(), animating, None);
        self.runtime_idle = self.idle;
        self.pace_cpu_after_present(submitted);
        self.open_popup(app);
        self.open_file_dialog(app);
        false
    }
}
