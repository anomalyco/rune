//! The overlay as a host on the shared event loop: its window events, wake deadline and
//! connection.

use super::*;
use crate::window::DriverBridge;

#[path = "pacing.rs"]
mod pacing;
#[path = "any_host/window_event.rs"]
mod window_event;

impl OverlayCore {
    /// Answers what assistive clients asked of the overlay and sends its tree's changes. An
    /// action draws the frame that runs it.
    fn a11y_turn(&mut self, rt: &mut RuntimeCore) -> bool {
        if crate::a11y::env_a11y_disabled() {
            return false;
        }
        #[cfg(target_os = "windows")]
        let adapter = self.surface.live_mut().and_then(|l| l.a11y.as_mut()).or_else(|| self.cpu.as_mut().and_then(|c| c.a11y.as_mut()));
        #[cfg(not(target_os = "windows"))]
        let adapter = self.surface.live_mut().and_then(|l| l.a11y.as_mut());
        let Some(adapter) = adapter else { return false };
        let sr_queued = Self::refresh_screen_reader_if_woken(
            self.presence.shown(),
            self.a11y_woken.as_deref(),
            rt,
            crate::a11y_host::system_screen_reader_active,
        );
        let queued = adapter.service_paced_core(rt, self.name) || sr_queued;
        if queued {
            self.dirty = true;
            self.idle = false;
            self.release_frame_hold();
        }
        queued
    }

    fn a11y_deadline(&self) -> Option<Instant> {
        let a = self.surface.live().and_then(|l| l.a11y.as_ref());
        #[cfg(target_os = "windows")]
        let a = a.or_else(|| self.cpu.as_ref().and_then(|c| c.a11y.as_ref()));
        a.and_then(crate::a11y_host::Adapter::sync_deadline)
    }

    /// Releases host-side pointer and drag-position ownership on blur. When already unfocused,
    /// cancels any stale pointer interaction or held button and calls `keys_lost` before flushing
    /// deferred input and cursor state.
    #[doc(hidden)] pub fn finish_blur(&mut self, app: &mut dyn OverlayApp, was_focused: bool, keep_hover: bool) {
        if !was_focused {
            if app.rt().has_active_pointer_interaction() || app.rt().any_button_down() {
                if keep_hover {
                    app.rt_mut().cancel_pointer_keep_hover();
                } else {
                    app.rt_mut().cancel_pointer();
                }
            }
            app.keys_lost();
        }
        self.step_position_owner(input::PositionEvent::LeftReleased);
        self.on_pointer_capture_cancelled(app.rt());
    }

    /// Delivers a native `WindowEvent::Focused` change, resetting pointer ownership, modifiers,
    /// and IME on blur or syncing IME on focus gain.
    #[doc(hidden)] pub fn apply_window_focus(&mut self, app: &mut dyn OverlayApp, focused: bool) {
        let was_focused = app.rt().window_has_focus();
        app.window_focus(focused);
        if !focused {
            self.finish_blur(app, was_focused, false);
            self.mods &= winit::keyboard::ModifiersState::CAPS_LOCK
                | winit::keyboard::ModifiersState::NUM_LOCK
                | winit::keyboard::ModifiersState::SCROLL_LOCK;
            let rt = app.rt_mut();
            let next_ext = rt
                .key_modifier_state()
                .with_alt_graph(false)
                .with_hyper(false)
                .with_xkb_meta(false);
            rt.set_key_modifier_state(next_ext);
            if self.options.keys.takes_keys()
                && let Some(window) = self.live_window().cloned()
            {
                crate::platform::ime::cancel(&window);
                crate::platform::ime::sync_cursor_area(&window, None);
                window.set_ime_allowed(false);
                self.ime.clear();
            }
        } else if self.options.keys.takes_keys() {
            self.ime.reset_dead_key();
            if let Some(window) = self.live_window().cloned() {
                #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                window.reset_dead_keys();
                crate::input::host_events::sync_ime(&window, app.rt_mut(), &mut self.ime, true);
            }
        }
    }
}

fn finish_overlay_notify(core: &mut OverlayCore, app: &mut dyn OverlayApp) {
    core.clipboard.flush_core(app.rt_mut());
    app.rt_mut().schedule_pending_wakes();
    core.dirty = true;
    if core.presence.shown()
        && let Some(w) = core.live_window()
    {
        w.request_redraw();
    }
}

