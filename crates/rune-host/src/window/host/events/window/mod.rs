//! Window events: the checks every one passes, focus, files and paint, then the geometry,
//! keyboard and pointer paths that carry it out.

use super::super::*;
use super::*;

#[doc(hidden)] pub mod geometry;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use geometry::clear_surface_cover_on_resize;
#[doc(hidden)] pub mod keys;
#[doc(hidden)] pub use keys::window_key_fallback;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use keys::{is_windows_close_chord, resolve_window_key_fallback};
#[doc(hidden)] pub mod pointer;

/// Whether `handle_window_event` defers `note_input_now`, `timer_frame.no_longer_quiet`, and
/// `loop_frame.touched` until the event's handler confirms a redraw is needed.
#[doc(hidden)] pub fn defers_input_wake(event: &WindowEvent) -> bool {
    matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::Ime(_))
}

/// Whether `event` is user input targeting a macOS window that should probe and clear a stale
/// `Cover::System` when AppKit already reports the window visible and unminimized.
#[cfg(any(target_os = "macos", test))]
#[inline]
pub(crate) fn should_probe_macos_stale_system_cover(event: &WindowEvent) -> bool {
    matches!(
        event,
        WindowEvent::CursorMoved { .. }
            | WindowEvent::CursorEntered { .. }
            | WindowEvent::MouseInput { .. }
            | WindowEvent::MouseWheel { .. }
            | WindowEvent::Touch(_)
            | WindowEvent::PinchGesture { .. }
            | WindowEvent::RotationGesture { .. }
            | WindowEvent::DoubleTapGesture { .. }
            | WindowEvent::KeyboardInput { .. }
            | WindowEvent::Ime(_)
    )
}

/// Returns `true` only when a cover update genuinely transitioned a window from covered to
/// uncovered. A no-op `Occluded(false)` confirming visibility already drawn under `PresumeShown`
/// returns `false` so Frame 1's `Damage` baseline is preserved.
#[inline]
#[doc(hidden)] pub fn cover_transition_uncovered(was_covered: bool, now_covered: bool) -> bool {
    was_covered && !now_covered
}

