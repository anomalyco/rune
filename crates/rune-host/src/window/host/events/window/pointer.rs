//! Pointer and gesture input: moves, buttons, touches, wheel and magnify, and the drag-out they start.

mod drag;
mod gestures;

use super::*;
use super::cursor_moved_physical_core;
use drag::begin_host_drag_out;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum CursorMoveStep {
    ApplyCursor,
    NoteInput,
    RequestRedraw,
}

/// Orders post-`CursorMoved` host updates: apply the OS cursor unconditionally so deferred frames
/// cannot leave it stale, notify input pacing before `request_redraw` so `FrameCap` lifts ambient
/// or unfocused caps first, then request the redraw.
#[inline]
#[doc(hidden)] pub fn for_each_cursor_move_step(
    redraw: bool,
    has_input_time: bool,
    mut run: impl FnMut(CursorMoveStep),
) {
    run(CursorMoveStep::ApplyCursor);
    if redraw {
        if has_input_time {
            run(CursorMoveStep::NoteInput);
        }
        run(CursorMoveStep::RequestRedraw);
    }
}

/// Whether `Host::dispatch_mouse_button` still needs to push the OS cursor after running
/// `dispatch_immediate_pointer`: `run_immediate_dispatch` already calls `sync_platform_core` when
/// it runs on a shown window, whereas batched dispatch, off-plane events, no-op immediate turns,
/// and hidden windows still need an immediate `apply_cursor_core`.
#[inline]
#[doc(hidden)] pub const fn should_sync_cursor_after_mouse_button(
    immediate_dispatched: bool,
    was_shown: bool,
) -> bool {
    !(immediate_dispatched && was_shown)
}

#[inline]
fn drain_wayland_serial(wayland: bool, window: &Window) {
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    if wayland && crate::platform::wayland::serial::wire::has_listeners() {
        crate::platform::wayland::serial::wire::drain_window(window);
    }
    #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    let _ = (wayland, window);
}