impl AnyHost for OverlayHost {
    fn finished(&self) -> bool {
        self.core.closed
    }
    #[cfg(target_os = "macos")]
    fn work_interval_budget(&self) -> Option<std::time::Duration> { self.core.work_interval_budget() }

    fn new_events(&mut self, _event_loop: &ActiveEventLoop, cause: StartCause) {
        if self.core.closed || self.core.poll_terminal_gpu_loss(&mut *self.app) { return; }
        self.core.after_hidden_new_turn(&mut *self.app);
        self.core.after_presented_new_turn();
        self.core.after_committed_new_turn();
        self.core.meter.turn(matches!(cause, StartCause::ResumeTimeReached { .. } | StartCause::Poll), crate::frame::surface_stats::slept(cause));
        self.core.turn_frame.step(frame::TurnEvent::NewEvents);
        #[cfg(target_os = "macos")]
        { self.core.occlusion_read = false; }
        let now = crate::time::now();
        self.core.tick_frame_hold(now);
        if matches!(cause, StartCause::ResumeTimeReached { .. } | StartCause::Poll) {
            self.core.wake_due(&mut *self.app, now);
        }
    }

    fn wake_deadline(&self) -> Option<Instant> {
        let base = self.core.wake_deadline(self.app.rt());
        if self.core.closed || self.core.gpu_loss_failed() {
            return base;
        }
        base.into_iter().chain(self.core.a11y_deadline()).min()
    }

    fn wants_display_watch(&self) -> bool {
        !self.core.closed && !self.core.shared.is_closed() && (self.app.has_on_displays() || cfg!(target_os = "windows"))
    }

    fn displays_changed(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: &crate::DisplayEvent,
        displays: &[crate::Display],
    ) {
        if self.core.closed || self.core.shared.is_closed() || self.core.poll_terminal_gpu_loss(&mut *self.app) {
            return;
        }
        #[cfg(target_os = "windows")]
        self.core.sync_windows_display_change(&mut *self.app, event_loop);
        #[cfg(not(target_os = "windows"))]
        let _ = event_loop;
        if self.app.notify_displays(event, displays) {
            finish_overlay_notify(&mut self.core, &mut *self.app);
        }
    }

    fn wants_active_space_watch(&self) -> bool {
        !self.core.closed && !self.core.shared.is_closed() && self.app.has_on_active_space()
    }

    fn active_space_changed(&mut self, _event_loop: &ActiveEventLoop) {
        if self.core.closed || self.core.shared.is_closed() || self.core.poll_terminal_gpu_loss(&mut *self.app) {
            return;
        }
        if self.app.notify_active_space() {
            finish_overlay_notify(&mut self.core, &mut *self.app);
        }
    }

    fn wants_clock_watch(&self) -> bool {
        !self.core.closed && !self.core.shared.is_closed() && self.app.rt().wants_clock_watch()
    }

    fn invalidate_dormant_clock_memos(&mut self) {
        if !self.core.closed && !self.core.shared.is_closed() {
            self.app.rt_mut().invalidate_dormant_clock_memos();
        }
    }

    fn clock_change(&mut self, _event_loop: &ActiveEventLoop, kind: crate::ClockChangeKind) {
        if self.core.shared.is_closed() || self.core.poll_terminal_gpu_loss(&mut *self.app) {
            return;
        }
        self.app.with_driver(&mut |core, driver| {
            core.notify_clock_change_with_driver(driver, kind);
        });
        self.core.dirty = true;
        if self.core.presence.shown()
            && let Some(w) = self.core.live_window()
        {
            w.request_redraw();
        }
    }

