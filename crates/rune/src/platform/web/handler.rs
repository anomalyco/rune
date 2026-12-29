//! `winit` [`ApplicationHandler`] event-loop callbacks for [`Browser`](super::Browser).

use crate::platform::web::app::WebAppExt as _;
use std::{sync::{Arc, atomic::Ordering}, time::Duration};
use rune_window::{
    application::ApplicationHandler,
    event::WindowEvent,
    event_loop::{ActiveEventLoop, ControlFlow},
    platform::web::{WindowAttributesExtWebSys, WindowExtWebSys},
    window::{Window, WindowId},
};
use crate::time::Instant;
use super::{
    Browser, INSETS, LARGE_VIEWPORT, PRIMARY_POINTER, PrimaryPointer, Start, Wake,
    cpu_first_asked, error, gpu, page, panic_hook, platform, warn_native_window, web_math,
};

impl super::Running {
    /// Transitions [`Self::raf_wake`] for a browser rAF redraw request; returns whether to call
    /// `Window::request_redraw`.
    #[inline]
    pub(super) fn note_redraw_requested(&mut self) -> bool {
        self.note_redraw_requested_at(crate::time::turn_now())
    }

    /// Requests a browser rAF redraw on `window` and records it in [`Self::raf_wake`].
    #[inline]
    pub(super) fn request_redraw(&mut self, window: &Window) {
        if self.note_redraw_requested() {
            window.request_redraw();
        }
    }

    /// Records delivery of `WindowEvent::RedrawRequested` (transitioning `Armed -> Idle`).
    #[inline]
    pub(super) fn note_redraw_delivered(&mut self) {
        self.note_redraw_delivered_and_recover();
    }

    /// Records that a covered wake dirtied view state while occluded so reveal triggers a
    /// catch-up redraw.
    #[inline]
    pub(super) fn note_covered_dirty(&mut self) {
        let _ = web_math::raf_wake::step_web_raf(
            &mut self.raf_wake,
            web_math::raf_wake::WebRafEvent::CoveredDirty,
        );
    }

    /// Records `WindowEvent::Occluded(occluded)` so hidden/offscreen canvases never suppress
    /// `ControlFlow::WaitUntil` timers; returns whether revealing a dirty canvas needs a catch-up
    /// redraw.
    #[inline]
    pub(super) fn note_occluded(&mut self, occluded: bool) -> bool {
        use web_math::raf_wake::{WebRafEffect, WebRafEvent, step_web_raf};
        step_web_raf(&mut self.raf_wake, WebRafEvent::Occluded(occluded))
            .into_iter()
            .any(|e| e == WebRafEffect::NeedsRedraw)
    }
}

impl Browser {
    /// Requests a browser rAF redraw on the primary window and marks `Running::raf_wake` armed
    /// without holding `self.running` across `Window::request_redraw`.
    pub(super) fn request_primary_redraw(&self) {
        let Some(window) = &self.window else { return };
        if let Ok(mut running) = self.running.try_borrow_mut()
            && let Some(r) = &mut *running
        {
            r.frame_cap.clear_deferred();
            r.note_redraw_requested();
        }
        window.request_redraw();
    }

    /// Requests a browser rAF redraw on the primary window gated by `Running::frame_cap`.
    pub(super) fn request_primary_redraw_capped(&self, now: Instant) {
        let Some(window) = &self.window else { return };
        let allow = if let Ok(mut running) = self.running.try_borrow_mut()
            && let Some(r) = &mut *running
        {
            r.note_redraw_requested_capped(now)
        } else {
            true
        };
        if allow {
            window.request_redraw();
        }
    }
}

