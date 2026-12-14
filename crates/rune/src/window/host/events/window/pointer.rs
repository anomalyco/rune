//! Pointer and gesture input: moves, buttons, touches, wheel and magnify, and the drag-out they start.

mod drag;
mod gestures;

use super::*;
use super::cursor_moved_physical_core;
use drag::begin_host_drag_out;

impl Host {
    pub(super) fn drops_promoted_touch(&mut self, event: &WindowEvent) -> bool {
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
    pub(in crate::window) fn can_coalesce_hover(&self) -> bool {
        if self.life.finished() || self.gpu_loss_failed() || self.win.is_none() || self.app.has_window_event() {
            return false;
        }
        #[cfg(any(feature = "tooling", feature = "hot", all(debug_assertions, feature = "json"), test))]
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
        true
    }

    /// Dispatches a stashed pure-hover mouse move with the arrival timestamp captured when the OS
    /// delivered it, skipping Windows promoted-touch/pen checks because `can_coalesce_hover()`
    /// already verified `PromotedSource::Mouse` at arrival time.
    pub(in crate::window) fn dispatch_coalesced_hover(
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
            h.drain_macos_quick_look();
            h.on_cursor_moved_inner(position, true);
            h.publish();
            #[cfg(target_os = "windows")]
            h.sync_modal_tick();
            #[cfg(feature = "frame-profile")]
            crate::frame::live_log::input(logged);
        });
    }

    pub(super) fn on_cursor_moved(&mut self, position: winit::dpi::PhysicalPosition<f64>) {
        self.on_cursor_moved_inner(position, false);
    }

    fn on_cursor_moved_inner(&mut self, position: winit::dpi::PhysicalPosition<f64>, verified_mouse: bool) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland {
            crate::platform::wayland::pointer::note_window_motion(&l.window, position.x, position.y);
            if crate::platform::wayland::serial::wire::has_listeners() {
                crate::platform::wayland::serial::wire::drain_window(&l.window);
            }
        }
        #[cfg(target_os = "windows")]
        let prev_telemetry = app.rt_mut().replace_pointer_telemetry(if verified_mouse {
            None
        } else {
            crate::platform::win32::touch_input::current_promoted_telemetry()
        });
        #[cfg(not(target_os = "windows"))]
        let _ = verified_mouse;
        let (redraw, drag_out) = cursor_moved_physical_core(
            app,
            &mut l.timer_frame,
            &mut l.loop_frame,
            position.x,
            position.y,
        );
        #[cfg(target_os = "windows")]
        let _ = app.rt_mut().replace_pointer_telemetry(prev_telemetry);
        // Deferred mouse drags on Linux cross the drag threshold during motion while the
        // original press serial is still current on Wayland.
        if let Some(action) = app.rt_mut().take_titlebar_action() {
            l.run_titlebar_action(app.rt_mut(), action);
        }
        // AppKit needs the drag session started inside this mouse-dragged event.
        if let Some(start) = drag_out {
            begin_host_drag_out(self.gpu.as_ref(), l, app.rt(), &self.native_handle, scale, start);
        }
        if redraw {
            l.request_redraw();
            let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
        } else {
            l.apply_cursor_core(app.rt(), l.window.has_focus());
        }
        if redraw && crate::input::time::current().is_some() {
            self.note_input_now();
        }
    }

    pub(super) fn on_cursor_left(&mut self) {
        super::super::clear_suppressed_scroll_hover(self.app.rt().residency_window_id());
        let Some(l) = self.win.as_mut() else { return };
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && crate::platform::wayland::serial::wire::has_listeners() {
            crate::platform::wayland::serial::wire::drain_window(&l.window);
        }
        let app = &mut *self.app;
        app.rt_mut().pointer_leave();
        l.request_redraw();
        let _ = crate::window::frame_hold::step(&mut self.frame_hold, crate::window::FrameHoldEvent::Reset);
    }

    pub(super) fn on_touch(&mut self, touch: winit::event::Touch, event_loop: &ActiveEventLoop) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        let scale = l.window.scale_factor() as f32;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland {
            if matches!(touch.phase, winit::event::TouchPhase::Started | winit::event::TouchPhase::Moved) {
                crate::platform::wayland::pointer::note_window_motion(&l.window, touch.location.x, touch.location.y);
            }
            if crate::platform::wayland::serial::wire::has_listeners() {
                crate::platform::wayland::serial::wire::drain_window(&l.window);
            }
        }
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
        app.touch(&touch);
        if let Some(action) = app.rt_mut().take_titlebar_action() {
            l.run_titlebar_action(app.rt_mut(), action);
        }
        if let Some(edge) = app.rt_mut().take_resize_action() {
            let _ = l.drag_resize_window(edge);
        }
        if let Some(start) = app.rt_mut().take_drag_out() {
            begin_host_drag_out(self.gpu.as_ref(), l, app.rt(), &self.native_handle, scale, start);
        }
        if !(is_edge && self.dispatch_immediate_pointer(event_loop)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
    }

    pub(super) fn on_mouse_diverted(&mut self, state: ElementState, button: MouseButton) {
        let Some(l) = self.win.as_mut() else { return };
        let _ = &l;
        let app = &mut *self.app;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && crate::platform::wayland::serial::wire::has_listeners() {
            crate::platform::wayland::serial::wire::drain_window(&l.window);
        }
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

    pub(super) fn on_mouse_left(&mut self, state: ElementState, event_loop: &ActiveEventLoop) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && crate::platform::wayland::serial::wire::has_listeners() {
            crate::platform::wayland::serial::wire::drain_window(&l.window);
        }
        if state == ElementState::Pressed {
            crate::marks::input_arrived(false);
            self.control_click = false;
        }
        let _activation = (state == ElementState::Pressed)
            .then(|| crate::input::press_activation::scope(crate::input::press_activation::for_window(&l.window)));
        #[cfg(target_os = "windows")]
        let prev_telemetry = app.rt_mut().replace_pointer_telemetry(
            crate::platform::win32::touch_input::current_promoted_telemetry(),
        );
        let pressed = state == ElementState::Pressed;
        let mut dispatched = false;
        match button_at(app, &l.window, pressed) {
            ButtonTarget::At(x, y) => {
                if pressed {
                    self.control_click = host_events::is_control_click(
                        app.rt(),
                        Some((x, y)),
                        self.mods.control_key(),
                        cfg!(target_os = "macos"),
                    );
                }
                dispatched = true;
                match (state, self.control_click) {
                    (ElementState::Pressed, true) => app.rt_mut().secondary_down(x, y),
                    (ElementState::Released, true) => app.secondary_up(x, y),
                    (ElementState::Pressed, false) => {
                        #[cfg(target_os = "macos")]
                        app.rt_mut().set_native_titlebar_band(mac::native_titlebar_band(&l.window));
                        app.pointer_down(x, y);
                        crate::marks::input_handled(false);
                        app.rt_mut().physical_input(crate::PhysicalInput::Modifiers(map_mods(self.mods)));
                        // AppKit needs the drag started inside this mouse-down.
                        if let Some(action) = app.rt_mut().take_titlebar_action() {
                            l.run_titlebar_action(app.rt_mut(), action);
                        }
                        if let Some(edge) = app.rt_mut().take_resize_action() {
                            let _ = l.drag_resize_window(edge);
                        }
                    }
                    (ElementState::Released, false) => app.pointer_up(x, y),
                }
            }
            ButtonTarget::ReleaseOffPlane => {
                let btn = if self.control_click { crate::PointerButton::Secondary } else { crate::PointerButton::Primary };
                dispatched = app.release_off_plane(btn);
                if !dispatched && app.rt().pointer_mode().is_taken() {
                    let _ = app.rt_mut().record_raw_pointer_button(crate::PointerButton::Primary, false);
                }
            }
            ButtonTarget::OffPlane if app.rt().pointer_mode().is_taken() => {
                let _ = app.rt_mut().record_raw_pointer_button(crate::PointerButton::Primary, pressed);
            }
            ButtonTarget::OffPlane => {}
        }
        #[cfg(target_os = "windows")]
        let _ = app.rt_mut().replace_pointer_telemetry(prev_telemetry);
        if state == ElementState::Released { self.control_click = false; }
        if !(dispatched && self.dispatch_immediate_pointer(event_loop)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
    }

    pub(super) fn on_mouse_right(&mut self, state: ElementState, event_loop: &ActiveEventLoop) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && crate::platform::wayland::serial::wire::has_listeners() {
            crate::platform::wayland::serial::wire::drain_window(&l.window);
        }
        let _activation = (state == ElementState::Pressed)
            .then(|| crate::input::press_activation::scope(crate::input::press_activation::for_window(&l.window)));
        #[cfg(target_os = "windows")]
        let prev_telemetry = app.rt_mut().replace_pointer_telemetry(
            crate::platform::win32::touch_input::current_promoted_telemetry(),
        );
        let pressed = state == ElementState::Pressed;
        let mut dispatched = false;
        match button_at(app, &l.window, pressed) {
            ButtonTarget::At(x, y) => {
                dispatched = true;
                match state {
                    ElementState::Pressed => app.rt_mut().secondary_down(x, y),
                    ElementState::Released => app.secondary_up(x, y),
                }
                // At the pointer, while it's still where the click was (on press for Wayland's
                // button-press serial, on release for Windows and X11).
                let rt = app.rt_mut();
                if let Some(menu) = rt.take_window_menu() { chrome::window_menu(&l.window, menu, Some((x * rt.zoom(), y * rt.zoom()))); }
            }
            ButtonTarget::ReleaseOffPlane => {
                dispatched = app.release_off_plane(crate::PointerButton::Secondary);
                if !dispatched && app.rt().pointer_mode().is_taken() {
                    let _ = app.rt_mut().record_raw_pointer_button(crate::PointerButton::Secondary, false);
                }
            }
            ButtonTarget::OffPlane if app.rt().pointer_mode().is_taken() => {
                let _ = app.rt_mut().record_raw_pointer_button(crate::PointerButton::Secondary, pressed);
            }
            ButtonTarget::OffPlane => {}
        }
        #[cfg(target_os = "windows")]
        let _ = app.rt_mut().replace_pointer_telemetry(prev_telemetry);
        if !(dispatched && self.dispatch_immediate_pointer(event_loop)) {
            self.reset_frame_hold();
            if let Some(l) = &self.win { l.request_redraw(); }
        }
    }

    pub(super) fn on_mouse_other(&mut self, state: ElementState, button: MouseButton, event_loop: &ActiveEventLoop) {
        let Some(l) = self.win.as_mut() else { return };
        let app = &mut *self.app;
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.wayland && crate::platform::wayland::serial::wire::has_listeners() {
            crate::platform::wayland::serial::wire::drain_window(&l.window);
        }
        let _activation = (state == ElementState::Pressed)
            .then(|| crate::input::press_activation::scope(crate::input::press_activation::for_window(&l.window)));
        let pressed = state == ElementState::Pressed;
        #[cfg(target_os = "windows")]
        let prev_telemetry = app.rt_mut().replace_pointer_telemetry(
            crate::platform::win32::touch_input::current_promoted_telemetry(),
        );
        let mapped_button = pointer_button(button);
        let mut dispatched = false;
        match button_at(app, &l.window, pressed) {
            ButtonTarget::At(x, y) => {
                dispatched = true;
                match state {
                    ElementState::Pressed => app.button_down(x, y, mapped_button),
                    ElementState::Released => app.button_up(x, y, mapped_button),
                }
            }
            ButtonTarget::ReleaseOffPlane => {
                dispatched = app.release_off_plane(mapped_button);
                if !dispatched && app.rt().pointer_mode().is_taken() {
                    let _ = app.rt_mut().record_raw_pointer_button(mapped_button, false);
                }
            }
            ButtonTarget::OffPlane if app.rt().pointer_mode().is_taken() => {
                let _ = app.rt_mut().record_raw_pointer_button(mapped_button, pressed);
            }
            ButtonTarget::OffPlane => {}
        }
        #[cfg(target_os = "windows")]
        let _ = app.rt_mut().replace_pointer_telemetry(prev_telemetry);
        if !(dispatched && self.dispatch_immediate_pointer(event_loop)) {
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
enum ButtonTarget {
    At(f32, f32),
    ReleaseOffPlane,
    OffPlane,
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
    if app.has_pointer_map() && app.rt().pointer_left() {
        if !pressed {
            return ButtonTarget::ReleaseOffPlane;
        }
        let Some((wx, wy)) = crate::input::drop_pointer::DropPointer::new().sample_window(window) else {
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
    let Some((wx, wy)) = crate::input::drop_pointer::DropPointer::new().sample_window(window) else {
        return if pressed { ButtonTarget::OffPlane } else { ButtonTarget::ReleaseOffPlane };
    };
    let Some((x, y)) = app.map_window_point(wx, wy) else {
        return if pressed { ButtonTarget::OffPlane } else { ButtonTarget::ReleaseOffPlane };
    };
    app.pointer_move(x, y);
    ButtonTarget::At(x, y)
}