impl Host {
    #[doc(hidden)] pub fn drops_promoted_touch(&mut self, event: &WindowEvent) -> bool {
        if self.win.is_none() { return true; }
        if !matches!(event, WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } | WindowEvent::MouseInput { .. }) { return false; }
        let (drop_event, dirty) = {
            let app = &mut *self.app;
            host_events::drop_touch_promoted_mouse(app.rt_mut(), !matches!(event, WindowEvent::CursorLeft { .. }))
        };
        if !drop_event { return false; }
        if dirty && let Some(l) = self.win.as_mut() { l.request_redraw(); }
        true
    }

    /// Whether a `WindowEvent::CursorMoved` for this window is a pure hover move safe to coalesce
    /// within the current event-loop turn. Never coalesces during active captures, held buttons,
    /// drags, selections, pointer lock, touch, window scripts, `on_window_event` hooks, or
    /// Windows promoted touch/pen messages.
    #[doc(hidden)] pub fn can_coalesce_hover(&self) -> bool {
        if self.life.finished() || self.gpu_loss_failed() || self.win.is_none() || self.app.has_window_event() {
            return false;
        }
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test, feature = "test-hooks"))]
        if self.window_script.is_some() { return false; }
        let rt = self.app.rt();
        if rt.has_active_pointer_interaction() || rt.any_button_down() || rt.diverts_pointer_input() || rt.touching() {
            return false;
        }
        #[cfg(target_os = "windows")]
        if crate::platform::win32::touch_input::current_promoted_source()
            != crate::platform::win32::touch_input::PromotedSource::Mouse
        {
            return false;
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if winit::platform::stylus::current_stylus_telemetry().is_some() {
            return false;
        }
        true
    }

    /// Dispatches a stashed pure-hover mouse move with the arrival timestamp captured when the OS
    /// delivered it, skipping Windows promoted-touch/pen checks because `can_coalesce_hover()`
    /// already verified `PromotedSource::Mouse` at arrival time.
    #[doc(hidden)] pub fn dispatch_coalesced_hover(
        &mut self,
        id: WindowId,
        position: winit::dpi::PhysicalPosition<f64>,
        arrived_at: crate::time::Instant,
    ) {
        let _input = crate::input::time::scope(Some(arrived_at));
        self.in_turn(|h| {
            #[cfg(feature = "frame-profile")]
            let logged = crate::frame::live_log::now();
            let _stages = h.observability.scope_stages(None);
            h.meter.waited();
            if h.win.as_ref().is_none_or(|w| w.window.id() != id) || h.poll_gpu_loss() { return; }
            #[cfg(target_os = "windows")]
            h.sighted();
            #[cfg(target_os = "macos")]
            {
                if h.life.covered_by(crate::window::state::Cover::System) && !h.life.finished() {
                    let _ = h.recover_stale_macos_system_cover();
                }
                h.drain_macos_quick_look();
            }
            h.on_cursor_moved_inner(position, true);
            h.publish();
            #[cfg(target_os = "windows")]
            h.sync_modal_tick();
            #[cfg(feature = "frame-profile")]
            crate::frame::live_log::input(logged);
        });
    }

    #[doc(hidden)] pub fn on_cursor_moved(&mut self, position: winit::dpi::PhysicalPosition<f64>) {
        self.on_cursor_moved_inner(position, false);
    }

    fn on_cursor_moved_inner(&mut self, position: winit::dpi::PhysicalPosition<f64>, verified_mouse: bool) {
        if self.win.is_none() { return; }
        let saved_pose = self.enter_stall_hit_pose();
        let Some(l) = self.win.as_mut() else {
            if let Some(saved) = saved_pose { self.app.rt_mut().restore_temp_spatial_pose(saved); }
            return;
        };
        let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland {
            crate::platform::wayland::pointer::note_window_motion(&l.window, position.x, position.y);
        }
        drain_wayland_serial(self.wayland, &l.window);
        #[cfg(target_os = "windows")]
        let prev_telemetry = app.rt_mut().replace_pointer_telemetry(if verified_mouse {
            None
        } else {
            crate::platform::win32::touch_input::current_promoted_telemetry()
        });
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let prev_telemetry = app.rt_mut().replace_pointer_telemetry(if verified_mouse {
            None
        } else {
            crate::platform::wayland::pointer::current_stylus_telemetry()
        });
        #[cfg(not(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        )))]
        let _ = verified_mouse;
        let (redraw, drag_out) = cursor_moved_physical_core(
            app,
            &mut l.timer_frame,
            &mut l.loop_frame,
            position.x,
            position.y,
        );
        if let Some(saved) = saved_pose {
            app.rt_mut().restore_temp_spatial_pose(saved);
        }
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        let _ = app.rt_mut().replace_pointer_telemetry(prev_telemetry);
        // Deferred mouse drags on Linux cross the drag threshold during motion while the
        // original press serial is still current on Wayland.
        if let Some(action) = app.rt_mut().take_titlebar_action()
            && l.run_titlebar_action(app.rt_mut(), action)
        {
            finish_host_titlebar_action(app, action);
        }
        // AppKit needs the drag session started inside this mouse-dragged event.
        if let Some(start) = drag_out {
            begin_host_drag_out(self.gpu.as_mut(), l, app.rt_mut(), &self.native_handle, scale, start);
        }
        let has_input_time = crate::input::time::current().is_some();
        for_each_cursor_move_step(redraw, has_input_time, |step| match step {
            CursorMoveStep::ApplyCursor => {
                if let Some(l) = self.win.as_mut() {
                    let focused = l.window.has_focus();
                    l.apply_cursor_core(self.app.rt(), focused);
                }
            }
            CursorMoveStep::NoteInput => self.note_input_now(),
            CursorMoveStep::RequestRedraw => {
                if let Some(l) = &self.win {
                    l.request_redraw();
                }
                let _ = crate::window::frame_hold::step(
                    &mut self.frame_hold,
                    crate::window::FrameHoldEvent::Reset,
                );
            }
        });
    }

    #[doc(hidden)] pub fn on_cursor_left(&mut self) {
        super::super::clear_suppressed_scroll_hover(self.app.rt().residency_window_id());
        let shown = self.life.shown();
        let Some(l) = self.win.as_mut() else { return };
        drain_wayland_serial(self.wayland, &l.window);
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let skip_leave = self.wayland
            && crate::app_drag::is_globally_active()
            && crate::platform::wayland::drop::is_app_drag_hovering_window(&l.window);
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let skip_leave = false;
        let app = &mut *self.app;
        if !skip_leave {
            app.rt_mut().pointer_leave();
        }
        // A hidden macOS panel briefly ordered in/out at alpha zero for `Panel::prewarm` still
        // receives `CursorLeft` from its tracking rect when the pointer rests inside its frame;
        // clear hover without scheduling another hidden prewarm frame.
        if !shown {
            return;
        }
        let focused = l.window.has_focus();
        l.apply_cursor_core(app.rt(), focused);
        l.request_redraw();
        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
    }

    /// Cancels active pointer presses/drags on OS capture loss without synthesizing a button-up
    /// click, then syncs the OS cursor and requests a redraw.
    ///
    /// On Wayland, `wl_data_device.start_drag` causes the compositor to revoke pointer focus
    /// (`wl_pointer.leave` while the button is still held), which arrives as `CaptureLost`. Keep
    /// an active in-app payload drag owned by this window alive while the compositor's DnD grab
    /// owns drop and cancellation, matching `on_focus_prologue` and `on_touch`.
    #[doc(hidden)] pub fn on_capture_lost(&mut self) {
        self.control_click = false;
        super::super::clear_suppressed_scroll_hover(self.app.rt().residency_window_id());
        let Some(l) = self.win.as_mut() else {
            self.app.rt_mut().cancel_pointer();
            return;
        };
        let app = &mut *self.app;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let keep_app_drag = self.wayland
            && app.rt().owns_active_app_drag()
            && crate::platform::wayland::drop::owns_active_app_drag(&l.window);
        #[cfg(not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        let keep_app_drag = false;
        if keep_app_drag {
            app.rt_mut().cancel_pointer_keep_app_drag();
        } else {
            app.rt_mut().cancel_pointer();
        }
        let focused = l.window.has_focus();
        l.apply_cursor_core(app.rt(), focused);
        l.request_redraw();
        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
    }

    #[doc(hidden)] pub fn on_touch(&mut self, touch: winit::event::Touch, event_loop: &ActiveEventLoop) {
        if self.win.is_none() { return; }
        let saved_pose = self.enter_stall_hit_pose();
        let Some(l) = self.win.as_mut() else {
            if let Some(saved) = saved_pose { self.app.rt_mut().restore_temp_spatial_pose(saved); }
            return;
        };
        let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland
            && matches!(touch.phase, winit::event::TouchPhase::Started | winit::event::TouchPhase::Moved)
        {
            crate::platform::wayland::pointer::note_window_motion(&l.window, touch.location.x, touch.location.y);
        }
        drain_wayland_serial(self.wayland, &l.window);
        #[cfg(target_os = "macos")]
        if touch.phase == winit::event::TouchPhase::Started {
            app.rt_mut().set_native_titlebar_band(mac::native_titlebar_band(&l.window));
        }
        let is_edge = matches!(
            touch.phase,
            winit::event::TouchPhase::Started
                | winit::event::TouchPhase::Ended
                | winit::event::TouchPhase::Cancelled
        );
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland
            && touch.phase == winit::event::TouchPhase::Cancelled
            && app.rt().owns_active_app_drag()
            && crate::platform::wayland::drop::owns_active_app_drag(&l.window)
        {
            if let Some(saved) = saved_pose { app.rt_mut().restore_temp_spatial_pose(saved); }
            app.rt_mut().cancel_pointer_keep_app_drag();
            if !(is_edge && self.dispatch_immediate_pointer(event_loop)) {
                self.reset_frame_hold();
                if let Some(l) = &self.win { l.request_redraw(); }
            }
            return;
        }
        app.touch(&touch);
        if let Some(saved) = saved_pose {
            app.rt_mut().restore_temp_spatial_pose(saved);
        }
        let mut os_grab = false;
        if let Some(action) = app.rt_mut().take_titlebar_action()
            && l.run_titlebar_action(app.rt_mut(), action)
        {
            os_grab = finish_host_titlebar_action(app, action);
        }
        if let Some(edge) = app.rt_mut().take_resize_action()
            && l.drag_resize_window(edge)
        {
            cancel_os_grab_pointer(app);
            os_grab = true;
        }
        if os_grab {
            let focused = l.window.has_focus();
            l.apply_cursor_core(app.rt(), focused);
        }
        if let Some(start) = app.rt_mut().take_drag_out() {
            begin_host_drag_out(self.gpu.as_mut(), l, app.rt_mut(), &self.native_handle, scale, start);
        }
        if !(is_edge && self.dispatch_immediate_pointer(event_loop)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
    }

    #[doc(hidden)] pub fn on_mouse_diverted(&mut self, state: ElementState, button: MouseButton) {
        let Some(l) = self.win.as_mut() else { return };
        drain_wayland_serial(self.wayland, &l.window);
        let app = &mut *self.app;
        if state == ElementState::Pressed {
            crate::marks::input_arrived(false);
        }
        let _ = app.rt_mut().record_raw_pointer_button(pointer_button(button), state == ElementState::Pressed);
        if state == ElementState::Released { self.control_click = false; }
        self.reset_frame_hold();
        if let Some(l) = &mut self.win {
            l.timer_frame.no_longer_quiet();
            l.loop_frame.touched();
            l.request_redraw();
        }
    }

    #[doc(hidden)] pub fn on_mouse_left(&mut self, state: ElementState, event_loop: &ActiveEventLoop) {
        self.dispatch_mouse_button(state, MouseButton::Left, event_loop);
    }

    #[doc(hidden)] pub fn on_mouse_right(&mut self, state: ElementState, event_loop: &ActiveEventLoop) {
        self.dispatch_mouse_button(state, MouseButton::Right, event_loop);
    }

    #[doc(hidden)] pub fn on_mouse_other(&mut self, state: ElementState, button: MouseButton, event_loop: &ActiveEventLoop) {
        self.dispatch_mouse_button(state, button, event_loop);
    }

    fn dispatch_mouse_button(&mut self, state: ElementState, button: MouseButton, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        if state == ElementState::Pressed {
            self.stop_draining_momentum_pace();
        }
        if self.win.is_none() { return; }
        let mut saved_pose = self.enter_stall_hit_pose();
        let Some(l) = self.win.as_mut() else {
            if let Some(saved) = saved_pose { self.app.rt_mut().restore_temp_spatial_pose(saved); }
            return;
        };
        let app = &mut *self.app;
        drain_wayland_serial(self.wayland, &l.window);
        let pressed = state == ElementState::Pressed;
        if button == MouseButton::Left && pressed {
            crate::marks::input_arrived(false);
            self.control_click = false;
        }
        let _activation = pressed
            .then(|| crate::input::press_activation::scope(crate::input::press_activation::for_window(&l.window)));
        #[cfg(target_os = "windows")]
        let prev_telemetry = app.rt_mut().replace_pointer_telemetry(
            crate::platform::win32::touch_input::current_promoted_telemetry(),
        );
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        let prev_telemetry = app.rt_mut().replace_pointer_telemetry(
            crate::platform::wayland::pointer::current_stylus_telemetry(),
        );
        let mapped_button = pointer_button(button);
        let mut dispatched = false;
        match button_at(app, &l.window, pressed) {
            ButtonTarget::At(x, y) => {
                dispatched = true;
                match button {
                    MouseButton::Left => {
                        if pressed {
                            self.control_click = host_events::is_control_click(
                                app.rt(),
                                Some((x, y)),
                                self.mods.control_key(),
                                cfg!(target_os = "macos"),
                            );
                        }
                        match (state, self.control_click) {
                            (ElementState::Pressed, true) => app.rt_mut().secondary_down(x, y),
                            (ElementState::Released, true) => app.secondary_up(x, y),
                            (ElementState::Pressed, false) => {
                                #[cfg(target_os = "macos")]
                                app.rt_mut().set_native_titlebar_band(mac::native_titlebar_band(&l.window));
                                app.pointer_down(x, y);
                                crate::marks::input_handled(false);
                                app.rt_mut().physical_input(crate::PhysicalInput::Modifiers(map_mods(self.mods)));
                                // Restore before any OS-modal drag/resize loop can trigger a draw.
                                if let Some(saved) = saved_pose.take() {
                                    app.rt_mut().restore_temp_spatial_pose(saved);
                                }
                                // AppKit needs the drag started inside this mouse-down.
                                if let Some(action) = app.rt_mut().take_titlebar_action()
                                    && l.run_titlebar_action(app.rt_mut(), action)
                                {
                                    finish_host_titlebar_action(app, action);
                                }
                                if let Some(edge) = app.rt_mut().take_resize_action()
                                    && l.drag_resize_window(edge)
                                {
                                    cancel_os_grab_pointer(app);
                                }
                            }
                            (ElementState::Released, false) => app.pointer_up(x, y),
                        }
                    }
                    MouseButton::Right => {
                        match state {
                            ElementState::Pressed => app.rt_mut().secondary_down(x, y),
                            ElementState::Released => app.secondary_up(x, y),
                        }
                        if let Some(saved) = saved_pose.take() {
                            app.rt_mut().restore_temp_spatial_pose(saved);
                        }
                        // At the pointer, while it's still where the click was (on press for Wayland's
                        // button-press serial, on release for Windows and X11).
                        let rt = app.rt_mut();
                        if let Some(menu) = rt.take_window_menu() {
                            chrome::window_menu(&l.window, menu, Some((x * rt.zoom(), y * rt.zoom())));
                            rt.cancel_pointer();
                        }
                    }
                    _ => match state {
                        ElementState::Pressed => app.button_down(x, y, mapped_button),
                        ElementState::Released => app.button_up(x, y, mapped_button),
                    },
                }
            }
            ButtonTarget::ReleaseOffPlane => {
                let release_btn = if button == MouseButton::Left && self.control_click {
                    crate::PointerButton::Secondary
                } else {
                    mapped_button
                };
                dispatched = app.release_off_plane(release_btn);
                if !dispatched && app.rt().pointer_mode().is_taken() {
                    let _ = app.rt_mut().record_raw_pointer_button(mapped_button, false);
                }
            }
            ButtonTarget::OffPlane if app.rt().pointer_mode().is_taken() => {
                let _ = app.rt_mut().record_raw_pointer_button(mapped_button, pressed);
            }
            ButtonTarget::OffPlane => {}
        }
        if let Some(saved) = saved_pose.take() {
            app.rt_mut().restore_temp_spatial_pose(saved);
        }
        #[cfg(any(
            target_os = "windows",
            all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")),
        ))]
        let _ = app.rt_mut().replace_pointer_telemetry(prev_telemetry);
        if button == MouseButton::Left && !pressed {
            self.control_click = false;
        }
        let was_shown = self.life.shown();
        let immediate = dispatched && self.dispatch_immediate_pointer(event_loop);
        if should_sync_cursor_after_mouse_button(immediate, was_shown)
            && let Some(l) = self.win.as_mut()
        {
            let focused = l.window.has_focus();
            l.apply_cursor_core(self.app.rt(), focused);
        }
        if !immediate {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
    }
}