    #[cfg(any(
        target_os = "windows",
        all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
    ))]
    fn turn_ends(&mut self, _event_loop: &ActiveEventLoop, now: Instant) {
        self.core.sync_poll_pace(self.app.rt(), now);
    }

    fn prepare_session_lock_app_wake(&mut self) -> bool {
        if self.core.wayland_surface != crate::WaylandSurface::SessionLock {
            return false;
        }
        self.core.clear_app_wake();
        self.staged_requests = Some(std::mem::take(
            &mut *crate::sync::lock_unpoisoned(&self.core.shared.requests),
        ));
        true
    }

    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        let staged = self.staged_requests.take();
        self.core.sync_with_requests(&mut *self.app, event_loop, staged);
    }

    fn vanish(&mut self) {
        self.core.cancel_after_hidden(&mut *self.app);
        self.core.hide(&mut *self.app);
    }

    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    fn release_wayland_surface(&mut self) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.core.after_hidden.sync = None;
            self.core.clear_raw_handles();
            let _ = self.core.surface.take_live();
            let _ = self.core.surface.take_parked();
            crate::overlay::surface::clear_detached_render_tier(self.app.rt_mut());
            self.core.wayland_globals = None;
            self.core.owned_display = None;
        }
    }

    fn terminate(&mut self) {
        self.core.on_explicit_hide(&mut *self.app);
        self.core.close_tokens();
        self.app.close_updates();
        self.core.close_after_hidden(&mut *self.app);
        self.core.close_after_presented(&mut *self.app);
        self.core.close_after_committed(&mut *self.app);
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn stop_pacing(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(pacing) = self.core.surface.live_mut().and_then(|l| l.pacing.as_mut()) {
            pacing.stop();
        }
        #[cfg(target_os = "windows")]
        if let Some(live) = self.core.surface.live_mut() {
            live.compositor_pace.stop();
        }
    }

    #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
    fn on_material_policy_changed(&mut self) {
        let contrast = crate::platform::preferences::contrast();
        let mut effects = crate::window::shell_hooks::system_material_windows_current_policy();
        effects.high_contrast |= contrast.is_some();
        {
            let rt = self.app.rt_mut();
            rt.set_system_contrast(contrast);
            rt.set_system_increased_contrast(crate::platform::preferences::increased_contrast_with(contrast.is_some()));
            rt.set_system_text_scale(crate::platform::text_scale::current());
            rt.set_system_reduced_transparency(crate::platform::preferences::reduced_transparency());
        }
        if let Some(live) = self.core.surface.live_mut() {
            let redraw = live.materials.on_policy_changed(effects, live.handover.as_mut());
            let now_native = live.materials.native();
            self.app.rt_mut().paint.set_windows_acrylic_materials(now_native);
            if redraw || self.app.rt().stale() {
                self.core.dirty = true;
                if self.core.presence.shown()
                    && let Some(w) = live.backing.window()
                {
                    w.request_redraw();
                }
            }
        } else if self.app.rt().stale() {
            self.core.dirty = true;
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: WakeEvent) {
        let staged = self.staged_requests.take();
        if matches!(event, WakeEvent::App(_)) && staged.is_none() {
            self.core.clear_app_wake();
        }
        if self.core.shared.is_closed() {
            self.core.close_host(&mut *self.app);
            return;
        }
        if self.core.poll_terminal_gpu_loss(&mut *self.app) {
            self.core.close_tokens();
            self.core.close_after_hidden(&mut *self.app);
            self.core.close_after_presented(&mut *self.app);
            self.core.close_after_committed(&mut *self.app);
            return;
        }
        #[cfg(target_os = "windows")]
        if matches!(event, WakeEvent::SessionRevalidate) { self.core.sync_win32_occlusion(&mut *self.app, true); return; }
        self.core.meter.waited();
        #[cfg(target_os = "windows")]
        if let WakeEvent::FrameSlot(_, ticket) = event
            && let Some(live) = self.core.surface.live_mut()
        {
            // The frame that waited for room in the swap chain draws when signalled, or re-checks
            // swap-chain and GPU liveness on the next `about_to_wait` turn after a timeout. It
            // waited from a turn `frame::turn` said had a frame to draw, and that turn left
            // `dirty` and `idle` as they were, so the gate still does.
            let outcome = live.slot.came_back(ticket);
            if outcome == crate::window::slot::CameBack::RecreateSurface {
                self.core.recreate_stalled_surface(&mut *self.app);
            }
        }
        #[cfg(target_os = "macos")]
        if matches!(event, WakeEvent::DisplayTick(_)) {
            let fallback_draw = self.core.surface.live_mut().is_some_and(|live| {
                let Backing::Window(window) = &live.backing;
                crate::platform::display_link::DisplayLink::refresh_stale_slot(&mut live.pacing, window)
            });
            if fallback_draw || self.core.surface.live().and_then(|l| l.pacing.as_ref()).is_some_and(|p| p.paced()) {
                self.core.draw(&mut *self.app, Some(event_loop));
            } else if let Some(pacing) = self.core.surface.live_mut().and_then(|l| l.pacing.as_mut()) {
                pacing.stop_expired();
            }
        }
        #[cfg(target_os = "windows")]
        if matches!(event, WakeEvent::DisplayTick(_)) {
            let fallback_draw = self
                .core
                .surface
                .live_mut()
                .is_some_and(|live| live.compositor_pace.poll_clock_health());
            if fallback_draw
                || self
                    .core
                    .surface
                    .live()
                    .is_some_and(|l| l.compositor_pace.paced())
            {
                self.core.draw(&mut *self.app, Some(event_loop));
            }
        }
        if let WakeEvent::App(_) = event {
            self.core.sync_with_requests(&mut *self.app, event_loop, staged);
        }
    }

    fn owns(&self, id: WindowId) -> bool {
        #[cfg(target_os = "windows")]
        if self.core.cpu.as_ref().is_some_and(|c| c.window.id() == id) {
            return true;
        }
        let window = match self.core.surface.backing() {
            Some(Backing::Window(w)) => Some(w),
            _ => None,
        };
        window.is_some_and(|w| w.id() == id)
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        let core = &mut self.core;
        let app = &mut *self.app;
        if core.closed || core.poll_terminal_gpu_loss(app) { return; }
        if !matches!(event, WindowEvent::RedrawRequested) { core.meter.waited(); }
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. }) {
            if let Some(live) = core.surface.live_mut() {
                let _ = live.poll_pace.step(crate::window::poll_pace::PollPaceEvent::DisplayChanged);
            }
            #[cfg(target_os = "windows")]
            if let Some(cpu) = core.cpu.as_mut() {
                let _ = cpu.poll_pace.step(crate::window::poll_pace::PollPaceEvent::DisplayChanged);
                cpu.pace_grid = None;
            }
        }
        #[cfg(target_os = "macos")]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::ScreenChanged | WindowEvent::Occluded(true))
            && let Some(live) = core.surface.live_mut()
        {
            let Backing::Window(window) = &live.backing;
            crate::platform::display_link::DisplayLink::update_slot(&mut live.pacing, window);
        }
        // Kept while hidden too; macOS reconciles against the hosting `NSPanel`.
        if let WindowEvent::Occluded(occluded) = event {
            core.handle_occluded_event(app, occluded);
            return;
        }
        if let WindowEvent::Focused(focused) = &event {
            #[cfg(target_os = "macos")]
            if core.panel.as_ref().is_some_and(|p| p.is_key() != *focused) { return; }
            #[cfg(all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ))]
            if !*focused
                && let Some(window) = core.live_window()
            {
                let _ = crate::platform::wayland::popup::wire::consumes_parent_window_event(
                    window, &event,
                );
            }
            core.apply_window_focus(app, *focused);
            app.rt_mut().ignore_minimize("an overlay");
            match app.rt_mut().shell_request.take() {
                Some(crate::el::Shell::Close) => core.hide(app),
                Some(shell @ (crate::el::Shell::Quit | crate::el::Shell::Relaunch)) => {
                    let after = shell.after().unwrap_or(crate::quit::After::Exit);
                    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
                    let deferred = crate::window::is_wayland(event_loop)
                        && crate::platform::wayland::flash::any_blocking()
                        && crate::platform::wayland::flash::try_defer_quit(
                            true,
                            core.gpu_loss_failed(),
                            event_loop.exiting(),
                            crate::platform::wayland::flash::has_display_error(event_loop),
                            after,
                        );
                    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
                    let deferred = false;
                    if !deferred && crate::quit::request_programmatic_quit(after) {
                        event_loop.exit();
                    }
                }
                None => {}
            }
        }
        // Hidden too, so the retained surface redraws in the new theme before it's revealed.
        if let WindowEvent::ThemeChanged(theme) = event {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            let dark = crate::window::resolve_theme_changed_dark(
                crate::platform::preferences::reread_dark(),
                theme,
            );
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            let dark = theme == winit::window::Theme::Dark;
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if dark == core.dark {
                return;
            }
            core.release_frame_hold();
            #[cfg(target_os = "macos")]
            core.accent_changed(app.rt_mut(), crate::platform::accent::current_for(dark));
            return core.theme_changed(app.rt_mut(), dark);
        }
        // Hidden too: the queued rects are delivered with the next shown frame.
        match &event {
            #[cfg(not(target_os = "macos"))]
            WindowEvent::Moved(pos) => core.sync_live_origin_at(app.rt_mut(), (pos.x, pos.y)),
            #[cfg(target_os = "macos")]
            WindowEvent::Moved(_) => core.sync_live_origin(app.rt_mut()),
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                core.sync_live_origin(app.rt_mut());
            }
            _ => {}
        }
        if !core.presence.shown() {
            return core.handle_hidden_window_event(app, event_loop, &event);
        }
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        if let Some(window) = core.live_window()
            && crate::platform::wayland::popup::wire::consumes_parent_window_event(window, &event)
        {
            return;
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. })
            && let Some(x11) = &core.x11 { x11.update_geometry(); }
        #[cfg(target_os = "windows")]
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. })
            && let Some(native) = &core.native { native.update_geometry(); }
        // A click gives an overlay that may take keys the focus, as it does the macOS panel; the
        // window manager gives an override-redirect window none.
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let WindowEvent::MouseInput { state: winit::event::ElementState::Pressed, .. } = event
            && !core.pointer_owner.captured_by_injected()
            && let Some(x11) = &core.x11 { x11.request_keys(); }
        use crate::input::host_events;
        if matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } | WindowEvent::MouseInput { .. }) {
            let (drop_event, dirty) = host_events::drop_touch_promoted_mouse(
                app.rt_mut(),
                !matches!(event, WindowEvent::CursorLeft { .. }),
            );
            if drop_event {
                core.dirty |= dirty;
                return;
            }
        }
        let input_enabled = core.options.input.resolved(core.interactive) != OverlayInput::None;
        if input_enabled
            && core.options.keys.takes_keys()
            && matches!(event, WindowEvent::MouseInput { state: winit::event::ElementState::Pressed, .. })
            && let Some(window) = core.live_window().cloned()
        {
            host_events::reset_dead_keys_on_pointer_press(&window, &mut core.ime, app.rt().has_focus());
        }
        core.route_window_input(app, event_loop, event, input_enabled);
    }

    fn about_to_wait(&mut self, _event_loop: &ActiveEventLoop) -> bool {
        let core = &mut self.core;
        let app = &mut *self.app;
        if core.shared.is_closed() {
            core.close_host(app);
            return false;
        }
        if core.poll_terminal_gpu_loss(app) {
            core.close_tokens();
            core.close_after_committed(app);
            return false;
        }
        #[cfg(target_os = "macos")]
        {
            core.fn_key(app);
            core.media_keys(app);
        }
        // A window switched the font families (`Tx::set_font_families`).
        core.dirty |= app.rt_mut().follow_font_families();
        // Pump completed X11 drag-out outcomes and standalone file dialogs whether shown or hidden.
        core.drag_ends_due(app);
        let _ = core.file_dialog_due(app);
        #[cfg(target_os = "windows")]
        core.sync_win32_occlusion(app, false);
        // A fading-out overlay takes no input; it only draws its exit.
        if !core.presence.shown() {
            if !core.dialog_suspend.is_suspended() {
                core.refuse_hidden_file_dialog(app);
            }
            core.poll_after_presented(app);
            core.poll_after_committed(app);
            core.hidden_input(app);
            #[cfg(target_os = "windows")]
            let more = if core.has_cpu() && !core.presence.occluded() { core.draw_cpu(app, Some(_event_loop)) } else { core.draw(app, Some(_event_loop)) };
            #[cfg(not(target_os = "windows"))]
            let more = core.draw(app, Some(_event_loop));
            core.poll_activation_tokens(crate::time::now());
            core.poll_after_hidden(app);
            return core.a11y_turn(app.rt_mut()) || more || core.after_committed.has_pending_next_turn();
        }
        #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
        if let Some(live) = core.surface.live()
            && let Some(x11) = &core.x11
            && let Some((point, desktop)) = x11.take_pointer(live.scale)
        {
            if let Some(point) = point {
                core.observe_pointer(app, point.0, point.1);
            }
            core.follow_pointer(app, _event_loop, desktop);
        }
        #[cfg(target_os = "windows")]
        if core.is_live()
            && let Some((point, desktop)) = core.native.as_ref().and_then(|p| p.take_pointer())
        {
            if let Some(point) = point
                && app.rt().pointer() != Some(point)
            {
                core.observe_pointer(app, point.0, point.1);
            }
            core.follow_pointer(app, _event_loop, desktop);
        }
        // Covering or sleeping displays can come without an event the overlay sees.
        #[cfg(target_os = "macos")]
        if core.surface.live().is_some() { core.sync_occlusion(app); }
        #[cfg(target_os = "macos")]
        if core.surface.live().is_some() && let Some(panel) = &core.panel {
            // Covered or asleep, the 120 Hz regions poll rests; input events still sample.
            panel.observe_pointer(crate::time::now(), !core.presence.occluded());
            let pointer = panel.pointer_state();
            let origin_moved = panel.take_origin_dirty();
            let display_changed = panel.take_display_changed();
            let turned = core.turn_position(app, &pointer);
            if let Some((x, y)) = turned
                && app.rt().pointer() != Some((x, y))
            {
                core.observe_pointer(app, x, y);
            }
            let is_follow_placement = core
                .options
                .placement
                .is_some_and(OverlayPlacement::is_follow_pointer);
            if core.position_owner.is_managed()
                && core.options.follow_pointer
                && core.options.display == DisplayTarget::UnderPointer
                && (display_changed || (!is_follow_placement && turned.is_some()))
            {
                let size = core.at.size;
                core.resolve_size(_event_loop);
                if size != core.at.size {
                    core.resized(app, _event_loop);
                } else if let Some(panel) = &core.panel {
                    panel.place_sized(core.at, &core.options, core.sizing.mode, core.pointer_edge);
                }
                core.sync_live_origin(app.rt_mut());
            } else if core.position_owner.is_managed()
                && is_follow_placement
                && (origin_moved || turned.is_some())
            {
                if !origin_moved
                    && let Some(panel) = &core.panel
                {
                    panel.place_follow(core.at, &core.options, core.sizing.mode, core.pointer_edge);
                }
                core.sync_live_origin(app.rt_mut());
            } else if origin_moved {
                core.sync_live_origin(app.rt_mut());
            }
        }
        core.flush_files(app);
        core.poll_after_presented(app);
        core.poll_after_committed(app);
        #[cfg(target_os = "windows")]
        let more = if core.has_cpu() && !core.presence.occluded() { core.draw_cpu(app, Some(_event_loop)) } else { core.draw(app, Some(_event_loop)) };
        #[cfg(not(target_os = "windows"))]
        let more = core.draw(app, Some(_event_loop));
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if core.presence.shown() && crate::window::is_wayland(_event_loop) {
            crate::platform::wayland::primary_selection::wire::ensure_for_event_loop(_event_loop);
            crate::platform::wayland::drop::ensure_clipboard_for_event_loop(_event_loop);
        }
        core.poll_activation_tokens(crate::time::now());
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        let more = more | core.sync_native_drop_target(app.rt_mut());
        core.apply_cursor(app.rt());
        let a11y = core.a11y_turn(app.rt_mut());
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            core.sync_layer_secure_focus(app.rt());
            core.sync_layer_drop_interest(app.rt());
        }
        a11y || more || core.after_committed.has_pending_next_turn()
    }

    fn has_live_wayland_layer(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        return matches!(self.core.surface.live().map(|l| &l.backing), Some(Backing::Layer(layer)) if layer.is_live())
            || self.core.has_live_pending_layer()
            || self.core.has_live_wayland_backdrop_watch()
            || self.core.has_live_wayland_hide_sync()
            || self.core.has_live_wayland_activation_tokens()
            || self.core.has_live_wayland_present();
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        false
    }

    fn has_pending_platform_events(&self) -> bool {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        return matches!(self.core.surface.live().map(|l| &l.backing), Some(Backing::Layer(layer)) if layer.has_pending_events())
            || self.core.has_pending_layer_events()
            || self.core.has_pending_wayland_backdrop_events()
            || self.core.has_pending_wayland_hide_sync_events()
            || self.core.has_pending_wayland_activation_token_events()
            || self.core.has_pending_wayland_present_events();
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        false
    }

    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn primary_selection_lost(&mut self) {
        #[cfg(target_os = "linux")]
        self.app.rt_mut().primary_selection_lost();
    }
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn primary_text_wanted(&mut self, source: u64) -> bool {
        #[cfg(target_os = "linux")]
        if self.app.rt_mut().primary_text_wanted(source) {
            self.core.primary_due(self.app.as_mut());
            return true;
        }
        #[cfg(not(target_os = "linux"))]
        let _ = source;
        false
    }

    fn keeps_loop(&self) -> bool {
        false
    }

    fn cancel_menus(&mut self) {
        self.app.popup_cancel(&mut self.core.popup);
        self.app.file_dialog_cancel(&mut self.core.file_dialog);
    }

    fn poll_file_dialog(&mut self) {
        let _ = self.core.file_dialog_due(&mut *self.app);
    }

    fn has_active_file_dialog(&self) -> bool {
        self.core.has_active_file_dialog(self.app.rt())
    }

    fn sync_file_dialog_suspension(&mut self, event_loop: &ActiveEventLoop, active: bool) {
        self.core.sync_file_dialog_suspension(&mut *self.app, event_loop, active);
    }

    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn as_inspect_overlay(&mut self) -> Option<&mut OverlayHost> {
        Some(self)
    }

    #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
    fn as_inspect_overlay_ref(&self) -> Option<&OverlayHost> {
        Some(self)
    }
}