impl Host {
    #[doc(hidden)] pub fn handle_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        id: WindowId,
        event: WindowEvent,
    ) {
        if self.win.as_ref().is_none_or(|w| w.window.id() != id) {
            return;
        }
        if matches!(event, WindowEvent::Destroyed) {
            #[cfg(all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ))]
            {
                if self.wayland
                    && let Some(w) = &self.win
                {
                    let _ = crate::platform::wayland::popup::wire::consumes_parent_window_event(
                        &w.window, &event,
                    );
                }
                self.cancel_wayland_flash();
            }
            self.destroyed(event_loop);
            return;
        }
        // A window replaying `--window-script` takes its pointer from the script alone.
        if self.drops_window_script_event(&event) {
            return;
        }
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        if self.wayland
            && self.win.as_ref().is_some_and(|w| {
                crate::platform::wayland::popup::wire::consumes_parent_window_event(
                    &w.window, &event,
                )
            })
        {
            return;
        }
        if self.poll_gpu_loss() {
            if matches!(event, WindowEvent::Focused(false) | WindowEvent::Occluded(true)) || matches!(event, WindowEvent::Resized(s) if s.width == 0 || s.height == 0) {
                self.release_shortcuts_inhibit();
            }
            match crate::window::host::gpu_loss::classify_latched_window_event(&event) {
                crate::window::host::gpu_loss::LatchedEvent::Close => {
                    self.close_requested(event_loop)
                }
                crate::window::host::gpu_loss::LatchedEvent::ModifiersChanged(state) => {
                    self.mods = state;
                    self.app.rt_mut().set_key_modifier_state(
                        crate::input::host_events::map_key_modifier_state(state),
                    );
                }
                crate::window::host::gpu_loss::LatchedEvent::Keyboard => {
                    if let WindowEvent::KeyboardInput { ref event, .. } = event {
                        self.handle_latched_keyboard(event_loop, event);
                    }
                }
                crate::window::host::gpu_loss::LatchedEvent::Drop => {}
            }
            return;
        }
        // Defer `CursorMoved` and `Ime` until their handlers know whether the event requests a
        // redraw so no-op motion or idle IME repeats do not inflate `input_to_frame` or lift
        // ambient frame caps.
        if !defers_input_wake(&event) && crate::input::time::current().is_some() {
            self.note_input_now();
        }
        self.a11y_window_event(&event);
        // What says whether other windows cover it (`look`): the pointer reaching it shows some
        // of it; its own move, size or focus makes the next frame look.
        #[cfg(target_os = "windows")]
        {
            let _ = self.reconcile_win32_system_occluded(event_loop);
            if self.life.finished() || self.win.is_none() {
                return;
            }
            match &event {
                WindowEvent::CursorMoved { .. }
                | WindowEvent::CursorEntered { .. }
                | WindowEvent::MouseInput { .. }
                | WindowEvent::MouseWheel { .. } => {
                    if self.life.covered_by(Cover::System)
                        && let Some(hwnd) = self.win.as_ref().and_then(|w| crate::platform::win32::hwnd(&w.window))
                    {
                        let _ = crate::platform::win32::dpi_drag::refresh_system_occluded(hwnd, true);
                        let _ = self.reconcile_win32_system_occluded(event_loop);
                        if self.life.finished() || self.win.is_none() {
                            return;
                        }
                    }
                    self.sighted();
                }
                // Preserve the 250 ms occlusion throttle during interactive drags/resizes instead of
                // walking the desktop z-order on every frame while the modal loop captures the pointer.
                WindowEvent::Moved(_) | WindowEvent::Resized(_)
                    if self.win.as_ref().is_some_and(|w| crate::platform::win32::in_size_move(&w.window)) => {}
                WindowEvent::Focused(false) => {
                    self.look_stale();
                    if self.life.shown()
                        && !self.life.covered()
                        && self.idle
                        && self.look_and_flush_rest(event_loop)
                    {
                        return;
                    }
                }
                WindowEvent::Focused(true)
                | WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::ScreenChanged => self.look_stale(),
                _ => {}
            }
        }
        #[cfg(target_os = "macos")]
        if self.life.covered_by(Cover::System)
            && !self.life.finished()
            && should_probe_macos_stale_system_cover(&event)
        {
            let _ = self.recover_stale_macos_system_cover();
        }
        #[cfg(target_os = "macos")]
        if !matches!(event, WindowEvent::RedrawRequested) && let Some(w) = &mut self.win {
            w.native.demote_expose.clear();
        }
        if !matches!(event, WindowEvent::RedrawRequested)
            && !defers_input_wake(&event)
            && let Some(w) = &mut self.win
        {
            w.timer_frame.no_longer_quiet();
            if matches!(event, WindowEvent::MouseWheel { .. }) {
                w.loop_frame.touched_wheel();
            } else {
                w.loop_frame.touched();
            }
        }
        #[cfg(target_os = "windows")]
        let display_changed = if let Some(w) = &mut self.win {
            match event {
                WindowEvent::Resized(s) if s.width == 0 || s.height == 0 => false,
                WindowEvent::Moved(_) | WindowEvent::Resized(_) => {
                    w.invalidate_display_hz_if_monitor_changed()
                }
                WindowEvent::ScaleFactorChanged { .. } | WindowEvent::ScreenChanged => {
                    w.invalidate_display_hz();
                    true
                }
                _ => false,
            }
        } else {
            false
        };
        #[cfg(not(target_os = "windows"))]
        let display_changed = if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::ScreenChanged
        ) && let Some(w) = &mut self.win
        {
            w.invalidate_display_hz();
            true
        } else {
            false
        };
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        if display_changed
            && (cfg!(target_os = "windows")
                || matches!(
                    event,
                    WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::ScreenChanged
                ))
            && let Some(w) = &mut self.win
        {
            w.on_settle_pace_display_changed();
            for _effect in w
                .native
                .poll_pace
                .step(crate::window::poll_pace::PollPaceEvent::DisplayChanged)
            {}
            #[cfg(all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ))]
            if self.wayland {
                crate::platform::wayland::pointer::note_window_output_changed(&w.window);
            }
        }
        #[cfg(target_os = "macos")]
        let event = if matches!(event, WindowEvent::Occluded(true))
            && !self.macos_window.launcher
            && let Some(w) = self.win.as_ref()
        {
            WindowEvent::Occluded(geometry::resolve_macos_occluded(
                true,
                w.natively_occluded(),
                w.is_minimized_native(),
            ))
        } else {
            event
        };
        #[cfg(target_os = "macos")]
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::ScreenChanged
                | WindowEvent::Occluded(true)
        ) && let Some(w) = &mut self.win
        {
            crate::platform::display_link::DisplayLink::update_slot(
                &mut w.native.pacing,
                &w.window,
            );
        }
        if matches!(&event, WindowEvent::ScaleFactorChanged { .. }) {
            self.apply_placement(event_loop);
        }
        match event {
            WindowEvent::Focused(focused) => {
                if !self.on_focus_prologue(event_loop, focused) {
                    return;
                }
                if self.life.finished() || self.win.is_none() {
                    return;
                }
            }
            WindowEvent::CloseRequested => {
                if self.dispatch_window_event_hook(event_loop, &event) {
                    return;
                }
                self.close_requested(event_loop);
                return;
            }
            WindowEvent::HoveredFile(path) => {
                self.on_hovered_file(path);
                return;
            }
            WindowEvent::DroppedFile(path) => {
                self.on_dropped_file(path);
                return;
            }
            WindowEvent::HoveredFileCancelled => {
                self.on_hovered_file_cancelled();
                return;
            }
            WindowEvent::RedrawRequested => {
                self.paint(event_loop);
                return;
            }
            _ => {}
        }
        // Occluded or minimised mid-move: land, so the window comes back at its new size.
        let stops = match &event {
            WindowEvent::Occluded(occluded) => {
                *occluded && !(self.macos_window.launcher && cfg!(target_os = "macos"))
            }
            WindowEvent::Resized(size) => size.width == 0 || size.height == 0,
            _ => false,
        };
        if stops {
            #[cfg(target_os = "windows")]
            if let Some(l) = self.win.as_mut() {
                l.native.tooltip.hide();
            }
            self.land_frame();
            if matches!(event, WindowEvent::Occluded(true)) {
                self.land_opacity_if_occluded();
            } else {
                self.land_opacity();
            }
        }
        // Minimised on Windows, where no occlusion event need say so.
        if matches!(event, WindowEvent::Resized(size) if size.width == 0 || size.height == 0)
            && self.rest_step_and_flush(event_loop, RestEvent::Unseen)
        {
            return;
        }
        if let WindowEvent::Occluded(occluded) = &event {
            let occluded = *occluded;
            if occluded { self.revoke_stall_present(); }
            if self.dispatch_window_event_hook(event_loop, &event) {
                return;
            }
            self.placement_watch.mark_dirty();
            crate::marks::mark(if occluded {
                "window.covered"
            } else {
                "window.uncovered"
            });
            // Alpha-zero launcher panels remain renderable on explicit invalidation.
            // Their native occlusion transitions must not settle or redraw a reveal.
            #[cfg(target_os = "macos")]
            let was_shrunk = !occluded
                && self.life.shown()
                && (self.hidden_surface.is_detached() || self.win.as_ref().is_some_and(|w| w.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk));
            if !(self.macos_window.launcher && cfg!(target_os = "macos")) {
                let was_covered = self.life.covered();
                let rest_before = self.rest;
                self.set_cover(Cover::System, occluded);
                if cover_transition_uncovered(was_covered, self.life.covered())
                    && let Some(w) = self.win.as_mut()
                {
                    w.damage.reset();
                }
                if occluded && self.flush_rest_if_ran(event_loop, rest_before) {
                    return;
                }
                if self.release_gpu_minimized.is_some() {
                    if occluded {
                        if self.is_minimized_now() {
                            self.note_window_minimized(crate::time::now());
                        }
                    } else {
                        self.note_window_restored();
                    }
                }
            } else {
                if !occluded && let Some(w) = self.win.as_mut() {
                    w.damage.reset();
                }
                #[cfg(target_os = "macos")]
                if !occluded
                    && let Some(w) = self.win.as_mut()
                    && !w.native.mode.cpu_draws()
                {
                    crate::platform::display_link::DisplayLink::rebuild_or_create_slot(
                        &mut w.native.pacing,
                        &w.window,
                        &self.frame_wake,
                        |p| self.pacing_config.apply(p),
                    );
                }
            }
            #[cfg(target_os = "macos")]
            if !occluded && !self.macos_window.launcher {
                self.on_macos_window_uncovered_internal(event_loop, was_shrunk);
            }
            return;
        }
        if matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::ScreenChanged
        ) {
            self.placement_watch.mark_dirty();
        }
        if matches!(
            event,
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } | WindowEvent::ScreenChanged
        ) {
            self.sync_origin();
        }
        if self.drops_promoted_touch(&event) {
            return;
        }
        #[cfg(target_os = "macos")]
        if matches!(event, WindowEvent::CursorMoved { .. }) {
            self.drain_macos_quick_look();
        }
        if self.dispatch_window_event_hook(event_loop, &event) {
            return;
        }
        if matches!(
            event,
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                ..
            }
        ) {
            #[cfg(any(
                target_os = "macos",
                target_os = "windows",
                all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
            ))]
            {
                let _ = self.drain_native_view_focus();
                if let Some(l) = &self.win
                    && l.native.native_views.has_hosted_first_responder()
                {
                    l.native.native_views.schedule_reclaim_on_rune_press();
                }
            }
            if let Some(l) = &self.win {
                host_events::reset_dead_keys_on_pointer_press(
                    &l.window,
                    &mut self.ime,
                    self.app.rt().has_focus(),
                );
            }
        }
        match event {
            WindowEvent::Moved(_) => self.on_moved(event_loop, display_changed),
            WindowEvent::Resized(size) => self.on_resized(event_loop, size, display_changed),
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                self.on_scale_factor_changed(event_loop, scale_factor)
            }
            WindowEvent::ThemeChanged(theme) => self.on_theme_changed(theme),
            WindowEvent::ModifiersChanged(m) => self.on_modifiers_changed(m),
            WindowEvent::Focused(focused) => self.on_focus(focused),
            WindowEvent::KeyboardInput {
                event,
                is_synthetic: false,
                ..
            } => self.on_keyboard_input(event_loop, event),
            WindowEvent::Ime(ime) => self.on_ime(event_loop, ime),
            WindowEvent::MouseWheel { delta, phase, source, inverted, momentum, .. } => self.on_wheel(delta, phase, source, inverted, momentum),
            WindowEvent::PinchGesture { delta, phase, .. } => self.on_pinch(delta, phase),
            WindowEvent::RotationGesture { delta, phase, .. } => self.on_rotation(delta, phase),
            WindowEvent::DoubleTapGesture { .. } => self.on_double_tap(),
            WindowEvent::CursorEntered { .. } => {
                #[cfg(all(
                    unix,
                    not(target_os = "macos"),
                    not(target_os = "ios"),
                    not(target_os = "android")
                ))]
                if self.wayland
                    && let Some(w) = &self.win
                {
                    crate::platform::wayland::pointer::note_window_enter(&w.window);
                }
            }
            WindowEvent::CursorMoved { position, .. } => self.on_cursor_moved(position),
            WindowEvent::CursorLeft { .. } => self.on_cursor_left(),
            WindowEvent::CaptureLost => self.on_capture_lost(),
            WindowEvent::Touch(touch) => self.on_touch(touch, event_loop),
            WindowEvent::MouseInput { state, button, .. }
                if self.app.rt().diverts_pointer_input() =>
            {
                self.on_mouse_diverted(state, button)
            }
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => self.on_mouse_left(state, event_loop),
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Right,
                ..
            } => self.on_mouse_right(state, event_loop),
            WindowEvent::MouseInput { state, button, .. } => {
                self.on_mouse_other(state, button, event_loop)
            }
            _ => {}
        }
    }

    /// Runs `App::on_window_event` before Rune's input pipeline. Returns `true` only when
    /// default handling should be skipped (either a consumable input event returned `true` or
    /// the hook closed/finished the window). Zero overhead when unregistered.
    fn dispatch_window_event_hook(
        &mut self,
        event_loop: &ActiveEventLoop,
        event: &WindowEvent,
    ) -> bool {
        self.dispatch_window_event_hook_in(Some(event_loop), event)
    }

    #[cfg(target_os = "windows")]
    pub(crate) fn dispatch_win32_occluded_hook(&mut self, occluded: bool) -> bool {
        self.dispatch_window_event_hook_in(None, &WindowEvent::Occluded(occluded))
    }

    fn dispatch_window_event_hook_in(
        &mut self,
        event_loop: Option<&ActiveEventLoop>,
        event: &WindowEvent,
    ) -> bool {
        if !self.app.has_window_event() {
            return false;
        }
        let Some(scale) = self.win.as_ref().map(|w| w.window.scale_factor()) else {
            return false;
        };
        let is_left = matches!(event, WindowEvent::CursorLeft { .. });
        match event {
            WindowEvent::CursorMoved { position, .. } => {
                let s = crate::input::window_event::sanitize_scale(scale);
                self.app
                    .rt_mut()
                    .set_hook_pointer(Some(((position.x / s) as f32, (position.y / s) as f32)));
            }
            WindowEvent::CursorLeft { .. } => {
                let rt = self.app.rt_mut();
                rt.set_hook_pointer(None);
                rt.clear_cursor_override();
            }
            _ => {}
        }
        let pointer_pos = {
            let rt = self.app.rt();
            rt.hook_pointer()
                .or_else(|| rt.pointer().map(|(x, y)| (x * rt.zoom(), y * rt.zoom())))
        };
        let Some(mapped) =
            crate::input::window_event::from_winit(event, self.mods, scale, pointer_pos)
        else {
            return false;
        };
        let outcome = self.app.run_on_window_event(&mapped);
        let can_sync_cursor = self.life.shown() && !self.gpu_loss_failed();
        if (outcome.sync_host || is_left)
            && let Some(l) = self.win.as_mut()
        {
            if let Some(action) = self.app.rt_mut().take_titlebar_action()
                && l.run_titlebar_action(self.app.rt_mut(), action)
            {
                finish_host_titlebar_action(&mut *self.app, action);
            }
            if let Some(edge) = self.app.rt_mut().take_window_resize_drag()
                && l.drag_resize_window(edge)
            {
                cancel_os_grab_pointer(&mut *self.app);
            }
            if can_sync_cursor {
                let focused = l.window.has_focus();
                let rt = self.app.rt_mut();
                l.apply_pointer_lock_core(rt, focused);
                l.apply_cursor_core(rt, focused);
            }
        }
        if outcome.sync_host {
            self.start_pending_drag_out();
        }
        let suppress =
            crate::input::window_event::should_suppress_default(&mapped, outcome.consumed);
        if suppress && matches!(event, WindowEvent::Ime(_)) {
            self.ime.reset_dead_key();
        }
        if outcome.redraw {
            if defers_input_wake(event) && crate::input::time::current().is_some() {
                self.note_input_now();
            }
            if let Some(l) = self.win.as_mut() {
                l.timer_frame.no_longer_quiet();
                l.loop_frame.touched();
                l.request_redraw();
            }
            self.reset_frame_hold();
        }
        if outcome.sync_host {
            if let Some(event_loop) = event_loop {
                self.shell(event_loop);
            } else if let Some(l) = self.win.as_ref() {
                l.request_redraw();
            }
            if self.life.finished() || self.win.is_none() {
                return true;
            }
        }
        suppress
    }

    #[doc(hidden)] pub fn on_theme_changed(&mut self, theme: Theme) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        if self.args.theme.is_none() {
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            {
                let dark = crate::window::resolve_theme_changed_dark(
                    crate::platform::preferences::reread_dark(),
                    theme,
                );
                let rt = app.rt_mut();
                let changed = rt.env.system_dark != dark;
                rt.set_system_dark(dark);
                #[cfg(target_os = "macos")]
                let accent_changed = {
                    let accent = crate::platform::accent::current_for_scheme(self.color_scheme, dark);
                    let prev = rt.system_accent();
                    rt.set_system_accent(accent);
                    accent != prev
                };
                #[cfg(not(target_os = "macos"))]
                let accent_changed = false;
                if changed || accent_changed || rt.help_tooltip().is_some() {
                    l.request_redraw();
                }
            }
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                let dark = crate::window::resolve_theme_changed_dark(None, theme);
                app.rt_mut().set_system_dark(dark);
                l.request_redraw();
            }
            #[cfg(target_os = "windows")]
            {
                // Vendored winit updates `preferred_theme` in `set_theme`, so `WM_SETTINGCHANGE`
                // skips overridden windows; keep the restore in case a queued `ThemeChanged`
                // raced `set_theme`.
                if let Some(explicit) = crate::window::color_scheme::winit_theme(
                    self.color_scheme.effective_for_window(crate::window::app_color_scheme()),
                )
                {
                    l.window.set_theme(Some(explicit));
                }
                self.sync_window_backdrop(true);
                self.sync_subpixel_order();
                self.note_edr_screen_change();
            }
        }
    }

    /// Presents native macOS Look Up for the visible, non-redacted word at logical top-down
    /// window point `(wx, wy)`, if any.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn show_macos_lookup_at(&mut self, wx: f64, wy: f64) {
        if !self.life.shown() || self.life.finished() || self.poll_gpu_loss() {
            return;
        }
        let Some(scale) = self.win.as_ref().map(|w| w.window.scale_factor()) else {
            return;
        };
        if !(scale.is_finite() && scale > 0.0) {
            return;
        }
        let Some((vx, vy)) = self.app.map_physical_point(wx * scale, wy * scale) else {
            return;
        };
        let Some(found) = self.app.rt().word_at_point(vx, vy) else {
            return;
        };
        let zoom = f64::from(self.app.rt().zoom());
        let baseline_pt = [
            f64::from(found.baseline_origin[0]) * zoom,
            f64::from(found.baseline_origin[1]) * zoom,
        ];
        let font_size = found.font_size * (zoom as f32);
        if let Some(l) = self.win.as_ref() {
            crate::platform::macos::lookup::show_definition(
                &l.window,
                &found.word,
                baseline_pt,
                font_size,
            );
        }
    }

    /// Drains any pending `WinitView::quickLookWithEvent:` request for this window.
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn drain_macos_quick_look(&mut self) {
        let Some(id) = self.win.as_ref().map(|w| w.window.id()) else {
            return;
        };
        if let Some((wx, wy)) = winit::platform::macos::take_quick_look(id) {
            self.show_macos_lookup_at(wx, wy);
        }
    }

    /// Drains any pending unhandled `Ctrl+Cmd+D` Look Up request for this window, querying the
    /// live pointer position inside its content view (falling back to the runtime's last pointer).
    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn drain_macos_keyboard_lookup(&mut self) {
        let Some(id) = self.win.as_ref().map(|w| w.window.id()) else {
            return;
        };
        if !crate::platform::macos::lookup::take_keyboard_lookup(id) {
            return;
        }
        let pt = self
            .win
            .as_ref()
            .and_then(|l| crate::platform::macos::lookup::pointer_in_window(&l.window))
            .or_else(|| {
                let rt = self.app.rt();
                let zoom = f64::from(rt.zoom());
                rt.pointer()
                    .map(|(x, y)| (f64::from(x) * zoom, f64::from(y) * zoom))
            });
        if let Some((wx, wy)) = pt {
            self.show_macos_lookup_at(wx, wy);
        }
    }

    /// Windows: drains any latched shell/session occlusion edge from `dpi_drag` and updates
    /// `Cover::System`, `Look`, and `CoveredDraw`. Returns `true` when an uncover ran `look_and_flush_rest`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn reconcile_win32_system_occluded(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if !self.life.shown() || self.life.finished() || self.poll_gpu_loss() { return false; }
        let Some(hwnd) = self.win.as_ref().and_then(|w| crate::platform::win32::hwnd(&w.window)) else { return false };
        let Some(occluded) = crate::platform::win32::dpi_drag::take_system_occluded_change(hwnd) else { return false };
        if self.life.covered_by(Cover::System) == occluded { return false; }
        let was_covered = self.life.covered();
        if occluded {
            let shell_hidden = self.is_minimized_now()
                || crate::platform::win32::occlusion::is_session_inactive_for_desktop()
                || crate::platform::win32::occlusion::cloak_hook_installed();
            let moving = !shell_hidden && self.app.rt().loops_shown();
            if let Some(l) = self.win.as_mut() {
                l.native.tooltip.hide();
                l.native.look = l.native.look.step(crate::window::win32::look::LookEvent::Found {
                    seen: false, moving, shell_hidden, now: crate::time::now(),
                }).0;
                l.covered_draw = l.covered_draw.step(crate::window::win32::covered_draw::CoveredDrawEvent::Defer);
            }
            self.land_frame();
            self.land_opacity_if_occluded();
        }
        if self.dispatch_window_event_hook(event_loop, &WindowEvent::Occluded(occluded)) { return false; }
        self.placement_watch.mark_dirty();
        crate::marks::mark(if occluded { "window.covered" } else { "window.uncovered" });
        let rest_before = self.rest;
        self.set_cover(Cover::System, occluded);
        let uncovered_looked = !occluded && self.life.shown();
        if uncovered_looked {
            self.look_stale();
            if self.look_and_flush_rest(event_loop) { return true; }
        }
        if cover_transition_uncovered(was_covered, self.life.covered()) && let Some(w) = self.win.as_mut() {
            w.damage.reset();
        }
        if occluded && self.flush_rest_if_ran(event_loop, rest_before) { return false; }
        if self.release_gpu_minimized.is_some() {
            if occluded && self.is_minimized_now() { self.note_window_minimized(crate::time::now()); }
            else if !occluded { self.note_window_restored(); }
        }
        uncovered_looked
    }
}