/// Where a mouse button acts. On Windows, the point its message carries
/// (`platform::win32::press_point`). Elsewhere, where the runtime last saw the pointer, else
/// where the system says it is: a menu that took the mouse (`release_pointer_for_popup`) leaves
/// the runtime no pointer, and winit reports no move for a cursor that hasn't moved since, so a
/// click at the same spot after the menu closes would otherwise be lost. The pointer moves
/// there first, so hover is under it as the press lands.
#[derive(Debug, Clone, Copy, PartialEq)]
#[doc(hidden)] pub enum ButtonTarget {
    At(f32, f32),
    ReleaseOffPlane,
    OffPlane,
}

/// Resolves a mouse button target from runtime state or a lazily sampled window-point fallback.
/// On Wayland, releases without a live runtime pointer return `ReleaseOffPlane` without sampling
/// or calling `app.pointer_move`, so orphaned releases after blur cannot revive hover.
#[doc(hidden)] pub fn resolve_button_target(
    app: &mut dyn WindowApp,
    suppressed: Option<(f32, f32)>,
    wayland: bool,
    pressed: bool,
    sample: impl FnOnce() -> Option<(f32, f32)>,
) -> ButtonTarget {
    if app.has_pointer_map() && app.rt().pointer_left() {
        if !pressed {
            return ButtonTarget::ReleaseOffPlane;
        }
        let Some((wx, wy)) = sample() else {
            return ButtonTarget::OffPlane;
        };
        let Some((x, y)) = app.map_window_point(wx, wy) else {
            return ButtonTarget::OffPlane;
        };
        app.pointer_move(x, y);
        return ButtonTarget::At(x, y);
    }
    if let Some((x, y)) = app.rt().pointer() {
        if let Some((sx, sy)) = suppressed {
            if (x, y) != (sx, sy) { app.pointer_move(sx, sy); }
            return ButtonTarget::At(sx, sy);
        }
        return ButtonTarget::At(x, y);
    }
    if wayland && !pressed {
        return ButtonTarget::ReleaseOffPlane;
    }
    let Some((wx, wy)) = sample() else {
        return if pressed { ButtonTarget::OffPlane } else { ButtonTarget::ReleaseOffPlane };
    };
    let Some((x, y)) = app.map_window_point(wx, wy) else {
        return if pressed { ButtonTarget::OffPlane } else { ButtonTarget::ReleaseOffPlane };
    };
    app.pointer_move(x, y);
    ButtonTarget::At(x, y)
}

fn button_at(app: &mut dyn WindowApp, window: &Window, pressed: bool) -> ButtonTarget {
    let suppressed = super::super::take_suppressed_scroll_hover(app.rt().residency_window_id());
    #[cfg(target_os = "windows")]
    if let Some((x, y)) = crate::platform::win32::press_point::current(window) {
        let Some(at) = app.map_physical_point(f64::from(x), f64::from(y)) else {
            if pressed {
                app.rt_mut().pointer_leave();
                return ButtonTarget::OffPlane;
            }
            return ButtonTarget::ReleaseOffPlane;
        };
        if app.rt().pointer() != Some(at) { app.pointer_move(at.0, at.1); }
        return ButtonTarget::At(at.0, at.1);
    }
    let wayland = crate::input::drop_pointer::is_wayland_window(window);
    resolve_button_target(app, suppressed, wayland, pressed, || {
        crate::input::drop_pointer::DropPointer::sample_window_once(window)
    })
}