impl PendingOverlay for OverlayHost {
    fn set_app_wake_gate(&mut self, gate: crate::window::WakeGate) { self.core.app_woken = Some(gate); }
    fn set_virtual_file_dialogs(&mut self, enabled: bool) { self.core.file_dialog.set_virtual_dialogs(enabled); }
    #[cfg(target_os = "windows")]
    fn set_slot_wake_ticketed(&mut self, wake: SlotWake) { self.core.set_slot_wake_ticketed(wake); }
    fn connect(&mut self, wake: Waker, frame_wake: Waker, slot_wake: Waker, gpu: Rc<RefCell<Weak<Gpu>>>) {
        self.core.connect(&mut *self.app, wake, frame_wake, slot_wake, gpu);
    }
    fn inherit_font_smoothing(&mut self, mode: crate::FontSmoothing) { OverlayHost::inherit_font_smoothing(self, mode); }
    fn inherit_wheel_glide(&mut self, on: bool) { OverlayHost::inherit_wheel_glide(self, on); }
    fn inherit_wheel_curve(&mut self, curve: crate::WheelCurve) {
        OverlayHost::inherit_wheel_curve(self, curve);
    }
    fn inherit_wheel_line(&mut self, points: Option<f32>) {
        OverlayHost::inherit_wheel_line(self, points);
    }
    fn inherit_trackpad_momentum(&mut self, on: bool) {
        OverlayHost::inherit_trackpad_momentum(self, on);
    }
    fn inherit_in_window_popup_menus(&mut self, enabled: bool) {
        OverlayHost::inherit_in_window_popup_menus(self, enabled);
    }
    fn set_prewarm_effects(&mut self, effects: crate::PrewarmEffects) {
        OverlayHost::set_prewarm_effects(self, effects);
    }
    fn inherit_prewarm_shaders(&mut self, specs: &[crate::ShaderSpec]) {
        OverlayHost::inherit_prewarm_shaders(self, specs);
    }
    fn set_gpu_loss_latch(&mut self, latch: Option<Arc<crate::render::loss_latch::GpuLossLatch>>) {
        OverlayHost::set_gpu_loss_latch(self, latch);
    }
    fn opens_at_launch(&self) -> bool {
        self.core.options.prewarm
            || matches!(
                crate::sync::lock_unpoisoned(&self.core.shared.requests).visibility,
                Some(super::requests::Visibility::Show(_))
            )
    }
    fn into_overlay_host(self: Box<Self>) -> OverlayHost { *self }
    #[cfg(any(test, feature = "test-hooks"))]
    fn font_smoothing(&self) -> crate::FontSmoothing {
        self.app.rt().font_smoothing()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn wheel_glide(&self) -> bool {
        self.app.rt().wheel_glide()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn wheel_curve(&self) -> crate::WheelCurve {
        self.app.rt().wheel_curve()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn wheel_line(&self) -> Option<f32> {
        self.app.rt().wheel_line()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn trackpad_momentum(&self) -> bool {
        self.app.rt().trackpad_momentum()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn in_window_popup_menus(&self) -> bool {
        self.app.rt().in_window_popup_menus()
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn prewarm_shaders(&self) -> &[crate::ShaderSpec] {
        &self.core.prewarm_shaders
    }
    #[cfg(any(test, feature = "test-hooks"))]
    fn gpu_loss_latch(&self) -> Option<Arc<crate::render::loss_latch::GpuLossLatch>> {
        self.core.terminal_loss.latch().cloned()
    }
}