#[cfg(test)]
mod tests {
    use winit::dpi::{PhysicalPosition, PhysicalSize};
    use winit::event::{
        DeviceId, ElementState, Ime, Modifiers, MouseButton, MouseScrollDelta, MouseScrollSource,
        TouchPhase,
        WindowEvent,
    };

    use super::should_probe_macos_stale_system_cover;

    #[test]
    fn macos_stale_system_cover_probe_matches_user_input_only() {
        let dev = DeviceId::dummy();
        let probes = [
            WindowEvent::CursorMoved { device_id: dev, position: PhysicalPosition::new(1.0, 2.0), time: None },
            WindowEvent::CursorEntered { device_id: dev },
            WindowEvent::MouseInput {
                device_id: dev,
                state: ElementState::Pressed,
                button: MouseButton::Left,
                time: None,
            },
            WindowEvent::MouseWheel {
                device_id: dev,
                delta: MouseScrollDelta::LineDelta(0.0, 1.0),
                phase: TouchPhase::Moved,
                source: MouseScrollSource::Unknown,
                inverted: None,
                momentum: None,
                may_begin: None,
                momentum_follows: None,
                time: None,
            },
            WindowEvent::PinchGesture { device_id: dev, delta: 0.1, phase: TouchPhase::Moved },
            WindowEvent::RotationGesture { device_id: dev, delta: 1.0, phase: TouchPhase::Moved },
            WindowEvent::DoubleTapGesture { device_id: dev },
            WindowEvent::Ime(Ime::Commit(String::new())),
        ];
        for ev in &probes {
            assert!(should_probe_macos_stale_system_cover(ev), "expected probe for {ev:?}");
        }
        let non_probes = [
            WindowEvent::Occluded(true),
            WindowEvent::Occluded(false),
            WindowEvent::Focused(true),
            WindowEvent::Focused(false),
            WindowEvent::RedrawRequested,
            WindowEvent::CursorLeft { device_id: dev },
            WindowEvent::ModifiersChanged(Modifiers::default()),
            WindowEvent::Moved(PhysicalPosition::new(0, 0)),
            WindowEvent::Resized(PhysicalSize::new(100, 100)),
            WindowEvent::ScreenChanged,
        ];
        for ev in &non_probes {
            assert!(!should_probe_macos_stale_system_cover(ev), "unexpected probe for {ev:?}");
        }
    }
}