impl ApplicationHandler<Wake> for Browser {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if panic_hook::is_panicked() { event_loop.exit(); return; }
        if self.app.is_none() {
            self.islands.drain_queued(event_loop, &self.proxy, &mut self.shared_webgpu);
            if self.islands.should_exit_loop() { event_loop.exit(); }
            return;
        }
        if self.window.is_some() { return; }
        if let Some(scheme) = self.shared.take_color_scheme() {
            crate::window::set_app_color_scheme_state(scheme);
        }
        self.on_gpu_fallback = self.app.as_mut().expect("app before canvas").on_gpu_fallback.take();
        #[cfg(debug_assertions)]
        let (reused_canvas, adopted_from_handoff) = self.app.as_mut().map_or((None, false), |app| {
            let has_host = app.canvas.is_some() || app.canvas_id.is_some();
            super::dev_state::take_handoff_for_app(app, has_host)
        });
        #[cfg(not(debug_assertions))]
        let (reused_canvas, adopted_from_handoff): (Option<web_sys::HtmlCanvasElement>, bool) = (None, false);
        let app = self.app.as_ref().expect("app before canvas");
        self.document = app.document;
        self.embedded = app.embedded;
        self.transparent = app.transparent;
        self.click_through_empty = web_math::click_through::resolve_click_through_empty(app.click_through_empty, self.document);
        self.preserve_host_focus = web_math::focus_policy::resolve_preserve_host_focus(app.preserve_host_focus, self.document);
        self.gpu_loss_policy = app.gpu_loss_policy;
        let existing = match (&app.canvas, &app.canvas_id) {
            (Some(canvas), _) => match super::canvas::validate_direct(canvas) {
                Ok(()) => Some(canvas.clone()),
                Err(msg) => {
                    error(&msg, Some(canvas), self.embedded, self.document);
                    self.end(event_loop);
                    return;
                }
            },
            (None, Some(id)) => match super::canvas::resolve_by_id(id) {
                Ok(canvas) => Some(canvas),
                Err(msg) => {
                    error(&msg, None, self.embedded, self.document);
                    self.end(event_loop);
                    return;
                }
            },
            (None, None) => None,
        };
        self.owns_canvas = existing.is_none();
        if let Some(canvas) = &existing { self.borrowed.canvas(canvas); }
        // Not `active`: winit would focus the canvas before it's styled, and a browser scrolls a
        // focused element into view, so a page landed at its foot. The bridge focuses a
        // full-window canvas itself, without scrolling.
        let mut attrs = Window::default_attributes().with_title(app.title.as_ref()).with_prevent_default(false).with_active(false);
        attrs = match existing.as_ref().or(reused_canvas.as_ref()) {
            Some(c) => attrs.with_html_canvas(Some(c.clone())).with_append(false),
            None => attrs.with_append(true),
        };
        let window = match event_loop.create_window(attrs) {
            Ok(window) => Arc::new(window),
            Err(e) => { error(&e.to_string(), existing.as_ref(), self.embedded, self.document); self.end(event_loop); return; }
        };
        crate::window::displays::track(&window);
        let canvas = window.html_canvas().expect("winit web canvas");
        self.islands.set_primary_canvas(canvas.clone());
        // The app's own canvas, for pages and tests to find beside the CPU-first one (`data-rune-cpu`).
        canvas.remove_attribute(web_math::panic::PANIC_DOM_ATTR).ok();
        canvas.remove_attribute(web_math::panic::PANIC_SOURCE_DOM_ATTR).ok();
        canvas.set_attribute("data-rune-canvas", "").ok();
        if let Some(target) = &mut self.panic_target { panic_hook::set_target_canvas(target, Some(canvas.clone())); }
        if !canvas.has_attribute("tabindex") {
            canvas.set_attribute("tabindex", "0").ok();
        }
        if self.document {
            self.borrowed.style_document_canvas(&canvas, &app.title);
        } else if self.embedded {
            platform::style_inline_canvas(&canvas, app.size.1, app.fit_height);
        } else if self.click_through_empty {
            page::style_overlay_canvas(&canvas);
        } else {
            self.borrowed.style_fullscreen_canvas(&canvas, &app.title);
        }
        // A full-window app starts on the CPU, under the GPU's canvas, which stays see-through
        // (and takes the input) until the GPU's first frame is done; one with a compositor too:
        // its effect slots draw from the hand-over on, and never where the browser has no GPU
        // (starting on the GPU would leave such a page with nothing at all). Inline canvases honor
        // `CpuFirst::Only` by painting directly onto their own 2D canvas without an underlay or
        // opacity hand-off; document pages and inline canvases under Auto/Gpu/Off start on the GPU.
        let asked = cpu_first_asked();
        let (web_cpu_first, web_asked) = if cfg!(feature = "cpu-boot") {
            (app.cpu_first, asked.as_deref())
        } else {
            if let Some(msg) = crate::window::cpu_first::warn_missing_cpu_boot(
                app.cpu_first,
                "globalThis.RUNE_CPU_FIRST",
                asked.as_deref(),
            ) {
                web_sys::console::warn_1(&format!("rune: {msg}").into());
            }
            (crate::CpuFirst::Off, None)
        };
        self.start = web_math::cpu_canvas::resolve_web_start(
            web_cpu_first,
            web_asked,
            self.document,
            self.embedded,
            self.gpu_loss_policy,
            app.gpu.is_some(),
        );
        if web_math::cpu_canvas::hide_host_canvas_for_underlay(self.start, self.embedded) {
            canvas.style().set_property("opacity", "0").ok();
        }
        // The fonts download while the GPU starts; the CPU's first frame needs only them. When no
        // font URLs were requested, mark fonts ready synchronously to avoid an extra microtask and
        // `Wake::Start` event-loop turn before Frame 1.
        super::page_fonts::register_css_font_urls(&app.css_font_urls);
        let fonts_empty = app.font_urls.is_empty();
        let fonts = (!fonts_empty)
            .then(|| app.font_urls.iter().map(|url| (url.clone(), platform::fetch_bytes(url))).collect::<Vec<_>>());
        let font_key = (!fonts_empty).then(|| app.window_key.clone());
        self.window = Some(window);
        let eager_gen = super::page_fonts::begin_eager_batch();
        if let Some(fonts) = fonts {
            let (slot, proxy, shared) = (self.fonts.clone(), self.proxy.clone(), self.shared.clone());
            let share = !self.document;
            rune_core::web_promise::spawn_local(async move {
                let Some(loaded) = super::page_fonts::load_eager_fonts(fonts, share, eager_gen, &shared.quitting, font_key.as_deref()).await else {
                    return;
                };
                if shared.quitting.load(Ordering::Acquire) {
                    super::page_fonts::clear_eager_batch(eager_gen);
                    return;
                }
                *slot.borrow_mut() = Some(loaded);
                proxy.send_event(Wake::Start).ok();
            });
        } else {
            *self.fonts.borrow_mut() = Some(Vec::new());
        }
        // On desktop when WebGPU compiles pipelines asynchronously (`browser_compiles_async`),
        // start the async WebGPU probe now in parallel with pre-Frame-0 font fetch/decode; if it
        // lands before `start_app`, the page starts in `Draw::Gpu` and skips `CpuCanvas`.
        // Mobile and synchronous WebGPU/WebGL2 wait until after CPU Frame 0 (or `NeedsGpu`).
        if let Some(adopted) = self.app.as_mut().and_then(|a| a.gpu.take()) {
            let fallback_device = adopted_from_handoff.then(|| adopted.device.clone());
            match gpu::adopt_canvas_gpu(adopted, &canvas) {
                Err(_) if fallback_device.is_some() => {
                    if let Some(dev) = fallback_device { dev.destroy(); }
                    self.ask_gpu();
                }
                res => {
                    *self.pending.borrow_mut() = Some(res);
                    if !fonts_empty { self.proxy.send_event(Wake::Ready).ok(); }
                }
            }
        } else if self.start == Start::GpuFirst {
            self.ask_gpu();
        } else if self.start.is_cpu_first() {
            self.on_cpu_first_canvas_ready();
        }
        if fonts_empty {
            self.start_app(event_loop);
            if event_loop.exiting() {
                return;
            }
        }
        self.islands.drain_queued(event_loop, &self.proxy, &mut self.shared_webgpu);
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Wake) {
        if panic_hook::is_panicked() { event_loop.exit(); return; }
        if matches!(event, Wake::App) {
            self.app_woken.clear();
        }
        match event {
            Wake::Islands => {
                self.drain_shared_windows_and_focus(event_loop);
                self.islands.try_start_ready(&self.proxy, &mut self.shared_webgpu);
                self.islands.drain_lost_devices(&mut self.shared_webgpu);
                self.islands.process_controls(&self.proxy);
                if self.islands.should_exit_loop() { event_loop.exit(); }
                return;
            }
            Wake::SyncGroup(group_id) => {
                let (mut needs_redraw, mut should_end) = (false, false);
                if let Some(window) = self.window.as_ref() {
                    let mut running = self.running.borrow_mut();
                    if let Some(r) = &mut *running
                        && r.app.state_group() == Some(group_id)
                    {
                        let _island = r.panic_target.enter();
                        if r.app.sync_shared_state() {
                        let (hidden, now) = (!self.shared.is_visible(), crate::time::turn_now());
                        r.frame_touch.mark_full();
                        let _ = r.promote_raf_stall_if_due(hidden, now);
                        if web_math::raf_wake::web_canvas_wake_covered(r.raf_wake, hidden, r.suspended) {
                                if r.app.covered_wake() || r.app.rt().needs_commit() {
                                r.note_covered_dirty();
                            }
                            let _ = r.note_covered_trim_wake(now);
                            r.commit_requests(window);
                            should_end = r.take_quit_or_consent();
                        } else {
                            needs_redraw = true;
                        }
                        }
                    }
                }
                if needs_redraw {
                    self.request_primary_redraw();
                }
                if should_end {
                    self.retire_primary_or_end(event_loop);
                    return;
                }
                self.islands.sync_shared_group(group_id);
                return;
            }
            Wake::SyncUrl => {
                page::flush_url_sync();
                return;
            }
            Wake::IslandResizeRedraw(window_id) => {
                self.islands.resize_redraw(window_id, &self.proxy);
                if self.islands.should_exit_loop() { event_loop.exit(); }
                return;
            }
            Wake::SyncTimer => { self.on_raf_stall_watchdog(event_loop); return; }
            #[cfg(debug_assertions)]
            Wake::DevTeardown => { self.end(event_loop); return; }
            #[cfg(debug_assertions)]
            Wake::DevRebuild => { super::dev_state::rebuild_after_chunk_swap(self); return; }
            _ => {}
        }
        if self.shared.quitting.load(Ordering::Acquire) {
            self.retire_primary_or_end(event_loop);
            if !event_loop.exiting() {
                self.islands.drain_lost_devices(&mut self.shared_webgpu);
            }
            return;
        }
        if self.lost_device(event_loop) || self.failed_shader(event_loop) { return; }
        if self.terminal.failed() {
            if matches!(event, Wake::App) {
                self.drain_terminal_wake(event_loop);
            }
            return;
        }
        if self.window.is_none() {
            if matches!(event, Wake::App) { self.islands.wake_configure_retries(); }
            if matches!(event, Wake::Live) { self.islands.wake_live(); }
            if matches!(event, Wake::GpuCheck) {
                self.islands.poll_gpu_checks();
                if self.islands.should_exit_loop() { event_loop.exit(); }
            }
            return;
        }
        self.maybe_restore_webgl();
        let is_app_wake = matches!(event, Wake::App);
        let mut subtree_resolved = false;
        match event {
            Wake::Start | Wake::Ready => {
                self.start_app(event_loop);
                self.gpu_came();
            }
            Wake::StartGpu(attempt) => { self.gpu_startup_due(attempt); return; }
            Wake::WebGpuFailed => { self.webgpu_probe_failed(); return; }
            Wake::WebGpuRecover(attempt) => { self.on_webgpu_recover_due(attempt); return; }
            Wake::WebGpuRecovered(attempt) => { let _ = self.on_webgpu_recovered(event_loop, attempt); return; }
            Wake::GpuCheck => {
                self.on_gpu_check();
                self.islands.poll_gpu_checks();
                if self.islands.should_exit_loop() { event_loop.exit(); }
                return;
            }
            Wake::HandoverBuilt => { self.on_handover_built(); return; }
            Wake::HandoverBuiltTimeout(device_key) => { self.on_handover_built_timeout(device_key); return; }
            Wake::HandoverDone(attempt) => { self.on_handover_done(attempt); return; }
            Wake::HandoverTimeout(attempt) => { self.on_handover_timeout(attempt); return; }
            Wake::App => {
                self.islands.wake_configure_retries();
                self.poll_handover_timeout();
                let mut running = self.running.borrow_mut();
                if let Some(r) = &mut *running
                    && let Some(side) = r.draw.gpu_mut()
                    && !side.subtree_readbacks.is_empty()
                {
                    let completed = side.subtree_readbacks.poll(Some(&side.gpu.device), side.gpu.is_lost());
                    if r.app.rt_mut().resolve_subtree_captures(completed) {
                        subtree_resolved = true;
                    }
                }
            }
            Wake::Live => {
                let needs_redraw = {
                    let mut running = self.running.borrow_mut();
                    if let Some(r) = &mut *running && (r.app.rt().live_pending() || r.in_canvas.has_live_pending()) {
                        r.frame_touch.mark_full();
                        true
                    } else {
                        false
                    }
                };
                if needs_redraw {
                    self.request_primary_redraw_capped(crate::time::turn_now());
                }
                self.islands.wake_live();
                return;
            }
            Wake::ResizeRedraw => {
                if self.resize_redraw.fired() { self.redraw(event_loop, false); }
                return;
            }
            Wake::Islands | Wake::SyncGroup(_) | Wake::SyncUrl | Wake::IslandResizeRedraw(_) | Wake::SyncTimer => return,
            #[cfg(debug_assertions)]
            Wake::DevTeardown | Wake::DevRebuild => return,
        }
        let Some(window) = self.window.as_ref() else { return };
        let (mut should_end, mut needs_redraw, mut urgent_redraw, mut newly_queued) = (false, false, false, Vec::new());
        {
            let mut running = self.running.borrow_mut();
            if let Some(r) = &mut *running {
                r.shortcuts.drain();
                let clipboard = r.clipboard.receive_core(r.app.rt_mut());
                let captured = r.frame_capture.receive_core(r.app.rt_mut());
                let share_answered = r.app.rt_mut().take_share_answers();
                newly_queued = r.app.take_queued_web_islands();
                let release_surface = self.shared.take_release_surface_buffers();
                let mut requests = self.shared.take_window();
                let color_changed = requests.color_scheme.is_some();
                if let Some(scheme) = requests.color_scheme {
                    crate::window::set_app_color_scheme_state(scheme);
                }
                if requests.urgent {
                    r.frame_cap.arm_urgent();
                    urgent_redraw = true;
                }
                if let Some(after) = requests.quit {
                    should_end = r.take_programmatic_quit(after);
                    if !should_end && r.app.rt().needs_commit() {
                        r.frame_touch.mark_full();
                        needs_redraw = true;
                    }
                } else {
                    if let Some(consent) = requests.quit_consent.take() {
                        should_end |= r.apply_handle_quit_consent(consent);
                    }
                    warn_native_window(&requests);
                    let (in_canvas_changed, in_canvas_quit) = r.drain_in_canvas();
                    let stale_before = r.app.rt().stale();
                    let (had_updates, any_updated) = {
                        let _no_island = panic_hook::enter_no_island();
                        let _phase = panic_hook::enter_phase(crate::PanicPhase::Update);
                        let _receiving = r.shortcuts.receiving();
                        r.app.drain_updates_checked()
                    };
                    if r.app.rt_mut().take_urgent_frame() {
                        r.frame_cap.arm_urgent();
                        urgent_redraw = true;
                    }
                    if r.draw.cpu_mut().is_some_and(|c| c.is_gl_lost()) {
                        r.last_presented = None;
                        r.frame_touch.mark_full();
                        r.frame_cap.arm_urgent();
                        urgent_redraw = true;
                    }
                    if in_canvas_quit {
                        should_end = true;
                    }
                    let updates_changed = any_updated
                        || stale_before
                        || r.app.rt().stale()
                        || r.app.rt().needs_commit()
                        || r.app.rt().patch_pending()
                        || r.app.rt().has_pending_input()
                        || r.app.rt().has_pending_frame_captures()
                        || r.app.rt().has_pending_after_presented();
                    let host_changed = subtree_resolved
                        || clipboard
                        || captured
                        || share_answered
                        || in_canvas_changed
                        || color_changed
                        || urgent_redraw
                        || r.app.rt().text.full_faces_behind()
                        || r.app.rt().text.families_behind()
                        || r.native_views.has_pending_focus_events()
                        || r.draw.gpu().is_some_and(gpu::has_configure_retry_due);
                    let (hidden, now) = (!self.shared.is_visible(), crate::time::turn_now());
                    let entered_stall = r.promote_raf_stall_if_due(hidden, now);
                    let covered = web_math::raf_wake::web_canvas_wake_covered(r.raf_wake, hidden, r.suspended);
                    let mut ran_covered_wake = false;
                    if release_surface { r.request_release_surface_buffers(window); }
                    let compositor_animating = r.app.compositor_animating();
                    if !is_app_wake && covered && r.initial_covered_polled && !r.presented {
                        should_end |= r.finish_covered_start_wake(window, had_updates, any_updated || host_changed || in_canvas_changed);
                    } else if !(is_app_wake && release_surface && !requests.woken && !had_updates && !updates_changed && !host_changed && !compositor_animating) {
                    let panic_target = &r.panic_target;
                    let outcome = r.app.apply_app_wake(
                        web_math::raf_wake::WebAppWakeInput {
                            is_app_wake,
                            covered,
                            host_changed,
                            had_updates,
                            updates_changed,
                            explicit_wake: requests.woken,
                            compositor_animating,
                        },
                        |poll| {
                            let _island = panic_target.enter();
                            let _phase = panic_hook::enter_phase(crate::PanicPhase::Poll);
                            poll()
                        },
                    );
                    if outcome.urgent_frame {
                        r.frame_cap.arm_urgent();
                        urgent_redraw = true;
                    }
                    if outcome.mark_frame_full {
                        r.frame_touch.mark_full();
                    }
                    if outcome.needs_redraw {
                        needs_redraw = true;
                    } else {
                        if matches!(outcome.plan, web_math::raf_wake::WebAppWakePlan::Redraw { .. }) && covered {
                            ran_covered_wake = true;
                            if outcome.covered_dirty || in_canvas_changed {
                                r.note_covered_dirty();
                            }
                            let _ = r.note_covered_trim_wake(now);
                        }
                        r.commit_requests(window);
                        should_end |= r.take_quit_or_consent();
                    }
                    }
                    if entered_stall && !should_end && !ran_covered_wake { should_end |= r.run_stalled_catch_up_wake(window, now); }
                }
            }
        }
        for island in newly_queued {
            let is_popup = island.popup.is_some();
            if let Err(err) = self.islands.enqueue(island) && !is_popup { error(&err, None, true, false); }
        }
        if needs_redraw {
            if !is_app_wake || urgent_redraw {
                self.request_primary_redraw();
            } else {
                self.request_primary_redraw_capped(crate::time::turn_now());
            }
        }
        if should_end { self.retire_primary_or_end(event_loop); return; }
        self.islands.drain_queued(event_loop, &self.proxy, &mut self.shared_webgpu);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, window_id: WindowId, event: WindowEvent) {
        if panic_hook::is_panicked() { event_loop.exit(); return; }
        let primary_id = self.window.as_deref().map(Window::id);
        let Some(event) = self.islands.filter_primary_window_event(event_loop, primary_id, window_id, event, &self.proxy, &mut self.shared_webgpu) else { return };
        if matches!(event, WindowEvent::Focused(_)) { return; }
        if let WindowEvent::Occluded(occluded) = event {
            if occluded && self.document {
                let deferred = self.window.as_ref().is_some_and(|window| {
                    self.running.borrow_mut().as_mut().is_some_and(|r| r.defer_document_band_occlusion(window))
                });
                if deferred {
                    self.request_primary_redraw();
                    return;
                }
            }
            self.occluded = occluded;
            let (needs_redraw, should_end) = if let Some(window) = self.window.as_ref()
                && let Some(r) = &mut *self.running.borrow_mut()
            {
                r.handle_occluded(occluded, !self.shared.is_visible(), window)
            } else {
                (false, false)
            };
            if should_end {
                self.retire_primary_or_end(event_loop);
                return;
            }
            if needs_redraw {
                self.request_primary_redraw();
            }
            return;
        }
        if matches!(event, WindowEvent::RedrawRequested)
            && let Some(r) = &mut *self.running.borrow_mut()
        {
            if !self.occluded && self.shared.is_visible() {
                let _ = r.note_occluded(false);
            }
            r.note_redraw_delivered();
        }
        if self.lost_device(event_loop) || self.failed_shader(event_loop) { return; }
        if self.terminal.failed() { return; }
        if matches!(event, WindowEvent::RedrawRequested) { return self.redraw(event_loop, true); }
        let mut running = self.running.borrow_mut();
        let (Some(window), Some(r)) = (&self.window, &mut *running) else { return };
        let _input = crate::input::time::arrived(&event);
        if _input.is_some()
            && let Some(at) = crate::input::time::current()
        {
            r.frame_reports.note_input_dispatch(at);
            r.note_frame_cap_input(window, at);
        }
        if super::frame::run_with_island_recovery(r, window, crate::PanicPhase::Handler, |r| {
            r.window_input(&event, window)
        }) == Some(true) { r.request_redraw(window); return; }
        match event {
            // Reconfiguring the surface clears the canvas. These arrive from winit's
            // ResizeObserver, after this frame's rAF and before it paints, so a requested redraw
            // would land a frame late over a blank canvas. winit holds its canvas borrowed while
            // it delivers them, so the frame is drawn in the microtask right after.
            WindowEvent::Resized(size) => {
                r.frame_touch.mark_full();
                r.frame_cap.arm_urgent();
                r.resize_surface(window, size, window.scale_factor() as f32);
                self.resize_redraw.resized();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                r.frame_touch.mark_full();
                r.frame_cap.arm_urgent();
                if let Some(side) = r.draw.gpu_mut() { side.damage.reset(); }
                r.resize_surface(window, window.inner_size(), scale_factor as f32);
                self.resize_redraw.resized();
            }
            WindowEvent::ThemeChanged(theme) => {
                let dark = theme == rune_window::window::Theme::Dark;
                r.frame_touch.mark_full();
                r.frame_cap.arm_urgent();
                r.app.rt_mut().set_system_dark(dark);
                r.in_canvas.manager.set_system_dark(dark);
                r.request_redraw_uncapped(window);
            }
            _ => {}
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if panic_hook::is_panicked() {
            if self.waiting.is_some() || !matches!(event_loop.control_flow(), ControlFlow::Wait) {
                self.waiting = None;
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            event_loop.exit();
            return;
        }
        if self.terminal.failed() {
            if self.waiting.is_some() || !matches!(event_loop.control_flow(), ControlFlow::Wait) {
                self.waiting = None;
                event_loop.set_control_flow(ControlFlow::Wait);
            }
            return;
        }
        // Channels the app serves with `task::serve` get their turn after the handlers that fed them.
        crate::task::pump();
        self.drain_shared_windows_and_focus(event_loop);
        let mut earliest: Option<Instant> = None;
        let mut needs_redraw = false;
        let mut should_end = false;
        {
            let running = self.running.try_borrow_mut();
            if running.is_err() && self.window.is_some() {
                earliest = Some(crate::time::turn_now() + super::frame::raf_stall::BUSY_BORROW_RETRY);
            } else if let Ok(mut running) = running
                && let Some(r) = &mut *running
            {
                let _island = r.panic_target.enter();
                let now = crate::time::turn_now();
                let hidden = !self.shared.is_visible();
                if let Some(window) = self.window.as_ref() { should_end |= r.poll_first_ready_fallback(window, now) || r.check_and_catch_up_raf_stall(hidden, window, now); }
                let covered = web_math::raf_wake::web_timer_wake_covered(r.raf_wake, hidden, r.suspended);
                let wake_rest = web_math::raf_wake::take_about_to_wait_rest_wake(&mut r.raf_wake);
                let (rest_redraw, idle_reclaim) = if should_end {
                    (false, false)
                } else if !covered {
                    r.reset_covered_trim();
                    let rest_redraw = wake_rest && r.step_rest(crate::window::RestEvent::Woke { now });
                    (rest_redraw, r.step_idle_surface_tick(now))
                } else {
                    if let Some(window) = self.window.as_ref() {
                        should_end |= r.flush_pending_unseen_rest(window);
                        if !should_end && r.step_covered_trim_tick(now) {
                            r.commit_requests(window);
                            should_end |= r.take_quit_or_consent();
                        }
                    }
                    (false, false)
                };
                if (rest_redraw || idle_reclaim) && !should_end && self.window.is_some() {
                    if idle_reclaim { r.frame_cap.clear_deferred(); }
                    r.note_redraw_requested();
                    needs_redraw = true;
                }
                if !should_end {
                    let rt = r.app.rt();
                    let wall_start = rt.wall_start.unwrap();
                    let elapsed = now.saturating_duration_since(wall_start).as_secs_f64();
                    let wake_deadline = if covered { r.covered_wake_deadline() } else { r.merged_wake_deadline() };
                    let action = web_math::raf_wake::plan_canvas_wake_with_cap(
                        r.raf_wake,
                        hidden,
                        r.suspended,
                        wake_deadline,
                        r.frame_cap_deadline_s(now),
                        r.rest_wake_deadline_s(now),
                        r.covered_trim_deadline_s(),
                        r.frame_cap_next_allowed_s(now),
                        elapsed,
                        rt.polled_at(),
                    );
                    match action {
                        web_math::raf_wake::CanvasWakeAction::WaitOnly => {}
                        web_math::raf_wake::CanvasWakeAction::RequestRedraw => {
                            if self.window.is_some() {
                                let _ = r.frame_cap.take_due(now);
                                r.note_redraw_requested();
                                needs_redraw = true;
                            }
                        }
                        web_math::raf_wake::CanvasWakeAction::WaitUntil(target) => {
                            earliest = Some(wall_start + Duration::from_secs_f64(target.max(0.0)));
                        }
                    }
                    r.fold_first_ready_deadline(&mut earliest);
                }
            }
        }
        if should_end {
            self.retire_primary_or_end(event_loop);
            return;
        }
        if needs_redraw && let Some(window) = &self.window { window.request_redraw(); }
        if let Some(at) = self.islands.earliest_deadline() && earliest.is_none_or(|best| at < best) {
            earliest = Some(at);
        }
        if self.islands.should_exit_loop() { event_loop.exit(); return; }
        self.sync_raf_stall_watchdog(crate::time::turn_now(), event_loop.exiting());
        let flow = match earliest {
            Some(at) => ControlFlow::WaitUntil(at),
            None => ControlFlow::Wait,
        };
        if self.waiting != earliest || earliest.is_none() && !matches!(event_loop.control_flow(), ControlFlow::Wait) {
            self.waiting = earliest;
            event_loop.set_control_flow(flow);
        }
    }

    fn new_events(&mut self, event_loop: &ActiveEventLoop, cause: rune_window::event::StartCause) {
        if panic_hook::is_panicked() { event_loop.exit(); return; }
        if self.terminal.failed() { return; }
        if matches!(cause, rune_window::event::StartCause::ResumeTimeReached { .. }) {
            let now = crate::time::turn_now();
            if self.resume_primary_timer(event_loop, now) {
                return;
            }
            self.islands.resume_timers();
            if self.islands.should_exit_loop() { event_loop.exit(); }
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.panic_target = None;
        self.shared.quitting.store(true, Ordering::Release);
        self.cancel_webgpu_recovery();
        self.webgl_watch = None;
        self.islands.close_all();
        #[cfg(debug_assertions)]
        let handed_off = super::dev_state::stash_and_close(self);
        #[cfg(not(debug_assertions))]
        let handed_off = false;
        if !handed_off {
            let running = self.running.try_borrow_mut().ok().and_then(|mut r| r.take());
            if let Some(r) = running { r.close(true); }
            let pending = self.pending.borrow_mut().take();
            if let Some(Ok(ready)) = pending {
                drop(ready.renderer);
                ready.gpu.device.destroy();
            }
            if let Some(shared) = self.shared_webgpu.take() { shared.gpu.device.destroy(); }
            if let Some(window) = self.window.take() && self.owns_canvas && let Some(canvas) = window.html_canvas() { canvas.remove(); }
        }
        std::mem::take(&mut self.borrowed).give_back();
        INSETS.set([0.0; 4]);
        LARGE_VIEWPORT.set(0.0);
        PRIMARY_POINTER.set(PrimaryPointer::Hover);
        super::frame::raf_stall::clear_watchdog();
        super::windows::clear_wake();
        super::memory::clear_all();
        page::vacate();
        #[cfg(debug_assertions)]
        if let Some(guard) = self.dev_teardown.take() { guard.complete(); }
    }
}
